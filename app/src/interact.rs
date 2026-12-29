//! Detail-page interactions (like / coin / favourite / triple) for the
//! logged-in user: a pure [`InteractModel`] plus the [`Interactions`]
//! controller that owns the requests, generation checks, subscribers and
//! toasts. Held by `DetailCtx`, so shortcuts work even when the intro panel
//! (and its button bar) is not in the layout tree.
//!
//! No optimistic updates: a write marks its item busy, and only the
//! server's answer changes the state. Contract:

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

use bili_api::{ArchiveRelation, Client, PgcEpisodeWebInfo, TripleResult, VideoInfo, VideoStat};
use gtk4::prelude::*;
use libadwaita as adw;

use crate::runtime;
use crate::subscribe_button::{
    OnSubscriptionChanged, SubTarget, SubscribeModel, subscribe_error_text, subscribed_toast,
};

/// One user action on the current archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Like,
    Coin,
    Fav,
    Triple,
}

impl Op {
    fn name(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Coin => "coin",
            Self::Fav => "fav",
            Self::Triple => "triple",
        }
    }
}

/// Whether the user's state on this archive is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// No session: counts only, nothing actionable, no state request.
    LoggedOut,
    /// `archive/relation` in flight.
    Loading,
    /// State known (or the read failed and everything shows as not done).
    Ready,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Busy {
    like: bool,
    coin: bool,
    fav: bool,
    triple: bool,
}

impl Busy {
    fn get(self, op: Op) -> bool {
        match op {
            Op::Like => self.like,
            Op::Coin => self.coin,
            Op::Fav => self.fav,
            Op::Triple => self.triple,
        }
    }

    fn set(&mut self, op: Op, on: bool) {
        match op {
            Op::Like => self.like = on,
            Op::Coin => self.coin = on,
            Op::Fav => self.fav = on,
            Op::Triple => self.triple = on,
        }
    }

    fn any(self) -> bool {
        self.like || self.coin || self.fav || self.triple
    }
}

/// The current user's like / coin / favourite state on one archive plus
/// the displayed counts (view stats adjusted by confirmed local writes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractModel {
    status: Status,
    liked: bool,
    coins: u32,
    faved: bool,
    like_count: u64,
    coin_count: u64,
    fav_count: u64,
    coin_limit: u32,
    busy: Busy,
    /// Bumped by every `begin`; a reconcile read only applies when no
    /// write started after it was sent.
    writes: u32,
}

impl InteractModel {
    pub fn new(stat: &VideoStat, copyright: u8, logged_in: bool) -> Self {
        Self::with_limit(stat, if copyright == 2 { 1 } else { 2 }, logged_in)
    }

    pub fn new_pgc(stat: &VideoStat, logged_in: bool) -> Self {
        Self::with_limit(stat, 1, logged_in)
    }

