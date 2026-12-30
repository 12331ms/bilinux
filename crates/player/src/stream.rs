//! Stream loading (parallel DASH or sequential muxed media) and playback events.
//!
//! Event callbacks run on the `mpv-events` thread. They must only post work
//! elsewhere; they must not call back into mpv.

use std::ffi::CStr;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;

use libmpv2_sys as sys;

use crate::error::{Error, MpvCode, Result};

/// A DASH (or similar) pair of media URLs to load into mpv.
///
/// `Debug` does not print the URLs: they carry signatures and user `mid`.
pub struct StreamSource {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub title: String,
    pub start: Option<f64>,
    pub user_agent: String,
    pub referrer: String,
    /// Extra per-file `loadfile` options (`key=value,...`), appended after
    /// the title / start options. Must not carry secrets: `Debug` and mpv logs
    /// show it.
    pub extra_opts: Option<String>,
}

impl fmt::Debug for StreamSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamSource")
            .field("video_url", &"<redacted>")
            .field("audio_url", &self.audio_url.as_ref().map(|_| "<redacted>"))
            .field("title", &self.title)
            .field("start", &self.start)
            .field("user_agent", &self.user_agent)
            .field("referrer", &self.referrer)
            .field("extra_opts", &self.extra_opts)
            .finish()
    }
}

/// One muxed media segment, with a positive finite duration in seconds.
///
/// A location can be a URL or a local path. URLs are kept only in memory and
/// redacted by `Debug`. Construction validates the location and duration;
/// private fields prevent subsequent mutation from invalidating them.
#[derive(Clone)]
pub struct MediaSegment {
    url: String,
    length_s: f64,
}

impl MediaSegment {
    pub fn new(url: impl Into<String>, length_s: f64) -> Result<Self> {
        let url = url.into();
        if url.trim().is_empty() {
            return Err(Error::MediaInput {
                field: "segment.url",
                reason: "must not be empty",
            });
        }
        if url.chars().any(char::is_control) {
            return Err(Error::MediaInput {
                field: "segment.url",
                reason: "must not contain control characters",
            });
        }
        if !length_s.is_finite() || length_s <= 0.0 {
            return Err(Error::MediaInput {
                field: "segment.length_s",
                reason: "must be positive and finite",
            });
        }
        Ok(Self { url, length_s })
    }

    /// Sensitive location; callers must not log this value.
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn length_s(&self) -> f64 {
        self.length_s
    }
}

impl fmt::Debug for MediaSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaSegment")
            .field("url", &"<redacted>")
            .field("length_s", &self.length_s)
            .finish()
    }
}

/// An ordered, complete sequence of muxed segments on one media timeline.
///
/// Vector order is timeline order, not a list of CDN alternatives. The caller
/// validates source segment identities/order before constructing this input.
/// Use [`StreamSource`] for parallel DASH video and audio instead.
///
/// A single segment loads directly; multiple segments use one sequential EDL.
/// This type contains no content-service identity, access state or cookies.
pub struct MediaSource {
    pub segments: Vec<MediaSegment>,
    pub title: String,
    /// Global timeline seconds. Must be finite, nonnegative and less than
    /// [`Self::duration_s`]; invalid starts are rejected, never clamped.
    pub start: Option<f64>,
    pub user_agent: String,
    pub referrer: String,
    /// Extra per-file options, appended verbatim like [`StreamSource`].
    /// Must not carry secrets, override title/start, or trim the timeline.
    pub extra_opts: Option<String>,
}

impl MediaSource {
    /// Checked total declared duration in seconds (not a probe of the files).
    pub fn duration_s(&self) -> Result<f64> {
        if self.segments.is_empty() {
            return Err(Error::MediaInput {
                field: "segments",
                reason: "must not be empty",
            });
        }
        let mut total = 0.0;
        for segment in &self.segments {
            let next = total + segment.length_s;
            // In addition to overflow, reject a segment too small to advance
            // the represented timeline rather than silently losing it.
            if !next.is_finite() || next <= total {
                return Err(Error::MediaInput {
                    field: "segments.length_s",
                    reason: "total duration cannot be represented",
                });
            }
            total = next;
        }
        Ok(total)
    }

    pub(crate) fn prepare(&self) -> Result<(String, String)> {
        let total = self.duration_s()?;
        if let Some(start) = self.start
            && (!start.is_finite() || start < 0.0 || start >= total)
        {
            return Err(Error::MediaInput {
                field: "start",
                reason: "must be finite and within the media timeline",
            });
        }
        // Validate every string before the first mpv property mutation, not
        // just when CString conversion eventually reaches loadfile.
        for (field, value) in [
            ("title", self.title.as_str()),
            ("user_agent", self.user_agent.as_str()),
            ("referrer", self.referrer.as_str()),
            ("extra_opts", self.extra_opts.as_deref().unwrap_or("")),
        ] {
            if value.contains('\0') {
                return Err(Error::MediaInput {
                    field,
                    reason: "must not contain a NUL byte",
                });
            }
        }
        let url = if self.segments.len() == 1 {
            self.segments[0].url.clone()
        } else {
            let mut edl = String::from("edl://!no_chapters");
            for segment in &self.segments {
                edl.push_str(&format!(
                    ";%{}%{},start=0,length={}",
                    segment.url.len(),
                    segment.url,
                    segment.length_s
                ));
            }
            edl
        };
        // Emit signed zero as an explicit nonnegative zero-second start.
        let start = self.start.map(|s| if s == 0.0 { 0.0 } else { s });
        let opts = file_options(&self.title, start, self.extra_opts.as_deref());
        Ok((url, opts))
    }
}

