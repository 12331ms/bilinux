//! Application-bundled Material Symbols Rounded icon set.
//!
//! All UI icons are compiled from `app/assets/icons/icons.gresource.xml` into
//! `$OUT_DIR/icons.gresource` by `app/build.rs`, embedded statically into the
//! binary, and registered on the GTK4 `IconTheme` under the private
//! `bilinux-*-symbolic` namespace so no system icon theme can shadow or break
//! them.

use std::cell::Cell;
use std::sync::Once;

use gtk4::{gdk, gio};

/// GResource prefix matching `app/assets/icons/icons.gresource.xml`.
pub const RESOURCE_PREFIX: &str = "/io/github/_12331ms/Bilinux/icons";

// Navigation and paired outline / filled variants.
pub const HOME: &str = "bilinux-home-symbolic";
pub const HOME_FILL: &str = "bilinux-home-fill-symbolic";
pub const DYNAMICS: &str = "bilinux-dynamics-symbolic";
pub const DYNAMICS_FILL: &str = "bilinux-dynamics-fill-symbolic";
pub const SEARCH: &str = "bilinux-search-symbolic";
pub const SEARCH_FILL: &str = "bilinux-search-fill-symbolic";
pub const MESSAGES: &str = "bilinux-messages-symbolic";
pub const MESSAGES_FILL: &str = "bilinux-messages-fill-symbolic";
pub const SETTINGS: &str = "bilinux-settings-symbolic";
pub const SETTINGS_FILL: &str = "bilinux-settings-fill-symbolic";
pub const PERSON: &str = "bilinux-person-symbolic";
pub const PERSON_FILL: &str = "bilinux-person-fill-symbolic";
pub const FOLDER: &str = "bilinux-folder-symbolic";
pub const STAR_FILL: &str = "bilinux-star-fill-symbolic";