    fn with_limit(stat: &VideoStat, coin_limit: u32, logged_in: bool) -> Self {
        Self {
            status: if logged_in {
                Status::Loading
            } else {
                Status::LoggedOut
            },
            liked: false,
            coins: 0,
            faved: false,
            like_count: stat.like,
            coin_count: stat.coin,
            fav_count: stat.favorite,
            coin_limit,
            busy: Busy::default(),
            writes: 0,
        }
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn liked(&self) -> bool {
        self.liked
    }

    pub fn coins(&self) -> u32 {
        self.coins
    }

    pub fn faved(&self) -> bool {
        self.faved
    }

    pub fn like_count(&self) -> u64 {
        self.like_count
    }

    pub fn coin_count(&self) -> u64 {
        self.coin_count
    }

    pub fn fav_count(&self) -> u64 {
        self.fav_count
    }

    /// Coin cap for the active archive/episode (`2` for original UGC/PGC,
    /// `1` for repost/non-original). Server `34005` remains the backstop.
    pub fn coin_limit(&self) -> u32 {
        self.coin_limit
    }

    pub fn coins_left(&self) -> u32 {
        self.coin_limit().saturating_sub(self.coins)
    }

    /// Liked, coined to the limit and favourited: a triple has nothing
    /// left to do.
    pub fn all_done(&self) -> bool {
        self.liked && self.coins_left() == 0 && self.faved
    }

    #[cfg(test)]
    pub fn is_busy(&self, op: Op) -> bool {
        self.busy.get(op)
    }

    /// Whether the button may be pressed, including a coin-limit toast.
    /// A triple blocks everything and needs every item idle.
    pub fn can_press(&self, op: Op) -> bool {
        if self.status != Status::Ready || self.busy.triple {
            return false;
        }
        match op {
            Op::Triple => !self.busy.any(),
            op => !self.busy.get(op),
        }
    }

    /// Whether `op` may start a write; coins also need room under the limit.
    pub fn can(&self, op: Op) -> bool {
        self.can_press(op) && (op != Op::Coin || self.coins_left() > 0)
    }

    /// Mark `op` busy if it may start; `false` leaves the model unchanged.
    pub fn begin(&mut self, op: Op) -> bool {
        if !self.can(op) {
            return false;
        }
        self.busy.set(op, true);
        self.writes = self.writes.wrapping_add(1);
        true
    }

    pub fn fail(&mut self, op: Op) {
        self.busy.set(op, false);
    }

    /// State read finished. `None` (the read failed) shows everything as
    /// not done and keeps the buttons usable.
    pub fn ready(&mut self, relation: Option<&ArchiveRelation>) {
        let relation = relation.cloned().unwrap_or_default();
        self.status = Status::Ready;
        self.liked = relation.like;
        self.coins = relation.coin;
        self.faved = relation.favorite;
    }

    /// PGC episode state read finished. `None` (failed read) keeps buttons
    /// usable with the conservative 1-coin cap.
    pub fn ready_pgc(&mut self, info: Option<&PgcEpisodeWebInfo>) {
        self.status = Status::Ready;
        match info {
            Some(info) => {
                self.liked = info.community.like;
                self.coins = info.community.coin;
                self.faved = info.community.favorite;
                self.coin_limit = info.community.coin_limit();
                if self.writes == 0 {
                    self.like_count = info.stat.like;
                    self.coin_count = info.stat.coin;
                    self.fav_count = info.stat.favorite;
                }
            }
            None => {
                self.liked = false;
                self.coins = 0;
                self.faved = false;
                self.coin_limit = 1;
            }
        }
    }

    /// The session turned out to be gone (`-101` on the state read).
    pub fn logged_out(&mut self) {
        self.status = Status::LoggedOut;
        self.busy = Busy::default();
    }

    pub fn writes(&self) -> u32 {
        self.writes
    }

    /// Server-confirmed like / unlike.
    pub fn apply_like(&mut self, liked: bool) {
        self.busy.like = false;
        self.set_liked(liked);
    }

    /// Server-confirmed coin add of `n`; `liked_too` is the bundled like.
    pub fn apply_coin(&mut self, n: u32, liked_too: bool) {
        self.busy.coin = false;
        self.coins = self.coins.saturating_add(n);
        self.coin_count = self.coin_count.saturating_add(u64::from(n));
        if liked_too {
            self.set_liked(true);
        }
    }

    /// Server-confirmed folder change; `faved_after` = at least one folder
    /// still holds the archive.
    pub fn apply_fav(&mut self, faved_after: bool) {
        self.busy.fav = false;
        self.set_faved(faved_after);
    }

    /// Server answer to a triple: only items reported done that were not
    /// done before change. Coins use the returned `multiply`, never an
    /// assumed 2.
    pub fn apply_triple(&mut self, result: &TripleResult) {
        self.busy.triple = false;
        if result.like {
            self.set_liked(true);
        }
        if result.coin && self.coins == 0 && result.multiply > 0 {
            let n = result.multiply.min(self.coin_limit());
            self.coins = n;
            self.coin_count = self.coin_count.saturating_add(u64::from(n));
        }
        if result.fav {
            self.set_faved(true);
        }
    }

    /// Follow-up state read (after a triple). Only raises state: right
    /// after a triple the relation read still lags for like / coin
    /// (2026-11-16 on screen: triple reported all three done, the read 40ms
    /// later had `like=false coin=0`), so a lower value is stale, not a
    /// correction. Counts move by the difference. Dropped when a write
    /// started since `writes_at` or one is still running.
    pub fn reconcile(&mut self, relation: &ArchiveRelation, writes_at: u32) -> bool {
        if self.status != Status::Ready || self.busy.any() || self.writes != writes_at {
            return false;
        }
        self.reconcile_fields(relation.like, relation.coin, relation.favorite);
        true
    }

    /// PGC follow-up read after a triple: syncs `coin_limit` and only raises
    /// completed state/counts.
    pub fn reconcile_pgc(&mut self, info: &PgcEpisodeWebInfo, writes_at: u32) -> bool {
        if self.status != Status::Ready || self.busy.any() || self.writes != writes_at {
            return false;
        }
        self.coin_limit = info.community.coin_limit();
        self.reconcile_fields(
            info.community.like,
            info.community.coin,
            info.community.favorite,
        );
        true
    }

    fn reconcile_fields(&mut self, like: bool, coin: u32, favorite: bool) {
        if like {
            self.set_liked(true);
        }
        if favorite {
            self.set_faved(true);
        }
        if coin > self.coins {
            let delta = coin - self.coins;
            self.coin_count = self.coin_count.saturating_add(u64::from(delta));
            self.coins = coin;
        }
    }

    fn set_liked(&mut self, liked: bool) {
        if self.liked == liked {
            return;
        }
        self.liked = liked;
        self.like_count = if liked {
            self.like_count.saturating_add(1)
        } else {
            self.like_count.saturating_sub(1)
        };
    }

    fn set_faved(&mut self, faved: bool) {
        if self.faved == faved {
            return;
        }
        self.faved = faved;
        self.fav_count = if faved {
            self.fav_count.saturating_add(1)
        } else {
            self.fav_count.saturating_sub(1)
        };
    }
}

/// Subscription state of the current archive's season (the parts panel's
/// season title row). Kept across archives of the same season once known,
/// so stepping through episodes does not hide and re-show the button.
/// `epoch` changes whenever the state is dropped (another season): a write
/// answer from before is not applied. `writes` counts writes, so a state
/// read sent before one cannot overwrite its result (as
/// [`InteractModel::reconcile`] does with `writes_at`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeasonSub {
    id: i64,
    model: SubscribeModel,
    epoch: u32,
    writes: u32,
}

impl SeasonSub {
    /// Season id (0: the archive is in none, or it has no usable id).
    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn model(&self) -> SubscribeModel {
        self.model
    }

    /// New archive in season `id` (`<= 0`: none). The same season keeps
    /// a known state (and a running write); anything else starts unknown.
    pub fn reset(&mut self, id: i64) {
        let id = id.max(0);
        if id > 0 && id == self.id && self.model.known() {
            return;
        }
        self.drop_state(id);
    }

    /// No session: unknown, nothing to act on.
    pub fn logged_out(&mut self) {
        self.drop_state(self.id);
    }

    fn drop_state(&mut self, id: i64) {
        self.id = id;
        self.model.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Stamp for a state read about to be sent: epoch, write count, and
    /// whether a write was running then.
    pub fn read_stamp(&self) -> (u32, u32, bool) {
        (self.epoch, self.writes, self.model.busy())
    }

    /// A state read answered with `season_fav`. Dropped when the season
    /// changed, a write started since the read was sent, a write was
    /// running when it was sent (the server may have answered with the
    /// state from before that write), or one is still running.
    pub fn apply_read(&mut self, stamp: (u32, u32, bool), season_fav: bool) -> bool {
        let (epoch, writes, write_running) = stamp;
        if self.id <= 0
            || (epoch, writes) != (self.epoch, self.writes)
            || write_running
            || self.model.busy()
        {
            return false;
        }
        self.model.set(season_fav);
        true
    }

    /// Start a toggle: `(season id, target value, epoch)`.
    pub fn begin(&mut self) -> Option<(i64, bool, u32)> {
        if self.id <= 0 {
            return None;
        }
        let target = self.model.begin()?;
        self.writes = self.writes.wrapping_add(1);
        Some((self.id, target, self.epoch))
    }

    /// The write started under `epoch` answered; `false` when the state
    /// has been dropped since (nothing applied).
    pub fn finish(&mut self, epoch: u32, ok: bool) -> bool {
        if epoch != self.epoch {
            return false;
        }
        self.model.finish(ok);
        true
    }
}

/// Toast text for a triple: the items the server reports done.
pub fn triple_summary(result: &TripleResult) -> String {
    let mut done = Vec::new();
    if result.like {
        done.push("点赞".to_owned());
    }
    if result.coin {
        if result.multiply > 0 {
            done.push(format!("投币 {} 枚", result.multiply));
        } else {
            done.push("投币".to_owned());
        }
    }
    if result.fav {
        done.push("收藏".to_owned());
    }
    if done.is_empty() {
        "三连没有完成任何一项".to_owned()
    } else {
        format!("三连完成：{}", done.join("、"))
    }
}

/// Text for the errors every write shares (login, csrf, rate limit, risk
/// control); `None` for business codes. Used by [`error_text`] and the
/// comment actions so the wording stays the same.
pub fn common_error_text(e: &bili_api::Error) -> Option<&'static str> {
    use bili_api::Error;
    Some(match e {
        Error::NotLoggedIn => "请先登录",
        Error::CsrfInvalid { .. } => "登录已过期，请重新登录",
        Error::RateLimited { .. } => RATE_LIMITED_TEXT,
        Error::RiskVerification { .. } | Error::Blocked { .. } => "触发 B 站风控，请稍后再试",
        _ => return None,
    })
}

