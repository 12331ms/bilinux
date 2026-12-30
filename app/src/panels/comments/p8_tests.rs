use super::*;
use crate::vod::playback::tests::{LocalMock, query};
use libadwaita::prelude::*;
use serde_json::json;
use std::time::{Duration, Instant};

struct Host {
    client: Client,
    cache: Rc<CoverCache>,
    target: Cell<ReplyTarget>,
    generation: Cell<u32>,
    writable: Cell<bool>,
    notices: RefCell<Vec<String>>,
}
impl CommentsHost for Host {
    fn client(&self) -> &Client {
        &self.client
    }
    fn cache(&self) -> &Rc<CoverCache> {
        &self.cache
    }
    fn generation(&self) -> u32 {
        self.generation.get()
    }
    fn target(&self) -> Option<ReplyTarget> {
        Some(self.target.get())
    }
    fn write_allowed(&self) -> bool {
        self.writable.get()
    }
    fn toast(&self, text: &str) {
        self.notices.borrow_mut().push(text.to_owned());
    }
    fn open_space(&self, _: i64, _: String) {}
    fn time_links(&self) -> bool {
        true
    }
}
fn make_host(server: &LocalMock) -> Rc<Host> {
    let client = server.client();
    Rc::new(Host {
        cache: CoverCache::new(client.clone()),
        client,
        target: Cell::new(ReplyTarget::archive(4001)),
        generation: Cell::new(0),
        writable: Cell::new(false),
        notices: RefCell::new(Vec::new()),
    })
}
fn reply(id: u64) -> serde_json::Value {
    json!({"rpid":id,"root":0,"parent":0,"rcount":1,"member":{"mid":"2222","uname":"fixture author"},"content":{"message":"fixture comment 0:01"}})
}
fn main_page() -> serde_json::Value {
    json!({"code":0,"data":{"cursor":{"is_end":true},"replies":[reply(12)]}})
}
fn children() -> serde_json::Value {
    json!({"code":0,"data":{"root":reply(12),"replies":[],"page":{"num":1,"size":20,"count":0}}})
}
fn pump(until: impl Fn() -> bool) {
    let ctx = glib::MainContext::default();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        while ctx.pending() {
            ctx.iteration(false);
        }
        if until() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(until(), "bounded comments check");
}
fn make_window(panel: &Rc<CommentsPanel>) -> gtk4::Window {
    let window = gtk4::Window::builder()
        .default_width(600)
        .default_height(500)
        .child(&panel.widget)
        .build();
    crate::app_window::reset_stale_focus_chain(&window);
    window
}

#[test]
fn pgc_comment_link_intents_keep_known_season_unknown_episode_and_explicit_zero() {
    for (url, ss, id, start) in [
        (
            "https://www.bilibili.com/bangumi/play/ss1000?t=0",
            Some(1000),
            bili_api::PgcId::Season(1000),
            Some(0.0),
        ),
        (
            "https://www.bilibili.com/bangumi/play/ep3002?t=12.5",
            None,
            bili_api::PgcId::Episode(3002),
            Some(12.5),
        ),
    ] {
        assert_eq!(
            in_place_pgc(&bili_api::RichTarget::Url(url.into())),
            Some(crate::panels::PlayTarget::Pgc {
                season_id: ss,
                intent: bili_api::PgcRef { id, start }
            })
        );
    }
    assert_eq!(
        in_place_pgc(&bili_api::RichTarget::Url(
            "https://www.bilibili.com/bangumi/play/ep0".into()
        )),
        None
    );
    assert_eq!(
        in_place_video(&bili_api::RichTarget::Url(
            "https://www.bilibili.com/video/BV1GJ411x7h7".into()
        )),
        Some("BV1GJ411x7h7".into())
    );
}

