//! Shared cross-window background-open and replace-active coordination,
//! metadata-to-[`TabSpec`] converters, and reusable context-menu / middle-click
//! / keyboard-menu helpers.
//!
//! Ownership rule (zero `Rc` ↔ `GObject` cycles):
//! - [`TabOpenHooks`] holds ONLY `Weak<AppCoordinator>` and
//!   `glib::WeakRef<adw::ToastOverlay>` so it can be freely cloned into page
//!   factories, card menus, and gesture closures without ever retaining a
//!   window.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{
    ArticleCard, DynAuthor, DynBody, DynContent, DynForward, DynLiveUser, DynamicsEntry,
    FavResourceItem, FeedItem, HistoryItem, LiveRoomItem, MediaKind, ParsedInput, PgcCardItem,
    PgcFollowItem, PgcId, PgcSearchItem, RichTarget, ToviewItem, UpVideo, UrlKind, VideoId,
};
use gtk4::{gdk, gio, glib, prelude::*};
use libadwaita as adw;

use crate::app_coordinator::{AppCoordinator, BackgroundOpenOutcome};
use crate::link_open::RichLink;
use crate::live::LiveSession;
use crate::player_tabs::{TabKey, TabMeta, TabSpec, TabTarget};
use crate::runtime;
use crate::toasts::ToastSlot;
use crate::vod::{self, PreparedVod, ProgressMode, VodRequest};
use crate::widgets::related_row::RelatedData;

pub const LABEL_OPEN_BG: &str = "在后台新标签页打开";
pub const LABEL_REPLACE_ACTIVE: &str = "替换当前标签播放";
const TOAST_OPENED_BG: &str = "已在后台标签页打开";
const TOAST_ALREADY_OPEN: &str = "已在播放标签页中";

enum ReplacePrepared {
    Vod(Box<PreparedVod>),
    Live(Box<LiveSession>),
}

/// Lightweight, cycle-free handle cloned into pages, grid factories, and
/// context menus to open content in a background player tab or replace the
/// currently active player tab.
#[derive(Clone)]
pub struct TabOpenHooks {
    coord: Weak<AppCoordinator>,
    toasts: glib::WeakRef<adw::ToastOverlay>,
    toast_slot: ToastSlot,
    allow_replace: bool,
    replacing: Rc<Cell<bool>>,
}

impl TabOpenHooks {
    /// Hooks for the main browsing window (`AppWindow`): enables both
    /// background open and conditional "替换当前标签播放".
    pub fn for_main(coord: &Rc<AppCoordinator>, toasts: &adw::ToastOverlay) -> Self {
        Self {
            coord: Rc::downgrade(coord),
            toasts: toasts.downgrade(),
            toast_slot: Rc::default(),
            allow_replace: true,
            replacing: Rc::new(Cell::new(false)),
        }
    }

    /// Hooks for the independent playback window (`PlayerWindow`): background
    /// open only (left click already replaces in place).
    pub fn for_player(coord: &Rc<AppCoordinator>, toasts: &adw::ToastOverlay) -> Self {
        Self {
            coord: Rc::downgrade(coord),
            toasts: toasts.downgrade(),
            toast_slot: Rc::default(),
            allow_replace: false,
            replacing: Rc::new(Cell::new(false)),
        }
    }

    /// Whether "替换当前标签播放" should be shown in the context menu right now.
    pub fn can_replace_active(&self) -> bool {
        self.allow_replace
            && self
                .coord
                .upgrade()
                .is_some_and(|c| c.has_active_player_tab())
    }

    /// Append `spec` as a lightweight background tab (or queue it on
    /// `AppCoordinator` if no `PlayerWindow` is open yet) and show single-slot
    /// toast feedback on the originating window's `ToastOverlay`.
    pub fn open_background(&self, spec: TabSpec) {
        let Some(coord) = self.coord.upgrade() else {
            return;
        };
        let outcome = coord.open_tab_background(spec);
        let Some(toasts) = self.toasts.upgrade() else {
            return;
        };
        match outcome {
            BackgroundOpenOutcome::CreatedInPlayer => {
                crate::toasts::show_replacing(&toasts, TOAST_OPENED_BG, &self.toast_slot);
            }
            BackgroundOpenOutcome::CreatedPending => {
                let weak_coord = Rc::downgrade(&coord);
                crate::toasts::show_replacing_with_button(
                    &toasts,
                    TOAST_OPENED_BG,
                    "查看",
                    &self.toast_slot,
                    move || {
                        if let Some(coord) = weak_coord.upgrade() {
                            coord.open_pending_background_tabs();
                        }
                    },
                );
            }
            BackgroundOpenOutcome::AlreadyExists => {
                crate::toasts::show_replacing(&toasts, TOAST_ALREADY_OPEN, &self.toast_slot);
            }
        }
    }

