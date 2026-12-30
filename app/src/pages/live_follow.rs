//! 正在直播的关注: every followed streamer who is live now, as live-room
//! cards. Pushed into the current destination's nav from the 直播 tab's
//! 我的关注 block (「查看全部 ›」 or the 「…」 slot); it shows the block's
//! list and shares refreshes with the block.

use std::rc::Rc;

use bili_api::LiveRoomItem;
use gtk4::gio;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::pages::live_discover::{OpenRoomFn, room_grid};
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::widgets::grid_end::GridEndOverlay;
use crate::widgets::search_result_card::LiveRoomObject;

/// Navigation tag of the page.
pub const TAG: &str = "live-follow";

/// Build the page for `rooms`; a card activation calls `open(room_id)`.
pub fn build(
    rooms: &[LiveRoomItem],
    cache: &Rc<CoverCache>,
    open: OpenRoomFn,
    tab_open: Option<TabOpenHooks>,
) -> adw::NavigationPage {
    let toolbar = toolbar(rooms, cache, open, tab_open);
    adw::NavigationPage::with_tag(&toolbar, "正在直播的关注", TAG)
}

pub(super) fn toolbar(
    rooms: &[LiveRoomItem],
    cache: &Rc<CoverCache>,
    open: OpenRoomFn,
    tab_open: Option<TabOpenHooks>,
) -> adw::ToolbarView {
    let items = gio::ListStore::new::<LiveRoomObject>();
    for room in rooms {
        items.append(&LiveRoomObject::new(room.clone()));
    }
    let (grid, scrolled) = room_grid(&items, cache, tab_open);
    grid.connect_activate(move |grid, position| {
        let room = grid
            .model()
            .and_then(|m| m.item(position))
            .and_downcast::<LiveRoomObject>()
            .map(|o| o.item().room_id);
        if let Some(room) = room {
            open(room);
        }
    });
    let content: gtk4::Widget = if rooms.is_empty() {
        adw::StatusPage::builder()
            .title("关注的主播都没有在直播")
            .description("开播后会出现在这里")
            .icon_name(crate::icons::PERSON)
            .css_classes([theme::STATUS_PAGE])
            .build()
            .upcast()
    } else {
        let end = GridEndOverlay::new(&scrolled, &grid);
        end.set_end(true, true);
        end.widget().clone().upcast()
    };
    let header = crate::widgets::page_chrome::header_bar();
    crate::widgets::page_chrome::page_toolbar(&header, &[], &content)
}
