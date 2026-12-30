//! Identity transactions. Validation happens on a private cookie jar. Only a
//! verified, durably selected account may replace the shell's active client.

use super::*;
use tokio::sync::Mutex;

// The process startup boot, lazy account page boot and explicit choices can
// overlap. Hold the same lock through publication, never across a user prompt.
pub(super) static LOGIN_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Clone)]
pub(super) enum LoginAttempt {
    Saved(i64),
    Scanned(Client, Session),
}

pub(super) async fn isolated_client(
    config: bili_api::ClientConfig,
) -> Result<Client, AccountError> {
    let client = Client::new(config).map_err(|e| classify_bili_error(&e))?;
    client.init().await.map_err(|e| classify_bili_error(&e))?;
    Ok(client)
}

struct Verified {
    client: Client,
    session: Session,
    nav: NavInfo,
}

enum Failure {
    Expired,
    Request(AccountError),
}

impl From<bili_api::Error> for Failure {
    fn from(err: bili_api::Error) -> Self {
        Self::Request(classify_bili_error(&err))
    }
}

pub(super) fn is_target(nav: &NavInfo, expected: i64, session_uid: &str) -> bool {
    nav.is_login && nav.mid > 0 && nav.mid == expected && session_uid.parse() == Ok(expected)
}

async fn refresh(client: &Client, session: &mut Session) {
    // refresh_cookie_if_needed persists a rotation *before* confirm.
    // A second save here could overwrite a newer rotation.
    if client
        .refresh_cookie_if_needed(session, false)
        .await
        .is_err()
    {
        tracing::warn!("cookie refresh failed, checking existing session");
        client.load_session(session);
    }
}

impl LoginAttempt {
    async fn verify(self, config: bili_api::ClientConfig) -> Result<Verified, Failure> {
        let (client, session, target) = match self {
            Self::Saved(mid) => {
                let mut session = SessionStore::load_account(mid)
                    .await?
                    .ok_or(Failure::Expired)?;
                let client = isolated_client(config).await.map_err(Failure::Request)?;
                refresh(&client, &mut session).await;
                (client, session, mid)
            }
            Self::Scanned(client, session) => {
                let mid = session
                    .dede_user_id()
                    .parse()
                    .map_err(|_| Failure::Expired)?;
                (client, session, mid)
            }
        };
        let nav = client.nav().await?;
        if !is_target(&nav, target, session.dede_user_id()) {
            return Err(Failure::Expired);
        }
        Ok(Verified {
            client,
            session,
            nav,
        })
    }
}

impl AccountInner {
    pub(super) fn cancel_add(&self) {
        if self.mid.get() == 0 {
            return;
        }
        self.abort_poll();
        self.pending_session.borrow_mut().take();
        self.widgets
            .qr_picture
            .set_paintable(None::<&gdk::Paintable>);
        self.widgets.stack.set_visible_child_name("profile");
        self.sync_spinners();
        self.widgets.picker.button.grab_focus();
    }

    fn failed_attempt(self: &Rc<Self>, login: LoginAttempt, failure: Failure) {
        if let LoginAttempt::Scanned(..) = login
            && let Failure::Request(error) = failure
        {
            *self.pending_session.borrow_mut() = Some(login);
            self.show_error(error);
            return;
        }
        if self.mid.get() == 0 {
            self.start_qr();
        } else {
            self.cancel_add();
        }
        self.toast(match failure {
            Failure::Expired => "账号登录已失效，请重新扫码登录",
            Failure::Request(e) if e.kind == AccountErrorKind::Keyring => {
                "无法访问系统密钥环，请解锁后重试"
            }
            Failure::Request(_) => "切换账号失败，请稍后重试",
        });
    }