/// Rate limit text (`-799`, and the comment endpoints' `-509`).
pub const RATE_LIMITED_TEXT: &str = "请求过于频繁，请稍后再试";

/// The one place interaction errors become Chinese text (PRD R7). Other
/// server codes show the server's message.
pub fn error_text(e: &bili_api::Error) -> String {
    use bili_api::Error;
    if let Some(text) = common_error_text(e) {
        return text.to_owned();
    }
    let fixed = match e {
        Error::Api { code: -104, .. } => "硬币不足",
        Error::Api { code: 34002, .. } => "不能给自己的视频投币",
        Error::Api { code: 34004, .. } => "投币太快，请稍后再试",
        Error::Api { code: 34005, .. } => "已达到投币上限",
        Error::Api { message, .. } if !message.trim().is_empty() => {
            return message.trim().to_owned();
        }
        e => return e.to_string(),
    };
    fixed.to_owned()
}

/// [`error_text`] for the article reader's coin / favourite writes: the
/// coin codes name the article instead of the video. Everything else is
/// [`error_text`].
pub fn article_error_text(e: &bili_api::Error) -> String {
    use bili_api::Error;
    match e {
        Error::Api { code: 34002, .. } => "不能给自己的专栏投币".to_owned(),
        Error::Api { code: 34003, .. } => "投币数量不合法".to_owned(),
        Error::Api { code: 34005, .. } => "你已经投过币咯".to_owned(),
        e => error_text(e),
    }
}

/// Render callback registered with [`Interactions::subscribe`].
pub type Subscriber = dyn Fn(&InteractModel);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum InteractTarget {
    #[default]
    None,
    Archive {
        aid: u64,
        bvid: String,
    },
    Pgc {
        ep_id: u64,
        aid: u64,
    },
}

/// Requests and state for the current archive or PGC episode. Every response
/// carries the generation it was sent under; [`Interactions::reset`],
/// [`Interactions::reset_pgc`], [`Interactions::suspend`], and
/// [`Interactions::teardown`] bump it so late answers are dropped.
pub struct Interactions {
    client: Client,
    toasts: adw::ToastOverlay,
    generation: Cell<u32>,
    target: RefCell<InteractTarget>,
    model: RefCell<InteractModel>,
    season: Cell<SeasonSub>,
    subscribers: RefCell<Vec<Weak<Subscriber>>>,
    /// Closes the open coin / favourite dialog (set by the dialog while it
    /// is shown); run on reset and teardown.
    dialog_closer: RefCell<Option<Box<dyn Fn()>>>,
}

impl Interactions {
    pub fn new(client: Client, toasts: adw::ToastOverlay) -> Rc<Self> {
        Rc::new(Self {
            client,
            toasts,
            generation: Cell::new(0),
            target: RefCell::new(InteractTarget::None),
            model: RefCell::new(InteractModel::new(&VideoStat::default(), 0, false)),
            season: Cell::new(SeasonSub::default()),
            subscribers: RefCell::new(Vec::new()),
            dialog_closer: RefCell::new(None),
        })
    }

    /// A snapshot of the current state.
    pub fn model(&self) -> InteractModel {
        self.model.borrow().clone()
    }

    pub fn aid(&self) -> u64 {
        match *self.target.borrow() {
            InteractTarget::None => 0,
            InteractTarget::Archive { aid, .. } | InteractTarget::Pgc { aid, .. } => aid,
        }
    }

    pub fn is_pgc(&self) -> bool {
        matches!(*self.target.borrow(), InteractTarget::Pgc { .. })
    }

    /// Subscription state of the current archive's season.
    pub fn season_sub(&self) -> SeasonSub {
        self.season.get()
    }

    fn update_season<R>(&self, f: impl FnOnce(&mut SeasonSub) -> R) -> R {
        let mut season = self.season.get();
        let out = f(&mut season);
        self.season.set(season);
        out
    }