impl fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaSource")
            .field("segments", &self.segments)
            .field("title", &"<redacted>")
            .field("start", &self.start)
            .field("user_agent", &"<redacted>")
            .field("referrer", &"<redacted>")
            .field(
                "extra_opts",
                &self.extra_opts.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Why playback of the current file ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Eof,
    Error,
    Stop,
    Other,
}

/// Playback notifications for the application (URL fallback, title, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerEvent {
    /// The file loaded, with its identity copied from this event client's
    /// `START_FILE`. `None` means the lifecycle could not be associated
    /// (e.g. after queue overflow); never infer it from the current playlist.
    FileLoaded { playlist_entry_id: Option<i64> },
    /// A seek started (`MPV_EVENT_SEEK`: app seek, loop, chapter, ...).
    /// `time-pos` may already report the target; playback resumes with
    /// [`PlayerEvent::PlaybackRestart`].
    Seeking,
    /// Seek (or equivalent) finished and playback is ready at the new position.
    PlaybackRestart,
    EndFile {
        reason: EndReason,
        playlist_entry_id: i64,
    },
    /// `paused-for-cache` changed: `true` while playback waits for the
    /// network cache, `false` once it runs again. Only sent on changes.
    CacheStall(bool),
    /// `MPV_EVENT_VIDEO_RECONFIG`: the video output parameters may have
    /// changed (new stream, size / aspect, video gone). Can repeat without
    /// an actual change; re-read `video-out-params` and compare.
    VideoReconfig,
    /// `eof-reached` changed: `true` once playback hit the end of the file
    /// (`keep-open` holds the last frame), `false` when it leaves the end
    /// again (seek back, new file). Only sent on changes.
    EofReached(bool),
    /// A low-frequency transport property changed. Read the current values
    /// together on the main thread. Position is deliberately never observed.
    PlaybackChanged,
}

/// `reply_userdata` of the `paused-for-cache` observation on the event client.
const PAUSED_FOR_CACHE_ID: u64 = 1;
/// `reply_userdata` of the `eof-reached` observation on the event client.
const EOF_REACHED_ID: u64 = 2;
const PLAYBACK_ID: u64 = 3;

/// Tracks an observed flag property and reports only actual changes.
/// `None` (property unavailable, e.g. between files) counts as `false`, so
/// the initial `false` notification after observing says nothing.
#[derive(Debug, Default)]
struct FlagTracker {
    on: bool,
}

impl FlagTracker {
    fn update(&mut self, value: Option<bool>) -> Option<bool> {
        let on = value.unwrap_or(false);
        if on == self.on {
            return None;
        }
        self.on = on;
        Some(on)
    }
}

/// Reads a `MPV_FORMAT_FLAG` property change; `None` when unavailable.
fn flag_value(prop: &sys::mpv_event_property) -> Option<bool> {
    if prop.format == sys::mpv_format_MPV_FORMAT_FLAG && !prop.data.is_null() {
        // SAFETY: format FLAG means `data` points to a C int.
        Some(unsafe { *(prop.data as *const std::ffi::c_int) } != 0)
    } else {
        None
    }
}

/// Owns a node filled by `mpv_command_ret` so its contents are freed.
pub(crate) struct NodeGuard(pub sys::mpv_node);

impl Drop for NodeGuard {
    fn drop(&mut self) {
        // SAFETY: only constructed after a successful `mpv_command_ret`.
        unsafe { sys::mpv_free_node_contents(&mut self.0) };
    }
}

/// Reads `playlist_entry_id` from a `loadfile` return node (a map, or a bare int).
pub(crate) fn playlist_entry_id(node: &sys::mpv_node) -> Option<i64> {
    match node.format {
        sys::mpv_format_MPV_FORMAT_INT64 => {
            // SAFETY: format says this union member is an int64.
            Some(unsafe { node.u.int64 })
        }
        sys::mpv_format_MPV_FORMAT_NODE_MAP => {
            // SAFETY: format says `u.list` is a map; null means empty.
            let list = unsafe { node.u.list.as_ref()? };
            if list.num <= 0 || list.values.is_null() || list.keys.is_null() {
                return None;
            }
            for i in 0..list.num as usize {
                // SAFETY: keys[i] / values[i] are valid for 0..num.
                let key = unsafe { CStr::from_ptr(*list.keys.add(i)) };
                if key.to_bytes() != b"playlist_entry_id" {
                    continue;
                }
                // SAFETY: values[i] is valid for 0..num (checked non-null above).
                let value = unsafe { &*list.values.add(i) };
                if value.format == sys::mpv_format_MPV_FORMAT_INT64 {
                    // SAFETY: format says this union member is an int64.
                    return Some(unsafe { value.u.int64 });
                }
            }
            None
        }
        _ => None,
    }
}