    /// Replace the player window's active tab with `spec` (or activate the
    /// existing tab with zero network requests if already open elsewhere).
    pub fn replace_active(&self, spec: TabSpec) {
        let Some(coord) = self.coord.upgrade() else {
            return;
        };
        if coord.try_activate_existing_tab(&spec.key) {
            return;
        }
        if self.replacing.replace(true) {
            return;
        }
        let switches = crate::guest_mode::switches();
        let client = coord.client().clone();
        let pref = vod::saved_preference();
        // `VodRequest::in_app` reads main-thread playback settings; build it
        // before spawning onto tokio.
        let archive_req = match &spec.target {
            TabTarget::Archive { bvid, aid, cid } if cid.is_none() => {
                let input = if !bvid.is_empty() {
                    bvid.clone()
                } else if *aid > 0 {
                    format!("av{aid}")
                } else {
                    self.replacing.set(false);
                    return;
                };
                Some(VodRequest::in_app(input))
            }
            TabTarget::Archive { bvid, aid, .. } if bvid.is_empty() && *aid > 0 => {
                Some(VodRequest::in_app(format!("av{aid}")))
            }
            TabTarget::Archive { bvid, aid, .. } if bvid.is_empty() && *aid == 0 => {
                self.replacing.set(false);
                return;
            }
            _ => None,
        };
        let target = spec.target;
        let this = self.clone();
        crate::open_timing::begin();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                match target {
                    TabTarget::Archive { bvid, cid, .. } => {
                        let prepared = if let Some(req) = archive_req {
                            vod::prepare_on(client, &req).await?
                        } else {
                            vod::prepare_bvid(
                                client,
                                &bvid,
                                cid,
                                pref,
                                ProgressMode::switch(true, cid.is_some()),
                            )
                            .await?
                        };
                        Ok::<ReplacePrepared, anyhow::Error>(ReplacePrepared::Vod(Box::new(
                            prepared,
                        )))
                    }
                    TabTarget::Pgc { season_id, ep_id } => {
                        let intent = bili_api::PgcRef {
                            id: ep_id
                                .filter(|&e| e > 0)
                                .map_or(PgcId::Season(season_id), PgcId::Episode),
                            start: None,
                        };
                        let prepared = vod::prepare_pgc_on(client, intent, pref).await?;
                        Ok(ReplacePrepared::Vod(Box::new(prepared)))
                    }
                    TabTarget::Live { room_id } => {
                        let session =
                            crate::live::prepare(client, bili_api::LiveRoomRef { room_id }).await?;
                        Ok(ReplacePrepared::Live(Box::new(session)))
                    }
                }
            })
            .await;
            this.replacing.set(false);
            if crate::guest_mode::switches() != switches {
                return;
            }
            let Some(coord) = this.coord.upgrade() else {
                return;
            };
            let res = match result {
                Ok(Ok(ReplacePrepared::Vod(prepared))) => coord.replace_active_vod(*prepared, None),
                Ok(Ok(ReplacePrepared::Live(session))) => coord.replace_active_live(*session),
                Ok(Err(e)) => Err(e),
                Err(e) => Err(anyhow::anyhow!("后台任务失败: {e}")),
            };
            if let Err(e) = res {
                tracing::warn!(error = %format!("{e:#}"), "replace active tab failed");
                if let Some(toasts) = this.toasts.upgrade() {
                    crate::toasts::show_replacing(&toasts, &format!("{e:#}"), &this.toast_slot);
                }
            }
        });
    }
}

