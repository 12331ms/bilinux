//! Forwarding of libmpv log messages to `tracing` (target `mpv`).
//!
//! Design choice: a dedicated *weak* client handle (`mpv_create_weak_client`)
//! is drained by a background thread that blocks in `mpv_wait_event`. This
//! keeps the main handle's event queue free for the application and needs no
//! pumping from the caller. Being weak, the handle does not keep the core
//! alive: when the `Player` (the only strong handle) is destroyed, mpv sends
//! `MPV_EVENT_SHUTDOWN`, the thread destroys its handle and exits.
//!
//! Messages emitted during `mpv_initialize` (before the log client exists) are
//! not forwarded; option errors are reported through [`crate::Error`] instead.

use std::borrow::Cow;
use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;

use libmpv2_sys as sys;
use tracing::Level;

const TARGET: &str = "mpv";

/// Raw weak client handle moved into the log thread.
struct LogHandle(NonNull<sys::mpv_handle>);

// SAFETY: mpv handles may be used from any thread; this one is used by exactly
// one thread (the log thread) after being created.
unsafe impl Send for LogHandle {}

/// Picks the most verbose mpv log level whose mapped tracing level is enabled,
/// or `None` if nothing for target `mpv` would be recorded.
///
/// mpv `trace` is never requested: ffmpeg prints each HTTP request header on
/// its own line at that level (including `Cookie:`), which is both too verbose
/// and a credential leak even after redaction of typical `v`/`debug` lines.
fn requested_level() -> Option<&'static CStr> {
    if tracing::enabled!(target: TARGET, Level::TRACE) {
        Some(c"debug")
    } else if tracing::enabled!(target: TARGET, Level::DEBUG) {
        Some(c"v")
    } else if tracing::enabled!(target: TARGET, Level::INFO) {
        Some(c"info")
    } else if tracing::enabled!(target: TARGET, Level::WARN) {
        Some(c"warn")
    } else if tracing::enabled!(target: TARGET, Level::ERROR) {
        Some(c"error")
    } else {
        None
    }
}

/// Starts forwarding log messages of the core owning `main`.
///
/// Best effort: failures are reported through `tracing` and never prevent the
/// player from working.
///
/// # Safety
/// `main` must be a valid, initialized mpv handle.
pub(crate) unsafe fn spawn_forwarder(main: NonNull<sys::mpv_handle>) {
    let Some(level) = requested_level() else {
        return;
    };

    // SAFETY: `main` is valid per the caller contract; the name is a C literal.
    let raw = unsafe { sys::mpv_create_weak_client(main.as_ptr(), c"bilinux-log".as_ptr()) };
    let Some(handle) = NonNull::new(raw) else {
        tracing::warn!(target: TARGET, "mpv_create_weak_client failed; mpv logs disabled");
        return;
    };

    // SAFETY: `handle` was just created and is valid.
    let err = unsafe { sys::mpv_request_log_messages(handle.as_ptr(), level.as_ptr()) };
    if err < 0 {
        tracing::warn!(target: TARGET, code = err, "mpv_request_log_messages failed");
        // SAFETY: valid handle, not used afterwards.
        unsafe { sys::mpv_destroy(handle.as_ptr()) };
        return;
    }

    let moved = LogHandle(handle);
    // The default subscriber is thread-local. `init_tracing` installs it on
    // the main thread before `Player::new`; carry that dispatch into this
    // thread or its `tracing` calls are dropped.
    let dispatch = tracing::dispatcher::get_default(|d| d.clone());
    let spawned = std::thread::Builder::new()
        .name("mpv-log".into())
        .spawn(move || tracing::dispatcher::with_default(&dispatch, || run(moved)));
    if let Err(e) = spawned {
        tracing::warn!(target: TARGET, error = %e, "failed to spawn mpv log thread");
        // The closure was dropped without running (LogHandle has no Drop), so
        // the weak client must be destroyed here, otherwise destroying the
        // core would wait for it forever.
        // SAFETY: valid handle, not used afterwards.
        unsafe { sys::mpv_destroy(handle.as_ptr()) };
    }
}