/// Builds the `loadfile` URL: a bare video URL, or an EDL string that joins
/// video and audio as internal streams. `%len%` uses UTF-8 byte length.
pub(crate) fn stream_url(s: &StreamSource) -> String {
    match s.audio_url.as_deref() {
        None => s.video_url.clone(),
        Some(audio) => format!(
            "edl://!no_chapters;%{}%{};!new_stream;!no_chapters;%{}%{}",
            s.video_url.len(),
            s.video_url,
            audio.len(),
            audio
        ),
    }
}

/// Per-file `loadfile` options. Title is `%len%`-wrapped so commas in the
/// title cannot split the option list. `extra_opts` goes last, verbatim.
pub(crate) fn per_file_options(s: &StreamSource) -> String {
    file_options(&s.title, s.start, s.extra_opts.as_deref())
}

fn file_options(title: &str, start: Option<f64>, extra_opts: Option<&str>) -> String {
    let mut opts = format!("force-media-title=%{}%{}", title.len(), title);
    if let Some(start) = start {
        opts.push_str(&format!(",start={start}"));
    }
    if let Some(extra) = extra_opts.filter(|e| !e.is_empty()) {
        opts.push(',');
        opts.push_str(extra);
    }
    opts
}

struct EventHandle(NonNull<sys::mpv_handle>);

// SAFETY: used by exactly one thread after creation, same as `log::LogHandle`.
unsafe impl Send for EventHandle {}

/// # Safety
/// `main` must be a valid, initialized mpv handle.
pub(crate) unsafe fn spawn_event_thread(
    main: NonNull<sys::mpv_handle>,
    playback: bool,
    on_event: impl Fn(PlayerEvent) + Send + 'static,
) -> Result<()> {
    // SAFETY: `main` is valid per the caller contract.
    let raw = unsafe { sys::mpv_create_weak_client(main.as_ptr(), c"bilinux-events".as_ptr()) };
    let Some(handle) = NonNull::new(raw) else {
        return Err(Error::Events("mpv_create_weak_client failed"));
    };
    // Observations belong to this client and end with its `mpv_destroy`, so
    // no unobserve is needed. A failure only loses that property's events.
    let transport = [
        c"pause",
        c"volume",
        c"mute",
        c"speed",
        c"duration",
        c"idle-active",
    ];
    for (id, name) in [
        (PAUSED_FOR_CACHE_ID, c"paused-for-cache"),
        (EOF_REACHED_ID, c"eof-reached"),
    ]
    .into_iter()
    .chain(
        transport
            .into_iter()
            .filter(|_| playback)
            .map(|name| (PLAYBACK_ID, name)),
    ) {
        // SAFETY: `handle` is valid; the name is a static NUL-terminated string.
        let rc = unsafe {
            sys::mpv_observe_property(
                handle.as_ptr(),
                id,
                name.as_ptr(),
                if id == PLAYBACK_ID {
                    sys::mpv_format_MPV_FORMAT_NONE
                } else {
                    sys::mpv_format_MPV_FORMAT_FLAG
                },
            )
        };
        if rc < 0 {
            tracing::warn!(code = %MpvCode(rc), property = ?name, "cannot observe property");
        }
    }

    let moved = EventHandle(handle);
    let spawned = std::thread::Builder::new()
        .name("mpv-events".into())
        .spawn(move || run(moved, on_event));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "failed to spawn mpv event thread");
        // SAFETY: valid handle, not used afterwards.
        unsafe { sys::mpv_destroy(handle.as_ptr()) };
        return Err(Error::Events("failed to spawn mpv-events thread"));
    }
    Ok(())
}

fn run(handle: EventHandle, on_event: impl Fn(PlayerEvent)) {
    let h = handle.0.as_ptr();
    let mut decoder = EventDecoder::default();
    loop {
        // SAFETY: `h` stays valid until destroy below.
        let event = unsafe { &*sys::mpv_wait_event(h, -1.0) };
        if event.event_id == sys::mpv_event_id_MPV_EVENT_SHUTDOWN {
            break;
        }
        // SAFETY: this client's native event and payload are still valid:
        // this is its only reader, and the next wait has not happened.
        if let Some(ev) = unsafe { decoder.decode(event) } {
            // A panic in the app callback must not skip mpv_destroy below:
            // the core waits for this weak client on shutdown.
            let _ = catch_unwind(AssertUnwindSafe(|| on_event(ev)));
        }
    }
    // SAFETY: last use of the handle.
    unsafe { sys::mpv_destroy(h) };
}