// Semantic UI icons.
pub const BOOK: &str = "bilinux-book-symbolic";
pub const BLOCK: &str = "bilinux-block-symbolic";
pub const WATCH_LATER: &str = "bilinux-watch-later-symbolic";
pub const VOLUME_UP: &str = "bilinux-volume-up-symbolic";
pub const VOLUME_OFF: &str = "bilinux-volume-off-symbolic";
pub const LOCK: &str = "bilinux-lock-symbolic";
pub const SEND: &str = "bilinux-send-symbolic";
pub const INFO: &str = "bilinux-info-symbolic";
pub const KEY: &str = "bilinux-key-symbolic";
pub const WARNING: &str = "bilinux-warning-symbolic";
pub const EDIT: &str = "bilinux-edit-symbolic";
pub const HISTORY: &str = "bilinux-history-symbolic";
pub const DOWNLOAD: &str = "bilinux-download-symbolic";
pub const COPY: &str = "bilinux-copy-symbolic";
pub const SYNC: &str = "bilinux-sync-symbolic";
pub const MOOD: &str = "bilinux-mood-symbolic";
pub const MY_LOCATION: &str = "bilinux-my-location-symbolic";
pub const ARROW_DOWN: &str = "bilinux-arrow-down-symbolic";
pub const CHEVRON_RIGHT: &str = "bilinux-chevron-right-symbolic";
pub const CHEVRON_LEFT: &str = "bilinux-chevron-left-symbolic";
pub const ARROW_UP: &str = "bilinux-arrow-up-symbolic";
pub const IMAGE: &str = "bilinux-image-symbolic";
pub const ADD_PHOTO: &str = "bilinux-add-photo-symbolic";
pub const ADD: &str = "bilinux-add-symbolic";
pub const REMOVE: &str = "bilinux-remove-symbolic";
pub const FORWARD: &str = "bilinux-forward-symbolic";
pub const PAUSE: &str = "bilinux-pause-symbolic";
pub const PLAY: &str = "bilinux-play-symbolic";
pub const STOP: &str = "bilinux-stop-symbolic";
pub const LIVE_DOT: &str = "bilinux-live-dot-symbolic";
pub const CLOUD_OFF: &str = "bilinux-cloud-off-symbolic";
pub const WIFI_OFF: &str = "bilinux-wifi-off-symbolic";
pub const CHECK: &str = "bilinux-check-symbolic";
pub const MENU: &str = "bilinux-menu-symbolic";
pub const DROP_DOWN: &str = "bilinux-drop-down-symbolic";
pub const ARROW_RIGHT: &str = "bilinux-arrow-right-symbolic";
pub const SMARTPHONE: &str = "bilinux-smartphone-symbolic";
pub const VERIFIED_USER: &str = "bilinux-verified-user-symbolic";
pub const SHARE: &str = "bilinux-share-symbolic";
pub const GROUP: &str = "bilinux-group-symbolic";
pub const LABEL: &str = "bilinux-label-symbolic";
pub const ARTICLE: &str = "bilinux-article-symbolic";
pub const DELETE: &str = "bilinux-delete-symbolic";
pub const VIDEO: &str = "bilinux-video-symbolic";
pub const WINDOW_FILL: &str = "bilinux-window-fill-symbolic";
pub const WINDOW_FILL_EXIT: &str = "bilinux-window-fill-exit-symbolic";
pub const FULLSCREEN: &str = "bilinux-fullscreen-symbolic";
pub const GRID: &str = "bilinux-grid-symbolic";
pub const MORE_HORIZ: &str = "bilinux-more-horiz-symbolic";
pub const MORE_VERT: &str = "bilinux-more-vert-symbolic";
pub const REFRESH: &str = "bilinux-refresh-symbolic";
pub const FULLSCREEN_EXIT: &str = "bilinux-fullscreen-exit-symbolic";
pub const CLOSE: &str = "bilinux-close-symbolic";
pub const FIT_SCREEN: &str = "bilinux-fit-screen-symbolic";
pub const ZOOM_IN: &str = "bilinux-zoom-in-symbolic";
pub const ZOOM_OUT: &str = "bilinux-zoom-out-symbolic";
pub const PLAYLIST: &str = "bilinux-playlist-symbolic";
pub const COMMENT: &str = "bilinux-comment-symbolic";
pub const RELATED: &str = "bilinux-related-symbolic";
pub const SIDEBAR: &str = "bilinux-sidebar-symbolic";
pub const LIVE_TV: &str = "bilinux-live-tv-symbolic";
pub const SKIP_PREVIOUS: &str = "bilinux-skip-previous-symbolic";
pub const SKIP_NEXT: &str = "bilinux-skip-next-symbolic";
pub const CHAPTERS: &str = "bilinux-chapters-symbolic";

/// Exhaustive list of every bundled icon name (verified 1:1 against assets and
/// `icons.gresource.xml` by unit tests and resolved under Xvfb).
#[allow(dead_code)]
pub const ALL: &[&str] = &[
    HOME,
    HOME_FILL,
    DYNAMICS,
    DYNAMICS_FILL,
    SEARCH,
    SEARCH_FILL,
    MESSAGES,
    MESSAGES_FILL,
    SETTINGS,
    SETTINGS_FILL,
    PERSON,
    PERSON_FILL,
    FOLDER,
    STAR_FILL,
    BOOK,
    BLOCK,
    WATCH_LATER,
    VOLUME_UP,
    VOLUME_OFF,
    LOCK,
    SEND,
    INFO,
    KEY,
    WARNING,
    EDIT,
    HISTORY,
    DOWNLOAD,
    COPY,
    SYNC,
    MOOD,
    MY_LOCATION,
    ARROW_DOWN,
    CHEVRON_RIGHT,
    CHEVRON_LEFT,
    ARROW_UP,
    IMAGE,
    ADD_PHOTO,
    ADD,
    REMOVE,
    FORWARD,
    PAUSE,
    PLAY,
    STOP,
    LIVE_DOT,
    CLOUD_OFF,
    WIFI_OFF,
    CHECK,
    MENU,
    DROP_DOWN,
    ARROW_RIGHT,
    SMARTPHONE,
    VERIFIED_USER,
    SHARE,
    GROUP,
    LABEL,
    ARTICLE,
    DELETE,
    VIDEO,
    WINDOW_FILL,
    WINDOW_FILL_EXIT,
    FULLSCREEN,
    GRID,
    MORE_HORIZ,
    MORE_VERT,
    REFRESH,
    FULLSCREEN_EXIT,
    CLOSE,
    FIT_SCREEN,
    ZOOM_IN,
    ZOOM_OUT,
    PLAYLIST,
    COMMENT,
    RELATED,
    SIDEBAR,
    LIVE_TV,
    SKIP_PREVIOUS,
    SKIP_NEXT,
    CHAPTERS,
];

