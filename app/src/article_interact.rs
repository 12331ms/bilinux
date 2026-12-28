//! Article reader coin / favourite (PRD R4 / R5): a pure [`ArticleModel`]
//! plus the [`ArticleInteract`] controller that owns the requests,
//! generation checks, subscribers, toasts and the coin dialog. Likes and
//! reposts are the opus's [`crate::dyn_interact::DynState`], shared with
//! the feed cards; they are not here.
//!
//! Same rules as the video page:
//! no optimistic updates — a write marks its item busy and only the
//! server's answer changes the state; failures clear busy and toast.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

use bili_api::{ARTICLE_COIN_MAX, ArticleDetail, ArticleRelation, Client};
use gtk4::prelude::*;
use libadwaita as adw;

use crate::interact::{Status, article_error_text};
use crate::interact_dialogs::{self, CoinHost};
use crate::runtime;

/// One write on the current article.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArticleOp {
    Coin,
    Fav,
}

impl ArticleOp {
    fn name(self) -> &'static str {
        match self {
            Self::Coin => "coin",
            Self::Fav => "fav",
        }
    }
}

/// The viewer's coin / favourite state on one article plus the displayed
/// counts (opus/detail stats adjusted by confirmed writes) and read count
/// (`article_viewinfo`, available anonymously).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleModel {
    status: Status,
    coins: u32,
    faved: bool,
    coin_count: u64,
    fav_count: u64,
    view: u64,
    /// The article has an opus id (the favourite toggle needs it).
    has_opus: bool,
    coin_busy: bool,
    fav_busy: bool,
}

impl Default for ArticleModel {
    fn default() -> Self {
        Self::new(0, 0, false, false)
    }
}