    /// Generation of the current archive; dialogs record it on open.
    pub fn generation(&self) -> u32 {
        self.generation.get()
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Window the coin / favourite dialogs are transient for (the one the
    /// toast overlay lives in).
    pub fn parent_window(&self) -> Option<gtk4::Window> {
        self.toasts.root().and_downcast::<gtk4::Window>()
    }

    pub fn logged_in(&self) -> bool {
        self.client.has_cookie("bili_jct")
    }

    pub fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    /// Register a render callback; it is called now and on every change.
    /// Only a weak reference is kept: dropping the `Rc` unsubscribes.
    pub fn subscribe(&self, f: &Rc<Subscriber>) {
        self.subscribers.borrow_mut().push(Rc::downgrade(f));
        let model = self.model();
        f(&model);
    }

    /// Install (or clear) the hook that closes the open dialog.
    pub fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>) {
        *self.dialog_closer.borrow_mut() = closer;
    }

    /// New archive (detail page open, related / season switch; not a part
    /// change): drop late answers and the open dialog, then read the
    /// user's state once if logged in.
    pub fn reset(self: &Rc<Self>, info: &VideoInfo) {
        self.bump();
        self.close_dialog();
        *self.target.borrow_mut() = InteractTarget::Archive {
            aid: info.aid,
            bvid: info.bvid.clone(),
        };
        let logged_in = self.logged_in();
        *self.model.borrow_mut() = InteractModel::new(&info.stat, info.copyright, logged_in);
        let season_id = info.season.as_ref().map_or(0, |season| season.id);
        self.update_season(|season| {
            season.reset(season_id);
            if !logged_in {
                season.logged_out();
            }
        });
        let season_stamp = self.season.get().read_stamp();
        self.notify();
        if !logged_in {
            tracing::debug!(aid = info.aid, "interactions: logged out, no state read");
            return;
        }
        let client = self.client.clone();
        let (aid, bvid) = (info.aid, info.bvid.clone());
        self.request(
            "relation",
            async move { client.archive_relation(aid, &bvid).await },
            move |this, result| {
                match result {
                    Ok(relation) => {
                        let season_applied = this.update_season(|season| {
                            season.apply_read(season_stamp, relation.season_fav)
                        });
                        tracing::debug!(
                            aid = this.aid(),
                            like = relation.like,
                            coin = relation.coin,
                            favorite = relation.favorite,
                            season_fav = relation.season_fav,
                            season_applied,
                            "interactions: state loaded"
                        );
                        this.model.borrow_mut().ready(Some(&relation));
                    }
                    Err(Failure::Api(bili_api::Error::NotLoggedIn)) => {
                        tracing::debug!("interactions: state read says logged out");
                        this.model.borrow_mut().logged_out();
                        this.update_season(SeasonSub::logged_out);
                    }
                    Err(e) => {
                        // R6: buttons stay usable, everything shows as not done.
                        tracing::warn!(error = %e, "interactions: state read failed");
                        this.model.borrow_mut().ready(None);
                    }
                }
                this.notify();
            },
        );
    }

    /// New playable PGC episode: always resets per-episode state and drops
    /// any pending reads/dialogs. Logged-out opens never request `web/info`.
    pub fn reset_pgc(self: &Rc<Self>, ep_id: u64, aid: u64, fallback_stat: &VideoStat) {
        if ep_id == 0 || aid == 0 {
            self.suspend();
            return;
        }
        self.bump();
        self.close_dialog();
        *self.target.borrow_mut() = InteractTarget::Pgc { ep_id, aid };
        let logged_in = self.logged_in();
        *self.model.borrow_mut() = InteractModel::new_pgc(fallback_stat, logged_in);
        self.update_season(|s| s.reset(0));
        self.notify();
        if !logged_in {
            tracing::debug!(ep_id, aid, "interactions: pgc logged out, no state read");
            return;
        }
        let client = self.client.clone();
        self.request(
            "pgc_web_info",
            async move { client.pgc_episode_web_info(ep_id).await },
            move |this, result| {
                match result {
                    Ok(info) => {
                        tracing::debug!(
                            ep_id = info.ep_id,
                            like = info.community.like,
                            coin = info.community.coin,
                            favorite = info.community.favorite,
                            limit = info.community.coin_limit(),
                            "interactions: pgc state loaded"
                        );
                        this.model.borrow_mut().ready_pgc(Some(&info));
                    }
                    Err(Failure::Api(bili_api::Error::NotLoggedIn)) => {
                        tracing::debug!("interactions: pgc state read says logged out");
                        this.model.borrow_mut().logged_out();
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "interactions: pgc state read failed");
                        this.model.borrow_mut().ready_pgc(None);
                    }
                }
                this.notify();
            },
        );
    }

    /// Detail page gone or unplayable PGC episode: drop late answers, target,
    /// and open dialogs while keeping render subscriptions alive.
    pub fn suspend(&self) {
        self.bump();
        self.close_dialog();
        *self.target.borrow_mut() = InteractTarget::None;
        *self.model.borrow_mut() = InteractModel::new(&VideoStat::default(), 0, false);
        self.update_season(|s| s.reset(0));
        self.notify();
    }

    pub fn teardown(&self) {
        self.bump();
        self.close_dialog();
        self.subscribers.borrow_mut().clear();
    }

    /// Like or unlike. `announce` toasts the result on success (keyboard
    /// shortcut); failures always toast.
    pub fn like(self: &Rc<Self>, announce: bool) {
        let aid = self.aid();
        if aid == 0 {
            return;
        }
        // The state read can find the session gone (`-101`) while the
        // cookie is still there; `q` must still say so.
        if self.model.borrow().status() == Status::LoggedOut {
            self.toast("请先登录");
            return;
        }
        if !self.model.borrow_mut().begin(Op::Like) {
            return;
        }
        let target = !self.model.borrow().liked();
        self.notify();
        let client = self.client.clone();
        self.request(
            "like",
            async move { client.archive_like(aid, target).await },
            move |this, result| match result {
                Ok(()) => {
                    tracing::debug!(aid = this.aid(), liked = target, "interactions: like ok");
                    this.model.borrow_mut().apply_like(target);
                    this.notify();
                    if announce {
                        this.toast(if target {
                            "已点赞"
                        } else {
                            "已取消点赞"
                        });
                    }
                }
                Err(e) => this.failed(Op::Like, &e),
            },
        );
    }

    /// One-tap triple (long press). Re-reads the state afterwards to
    /// reconcile what the server actually did.
    pub fn triple(self: &Rc<Self>) {
        if self.aid() == 0 {
            return;
        }
        if !self.logged_in() || self.model.borrow().status() == Status::LoggedOut {
            self.toast("请先登录");
            return;
        }
        if self.model.borrow().all_done() {
            self.toast("已经三连过了");
            return;
        }
        if !self.model.borrow_mut().begin(Op::Triple) {
            return;
        }
        self.notify();
        let client = self.client.clone();
        let target = self.target.borrow().clone();
        self.request(
            "triple",
            async move {
                match target {
                    InteractTarget::Archive { aid, bvid } => client.like_triple(aid, &bvid).await,
                    InteractTarget::Pgc { ep_id, .. } => client.pgc_like_triple(ep_id).await,
                    InteractTarget::None => Err(bili_api::Error::NotLoggedIn),
                }
            },
            |this, result| match result {
                Ok(r) => {
                    tracing::debug!(
                        aid = this.aid(),
                        like = r.like,
                        coin = r.coin,
                        fav = r.fav,
                        multiply = r.multiply,
                        "interactions: triple ok"
                    );
                    this.model.borrow_mut().apply_triple(&r);
                    this.notify();
                    this.toast(&triple_summary(&r));
                    this.reconcile();
                }
                Err(e) => this.failed(Op::Triple, &e),
            },
        );
    }

    /// Entry point for the coin dialog (button and `W`). Logged out or
    /// already at the limit toasts instead of opening.
    pub fn open_coin(self: &Rc<Self>) {
        if self.aid() == 0 {
            return;
        }
        if !self.logged_in() {
            self.toast("请先登录");
            return;
        }
        let model = self.model();
        if model.status() == Status::LoggedOut {
            self.toast("请先登录");
            return;
        }
        if model.status() != Status::Ready {
            tracing::debug!(aid = self.aid(), "coin dialog: state not loaded yet");
            return;
        }
        if model.coins_left() == 0 {
            self.toast("已投满");
            return;
        }
        if !model.can(Op::Coin) {
            tracing::debug!(aid = self.aid(), "coin dialog: busy");
            return;
        }
        tracing::debug!(aid = self.aid(), "coin dialog opened");
        crate::interact_dialogs::present_coin(self);
    }

