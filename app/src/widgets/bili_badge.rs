//! Bilibili's multicolour level and verification badges. The original SVG
//! paths are embedded here, independently of the symbolic icon theme.

use std::cell::Cell;

use bili_api::OfficialKind as VerifyKind;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk};

// https://i0.hdslb.com/bfs/seed/jinkela/short/webui/user-profile/img/level_{0..6,h}.svg
// The normal levels have a white backing and a coloured cutout. The
// senior variant reverses these layers and has four white foreground paths.
const PLATE_ZERO: &str = "M20,11h-6v1H2v7.2h18V15V11z";
const PLATE_REGULAR: &str = "M19.9,11.1h-5.6v1.1H2.1v6.7h17.8v-6.7h0V11.1z";
const LEVEL_SHAPES: [&str; 8] = [
    // Level 0
    "M20.5,10H14c-0.4,0-0.6,0.3-0.6,0.6V11H1.6C1.2,11,1,11.3,1,11.6v7.8C1,19.8,1.3,20,1.6,20h18.9 c0.4,0,0.6-0.3,0.6-0.6v-8.8C21,10.2,20.8,10,20.5,10z M19.9,18.2c0,0.4-0.3,0.6-0.6,0.6h-4.1c-0.4,0-0.6-0.3-0.6-0.6v-6.4 c0-0.4,0.3-0.6,0.6-0.6h4.1c0.4,0,0.6,0.3,0.6,0.6V18.2z M12.7,16.4v-0.1v-3.4c0-0.2-0.2-0.4-0.4-0.4h-0.6c-0.2,0-0.4,0.2-0.4,0.4 v3.3L10,17.3l-1.2-1.2v-3.4c0-0.2-0.2-0.4-0.4-0.4H7.8c-0.2,0-0.4,0.2-0.4,0.4v3.5v0.1c0,0.2,0,0.4,0.1,0.4l2,2 c0.1,0.1,0.5,0.1,0.5,0.1s0.4,0,0.5-0.1l2-2C12.5,16.6,12.7,16.5,12.7,16.4z M6.5,18.5c0,0.2-0.2,0.4-0.4,0.4H2.6 c-0.2,0-0.4-0.2-0.4-0.4v-5.8c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v4.7h2.4c0.2,0,0.4,0.2,0.4,0.4V18.5z M16.4,12.6h1.6 c0.2,0,0.4,0.2,0.4,0.4V17c0,0.2-0.2,0.4-0.4,0.4h-1.6c-0.2,0-0.4-0.2-0.4-0.4v-3.9C16,12.8,16.2,12.6,16.4,12.6z",
    // Level 1
    "M13.4,10.6c0-0.3,0.2-0.6,0.6-0.6h6.5c0.3,0,0.6,0.3,0.5,0.6v8.2v0.7c0,0.3-0.2,0.6-0.6,0.6H1.6 C1.3,20,1,19.8,1,19.4v-7.8C1,11.3,1.2,11,1.6,11h11.8V10.6z M15.8,18.9h2.6c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4h-0.6 v-5.6c0-0.2-0.2-0.4-0.4-0.4h-1.4c-0.2,0-0.4,0.2-0.4,0.4v0.6c0,0.2,0.2,0.4,0.4,0.4h0.4v4.6h-0.6c-0.2,0-0.4,0.2-0.4,0.4v0.6 C15.3,18.7,15.5,18.9,15.8,18.9z M12.7,16.3v0.1c0,0.1-0.1,0.2-0.2,0.2c0,0,0,0-0.1,0.1l-2,2c-0.1,0.1-0.5,0.1-0.5,0.1 s-0.4,0-0.5-0.1l-2-2c-0.1,0-0.1-0.3-0.1-0.4v-0.1v-3.5c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4l1.2,1.2l1.2-1.2v-3.3 c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4V16.3L12.7,16.3z M2.6,18.9h3.4c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4 H3.7v-4.7c0-0.2-0.2-0.4-0.4-0.4H2.6c-0.2,0-0.4,0.2-0.4,0.4v5.8C2.2,18.7,2.4,18.9,2.6,18.9z",
    // Level 2
    "M14,10h6.5c0.3,0,0.6,0.3,0.5,0.6v8.8c0,0.3-0.2,0.6-0.6,0.6H1.6C1.3,20,1,19.8,1,19.4v-7.8 C1,11.3,1.2,11,1.6,11h11.8v-0.4C13.4,10.3,13.6,10,14,10z M19.4,15.8c0.2,0,0.4-0.2,0.4-0.4v-3.7c0-0.2-0.2-0.4-0.4-0.4H15 c-0.2,0-0.4,0.2-0.4,0.4v0.6c0,0.2,0.2,0.4,0.4,0.4h3.4v1.7H15c-0.2,0-0.4,0.2-0.4,0.4v3.7c0,0.2,0.2,0.4,0.4,0.4h4.4 c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4H16v-1.7H19.4z M12.7,16.4c0,0.1,0,0.3-0.1,0.4l-2.1,2c-0.1,0.1-0.5,0.1-0.5,0.1 s-0.4,0-0.5-0.1l-2-2c-0.1,0-0.1-0.3-0.1-0.4v-0.1v-3.5c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4l1.2,1.2l1.2-1.2v-3.3 c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4V16.4z M2.6,18.9h3.4c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4H3.7 v-4.7c0-0.2-0.2-0.4-0.4-0.4H2.6c-0.2,0-0.4,0.2-0.4,0.4v5.8C2.2,18.7,2.4,18.9,2.6,18.9z",
    // Level 3
    "M13.4,10.6c0-0.3,0.2-0.6,0.6-0.6h6.5c0.3,0,0.6,0.3,0.5,0.6v8.8c0,0.3-0.2,0.6-0.6,0.6H1.6 C1.3,20,1,19.8,1,19.4v-7.8C1,11.3,1.2,11,1.6,11h11.8V10.6z M19.4,18.9c0.2,0,0.4-0.2,0.4-0.4v-6.9c0-0.2-0.2-0.4-0.4-0.4H15 c-0.2,0-0.4,0.2-0.4,0.4v0.6c0,0.2,0.2,0.4,0.4,0.4h3.4v1.7H15c-0.2,0-0.4,0.2-0.4,0.4v0.6c0,0.2,0.2,0.4,0.4,0.4h3.4v1.7H15 c-0.2,0-0.4,0.2-0.4,0.4v0.6c0,0.2,0.2,0.4,0.4,0.4H19.4z M12.7,16.4c0,0.1,0,0.3-0.1,0.4l-2.1,2c-0.1,0.1-0.5,0.1-0.5,0.1 s-0.4,0-0.5-0.1l-2-2c-0.1,0-0.1-0.3-0.1-0.4v-0.1v-3.5c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4l1.2,1.2l1.2-1.2v-3.3 c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4V16.4z M2.6,18.9h3.4c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4H3.7 v-4.7c0-0.2-0.2-0.4-0.4-0.4H2.6c-0.2,0-0.4,0.2-0.4,0.4v5.8C2.2,18.7,2.4,18.9,2.6,18.9z",
    // Level 4
    "M13.4,10.6c0-0.3,0.2-0.6,0.6-0.6h6.5c0.3,0,0.6,0.3,0.5,0.6v8.8c0,0.3-0.2,0.6-0.6,0.6H1.6 C1.3,20,1,19.8,1,19.4v-7.8C1,11.3,1.2,11,1.6,11h11.8V10.6z M19.4,18.9c0.2,0,0.4-0.2,0.4-0.4v-6.9c0-0.2-0.2-0.4-0.4-0.4h-0.6 c-0.2,0-0.4,0.2-0.4,0.4v2.7H16v-2.7c0-0.2-0.2-0.4-0.4-0.4H15c-0.2,0-0.4,0.2-0.4,0.4v3.7c0,0.2,0.2,0.4,0.4,0.4h3.4v2.7 c0,0.2,0.2,0.4,0.4,0.4H19.4z M12.7,16.4c0,0.1,0,0.3-0.1,0.4l-2.1,2c-0.1,0.1-0.5,0.1-0.5,0.1 s-0.4,0-0.5-0.1l-2-2c-0.1-0.1-0.1-0.3-0.1-0.4v-0.1v-3.5c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4l1.2,1.2l1.2-1.2v-3.3 c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4V16.4z M2.6,18.9h3.4c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4H3.7 v-4.7c0-0.2-0.2-0.4-0.4-0.4H2.6c-0.2,0-0.4,0.2-0.4,0.4v5.8C2.2,18.7,2.4,18.9,2.6,18.9z",
    // Level 5
    "M13.4,10.6c0-0.3,0.2-0.6,0.6-0.6h6.5c0.3,0,0.6,0.3,0.5,0.6v8.8c0,0.3-0.2,0.6-0.6,0.6H1.6 C1.3,20,1,19.8,1,19.4v-7.8C1,11.3,1.2,11,1.6,11h11.8V10.6z M19.4,12.7c0.2,0,0.4-0.2,0.4-0.4v-0.7c0-0.2-0.2-0.4-0.4-0.4H15 c-0.2,0-0.4,0.2-0.4,0.4v3.7c0,0.2,0.2,0.4,0.4,0.4h3.4v1.7H15c-0.2,0-0.4,0.2-0.4,0.4v0.6c0,0.2,0.2,0.4,0.4,0.4h4.4 c0.2,0,0.4-0.2,0.4-0.4v-3.7c0-0.2-0.2-0.4-0.4-0.4H16v-1.6H19.4z M12.7,16.4c0,0.1,0,0.3-0.1,0.4l-2.1,2c-0.1,0.1-0.5,0.1-0.5,0.1 s-0.4,0-0.5-0.1l-2-2c-0.1-0.1-0.1-0.3-0.1-0.4v-0.1v-3.5c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4l1.2,1.2l1.2-1.2 v-3.3c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v3.4V16.4z M2.6,18.9h3.4c0.2,0,0.4-0.2,0.4-0.4v-0.6c0-0.2-0.2-0.4-0.4-0.4 H3.7v-4.7c0-0.2-0.2-0.4-0.4-0.4H2.6c-0.2,0-0.4,0.2-0.4,0.4v5.8C2.2,18.7,2.4,18.9,2.6,18.9z",
    // Level 6
    "M14,10c-0.4,0-0.6,0.3-0.6,0.6V11H1.6C1.2,11,1,11.3,1,11.6v7.8C1,19.8,1.3,20,1.6,20h18.8 c0.4,0,0.6-0.3,0.6-0.6v-8.8c0.1-0.3-0.2-0.6-0.5-0.6H14z M19.8,12.3c0,0.2-0.2,0.4-0.4,0.4H16v1.6h3.4c0.2,0,0.4,0.2,0.4,0.4v3.7 c0,0.2-0.2,0.4-0.4,0.4H15c-0.2,0-0.4-0.2-0.4-0.4v-6.8c0-0.2,0.2-0.4,0.4-0.4h4.4c0.2,0,0.4,0.2,0.4,0.4V12.3z M12.6,16.7 c0.1-0.1,0.1-0.2,0.1-0.4v-0.1v-3.4c0-0.2-0.2-0.4-0.4-0.4h-0.6c-0.2,0-0.4,0.2-0.4,0.4v3.3L10,17.3l-1.2-1.2v-3.4 c0-0.2-0.2-0.4-0.4-0.4H7.8c-0.2,0-0.4,0.2-0.4,0.4v3.5v0.1c0,0.2,0,0.4,0.1,0.4l2,2c0.1,0.1,0.5,0.1,0.5,0.1s0.4,0,0.5-0.1 L12.6,16.7z M6.1,18.9H2.6c-0.2,0-0.4-0.2-0.4-0.4v-5.8c0-0.2,0.2-0.4,0.4-0.4h0.6c0.2,0,0.4,0.2,0.4,0.4v4.7h2.4 c0.2,0,0.4,0.2,0.4,0.4v0.6C6.5,18.7,6.3,18.9,6.1,18.9z M18.4,17.4H16v-1.7h2.4V17.4z",
    // Senior member
    "M1.8,20.3h25.8c0.3,0,0.4,0,0.6-0.1c0.1-0.1,0.2-0.1,0.2-0.2c0.1-0.1,0.1-0.3,0.1-0.6v-8.9c0-0.3,0-0.4-0.1-0.6 c-0.1-0.1-0.1-0.2-0.2-0.2c-0.1-0.1-0.3-0.1-0.6-0.1H13.2c-0.3,0-0.4,0-0.6,0.1c-0.1,0.1-0.2,0.1-0.2,0.2c-0.1,0.1-0.1,0.3-0.1,0.6 v0.7H1.8c-0.3,0-0.4,0-0.6,0.1C1.1,11.4,1,11.5,1,11.6c-0.1,0.1-0.1,0.3-0.1,0.6v7.3c0,0.3,0,0.4,0.1,0.6c0.1,0.1,0.1,0.2,0.2,0.2 C1.3,20.3,1.5,20.3,1.8,20.3z",
];
const SENIOR_FOREGROUND: &str = concat!(
    "M21.2,15.6l3.1-4.3c0.2-0.3,0.6-0.1,0.6,0.2l-0.3,2.4h2c0.3,0,0.4,0.3,0.3,0.5l-3.1,4.3 c-0.2,0.3-0.6,0.1-0.6-0.2l0.3-2.4h-2C21.2,16.1,21,15.8,21.2,15.6z",
    "M13.6,11.6c0-0.2,0.2-0.4,0.4-0.4h4.2c0.2,0,0.4,0.2,0.4,0.4v0.5c0,0.2-0.2,0.4-0.4,0.4H15v1.8h3.3 c0.2,0,0.4,0.2,0.4,0.4v3.7c0,0.2-0.2,0.4-0.4,0.4H14c-0.2,0-0.4-0.2-0.4-0.4V11.6z M15,15.7v1.8h2.3v-1.8H15z",
    "M8.2,12.7c0.2,0,0.4,0.2,0.4,0.4v3.1l1,0.9l1-0.9v-3.1c0-0.2,0.2-0.4,0.4-0.4h0.5c0.2,0,0.4,0.2,0.4,0.4v3.6 c0,0.1,0,0.2-0.1,0.3l-2,1.8c-0.2,0.2-0.4,0.2-0.6,0l-2-1.8c-0.1-0.1-0.1-0.2-0.1-0.3v-3.6c0-0.2,0.2-0.4,0.4-0.4H8.2z",
    "M3.1,12.7c0.2,0,0.4,0.2,0.4,0.4v4.3H6c0.2,0,0.4,0.2,0.4,0.4v0.5c0,0.2-0.2,0.4-0.4,0.4H2.6 c-0.2,0-0.4-0.2-0.4-0.4v-5.3c0-0.2,0.2-0.4,0.4-0.4H3.1z",
);