fn non_empty(candidates: &[&str]) -> String {
    candidates
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn pgc_spec_from_id(id: PgcId, title: &str, subtitle: &str, cover: &str) -> Option<TabSpec> {
    let (season_id, ep_id, fallback_title) = match id {
        PgcId::Season(sid) if sid > 0 => (sid, 0, format!("ss{sid}")),
        PgcId::Episode(eid) if eid > 0 => (0, eid, format!("ep{eid}")),
        _ => return None,
    };
    Some(TabSpec {
        key: TabKey::Pgc { season_id, ep_id },
        target: TabTarget::Pgc {
            season_id,
            ep_id: (ep_id > 0).then_some(ep_id),
        },
        meta: TabMeta {
            title: if title.trim().is_empty() {
                fallback_title
            } else {
                title.trim().to_owned()
            },
            subtitle: subtitle.trim().to_owned(),
            cover_url: cover.to_owned(),
            is_live: false,
        },
    })
}

fn spec_from_input_with_meta(
    input: &str,
    title: &str,
    subtitle: &str,
    cover: &str,
) -> Option<TabSpec> {
    match bili_api::parse_input(input)? {
        ParsedInput::Video(video) => match video.id {
            VideoId::Bvid(bvid) if !bvid.is_empty() => Some(TabSpec {
                key: TabKey::Archive {
                    bvid: bvid.clone(),
                    aid: 0,
                },
                target: TabTarget::Archive {
                    bvid: bvid.clone(),
                    aid: 0,
                    cid: None,
                },
                meta: TabMeta {
                    title: if title.trim().is_empty() {
                        bvid
                    } else {
                        title.trim().to_owned()
                    },
                    subtitle: subtitle.trim().to_owned(),
                    cover_url: cover.to_owned(),
                    is_live: false,
                },
            }),
            VideoId::Aid(aid) if aid > 0 => Some(TabSpec {
                key: TabKey::Archive {
                    bvid: String::new(),
                    aid,
                },
                target: TabTarget::Archive {
                    bvid: String::new(),
                    aid,
                    cid: None,
                },
                meta: TabMeta {
                    title: if title.trim().is_empty() {
                        format!("av{aid}")
                    } else {
                        title.trim().to_owned()
                    },
                    subtitle: subtitle.trim().to_owned(),
                    cover_url: cover.to_owned(),
                    is_live: false,
                },
            }),
            _ => None,
        },
        ParsedInput::Pgc(pgc) => pgc_spec_from_id(pgc.id, title, subtitle, cover),
        ParsedInput::Live(room) if room.room_id > 0 => Some(TabSpec {
            key: TabKey::Live {
                room_id: room.room_id,
            },
            target: TabTarget::Live {
                room_id: room.room_id,
            },
            meta: TabMeta {
                title: if title.trim().is_empty() {
                    format!("直播间 {}", room.room_id)
                } else {
                    title.trim().to_owned()
                },
                subtitle: subtitle.trim().to_owned(),
                cover_url: cover.to_owned(),
                is_live: true,
            },
        }),
        ParsedInput::Live(_) | ParsedInput::Article(_) | ParsedInput::ShortLink(_) => None,
    }
}

fn attach_archive_aid(mut spec: TabSpec, aid: i64) -> TabSpec {
    if let Ok(aid) = u64::try_from(aid)
        && aid > 0
    {
        if let TabKey::Archive { aid: k_aid, .. } = &mut spec.key
            && *k_aid == 0
        {
            *k_aid = aid;
        }
        if let TabTarget::Archive { aid: t_aid, .. } = &mut spec.target
            && *t_aid == 0
        {
            *t_aid = aid;
        }
    }
    spec
}

pub fn spec_from_feed_item(item: &FeedItem) -> Option<TabSpec> {
    let bvid = item.bvid.trim();
    let aid = item
        .dislike
        .as_ref()
        .and_then(|d| u64::try_from(d.aid).ok())
        .unwrap_or(0);
    if bvid.is_empty() && aid == 0 {
        return None;
    }
    let fallback_title = if !bvid.is_empty() {
        bvid.to_owned()
    } else {
        format!("av{aid}")
    };
    Some(TabSpec {
        key: TabKey::Archive {
            bvid: bvid.to_owned(),
            aid,
        },
        target: TabTarget::Archive {
            bvid: bvid.to_owned(),
            aid,
            cid: None,
        },
        meta: TabMeta {
            title: if item.title.trim().is_empty() {
                fallback_title
            } else {
                item.title.trim().to_owned()
            },
            subtitle: item.owner_name.trim().to_owned(),
            cover_url: item.cover.clone(),
            is_live: false,
        },
    })
}

pub fn spec_from_pgc_card(item: &PgcCardItem) -> Option<TabSpec> {
    let subtitle = non_empty(&[&item.index_show, &item.subtitle]);
    pgc_spec_from_id(
        PgcId::Season(item.season_id),
        &item.title,
        &subtitle,
        &item.cover,
    )
}

pub fn spec_from_pgc_follow(item: &PgcFollowItem) -> Option<TabSpec> {
    let subtitle = non_empty(&[&item.progress, &item.index_show, &item.season_type_name]);
    pgc_spec_from_id(
        PgcId::Season(item.season_id),
        &item.title,
        &subtitle,
        &item.cover,
    )
}

pub fn spec_from_pgc_search(item: &PgcSearchItem) -> Option<TabSpec> {
    let subtitle = non_empty(&[&item.index_show, &item.season_type_name]);
    pgc_spec_from_id(
        PgcId::Season(item.season_id),
        &item.title,
        &subtitle,
        &item.cover,
    )
}

pub fn spec_from_live_room_item(item: &LiveRoomItem) -> Option<TabSpec> {
    let room_id = u64::try_from(item.room_id).ok().filter(|&id| id > 0)?;
    let title = if !item.title.trim().is_empty() {
        item.title.trim().to_owned()
    } else if !item.uname.trim().is_empty() {
        format!("{} 的直播间", item.uname.trim())
    } else {
        format!("直播间 {room_id}")
    };
    let cover_url = if !item.cover.is_empty() {
        item.cover.clone()
    } else {
        item.face.clone()
    };
    Some(TabSpec {
        key: TabKey::Live { room_id },
        target: TabTarget::Live { room_id },
        meta: TabMeta {
            title,
            subtitle: item.uname.trim().to_owned(),
            cover_url,
            is_live: true,
        },
    })
}

pub fn spec_from_dyn_live_user(user: &DynLiveUser) -> Option<TabSpec> {
    if user.room_id == 0 {
        return None;
    }
    let title = if !user.title.trim().is_empty() {
        user.title.trim().to_owned()
    } else if !user.uname.trim().is_empty() {
        format!("{} 的直播间", user.uname.trim())
    } else {
        format!("直播间 {}", user.room_id)
    };
    Some(TabSpec {
        key: TabKey::Live {
            room_id: user.room_id,
        },
        target: TabTarget::Live {
            room_id: user.room_id,
        },
        meta: TabMeta {
            title,
            subtitle: user.uname.trim().to_owned(),
            cover_url: user.face.clone(),
            is_live: true,
        },
    })
}

pub fn spec_from_history_item(item: &HistoryItem) -> Option<TabSpec> {
    if item.article().is_some() || item.business == "article" {
        return None;
    }
    spec_from_rail_target(
        item.pgc,
        item.live_room(),
        &item.input,
        &item.title,
        &item.author_name,
        &item.cover,
    )
}

pub fn spec_from_toview_item(item: &ToviewItem) -> Option<TabSpec> {
    if !item.playable() {
        return None;
    }
    spec_from_input_with_meta(&item.input, &item.title, &item.owner_name, &item.cover)
        .map(|spec| attach_archive_aid(spec, item.aid))
}

pub fn spec_from_fav_item(item: &FavResourceItem) -> Option<TabSpec> {
    if item.invalid || !item.playable() {
        return None;
    }
    spec_from_input_with_meta(&item.input, &item.title, &item.upper_name, &item.cover)
        .map(|spec| attach_archive_aid(spec, item.aid))
}

fn spec_from_dyn_content(author: &DynAuthor, content: &DynContent) -> Option<TabSpec> {
    match &content.body {
        DynBody::Video(video) => {
            let mut spec = spec_from_feed_item(&video.item)?;
            if spec.meta.subtitle.is_empty() {
                spec.meta.subtitle = author.name.trim().to_owned();
            }
            Some(spec)
        }
        DynBody::Live(live) if live.room_id > 0 => Some(TabSpec {
            key: TabKey::Live {
                room_id: live.room_id,
            },
            target: TabTarget::Live {
                room_id: live.room_id,
            },
            meta: TabMeta {
                title: if live.title.trim().is_empty() {
                    format!("直播间 {}", live.room_id)
                } else {
                    live.title.trim().to_owned()
                },
                subtitle: author.name.trim().to_owned(),
                cover_url: live.cover.clone(),
                is_live: true,
            },
        }),
        DynBody::Media(media) => match media.kind {
            MediaKind::Pgc { target } => {
                pgc_spec_from_id(target, &media.title, &author.name, &media.cover)
            }
            MediaKind::UgcSeason { aid } if aid > 0 => Some(TabSpec {
                key: TabKey::Archive {
                    bvid: String::new(),
                    aid,
                },
                target: TabTarget::Archive {
                    bvid: String::new(),
                    aid,
                    cid: None,
                },
                meta: TabMeta {
                    title: if media.title.trim().is_empty() {
                        format!("av{aid}")
                    } else {
                        media.title.trim().to_owned()
                    },
                    subtitle: author.name.trim().to_owned(),
                    cover_url: media.cover.clone(),
                    is_live: false,
                },
            }),
            MediaKind::UgcSeason { .. } => None,
        },
        DynBody::Live(_)
        | DynBody::Text
        | DynBody::Pics(_)
        | DynBody::Forward(_)
        | DynBody::Compact(_) => None,
    }
}

pub fn spec_from_dyn_entry(entry: &DynamicsEntry) -> Option<TabSpec> {
    spec_from_dyn_content(&entry.author, &entry.content)
}

pub fn spec_from_dyn_forward(forward: &DynForward) -> Option<TabSpec> {
    match forward {
        DynForward::Orig {
            author, content, ..
        } => spec_from_dyn_content(author, content),
        DynForward::Unavailable { .. } => None,
    }
}

pub fn spec_from_related(item: &RelatedData) -> Option<TabSpec> {
    match item {
        RelatedData::Archive(r) => {
            let bvid = r.bvid.trim();
            if bvid.is_empty() {
                return None;
            }
            Some(TabSpec {
                key: TabKey::Archive {
                    bvid: bvid.to_owned(),
                    aid: 0,
                },
                target: TabTarget::Archive {
                    bvid: bvid.to_owned(),
                    aid: 0,
                    cid: None,
                },
                meta: TabMeta {
                    title: if r.title.trim().is_empty() {
                        bvid.to_owned()
                    } else {
                        r.title.trim().to_owned()
                    },
                    subtitle: r.owner_name.trim().to_owned(),
                    cover_url: r.pic.clone(),
                    is_live: false,
                },
            })
        }
        RelatedData::Pgc(r) => pgc_spec_from_id(
            PgcId::Season(r.season_id),
            &r.title,
            r.index_show.as_deref().unwrap_or(""),
            &r.cover,
        ),
    }
}

pub fn spec_from_rich_link(link: &RichLink) -> Option<TabSpec> {
    let RichLink::Open(RichTarget::Url(url)) = link else {
        return None;
    };
    let UrlKind::Input(normalized) = bili_api::classify_url(url)? else {
        return None;
    };
    spec_from_input_with_meta(&normalized, "", "", "")
}

pub fn spec_from_rail_target(
    pgc: Option<PgcId>,
    live_room: Option<i64>,
    input: &str,
    title: &str,
    author: &str,
    cover: &str,
) -> Option<TabSpec> {
    if let Some(id) = pgc {
        return pgc_spec_from_id(id, title, author, cover);
    }
    if let Some(room) = live_room.filter(|&room| room > 0) {
        let room_id = room as u64;
        return Some(TabSpec {
            key: TabKey::Live { room_id },
            target: TabTarget::Live { room_id },
            meta: TabMeta {
                title: if title.trim().is_empty() {
                    format!("直播间 {room_id}")
                } else {
                    title.trim().to_owned()
                },
                subtitle: author.trim().to_owned(),
                cover_url: cover.to_owned(),
                is_live: true,
            },
        });
    }
    spec_from_input_with_meta(input, title, author, cover)
}

pub fn spec_from_up_video(video: &UpVideo, owner_name: &str) -> Option<TabSpec> {
    spec_from_input_with_meta(&video.bvid, &video.title, owner_name, &video.cover)
}

pub fn spec_from_article_card(card: &ArticleCard) -> Option<TabSpec> {
    match card {
        ArticleCard::Video {
            bvid,
            title,
            cover,
            author,
            ..
        } => spec_from_input_with_meta(bvid, title, author, cover),
        ArticleCard::Article { .. } | ArticleCard::Other { .. } => None,
    }
}

/// Append a top tab-open section (`{prefix}.open-bg` and conditionally
/// `{prefix}.replace-active`) onto `menu`.
pub fn append_tab_menu_section(menu: &gio::Menu, prefix: &str, can_replace: bool) {
    let section = gio::Menu::new();
    section.append(Some(LABEL_OPEN_BG), Some(&format!("{prefix}.open-bg")));
    if can_replace {
        section.append(
            Some(LABEL_REPLACE_ACTIVE),
            Some(&format!("{prefix}.replace-active")),
        );
    }
    menu.append_section(None, &section);
}

/// Whether `(x, y)` lies inside `widget`'s allocated rectangle.
pub fn point_in_widget(widget: &gtk4::Widget, x: f64, y: f64) -> bool {
    let w = f64::from(widget.width());
    let h = f64::from(widget.height());
    w > 0.0 && h > 0.0 && x >= 0.0 && y >= 0.0 && x <= w && y <= h
}

/// Install a Capture-phase middle-click (`gdk::BUTTON_MIDDLE`) gesture on
/// `widget`. Fires `on_middle` only when `can_trigger()` is true on both press
/// and release AND release stays within `widget`'s bounds. Holds `widget`
/// weakly so it never creates a GObject cycle.
pub fn install_middle_click<W, G, F>(widget: &W, can_trigger: G, on_middle: F)
where
    W: IsA<gtk4::Widget>,
    G: Fn() -> bool + 'static,
    F: Fn() + 'static,
{
    install_middle_click_at(widget, move |_, _| can_trigger(), on_middle);
}

/// Coordinate-aware variant of [`install_middle_click`]: `can_trigger(x, y)`
/// receives widget-local coordinates on both press and release (used e.g. by
/// `LibraryRow` to exclude trailing action buttons).
pub fn install_middle_click_at<W, G, F>(widget: &W, can_trigger: G, on_middle: F)
where
    W: IsA<gtk4::Widget>,
    G: Fn(f64, f64) -> bool + 'static,
    F: Fn() + 'static,
{
    let click = gtk4::GestureClick::new();
    click.set_button(gdk::BUTTON_MIDDLE);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let can_trigger = Rc::new(can_trigger);
    {
        let can_trigger = Rc::clone(&can_trigger);
        click.connect_pressed(move |gesture, _, x, y| {
            if can_trigger(x, y) {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            } else {
                gesture.set_state(gtk4::EventSequenceState::Denied);
            }
        });
    }
    {
        let weak = widget.as_ref().downgrade();
        click.connect_released(move |_, _, x, y| {
            let Some(widget) = weak.upgrade() else {
                return;
            };
            if !point_in_widget(&widget, x, y) {
                return;
            }
            if can_trigger(x, y) {
                on_middle();
            }
        });
    }
    widget.add_controller(click);
}

/// Attach a middle-click gesture + arrowless `PopoverMenu` ("在后台新标签页打开"
/// and conditional "替换当前标签播放") to a one-off widget (e.g.
/// `SearchUpCard` video thumbnail or `ArticleEmbedCard`). Unparents the popover
/// automatically on widget destroy (zero cycles).
pub fn attach_tab_open_widget(widget: &impl IsA<gtk4::Widget>, hooks: TabOpenHooks, spec: TabSpec) {
    let widget_ref: &gtk4::Widget = widget.as_ref();
    {
        let hooks = hooks.clone();
        let spec = spec.clone();
        install_middle_click(widget, || true, move || hooks.open_background(spec.clone()));
    }

    let group = gio::SimpleActionGroup::new();
    {
        let action = gio::SimpleAction::new("open-bg", None);
        let hooks = hooks.clone();
        let spec = spec.clone();
        action.connect_activate(move |_, _| hooks.open_background(spec.clone()));
        group.add_action(&action);
    }
    {
        let action = gio::SimpleAction::new("replace-active", None);
        let hooks = hooks.clone();
        let spec = spec.clone();
        action.connect_activate(move |_, _| hooks.replace_active(spec.clone()));
        group.add_action(&action);
    }
    widget_ref.insert_action_group("tab-open", Some(&group));

    let menu_model = gio::Menu::new();
    let popover_slot: Rc<RefCell<Option<gtk4::PopoverMenu>>> = Rc::default();
    let click = gtk4::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let weak = widget_ref.downgrade();
        let popover_slot = Rc::clone(&popover_slot);
        let menu_model = menu_model.clone();
        click.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let Some(w) = weak.upgrade() else {
                return;
            };
            menu_model.remove_all();
            append_tab_menu_section(&menu_model, "tab-open", hooks.can_replace_active());
            let popover = popover_slot
                .borrow_mut()
                .get_or_insert_with(|| {
                    let popover = gtk4::PopoverMenu::from_model(Some(&menu_model));
                    popover.set_has_arrow(false);
                    popover.set_halign(gtk4::Align::Start);
                    popover.set_parent(&w);
                    popover
                })
                .clone();
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.popup();
        });
    }
    widget_ref.add_controller(click);
    widget_ref.connect_destroy(move |_| {
        if let Some(popover) = popover_slot.borrow_mut().take() {
            popover.popdown();
            if popover.parent().is_some() {
                popover.unparent();
            }
        }
    });
}