fn run(handle: LogHandle) {
    let h = handle.0.as_ptr();
    loop {
        // SAFETY: `h` stays valid until the mpv_destroy below; a negative
        // timeout blocks until the next event.
        let event = unsafe { &*sys::mpv_wait_event(h, -1.0) };
        match event.event_id {
            sys::mpv_event_id_MPV_EVENT_SHUTDOWN => break,
            sys::mpv_event_id_MPV_EVENT_LOG_MESSAGE if !event.data.is_null() => {
                // SAFETY: for LOG_MESSAGE events `data` points to an
                // mpv_event_log_message valid until the next mpv_wait_event.
                let msg = unsafe { &*(event.data as *const sys::mpv_event_log_message) };
                // A panic inside a tracing subscriber must not kill the
                // thread without destroying the handle (the core would hang
                // waiting for it on shutdown).
                let _ = catch_unwind(AssertUnwindSafe(|| forward(msg)));
            }
            _ => {}
        }
    }
    // SAFETY: last use of the handle.
    unsafe { sys::mpv_destroy(h) };
}

fn forward(msg: &sys::mpv_event_log_message) {
    // SAFETY: mpv guarantees non-null NUL-terminated strings for these fields.
    let (prefix, text) = unsafe { (cstr_lossy(msg.prefix), cstr_lossy(msg.text)) };
    let text = redact(text.trim_end());
    let prefix = prefix.as_ref();
    match msg.log_level {
        sys::mpv_log_level_MPV_LOG_LEVEL_FATAL | sys::mpv_log_level_MPV_LOG_LEVEL_ERROR => {
            tracing::error!(target: TARGET, "[{prefix}] {text}")
        }
        sys::mpv_log_level_MPV_LOG_LEVEL_WARN => {
            tracing::warn!(target: TARGET, "[{prefix}] {text}")
        }
        sys::mpv_log_level_MPV_LOG_LEVEL_INFO => {
            tracing::info!(target: TARGET, "[{prefix}] {text}")
        }
        sys::mpv_log_level_MPV_LOG_LEVEL_V => tracing::debug!(target: TARGET, "[{prefix}] {text}"),
        _ => tracing::trace!(target: TARGET, "[{prefix}] {text}"),
    }
}

/// # Safety
/// `p` must be NULL or point to a NUL-terminated string.
unsafe fn cstr_lossy<'a>(p: *const c_char) -> Cow<'a, str> {
    if p.is_null() {
        Cow::Borrowed("")
    } else {
        // SAFETY: per the function contract.
        unsafe { CStr::from_ptr(p) }.to_string_lossy()
    }
}

/// Applies the full mpv-log redaction pipeline. Order matters: header lines
/// and property dumps first, then EDL / URLs / schemeless query, then
/// leftover credential `key=value` pairs.
pub(crate) fn redact(text: &str) -> Cow<'_, str> {
    let mut buf: Option<String> = None;
    step(&mut buf, text, redact_header_lines);
    step(&mut buf, text, redact_sensitive_properties);
    step(&mut buf, text, redact_edl);
    step(&mut buf, text, redact_urls);
    step(&mut buf, text, redact_schemeless);
    step(&mut buf, text, redact_credential_keys);
    match buf {
        Some(s) => Cow::Owned(s),
        None => Cow::Borrowed(text),
    }
}

fn step(buf: &mut Option<String>, orig: &str, f: impl Fn(&str) -> Cow<'_, str>) {
    let src = buf.as_deref().unwrap_or(orig);
    if let Cow::Owned(next) = f(src) {
        *buf = Some(next);
    }
}

fn redact_header_lines(text: &str) -> Cow<'_, str> {
    const NAMES: &[&str] = &["set-cookie:", "cookie:", "authorization:"];
    let ws = text.len() - text.trim_start().len();
    let trimmed = &text[ws..];
    for name in NAMES {
        if trimmed.len() >= name.len()
            && trimmed.as_bytes()[..name.len()].eq_ignore_ascii_case(name.as_bytes())
        {
            return redact_from(text, ws + name.len());
        }
    }
    let lower = text.to_ascii_lowercase();
    const EMBEDDED: &[&str] = &[
        "header='set-cookie:",
        "header=\"set-cookie:",
        "header='cookie:",
        "header=\"cookie:",
        "header='authorization:",
        "header=\"authorization:",
    ];
    for needle in EMBEDDED {
        if let Some(at) = lower.find(needle) {
            return redact_from(text, at + needle.len());
        }
    }
    Cow::Borrowed(text)
}

fn redact_from(text: &str, prefix_end: usize) -> Cow<'_, str> {
    let mut out = String::with_capacity(prefix_end + " <redacted>".len());
    out.push_str(&text[..prefix_end]);
    out.push_str(" <redacted>");
    Cow::Owned(out)
}

const SENSITIVE_PROPS: &[&str] = &[
    "http-header-fields",
    "cookies-file",
    "user-agent",
    "referrer",
];