// https://i0.hdslb.com/bfs/seed/jinkela/short/user-avatar/{personal,business}.svg
const WHITE_RING: &str = "M512 512m-512 0a512 512 0 1 0 1024 0 512 512 0 1 0-1024 0Z";
const DISC: &str = "M512 512m-418.909091 0a418.909091 418.909091 0 1 0 837.818182 0 418.909091 418.909091 0 1 0-837.818182 0Z";
const BOLT: &str = "M474.112 763.950545a33.28 33.28 0 0 1-14.056727 4.049455 21.038545 21.038545 0 0 1-21.317818-20.805818 19.549091 19.549091 0 0 1 1.210181-5.864727l40.494546-187.438546-167.656727 0.325818a21.224727 21.224727 0 0 1-21.876364-20.805818 20.433455 20.433455 0 0 1 9.495273-16.849454l250.181818-255.767273c4.608-2.792727 9.541818-4.747636 14.661818-4.794182a21.131636 21.131636 0 0 1 21.364364 20.852364 19.968 19.968 0 0 1-2.792728 9.774545l-40.215272 184.32h167.842909a21.178182 21.178182 0 0 1 21.643636 20.852364 20.293818 20.293818 0 0 1-9.495273 16.942545l-249.483636 255.208727z";

const LEVEL_COLORS: [u32; 8] = [
    0xc0c0c0, 0xc0c0c0, 0x8bd29b, 0x7bcdef, 0xfebb8b, 0xee672a, 0xf04c49, 0xf04c49,
];
const SENIOR: usize = 7;