impl ArticleModel {
    pub fn new(coin_count: u64, fav_count: u64, logged_in: bool, has_opus: bool) -> Self {
        Self {
            status: if logged_in {
                Status::Loading
            } else {
                Status::LoggedOut
            },
            coins: 0,
            faved: false,
            coin_count,
            fav_count,
            view: 0,
            has_opus,
            coin_busy: false,
            fav_busy: false,
        }
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn coins(&self) -> u32 {
        self.coins
    }

    pub fn faved(&self) -> bool {
        self.faved
    }

    pub fn coin_count(&self) -> u64 {
        self.coin_count
    }

    pub fn fav_count(&self) -> u64 {
        self.fav_count
    }

    pub fn view(&self) -> u64 {
        self.view
    }

    pub fn set_view(&mut self, view: u64) {
        self.view = view;
    }

    pub fn has_opus(&self) -> bool {
        self.has_opus
    }

    /// Every article takes at most [`ARTICLE_COIN_MAX`] coins.
    pub fn coins_left(&self) -> u32 {
        ARTICLE_COIN_MAX.saturating_sub(self.coins)
    }

    pub fn is_busy(&self, op: ArticleOp) -> bool {
        match op {
            ArticleOp::Coin => self.coin_busy,
            ArticleOp::Fav => self.fav_busy,
        }
    }

    /// The button may be pressed: state known, not busy (and an opus id
    /// for the favourite). A coin press at the limit toasts instead of
    /// opening, so the limit is not part of this.
    pub fn can_press(&self, op: ArticleOp) -> bool {
        self.status == Status::Ready
            && !self.is_busy(op)
            && (op == ArticleOp::Coin || self.has_opus)
    }

    /// Whether `op` may start a request now (coins also need room).
    pub fn can(&self, op: ArticleOp) -> bool {
        self.can_press(op) && (op == ArticleOp::Fav || self.coins_left() > 0)
    }

    /// Mark `op` busy if it may start; `false` leaves the model unchanged.
    pub fn begin(&mut self, op: ArticleOp) -> bool {
        if !self.can(op) {
            return false;
        }
        self.set_busy(op, true);
        true
    }

    pub fn fail(&mut self, op: ArticleOp) {
        self.set_busy(op, false);
    }

    fn set_busy(&mut self, op: ArticleOp, on: bool) {
        match op {
            ArticleOp::Coin => self.coin_busy = on,
            ArticleOp::Fav => self.fav_busy = on,
        }
    }

    /// `viewinfo` finished. `None` (the read failed) shows everything as
    /// not done and keeps the buttons usable. Counts stay opus/detail's
    /// (viewinfo's favourite count disagrees with it); `view` is copied from
    /// viewinfo.
    pub fn ready(&mut self, relation: Option<&ArticleRelation>) {
        let relation = relation.copied().unwrap_or_default();
        self.status = Status::Ready;
        self.coins = relation.coins.min(ARTICLE_COIN_MAX);
        self.faved = relation.faved;
        self.view = relation.view;
    }

    /// The session turned out to be gone (`-101` on the state read).
    pub fn logged_out(&mut self) {
        self.status = Status::LoggedOut;
        self.coin_busy = false;
        self.fav_busy = false;
    }

    /// Server-confirmed coin add of `n`.
    pub fn apply_coin(&mut self, n: u32) {
        self.coin_busy = false;
        let n = n.min(self.coins_left());
        self.coins += n;
        self.coin_count = self.coin_count.saturating_add(u64::from(n));
    }

    /// Server-confirmed favourite (`true`) or removal.
    pub fn apply_fav(&mut self, faved: bool) {
        self.fav_busy = false;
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

/// Render callback registered with [`ArticleInteract::subscribe`].
pub type ArticleSubscriber = dyn Fn(&ArticleModel);

/// Requests and state for the article shown. Every response carries the
/// generation it was sent under; [`ArticleInteract::reset`],
/// [`ArticleInteract::detach`] and [`ArticleInteract::teardown`] bump it so
/// late answers are dropped.
pub struct ArticleInteract {
    client: Client,
    toasts: adw::ToastOverlay,
    generation: Cell<u32>,
    cv: Cell<u64>,
    /// Author mid (`upid` of the coin request).
    upid: Cell<i64>,
    opus_id: RefCell<String>,
    model: RefCell<ArticleModel>,
    subscribers: RefCell<Vec<Weak<ArticleSubscriber>>>,
    /// Closes the open coin dialog (set by the dialog while shown).
    dialog_closer: RefCell<Option<Box<dyn Fn()>>>,
}

impl ArticleInteract {
    pub fn new(client: Client, toasts: adw::ToastOverlay) -> Rc<Self> {
        Rc::new(Self {
            client,
            toasts,
            generation: Cell::new(0),
            cv: Cell::new(0),
            upid: Cell::new(0),
            opus_id: RefCell::new(String::new()),
            model: RefCell::new(ArticleModel::default()),
            subscribers: RefCell::new(Vec::new()),
            dialog_closer: RefCell::new(None),
        })
    }

    /// A snapshot of the current state.
    pub fn model(&self) -> ArticleModel {
        self.model.borrow().clone()
    }

    pub fn logged_in(&self) -> bool {
        self.client.has_cookie("bili_jct")
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    /// Register a render callback; it is called now and on every change.
    /// Only a weak reference is kept: dropping the `Rc` unsubscribes.
    pub fn subscribe(&self, f: &Rc<ArticleSubscriber>) {
        self.subscribers.borrow_mut().push(Rc::downgrade(f));
        let model = self.model();
        f(&model);
    }

    #[cfg(test)]
    pub fn apply_view_for_test(&self, view: u64) {
        self.model.borrow_mut().set_view(view);
        self.notify();
    }

    /// A newly loaded article: drop late answers and the dialog, then read
    /// `article_viewinfo(cv)` once (when `cv > 0`). When logged out, only the
    /// read count (`view`) is merged and buttons stay `Status::LoggedOut`.
    pub fn reset(self: &Rc<Self>, detail: &ArticleDetail) {
        self.detach();
        self.cv.set(detail.cv);
        self.upid.set(detail.author.mid);
        *self.opus_id.borrow_mut() = detail.opus_id.clone();
        let logged_in = self.logged_in();
        *self.model.borrow_mut() = ArticleModel::new(
            detail.coin_count,
            detail.fav_count,
            logged_in,
            !detail.opus_id.trim().is_empty(),
        );
        self.notify();
        let cv = detail.cv;
        if cv == 0 {
            if logged_in {
                self.model.borrow_mut().ready(None);
                self.notify();
            }
            return;
        }
        let client = self.client.clone();
        let detail_liked = detail.stat.liked;
        self.request(
            "viewinfo",
            async move { client.article_viewinfo(cv).await },
            move |this, result| {
                if !logged_in {
                    match result {
                        Ok(rel) => {
                            tracing::debug!(
                                cv,
                                view = rel.view,
                                "article interact: anonymous view count loaded"
                            );
                            this.model.borrow_mut().set_view(rel.view);
                            this.notify();
                        }
                        Err(e) => {
                            tracing::debug!(
                                cv,
                                error = %e,
                                "article interact: anonymous viewinfo failed"
                            );
                        }
                    }
                    return;
                }
                match result {
                    Ok(rel) => {
                        // `liked` stays opus/detail's (the shared dynamic
                        // state); logged to check the two sources agree.
                        tracing::debug!(
                            cv,
                            coins = rel.coins,
                            faved = rel.faved,
                            liked = rel.liked,
                            detail_liked,
                            view = rel.view,
                            "article interact: state loaded"
                        );
                        this.model.borrow_mut().ready(Some(&rel));
                    }
                    Err(Failure::Api(bili_api::Error::NotLoggedIn)) => {
                        tracing::debug!("article interact: state read says logged out");
                        this.model.borrow_mut().logged_out();
                    }
                    Err(e) => {
                        // Buttons stay usable, everything shows as not done.
                        tracing::warn!(error = %e, "article interact: state read failed");
                        this.model.borrow_mut().ready(None);
                    }
                }
                this.notify();
            },
        );
    }

    /// The page reloads (or shows something else): drop late answers and
    /// the open dialog.
    pub fn detach(&self) {
        self.bump();
        self.close_dialog();
    }

    /// Page gone: drop late answers, subscribers and the dialog.
    pub fn teardown(&self) {
        self.detach();
        self.subscribers.borrow_mut().clear();
    }

    /// Coin button. At the limit toasts instead of opening.
    pub fn open_coin(self: &Rc<Self>) {
        let model = self.model();
        if !self.logged_in() || model.status() == Status::LoggedOut {
            self.toast("请先登录");
            return;
        }
        if model.status() != Status::Ready {
            tracing::debug!(cv = self.cv.get(), "article coin: state not loaded yet");
            return;
        }
        if model.coins_left() == 0 {
            self.toast("你已经投过币咯");
            return;
        }
        if !model.can(ArticleOp::Coin) {
            tracing::debug!(cv = self.cv.get(), "article coin: busy");
            return;
        }
        tracing::debug!(cv = self.cv.get(), "article coin dialog opened");
        interact_dialogs::present_coin(self);
    }

    /// Favourite button: add or remove.
    pub fn toggle_fav(self: &Rc<Self>) {
        if !self.logged_in() || self.model.borrow().status() == Status::LoggedOut {
            self.toast("请先登录");
            return;
        }
        if !self.model.borrow_mut().begin(ArticleOp::Fav) {
            return;
        }
        let target = !self.model.borrow().faved();
        self.notify();
        let client = self.client.clone();
        let opus_id = self.opus_id.borrow().clone();
        self.request(
            "fav",
            async move { client.article_fav(&opus_id, target).await },
            move |this, result| match result {
                Ok(()) => {
                    tracing::debug!(
                        cv = this.cv.get(),
                        faved = target,
                        "article interact: fav ok"
                    );
                    this.model.borrow_mut().apply_fav(target);
                    this.notify();
                    this.toast(if target {
                        "已收藏"
                    } else {
                        "已取消收藏"
                    });
                }
                Err(e) => this.failed(ArticleOp::Fav, &e),
            },
        );
    }

    fn give_coins(self: &Rc<Self>, n: u32) {
        let left = self.model.borrow().coins_left();
        if n == 0 || n > left {
            if left == 0 {
                self.toast("你已经投过币咯");
            }
            tracing::debug!(
                n,
                left,
                "article interact: coin count out of range, no request"
            );
            return;
        }
        let Ok(multiply) = u8::try_from(n) else {
            return;
        };
        if !self.model.borrow_mut().begin(ArticleOp::Coin) {
            return;
        }
        self.notify();
        let client = self.client.clone();
        let (cv, upid) = (self.cv.get(), self.upid.get());
        self.request(
            "coin",
            async move { client.article_coin(cv, upid, multiply).await },
            move |this, result| match result {
                Ok(()) => {
                    tracing::debug!(cv = this.cv.get(), n, "article interact: coin ok");
                    this.model.borrow_mut().apply_coin(n);
                    this.notify();
                    this.toast("投币成功");
                }
                Err(e) => this.failed(ArticleOp::Coin, &e),
            },
        );
    }

    fn failed(&self, op: ArticleOp, failure: &Failure) {
        tracing::debug!(op = op.name(), error = %failure, "article interact: write failed");
        self.model.borrow_mut().fail(op);
        self.notify();
        self.toast(&failure.text());
    }

    /// Run `fut` on the tokio runtime; `done` runs on the main thread only
    /// if this article is still current.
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
                tracing::debug!(op = what, "article interact: late response dropped");
                return;
            }
            let result = match joined {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(Failure::Api(e)),
                Err(e) => {
                    tracing::warn!(op = what, error = %e, "article interact: task join failed");
                    Err(Failure::Join)
                }
            };
            done(&this, result);
        });
    }

