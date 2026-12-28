//! Thread-safe, bounded image bank for live danmaku emotes drawn on the video
//! overlay (`dm-compose` and the GTK `dm-raster` fallback).
//!
//! Stores tightly packed premultiplied BGRA8888 first frames (no GTK widgets),
//! fetched asynchronously on tokio and decoded on the blocking pool. Callers
//! register wake callbacks (`WakeFd::ring` for `dm-compose`, coalesced idle
//! dispatch for `DanmakuOverlay`) and poll [`DmEmoteBank::version`] to upgrade
//! previously rendered fallback-text comments once their images arrive.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bili_api::Client;
use tokio::sync::Semaphore;

use crate::cover_cache::LruCache;
use crate::gif_decode::{DmEmoteImage, decode_first_frame_bgra};
use crate::runtime;

const MAX_ENTRIES: usize = 256;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONCURRENT: usize = 4;
const MAX_EMOTE_SIDE: u32 = 256;
const FAIL_TTL: Duration = Duration::from_secs(60);

type Waker = Arc<dyn Fn() + Send + Sync>;

struct Inner {
    cache: LruCache<String, DmEmoteImage>,
    inflight: HashSet<String>,
    failed: HashMap<String, Instant>,
    next_waker_id: u64,
    wakers: Vec<(u64, Waker)>,
}

/// Shared non-blocking emote cache for one live player layer.
pub struct DmEmoteBank {
    inner: Mutex<Inner>,
    sem: Arc<Semaphore>,
    version: AtomicU64,
}

impl Default for DmEmoteBank {
    fn default() -> Self {
        Self::new()
    }
}

impl DmEmoteBank {
    pub fn new() -> Self {
        Self::with_limits(MAX_ENTRIES, MAX_BYTES)
    }

    fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                cache: LruCache::new(max_entries, max_bytes),
                inflight: HashSet::new(),
                failed: HashMap::new(),
                next_waker_id: 1,
                wakers: Vec::new(),
            }),
            sem: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            version: AtomicU64::new(0),
        }
    }

    /// Non-blocking O(1) lookup by normalized emote URL.
    pub fn get(&self, url: &str) -> Option<DmEmoteImage> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.cache.get(url).cloned()
    }

    /// Monotonic counter incremented whenever a new emote lands in the cache.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Registers a wakeup callback invoked after any new emote finishes
    /// decoding. Callers must call [`Self::unregister_waker`] on teardown.
    pub fn register_waker(&self, cb: Waker) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let id = inner.next_waker_id;
        inner.next_waker_id += 1;
        inner.wakers.push((id, cb));
        id
    }

    pub fn unregister_waker(&self, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.wakers.retain(|(wid, _)| *wid != id);
    }

    /// Schedule asynchronous fetch + first-frame decode for unseen emote URLs.
    pub fn prefetch(self: &Arc<Self>, client: &Client, urls: impl IntoIterator<Item = String>) {
        let now = Instant::now();
        let to_fetch: Vec<String> = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner
                .failed
                .retain(|_, t| now.duration_since(*t) < FAIL_TTL);
            let mut out = Vec::new();
            for url in urls {
                if url.is_empty()
                    || inner.inflight.contains(&url)
                    || inner.failed.contains_key(&url)
                    || inner.cache.get(&url).is_some()
                {
                    continue;
                }
                inner.inflight.insert(url.clone());
                out.push(url);
            }
            out
        };
        for key_url in to_fetch {
            let bank = Arc::clone(self);
            let client = client.clone();
            let sem = Arc::clone(&self.sem);
            let fetch_url = bili_api::image_url_width(&key_url, 0);
            runtime::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    bank.mark_failed(&key_url);
                    return;
                };
                let fetched = client.fetch_image(&fetch_url).await;
                let Ok(bytes) = fetched else {
                    bank.mark_failed(&key_url);
                    return;
                };
                let decoded =
                    runtime::spawn_blocking(move || decode_first_frame_bgra(bytes, MAX_EMOTE_SIDE))
                        .await;
                match decoded {
                    Ok(Ok(img)) => bank.insert_and_notify(key_url, img),
                    _ => bank.mark_failed(&key_url),
                }
            });
        }
    }

    fn mark_failed(&self, url: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.inflight.remove(url);
        inner.failed.insert(url.to_owned(), Instant::now());
        if tracing::enabled!(tracing::Level::DEBUG) {
            tracing::debug!(host = url_host(url), "dm emote fetch failed");
        }
    }

    fn insert_and_notify(&self, url: String, img: DmEmoteImage) {
        let bytes = img.byte_len();
        let (w, h) = (img.width, img.height);
        let wakers: Vec<Waker> = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.inflight.remove(&url);
            inner.failed.remove(&url);
            inner.cache.insert(url.clone(), img, bytes);
            inner.wakers.iter().map(|(_, cb)| Arc::clone(cb)).collect()
        };
        if tracing::enabled!(tracing::Level::DEBUG) {
            tracing::debug!(host = url_host(&url), w, h, bytes, "dm emote cached");
        }
        self.version.fetch_add(1, Ordering::AcqRel);
        for cb in wakers {
            cb();
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_for_test(&self, url: impl Into<String>, img: DmEmoteImage) {
        self.insert_and_notify(url.into(), img);
    }
}

fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn solid_img(w: u32, h: u32, b: u8) -> DmEmoteImage {
        let bgra = [b, 0, 255, 255].repeat((w * h) as usize);
        DmEmoteImage {
            bgra: Arc::from(bgra),
            width: w,
            height: h,
        }
    }

    #[test]
    fn dm_emote_bank_lru_evicts_and_notifies_wakers() {
        // Each 4x4 image is 64 bytes; cap at 2 entries / 128 bytes.
        let bank = DmEmoteBank::with_limits(2, 128);
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let wid = bank.register_waker(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));

        assert_eq!(bank.version(), 0);
        bank.insert_for_test("https://i0.hdslb.com/a.png", solid_img(4, 4, 1));
        bank.insert_for_test("https://i0.hdslb.com/b.png", solid_img(4, 4, 2));
        assert_eq!(bank.version(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Touch `a` so `b` becomes LRU.
        assert!(bank.get("https://i0.hdslb.com/a.png").is_some());
        bank.insert_for_test("https://i0.hdslb.com/c.png", solid_img(4, 4, 3));
        assert!(
            bank.get("https://i0.hdslb.com/b.png").is_none(),
            "b evicted"
        );
        assert!(bank.get("https://i0.hdslb.com/a.png").is_some(), "a kept");
        assert!(bank.get("https://i0.hdslb.com/c.png").is_some(), "c kept");

        bank.unregister_waker(wid);
        bank.insert_for_test("https://i0.hdslb.com/d.png", solid_img(4, 4, 4));
        assert_eq!(calls.load(Ordering::SeqCst), 3, "unregistered waker silent");
        assert_eq!(
            url_host("https://i0.hdslb.com/bfs/emote/x.png?a=1"),
            "i0.hdslb.com"
        );
    }
}