fn redact_sensitive_properties(text: &str) -> Cow<'_, str> {
    if let Some(out) = redact_set_property(text) {
        return Cow::Owned(out);
    }
    if text.contains("change-list") && contains_ci(text, "http-header-fields") {
        return redact_change_list_value(text);
    }
    Cow::Borrowed(text)
}

fn redact_set_property(text: &str) -> Option<String> {
    const PREFIX: &str = "Set property: ";
    let start = text.find(PREFIX)?;
    let after = &text[start + PREFIX.len()..];
    let prop = SENSITIVE_PROPS.iter().find(|p| {
        after
            .to_ascii_lowercase()
            .starts_with(&p.to_ascii_lowercase())
    })?;
    let after_name = &after[prop.len()..];
    if !after_name.starts_with('=') && !after_name.starts_with('-') {
        return None;
    }
    let result = after_name
        .rfind(" -> ")
        .map(|i| &after_name[i..])
        .unwrap_or("");
    let mut out = String::with_capacity(start + PREFIX.len() + prop.len() + result.len());
    out.push_str(&text[..start]);
    out.push_str(PREFIX);
    out.push_str(prop);
    out.push_str(result);
    Some(out)
}

fn redact_change_list_value(text: &str) -> Cow<'_, str> {
    const MARK: &str = "value=";
    let Some(at) = find_ci(text, MARK) else {
        return Cow::Owned(format!("{text} <redacted>"));
    };
    let rest = &text[at + MARK.len()..];
    let value_len = if let Some(inner) = rest.strip_prefix('"') {
        inner.find('"').map(|i| i + 2).unwrap_or(rest.len())
    } else {
        rest.find(|c: char| c == ',' || c == ']' || c.is_whitespace())
            .unwrap_or(rest.len())
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..at]);
    out.push_str("value=\"<redacted>\"");
    out.push_str(&text[at + MARK.len() + value_len..]);
    Cow::Owned(out)
}

fn redact_edl(text: &str) -> Cow<'_, str> {
    let Some(start) = find_ci(text, "edl://") else {
        return Cow::Borrowed(text);
    };
    let rest = &text[start + 6..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
        .unwrap_or(rest.len());
    if end == 0 && rest.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(start + "edl://…".len() + rest.len() - end);
    out.push_str(&text[..start]);
    out.push_str("edl://…");
    out.push_str(&rest[end..]);
    Cow::Owned(out)
}