fn register_resources() {
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| {
        gio::resources_register_include!("icons.gresource")
            .expect("bundled icons.gresource must be valid");
    });
}

/// Install both icon sets once. Re-adding a path invalidates GTK's icon
/// theme, and widget constructors call this on every list row.
pub fn install() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.get() {
            return;
        }
        let Some(display) = gdk::Display::default() else {
            return;
        };
        register_resources();
        let theme = gtk4::IconTheme::for_display(&display);
        crate::app_icon::install(&theme);
        theme.add_resource_path(RESOURCE_PREFIX);
        installed.set(true);
    });
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    #[test]
    fn all_icons_have_bilinux_symbolic_naming() {
        assert_eq!(ALL.len(), 78, "expected 78 bundled icons");
        let mut seen = HashSet::new();
        for &name in ALL {
            assert!(
                name.starts_with("bilinux-") && name.ends_with("-symbolic"),
                "invalid icon name {name:?}: must be `bilinux-*-symbolic`"
            );
            assert!(seen.insert(name), "duplicate icon name {name:?} in ALL");
        }
    }

    #[test]
    fn all_icons_match_assets_and_gresource_xml() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let icons_dir = manifest_dir.join("assets/icons");
        let actions_dir = icons_dir.join("scalable/actions");
        let xml_path = icons_dir.join("icons.gresource.xml");

        let from_const: BTreeSet<String> = ALL.iter().map(|s| (*s).to_owned()).collect();

        let mut from_disk = BTreeSet::new();
        let mut seen_contents: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for entry in fs::read_dir(&actions_dir).expect("read scalable/actions") {
            let path = entry.expect("dir entry").path();
            assert_eq!(
                path.extension().and_then(|s| s.to_str()),
                Some("svg"),
                "non-svg file in scalable/actions: {}",
                path.display()
            );
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("utf-8 filename")
                .to_owned();
            let content = fs::read_to_string(&path).expect("read svg");
            assert!(
                content.contains(r#"width="24" height="24""#),
                "{} missing normalized 24x24 dimensions",
                path.display()
            );
            assert!(
                content.contains(r#"viewBox="0 -960 960 960""#),
                "{} missing normalized Material Symbols viewBox",
                path.display()
            );
            assert!(
                content.contains(r##"fill="#222222""##),
                "{} missing monochrome fill",
                path.display()
            );
            for forbidden in ["<script", "<style", "<image", "https://"] {
                assert!(
                    !content.contains(forbidden),
                    "{} contains forbidden token {forbidden:?}",
                    path.display()
                );
            }
            // Only the standard SVG XML namespace may contain `http://`.
            let stripped = content.replace("http://www.w3.org/2000/svg", "");
            assert!(
                !stripped.contains("http://"),
                "{} contains external http:// reference",
                path.display()
            );
            if let Some(other) = seen_contents.insert(content.trim().to_owned(), stem.clone()) {
                panic!("duplicate SVG glyph content between {other:?} and {stem:?}");
            }
            from_disk.insert(stem);
        }

        let xml = fs::read_to_string(&xml_path).expect("read icons.gresource.xml");
        assert!(
            xml.contains(&format!(r#"prefix="{RESOURCE_PREFIX}""#)),
            "icons.gresource.xml missing expected prefix {RESOURCE_PREFIX}"
        );
        let mut from_xml = BTreeSet::new();
        for line in xml.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("<file>")
                && let Some(rel) = rest.strip_suffix("</file>")
            {
                let stem = rel
                    .strip_prefix("scalable/actions/")
                    .and_then(|s| s.strip_suffix(".svg"))
                    .unwrap_or_else(|| panic!("unexpected <file> entry in xml: {rel:?}"));
                assert!(
                    from_xml.insert(stem.to_owned()),
                    "duplicate xml entry for {stem:?}"
                );
            }
        }

        assert_eq!(
            from_const, from_disk,
            "icons::ALL and scalable/actions/*.svg must match 1:1"
        );
        assert_eq!(
            from_const, from_xml,
            "icons::ALL and icons.gresource.xml must match 1:1"
        );
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn is_ident_byte(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_'
    }

    /// True if `bytes[i]` (`b'r'`) starts a raw string (`r"..."`, `br"..."`,
    /// `cr"..."`) rather than ending an identifier such as `foo_r`.
    fn is_raw_string_r(bytes: &[u8], i: usize) -> bool {
        if i == 0 || !is_ident_byte(bytes[i - 1]) {
            return true;
        }
        matches!(bytes[i - 1], b'b' | b'c') && (i == 1 || !is_ident_byte(bytes[i - 2]))
    }

    /// Extract double-quoted Rust string literals from source text, ignoring
    /// `//` line comments and `/* ... */` block comments.
    fn extract_string_literals(src: &str) -> Vec<(usize, String)> {
        let bytes = src.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut line = 1usize;
        let mut out = Vec::new();
        while i < len {
            match bytes[i] {
                b'\n' => {
                    line += 1;
                    i += 1;
                }
                b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                    while i < len && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                    i += 2;
                    let mut depth = 1usize;
                    while i + 1 < len && depth > 0 {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                            depth += 1;
                            i += 2;
                        } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            depth -= 1;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                }
                // Raw string literal r#"..."#, r"...", br#"..."#, cr#"..."#
                b'r' if i + 1 < len && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#') => {
                    if !is_raw_string_r(bytes, i) {
                        i += 1;
                        continue;
                    }
                    let mut j = i + 1;
                    let mut hashes = 0usize;
                    while j < len && bytes[j] == b'#' {
                        hashes += 1;
                        j += 1;
                    }
                    if j < len && bytes[j] == b'"' {
                        let start_line = line;
                        j += 1;
                        let content_start = j;
                        while j < len {
                            if bytes[j] == b'\n' {
                                line += 1;
                            }
                            if bytes[j] == b'"' {
                                let mut h = 0;
                                while h < hashes && j + 1 + h < len && bytes[j + 1 + h] == b'#' {
                                    h += 1;
                                }
                                if h == hashes {
                                    out.push((start_line, src[content_start..j].to_owned()));
                                    j += 1 + hashes;
                                    break;
                                }
                            }
                            j += 1;
                        }
                        i = j;
                    } else {
                        i += 1;
                    }
                }
                // Character literal like '"' so it doesn't open a string.
                b'\'' => {
                    if i + 2 < len && bytes[i + 1] == b'\\' {
                        // Escaped char like '\'' or '\"' or '\n'
                        let mut j = i + 3;
                        while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                            j += 1;
                        }
                        if j < len && bytes[j] == b'\'' {
                            i = j + 1;
                        } else {
                            i += 1;
                        }
                    } else if i + 2 < len && bytes[i + 2] == b'\'' {
                        i += 3;
                    } else {
                        // Lifetime like `'a`
                        i += 1;
                    }
                }
                b'"' => {
                    let start_line = line;
                    i += 1;
                    let content_start = i;
                    while i < len {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        if bytes[i] == b'\\' {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            out.push((start_line, src[content_start..i].to_owned()));
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }
        out
    }

    #[test]
    fn no_raw_system_symbolic_icons_in_app_src() {
        let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let icons_rs = src_dir.join("icons.rs");
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        files.sort();

        let mut offenders = Vec::new();
        for path in files {
            if path == icons_rs {
                continue;
            }
            let content = fs::read_to_string(&path).expect("read rs file");
            for (line_no, lit) in extract_string_literals(&content) {
                if lit.contains("-symbolic") {
                    let rel = path.strip_prefix(&src_dir).unwrap_or(&path);
                    offenders.push(format!("{}:{}: {:?}", rel.display(), line_no, lit));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "raw `-symbolic` string literals found outside icons.rs:\n{}",
            offenders.join("\n")
        );
    }

    /// Replace comments and string/char literals with spaces while preserving
    /// newlines so line numbers remain accurate for code-pattern guards.
    fn strip_comments_and_strings(src: &str) -> String {
        let bytes = src.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut out = String::with_capacity(len);
        while i < len {
            match bytes[i] {
                b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                    while i < len && bytes[i] != b'\n' {
                        out.push(' ');
                        i += 1;
                    }
                }
                b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                    out.push_str("  ");
                    i += 2;
                    let mut depth = 1usize;
                    while i < len && depth > 0 {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                            i += 1;
                        } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                            depth += 1;
                            out.push_str("  ");
                            i += 2;
                        } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            depth -= 1;
                            out.push_str("  ");
                            i += 2;
                        } else {
                            out.push(' ');
                            i += 1;
                        }
                    }
                }
                b'r' if i + 1 < len && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#') => {
                    if !is_raw_string_r(bytes, i) {
                        out.push('r');
                        i += 1;
                        continue;
                    }
                    let mut j = i + 1;
                    let mut hashes = 0usize;
                    while j < len && bytes[j] == b'#' {
                        hashes += 1;
                        j += 1;
                    }
                    if j < len && bytes[j] == b'"' {
                        j += 1;
                        while j < len {
                            if bytes[j] == b'"' {
                                let mut h = 0;
                                while h < hashes && j + 1 + h < len && bytes[j + 1 + h] == b'#' {
                                    h += 1;
                                }
                                if h == hashes {
                                    j += 1 + hashes;
                                    break;
                                }
                            }
                            j += 1;
                        }
                        for &b in &bytes[i..j] {
                            out.push(if b == b'\n' { '\n' } else { ' ' });
                        }
                        i = j;
                    } else {
                        out.push('r');
                        i += 1;
                    }
                }
                b'\'' => {
                    if i + 2 < len && bytes[i + 1] == b'\\' {
                        let mut j = i + 3;
                        while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                            j += 1;
                        }
                        if j < len && bytes[j] == b'\'' {
                            for _ in i..=j {
                                out.push(' ');
                            }
                            i = j + 1;
                        } else {
                            out.push('\'');
                            i += 1;
                        }
                    } else if i + 2 < len && bytes[i + 2] == b'\'' {
                        out.push_str("   ");
                        i += 3;
                    } else {
                        out.push('\'');
                        i += 1;
                    }
                }
                b'"' => {
                    out.push(' ');
                    i += 1;
                    while i < len {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                            i += 1;
                        } else if bytes[i] == b'\\' && i + 1 < len {
                            out.push(' ');
                            out.push(if bytes[i + 1] == b'\n' { '\n' } else { ' ' });
                            i += 2;
                        } else if bytes[i] == b'"' {
                            out.push(' ');
                            i += 1;
                            break;
                        } else {
                            out.push(' ');
                            i += 1;
                        }
                    }
                }
                _ => {
                    let ch = src[i..].chars().next().expect("valid utf-8");
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        out
    }

    fn find_iconless_add_titled_lines(src: &str) -> Vec<usize> {
        let code = strip_comments_and_strings(src);
        let mut lines = Vec::new();
        for (idx, _) in code.match_indices("add_titled") {
            let before = &code[..idx];
            let after = &code[idx + "add_titled".len()..];
            let ident_before = before.as_bytes().last().is_some_and(|b| is_ident_byte(*b));
            let ident_after = after.as_bytes().first().is_some_and(|b| is_ident_byte(*b));
            if ident_before || ident_after {
                continue;
            }
            let before_trimmed = before.trim_end();
            let after_trimmed = after.trim_start();
            let is_call = (before_trimmed.ends_with('.') || before_trimmed.ends_with("::"))
                && (after_trimmed.starts_with('(') || after_trimmed.starts_with("::<"));
            if is_call {
                lines.push(before.bytes().filter(|&b| b == b'\n').count() + 1);
            }
        }
        lines
    }

    #[test]
    fn no_iconless_view_stack_add_titled() {
        // Self-check positive and negative cases so the guard cannot silently
        // regress into false positives or false negatives.
        let sample = concat!(
            "stack.add_titled(&w, Some(\"a\"), \"A\");\n",
            "stack.add_titled_with_icon(&w, Some(\"b\"), \"B\", ICON);\n",
            "// stack.add_titled(&w, None, \"C\");\n",
            "/* stack.add_titled(&w, None, \"D\"); */\n",
            "let _ = \"stack.add_titled(&w, None, E)\";\n",
            "let _ = br#\"\\\" stack.add_titled(&w, None, F)\"#;\n",
            "fn add_titled() {}\n",
            "adw::ViewStack::add_titled(&stack, &w, None, \"G\");\n",
            "stack\n    .add_titled::<gtk4::Widget>(&w, None, \"H\");\n",
        );
        assert_eq!(find_iconless_add_titled_lines(sample), vec![1, 8, 10]);

        let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let icons_rs = src_dir.join("icons.rs");
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        files.sort();

        let mut offenders = Vec::new();
        for path in files {
            if path == icons_rs {
                continue;
            }
            let content = fs::read_to_string(&path).expect("read rs file");
            for line_no in find_iconless_add_titled_lines(&content) {
                let rel = path.strip_prefix(&src_dir).unwrap_or(&path);
                offenders.push(format!("{}:{line_no}", rel.display()));
            }
        }
        assert!(
            offenders.is_empty(),
            "iconless `add_titled(` calls found (use `add_titled_with_icon` instead):\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    #[ignore = "requires Xvfb / display"]
    fn repeated_theme_install_keeps_icon_paths_unique() {
        libadwaita::init().expect("display");
        let display = gdk::Display::default().expect("default display");
        let theme = gtk4::IconTheme::for_display(&display);
        for _ in 0..64 {
            crate::theme::install();
        }
        let paths = theme.resource_path();
        for prefix in [crate::app_icon::RESOURCE_PREFIX, RESOURCE_PREFIX] {
            assert_eq!(paths.iter().filter(|p| p.as_str() == prefix).count(), 1);
        }
        assert_eq!(
            gtk4::Window::default_icon_name().as_deref(),
            Some(crate::app_icon::NAME)
        );
        assert!(theme.has_icon(crate::app_icon::NAME));
        assert!(theme.has_icon(MESSAGES));
    }

    #[test]
    #[ignore = "requires Xvfb / display"]
    fn icon_theme_resolves_all_bundled_icons_and_recolors() {
        use gtk4::{glib, prelude::*};

        gtk4::init().expect("gtk init");
        // Verify idempotency.
        install();
        install();

        let display = gdk::Display::default().expect("default display");
        let theme = gtk4::IconTheme::for_display(&display);

        // Realize a hidden window to obtain the real GTK4 GSK renderer.
        let win = gtk4::Window::builder()
            .default_width(64)
            .default_height(64)
            .build();
        win.present();
        let ctx = glib::MainContext::default();
        for _ in 0..30 {
            if win.renderer().is_some() {
                break;
            }
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let renderer = win.renderer().expect("GTK4 GSK renderer");

        // Distinctive magenta-red target color, far from source `#222222`.
        let target = gdk::RGBA::new(0.90, 0.15, 0.35, 1.0);
        let size = 24;
        let bounds = gtk4::graphene::Rect::new(0.0, 0.0, size as f32, size as f32);

        for &name in ALL {
            assert!(
                theme.has_icon(name),
                "IconTheme missing bundled icon {name:?}"
            );
            let paintable = theme.lookup_icon(
                name,
                &[],
                size,
                1,
                gtk4::TextDirection::Ltr,
                gtk4::IconLookupFlags::FORCE_SYMBOLIC,
            );
            assert!(
                paintable.is_symbolic(),
                "{name:?} was not loaded as symbolic"
            );
            let file_uri = paintable
                .file()
                .map(|f| f.uri().to_string())
                .unwrap_or_default();
            assert!(
                file_uri.starts_with(&format!("resource://{RESOURCE_PREFIX}/")),
                "{name:?} resolved from unexpected source {file_uri:?} instead of bundled GResource"
            );

            let snap = gtk4::Snapshot::new();
            paintable.snapshot_symbolic(&snap, f64::from(size), f64::from(size), &[target]);
            let node = snap
                .to_node()
                .unwrap_or_else(|| panic!("{name:?} produced an empty RenderNode"));
            let tex = renderer.render_texture(&node, Some(&bounds));
            let w = tex.width() as usize;
            let h = tex.height() as usize;
            assert_eq!((w, h), (size as usize, size as usize));

            let stride = w * 4;
            let mut buf = vec![0u8; stride * h];
            // Native-endian premultiplied BGRA (Cairo ARGB32 on little-endian).
            tex.download(&mut buf, stride);

            let mut visible_pixels = 0usize;
            let mut recolored_pixels = 0usize;
            let mut min_x = w;
            let mut max_x = 0usize;
            let mut min_y = h;
            let mut max_y = 0usize;

            for y in 0..h {
                for x in 0..w {
                    let o = y * stride + x * 4;
                    let (b, g, r, a) = (buf[o], buf[o + 1], buf[o + 2], buf[o + 3]);
                    if a >= 32 {
                        visible_pixels += 1;
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                    if a >= 200 {
                        // Unpremultiply to compare RGB against target ~(230, 38, 89).
                        let af = f32::from(a) / 255.0;
                        let ur = (f32::from(r) / af).min(255.0);
                        let ug = (f32::from(g) / af).min(255.0);
                        let ub = (f32::from(b) / af).min(255.0);
                        if ur > 180.0 && ug < 90.0 && ub > 50.0 && ub < 140.0 {
                            recolored_pixels += 1;
                        }
                    }
                }
            }

            assert!(
                visible_pixels >= 16,
                "{name:?} rendered too few visible pixels ({visible_pixels}); check SVG viewBox"
            );
            assert!(
                recolored_pixels >= 8,
                "{name:?} failed symbolic recoloring (recolored={recolored_pixels}, visible={visible_pixels})"
            );
            assert!(
                max_x > min_x && max_y > min_y,
                "{name:?} rendered degenerate bounds ({min_x}..={max_x}, {min_y}..={max_y})"
            );
            let cx = (min_x + max_x) / 2;
            let cy = (min_y + max_y) / 2;
            assert!(
                (6..=18).contains(&cx) && (6..=18).contains(&cy),
                "{name:?} rendered off-center ({min_x}..={max_x}, {min_y}..={max_y}); check SVG viewBox"
            );
        }

        win.close();
        while ctx.iteration(false) {}
    }
}
