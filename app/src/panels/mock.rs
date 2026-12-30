//! Static stand-in panels for the layout editor preview.
//! No network, no `Player`, no covers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk4::prelude::*;
use libadwaita as adw;

use crate::layout_build::PanelFactory;
use crate::layout_config::PanelId;
use crate::panels::{hide_header_in_tabs, panel_header};
use crate::theme;

const MOCK_MIN: i32 = 80;

pub struct MockFactory {
    pub selected: Option<PanelId>,
    pub on_select: Rc<dyn Fn(PanelId)>,
    pub created: Rc<RefCell<HashMap<PanelId, gtk4::Widget>>>,
}

impl PanelFactory for MockFactory {
    fn create(&self, id: PanelId) -> gtk4::Widget {
        let inner = match id {
            PanelId::Video => mock_video(),
            PanelId::Intro => mock_intro(),
            PanelId::Parts => mock_parts(),
            PanelId::Comments => mock_comments(),
            PanelId::Related => mock_related(),
            PanelId::LiveInfo => mock_live_info(),
            PanelId::LiveChat => mock_live_chat(),
        };
        let widget = wrap_panel(id, inner, self.selected == Some(id), &self.on_select);
        self.created.borrow_mut().insert(id, widget.clone());
        widget
    }
}

fn wrap_panel(
    id: PanelId,
    inner: gtk4::Widget,
    selected: bool,
    on_select: &Rc<dyn Fn(PanelId)>,
) -> gtk4::Widget {
    let wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    wrap.add_css_class("bilinux-mock-panel");
    if id != PanelId::Video {
        wrap.add_css_class(theme::PANEL_SURFACE);
    }
    wrap.set_hexpand(true);
    wrap.set_vexpand(true);
    wrap.set_size_request(MOCK_MIN, MOCK_MIN);
    if selected {
        wrap.add_css_class("bilinux-mock-selected");
    }
    wrap.append(&inner);
    let click = gtk4::GestureClick::new();
    let on_select = Rc::clone(on_select);
    click.connect_released(move |_, _, _, _| on_select(id));
    wrap.add_controller(click);
    wrap.upcast()
}

fn mock_video() -> gtk4::Widget {
    let icon = gtk4::Image::from_icon_name(crate::icons::PLAY);
    icon.set_pixel_size(32);
    icon.set_halign(gtk4::Align::Center);
    let label = gtk4::Label::builder()
        .label("视频")
        .css_classes(["title-3"])
        .build();
    let col = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    col.set_halign(gtk4::Align::Center);
    col.set_valign(gtk4::Align::Center);
    col.append(&icon);
    col.append(&label);
    let center = gtk4::CenterBox::new();
    center.set_center_widget(Some(&col));
    center.add_css_class("bilinux-mock-video");
    center.set_hexpand(true);
    center.set_vexpand(true);
    center.upcast()
}

fn with_mock_header(
    title: &str,
    count: Option<&str>,
    end: Option<&gtk4::Widget>,
    body: gtk4::Box,
) -> gtk4::Widget {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root.set_hexpand(true);
    root.set_vexpand(true);
    let count_label = count.map(|text| gtk4::Label::new(Some(text)));
    let header = panel_header(title, count_label.as_ref(), end);
    hide_header_in_tabs(&header);
    root.append(&header);
    root.append(&body);
    root.upcast()
}

fn mock_intro() -> gtk4::Widget {
    let title = gtk4::Label::builder()
        .label("周末不赶路，去河边走走")
        .wrap(true)
        .xalign(0.0)
        .css_classes(["title-4"])
        .build();
    let avatar = adw::Avatar::new(32, Some("一碗栗子粥"), true);
    let name = gtk4::Label::builder()
        .label("一碗栗子粥")
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["heading"])
        .build();
    let owner = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    owner.set_margin_top(4);
    owner.append(&avatar);
    owner.append(&name);
    let stats = dim_line("1.2万 次播放 · 340 条弹幕");
    let line1 = dim_line("睡个懒觉，再去河边的小路散散步。");
    let line2 = dim_line("路上买了热乎的面包，坐着吹了会儿风。");
    let col = padded_col();
    col.append(&title);
    col.append(&owner);
    col.append(&stats);
    col.append(&line1);
    col.append(&line2);
    with_mock_header("简介", None, None, col)
}

fn mock_parts() -> gtk4::Widget {
    let col = padded_col();
    for (i, title) in [
        "慢慢吃个早饭",
        "沿着河边散步",
        "逛逛街角小店",
        "带着晚霞回家",
    ]
    .iter()
    .enumerate()
    {
        col.append(
            &gtk4::Label::builder()
                .label(format!("P{} {title}", i + 1))
                .xalign(0.0)
                .build(),
        );
    }
    with_mock_header("分P", Some("1/4"), None, col)
}

fn mock_comments() -> gtk4::Widget {
    let sort = gtk4::Label::builder()
        .label("热度 · 时间")
        .css_classes(["caption", "dim-label"])
        .build();
    let col = padded_col();
    for (name, text) in [
        ("橘子汽水慢慢喝", "看完也想出门走走了。"),
        ("晚饭吃什么呀", "刚吃完饭，正好跟着散个步。"),
        ("窗台上的薄荷", "这条小路看着就很舒服。"),
        ("周末睡到自然醒", "不赶时间的周末真好。"),
        ("小熊的帆布袋", "那个面包看起来好香！"),
    ] {
        col.append(&comment_row(name, text));
    }
    with_mock_header("评论", Some("128 条"), Some(sort.upcast_ref()), col)
}