/// Replaces everything after the host of each `http(s)://` URL with `/…`.
fn redact_urls(text: &str) -> Cow<'_, str> {
    if !text.contains("://") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_url(rest) {
        let (before, url) = rest.split_at(start);
        out.push_str(before);
        let scheme_end = url.find("://").map_or(0, |i| i + 3);
        let end = url
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
            .unwrap_or(url.len());
        let host_end = url[scheme_end..end]
            .find(['/', '?', '#'])
            .map_or(end, |i| scheme_end + i);
        out.push_str(&url[..host_end]);
        if host_end < end {
            out.push_str("/…");
        }
        rest = &url[end..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn find_url(s: &str) -> Option<usize> {
    match (s.find("http://"), s.find("https://")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Schemeless `//host/path?query` (keep host) and any `?key=` query in a
/// whitespace/quote-delimited token (`file.m4s?e=…`, `GET /x?e=…`).
fn redact_schemeless(text: &str) -> Cow<'_, str> {
    match redact_schemeless_hosts(text) {
        Cow::Borrowed(s) => redact_queries(s),
        Cow::Owned(s) => match redact_queries(&s) {
            Cow::Borrowed(_) => Cow::Owned(s),
            Cow::Owned(q) => Cow::Owned(q),
        },
    }
}

fn redact_schemeless_hosts(text: &str) -> Cow<'_, str> {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut changed = false;
    while i < text.len() {
        if let Some(host_end) = schemeless_host_end(text, i) {
            let url_end = token_end(text, i);
            out.push_str(&text[i..host_end]);
            if host_end < url_end {
                out.push_str("/…");
                changed = true;
            }
            i = url_end;
        } else {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

fn schemeless_host_end(text: &str, i: usize) -> Option<usize> {
    if !text[i..].starts_with("//") {
        return None;
    }
    if i >= 1 && text.as_bytes()[i - 1] == b':' {
        return None;
    }
    let rest = &text[i + 2..];
    if rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') {
        return None;
    }
    let host_len = rest
        .find(|c: char| {
            c == '/'
                || c == '?'
                || c == '#'
                || c.is_whitespace()
                || matches!(c, '"' | '\'' | '<' | '>')
        })
        .unwrap_or(rest.len());
    if host_len == 0 {
        return None;
    }
    Some(i + 2 + host_len)
}

fn token_end(text: &str, start: usize) -> usize {
    start
        + text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
            .unwrap_or(text.len() - start)
}

fn redact_queries(text: &str) -> Cow<'_, str> {
    if !text.contains('?') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(q) = rest.find('?') {
        let after = &rest[q + 1..];
        let token_after = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
            .unwrap_or(after.len());
        let query = &after[..token_after];
        out.push_str(&rest[..q + 1]);
        if query.contains('=') && !query.is_empty() {
            out.push('…');
            changed = true;
        } else {
            out.push_str(query);
        }
        rest = &after[token_after..];
    }
    out.push_str(rest);
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

const CREDENTIAL_KEYS: &[&str] = &[
    "DedeUserID__ckMd5",
    "refresh_token",
    "bili_ticket",
    "access_key",
    "SESSDATA",
    "bili_jct",
    "DedeUserID",
    "buvid3",
    "buvid4",
    "sid",
];

fn redact_credential_keys(text: &str) -> Cow<'_, str> {
    let mut i = 0;
    let mut out = String::new();
    let mut changed = false;
    while i < text.len() {
        let mut matched = None;
        for key in CREDENTIAL_KEYS {
            let end = i + key.len();
            if end < text.len()
                && text.as_bytes()[i..end].eq_ignore_ascii_case(key.as_bytes())
                && key_boundary(text, i, key.len())
            {
                matched = Some(key.len());
                break;
            }
        }
        if let Some(key_len) = matched {
            let val_start = i + key_len + 1;
            let val_len = text[val_start..]
                .find(|c: char| c == ';' || c == '"' || c == '\'' || c.is_whitespace())
                .unwrap_or(text.len() - val_start);
            if !changed {
                out.push_str(&text[..i]);
            }
            out.push_str(&text[i..val_start]);
            out.push_str("<redacted>");
            changed = true;
            i = val_start + val_len;
            continue;
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        if changed {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

fn key_boundary(text: &str, at: usize, key_len: usize) -> bool {
    let before_ok = at == 0 || {
        let b = text.as_bytes()[at - 1];
        !b.is_ascii_alphanumeric() && b != b'_'
    };
    let after_idx = at + key_len;
    let after_ok = text.as_bytes().get(after_idx) == Some(&b'=');
    before_ok && after_ok
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    find_ci(hay, needle).is_some()
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let n = needle.len();
    if n == 0 || hay.len() < n {
        return None;
    }
    hay.char_indices().find_map(|(i, _)| {
        let end = i + n;
        (end <= hay.len()
            && hay.is_char_boundary(end)
            && hay.as_bytes()[i..end].eq_ignore_ascii_case(needle.as_bytes()))
        .then_some(i)
    })
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn redacts_path_and_query() {
        assert_eq!(
            redact("Playing: https://cn-x.bilivideo.com/upgcxcode/a.m4s?e=sig&deadline=1 now"),
            "Playing: https://cn-x.bilivideo.com/… now"
        );
    }

    #[test]
    fn keeps_bare_host_and_plain_text() {
        assert_eq!(redact("open http://host:8080"), "open http://host:8080");
        assert_eq!(redact("no url here"), "no url here");
        assert_eq!(
            redact("a http://h/x b https://k?q=1"),
            "a http://h/… b https://k/…"
        );
    }

    #[test]
    fn redacts_set_property_http_header_fields() {
        let out = redact(
            "Set property: http-header-fields=\"Cookie: SESSDATA=test-secret; bili_jct=x\" -> 1",
        );
        assert!(!out.contains("test-secret"), "{out}");
        assert!(!out.contains("bili_jct=x"), "{out}");
        assert!(out.contains("http-header-fields"), "{out}");
        assert!(out.contains("-> 1"), "{out}");
    }

    #[test]
    fn redacts_schemeless_track_query() {
        assert_eq!(
            redact(
                " ● Audio  --aid=1  '1_da2-1-30280.m4s?e=abc&mid=123&upsig=def' (aac 2ch) [external]"
            ),
            " ● Audio  --aid=1  '1_da2-1-30280.m4s?…' (aac 2ch) [external]"
        );
    }

    #[test]
    fn redacts_schemeless_host_url() {
        assert_eq!(
            redact("Cannot open file '//cn-x.bilivideo.com/upgcxcode/a.m4s?e=sig&mid=123'"),
            "Cannot open file '//cn-x.bilivideo.com/…'"
        );
    }

    #[test]
    fn redacts_get_query_without_scheme() {
        assert_eq!(
            redact("https: request: GET /upgcxcode/a.m4s?e=sig HTTP/1.1"),
            "https: request: GET /upgcxcode/a.m4s?… HTTP/1.1"
        );
    }

    #[test]
    fn redacts_cookie_header_line() {
        assert_eq!(redact("Cookie: SESSDATA=test-secret"), "Cookie: <redacted>");
        assert_eq!(
            redact("Set-Cookie: SESSDATA=test-secret"),
            "Set-Cookie: <redacted>"
        );
        assert_eq!(
            redact("  Authorization: Bearer test-secret"),
            "  Authorization: <redacted>"
        );
    }

    #[test]
    fn redacts_access_key_assignment() {
        let out = redact("token access_key=test-secret-key next");
        assert!(!out.contains("test-secret-key"), "{out}");
        assert!(out.contains("access_key=<redacted>"), "{out}");
    }

    #[test]
    fn redacts_user_agent_referrer_and_cookies_file() {
        let ua = redact("Set property: user-agent=\"Mozilla/5.0 test-secret-ua\" -> 1");
        assert!(!ua.contains("test-secret-ua"), "{ua}");
        assert!(ua.contains("-> 1"), "{ua}");
        let referrer =
            redact("Set property: referrer=\"https://www.bilibili.com/?e=test-secret-ref\" -> 1");
        assert!(!referrer.contains("test-secret-ref"), "{referrer}");
        let cookies = redact("Set property: cookies-file=\"/tmp/test-secret-cookies\" -> 0");
        assert!(!cookies.contains("test-secret-cookies"), "{cookies}");
    }

    #[test]
    fn redacts_change_list_http_header_fields() {
        let out = redact(
            "Run command: change-list, flags=64, args=[name=\"http-header-fields\", operation=\"append\", value=\"Cookie: SESSDATA=s\"]",
        );
        assert!(!out.contains("SESSDATA=s"), "{out}");
        assert!(out.contains("http-header-fields"), "{out}");
    }

    #[test]
    fn redacts_edl_urls() {
        let out = redact(
            "Opening edl://!no_chapters;%10%https://h/a?e=1;!new_stream;%10%https://k/b?e=2",
        );
        assert!(!out.contains("e=1"), "{out}");
        assert!(!out.contains("e=2"), "{out}");
        assert!(out.starts_with("Opening edl://…"), "{out}");
    }

    #[test]
    fn leaves_ordinary_lines_alone() {
        assert_eq!(redact("Track added:"), "Track added:");
        assert_eq!(
            redact("VO: [libmpv] 1920x1080 cuda[nv12]"),
            "VO: [libmpv] 1920x1080 cuda[nv12]"
        );
    }

    /// tracing TRACE for target `mpv` requests mpv `debug` (never mpv `trace`).
    /// The fake URL must not appear in collected output.
    #[test]
    fn loadfile_debug_logs_do_not_leak_secret_query() {
        use std::io::{self, Write};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone)]
        struct LogBuf(Arc<Mutex<String>>);
        impl Write for LogBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0
                    .lock()
                    .expect("log buf")
                    .push_str(&String::from_utf8_lossy(buf));
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for LogBuf {
            type Writer = Self;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buf = LogBuf(Arc::new(Mutex::new(String::new())));
        let captured = Arc::clone(&buf.0);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(buf)
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let player = crate::Player::new(&crate::PlayerOptions {
                hwdec: "no".into(),
                extra: vec![
                    ("vo".into(), "null".into()),
                    ("ao".into(), "null".into()),
                    ("ytdl".into(), "no".into()),
                    ("network-timeout".into(), "1".into()),
                ],
                ..Default::default()
            })
            .expect("create player");
            // Unreachable on purpose: only the redacted mpv log line matters.
            let _ = player.load("https://127.0.0.1:1/x.m4s?e=secret");
            std::thread::sleep(Duration::from_millis(400));
            drop(player);
        });
        let logs = captured.lock().expect("log buf");
        assert!(
            logs.contains("127.0.0.1"),
            "expected a redacted mpv log for the load, got:\n{logs}"
        );
        assert!(
            !logs.contains("secret"),
            "mpv logs leaked the query value:\n{logs}"
        );
        assert!(!logs.contains("e=secret"), "{logs}");
    }
}
