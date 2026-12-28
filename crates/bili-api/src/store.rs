//! Per-account Secret Service credentials. The index contains only display
//! metadata and the selected ID, so listing accounts never loads their cookies.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::{Mutex, MutexGuard};

use crate::error::{Error, Result};
use crate::{NavInfo, Session};

const APP: &str = "bilinux";
const LEGACY: &str = "session";
const INDEX: &str = "account-index";
const KEYRING_TIMEOUT: Duration = Duration::from_secs(10);

async fn with_timeout<T>(
    timeout: Duration,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| Error::Keyring("secret service timed out".into()))?
}

/// Display information from the last successful login, without credentials.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredAccount {
    pub mid: i64,
    pub uname: String,
    pub face: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    current: Option<i64>,
    accounts: Vec<StoredAccount>,
}

impl Index {
    fn contains(&self, mid: i64) -> bool {
        self.accounts.iter().any(|a| a.mid == mid)
    }
}

pub struct SessionStore;

impl SessionStore {
    /// Load exactly the selected session. Only an absent index permits legacy fallback.
    pub async fn load() -> Result<Option<Session>> {
        Store(Keyring::open(APP).await?).load().await
    }

    pub async fn accounts() -> Result<Vec<StoredAccount>> {
        Ok(Store(Keyring::open(APP).await?)
            .index()
            .await?
            .unwrap_or_default()
            .accounts)
    }

    pub async fn load_account(mid: i64) -> Result<Option<Session>> {
        Store(Keyring::open(APP).await?).load_account(mid).await
    }

    /// Commit a newly scanned session after nav confirms its identity.
    pub async fn activate(session: &Session, nav: &NavInfo) -> Result<()> {
        Store(Keyring::open(APP).await?)
            .activate(session, nav, Login::Qr)
            .await
    }

    /// Select an existing session, migrating the old single account on first use.
    pub async fn select(session: &Session, nav: &NavInfo) -> Result<()> {
        Store(Keyring::open(APP).await?)
            .activate(session, nav, Login::Saved)
            .await
    }

    /// Update only the session being rotated, even if another account is selected.
    pub(crate) async fn save(previous: &Session, session: &Session) -> Result<()> {
        Store(Keyring::open(APP).await?)
            .save(previous, session)
            .await
    }

    pub async fn delete_account(mid: i64) -> Result<()> {
        Store(Keyring::open(APP).await?).delete_account(mid).await
    }
}

enum Login {
    Qr,
    Saved,
}

fn account_key(mid: i64) -> String {
    format!("account-{mid}")
}

fn account_id(session: &Session) -> Result<i64> {
    session
        .dede_user_id()
        .parse()
        .ok()
        .filter(|mid| *mid > 0)
        .ok_or_else(|| Error::Keyring("invalid account identity".into()))
}

fn check_session(expected: &Session, saved: Option<&Session>) -> Result<()> {
    if saved.is_some_and(|s| {
        s.dede_user_id() == expected.dede_user_id()
            && s.refresh_token().expose() == expected.refresh_token().expose()
            && s.sessdata().expose() == expected.sessdata().expose()
    }) {
        Ok(())
    } else {
        Err(Error::Keyring("stored session changed".into()))
    }
}

struct Store<B>(B);

impl<B: Backend> Store<B> {
    async fn index(&self) -> Result<Option<Index>> {
        self.0.get(INDEX).await
    }

    async fn load(&self) -> Result<Option<Session>> {
        match self.index().await? {
            None => self.0.get(LEGACY).await,
            Some(index) => match index.current {
                Some(mid) if index.contains(mid) => self.read_account(mid).await,
                Some(_) => Err(Error::Keyring("invalid selection".into())),
                None => Ok(None),
            },
        }
    }

    async fn load_account(&self, mid: i64) -> Result<Option<Session>> {
        if self.index().await?.is_some_and(|index| index.contains(mid)) {
            self.read_account(mid).await
        } else {
            Ok(None)
        }
    }

    async fn read_account(&self, mid: i64) -> Result<Option<Session>> {
        let session = self.0.get(&account_key(mid)).await?;
        if let Some(s) = &session
            && account_id(s)? != mid
        {
            return Err(Error::Keyring("unexpected account identity".into()));
        }
        Ok(session)
    }

    async fn save(&self, previous: &Session, session: &Session) -> Result<()> {
        let mid = account_id(previous)?;
        if account_id(session)? != mid {
            return Err(Error::Keyring("unexpected refresh identity".into()));
        }
        let kind = match self.index().await? {
            Some(index) if index.contains(mid) => account_key(mid),
            Some(_) => return Err(Error::Keyring("account no longer stored".into())),
            None => LEGACY.to_owned(),
        };
        let saved = self.0.get(&kind).await?;
        check_session(previous, saved.as_ref())?;
        self.0.put(&kind, session).await
    }

