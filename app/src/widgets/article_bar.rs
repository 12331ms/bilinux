//! Article reader interaction bar: like · coin · favourite · forward, each
//! a 36 px flat pill (18 px glyph + 14 px count, highlighted with
//! `bilinux-interact-done` + `--bilinux-accent-tint` when done), plus a
//! trailing 32 × 32 flat "更多" menu (copy link / open in browser).
//!
//! Two sources, both rendered here and nowhere stored: like / forward are
//! the opus's shared [`DynState`] (same object as the feed card's;
//! re-rendered on `notify`, clicks go to [`DynActions`]); coin / favourite
//! are [`ArticleInteract`] (re-rendered through its weak subscription).

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::article_interact::{ArticleInteract, ArticleModel, ArticleOp, ArticleSubscriber};
use crate::dyn_interact::{DynActions, DynState, RepostTarget};
use crate::interact::Status;
use crate::theme;
use crate::widgets::interact_bar::Item;
use crate::widgets::stat_icon::StatGlyph;

const LOGIN_TIP: &str = "登录后可用";
/// A fallback article without an opus id: like / favourite / repost all
/// address the opus.
const NO_OPUS_TIP: &str = "此专栏暂不支持该操作";
const ARTICLE_ICON_SIZE: i32 = 18;

/// Canonical Bilibili web URL for an article: opus URL when an opus id is
/// present, otherwise `/read/cvN`, or empty when neither id is known.
pub fn article_web_url(cv: u64, opus_id: &str) -> String {
    let opus = opus_id.trim();
    if !opus.is_empty() {
        format!("https://www.bilibili.com/opus/{opus}")
    } else if cv > 0 {
        format!("https://www.bilibili.com/read/cv{cv}")
    } else {
        String::new()
    }
}

pub struct ArticleBar {
    widget: gtk4::Box,
    like: Item,
    coin: Item,
    fav: Item,
    forward: Item,
    more: gtk4::MenuButton,
    toasts: adw::ToastOverlay,
    cv: Cell<u64>,
    opus_id: RefCell<String>,
    actions: Rc<DynActions>,
    /// Last state from [`ArticleInteract`].
    model: RefCell<ArticleModel>,
    /// The bound shared state and its `notify` handler; this is the page's
    /// hold on the state (released by [`Self::unbind`]).
    bound: RefCell<Option<(DynState, glib::SignalHandlerId)>>,
    /// Strong half of the subscription in [`ArticleInteract`] (weak there).
    render: OnceCell<Rc<ArticleSubscriber>>,
}

impl ArticleBar {
    pub fn new(
        interact: &Rc<ArticleInteract>,
        actions: Rc<DynActions>,
        toasts: adw::ToastOverlay,
    ) -> Rc<Self> {
        let like = Item::new_with_icon_size(
            StatGlyph::Like,
            "点赞",
            ARTICLE_ICON_SIZE,
            Some(theme::ARTICLE_ACT_BTN),
        );
        let coin = Item::new_with_icon_size(
            StatGlyph::Coin,
            "投币",
            ARTICLE_ICON_SIZE,
            Some(theme::ARTICLE_ACT_BTN),
        );
        let fav = Item::new_with_icon_size(
            StatGlyph::Star,
            "收藏",
            ARTICLE_ICON_SIZE,
            Some(theme::ARTICLE_ACT_BTN),
        );
        let forward = Item::new_with_icon_size(
            StatGlyph::Forward,
            "转发",
            ARTICLE_ICON_SIZE,
            Some(theme::ARTICLE_ACT_BTN),
        );

        let menu = gio::Menu::new();
        menu.append(Some("复制链接"), Some("article-bar.copy-link"));
        menu.append(Some("在浏览器中打开"), Some("article-bar.open-browser"));
        let more = theme::menu_button(&menu);
        more.set_icon_name(crate::icons::MORE_VERT);
        more.add_css_class("flat");
        more.add_css_class(theme::ICON_BTN);
        more.set_tooltip_text(Some("更多"));
        more.set_hexpand(true);
        more.set_halign(gtk4::Align::End);
        more.set_valign(gtk4::Align::Center);
        more.set_sensitive(false);
        more.update_property(&[gtk4::accessible::Property::Label("更多")]);

        let widget = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .build();
        widget.append(&like.button);
        widget.append(&coin.button);
        widget.append(&fav.button);
        widget.append(&forward.button);
        widget.append(&more);

        let this = Rc::new(Self {
            widget,
            like,
            coin,
            fav,
            forward,
            more,
            toasts,
            cv: Cell::new(0),
            opus_id: RefCell::new(String::new()),
            actions,
            model: RefCell::new(ArticleModel::default()),
            bound: RefCell::new(None),
            render: OnceCell::new(),
        });
        this.connect(interact);
        this.install_more_actions();
        let weak = Rc::downgrade(&this);
        let render: Rc<ArticleSubscriber> = Rc::new(move |model| {
            if let Some(this) = weak.upgrade() {
                *this.model.borrow_mut() = model.clone();
                this.render();
            }
        });
        interact.subscribe(&render);
        let _ = this.render.set(render);
        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.widget
    }

    /// Update the target article used by the trailing "更多" menu.
    pub fn set_article(&self, cv: u64, opus_id: &str) {
        self.cv.set(cv);
        *self.opus_id.borrow_mut() = opus_id.to_owned();
        let has_url = !article_web_url(cv, opus_id).is_empty();
        self.more.set_sensitive(has_url);
        if !has_url {
            self.more.set_active(false);
        }
    }

    fn current_url(&self) -> String {
        article_web_url(self.cv.get(), &self.opus_id.borrow())
    }