fn mock_related() -> gtk4::Widget {
    let col = padded_col();
    for (title, owner) in [
        (
            "在阳台种点小葱，做饭随手就能摘",
            "窗边的小花盆 · 8600 次播放",
        ),
        ("一个人的晚饭，也要好好吃", "饭点到了 · 2.3万 次播放"),
        ("下过雨的小巷，适合慢慢走", "口袋里的晴天 · 1.5万 次播放"),
        ("收拾完房间，给自己泡杯茶", "半杯乌龙 · 6700 次播放"),
    ] {
        col.append(&related_row(title, owner));
    }
    with_mock_header("相关", None, None, col)
}

fn mock_live_info() -> gtk4::Widget {
    let title = gtk4::Label::builder()
        .label("下班啦，一起做顿家常晚饭")
        .wrap(true)
        .xalign(0.0)
        .css_classes([theme::PANEL_TITLE])
        .build();
    let info = dim_line(
        "直播中 | 房间号 123456 | 137 人在线 | 人气 1.2万 | 累计 1.2万 人看过 | 已开播 42 分钟",
    );
    let avatar = adw::Avatar::new(48, Some("小锅咕嘟咕嘟"), true);
    let name = gtk4::Label::builder()
        .label("小锅咕嘟咕嘟")
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["heading"])
        .build();
    let fans = dim_line("粉丝 12.3万");
    let text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk4::Align::Center);
    text.append(&name);
    text.append(&fans);
    // Stand-in only: not a target, so clicks select the panel.
    let follow = gtk4::Button::builder()
        .label("关注")
        .valign(gtk4::Align::Center)
        .can_target(false)
        .css_classes(["pill", "suggested-action"])
        .build();
    let streamer = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    streamer.set_margin_top(4);
    streamer.append(&avatar);
    streamer.append(&text);
    streamer.append(&follow);
    let col = padded_col();
    col.append(&title);
    col.append(&info);
    col.append(&streamer);
    col.upcast()
}

fn mock_live_chat() -> gtk4::Widget {
    let col = padded_col();
    for (name, text) in [
        ("米饭再来半碗", "今天做番茄炒蛋吗？"),
        ("刚好路过的猫", "端着碗来蹲开饭了"),
        ("晚风吹过阳台", "这个香味仿佛飘过来了"),
        ("荷包蛋要溏心", "我也准备去煮饭啦"),
    ] {
        let name_l = gtk4::Label::builder()
            .label(format!("{name}："))
            .css_classes(["caption", "accent"])
            .build();
        let text_l = gtk4::Label::builder()
            .label(text)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["caption"])
            .build();
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        row.append(&name_l);
        row.append(&text_l);
        col.append(&row);
    }
    col.upcast()
}

fn comment_row(name: &str, text: &str) -> gtk4::Widget {
    let avatar = adw::Avatar::new(24, Some(name), true);
    let name_l = gtk4::Label::builder()
        .label(name)
        .xalign(0.0)
        .css_classes(["caption", "heading"])
        .build();
    let text_l = gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["caption"])
        .build();
    let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    text_col.set_hexpand(true);
    text_col.append(&name_l);
    text_col.append(&text_l);
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.append(&avatar);
    row.append(&text_col);
    row.upcast()
}

fn related_row(title: &str, subtitle: &str) -> gtk4::Widget {
    let thumb = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    thumb.add_css_class("card");
    thumb.set_size_request(64, 36);
    let title = gtk4::Label::builder()
        .label(title)
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    let sub = dim_line(subtitle);
    let text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&title);
    text.append(&sub);
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.append(&thumb);
    row.append(&text);
    row.upcast()
}

fn dim_line(text: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "caption"])
        .build()
}

fn padded_col() -> gtk4::Box {
    gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .margin_start(8)
        .margin_end(8)
        .margin_top(8)
        .margin_bottom(8)
        .build()
}

#[cfg(test)]
mod tests {
    #[test]
    fn layout_editor_copy_uses_everyday_language() {
        for (name, source) in [
            ("mock.rs", include_str!("mock.rs")),
            (
                "layout_editor.rs",
                include_str!("../pages/layout_editor.rs"),
            ),
        ] {
            // Exclude test fixtures and comments; check literal text, including
            // multiline strings, without constructing GTK widgets or a player.
            let production = source.split("\n#[cfg(test)]").next().unwrap();
            let code = production
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            for literal in code.split('"').skip(1).step_by(2) {
                let text = literal.to_lowercase();
                for term in [
                    "token",
                    "placeholder",
                    "invariant",
                    "示例",
                    "占位",
                    "出帧",
                    "发请求",
                    "不连弹幕",
                    "用户甲",
                    "用户乙",
                    "用户丙",
                    "用户丁",
                    "用户戊",
                    "布局约束",
                    "布局配置",
                    "加载真实内容",
                    "新消息追加",
                    "最多保留",
                    "点面板可选中",
                    "相关视频 {i}",
                    "第{i}集",
                ] {
                    assert!(
                        !text.contains(term),
                        "{name} contains internal copy {term:?} in {literal:?}"
                    );
                }
            }
        }
    }
}