    fn bump(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    fn notify(&self) {
        let model = self.model();
        let alive: Vec<Rc<ArticleSubscriber>> = {
            let mut subs = self.subscribers.borrow_mut();
            subs.retain(|w| w.strong_count() > 0);
            subs.iter().filter_map(Weak::upgrade).collect()
        };
        for f in alive {
            f(&model);
        }
    }
}

impl CoinHost for ArticleInteract {
    fn client(&self) -> &Client {
        &self.client
    }

    fn generation(&self) -> u32 {
        self.generation.get()
    }

    fn parent_window(&self) -> Option<gtk4::Window> {
        self.toasts.root().and_downcast::<gtk4::Window>()
    }

    fn coins_left(&self) -> u32 {
        self.model.borrow().coins_left()
    }

    /// Articles have no bundled like.
    fn offer_like(&self) -> bool {
        false
    }

    fn submit_coin(self: &Rc<Self>, n: u32, _select_like: bool) {
        self.give_coins(n);
    }

    fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>) {
        *self.dialog_closer.borrow_mut() = closer;
    }

    fn close_dialog(&self) {
        let closer = self.dialog_closer.borrow_mut().take();
        if let Some(close) = closer {
            close();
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
            Self::Api(e) => article_error_text(e),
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

    fn ready(coins: u32, faved: bool) -> ArticleModel {
        let mut m = ArticleModel::new(20, 30, true, true);
        m.ready(Some(&ArticleRelation {
            coins,
            faved,
            ..ArticleRelation::default()
        }));
        m
    }

    #[test]
    fn coin_limit_is_two_and_left_floors_at_zero() {
        assert_eq!(ready(0, false).coins_left(), 2);
        assert_eq!(ready(1, false).coins_left(), 1);
        assert_eq!(ready(2, false).coins_left(), 0);
        // viewinfo is capped already; a larger value still floors.
        let mut m = ArticleModel::new(0, 0, true, true);
        m.ready(Some(&ArticleRelation {
            coins: 5,
            ..ArticleRelation::default()
        }));
        assert_eq!((m.coins(), m.coins_left()), (2, 0));
        assert!(m.can_press(ArticleOp::Coin), "press toasts at the limit");
        assert!(!m.can(ArticleOp::Coin));
    }

    #[test]
    fn coin_adds_up_to_the_limit() {
        let mut m = ready(0, false);
        assert!(m.begin(ArticleOp::Coin));
        assert!(m.is_busy(ArticleOp::Coin) && !m.can_press(ArticleOp::Coin));
        m.apply_coin(1);
        assert_eq!((m.coins(), m.coin_count(), m.coins_left()), (1, 21, 1));
        assert!(!m.is_busy(ArticleOp::Coin));
        assert!(m.begin(ArticleOp::Coin));
        m.apply_coin(2); // more than left: only what fits counts
        assert_eq!((m.coins(), m.coin_count(), m.coins_left()), (2, 22, 0));
        assert!(!m.begin(ArticleOp::Coin));
    }

    #[test]
    fn fav_toggle_moves_count_once() {
        let mut m = ready(0, false);
        assert!(m.begin(ArticleOp::Fav));
        m.apply_fav(true);
        assert_eq!((m.faved(), m.fav_count()), (true, 31));
        assert!(m.begin(ArticleOp::Fav));
        m.apply_fav(true); // already faved: no change
        assert_eq!((m.faved(), m.fav_count()), (true, 31));
        assert!(m.begin(ArticleOp::Fav));
        m.apply_fav(false);
        assert_eq!((m.faved(), m.fav_count()), (false, 30));
        let mut zero = ArticleModel::new(0, 0, true, true);
        zero.ready(Some(&ArticleRelation {
            faved: true,
            ..ArticleRelation::default()
        }));
        assert!(zero.begin(ArticleOp::Fav));
        zero.apply_fav(false);
        assert_eq!(zero.fav_count(), 0, "never below zero");
    }

    #[test]
    fn busy_excludes_the_same_op_only() {
        let mut m = ready(0, false);
        assert!(m.begin(ArticleOp::Fav));
        assert!(!m.begin(ArticleOp::Fav));
        assert!(m.can(ArticleOp::Coin), "coin stays independent");
        m.fail(ArticleOp::Fav);
        assert!(!m.faved() && m.fav_count() == 30, "failure changes nothing");
        assert!(m.begin(ArticleOp::Fav));
    }

    #[test]
    fn logged_out_and_loading_allow_nothing() {
        let out = ArticleModel::new(1, 2, false, true);
        assert_eq!(out.status(), Status::LoggedOut);
        let loading = ArticleModel::new(1, 2, true, true);
        assert_eq!(loading.status(), Status::Loading);
        for op in [ArticleOp::Coin, ArticleOp::Fav] {
            assert!(!out.can_press(op) && !out.can(op));
            assert!(!loading.can_press(op) && !loading.can(op));
        }
        assert_eq!((out.coin_count(), out.fav_count()), (1, 2));

        let mut gone = ready(0, false);
        assert!(gone.begin(ArticleOp::Coin));
        gone.logged_out();
        assert_eq!(gone.status(), Status::LoggedOut);
        assert!(!gone.is_busy(ArticleOp::Coin) && !gone.can_press(ArticleOp::Coin));
    }

    #[test]
    fn viewinfo_merges_state_but_not_counts() {
        let mut m = ArticleModel::new(20, 30, true, true);
        m.ready(Some(&ArticleRelation {
            liked: true,
            faved: true,
            coins: 1,
            view: 999,
        }));
        assert_eq!(m.status(), Status::Ready);
        assert_eq!((m.coins(), m.faved()), (1, true));
        assert_eq!((m.coin_count(), m.fav_count()), (20, 30));
        assert_eq!(m.view(), 999);

        let mut failed = ArticleModel::new(20, 30, true, true);
        failed.ready(None);
        assert_eq!(failed.status(), Status::Ready);
        assert_eq!(
            (failed.coins(), failed.faved(), failed.view()),
            (0, false, 0)
        );
        assert!(failed.can(ArticleOp::Coin) && failed.can(ArticleOp::Fav));
    }

    #[test]
    fn anonymous_view_update_keeps_buttons_logged_out() {
        let mut out = ArticleModel::new(10, 20, false, true);
        assert_eq!(out.status(), Status::LoggedOut);
        assert_eq!(out.view(), 0);
        out.set_view(18_420);
        assert_eq!(out.view(), 18_420);
        assert_eq!(out.status(), Status::LoggedOut);
        assert_eq!((out.coins(), out.faved()), (0, false));
        for op in [ArticleOp::Coin, ArticleOp::Fav] {
            assert!(!out.can_press(op) && !out.can(op));
        }
    }

    #[test]
    fn fav_needs_an_opus_id() {
        let mut m = ArticleModel::new(0, 0, true, false);
        m.ready(None);
        assert!(!m.has_opus());
        assert!(!m.can_press(ArticleOp::Fav) && !m.begin(ArticleOp::Fav));
        assert!(m.can(ArticleOp::Coin), "coin uses the cv");
    }
}