    fn install_more_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();

        let copy = gio::SimpleAction::new("copy-link", None);
        {
            let weak: Weak<Self> = Rc::downgrade(self);
            copy.connect_activate(move |_, _| {
                let Some(bar) = weak.upgrade() else {
                    return;
                };
                let url = bar.current_url();
                if url.is_empty() {
                    return;
                }
                bar.widget.clipboard().set_text(&url);
                crate::toasts::show(&bar.toasts, "已复制链接");
            });
        }
        group.add_action(&copy);

        let open = gio::SimpleAction::new("open-browser", None);
        {
            let weak: Weak<Self> = Rc::downgrade(self);
            open.connect_activate(move |_, _| {
                let Some(bar) = weak.upgrade() else {
                    return;
                };
                let url = bar.current_url();
                if url.is_empty() {
                    return;
                }
                let window = bar.widget.root().and_downcast::<gtk4::Window>();
                let toasts = bar.toasts.clone();
                gtk4::UriLauncher::new(&url).launch(
                    window.as_ref(),
                    gio::Cancellable::NONE,
                    move |res| {
                        if let Err(e) = res {
                            tracing::warn!(error = %e.message(), "article browser launch failed");
                            crate::toasts::show(&toasts, "无法打开链接");
                        }
                    },
                );
            });
        }
        group.add_action(&open);

        self.widget.insert_action_group("article-bar", Some(&group));
    }

    fn connect(self: &Rc<Self>, interact: &Rc<ArticleInteract>) {
        {
            let bar: Weak<Self> = Rc::downgrade(self);
            self.like.button.connect_clicked(move |_| {
                if let Some(bar) = bar.upgrade()
                    && let Some(state) = bar.state()
                {
                    bar.actions.like(&state);
                }
            });
        }
        {
            let bar: Weak<Self> = Rc::downgrade(self);
            self.forward.button.connect_clicked(move |_| {
                // An original article: the repost never chains.
                if let Some(bar) = bar.upgrade()
                    && let Some(state) = bar.state()
                {
                    bar.actions.repost(&state, RepostTarget::default());
                }
            });
        }
        {
            let ix = Rc::downgrade(interact);
            self.coin.button.connect_clicked(move |_| {
                if let Some(ix) = ix.upgrade() {
                    ix.open_coin();
                }
            });
        }
        {
            let ix = Rc::downgrade(interact);
            self.fav.button.connect_clicked(move |_| {
                if let Some(ix) = ix.upgrade() {
                    ix.toggle_fav();
                }
            });
        }
    }

    /// Show `state` for like / forward (replacing any bound one).
    pub fn bind(self: &Rc<Self>, state: DynState) {
        self.unbind();
        let weak = Rc::downgrade(self);
        let handler = state.connect_notify_local(None, move |_, _| {
            if let Some(bar) = weak.upgrade() {
                bar.render();
            }
        });
        *self.bound.borrow_mut() = Some((state, handler));
        self.render();
    }

    /// Disconnect from (and release) the shared state. Idempotent.
    pub fn unbind(&self) {
        self.more.set_active(false);
        let bound = self.bound.borrow_mut().take();
        if let Some((state, handler)) = bound {
            state.disconnect(handler);
        }
        self.render();
    }

    fn state(&self) -> Option<DynState> {
        self.bound.borrow().as_ref().map(|(s, _)| s.clone())
    }

    fn render(&self) {
        let m = self.model.borrow();
        let logged_out = m.status() == Status::LoggedOut;
        let has_opus = m.has_opus();
        let state = self.state();
        let (likes, forwards, liked) = state
            .as_ref()
            .map_or((0, 0, false), |s| (s.likes(), s.forwards(), s.liked()));
        let like_busy = state.as_ref().is_some_and(DynState::like_busy);
        let repost_busy = state.as_ref().is_some_and(DynState::repost_busy);
        let dyn_ok = !logged_out && has_opus && state.is_some();
        let dyn_tip = |tip: &'static str| -> &'static str {
            if logged_out {
                LOGIN_TIP
            } else if !has_opus {
                NO_OPUS_TIP
            } else {
                tip
            }
        };

        self.like.render(
            likes,
            liked,
            dyn_ok && !like_busy,
            Some(dyn_tip(if liked { "取消点赞" } else { "点赞" })),
        );
        let coin_tip = if logged_out {
            LOGIN_TIP
        } else if m.status() == Status::Ready && m.coins_left() == 0 {
            "已投满"
        } else {
            "投币"
        };
        self.coin.render(
            m.coin_count(),
            m.coins() > 0,
            m.can_press(ArticleOp::Coin),
            Some(coin_tip),
        );
        self.fav.render(
            m.fav_count(),
            m.faved(),
            m.can_press(ArticleOp::Fav),
            Some(dyn_tip(if m.faved() { "取消收藏" } else { "收藏" })),
        );
        self.forward.render(
            forwards,
            false,
            dyn_ok && !repost_busy,
            Some(dyn_tip("转发")),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn article_web_url_prefers_opus_and_falls_back_to_cv() {
        assert_eq!(
            article_web_url(12345, "1056789"),
            "https://www.bilibili.com/opus/1056789"
        );
        assert_eq!(
            article_web_url(12345, "  1056789  "),
            "https://www.bilibili.com/opus/1056789"
        );
        assert_eq!(
            article_web_url(12345, ""),
            "https://www.bilibili.com/read/cv12345"
        );
        assert_eq!(
            article_web_url(12345, "   "),
            "https://www.bilibili.com/read/cv12345"
        );
        assert_eq!(article_web_url(0, ""), "");
    }
}