#[test]
#[ignore = "Xvfb/local mock/temp profile only, no credentials"]
fn pgc_comments_first_map_sort_target_thread_anchor_abort_and_readonly_controls_widget_checks() {
    assert!(
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp config"))
            .starts_with("/tmp")
    );
    gtk4::init().expect("Xvfb");
    libadwaita::init().expect("adwaita");
    let main = "/x/v2/reply/wbi/main";
    let child = "/x/v2/reply/reply";
    let (server, release) = LocalMock::with_held_response(
        vec![(main, vec![main_page()]), (child, vec![children()])],
        main,
    );
    let host = make_host(&server);
    let panel = CommentsPanel::new(host.clone());
    assert_eq!(server.count(main), 0, "not mapped: no comment read");
    let window = make_window(&panel);
    window.present();
    pump(|| server.count(main) == 1);
    let old = panel.main_job.test_handle().expect("main job");
    panel.set_sort(ReplySort::Time);
    pump(|| server.count(main) == 2 && old.is_finished());
    let current = panel
        .main_job
        .test_handle()
        .expect("replacement job survives old completion");
    assert!(!current.is_finished());
    release.store(true, std::sync::atomic::Ordering::Release);
    pump(|| panel.items().n_items() == 1 && panel.model.borrow().active().phase == Phase::Idle);
    assert!(
        host.notices.borrow().is_empty(),
        "cancellation never becomes a failure toast"
    );
    // Supply the real viewer projection directly, never manufacture cookies
    // or pretend that readonly is logged-out. Ownership remains intact.
    panel.viewer_mid.set(2222);
    panel.refresh_composer();
    let obj = panel
        .items()
        .item(0)
        .and_downcast::<ReplyObject>()
        .expect("row");
    obj.set_viewer(2222);
    assert!(obj.is_own() && !obj.write_allowed());
    let row = ReplyRow::new(&host.cache);
    row.set_on_link(Some(Rc::new(|_| {})), true);
    row.bind(&obj);
    let action = Rc::new(Cell::new(0));
    let a = action.clone();
    row.connect_action(move |_, _| a.set(a.get() + 1));
    let mut widgets = vec![row.clone().upcast::<gtk4::Widget>()];
    let mut i = 0;
    while i < widgets.len() {
        let mut c = widgets[i].first_child();
        while let Some(w) = c {
            c = w.next_sibling();
            widgets.push(w);
        }
        i += 1;
    }
    let mut guarded = 0;
    for button in widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk4::Button>())
    {
        if button
            .tooltip_text()
            .is_some_and(|t| t.contains("仅支持查看"))
        {
            guarded += 1;
            assert!(!button.is_sensitive());
            button.emit_clicked();
        }
    }
    assert_eq!(
        guarded, 3,
        "like/dislike/reply all expose the readonly capability"
    );
    assert_eq!(
        action.get(),
        0,
        "synthetic clicks cannot bypass disabled write controls"
    );
    row.activate_action("reply.copy", None)
        .expect("copy remains a reading action");
    panel.on_row_action(&obj, RowAction::Reply);
    assert!(panel.composer.target().is_none());
    assert_eq!(host.target.get(), ReplyTarget::archive(4001));
    panel.open_thread(&obj, 0);
    pump(|| {
        panel
            .thread
            .borrow()
            .as_ref()
            .is_some_and(|v| !v.model.loading)
    });
    assert!(
        panel.thread_visible(),
        "readonly does not disable thread reading"
    );
    panel.close_thread();
    release.store(false, std::sync::atomic::Ordering::Release);
    panel.reload_target();
    pump(|| server.count(main) == 3);
    let old = panel.main_job.test_handle().expect("old target job");
    host.target.set(ReplyTarget::archive(4002));
    host.generation.set(1);
    panel.reload_target();
    pump(|| server.count(main) == 4 && old.is_finished());
    assert!(panel.main_job.test_handle().is_some());
    release.store(true, std::sync::atomic::Ordering::Release);
    pump(|| panel.items().n_items() == 1);
    assert!(
        server
            .requests()
            .iter()
            .filter(|r| r.contains(main))
            .any(|r| query(r, "oid") == Some("4002") && query(r, "type") == Some("1"))
    );
    // A real delete confirmation opened under a writable host is refused
    // when only the capability changes, even with the same generation.
    host.writable.set(true);
    panel.viewer_mid.set(2222);
    panel.refresh_composer();
    let obj = panel
        .items()
        .item(0)
        .and_downcast::<ReplyObject>()
        .expect("own row");
    obj.set_viewer(2222);
    obj.set_write_allowed(true);
    panel.request_delete(&obj);
    let dialog = gtk4::Window::list_toplevels()
        .into_iter()
        .find_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .expect("actual delete dialog");
    host.writable.set(false);
    panel.refresh_composer();
    let responded = Rc::new(Cell::new(false));
    let observed = responded.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "delete" {
            observed.set(true);
        }
    });
    dialog.response("delete");
    assert!(responded.get(), "actual confirmation response handler ran");
    assert_eq!(panel.items().n_items(), 1);
    assert!(host.notices.borrow().is_empty());
    dialog.close();
    host.writable.set(true);
    panel.refresh_composer();
    // Same viewer is restored, not a new/zero placeholder identity.
    assert_eq!(panel.viewer_mid.get(), 2222);
    assert!(panel.composer.widget().is_visible());
    panel.teardown();
    window.close();
    row.unbind();

    let (server, release) = LocalMock::with_held_response(
        vec![(main, vec![main_page()]), (child, vec![children()])],
        child,
    );
    let host = make_host(&server);
    let panel = CommentsPanel::new(host.clone());
    let window = make_window(&panel);
    window.present();
    pump(|| panel.items().n_items() == 1);
    let obj = panel
        .items()
        .item(0)
        .and_downcast::<ReplyObject>()
        .expect("root");
    panel.open_thread(&obj, 0);
    pump(|| server.count(child) == 1);
    let old = panel.thread_job.test_handle().expect("thread job");
    panel.close_thread();
    pump(|| old.is_finished());
    assert!(panel.thread.borrow().is_none());
    panel.open_anchor(ThreadAnchor {
        target: ReplyTarget::archive(4001),
        root: 12,
        focus: 0,
    });
    pump(|| server.count(child) == 2);
    let anchor = panel.anchor_job.test_handle().expect("anchor job");
    panel.open_thread(&obj, 0);
    pump(|| server.count(child) == 3 && anchor.is_finished());
    let thread = panel
        .thread_job
        .test_handle()
        .expect("new thread survives old anchor result");
    panel.teardown();
    pump(|| thread.is_finished());
    release.store(true, std::sync::atomic::Ordering::Release);
    assert!(host.notices.borrow().is_empty());
    window.close();
}