    async fn activate(&self, session: &Session, nav: &NavInfo, login: Login) -> Result<()> {
        let mid = account_id(session)?;
        if !nav.is_login || mid != nav.mid {
            return Err(Error::NotLoggedIn);
        }
        let index = self.index().await?;
        let legacy = if index.is_none() {
            self.0.get::<Session>(LEGACY).await?
        } else {
            None
        };
        let mut index = index.unwrap_or_default();
        let previous = if index.contains(mid) {
            self.read_account(mid).await?
        } else {
            None
        };
        if matches!(login, Login::Saved) {
            check_session(session, previous.as_ref().or(legacy.as_ref()))?;
        }
        let profile = StoredAccount {
            mid,
            uname: nav.uname.clone(),
            face: nav.face.clone(),
        };
        let changed = index.current != Some(mid) || !index.accounts.contains(&profile);
        let write_session = legacy.is_some() || matches!(login, Login::Qr);
        let key = account_key(mid);
        if write_session {
            self.0.put(&key, session).await?;
        }
        if !changed {
            return Ok(());
        }
        if let Some(entry) = index.accounts.iter_mut().find(|a| a.mid == mid) {
            *entry = profile;
        } else {
            index.accounts.push(profile);
        }
        index.current = Some(mid);
        if let Err(error) = self.publish(index, legacy.as_ref()).await {
            if write_session {
                let rollback = match previous {
                    Some(old) => self.0.put(&key, &old).await,
                    None => self.0.remove(&key).await,
                };
                if rollback.is_err() {
                    tracing::warn!("could not roll back uncommitted account record");
                }
            }
            return Err(error);
        }
        Ok(())
    }

    /// Publish the selection last. Until then readers use the old index or
    /// the untouched legacy entry. A QR login can precede startup migration:
    /// preserve that other account but leave it inactive until nav verifies it.
    async fn publish(&self, mut index: Index, legacy: Option<&Session>) -> Result<()> {
        let Some(legacy) = legacy else {
            return self.0.put(INDEX, &index).await;
        };
        let mid = account_id(legacy)?;
        let other = index.current != Some(mid);
        if other {
            self.0.put(&account_key(mid), legacy).await?;
            index.accounts.push(StoredAccount {
                mid,
                uname: String::new(),
                face: String::new(),
            });
        }
        if let Err(error) = self.0.put(INDEX, &index).await {
            if other && self.0.remove(&account_key(mid)).await.is_err() {
                tracing::warn!("could not roll back legacy account copy");
            }
            return Err(error);
        }
        if self.0.remove(LEGACY).await.is_err() {
            tracing::warn!("could not remove legacy session after migration");
        }
        Ok(())
    }

    async fn delete_account(&self, mid: i64) -> Result<()> {
        if mid <= 0 {
            return Err(Error::Keyring("invalid account identity".into()));
        }
        let mut index = self.index().await?.unwrap_or_default();
        let legacy = self.0.get::<Session>(LEGACY).await?;
        if let Some(s) = legacy
            && account_id(&s)? == mid
        {
            self.0.remove(LEGACY).await?;
        }
        if index.contains(mid) {
            index.accounts.retain(|a| a.mid != mid);
            if index.current == Some(mid) {
                index.current = None;
            }
            self.0.put(INDEX, &index).await?;
        }
        // Also retry cleanup after an interrupted removal. The index already
        // excludes this account, so no reader can automatically sign back in.
        self.0.remove(&account_key(mid)).await
    }
}

trait Backend {
    async fn get<T: DeserializeOwned>(&self, kind: &str) -> Result<Option<T>>;
    async fn put<T: Serialize>(&self, kind: &str, value: &T) -> Result<()>;
    async fn remove(&self, kind: &str) -> Result<()>;
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::Keyring("invalid account record".into()))
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| Error::Keyring("cannot encode account record".into()))
}

struct Keyring {
    app: &'static str,
    ring: oo7::Keyring,
    _guard: MutexGuard<'static, ()>,
}

impl Keyring {
    async fn open(app: &'static str) -> Result<Self> {
        // Serialize read-modify-write operations across startup, refresh and GUI tasks.
        static LOCK: Mutex<()> = Mutex::const_new(());
        let guard = tokio::time::timeout(KEYRING_TIMEOUT, LOCK.lock())
            .await
            .map_err(|_| Error::Keyring("secret service timed out".into()))?;
        let ring = with_timeout(KEYRING_TIMEOUT, async {
            oo7::Keyring::new().await.map_err(keyring_error)
        })
        .await?;
        Ok(Self {
            app,
            ring,
            _guard: guard,
        })
    }

    fn attrs<'a>(&self, kind: &'a str) -> HashMap<&'a str, &'a str> {
        HashMap::from([("app", self.app), ("kind", kind)])
    }
}

fn keyring_error(e: oo7::Error) -> Error {
    Error::Keyring(e.to_string())
}

impl Backend for Keyring {
    async fn get<T: DeserializeOwned>(&self, kind: &str) -> Result<Option<T>> {
        let attrs = self.attrs(kind);
        let items = with_timeout(KEYRING_TIMEOUT, async {
            self.ring.search_items(&attrs).await.map_err(keyring_error)
        })
        .await?;
        let Some(item) = items.into_iter().next() else {
            return Ok(None);
        };
        let secret = with_timeout(KEYRING_TIMEOUT, async {
            item.secret().await.map_err(keyring_error)
        })
        .await?;
        decode(secret.as_bytes()).map(Some)
    }

    async fn put<T: Serialize>(&self, kind: &str, value: &T) -> Result<()> {
        let attrs = self.attrs(kind);
        let encoded = encode(value)?;
        with_timeout(KEYRING_TIMEOUT, async {
            self.ring
                .create_item("bilinux session", &attrs, encoded, true)
                .await
                .map_err(keyring_error)
        })
        .await
    }

    async fn remove(&self, kind: &str) -> Result<()> {
        let attrs = self.attrs(kind);
        with_timeout(KEYRING_TIMEOUT, async {
            self.ring.delete(&attrs).await.map_err(keyring_error)
        })
        .await
    }
}

#[cfg(test)]
mod tests;