    /// Entry point for the favourite dialog (button and `E`).
    pub fn open_fav(self: &Rc<Self>) {
        if self.aid() == 0 {
            return;
        }
        if !self.logged_in() {
            self.toast("请先登录");
            return;
        }
        let model = self.model();
        if model.status() == Status::LoggedOut {
            self.toast("请先登录");
            return;
        }
        if !model.can(Op::Fav) {
            tracing::debug!(aid = self.aid(), status = ?model.status(), "fav dialog: not ready or busy");
            return;
        }
        tracing::debug!(aid = self.aid(), "fav dialog opened");
        crate::interact_dialogs::present_fav(self);
    }

    /// Give `n` coins (from the coin dialog). Out-of-range `n` sends
    /// nothing.
    pub fn submit_coin(self: &Rc<Self>, n: u32, select_like: bool) {
        let left = self.model.borrow().coins_left();
        if n == 0 || n > left {
            if left == 0 {
                self.toast("已投满");
            }
            tracing::debug!(n, left, "interactions: coin count out of range, no request");
            return;
        }
        let Ok(multiply) = u8::try_from(n) else {
            return;
        };
        if !self.model.borrow_mut().begin(Op::Coin) {
            return;
        }
        self.notify();
        let client = self.client.clone();
        let aid = self.aid();
        self.request(
            "coin",
            async move { client.coin_add(aid, multiply, select_like).await },
            move |this, result| match result {
                Ok(r) => {
                    tracing::debug!(
                        aid = this.aid(),
                        n,
                        liked = r.liked,
                        "interactions: coin ok"
                    );
                    this.model.borrow_mut().apply_coin(n, r.liked);
                    this.notify();
                    this.toast(if r.liked {
                        "投币成功，已点赞"
                    } else {
                        "投币成功"
                    });
                }
                Err(e) => this.failed(Op::Coin, &e),
            },
        );
    }

    /// Move the archive into `add` and out of `del` folders (from the
    /// favourite dialog). `faved_after` = at least one folder still ticked.
    /// No difference sends nothing.
    pub fn submit_fav(self: &Rc<Self>, add: Vec<i64>, del: Vec<i64>, faved_after: bool) {
        let aid = self.aid();
        if aid == 0 {
            return;
        }
        if add.is_empty() && del.is_empty() {
            tracing::debug!(aid, "interactions: fav unchanged, no request");
            return;
        }
        if !self.model.borrow_mut().begin(Op::Fav) {
            return;
        }
        let was_faved = self.model.borrow().faved();
        let is_pgc = self.is_pgc();
        self.notify();
        let client = self.client.clone();
        let (n_add, n_del) = (add.len(), del.len());
        self.request(
            "fav",
            async move {
                if is_pgc {
                    client.pgc_fav_deal(aid, &add, &del).await
                } else {
                    client.fav_deal(aid, &add, &del).await
                }
            },
            move |this, result| match result {
                Ok(()) => {
                    tracing::debug!(
                        aid = this.aid(),
                        add = n_add,
                        del = n_del,
                        faved = faved_after,
                        "interactions: fav ok"
                    );
                    this.model.borrow_mut().apply_fav(faved_after);
                    this.notify();
                    this.toast(match (was_faved, faved_after) {
                        (false, true) => "已收藏",
                        (true, false) => "已取消收藏",
                        _ => "收藏夹已更新",
                    });
                }
                Err(e) => this.failed(Op::Fav, &e),
            },
        );
    }

    /// Subscribe to / unsubscribe from the current archive's season (the
    /// parts panel's season row). No confirm; the button is greyed out
    /// until the answer. A switch to another season drops the answer from
    /// the button (the write itself still reaches `on_changed`).
    pub fn toggle_season_subscription(self: &Rc<Self>, on_changed: Option<OnSubscriptionChanged>) {
        if self.is_pgc() || self.aid() == 0 {
            return;
        }
        if !self.logged_in() {
            self.toast("请先登录");
            return;
        }
        let Some((season_id, subscribe, epoch)) = self.update_season(SeasonSub::begin) else {
            return;
        };
        self.notify();
        let client = self.client.clone();
        let target = SubTarget::Season(season_id);
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { target.write(&client, subscribe).await }).await;
            let ok = matches!(result, Ok(Ok(())));
            let Some(this) = weak.upgrade() else {
                if ok && let Some(cb) = on_changed {
                    cb(target, subscribe);
                }
                return;
            };
            let applied = this.update_season(|season| season.finish(epoch, ok));
            if applied {
                this.notify();
            }
            match result {
                Ok(Ok(())) => {
                    tracing::debug!(
                        season_id,
                        subscribe,
                        applied,
                        "interactions: season subscription ok"
                    );
                    this.toast(subscribed_toast(subscribe));
                    if let Some(cb) = on_changed {
                        cb(target, subscribe);
                    }
                }
                Ok(Err(e)) => {
                    tracing::debug!(season_id, error = %e, "interactions: season subscription failed");
                    this.toast(&subscribe_error_text(&e));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "interactions: season subscription join failed");
                    this.toast("后台任务失败");
                }
            }
        });
    }

    fn reconcile(self: &Rc<Self>) {
        let writes_at = self.model.borrow().writes();
        let client = self.client.clone();
        match self.target.borrow().clone() {
            InteractTarget::None => {}
            InteractTarget::Archive { aid, bvid } => {
                self.request(
                    "relation",
                    async move { client.archive_relation(aid, &bvid).await },
                    move |this, result| match result {
                        Ok(relation) => {
                            let applied = this.model.borrow_mut().reconcile(&relation, writes_at);
                            tracing::debug!(applied, "interactions: reconciled after triple");
                            if applied {
                                this.notify();
                            }
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, "interactions: reconcile read failed");
                        }
                    },
                );
            }
            InteractTarget::Pgc { ep_id, .. } => {
                self.request(
                    "pgc_web_info",
                    async move { client.pgc_episode_web_info(ep_id).await },
                    move |this, result| match result {
                        Ok(info) => {
                            let applied = this.model.borrow_mut().reconcile_pgc(&info, writes_at);
                            tracing::debug!(applied, "interactions: pgc reconciled after triple");
                            if applied {
                                this.notify();
                            }
                        }
                        Err(e) => {
                            tracing::debug!(error = %e, "interactions: pgc reconcile read failed");
                        }
                    },
                );
            }
        }
    }

    fn failed(&self, op: Op, failure: &Failure) {
        tracing::debug!(op = op.name(), error = %failure, "interactions: write failed");
        self.model.borrow_mut().fail(op);
        self.notify();
        self.toast(&failure.text());
    }

    /// Run `fut` on the tokio runtime; `done` runs on the main thread only
    /// if this archive is still current.
    fn request<T, F>(
        self: &Rc<Self>,
        what: &'static str,
        fut: F,
        done: impl FnOnce(&Rc<Self>, Result<T, Failure>) + 'static,
    ) where
        T: Send + 'static,
        F: Future<Output = bili_api::Result<T>> + Send + 'static,
    {
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let joined = runtime::spawn(fut).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.generation.get() != generation {
                tracing::debug!(op = what, "interactions: late response dropped");
                return;
            }
            let result = match joined {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(Failure::Api(e)),
                Err(e) => {
                    tracing::warn!(op = what, error = %e, "interactions: task join failed");
                    Err(Failure::Join)
                }
            };
            done(&this, result);
        });
    }

    fn bump(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// Close the open coin / favourite dialog, if any.
    pub fn close_dialog(&self) {
        let closer = self.dialog_closer.borrow_mut().take();
        if let Some(close) = closer {
            close();
        }
    }

    /// Test hook: the relation read for season `id` answered `subscribed`,
    /// through the same state update and `notify` as [`Self::reset`].
    #[cfg(test)]
    pub(crate) fn test_season_read(&self, id: i64, subscribed: bool) {
        self.update_season(|season| {
            season.reset(id);
            let stamp = season.read_stamp();
            season.apply_read(stamp, subscribed);
        });
        self.notify();
    }

    fn notify(&self) {
        let model = self.model();
        let alive: Vec<Rc<Subscriber>> = {
            let mut subs = self.subscribers.borrow_mut();
            subs.retain(|w| w.strong_count() > 0);
            subs.iter().filter_map(Weak::upgrade).collect()
        };
        for f in alive {
            f(&model);
        }
    }
}