fn parse(data: &str) -> gsk::Path {
    gsk::Path::parse(data).expect("built-in Bilibili badge path")
}

thread_local! {
    static LEVELS: [gsk::Path; 8] = LEVEL_SHAPES.map(parse);
    static PLATES: [gsk::Path; 2] = [PLATE_ZERO, PLATE_REGULAR].map(parse);
    static LETTERS: gsk::Path = parse(SENIOR_FOREGROUND);
    static VERIFICATION: [gsk::Path; 3] = [WHITE_RING, DISC, BOLT].map(parse);
}

fn fill(snapshot: &gtk4::Snapshot, path: &gsk::Path, rgb: u32) {
    let [_, r, g, b] = rgb.to_be_bytes();
    let color = gdk::RGBA::new(r as f32 / 255., g as f32 / 255., b as f32 / 255., 1.);
    snapshot.append_fill(path, gsk::FillRule::EvenOdd, &color);
}

const WHITE: u32 = 0xffffff;

fn level_index(level: i64, senior: bool) -> usize {
    if level >= 6 && senior {
        SENIOR
    } else {
        level.clamp(0, 6) as usize
    }
}

fn level_size(index: usize, height: i32) -> (i32, i32) {
    let width = if index == SENIOR {
        (height as f32 * 27.6 / 10.7).round() as i32
    } else {
        height * 2
    };
    (width, height)
}