/// Open the focused grid item's context menu on `Menu` or `Shift+F10` (skipping
/// editable widgets). Generic companion to `home::install_card_menu_keys`.
pub fn install_grid_menu_keys<W: IsA<gtk4::Widget>>(
    grid: &gtk4::GridView,
    popup: impl Fn(&W) + 'static,
) {
    let keys = gtk4::EventControllerKey::new();
    let weak = grid.downgrade();
    keys.connect_key_pressed(move |_, key, _, mods| {
        if !crate::pages::home::is_menu_key(key, mods) {
            return glib::Propagation::Proceed;
        }
        let Some(grid) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let in_editable = grid
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus.is::<gtk4::Editable>());
        if in_editable {
            return glib::Propagation::Proceed;
        }
        let Some(card) = grid
            .focus_child()
            .and_then(|item| item.first_child())
            .and_downcast::<W>()
        else {
            return glib::Propagation::Proceed;
        };
        popup(&card);
        glib::Propagation::Stop
    });
    grid.add_controller(keys);
}

/// Open the focused list row's context menu on `Menu` or `Shift+F10` (skipping
/// editable widgets). ListView companion to [`install_grid_menu_keys`].
pub fn install_list_menu_keys<W: IsA<gtk4::Widget>>(
    list: &gtk4::ListView,
    popup: impl Fn(&W) + 'static,
) {
    let keys = gtk4::EventControllerKey::new();
    let weak = list.downgrade();
    keys.connect_key_pressed(move |_, key, _, mods| {
        if !crate::pages::home::is_menu_key(key, mods) {
            return glib::Propagation::Proceed;
        }
        let Some(list) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let in_editable = list
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus.is::<gtk4::Editable>());
        if in_editable {
            return glib::Propagation::Proceed;
        }
        let Some(row) = list
            .focus_child()
            .and_then(|item| item.first_child())
            .and_downcast::<W>()
        else {
            return glib::Propagation::Proceed;
        };
        popup(&row);
        glib::Propagation::Stop
    });
    list.add_controller(keys);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{
        DislikeTarget, DynCompact, DynLive, DynMedia, DynPic, DynStat, DynVideo, PgcRelatedItem,
        RelatedItem,
    };

    #[test]
    fn spec_from_feed_and_pgc_and_live_items() {
        let feed = FeedItem {
            bvid: "BV1GJ411x7h7".into(),
            cid: 12345,
            title: "视频标题".into(),
            owner_name: "UP主".into(),
            owner_mid: 1,
            cover: "https://example.test/c.jpg".into(),
            duration: 60,
            view: 100,
            danmaku: None,
            like: None,
            pubdate: 0,
            rank: None,
            dislike: Some(Box::new(DislikeTarget {
                aid: 99,
                goto: "av".into(),
                track_id: "t".into(),
                mid: 1,
            })),
        };
        let spec = spec_from_feed_item(&feed).expect("feed spec");
        assert_eq!(
            spec.key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 99
            }
        );
        assert_eq!(
            spec.target,
            TabTarget::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 99,
                cid: None
            }
        );
        assert_eq!(spec.meta.title, "视频标题");
        assert_eq!(spec.meta.subtitle, "UP主");
        assert!(!spec.meta.is_live);

        let empty_feed = FeedItem {
            bvid: String::new(),
            dislike: None,
            ..feed
        };
        assert!(spec_from_feed_item(&empty_feed).is_none());

        let pgc_card = PgcCardItem {
            season_id: 42290,
            season_type: 1,
            title: "番剧".into(),
            cover: "https://example.test/p.jpg".into(),
            badge: String::new(),
            index_show: "全12话".into(),
            subtitle: "播放".into(),
            score: "9.5分".into(),
            rank: None,
        };
        let pspec = spec_from_pgc_card(&pgc_card).expect("pgc card");
        assert_eq!(
            pspec.key,
            TabKey::Pgc {
                season_id: 42290,
                ep_id: 0
            }
        );
        assert_eq!(pspec.meta.subtitle, "全12话");
        assert!(
            spec_from_pgc_card(&PgcCardItem {
                season_id: 0,
                ..pgc_card
            })
            .is_none()
        );

        let pgc_follow = PgcFollowItem {
            season_id: 40551,
            media_id: 1,
            season_type: 4,
            season_type_name: "国创".into(),
            title: "追番".into(),
            cover: String::new(),
            badge: String::new(),
            index_show: "全12话".into(),
            progress: "看到第2话".into(),
            areas: String::new(),
            summary: String::new(),
            is_finish: true,
            total_count: 12,
        };
        let pf = spec_from_pgc_follow(&pgc_follow).expect("pgc follow");
        assert_eq!(pf.meta.subtitle, "看到第2话");

        let pgc_search = PgcSearchItem {
            season_id: 41863,
            media_id: 2,
            season_type: 3,
            season_type_name: "纪录片".into(),
            title: "历史".into(),
            cover: String::new(),
            areas: String::new(),
            styles: String::new(),
            index_show: String::new(),
            desc: String::new(),
            pubtime: 0,
            fix_pubtime_str: String::new(),
            badge: String::new(),
            score: None,
            ep_size: 10,
        };
        let ps = spec_from_pgc_search(&pgc_search).expect("pgc search");
        assert_eq!(ps.meta.subtitle, "纪录片");

        let live = LiveRoomItem {
            room_id: 23929781,
            uid: 10,
            uname: "主播A".into(),
            title: String::new(),
            cover: String::new(),
            area: "网游".into(),
            online: 1000,
            face: "https://example.test/face.jpg".into(),
        };
        let ls = spec_from_live_room_item(&live).expect("live");
        assert_eq!(ls.key, TabKey::Live { room_id: 23929781 });
        assert_eq!(ls.meta.title, "主播A 的直播间");
        assert_eq!(ls.meta.cover_url, "https://example.test/face.jpg");
        assert!(ls.meta.is_live);
        assert!(
            spec_from_live_room_item(&LiveRoomItem { room_id: 0, ..live }).is_none(),
            "room_id 0 rejected"
        );

        let dyn_live = DynLiveUser {
            mid: 100,
            uname: "直播UP".into(),
            face: "https://example.test/dyn-live-face.jpg".into(),
            room_id: 888_999,
            title: "  今夜直播  ".into(),
        };
        let dls = spec_from_dyn_live_user(&dyn_live).expect("dyn live");
        assert_eq!(dls.key, TabKey::Live { room_id: 888_999 });
        assert_eq!(dls.target, TabTarget::Live { room_id: 888_999 });
        assert_eq!(dls.meta.title, "今夜直播");
        assert_eq!(dls.meta.subtitle, "直播UP");
        assert_eq!(dls.meta.cover_url, "https://example.test/dyn-live-face.jpg");
        assert!(dls.meta.is_live);

        let dls_no_title = spec_from_dyn_live_user(&DynLiveUser {
            title: "   ".into(),
            ..dyn_live.clone()
        })
        .expect("dyn live fallback uname");
        assert_eq!(dls_no_title.meta.title, "直播UP 的直播间");

        let dls_no_name = spec_from_dyn_live_user(&DynLiveUser {
            title: String::new(),
            uname: " ".into(),
            ..dyn_live.clone()
        })
        .expect("dyn live fallback room_id");
        assert_eq!(dls_no_name.meta.title, "直播间 888999");

        assert!(
            spec_from_dyn_live_user(&DynLiveUser {
                room_id: 0,
                ..dyn_live
            })
            .is_none(),
            "room_id 0 rejected"
        );
    }

    #[test]
    fn spec_from_library_items_handles_types_and_skips_invalid() {
        let hist_archive = HistoryItem {
            title: "历史视频".into(),
            cover: "https://example.test/h.jpg".into(),
            input: "BV1GJ411x7h7".into(),
            kid: 1,
            business: "archive".into(),
            oid: 1,
            view_at: 100,
            author_name: "UP".into(),
            duration: 120,
            progress: 30,
            live_status: None,
            pgc: None,
        };
        assert_eq!(
            spec_from_history_item(&hist_archive).unwrap().key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }
        );

        let hist_pgc = HistoryItem {
            input: String::new(),
            business: "pgc".into(),
            pgc: Some(PgcId::Episode(8888)),
            ..hist_archive.clone()
        };
        let pgc_spec = spec_from_history_item(&hist_pgc).expect("pgc history");
        assert_eq!(
            pgc_spec.key,
            TabKey::Pgc {
                season_id: 0,
                ep_id: 8888
            }
        );
        assert_eq!(
            pgc_spec.target,
            TabTarget::Pgc {
                season_id: 0,
                ep_id: Some(8888)
            }
        );

        let hist_live = HistoryItem {
            input: String::new(),
            business: "live".into(),
            oid: 55555,
            pgc: None,
            ..hist_archive.clone()
        };
        assert_eq!(
            spec_from_history_item(&hist_live).unwrap().key,
            TabKey::Live { room_id: 55555 }
        );

        let hist_article = HistoryItem {
            input: "cv1234".into(),
            business: "article".into(),
            oid: 1234,
            pgc: None,
            ..hist_archive
        };
        assert!(spec_from_history_item(&hist_article).is_none());

        let toview = ToviewItem {
            title: "稍后再看".into(),
            cover: String::new(),
            input: "BV1GJ411x7h7".into(),
            aid: 777,
            owner_name: "UP".into(),
            add_at: 0,
            progress: 0,
            duration: 60,
        };
        let tv_spec = spec_from_toview_item(&toview).expect("toview");
        assert_eq!(
            tv_spec.key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 777
            }
        );

        let fav_ok = FavResourceItem {
            title: "收藏视频".into(),
            cover: String::new(),
            input: "av12345".into(),
            aid: 12345,
            resource_type: 2,
            invalid: false,
            duration: 60,
            upper_name: "UP".into(),
            play_count: 10,
            fav_time: 0,
        };
        let fv = spec_from_fav_item(&fav_ok).expect("valid fav");
        assert_eq!(
            fv.target,
            TabTarget::Archive {
                bvid: String::new(),
                aid: 12345,
                cid: None
            }
        );
        assert!(
            spec_from_fav_item(&FavResourceItem {
                invalid: true,
                ..fav_ok
            })
            .is_none(),
            "expired fav item must be skipped"
        );
    }

    #[test]
    fn spec_from_dynamics_related_rich_links_and_rail() {
        let author = DynAuthor {
            mid: 1,
            name: "作者".into(),
            ..Default::default()
        };
        let mk_entry = |body: DynBody| DynamicsEntry {
            dyn_id: "1".into(),
            author: author.clone(),
            pinned: false,
            stat: DynStat::default(),
            content: DynContent {
                topic: None,
                title: None,
                nodes: Vec::new(),
                truncated: false,
                article: false,
                body,
            },
        };

        let dyn_video = mk_entry(DynBody::Video(DynVideo {
            item: FeedItem {
                bvid: "BV1GJ411x7h7".into(),
                cid: 0,
                title: "动态视频".into(),
                owner_name: String::new(),
                owner_mid: 1,
                cover: String::new(),
                duration: 10,
                view: 0,
                danmaku: None,
                like: None,
                pubdate: 0,
                rank: None,
                dislike: None,
            },
            danmaku: 0,
        }));
        let dv = spec_from_dyn_entry(&dyn_video).expect("dyn video");
        assert_eq!(dv.meta.subtitle, "作者");

        let dyn_live = mk_entry(DynBody::Live(DynLive {
            room_id: 9999,
            title: "直播标题".into(),
            cover: String::new(),
            live: true,
            area: String::new(),
            watched: String::new(),
        }));
        assert_eq!(
            spec_from_dyn_entry(&dyn_live).unwrap().key,
            TabKey::Live { room_id: 9999 }
        );

        let dyn_pgc = mk_entry(DynBody::Media(DynMedia {
            kind: MediaKind::Pgc {
                target: PgcId::Episode(1234),
            },
            title: "第1话".into(),
            cover: String::new(),
            badge: String::new(),
            duration: 0,
            play: 0,
            danmaku: 0,
        }));
        assert_eq!(
            spec_from_dyn_entry(&dyn_pgc).unwrap().key,
            TabKey::Pgc {
                season_id: 0,
                ep_id: 1234
            }
        );

        let dyn_ugc = mk_entry(DynBody::Media(DynMedia {
            kind: MediaKind::UgcSeason { aid: 54321 },
            title: "合集更新".into(),
            cover: String::new(),
            badge: String::new(),
            duration: 0,
            play: 0,
            danmaku: 0,
        }));
        assert_eq!(
            spec_from_dyn_entry(&dyn_ugc).unwrap().target,
            TabTarget::Archive {
                bvid: String::new(),
                aid: 54321,
                cid: None
            }
        );

        assert!(spec_from_dyn_entry(&mk_entry(DynBody::Text)).is_none());
        assert!(
            spec_from_dyn_entry(&mk_entry(DynBody::Pics(vec![DynPic {
                url: "https://example.test/1.jpg".into(),
                width: 10,
                height: 10
            }])))
            .is_none()
        );
        assert!(
            spec_from_dyn_entry(&mk_entry(DynBody::Compact(DynCompact {
                kind: bili_api::CompactKind::Music,
                title: "音乐".into(),
                subtitle: String::new(),
                cover: String::new(),
                badge: String::new(),
            })))
            .is_none()
        );

        let fwd_orig = DynForward::Orig {
            dyn_id: "2".into(),
            author: author.clone(),
            content: dyn_live.content.clone(),
        };
        assert_eq!(
            spec_from_dyn_forward(&fwd_orig).unwrap().key,
            TabKey::Live { room_id: 9999 }
        );
        assert!(
            spec_from_dyn_forward(&DynForward::Unavailable {
                tip: "已删除".into()
            })
            .is_none()
        );

        let rel_arc = RelatedData::Archive(RelatedItem {
            bvid: "BV1GJ411x7h7".into(),
            title: "相关视频".into(),
            pic: String::new(),
            duration: 30,
            owner_mid: 1,
            owner_name: "UP".into(),
            view: 10,
            danmaku: 1,
        });
        assert_eq!(
            spec_from_related(&rel_arc).unwrap().key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }
        );
        let rel_pgc = RelatedData::Pgc(PgcRelatedItem {
            season_id: 300,
            season_type: Some(1),
            title: "相关番剧".into(),
            cover: String::new(),
            index_show: Some("全12话".into()),
        });
        assert_eq!(
            spec_from_related(&rel_pgc).unwrap().key,
            TabKey::Pgc {
                season_id: 300,
                ep_id: 0
            }
        );

        // Rich links: BV / av / ss / ep / live -> Some; article / space / external / seek / short -> None.
        let url_link = |u: &str| RichLink::Open(RichTarget::Url(u.to_owned()));
        assert_eq!(
            spec_from_rich_link(&url_link("https://www.bilibili.com/video/BV1GJ411x7h7"))
                .unwrap()
                .key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }
        );
        assert_eq!(
            spec_from_rich_link(&url_link("https://www.bilibili.com/video/av170001"))
                .unwrap()
                .target,
            TabTarget::Archive {
                bvid: String::new(),
                aid: 170001,
                cid: None
            }
        );
        assert_eq!(
            spec_from_rich_link(&url_link("https://www.bilibili.com/bangumi/play/ss42290"))
                .unwrap()
                .key,
            TabKey::Pgc {
                season_id: 42290,
                ep_id: 0
            }
        );
        assert_eq!(
            spec_from_rich_link(&url_link("https://www.bilibili.com/bangumi/play/ep3001"))
                .unwrap()
                .key,
            TabKey::Pgc {
                season_id: 0,
                ep_id: 3001
            }
        );
        assert_eq!(
            spec_from_rich_link(&url_link("https://live.bilibili.com/23929781"))
                .unwrap()
                .key,
            TabKey::Live { room_id: 23929781 }
        );
        assert!(spec_from_rich_link(&url_link("https://www.bilibili.com/read/cv12345")).is_none());
        assert!(spec_from_rich_link(&url_link("https://space.bilibili.com/12345")).is_none());
        assert!(spec_from_rich_link(&url_link("https://example.com")).is_none());
        assert!(spec_from_rich_link(&url_link("https://b23.tv/abcde")).is_none());
        assert!(spec_from_rich_link(&RichLink::Seek(10)).is_none());

        let live = spec_from_rail_target(None, Some(23929781), "", "", "主播", "").unwrap();
        assert_eq!(live.target, TabTarget::Live { room_id: 23929781 });
        assert_eq!(live.key, TabKey::Live { room_id: 23929781 });
        assert!(live.meta.is_live);
        assert_eq!(live.meta.title, "直播间 23929781");
        assert_eq!(live.meta.subtitle, "主播");
        assert!(spec_from_rail_target(None, Some(0), "", "", "", "").is_none());
        assert_eq!(
            spec_from_rail_target(Some(PgcId::Season(99)), None, "", "番剧", "", "")
                .unwrap()
                .key,
            TabKey::Pgc {
                season_id: 99,
                ep_id: 0
            }
        );
        assert_eq!(
            spec_from_rail_target(None, None, "BV1GJ411x7h7", "视频", "", "")
                .unwrap()
                .key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }
        );
        assert!(spec_from_rail_target(None, None, "cv1234", "专栏", "", "").is_none());

        // SearchUpCard recent upload & ArticleEmbedCard video vs article.
        let up_vid = UpVideo {
            bvid: "BV1GJ411x7h7".into(),
            title: "UP投稿".into(),
            cover: "https://example.test/u.jpg".into(),
            ..UpVideo::default()
        };
        let uv = spec_from_up_video(&up_vid, "测试UP").expect("up video");
        assert_eq!(
            uv.key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }
        );
        assert_eq!(uv.meta.subtitle, "测试UP");
        assert!(spec_from_up_video(&UpVideo::default(), "UP").is_none());

        let embed_bv = ArticleCard::Video {
            bvid: "BV1GJ411x7h7".into(),
            title: "内嵌视频".into(),
            cover: "https://example.test/e.jpg".into(),
            desc: String::new(),
            duration: String::new(),
            author: "作者".into(),
            play: String::new(),
            danmaku: String::new(),
        };
        assert_eq!(
            spec_from_article_card(&embed_bv).unwrap().key,
            TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }
        );
        let embed_av = ArticleCard::Video {
            bvid: "av170001".into(),
            title: "内嵌AV".into(),
            cover: String::new(),
            desc: String::new(),
            duration: String::new(),
            author: String::new(),
            play: String::new(),
            danmaku: String::new(),
        };
        assert_eq!(
            spec_from_article_card(&embed_av).unwrap().target,
            TabTarget::Archive {
                bvid: String::new(),
                aid: 170001,
                cid: None
            }
        );
        let embed_art = ArticleCard::Article {
            opus_id: "123".into(),
            title: "内嵌专栏".into(),
            cover: None,
            author: String::new(),
            view: String::new(),
        };
        assert!(spec_from_article_card(&embed_art).is_none());
        assert!(
            spec_from_article_card(&ArticleCard::Other {
                text: "other".into()
            })
            .is_none()
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn attach_tab_open_widget_button_and_article_embed_zero_cycles() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::Duration;

        let criticals_or_warnings = Arc::new(AtomicU32::new(0));
        {
            let count = Arc::clone(&criticals_or_warnings);
            glib::log_set_writer_func(move |level, fields| {
                if matches!(level, glib::LogLevel::Critical | glib::LogLevel::Warning) {
                    let msg = fields
                        .iter()
                        .find(|f| f.key() == "MESSAGE")
                        .and_then(|f| f.value_str())
                        .unwrap_or("");
                    if !msg.contains("gdk_frame_timings_submitted")
                        && !msg.contains("No IM module matching")
                    {
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                }
                glib::log_writer_default(level, fields)
            });
        }

        adw::init().expect("display");
        crate::theme::install();
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.AttachTabOpenTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).expect("register app");
        let sentinel = gtk4::Window::builder().application(&app).build();
        let coord = AppCoordinator::new(
            &app,
            Duration::from_secs(60),
            "no".to_owned(),
            crate::VideoPath::Offload,
        )
        .expect("coordinator");
        let toasts = adw::ToastOverlay::new();
        let hooks = TabOpenHooks::for_main(&coord, &toasts);

        let btn = gtk4::Button::with_label("UP视频缩略图");
        let bv_spec = spec_from_input_with_meta("BV1GJ411x7h7", "视频", "UP", "").expect("bv");
        attach_tab_open_widget(&btn, hooks.clone(), bv_spec);

        let embed_card = ArticleCard::Video {
            bvid: "av170001".into(),
            title: "内嵌AV视频".into(),
            cover: String::new(),
            desc: String::new(),
            duration: "01:00".into(),
            author: "作者".into(),
            play: "100".into(),
            danmaku: "5".into(),
        };
        let embed = crate::widgets::article_embed_card::ArticleEmbedCard::new(&embed_card, None);
        let av_spec = spec_from_article_card(&embed_card).expect("av");
        attach_tab_open_widget(&embed, hooks, av_spec);

        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        holder.append(&btn);
        holder.append(&embed);
        toasts.set_child(Some(&holder));
        let win = adw::ApplicationWindow::builder()
            .application(&app)
            .decorated(false)
            .default_width(560)
            .default_height(320)
            .content(&toasts)
            .build();
        win.present();

        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = std::time::Instant::now() + Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        pump(100);

        btn.activate_action("tab-open.open-bg", None)
            .expect("button open-bg");
        embed
            .activate_action("tab-open.open-bg", None)
            .expect("embed open-bg");
        assert_eq!(
            coord.pending_background_keys(),
            vec![
                TabKey::Archive {
                    bvid: "BV1GJ411x7h7".into(),
                    aid: 0,
                },
                TabKey::Archive {
                    bvid: String::new(),
                    aid: 170001,
                },
            ]
        );

        // Trigger real right-click on both widgets to materialize their popovers
        // and verify clean unparenting on destroy with zero GTK warnings.
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
        {
            for widget in [btn.upcast_ref::<gtk4::Widget>(), embed.upcast_ref()] {
                if let Some(pt) = widget.compute_point(
                    &win,
                    &gtk4::graphene::Point::new(
                        widget.width() as f32 / 2.0,
                        widget.height() as f32 / 2.0,
                    ),
                ) {
                    let _ = std::process::Command::new("xdotool")
                        .args([
                            "mousemove",
                            &(pt.x().round() as i32).to_string(),
                            &(pt.y().round() as i32).to_string(),
                        ])
                        .status();
                    let _ = std::process::Command::new("xdotool")
                        .args(["mousedown", "3"])
                        .status();
                    let _ = std::process::Command::new("xdotool")
                        .args(["mouseup", "3"])
                        .status();
                    pump(60);
                    let _ = std::process::Command::new("xdotool")
                        .args(["key", "Escape"])
                        .status();
                    pump(40);
                }
            }
        }

        let weak_btn = btn.downgrade();
        let weak_embed = embed.downgrade();
        holder.remove(&btn);
        holder.remove(&embed);
        drop(btn);
        drop(embed);
        win.close();
        pump(100);
        assert!(
            weak_btn.upgrade().is_none(),
            "attached Button must drop cleanly with zero cycles"
        );
        assert!(
            weak_embed.upgrade().is_none(),
            "attached ArticleEmbedCard must drop cleanly with zero cycles"
        );
        sentinel.destroy();
        drop(coord);
        pump(40);
        assert_eq!(
            criticals_or_warnings.load(Ordering::Relaxed),
            0,
            "attach_tab_open_widget must emit zero GTK warnings/criticals on destroy"
        );
    }
}