/// Why a request produced no value.
enum Failure {
    Api(bili_api::Error),
    Join,
}

impl Failure {
    fn text(&self) -> String {
        match self {
            Self::Api(e) => error_text(e),
            Self::Join => "后台任务失败".to_owned(),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Api(e) => e.fmt(f),
            Self::Join => f.write_str("background task failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscribe_button::SubscribeState;

    fn stat(like: u64, coin: u64, favorite: u64) -> VideoStat {
        VideoStat {
            like,
            coin,
            favorite,
            ..VideoStat::default()
        }
    }

    fn ready(copyright: u8, rel: ArchiveRelation) -> InteractModel {
        let mut m = InteractModel::new(&stat(10, 20, 30), copyright, true);
        m.ready(Some(&rel));
        m
    }

    fn api(code: i64, message: &str) -> bili_api::Error {
        bili_api::Error::Api {
            op: "coin_add",
            code,
            message: message.to_owned(),
        }
    }

    fn known_season(id: i64, subscribed: bool) -> SeasonSub {
        let mut season = SeasonSub::default();
        season.reset(id);
        let stamp = season.read_stamp();
        assert!(season.apply_read(stamp, subscribed));
        season
    }

    #[test]
    fn season_sub_same_season_keeps_a_known_state() {
        let mut season = known_season(7, true);
        season.reset(7);
        assert_eq!(season.model().state(), SubscribeState::On, "next episode");

        // A running write survives the switch too, and its answer lands.
        let (id, target, epoch) = season.begin().expect("known and idle");
        assert_eq!((id, target), (7, false));
        season.reset(7);
        assert!(season.model().busy());
        assert!(season.finish(epoch, true));
        assert_eq!(season.model().state(), SubscribeState::Off);
    }

    #[test]
    fn season_sub_other_season_or_none_starts_unknown() {
        let mut season = known_season(7, true);
        season.reset(8);
        assert_eq!((season.id(), season.model().known()), (8, false));
        assert!(season.begin().is_none(), "nothing to toggle while unknown");

        let mut season = known_season(7, true);
        season.reset(0);
        assert_eq!((season.id(), season.model().known()), (0, false));
        season.reset(7);
        assert!(!season.model().known(), "unknown again after leaving it");

        // Unknown stays unknown on the same season until a read answers.
        let mut season = SeasonSub::default();
        season.reset(7);
        season.reset(7);
        assert!(!season.model().known());

        let mut season = known_season(7, false);
        season.logged_out();
        assert!(!season.model().known());
    }

    #[test]
    fn season_sub_late_read_does_not_overwrite_a_later_write() {
        // Same season kept from the previous episode; the new episode's
        // read is sent, then the user unsubscribes before it answers.
        let mut season = known_season(7, true);
        season.reset(7);
        let stamp = season.read_stamp();
        let (_, target, epoch) = season.begin().expect("idle");
        assert!(!target);
        assert!(
            !season.apply_read(stamp, true),
            "read sent before the write, answered while it runs"
        );
        assert!(season.finish(epoch, true));
        assert!(
            !season.apply_read(stamp, true),
            "read sent before the write, answered after it"
        );
        assert_eq!(season.model().state(), SubscribeState::Off);

        // A read sent after the write applies.
        let stamp = season.read_stamp();
        assert!(season.apply_read(stamp, true));
        assert_eq!(season.model().state(), SubscribeState::On);

        // Next episode while a write runs: its read may predate the write
        // on the server, so it is not applied even after the write lands.
        let (_, target, epoch) = season.begin().expect("idle");
        assert!(!target);
        season.reset(7);
        let stamp = season.read_stamp();
        assert!(season.finish(epoch, true));
        assert!(
            !season.apply_read(stamp, true),
            "read sent while the write ran, answered after it"
        );
        assert_eq!(season.model().state(), SubscribeState::Off);
    }

    #[test]
    fn season_sub_drops_a_write_answer_from_another_season() {
        let mut season = known_season(7, false);
        let (_, target, epoch) = season.begin().expect("idle");
        assert!(target);
        season.reset(8);
        season.reset(7);
        assert!(!season.finish(epoch, true), "the state was dropped since");
        assert!(!season.model().known() && !season.model().busy());

        // A read for a season-less archive applies nothing.
        let mut season = SeasonSub::default();
        season.reset(0);
        let stamp = season.read_stamp();
        assert!(!season.apply_read(stamp, true));
        assert!(season.begin().is_none());
    }

    #[test]
    fn season_sub_failed_write_keeps_state() {
        let mut season = known_season(7, true);
        let (_, _, epoch) = season.begin().expect("idle");
        assert!(season.finish(epoch, false));
        assert_eq!(
            (season.model().state(), season.model().busy()),
            (SubscribeState::On, false)
        );
    }

    #[test]
    fn coin_limit_follows_copyright() {
        let none = ArchiveRelation::default();
        assert_eq!(ready(1, none.clone()).coin_limit(), 2);
        assert_eq!(ready(0, none.clone()).coin_limit(), 2);
        assert_eq!(ready(3, none.clone()).coin_limit(), 2);
        assert_eq!(ready(2, none).coin_limit(), 1);
    }

    #[test]
    fn coins_left_subtracts_given_and_floors_at_zero() {
        let rel = |coin| ArchiveRelation {
            coin,
            ..ArchiveRelation::default()
        };
        assert_eq!(ready(1, rel(0)).coins_left(), 2);
        assert_eq!(ready(1, rel(1)).coins_left(), 1);
        assert_eq!(ready(1, rel(2)).coins_left(), 0);
        assert_eq!(ready(2, rel(1)).coins_left(), 0);
        assert_eq!(ready(2, rel(5)).coins_left(), 0);
        assert!(!ready(1, rel(2)).can(Op::Coin));
    }

    #[test]
    fn coin_limit_keeps_button_pressable_without_allowing_writes() {
        for (copyright, coin) in [(1, 2), (2, 1), (2, 5)] {
            let m = ready(
                copyright,
                ArchiveRelation {
                    coin,
                    ..ArchiveRelation::default()
                },
            );
            assert_eq!(m.coins_left(), 0);
            assert!(m.can_press(Op::Coin));
            assert!(!m.can(Op::Coin));
        }
        let mut pgc = InteractModel::new_pgc(&stat(1, 2, 3), true);
        pgc.ready(None);
        pgc.apply_coin(1, false);
        assert_eq!(pgc.coins_left(), 0);
        assert!(pgc.can_press(Op::Coin));
        assert!(!pgc.can(Op::Coin));
    }

    #[test]
    fn can_press_respects_individual_and_triple_busy_states() {
        let mut m = ready(1, ArchiveRelation::default());
        for op in [Op::Like, Op::Coin, Op::Fav] {
            assert!(m.begin(op));
            assert!(!m.can_press(op));
            assert!(!m.can_press(Op::Triple));
            m.fail(op);
            assert!(m.can_press(op));
        }
        assert!(m.begin(Op::Triple));
        for op in [Op::Like, Op::Coin, Op::Fav, Op::Triple] {
            assert!(!m.can_press(op));
        }
    }

    #[test]
    fn logged_out_and_loading_allow_nothing() {
        let out = InteractModel::new(&stat(1, 2, 3), 1, false);
        assert_eq!(out.status(), Status::LoggedOut);
        let loading = InteractModel::new(&stat(1, 2, 3), 1, true);
        assert_eq!(loading.status(), Status::Loading);
        for op in [Op::Like, Op::Coin, Op::Fav, Op::Triple] {
            assert!(!out.can(op) && !out.can_press(op));
            assert!(!loading.can(op) && !loading.can_press(op));
        }
        assert_eq!(out.like_count(), 1);
    }

    #[test]
    fn failed_read_shows_not_done_and_stays_usable() {
        let mut m = InteractModel::new(&stat(1, 2, 3), 1, true);
        m.ready(None);
        assert_eq!(m.status(), Status::Ready);
        assert!(!m.liked() && m.coins() == 0 && !m.faved());
        assert!(m.can(Op::Like) && m.can(Op::Coin) && m.can(Op::Fav) && m.can(Op::Triple));
    }

    #[test]
    fn like_toggles_count() {
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Like));
        assert!(m.is_busy(Op::Like) && !m.can(Op::Like));
        m.apply_like(true);
        assert!(m.liked() && m.like_count() == 11 && !m.is_busy(Op::Like));
        assert!(m.begin(Op::Like));
        m.apply_like(false);
        assert!(!m.liked() && m.like_count() == 10);
    }

    #[test]
    fn coin_adds_and_bundled_like_counts_once() {
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Coin));
        m.apply_coin(1, true);
        assert_eq!(
            (m.coins(), m.coin_count(), m.liked(), m.like_count()),
            (1, 21, true, 11)
        );
        assert!(m.begin(Op::Coin));
        m.apply_coin(1, true);
        assert_eq!((m.coins(), m.coin_count(), m.like_count()), (2, 22, 11));
        assert_eq!(m.coins_left(), 0);
    }

    #[test]
    fn fav_count_moves_only_on_transitions() {
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Fav));
        m.apply_fav(true);
        assert_eq!((m.faved(), m.fav_count()), (true, 31));
        assert!(m.begin(Op::Fav));
        m.apply_fav(true); // moved between folders, still faved
        assert_eq!((m.faved(), m.fav_count()), (true, 31));
        assert!(m.begin(Op::Fav));
        m.apply_fav(false);
        assert_eq!((m.faved(), m.fav_count()), (false, 30));
    }

    #[test]
    fn triple_blocks_everything_and_needs_all_idle() {
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Like));
        assert!(!m.can(Op::Triple));
        assert!(!m.begin(Op::Triple));
        assert!(m.can(Op::Coin), "other items stay independent");
        m.fail(Op::Like);
        assert!(m.begin(Op::Triple));
        for op in [Op::Like, Op::Coin, Op::Fav, Op::Triple] {
            assert!(!m.can(op), "{op:?}");
        }
        m.fail(Op::Triple);
        assert!(m.can(Op::Like));
    }

    #[test]
    fn triple_partial_success_uses_returned_multiply() {
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Triple));
        m.apply_triple(&TripleResult {
            like: true,
            coin: true,
            fav: false,
            multiply: 1,
        });
        assert!(!m.is_busy(Op::Triple));
        assert_eq!((m.liked(), m.like_count()), (true, 11));
        assert_eq!((m.coins(), m.coin_count()), (1, 21));
        assert_eq!((m.faved(), m.fav_count()), (false, 30));
    }

    #[test]
    fn triple_does_not_double_count_done_items() {
        let mut m = ready(
            1,
            ArchiveRelation {
                like: true,
                coin: 2,
                favorite: false,
                season_fav: false,
            },
        );
        assert!(m.begin(Op::Triple));
        m.apply_triple(&TripleResult {
            like: true,
            coin: true,
            fav: true,
            multiply: 2,
        });
        assert_eq!(m.like_count(), 10);
        assert_eq!((m.coins(), m.coin_count()), (2, 20));
        assert_eq!((m.faved(), m.fav_count()), (true, 31));
        assert!(m.all_done());
    }

    #[test]
    fn reconcile_only_raises_unless_a_write_started() {
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Triple));
        m.apply_triple(&TripleResult {
            like: true,
            coin: true,
            fav: true,
            multiply: 2,
        });
        let at = m.writes();
        // The read right after a triple lags: like / coin not there yet.
        let stale = ArchiveRelation {
            like: false,
            coin: 0,
            favorite: true,
            season_fav: false,
        };
        let mut later = m.clone();
        assert!(later.begin(Op::Like));
        later.fail(Op::Like);
        assert!(
            !later.reconcile(&stale, at),
            "write after the read was sent"
        );
        assert!(m.reconcile(&stale, at));
        assert_eq!((m.liked(), m.like_count()), (true, 11));
        assert_eq!((m.coins(), m.coin_count()), (2, 22));
        assert_eq!((m.faved(), m.fav_count()), (true, 31));

        // Triple reported no coin, but the read shows one already given.
        let mut m = ready(1, ArchiveRelation::default());
        assert!(m.begin(Op::Triple));
        m.apply_triple(&TripleResult {
            like: true,
            coin: false,
            fav: true,
            multiply: 0,
        });
        let at = m.writes();
        let rel = ArchiveRelation {
            like: true,
            coin: 1,
            favorite: true,
            season_fav: false,
        };
        assert!(m.reconcile(&rel, at));
        assert_eq!((m.coins(), m.coin_count()), (1, 21));
    }

    #[test]
    fn triple_summary_lists_reported_items() {
        let r = TripleResult {
            like: true,
            coin: true,
            fav: true,
            multiply: 2,
        };
        assert_eq!(triple_summary(&r), "三连完成：点赞、投币 2 枚、收藏");
        let r = TripleResult {
            like: true,
            ..TripleResult::default()
        };
        assert_eq!(triple_summary(&r), "三连完成：点赞");
        assert_eq!(
            triple_summary(&TripleResult::default()),
            "三连没有完成任何一项"
        );
    }

    #[test]
    fn error_text_covers_the_r7_list() {
        use bili_api::Error;
        assert_eq!(error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(
            error_text(&Error::CsrfInvalid { op: "x" }),
            "登录已过期，请重新登录"
        );
        assert_eq!(
            error_text(&Error::RateLimited { op: "x" }),
            "请求过于频繁，请稍后再试"
        );
        assert_eq!(
            error_text(&Error::RiskVerification { op: "x" }),
            "触发 B 站风控，请稍后再试"
        );
        assert_eq!(error_text(&api(-104, "x")), "硬币不足");
        assert_eq!(error_text(&api(34002, "x")), "不能给自己的视频投币");
        assert_eq!(error_text(&api(34004, "x")), "投币太快，请稍后再试");
        assert_eq!(error_text(&api(34005, "x")), "已达到投币上限");
        assert_eq!(error_text(&api(10003, "稿件不存在")), "稿件不存在");
        assert!(error_text(&api(10003, " ")).contains("10003"));
    }

    #[test]
    fn article_error_text_names_the_article() {
        assert_eq!(article_error_text(&api(34002, "x")), "不能给自己的专栏投币");
        assert_eq!(article_error_text(&api(34003, "x")), "投币数量不合法");
        assert_eq!(article_error_text(&api(34005, "x")), "你已经投过币咯");
        assert_eq!(article_error_text(&api(-104, "x")), "硬币不足");
        assert_eq!(
            article_error_text(&bili_api::Error::NotLoggedIn),
            "请先登录"
        );
        assert_eq!(article_error_text(&api(65006, " 已赞过 ")), "已赞过");
    }

    #[test]
    fn pgc_model_coin_limit_fallback_and_reconcile() {
        use bili_api::{PgcEpisodeCommunity, PgcEpisodeStat};

        let fallback = stat(5, 6, 7);
        let out = InteractModel::new_pgc(&fallback, false);
        assert_eq!(out.status(), Status::LoggedOut);
        assert_eq!(out.coin_limit(), 1);
        assert_eq!(
            (out.like_count(), out.coin_count(), out.fav_count()),
            (5, 6, 7)
        );
        assert!(!out.can(Op::Like) && !out.can(Op::Coin) && !out.can(Op::Fav));

        let mut loading = InteractModel::new_pgc(&fallback, true);
        assert_eq!(loading.status(), Status::Loading);
        assert_eq!(loading.coin_limit(), 1);

        let ep_info = PgcEpisodeWebInfo {
            ep_id: 3001,
            stat: PgcEpisodeStat {
                like: 100,
                coin: 20,
                favorite: 30,
                ..PgcEpisodeStat::default()
            },
            community: PgcEpisodeCommunity {
                like: false,
                coin: 0,
                favorite: false,
                is_original: true,
            },
        };
        loading.ready_pgc(Some(&ep_info));
        assert_eq!(loading.status(), Status::Ready);
        assert_eq!(loading.coin_limit(), 2);
        assert_eq!(
            (
                loading.like_count(),
                loading.coin_count(),
                loading.fav_count()
            ),
            (100, 20, 30)
        );
        assert!(loading.begin(Op::Triple));
        loading.apply_triple(&TripleResult {
            like: true,
            coin: true,
            fav: false,
            multiply: 1,
        });
        assert_eq!((loading.liked(), loading.like_count()), (true, 101));
        assert_eq!((loading.coins(), loading.coin_count()), (1, 21));
        assert_eq!((loading.faved(), loading.fav_count()), (false, 30));

        let writes_at = loading.writes();
        let later_read = PgcEpisodeWebInfo {
            ep_id: 3001,
            stat: ep_info.stat.clone(),
            community: PgcEpisodeCommunity {
                like: false,
                coin: 2,
                favorite: true,
                is_original: false,
            },
        };
        assert!(loading.reconcile_pgc(&later_read, writes_at));
        assert!(loading.liked() && loading.faved());
        assert_eq!((loading.coins(), loading.coin_count()), (2, 22));
        assert_eq!(loading.coin_limit(), 1);

        // Stale write count drops reconcile.
        let mut moved = loading.clone();
        assert!(moved.begin(Op::Like));
        moved.fail(Op::Like);
        assert!(!moved.reconcile_pgc(&later_read, writes_at));

        // Failed read stays usable with conservative 1-coin cap.
        let mut failed = InteractModel::new_pgc(&fallback, true);
        failed.ready_pgc(None);
        assert_eq!(failed.status(), Status::Ready);
        assert_eq!(failed.coin_limit(), 1);
        assert!(failed.can(Op::Coin) && failed.can(Op::Like) && failed.can(Op::Fav));
    }
}