// Fit the actual coloured outline into the compact logical box. The
// source SVGs round coordinates to tenths, so some extend to 21.1 or 20.1.
fn fit(snapshot: &gtk4::Snapshot, bounds: graphene::Rect, w: i32, h: i32) {
    let (w, h) = (w as f32, h as f32);
    let scale = (w / bounds.width()).min(h / bounds.height());
    snapshot.translate(&graphene::Point::new(
        (w - bounds.width() * scale) * 0.5 - bounds.x() * scale,
        (h - bounds.height() * scale) * 0.5 - bounds.y() * scale,
    ));
    snapshot.scale(scale, scale);
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct LevelBadge {
        pub(super) index: Cell<usize>,
        pub(super) height: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LevelBadge {
        const NAME: &'static str = "BilinuxLevelBadge";
        type Type = super::LevelBadge;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for LevelBadge {}

    impl WidgetImpl for LevelBadge {
        fn measure(&self, orientation: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let (w, h) = level_size(self.index.get(), self.height.get());
            let size = if orientation == gtk4::Orientation::Horizontal {
                w
            } else {
                h
            };
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let i = self.index.get();
            LEVELS.with(|paths| {
                let path = &paths[i];
                snapshot.save();
                fit(
                    snapshot,
                    path.bounds().expect("level outline"),
                    obj.width(),
                    obj.height(),
                );
                if i == SENIOR {
                    fill(snapshot, path, LEVEL_COLORS[i]);
                    LETTERS.with(|letters| fill(snapshot, letters, WHITE));
                } else {
                    PLATES.with(|plates| fill(snapshot, &plates[usize::from(i != 0)], WHITE));
                    fill(snapshot, path, LEVEL_COLORS[i]);
                }
                snapshot.restore();
            });
        }
    }

    #[derive(Default)]
    pub struct OfficialBadge {
        pub(super) kind: Cell<Option<VerifyKind>>,
        pub(super) ring: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for OfficialBadge {
        const NAME: &'static str = "BilinuxOfficialBadge";
        type Type = super::OfficialBadge;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for OfficialBadge {}

    impl WidgetImpl for OfficialBadge {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let Some(kind) = self.kind.get() else { return };
            let color = match kind {
                VerifyKind::Personal => 0xffc62e,
                VerifyKind::Organization => 0x4ac7ff,
            };
            let obj = self.obj();
            VERIFICATION.with(|[ring, disc, bolt]| {
                let outline = if self.ring.get() { ring } else { disc };
                snapshot.save();
                fit(
                    snapshot,
                    outline.bounds().expect("verification outline"),
                    obj.width(),
                    obj.height(),
                );
                if self.ring.get() {
                    fill(snapshot, ring, WHITE);
                }
                fill(snapshot, disc, color);
                fill(snapshot, bolt, WHITE);
                snapshot.restore();
            });
        }
    }
}

glib::wrapper! {
    pub struct LevelBadge(ObjectSubclass<imp::LevelBadge>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl LevelBadge {
    pub fn new(height: i32) -> Self {
        let badge: Self = glib::Object::builder()
            .property("valign", gtk4::Align::Center)
            .property("accessible-role", gtk4::AccessibleRole::Img)
            .build();
        badge.imp().height.set(height.max(1));
        badge.update_label(0);
        badge
    }

    pub fn set_level(&self, level: impl Into<i64>, senior: bool) {
        let index = level_index(level.into(), senior);
        let old = self.imp().index.replace(index);
        if old == index {
            return;
        }
        self.update_label(index);
        if (old == SENIOR) != (index == SENIOR) {
            self.queue_resize();
        }
        self.queue_draw();
    }

    fn update_label(&self, index: usize) {
        let label = [
            "Lv0",
            "Lv1",
            "Lv2",
            "Lv3",
            "Lv4",
            "Lv5",
            "Lv6",
            "Lv6 硬核会员",
        ][index];
        self.set_tooltip_text(Some(label));
        self.update_property(&[gtk4::accessible::Property::Label(label)]);
    }
}

glib::wrapper! {
    pub struct OfficialBadge(ObjectSubclass<imp::OfficialBadge>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl OfficialBadge {
    pub fn inline(size: i32) -> Self {
        glib::Object::builder()
            .property("visible", false)
            .property("width-request", size)
            .property("height-request", size)
            .property("valign", gtk4::Align::Center)
            .property("accessible-role", gtk4::AccessibleRole::Img)
            .build()
    }

    pub fn avatar(size: i32) -> Self {
        let badge = Self::inline(size);
        badge.imp().ring.set(true);
        badge.set_halign(gtk4::Align::End);
        badge.set_valign(gtk4::Align::End);
        badge.set_can_target(false);
        badge
    }

    pub fn overlay(&self, avatar: &impl IsA<gtk4::Widget>) -> gtk4::Overlay {
        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(avatar));
        overlay.add_overlay(self);
        overlay.set_valign(gtk4::Align::Center);
        overlay
    }

    pub fn set_kind(&self, kind: Option<VerifyKind>) {
        if self.imp().kind.replace(kind) == kind {
            return;
        }
        self.set_visible(kind.is_some());
        if let Some(kind) = kind {
            let label = match kind {
                VerifyKind::Personal => "个人认证",
                VerifyKind::Organization => "机构认证",
            };
            self.set_tooltip_text(Some(label));
            self.update_property(&[gtk4::accessible::Property::Label(label)]);
            self.queue_draw();
        }
    }

    pub fn set_search_type(&self, official_type: i64) {
        self.set_kind(match official_type {
            0 => Some(VerifyKind::Personal),
            1 => Some(VerifyKind::Organization),
            _ => None,
        });
    }

    pub fn set_profile(&self, profile: &crate::whisper_model::SessionProfile) {
        self.set_kind(
            profile
                .is_official
                .then_some(if profile.official_type == 0 {
                    VerifyKind::Personal
                } else {
                    VerifyKind::Organization
                }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_clamp_and_only_max_level_can_show_the_bolt() {
        assert_eq!(level_index(-1, false), 0);
        for i in 0..6 {
            assert_eq!(level_index(i, true), i as usize);
            assert_eq!(level_size(i as usize, 14), (28, 14));
        }
        for i in [6, 7, 256] {
            assert_eq!(level_index(i, false), 6);
            assert_eq!(level_index(i, true), SENIOR);
        }
        assert_eq!(level_size(6, 16), (32, 16));
        assert_eq!(level_size(SENIOR, 16), (41, 16));
        assert_eq!(level_size(SENIOR, 14), (36, 14));
    }

    #[test]
    fn paths_fit_their_source_boxes() {
        let check = |path: &gsk::Path, x: f32, y: f32, right: f32, bottom: f32| {
            assert!(!path.is_empty());
            let b = path.bounds().unwrap();
            // GSK approximates arcs. The 1024-unit verification disc can
            // extend by ~0.02 units, below 0.001 px at the largest size.
            let tolerance = right * 0.00003;
            assert!(b.width() > 0. && b.height() > 0.);
            assert!(b.x() >= x - tolerance && b.y() >= y - tolerance, "{b:?}");
            assert!(
                b.x() + b.width() <= right + tolerance && b.y() + b.height() <= bottom + tolerance,
                "{b:?}"
            );
        };
        LEVELS.with(|paths| {
            for path in &paths[..SENIOR] {
                check(path, 1., 10., 21.1, 20.1);
            }
            check(&paths[SENIOR], 0.9, 9.6, 28.5, 20.3);
        });
        PLATES.with(|paths| {
            for path in paths {
                check(path, 1., 10., 21., 20.);
            }
        });
        LETTERS.with(|path| check(path, 0.9, 9.6, 28.5, 20.3));
        VERIFICATION.with(|[ring, disc, bolt]| {
            check(ring, 0., 0., 1024., 1024.);
            check(disc, 93.09, 93.09, 930.91, 930.91);
            check(bolt, 93.09, 93.09, 930.91, 930.91);
        });
    }

    #[test]
    #[ignore = "requires Xvfb / display"]
    fn badge_pixels_match_official_artwork() {
        gtk4::init().expect("gtk init");
        let window = gtk4::Window::new();
        gtk4::prelude::WidgetExt::realize(&window);
        let renderer = window.renderer().expect("GSK renderer");
        let render = |widget: &gtk4::Widget, scale: i32, draw: &dyn Fn(&gtk4::Snapshot)| {
            let w = widget.measure(gtk4::Orientation::Horizontal, -1).1;
            let h = widget.measure(gtk4::Orientation::Vertical, -1).1;
            widget.allocate(w, h, -1, None);
            let snapshot = gtk4::Snapshot::new();
            snapshot.scale(scale as f32, scale as f32);
            draw(&snapshot);
            let bounds = graphene::Rect::new(0., 0., (scale * w) as f32, (scale * h) as f32);
            let texture = renderer.render_texture(snapshot.to_node().unwrap(), Some(&bounds));
            let mut pixels = vec![0; (w * h * scale * scale * 4) as usize];
            texture.download(&mut pixels, (w * scale * 4) as usize);
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_ne_bytes)
                .collect::<Vec<_>>()
        };

        let level = LevelBadge::new(16);
        let expected = [
            0xffc0c0c0, 0xffc0c0c0, 0xff8bd29b, 0xff7bcdef, 0xfffebb8b, 0xffee672a, 0xfff04c49,
            0xfff04c49,
        ];
        for (i, argb) in expected.into_iter().enumerate() {
            level.set_level(i.min(6) as u8, i == SENIOR);
            let pixels = render(level.upcast_ref(), 2, &|s| level.imp().snapshot(s));
            assert!(pixels.contains(&argb), "level {i}");
            assert!(pixels.contains(&0xffffffff), "level {i}");
            assert_eq!(pixels[0], 0);
            if i == SENIOR {
                let width = 2 * level.width() as usize;
                assert!(
                    pixels
                        .chunks(width)
                        .any(|row| row[width * 3 / 4..].contains(&0xffffffff))
                );
            }
        }
        assert_eq!(level.tooltip_text().as_deref(), Some("Lv6 硬核会员"));

        // Comment-size cutouts retain opaque white pixels at both scales.
        for height in [11, 12] {
            let compact = LevelBadge::new(height);
            for scale in [1, 2] {
                for i in 0..=SENIOR {
                    compact.set_level(i.min(6) as u8, i == SENIOR);
                    let pixels =
                        render(compact.upcast_ref(), scale, &|s| compact.imp().snapshot(s));
                    assert!(
                        pixels.contains(&0xffffffff),
                        "height {height}, scale {scale}, level {i}"
                    );
                    assert_eq!(compact.height(), height);
                    assert_eq!(compact.width(), level_size(i, height).0);
                }
            }
        }

        for (kind, color) in [
            (VerifyKind::Personal, 0xffffc62e),
            (VerifyKind::Organization, 0xff4ac7ff),
        ] {
            for ring in [false, true] {
                let badge = if ring {
                    OfficialBadge::avatar(22)
                } else {
                    OfficialBadge::inline(22)
                };
                badge.set_kind(Some(kind));
                let pixels = render(badge.upcast_ref(), 2, &|s| badge.imp().snapshot(s));
                assert_eq!(pixels[0], 0);
                assert_eq!(pixels[22 * 44 + 1], if ring { 0xffffffff } else { color });
                assert_eq!(pixels[22 * 44 + 7], color);
                assert_eq!(pixels[22 * 44 + 22], 0xffffffff);
                badge.set_kind(None);
                assert!(!badge.is_visible());
            }
        }
        // Rebinding unchanged values must leave the window idle.
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let badge = OfficialBadge::inline(15);
        badge.set_kind(Some(VerifyKind::Personal));
        row.append(&level);
        row.append(&badge);
        window.set_child(Some(&row));
        window.present();
        let clock = window.frame_clock().expect("frame clock");
        let paints = std::rc::Rc::new(Cell::new(0u32));
        let count = paints.clone();
        let id = clock.connect_after_paint(move |_| count.set(count.get() + 1));
        let run = |ms| {
            use std::time::{Duration, Instant};
            let ctx = glib::MainContext::default();
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        run(400);
        assert!(level.is_mapped() && badge.is_mapped());
        assert!(paints.replace(0) > 0);
        level.set_level(6, true);
        badge.set_kind(Some(VerifyKind::Personal));
        run(300);
        clock.disconnect(id);
        assert_eq!(paints.get(), 0);
        window.close();
    }
}