/// Per-reader lifecycle association. Only owned scalars leave the decoder;
/// neither a native payload nor a current-playlist snapshot is retained.
#[derive(Default)]
struct EventDecoder {
    loading_entry: Option<i64>,
    cache: FlagTracker,
    eof: FlagTracker,
}

impl EventDecoder {
    /// Decode and associate one event before the next native wait.
    ///
    /// # Safety
    /// Non-null `event.data` must point to the payload type specified by
    /// `event.event_id`, valid for this call (as returned by mpv_wait_event).
    unsafe fn decode(&mut self, event: &sys::mpv_event) -> Option<PlayerEvent> {
        match event.event_id {
            sys::mpv_event_id_MPV_EVENT_START_FILE => {
                self.loading_entry = if event.data.is_null() {
                    None
                } else {
                    // SAFETY: START_FILE's non-null payload is mpv_event_start_file,
                    // alive for this call per the caller contract. Copy only the id.
                    Some(unsafe {
                        (*(event.data as *const sys::mpv_event_start_file)).playlist_entry_id
                    })
                };
                None
            }
            sys::mpv_event_id_MPV_EVENT_FILE_LOADED => Some(PlayerEvent::FileLoaded {
                playlist_entry_id: self.loading_entry,
            }),
            sys::mpv_event_id_MPV_EVENT_QUEUE_OVERFLOW => {
                // Missing lifecycle events make the owner unknowable until
                // another valid START. END and live properties cannot repair it.
                self.loading_entry = None;
                None
            }
            sys::mpv_event_id_MPV_EVENT_SEEK => Some(PlayerEvent::Seeking),
            sys::mpv_event_id_MPV_EVENT_PLAYBACK_RESTART => Some(PlayerEvent::PlaybackRestart),
            sys::mpv_event_id_MPV_EVENT_VIDEO_RECONFIG => Some(PlayerEvent::VideoReconfig),
            sys::mpv_event_id_MPV_EVENT_END_FILE => {
                if event.data.is_null() {
                    self.loading_entry = None;
                    return None;
                }
                // SAFETY: END_FILE's payload is mpv_event_end_file, valid for
                // this call per the caller contract. No pointer is retained.
                let data = unsafe { &*(event.data as *const sys::mpv_event_end_file) };
                let reason = end_reason(data.reason);
                let playlist_entry_id = data.playlist_entry_id;
                if self.loading_entry == Some(playlist_entry_id) {
                    self.loading_entry = None;
                }
                Some(PlayerEvent::EndFile {
                    reason,
                    playlist_entry_id,
                })
            }
            sys::mpv_event_id_MPV_EVENT_PROPERTY_CHANGE if !event.data.is_null() => {
                // SAFETY: PROPERTY_CHANGE data is `mpv_event_property` until the next wait.
                let prop = unsafe { &*(event.data as *const sys::mpv_event_property) };
                match event.reply_userdata {
                    PLAYBACK_ID => Some(PlayerEvent::PlaybackChanged),
                    PAUSED_FOR_CACHE_ID => self
                        .cache
                        .update(flag_value(prop))
                        .map(PlayerEvent::CacheStall),
                    EOF_REACHED_ID => self
                        .eof
                        .update(flag_value(prop))
                        .map(PlayerEvent::EofReached),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

fn end_reason(reason: sys::mpv_end_file_reason) -> EndReason {
    match reason {
        sys::mpv_end_file_reason_MPV_END_FILE_REASON_EOF => EndReason::Eof,
        sys::mpv_end_file_reason_MPV_END_FILE_REASON_STOP => EndReason::Stop,
        sys::mpv_end_file_reason_MPV_END_FILE_REASON_ERROR => EndReason::Error,
        _ => EndReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_event(event_id: sys::mpv_event_id) -> sys::mpv_event {
        sys::mpv_event {
            event_id,
            error: 0,
            reply_userdata: 0,
            data: std::ptr::null_mut(),
        }
    }

    fn decode_empty(
        decoder: &mut EventDecoder,
        event_id: sys::mpv_event_id,
    ) -> Option<PlayerEvent> {
        // SAFETY: all payloads are null, deliberately testing absent native data.
        unsafe { decoder.decode(&empty_event(event_id)) }
    }

    fn start(decoder: &mut EventDecoder, id: i64) -> Option<PlayerEvent> {
        let mut payload = sys::mpv_event_start_file {
            playlist_entry_id: id,
        };
        let mut event = empty_event(sys::mpv_event_id_MPV_EVENT_START_FILE);
        event.data = (&raw mut payload).cast();
        // SAFETY: START_FILE points to the matching stack payload, alive for the call.
        unsafe { decoder.decode(&event) }
    }

    fn end(
        decoder: &mut EventDecoder,
        id: i64,
        reason: sys::mpv_end_file_reason,
    ) -> Option<PlayerEvent> {
        let mut payload = sys::mpv_event_end_file {
            reason,
            error: 0,
            playlist_entry_id: id,
            playlist_insert_id: 0,
            playlist_insert_num_entries: 0,
        };
        let mut event = empty_event(sys::mpv_event_id_MPV_EVENT_END_FILE);
        event.data = (&raw mut payload).cast();
        // SAFETY: END_FILE points to its matching stack payload, alive for the call.
        unsafe { decoder.decode(&event) }
    }

    fn loaded(decoder: &mut EventDecoder, expected: Option<i64>) -> PlayerEvent {
        let event = decode_empty(decoder, sys::mpv_event_id_MPV_EVENT_FILE_LOADED)
            .expect("owned loaded notification");
        assert_eq!(
            event,
            PlayerEvent::FileLoaded {
                playlist_entry_id: expected
            }
        );
        event
    }

    #[test]
    fn event_decoder_copies_opaque_start_identity_and_replaces_it_privately() {
        let mut decoder = EventDecoder::default();
        loaded(&mut decoder, None);
        for id in [0, -1, i64::MIN, i64::MAX, 42, 42] {
            assert_eq!(start(&mut decoder, id), None, "START stays private");
            loaded(&mut decoder, Some(id));
        }
        let owned_a = loaded(&mut decoder, Some(42));
        start(&mut decoder, 43);
        let owned_b = loaded(&mut decoder, Some(43));
        assert_ne!(
            owned_a, owned_b,
            "later starts cannot relabel queued values"
        );
        assert_eq!(
            owned_a,
            PlayerEvent::FileLoaded {
                playlist_entry_id: Some(42)
            }
        );
    }

    #[test]
    fn event_decoder_matching_end_clears_for_every_native_reason() {
        for (native, expected) in [
            (
                sys::mpv_end_file_reason_MPV_END_FILE_REASON_EOF,
                EndReason::Eof,
            ),
            (
                sys::mpv_end_file_reason_MPV_END_FILE_REASON_STOP,
                EndReason::Stop,
            ),
            (
                sys::mpv_end_file_reason_MPV_END_FILE_REASON_ERROR,
                EndReason::Error,
            ),
            (
                sys::mpv_end_file_reason_MPV_END_FILE_REASON_QUIT,
                EndReason::Other,
            ),
            (
                sys::mpv_end_file_reason_MPV_END_FILE_REASON_REDIRECT,
                EndReason::Other,
            ),
            (999, EndReason::Other),
        ] {
            let mut decoder = EventDecoder::default();
            start(&mut decoder, 17);
            assert_eq!(
                end(&mut decoder, 17, native),
                Some(PlayerEvent::EndFile {
                    reason: expected,
                    playlist_entry_id: 17,
                })
            );
            loaded(&mut decoder, None);
            start(&mut decoder, 18);
            loaded(&mut decoder, Some(18));
        }
    }

    #[test]
    fn event_decoder_old_end_preserves_new_owner_but_never_rebuilds_a_lost_one() {
        let mut decoder = EventDecoder::default();
        start(&mut decoder, 1);
        start(&mut decoder, 2);
        end(
            &mut decoder,
            1,
            sys::mpv_end_file_reason_MPV_END_FILE_REASON_STOP,
        );
        loaded(&mut decoder, Some(2));
        decode_empty(&mut decoder, sys::mpv_event_id_MPV_EVENT_QUEUE_OVERFLOW);
        end(
            &mut decoder,
            2,
            sys::mpv_end_file_reason_MPV_END_FILE_REASON_STOP,
        );
        loaded(&mut decoder, None);
    }

    #[test]
    fn event_decoder_null_payloads_and_overflow_require_a_new_valid_start() {
        for invalid in [
            sys::mpv_event_id_MPV_EVENT_START_FILE,
            sys::mpv_event_id_MPV_EVENT_END_FILE,
            sys::mpv_event_id_MPV_EVENT_QUEUE_OVERFLOW,
        ] {
            let mut decoder = EventDecoder::default();
            start(&mut decoder, 8);
            assert_eq!(decode_empty(&mut decoder, invalid), None);
            loaded(&mut decoder, None);
            // Unrelated notifications do not invent a lifecycle owner.
            assert_eq!(
                decode_empty(&mut decoder, sys::mpv_event_id_MPV_EVENT_SEEK),
                Some(PlayerEvent::Seeking)
            );
            assert_eq!(
                decode_empty(&mut decoder, sys::mpv_event_id_MPV_EVENT_PLAYBACK_RESTART),
                Some(PlayerEvent::PlaybackRestart)
            );
            loaded(&mut decoder, None);
            start(&mut decoder, 9);
            loaded(&mut decoder, Some(9));
        }
    }

    #[test]
    fn event_decoder_clients_have_independent_lifecycle_and_flag_state() {
        let mut a = EventDecoder::default();
        let mut b = EventDecoder::default();
        start(&mut a, 10);
        loaded(&mut b, None);
        start(&mut b, 20);
        decode_empty(&mut a, sys::mpv_event_id_MPV_EVENT_QUEUE_OVERFLOW);
        loaded(&mut a, None);
        loaded(&mut b, Some(20));
        let mut flag = 1;
        let mut prop = sys::mpv_event_property {
            name: c"paused-for-cache".as_ptr(),
            format: sys::mpv_format_MPV_FORMAT_FLAG,
            data: (&raw mut flag).cast(),
        };
        let mut event = empty_event(sys::mpv_event_id_MPV_EVENT_PROPERTY_CHANGE);
        event.reply_userdata = PAUSED_FOR_CACHE_ID;
        event.data = (&raw mut prop).cast();
        // SAFETY: property and C-int payloads match the format and stay alive.
        unsafe {
            assert_eq!(a.decode(&event), Some(PlayerEvent::CacheStall(true)));
            assert_eq!(a.decode(&event), None);
            assert_eq!(b.decode(&event), Some(PlayerEvent::CacheStall(true)));
        }
        loaded(&mut b, Some(20));
    }

    fn source(video: &str, audio: Option<&str>, title: &str, start: Option<f64>) -> StreamSource {
        StreamSource {
            video_url: video.to_owned(),
            audio_url: audio.map(str::to_owned),
            title: title.to_owned(),
            start,
            user_agent: "ua".into(),
            referrer: "https://www.bilibili.com/".into(),
            extra_opts: None,
        }
    }

    fn media_source(segments: &[(&str, f64)], start: Option<f64>) -> MediaSource {
        MediaSource {
            segments: segments
                .iter()
                .map(|(url, length)| MediaSegment::new(*url, *length).expect("valid segment"))
                .collect(),
            title: "t".into(),
            start,
            user_agent: "test,ua".into(),
            referrer: "https://referrer.invalid/".into(),
            extra_opts: None,
        }
    }

    /// Independent parser of the emitted subset, checking byte boundaries
    /// rather than splitting on delimiters that may occur inside locations.
    fn sequential_entries(edl: &str) -> Vec<(&str, f64)> {
        let mut rest = edl.strip_prefix("edl://!no_chapters;").expect("EDL header");
        let mut entries = Vec::new();
        loop {
            rest = rest.strip_prefix('%').expect("byte-quoted location");
            let (length, tail) = rest.split_once('%').expect("byte count terminator");
            let length: usize = length.parse().expect("byte count");
            let url = tail.get(..length).expect("UTF-8 byte boundary");
            rest = tail[length..]
                .strip_prefix(",start=0,length=")
                .expect("explicit source start and length");
            let (seconds, next) = rest.split_once(';').unwrap_or((rest, ""));
            entries.push((url, seconds.parse().expect("duration in seconds")));
            if next.is_empty() {
                return entries;
            }
            rest = next;
        }
    }

    #[test]
    fn one_muxed_segment_loads_directly_without_audio() {
        let s = media_source(&[("https://media.invalid/one.mp4", 180.137)], Some(12.5));
        let (url, opts) = s.prepare().expect("valid media");
        assert_eq!(url, "https://media.invalid/one.mp4");
        assert_eq!(opts, "force-media-title=%1%t,start=12.5");
        assert_eq!(s.duration_s().expect("duration"), 180.137);
        assert_eq!(s.segments[0].url(), url);
        assert_eq!(s.segments[0].length_s(), 180.137);
    }

    #[test]
    fn sequential_edl_quotes_bytes_and_preserves_global_second_segment_start() {
        let s = media_source(
            &[
                ("https://h/一,二;!%片.mp4", 1.2),
                ("https://h/second.mp4", 1.3),
            ],
            Some(1.6),
        );
        let (url, opts) = s.prepare().expect("valid media");
        assert_eq!(
            url,
            "edl://!no_chapters;%27%https://h/一,二;!%片.mp4,start=0,length=1.2;\
             %20%https://h/second.mp4,start=0,length=1.3"
        );
        assert_eq!(
            sequential_entries(&url),
            vec![
                ("https://h/一,二;!%片.mp4", 1.2),
                ("https://h/second.mp4", 1.3)
            ]
        );
        assert_eq!(s.duration_s().expect("duration"), 2.5);
        // This is one global 1.6-second start, not a local 0.4-second start.
        assert_eq!(opts, "force-media-title=%1%t,start=1.6");
        assert!(!url.contains("!new_stream"));
    }

    #[test]
    fn sequential_edl_keeps_all_segments_in_original_order() {
        for count in [2, 3, 8, 32] {
            let locations: Vec<_> = (0..count)
                .map(|i| format!("https://media.invalid/segment-{i}.mp4"))
                .collect();
            let segments: Vec<_> = locations
                .iter()
                .enumerate()
                .map(|(i, url)| (url.as_str(), i as f64 + 0.5))
                .collect();
            let s = media_source(&segments, None);
            let (url, opts) = s.prepare().expect("valid timeline");
            assert_eq!(sequential_entries(&url), segments);
            assert_eq!(
                s.duration_s().expect("duration"),
                (count * count) as f64 / 2.0
            );
            assert_eq!(opts, "force-media-title=%1%t");
            assert!(!url.contains("!new_stream"));
        }
    }

    #[test]
    fn changing_one_segment_location_keeps_the_complete_timeline() {
        let mut s = media_source(
            &[
                ("https://media.invalid/first.mp4", 1.2),
                ("https://media.invalid/second.mp4", 1.3),
                ("https://media.invalid/third.mp4", 2.0),
            ],
            Some(1.6),
        );
        s.segments[1] = MediaSegment::new("https://backup.invalid/second.mp4", 1.3)
            .expect("replacement segment");
        let (url, opts) = s.prepare().expect("valid timeline");
        assert_eq!(
            sequential_entries(&url),
            vec![
                ("https://media.invalid/first.mp4", 1.2),
                ("https://backup.invalid/second.mp4", 1.3),
                ("https://media.invalid/third.mp4", 2.0),
            ]
        );
        assert_eq!(s.duration_s().expect("duration"), 4.5);
        assert_eq!(opts, "force-media-title=%1%t,start=1.6");
    }

    #[test]
    fn segment_rejects_empty_locations_controls_and_invalid_lengths() {
        for url in ["", " \t ", "https://media.invalid/\0private", "local\nfile"] {
            assert!(matches!(
                MediaSegment::new(url, 1.0),
                Err(Error::MediaInput {
                    field: "segment.url",
                    ..
                })
            ));
        }
        for length in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                MediaSegment::new("https://media.invalid/one.mp4", length),
                Err(Error::MediaInput {
                    field: "segment.length_s",
                    ..
                })
            ));
        }
    }

    #[test]
    fn media_rejects_empty_timeline_overflow_and_lost_segments() {
        let empty = media_source(&[], None);
        assert!(matches!(
            empty.prepare(),
            Err(Error::MediaInput {
                field: "segments",
                ..
            })
        ));
        for lengths in [[f64::MAX, f64::MAX], [1e20, 1.0]] {
            let s = media_source(&[("first", lengths[0]), ("second", lengths[1])], None);
            assert!(matches!(
                s.duration_s(),
                Err(Error::MediaInput {
                    field: "segments.length_s",
                    ..
                })
            ));
            assert!(s.prepare().is_err());
        }
    }

    #[test]
    fn media_start_must_be_finite_and_strictly_within_global_timeline() {
        let mut s = media_source(&[("first", 1.2), ("second", 1.3)], None);
        for start in [-1.0, f64::NAN, f64::NEG_INFINITY, f64::INFINITY, 2.5, 2.6] {
            s.start = Some(start);
            assert!(matches!(
                s.prepare(),
                Err(Error::MediaInput { field: "start", .. })
            ));
        }
        for start in [0.0, 1.2, 1.6, 2.499] {
            s.start = Some(start);
            assert!(s.prepare().is_ok(), "global start {start}");
        }
        s.start = Some(-0.0);
        assert_eq!(
            s.prepare().expect("negative zero").1,
            "force-media-title=%1%t,start=0"
        );
    }

    #[test]
    fn media_validates_all_strings_before_loading() {
        for field in ["title", "user_agent", "referrer", "extra_opts"] {
            let mut s = media_source(&[("first", 1.0)], None);
            match field {
                "title" => s.title = "bad\0title".into(),
                "user_agent" => s.user_agent = "bad\0ua".into(),
                "referrer" => s.referrer = "https://referrer.invalid/\0private".into(),
                "extra_opts" => s.extra_opts = Some("volume=\0private".into()),
                _ => unreachable!(),
            }
            match s.prepare() {
                Err(Error::MediaInput { field: actual, .. }) => assert_eq!(actual, field),
                _ => panic!("NUL in {field} was accepted"),
            }
        }
    }

    #[test]
    fn sequential_and_legacy_per_file_options_are_identical() {
        for start in [None, Some(0.0), Some(1.6)] {
            for extra in [None, Some(""), Some("demuxer-max-back-bytes=0,volume=80")] {
                let mut legacy = source("first", None, "一,;二", start);
                legacy.extra_opts = extra.map(str::to_owned);
                let mut sequential = media_source(&[("first", 1.2), ("second", 1.3)], start);
                sequential.title = legacy.title.clone();
                sequential.extra_opts = legacy.extra_opts.clone();
                let (_, opts) = sequential.prepare().expect("valid timeline");
                assert_eq!(opts, per_file_options(&legacy));
                assert!(opts.starts_with("force-media-title=%8%一,;二"));
            }
        }
    }

    #[test]
    fn new_media_debug_errors_and_existing_log_pipeline_redact_locations() {
        let url = "https://media.invalid/private-path?fixture=private-value";
        let segment = MediaSegment::new(url, 1.2).expect("segment");
        let d = format!("{segment:?}");
        assert!(!d.contains("private"), "{d}");
        assert!(d.contains("<redacted>"), "{d}");

        let mut s = media_source(&[(url, 1.2), (url, 1.3)], None);
        // Headers, titles and extra options may themselves contain URLs.
        s.title = url.into();
        s.user_agent = url.into();
        s.referrer = url.into();
        s.extra_opts = Some(format!("fixture-option={url}"));
        for d in [format!("{s:?}"), format!("{s:#?}")] {
            assert!(!d.contains("private"), "{d}");
            assert!(!d.contains("https://"), "{d}");
            assert!(d.contains("length_s"), "{d}");
        }
        let (edl, _) = s.prepare().expect("valid strings");
        let line = crate::log::redact(&format!("Loading {edl}")).into_owned();
        assert!(!line.contains("private"), "{line}");
        assert!(line.contains("edl://…"), "{line}");

        s.start = Some(3.0);
        let err = s.prepare().expect_err("out-of-range start");
        for text in [err.to_string(), format!("{err:?}")] {
            assert!(!text.contains("private"), "{text}");
            assert!(text.contains("start"), "{text}");
        }
        let err = MediaSegment::new(format!("{url}\0"), 1.0).expect_err("bad location");
        assert!(!format!("{err:?}: {err}").contains("private"));
        let err = MediaSegment::new(url, f64::NAN).expect_err("bad duration");
        assert!(!format!("{err:?}: {err}").contains("private"));
    }

    #[test]
    fn video_only_is_not_edl() {
        let s = source("https://h/v.m4s", None, "t", None);
        assert_eq!(stream_url(&s), "https://h/v.m4s");
    }

    #[test]
    fn edl_joins_audio_with_utf8_byte_lengths() {
        let video = "https://h/视频.m4s";
        let audio = "https://h/音.m4s";
        let s = source(video, Some(audio), "t", None);
        assert_eq!(
            stream_url(&s),
            format!(
                "edl://!no_chapters;%{}%{};!new_stream;!no_chapters;%{}%{}",
                video.len(),
                video,
                audio.len(),
                audio
            )
        );
        assert_eq!(video.len(), "https://h/视频.m4s".len());
        assert!(video.len() > video.chars().count());
    }

    #[test]
    fn title_percent_len_covers_comma_semicolon_and_chinese() {
        let title = "逗号,分号;中文";
        let s = source("https://h/v", None, title, Some(12.5));
        let opts = per_file_options(&s);
        assert_eq!(
            opts,
            format!("force-media-title=%{}%{},start=12.5", title.len(), title)
        );
        assert!(title.len() > title.chars().count());
    }

    #[test]
    fn start_omitted_when_none() {
        let s = source("https://h/v", None, "t", None);
        assert_eq!(per_file_options(&s), "force-media-title=%1%t");
    }

    #[test]
    fn extra_opts_appended_last() {
        let mut s = source("https://h/v", None, "t", Some(3.0));
        s.extra_opts = Some("demuxer-max-back-bytes=0".into());
        assert_eq!(
            per_file_options(&s),
            "force-media-title=%1%t,start=3,demuxer-max-back-bytes=0"
        );
        s.start = None;
        assert_eq!(
            per_file_options(&s),
            "force-media-title=%1%t,demuxer-max-back-bytes=0"
        );
        s.extra_opts = Some(String::new());
        assert_eq!(per_file_options(&s), "force-media-title=%1%t");
        assert!(format!("{s:?}").contains("extra_opts"));
    }

    #[test]
    fn playlist_entry_id_from_int64_node() {
        let node = sys::mpv_node {
            format: sys::mpv_format_MPV_FORMAT_INT64,
            u: sys::mpv_node__bindgen_ty_1 { int64: 42 },
        };
        assert_eq!(playlist_entry_id(&node), Some(42));
    }

    #[test]
    fn flag_tracker_emits_only_on_change() {
        // Same tracker for `paused-for-cache` (CacheStall) and `eof-reached`
        // (EofReached).
        let mut t = FlagTracker::default();
        // Initial notification after observe: false, nothing to say.
        assert_eq!(t.update(Some(false)), None);
        assert_eq!(t.update(Some(true)), Some(true));
        assert_eq!(t.update(Some(true)), None);
        assert_eq!(t.update(Some(false)), Some(false));
        assert_eq!(t.update(Some(false)), None);
        // Unavailable (between files) while on turns it off once.
        assert_eq!(t.update(Some(true)), Some(true));
        assert_eq!(t.update(None), Some(false));
        assert_eq!(t.update(None), None);
    }

    #[test]
    fn eof_tracker_skips_initial_unavailable_value() {
        let mut t = FlagTracker::default();
        // Before a file is loaded `eof-reached` is unavailable.
        assert_eq!(t.update(None), None);
        assert_eq!(
            t.update(Some(true)).map(PlayerEvent::EofReached),
            Some(PlayerEvent::EofReached(true))
        );
        // Seek back from the end.
        assert_eq!(
            t.update(Some(false)).map(PlayerEvent::EofReached),
            Some(PlayerEvent::EofReached(false))
        );
    }

    #[test]
    fn debug_hides_urls() {
        let s = source(
            "https://h/v.m4s?e=secret",
            Some("https://h/a.m4s?e=secret"),
            "t",
            None,
        );
        let d = format!("{s:?}");
        assert!(!d.contains("secret"), "{d}");
        assert!(d.contains("<redacted>"), "{d}");
        assert!(d.contains("title"), "{d}");
    }
}