#[test]
#[ignore = "Xvfb and local mock only"]
fn sort_cache_header_and_writes() {
    use crate::pages::settings::tests::settle;
    libadwaita::init().unwrap();
    crate::theme::install();
    let main = "/x/v2/reply/wbi/main";
    let rows = (10..40).map(reply).collect::<Vec<_>>();
    let hot = json!({"code":0,"data":{"cursor":{"is_end":true,"all_count":42},"top_replies":[reply(1)],"replies":rows}});
    let time = json!({"code":0,"data":{"cursor":{"is_end":true},"top_replies":[reply(2)],"replies":[reply(12)]}});
    let server = LocalMock::new(vec![
        (main, vec![hot, time, main_page()]),
        ("/x/v2/reply/action", vec![json!({"code":0,"data":{}})]),
    ]);
    let mut host = make_host(&server);
    Rc::get_mut(&mut host).unwrap().client = server.logged_in_client();
    host.writable.set(true);
    let panel = CommentsPanel::new(host.clone());
    let window = make_window(&panel);
    window.present();
    pump(|| panel.vadj.upper() > 1000. && panel.items().n_items() == 31);
    assert_eq!(panel.main_count.label(), "42 条评论");
    assert!(panel.main_count.is_visible() && !panel.main_title.is_visible());
    let changes = Rc::new(Cell::new(0));
    for (label, property) in [
        (&panel.main_count, "visible"),
        (&panel.main_count, "label"),
        (&panel.main_title, "visible"),
    ] {
        let count = changes.clone();
        label.connect_notify_local(Some(property), move |_, _| count.set(count.get() + 1));
    }
    panel.vadj.set_value(320.);
    settle(80);
    let pos = panel.vadj.value();
    assert!(pos > 100.);
    panel.set_sort(ReplySort::Time);
    assert_eq!(
        panel.main_stack.visible_child_name().as_deref(),
        Some("status")
    );
    pump(|| panel.items().n_items() == 2);
    settle(100);
    assert_eq!(server.count(main), 2);
    panel.set_sort(ReplySort::Hot);
    assert_eq!(
        panel.main_stack.visible_child_name().as_deref(),
        Some("list")
    );
    settle(150);
    assert!(
        (panel.vadj.value() - pos).abs() <= 1.,
        "{} vs {pos}",
        panel.vadj.value()
    );
    panel.set_sort(ReplySort::Time);
    assert_eq!(
        panel.main_stack.visible_child_name().as_deref(),
        Some("list")
    );
    settle(100);
    assert_eq!(panel.vadj.value(), 0.);
    assert_eq!(server.count(main), 2);
    assert_eq!(changes.get(), 0);
    let roots = panel.items_of(12);
    assert_eq!(roots.len(), 2);
    panel.vote(&roots[0], Vote::Like);
    assert!(roots.iter().all(ReplyObject::busy));
    pump(|| roots.iter().all(|o| !o.busy() && o.like() == 1));
    panel.on_posted(Some(Reply {
        rpid: 71,
        root: 12,
        parent: 12,
        ..Default::default()
    }));
    assert!(
        roots
            .iter()
            .all(|o| o.reply().reply_count == 2 && o.reply().preview[0].rpid == 71)
    );
    panel.on_deleted(71, 12);
    assert!(
        roots
            .iter()
            .all(|o| o.reply().reply_count == 1 && o.reply().preview.is_empty())
    );
    panel.insert_main(Reply {
        rpid: 99,
        ..Default::default()
    });
    for store in &panel.stores {
        assert_eq!(CommentsPanel::main_item(store, 99).unwrap().0, 1);
    }
    panel.on_deleted(12, 0);
    assert!(panel.items_of(12).is_empty());
    host.target.set(ReplyTarget::archive(4002));
    host.generation.set(1);
    panel.reload_target();
    assert!(panel.stores.iter().all(|s| s.n_items() == 0));
    assert!(panel.model.borrow().lanes.iter().all(|lane| !lane.loaded));
    assert!(!panel.main_count.is_visible() && panel.main_title.is_visible());
    pump(|| panel.items().n_items() == 1);
    assert_eq!(server.count(main), 3);
    panel.teardown();
    window.destroy();
}