    pub(super) fn begin_login(self: &Rc<Self>, login: LoginAttempt) {
        if self.widgets.stack.visible_child_name().as_deref() == Some("loading") {
            return;
        }
        self.abort_poll();
        self.widgets.picker.button.popdown();
        self.widgets
            .qr_picture
            .set_paintable(None::<&gdk::Paintable>);
        self.widgets.stack.set_visible_child_name("loading");
        self.sync_spinners();
        let ticket = self.generation.get();
        let switches = guest_mode::switches();
        let config = self.client.config().clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let _guard = LOGIN_LOCK.lock().await;
            if this.strong_count() == 0
                || switches != guest_mode::switches()
                || guest_mode::current().enabled
            {
                return;
            }
            let prepared = runtime::spawn(login.clone().verify(config)).await;
            let Some(this) = this.upgrade() else { return };
            if this.generation.get() != ticket
                || switches != guest_mode::switches()
                || guest_mode::current().enabled
            {
                return;
            }
            let verified = match prepared {
                Ok(Ok(verified)) => verified,
                Ok(Err(error)) => return this.failed_attempt(login, error),
                Err(_) => {
                    return this.failed_attempt(
                        login,
                        Failure::Request(AccountError::other("background task failed")),
                    );
                }
            };
            // From this point the action is committed even if the main window
            // closes while Secret Service is saving. Finish publishing to the
            // coordinator before a newly created account page can restore.
            let scanned = matches!(login, LoginAttempt::Scanned(..));
            let result = runtime::spawn(async move {
                if scanned {
                    SessionStore::activate(&verified.session, &verified.nav).await?;
                } else {
                    SessionStore::select(&verified.session, &verified.nav).await?;
                }
                Ok::<_, bili_api::Error>(verified)
            })
            .await;
            let verified = match result {
                Ok(Ok(verified)) => verified,
                Ok(Err(error)) => return this.failed_attempt(login, error.into()),
                Err(_) => {
                    return this.failed_attempt(
                        login,
                        Failure::Request(AccountError::other("background task failed")),
                    );
                }
            };
            this.publish(verified.client, verified.nav);
        });
    }

    fn publish(self: &Rc<Self>, prepared: Client, nav: NavInfo) {
        let different = self.mid.get() != nav.mid;
        self.retire_overview();
        if different {
            guest_mode::identity_changed();
            (self.hooks.on_identity_switch)(IdentitySwitchKind::Account);
        }
        self.client.adopt_session(&prepared);
        self.show_profile(nav);
    }

    pub(super) fn retire_overview(&self) {
        self.bump();
        self.abort_poll();
        self.abort_previews();
        self.opening.set(false);
        self.mid.set(0);
        self.uname.borrow_mut().clear();
        *self.avatar_url.borrow_mut() = None;
        self.has_saved_accounts.set(false);
        clear_children(&self.widgets.picker.rows);
        self.sync_picker();
        self.reset_overview_slots();
    }

    pub(super) fn logout(self: &Rc<Self>) {
        let mid = self.mid.get();
        if mid == 0 {
            return;
        }
        self.retire_overview();
        self.widgets.stack.set_visible_child_name("loading");
        self.sync_spinners();
        guest_mode::identity_changed();
        (self.hooks.on_identity_switch)(IdentitySwitchKind::Logout);
        let session = self.client.take_session();
        let config = self.client.config().clone();
        self.client.clear_session();
        (self.on_change)(LoginState::LoggedOut);
        self.finish_logout(mid, session, config);
    }

    pub(super) fn finish_logout(
        self: &Rc<Self>,
        mid: i64,
        session: Option<Session>,
        config: bili_api::ClientConfig,
    ) {
        let ticket = self.generation.get();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let _guard = LOGIN_LOCK.lock().await;
            let result = runtime::spawn(async move {
                // Keep the remote logout tied to the outgoing account even
                // while the rest of the app is already browsing anonymously.
                if let Some(session) = session
                    && session.dede_user_id().parse::<i64>() == Ok(mid)
                    && let Ok(client) = Client::new(config)
                {
                    client.load_session(&session);
                    let _ = client.logout().await;
                }
                SessionStore::delete_account(mid).await
            })
            .await;
            let Some(this) = this.upgrade() else { return };
            if this.generation.get() != ticket {
                return;
            }
            if matches!(result, Ok(Ok(()))) {
                this.pending_logout.set(None);
                tracing::info!("account page: logged out");
                this.start_qr();
            } else {
                this.pending_logout.set(Some(mid));
                this.show_error(AccountError {
                    kind: AccountErrorKind::Keyring,
                    detail: "无法删除当前账号的登录信息".into(),
                });
                this.widgets.error_status.set_title("未能移除本机登录信息");
                this.widgets
                    .error_status
                    .set_description(Some("请解锁系统密钥环并重试，否则重启时可能恢复该账号。"));
            }
        });
    }
}

/// Shared by startup and the account page. Never load a different identity
/// into an active client to probe a saved account.
pub(crate) async fn bootstrap(client: Client, switches: u64) -> Result<Boot, AccountError> {
    let _guard = LOGIN_LOCK.lock().await;
    if switches != guest_mode::switches() {
        return Err(AccountError::other("session changed"));
    }
    client.init().await.map_err(|e| classify_bili_error(&e))?;
    let guest = guest_mode::current();
    if guest.enabled {
        client.clear_session();
        tracing::info!("guest mode: boot as guest");
        return Ok(Boot::Guest);
    }
    if switches != guest_mode::switches() {
        return Err(AccountError::other("session changed"));
    }
    // Opening Mine after startup needs fresh profile details, not another
    // restore/refresh cycle or a second migration.
    if let Some(active) = client.take_session() {
        let nav = client.nav().await.map_err(|e| classify_bili_error(&e))?;
        if is_target(&nav, nav.mid, active.dede_user_id()) {
            return Ok(Boot::LoggedIn(nav));
        }
        if switches == guest_mode::switches() {
            client.clear_session();
        }
        return Ok(Boot::NeedQr);
    }
    let mut session = match SessionStore::load().await {
        Ok(Some(session)) => session,
        Ok(None) => return Ok(Boot::NeedQr),
        Err(_) => {
            tracing::warn!("keyring load failed");
            return Ok(Boot::NeedQr);
        }
    };
    if switches != guest_mode::switches() || guest_mode::current().enabled {
        return Err(AccountError::other("session changed"));
    }
    refresh(&client, &mut session).await;
    let nav = client.nav().await.map_err(|e| classify_bili_error(&e));
    if switches != guest_mode::switches() || guest_mode::current().enabled {
        client.clear_session();
        return Err(AccountError::other("session changed"));
    }
    match nav {
        Ok(nav) if is_target(&nav, nav.mid, session.dede_user_id()) => {
            if let Err(e) = SessionStore::select(&session, &nav).await {
                client.clear_session();
                return Err(classify_bili_error(&e));
            }
            Ok(Boot::LoggedIn(nav))
        }
        Ok(_) => {
            client.clear_session();
            Ok(Boot::NeedQr)
        }
        Err(error) => {
            client.clear_session();
            Err(error)
        }
    }
}
