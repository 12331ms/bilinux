//! Cover texture cache and fetch scheduler for grids and lists.
//!
//! Pure parts ([`LruCache`], [`FetchScheduler`]) are unit-tested without a main
//! loop; [`CoverCache`] glues them to the network stack and GTK.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use gtk4::gdk;
use gtk4::glib;

use bili_api::Client;

use crate::feed_model::cover_size;
use crate::gif_decode::{
    DecodedImage, EMOTE_ANIM_MAX_BYTES, THUMB_GIF_MAX_BYTES, decode_gif_or_static,
};
use crate::runtime;
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::feed_card::FeedCard;

/// Decoded RGBA texture byte budget (384 MiB) for the cover LRU.
const COVER_CACHE_MAX_BYTES: usize = 384 * 1024 * 1024;
/// Upper bound on cached texture entries (prevents unbounded metadata growth
/// from tiny avatars/emotes while keeping long-grid back-scroll hits high).
const COVER_CACHE_MAX_ENTRIES: usize = 2000;
/// Concurrent cover downloads.
const MAX_CONCURRENT_FETCH: usize = 12;
/// Decoded RGBA byte budget (64 MiB) for the isolated animated GIF LRU.
const GIF_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound on cached animated GIF entries.
const GIF_CACHE_MAX_ENTRIES: usize = 64;
/// Concurrent animated GIF downloads (kept lower than static covers because
/// full `.gif` payloads are larger and decode across multiple frames).
const MAX_CONCURRENT_GIF_FETCH: usize = 3;
/// Decoded RGBA byte budget (48 MiB) for the isolated animated emote LRU.
const EMOTE_ANIM_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
/// Upper bound on cached animated emote entries.
const EMOTE_ANIM_CACHE_MAX_ENTRIES: usize = 256;
/// Concurrent animated emote downloads.
const MAX_CONCURRENT_EMOTE_ANIM_FETCH: usize = 4;

#[derive(Clone, Copy)]
enum AnimLane {
    /// Comment/dynamic/detail GIF pictures (`gif` lane, 64 MiB / 64 entries / 32 MiB per item).
    Picture,
    /// Animated GIF/WebP emotes and whisper stickers (`emote_anim` lane, 48 MiB / 256 entries / 8 MiB per item).
    Emote,
}

impl AnimLane {
    fn max_decode_bytes(self) -> usize {
        match self {
            Self::Picture => THUMB_GIF_MAX_BYTES,
            Self::Emote => EMOTE_ANIM_MAX_BYTES,
        }
    }

    fn log_prefix(self) -> &'static str {
        match self {
            Self::Picture => "gif",
            Self::Emote => "emote anim",
        }
    }
}

struct Node<K, V> {
    key: K,
    value: V,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Bounded most-recently-used-first map with O(1) lookup, update, and eviction.
///
/// Enforces both an entry cap (`max_entries`) and a decoded byte budget
/// (`max_bytes`). `get` refreshes recency; `insert` evicts the least recently
/// used entries until both constraints are satisfied.
pub struct LruCache<K: Clone + Eq + std::hash::Hash, V> {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<usize>,
    index: HashMap<K, usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl<K: Clone + Eq + std::hash::Hash, V> LruCache<K, V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
            total_bytes: 0,
            nodes: Vec::new(),
            free: Vec::new(),
            index: HashMap::new(),
            head: None,
            tail: None,
        }
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Look up and mark as most recently used.
    pub fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Eq + std::hash::Hash + ?Sized,
    {
        let &idx = self.index.get(key)?;
        self.move_to_tail(idx);
        self.nodes[idx].as_ref().map(|n| &n.value)
    }

    /// Insert (or replace) a value with its estimated byte cost; returns every
    /// entry evicted to stay within `max_entries` and `max_bytes`.
    ///
    /// A single entry larger than `max_bytes` is not stored (avoiding wiping
    /// the entire cache); if `key` already existed, the stale entry is removed.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) -> Vec<(K, V)> {
        let bytes = bytes.max(1);
        if bytes > self.max_bytes {
            if let Some(&idx) = self.index.get(&key) {
                self.remove_node(idx);
            }
            return Vec::new();
        }

        if let Some(&idx) = self.index.get(&key) {
            let node = self.nodes[idx].as_mut().expect("live LRU node");
            let old_bytes = node.bytes;
            node.value = value;
            node.bytes = bytes;
            self.total_bytes = self
                .total_bytes
                .saturating_sub(old_bytes)
                .saturating_add(bytes);
            self.move_to_tail(idx);
        } else {
            let idx = self.alloc_node(Node {
                key: key.clone(),
                value,
                bytes,
                prev: None,
                next: None,
            });
            self.index.insert(key, idx);
            self.attach_tail(idx);
            self.total_bytes = self.total_bytes.saturating_add(bytes);
        }

        let mut evicted = Vec::new();
        while self.index.len() > self.max_entries || self.total_bytes > self.max_bytes {
            let Some(victim) = self.head else {
                break;
            };
            evicted.push(self.remove_node(victim));
        }
        evicted
    }

    fn alloc_node(&mut self, node: Node<K, V>) -> usize {
        if let Some(idx) = self.free.pop() {
            self.nodes[idx] = Some(node);
            idx
        } else {
            let idx = self.nodes.len();
            self.nodes.push(Some(node));
            idx
        }
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = {
            let node = self.nodes[idx].as_mut().expect("live LRU node");
            (node.prev.take(), node.next.take())
        };
        match prev {
            Some(p) => self.nodes[p].as_mut().expect("prev LRU node").next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].as_mut().expect("next LRU node").prev = prev,
            None => self.tail = prev,
        }
    }

    fn attach_tail(&mut self, idx: usize) {
        let old_tail = self.tail;
        {
            let node = self.nodes[idx].as_mut().expect("live LRU node");
            node.prev = old_tail;
            node.next = None;
        }
        match old_tail {
            Some(t) => self.nodes[t].as_mut().expect("tail LRU node").next = Some(idx),
            None => self.head = Some(idx),
        }
        self.tail = Some(idx);
    }

    fn move_to_tail(&mut self, idx: usize) {
        if self.tail == Some(idx) {
            return;
        }
        self.detach(idx);
        self.attach_tail(idx);
    }

    fn remove_node(&mut self, idx: usize) -> (K, V) {
        self.detach(idx);
        let node = self.nodes[idx].take().expect("live LRU node");
        self.free.push(idx);
        self.index.remove(&node.key);
        self.total_bytes = self.total_bytes.saturating_sub(node.bytes);
        (node.key, node.value)
    }
}

/// Outcome of registering a URL with [`FetchScheduler::enqueue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// Already downloading; the new waiter shares the in-flight request.
    AlreadyInFlight,
    /// Already queued; moved to the newest (LIFO top) position.
    Promoted,
    /// Newly pushed to the newest (LIFO top) position.
    Queued,
}

struct InFlight<H> {
    id: u64,
    handle: H,
}

/// Main-thread LIFO fetch scheduler with bounded concurrency, liveness
/// pruning, and generation-guarded (`fetch_id`) completion.
pub struct FetchScheduler<H> {
    max_concurrent: usize,
    next_id: u64,
    in_flight: HashMap<String, InFlight<H>>,
    queue: VecDeque<String>,
    queued: HashSet<String>,
}

impl<H> FetchScheduler<H> {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            next_id: 1,
            in_flight: HashMap::new(),
            queue: VecDeque::new(),
            queued: HashSet::new(),
        }
    }

    #[cfg(test)]
    pub fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    #[cfg(test)]
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }

    /// Merge with an in-flight download, promote an already-queued URL to the
    /// LIFO top, or push a new URL.
    pub fn enqueue(&mut self, url: &str) -> EnqueueOutcome {
        if self.in_flight.contains_key(url) {
            return EnqueueOutcome::AlreadyInFlight;
        }
        if self.queued.contains(url) {
            if let Some(pos) = self.queue.iter().position(|k| k == url)
                && let Some(item) = self.queue.remove(pos)
            {
                self.queue.push_back(item);
            }
            return EnqueueOutcome::Promoted;
        }
        let owned = url.to_owned();
        self.queued.insert(owned.clone());
        self.queue.push_back(owned);
        EnqueueOutcome::Queued
    }

    /// Remove every in-flight entry whose waiters are no longer alive so the
    /// caller can abort its download handle and immediately free the slot.
    pub fn reap_dead_in_flight(
        &mut self,
        mut is_alive: impl FnMut(&str) -> bool,
    ) -> Vec<(String, u64, H)> {
        let dead_keys: Vec<String> = self
            .in_flight
            .keys()
            .filter(|url| !is_alive(url.as_str()))
            .cloned()
            .collect();
        let mut reaped = Vec::with_capacity(dead_keys.len());
        for url in dead_keys {
            if let Some(entry) = self.in_flight.remove(&url) {
                reaped.push((url, entry.id, entry.handle));
            }
        }
        reaped
    }

    /// Pop the newest (LIFO) still-alive URL if a concurrency slot is open.
    /// Dead queued entries encountered along the way are returned in the
    /// second tuple element so the caller can drop their waiters.
    pub fn pop_next_live(
        &mut self,
        mut is_alive: impl FnMut(&str) -> bool,
    ) -> (Option<(String, u64)>, Vec<String>) {
        if self.in_flight.len() >= self.max_concurrent {
            return (None, Vec::new());
        }
        let mut discarded = Vec::new();
        while let Some(url) = self.queue.pop_back() {
            self.queued.remove(&url);
            if is_alive(&url) {
                let id = self.next_id;
                self.next_id += 1;
                return (Some((url, id)), discarded);
            }
            discarded.push(url);
        }
        (None, discarded)
    }

    /// Record the spawned handle for a URL returned by [`Self::pop_next_live`].
    pub fn mark_in_flight(&mut self, url: String, id: u64, handle: H) {
        self.in_flight.insert(url, InFlight { id, handle });
    }

    /// Whether `(url, id)` is still the active in-flight generation.
    pub fn is_current(&self, url: &str, id: u64) -> bool {
        self.in_flight.get(url).is_some_and(|entry| entry.id == id)
    }

    /// Complete `(url, id)`. Returns `false` if it was already aborted or
    /// superseded by a newer generation for the same URL.
    pub fn finish(&mut self, url: &str, id: u64) -> bool {
        if self.is_current(url, id) {
            self.in_flight.remove(url);
            true
        } else {
            false
        }
    }
}

/// One-shot or guarded main-thread texture consumer.
type OnceCallback = Box<dyn Fn(Option<&gdk::Texture>)>;
/// Guarded main-thread animated image consumer.
type AnimatedCallback = Box<dyn Fn(Option<DecodedImage>)>;
/// Main-thread predicate checking whether a waiter still wants its URL.
type AliveCheck = Box<dyn Fn() -> bool>;

/// One registered consumer of an in-flight or queued animated GIF download.
struct GifWaiter {
    alive: AliveCheck,
    cb: AnimatedCallback,
}

fn has_live_gif_waiter(waiters: &HashMap<String, Vec<GifWaiter>>, url: &str) -> bool {
    waiters
        .get(url)
        .is_some_and(|list| list.iter().any(|w| (w.alive)()))
}

/// One registered consumer of an in-flight or queued download.
enum Waiter {
    /// Recycled feed card; a late result must match the card's current
    /// `request_url` (the card may have been rebound).
    Card(glib::SendWeakRef<FeedCard>),
    /// Recycled widget or picture with an explicit liveness predicate so stale
    /// queued/in-flight fetches can be discarded or aborted before completion.
    Guarded { alive: AliveCheck, cb: OnceCallback },
    /// One-shot main-thread consumer (player-page / rail / account avatar);
    /// the guard URL is fixed for the lifetime of the request.
    Once(String, OnceCallback),
}

impl Waiter {
    fn is_alive(&self, url: &str) -> bool {
        match self {
            Self::Card(weak) => weak.upgrade().is_some_and(|card| card.wants_cover(url)),
            Self::Guarded { alive, .. } => alive(),
            Self::Once(guard, _) => guard == url,
        }
    }
}

fn has_live_waiter(waiters: &HashMap<String, Vec<Waiter>>, url: &str) -> bool {
    waiters
        .get(url)
        .is_some_and(|list| list.iter().any(|w| w.is_alive(url)))
}

fn texture_bytes(texture: &gdk::Texture) -> usize {
    use gtk4::prelude::TextureExt;
    let w = usize::try_from(texture.width()).unwrap_or(0).max(1);
    let h = usize::try_from(texture.height()).unwrap_or(0).max(1);
    w.saturating_mul(h).saturating_mul(4)
}

/// Cover texture store + LIFO cancellable fetch scheduler.
///
/// Main thread only (widget access); downloads run on tokio up to
/// `MAX_CONCURRENT_FETCH`, decode runs on the blocking pool (`gdk::Texture` is
/// immutable and `Send + Sync`; see the threading spec exception).
///
/// Animated pictures live in [`GifCacheInner`] (`gif`), and animated emotes /
/// stickers live in a separate `emote_anim` lane, so neither can evict static
/// covers or each other.
pub struct CoverCache {
    client: Client,
    inner: RefCell<CacheInner>,
    gif: RefCell<GifCacheInner>,
    emote_anim: RefCell<GifCacheInner>,
}

struct CacheInner {
    lru: LruCache<String, gdk::Texture>,
    scheduler: FetchScheduler<tokio::task::AbortHandle>,
    waiters: HashMap<String, Vec<Waiter>>,
}

struct GifCacheInner {
    lru: LruCache<String, DecodedImage>,
    scheduler: FetchScheduler<tokio::task::AbortHandle>,
    waiters: HashMap<String, Vec<GifWaiter>>,
}

impl CoverCache {
    pub fn new(client: Client) -> Rc<Self> {
        Rc::new(Self {
            client,
            inner: RefCell::new(CacheInner {
                lru: LruCache::new(COVER_CACHE_MAX_ENTRIES, COVER_CACHE_MAX_BYTES),
                scheduler: FetchScheduler::new(MAX_CONCURRENT_FETCH),
                waiters: HashMap::new(),
            }),
            gif: RefCell::new(GifCacheInner {
                lru: LruCache::new(GIF_CACHE_MAX_ENTRIES, GIF_CACHE_MAX_BYTES),
                scheduler: FetchScheduler::new(MAX_CONCURRENT_GIF_FETCH),
                waiters: HashMap::new(),
            }),
            emote_anim: RefCell::new(GifCacheInner {
                lru: LruCache::new(EMOTE_ANIM_CACHE_MAX_ENTRIES, EMOTE_ANIM_CACHE_MAX_BYTES),
                scheduler: FetchScheduler::new(MAX_CONCURRENT_EMOTE_ANIM_FETCH),
                waiters: HashMap::new(),
            }),
        })
    }

    /// Refresh recency when a feed item reuses its still-live texture.
    pub fn touch(&self, url: &str) {
        let _ = self.inner.borrow_mut().lru.get(url);
    }

    fn anim_lane(&self, lane: AnimLane) -> &RefCell<GifCacheInner> {
        match lane {
            AnimLane::Picture => &self.gif,
            AnimLane::Emote => &self.emote_anim,
        }
    }

    /// Serve a card's cover request: LRU hit (synchronously),
    /// merge with an in-flight download, or enqueue in the LIFO scheduler.
    pub fn request(self: &Rc<Self>, url: &str, card: &FeedCard) {
        {
            let mut inner = self.inner.borrow_mut();
            if let Some(texture) = inner.lru.get(url).cloned() {
                drop(inner);
                card.set_cover(&texture);
                return;
            }
            let weak = glib::WeakRef::new();
            weak.set(Some(card));
            inner
                .waiters
                .entry(url.to_owned())
                .or_default()
                .push(Waiter::Card(weak.into()));
            inner.scheduler.enqueue(url);
        }
        self.pump();
    }

    /// Serve a guarded texture request for recycled widgets: LRU hit calls `cb`
    /// immediately; otherwise the scheduler checks `is_alive` before starting
    /// HTTP, while reaping stale in-flight fetches, before decoding, and before
    /// invoking `cb`.
    pub fn request_while(
        self: &Rc<Self>,
        url: &str,
        is_alive: impl Fn() -> bool + 'static,
        cb: impl Fn(Option<&gdk::Texture>) + 'static,
    ) {
        {
            let mut inner = self.inner.borrow_mut();
            if let Some(texture) = inner.lru.get(url).cloned() {
                drop(inner);
                cb(Some(&texture));
                return;
            }
            inner
                .waiters
                .entry(url.to_owned())
                .or_default()
                .push(Waiter::Guarded {
                    alive: Box::new(is_alive),
                    cb: Box::new(cb),
                });
            inner.scheduler.enqueue(url);
        }
        self.pump();
    }

    /// Serve a one-shot texture request (player-page / rail / account avatar):
    /// LRU hit calls `cb` immediately; otherwise `cb` runs when the shared
    /// download settles, with `None` on failure so the caller can keep its
    /// fallback.
    pub fn request_once(self: &Rc<Self>, url: &str, cb: impl Fn(Option<&gdk::Texture>) + 'static) {
        {
            let mut inner = self.inner.borrow_mut();
            if let Some(texture) = inner.lru.get(url).cloned() {
                drop(inner);
                cb(Some(&texture));
                return;
            }
            inner
                .waiters
                .entry(url.to_owned())
                .or_default()
                .push(Waiter::Once(url.to_owned(), Box::new(cb)));
            inner.scheduler.enqueue(url);
        }
        self.pump();
    }

    /// Request `base` (no size suffix) for `cover` at its drawn logical
    /// width, for cards that are not `FeedCard`s (search live / article
    /// cards, the search UP card's video blocks).
    pub fn request_picture(
        self: &Rc<Self>,
        cover: &CoverPicture,
        slot: &Rc<RefCell<Option<String>>>,
        base: &str,
        logical: i32,
    ) {
        if base.is_empty() || logical <= 0 {
            return;
        }
        let (w, h) = cover_size(logical.min(1280), widget_scale(cover));
        self.request_cover_url(cover, slot, bili_api::cover_url(base, w, h));
    }

    /// Request `base` (no size suffix) as a 3:4 portrait PGC poster.
    pub fn request_poster(
        self: &Rc<Self>,
        cover: &CoverPicture,
        slot: &Rc<RefCell<Option<String>>>,
        base: &str,
        logical: i32,
    ) {
        if base.is_empty() || logical <= 0 {
            return;
        }
        let (w, h) = crate::feed_model::poster_size(logical.min(1280), widget_scale(cover));
        self.request_cover_url(cover, slot, bili_api::cover_url(base, w, h));
    }

    /// Load the original banner once, independently of window width.
    pub fn request_original_image(
        self: &Rc<Self>,
        cover: &CoverPicture,
        slot: &Rc<RefCell<Option<String>>>,
        base: &str,
    ) {
        self.request_cover_url(cover, slot, bili_api::image_url_width(base, 0));
    }

    /// Request `base` (no size suffix) for `cover` without a fade-in.
    /// Used inside OSD popovers where animations are prohibited. Calls
    /// `on_fail` once if loading fails while `slot` still matches the URL.
    pub fn request_picture_no_fade(
        self: &Rc<Self>,
        cover: &CoverPicture,
        slot: &Rc<RefCell<Option<String>>>,
        base: &str,
        logical: i32,
        on_fail: impl FnOnce() + 'static,
    ) {
        if base.is_empty() || logical <= 0 {
            on_fail();
            return;
        }
        let (w, h) = cover_size(logical.min(1280), widget_scale(cover));
        let url = bili_api::cover_url(base, w, h);
        self.request_cover_url_inner(cover, slot, url, false, Some(Box::new(on_fail)));
    }

    fn request_cover_url(
        self: &Rc<Self>,
        cover: &CoverPicture,
        slot: &Rc<RefCell<Option<String>>>,
        url: String,
    ) {
        self.request_cover_url_inner(cover, slot, url, true, None);
    }

    fn request_cover_url_inner(
        self: &Rc<Self>,
        cover: &CoverPicture,
        slot: &Rc<RefCell<Option<String>>>,
        url: String,
        allow_fade: bool,
        on_fail: Option<Box<dyn FnOnce()>>,
    ) {
        use gtk4::prelude::*;
        if slot.borrow().as_deref() == Some(url.as_str()) {
            return;
        }
        *slot.borrow_mut() = Some(url.clone());
        let alive_cover = cover.downgrade();
        let alive_slot = Rc::downgrade(slot);
        let alive_expect = url.clone();
        let is_alive = move || {
            alive_cover.upgrade().is_some()
                && alive_slot
                    .upgrade()
                    .is_some_and(|s| s.borrow().as_deref() == Some(alive_expect.as_str()))
        };
        let weak = cover.downgrade();
        let slot_weak = Rc::downgrade(slot);
        let expect = url.clone();
        let fail_cb = RefCell::new(on_fail);
        self.request_while(&url, is_alive, move |texture| {
            let (Some(cover), Some(slot)) = (weak.upgrade(), slot_weak.upgrade()) else {
                return;
            };
            if slot.borrow().as_deref() != Some(expect.as_str()) {
                return;
            }
            if let Some(texture) = texture {
                if allow_fade {
                    cover.set_texture(Some(texture));
                } else {
                    cover.set_texture_immediate(texture);
                }
            } else if let Some(cb) = fail_cb.borrow_mut().take() {
                cb();
            }
        });
    }

    /// Reap dead in-flight fetches and fill open concurrency slots in LIFO
    /// order. Must only be called when `self.inner` is not borrowed.
    fn pump(self: &Rc<Self>) {
        let mut to_watch = Vec::new();
        {
            let mut inner = self.inner.borrow_mut();
            let CacheInner {
                scheduler, waiters, ..
            } = &mut *inner;

            let reaped = scheduler.reap_dead_in_flight(|url| has_live_waiter(waiters, url));
            for (dead_url, _id, abort) in reaped {
                abort.abort();
                waiters.remove(&dead_url);
                tracing::trace!(host = url_host(&dead_url), "cover fetch aborted");
            }

            loop {
                let (next, discarded) =
                    scheduler.pop_next_live(|url| has_live_waiter(waiters, url));
                for dead_url in discarded {
                    waiters.remove(&dead_url);
                }
                let Some((url, fetch_id)) = next else {
                    break;
                };
                let client = self.client.clone();
                let fetch_url = url.clone();
                let join = runtime::spawn(async move { client.fetch_image(&fetch_url).await });
                let abort = join.abort_handle();
                scheduler.mark_in_flight(url.clone(), fetch_id, abort);
                to_watch.push((url, fetch_id, join));
            }
        }

        for (done_url, fetch_id, join) in to_watch {
            let this = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let bytes = join.await;
                let Some(this) = this.upgrade() else {
                    return;
                };
                if !this.should_decode(fetch_id, &done_url) {
                    return;
                }
                let texture = decode_cover(bytes).await;
                this.complete(fetch_id, &done_url, texture);
            });
        }
    }

    /// Re-check generation and waiter liveness after HTTP completes so dead
    /// downloads skip `gdk::Texture::from_bytes` decoding and free their slot.
    fn should_decode(self: &Rc<Self>, fetch_id: u64, url: &str) -> bool {
        let stale_and_freed = {
            let mut inner = self.inner.borrow_mut();
            if !inner.scheduler.is_current(url, fetch_id) {
                return false;
            }
            if has_live_waiter(&inner.waiters, url) {
                return true;
            }
            inner.scheduler.finish(url, fetch_id);
            inner.waiters.remove(url);
            true
        };
        if stale_and_freed {
            tracing::trace!(host = url_host(url), "cover decode skipped");
            self.pump();
        }
        false
    }

    fn complete(self: &Rc<Self>, fetch_id: u64, url: &str, texture: Result<gdk::Texture, String>) {
        let waiters = {
            let mut inner = self.inner.borrow_mut();
            if !inner.scheduler.finish(url, fetch_id) {
                return;
            }
            let Some(waiters) = inner.waiters.remove(url) else {
                drop(inner);
                self.pump();
                return;
            };
            if let Ok(ref texture) = texture {
                let bytes = texture_bytes(texture);
                let evicted = inner.lru.insert(url.to_owned(), texture.clone(), bytes);
                let len = inner.lru.len();
                let total_bytes = inner.lru.total_bytes();
                for (evicted_url, _) in evicted {
                    tracing::debug!(
                        host = url_host(&evicted_url),
                        len,
                        bytes = total_bytes,
                        "cover cache evict"
                    );
                }
            }
            waiters
        };

        self.pump();

        match texture {
            Ok(texture) => {
                for waiter in waiters {
                    match waiter {
                        // A recycled card bound to another item must not
                        // receive this texture.
                        Waiter::Card(weak) => {
                            if let Some(card) = weak.upgrade()
                                && card.wants_cover(url)
                            {
                                card.set_cover(&texture);
                            }
                        }
                        Waiter::Guarded { alive, cb } => {
                            if alive() {
                                cb(Some(&texture));
                            }
                        }
                        Waiter::Once(guard, f) => {
                            if guard == url {
                                f(Some(&texture));
                            }
                        }
                    }
                }
            }
            Err(error) => {
                // Placeholder (card background) stays; not worth a toast.
                tracing::debug!(%error, host = url_host(url), "cover fetch failed");
                for waiter in waiters {
                    match waiter {
                        Waiter::Card(_) => {}
                        Waiter::Guarded { alive, cb } => {
                            if alive() {
                                cb(None);
                            }
                        }
                        Waiter::Once(guard, f) => {
                            if guard == url {
                                f(None);
                            }
                        }
                    }
                }
            }
        }
    }
    /// Serve a guarded animated GIF picture request using the isolated `gif`
    /// LRU and scheduler: LRU hit calls `cb` synchronously (after dropping the
    /// borrow); otherwise `is_alive` gates download, decode, and delivery.
    pub fn request_animated_while(
        self: &Rc<Self>,
        url: &str,
        is_alive: impl Fn() -> bool + 'static,
        cb: impl Fn(Option<DecodedImage>) + 'static,
    ) {
        self.request_anim_in(AnimLane::Picture, url, is_alive, cb);
    }

    /// Serve a guarded animated GIF/WebP emote or whisper sticker request
    /// using the isolated `emote_anim` LRU and scheduler (48 MiB / 256 entries
    /// / 8 MiB per item / 4 concurrent).
    pub fn request_animated_emote_while(
        self: &Rc<Self>,
        url: &str,
        is_alive: impl Fn() -> bool + 'static,
        cb: impl Fn(Option<DecodedImage>) + 'static,
    ) {
        self.request_anim_in(AnimLane::Emote, url, is_alive, cb);
    }

    fn request_anim_in(
        self: &Rc<Self>,
        lane: AnimLane,
        url: &str,
        is_alive: impl Fn() -> bool + 'static,
        cb: impl Fn(Option<DecodedImage>) + 'static,
    ) {
        {
            let mut anim = self.anim_lane(lane).borrow_mut();
            if let Some(image) = anim.lru.get(url).cloned() {
                drop(anim);
                cb(Some(image));
                return;
            }
            anim.waiters
                .entry(url.to_owned())
                .or_default()
                .push(GifWaiter {
                    alive: Box::new(is_alive),
                    cb: Box::new(cb),
                });
            anim.scheduler.enqueue(url);
        }
        self.pump_anim(lane);
    }

    #[cfg(test)]
    pub(crate) fn insert_test_texture(&self, url: &str, texture: gdk::Texture) {
        let bytes = texture_bytes(&texture);
        self.inner
            .borrow_mut()
            .lru
            .insert(url.to_owned(), texture, bytes);
    }

    #[cfg(test)]
    pub(crate) fn insert_test_gif(&self, url: &str, image: DecodedImage) {
        let bytes = image.estimated_bytes();
        self.gif
            .borrow_mut()
            .lru
            .insert(url.to_owned(), image, bytes);
    }

    #[cfg(test)]
    pub(crate) fn insert_test_emote_anim(&self, url: &str, image: DecodedImage) {
        let bytes = image.estimated_bytes();
        self.emote_anim
            .borrow_mut()
            .lru
            .insert(url.to_owned(), image, bytes);
    }

    /// Reap dead in-flight animated fetches and fill open concurrency slots in
    /// LIFO order. Must only be called when the target lane is not borrowed.
    fn pump_anim(self: &Rc<Self>, lane: AnimLane) {
        let prefix = lane.log_prefix();
        let mut to_watch = Vec::new();
        {
            let mut anim = self.anim_lane(lane).borrow_mut();
            let GifCacheInner {
                scheduler, waiters, ..
            } = &mut *anim;

            let reaped = scheduler.reap_dead_in_flight(|url| has_live_gif_waiter(waiters, url));
            for (dead_url, _id, abort) in reaped {
                abort.abort();
                waiters.remove(&dead_url);
                tracing::trace!(
                    lane = prefix,
                    host = url_host(&dead_url),
                    "anim fetch aborted"
                );
            }

            loop {
                let (next, discarded) =
                    scheduler.pop_next_live(|url| has_live_gif_waiter(waiters, url));
                for dead_url in discarded {
                    waiters.remove(&dead_url);
                }
                let Some((url, fetch_id)) = next else {
                    break;
                };
                let client = self.client.clone();
                let fetch_url = url.clone();
                let join = runtime::spawn(async move { client.fetch_image(&fetch_url).await });
                let abort = join.abort_handle();
                scheduler.mark_in_flight(url.clone(), fetch_id, abort);
                to_watch.push((url, fetch_id, join));
            }
        }

        let max_bytes = lane.max_decode_bytes();
        for (done_url, fetch_id, join) in to_watch {
            let this = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let bytes = join.await;
                let Some(this) = this.upgrade() else {
                    return;
                };
                if !this.should_decode_anim(lane, fetch_id, &done_url) {
                    return;
                }
                let image = decode_gif_cover(bytes, max_bytes).await;
                this.complete_anim(lane, fetch_id, &done_url, image);
            });
        }
    }

    fn should_decode_anim(self: &Rc<Self>, lane: AnimLane, fetch_id: u64, url: &str) -> bool {
        let stale_and_freed = {
            let mut anim = self.anim_lane(lane).borrow_mut();
            if !anim.scheduler.is_current(url, fetch_id) {
                return false;
            }
            if has_live_gif_waiter(&anim.waiters, url) {
                return true;
            }
            anim.scheduler.finish(url, fetch_id);
            anim.waiters.remove(url);
            true
        };
        if stale_and_freed {
            tracing::trace!(
                lane = lane.log_prefix(),
                host = url_host(url),
                "anim decode skipped"
            );
            self.pump_anim(lane);
        }
        false
    }

    fn complete_anim(
        self: &Rc<Self>,
        lane: AnimLane,
        fetch_id: u64,
        url: &str,
        image: Result<DecodedImage, String>,
    ) {
        let prefix = lane.log_prefix();
        let waiters = {
            let mut anim = self.anim_lane(lane).borrow_mut();
            if !anim.scheduler.finish(url, fetch_id) {
                return;
            }
            let Some(waiters) = anim.waiters.remove(url) else {
                drop(anim);
                self.pump_anim(lane);
                return;
            };
            if let Ok(ref image) = image {
                let bytes = image.estimated_bytes();
                let frames = image.frame_count();
                let evicted = anim.lru.insert(url.to_owned(), image.clone(), bytes);
                let len = anim.lru.len();
                let total_bytes = anim.lru.total_bytes();
                tracing::debug!(
                    lane = prefix,
                    host = url_host(url),
                    frames,
                    bytes,
                    "anim cached"
                );
                for (evicted_url, _) in evicted {
                    tracing::debug!(
                        lane = prefix,
                        host = url_host(&evicted_url),
                        len,
                        bytes = total_bytes,
                        "anim cache evict"
                    );
                }
            }
            waiters
        };

        self.pump_anim(lane);

        match image {
            Ok(image) => {
                for waiter in waiters {
                    if (waiter.alive)() {
                        (waiter.cb)(Some(image.clone()));
                    }
                }
            }
            Err(error) => {
                tracing::debug!(
                    lane = prefix,
                    %error,
                    host = url_host(url),
                    "anim fetch failed"
                );
                for waiter in waiters {
                    if (waiter.alive)() {
                        (waiter.cb)(None);
                    }
                }
            }
        }
    }
}

/// Empty body (304 / empty 2xx) counts as a failure: it must not reach the
/// decoder or the cache. Also used by the image viewer, whose textures stay
/// out of the LRU.
pub(crate) async fn decode_cover(
    bytes: Result<Result<Vec<u8>, bili_api::Error>, tokio::task::JoinError>,
) -> Result<gdk::Texture, String> {
    let bytes = match bytes {
        Ok(Ok(bytes)) if !bytes.is_empty() => bytes,
        Ok(Ok(_)) => return Err("empty cover body".to_owned()),
        Ok(Err(e)) => return Err(e.to_string()),
        Err(e) => return Err(format!("fetch join: {e}")),
    };
    match runtime::spawn_blocking(move || crate::gif_decode::decode_static_texture(bytes)).await {
        Ok(result) => result,
        Err(e) => Err(format!("decode join: {e}")),
    }
}

/// Decode a fetched `.gif` payload on the blocking pool within `max_bytes`.
/// Used both by [`CoverCache`] thumbnails and [`ImageViewer`].
pub(crate) async fn decode_gif_cover(
    bytes: Result<Result<Vec<u8>, bili_api::Error>, tokio::task::JoinError>,
    max_bytes: usize,
) -> Result<DecodedImage, String> {
    let bytes = match bytes {
        Ok(Ok(bytes)) if !bytes.is_empty() => bytes,
        Ok(Ok(_)) => return Err("empty gif body".to_owned()),
        Ok(Err(e)) => return Err(e.to_string()),
        Err(e) => return Err(format!("fetch join: {e}")),
    };
    match runtime::spawn_blocking(move || decode_gif_or_static(bytes, max_bytes)).await {
        Ok(result) => result,
        Err(e) => Err(format!("decode join: {e}")),
    }
}

/// Small avatars share a single CDN and LRU key up to 48 logical pixels at 2x.
pub(crate) fn avatar_url(base: &str) -> String {
    bili_api::cover_url(base, 96, 96)
}

/// AdwAvatar special-cases a bare texture into a logical-size trilinear
/// TextureScaleNode. A static paintable keeps the source pixels and lets
/// GTK apply the final surface scale in one step, inside the avatar clip.
pub(crate) fn set_avatar_image(avatar: &libadwaita::Avatar, texture: &gdk::Texture) {
    use gtk4::prelude::*;
    let snapshot = gtk4::Snapshot::new();
    snapshot.append_texture(
        texture,
        &gtk4::graphene::Rect::new(0.0, 0.0, texture.width() as f32, texture.height() as f32),
    );
    let image = snapshot.to_paintable(None);
    avatar.set_custom_image(image.as_ref());
}

pub(crate) fn widget_scale(widget: &impl gtk4::prelude::IsA<gtk4::Widget>) -> f64 {
    use gtk4::prelude::*;
    if let Some(scale) = widget
        .native()
        .and_then(|native| native.surface())
        .map(|surface| surface.scale())
        .filter(|scale| scale.is_finite() && *scale >= 1.0)
    {
        return scale;
    }
    for toplevel in gtk4::Window::list_toplevels() {
        if let Ok(window) = toplevel.downcast::<gtk4::Window>()
            && let Some(scale) = window
                .surface()
                .map(|surface| surface.scale())
                .filter(|scale| scale.is_finite() && *scale >= 1.0)
        {
            return scale;
        }
    }
    f64::from(widget.scale_factor().max(1))
}

/// Host part of an image URL for logs. Paths are left out: avatar URLs
/// (e.g. live Super Chat senders) identify users.
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_host_drops_the_path() {
        assert_eq!(
            url_host("https://i0.hdslb.com/bfs/face/x.jpg@96w"),
            "i0.hdslb.com"
        );
        assert_eq!(url_host("i0.hdslb.com/x?y"), "i0.hdslb.com");
    }

    #[test]
    fn cover_touch_protects_reused_texture_from_eviction() {
        use gtk4::prelude::Cast;
        let cache = CoverCache::new(Client::new(bili_api::ClientConfig::default()).unwrap());
        cache.inner.borrow_mut().lru = LruCache::new(2, 1024);
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[255; 4]),
            4,
        )
        .upcast();
        cache.insert_test_texture("first", texture.clone());
        cache.insert_test_texture("second", texture.clone());
        cache.touch("first");
        cache.touch("absent");
        cache.insert_test_texture("third", texture);
        let inner = cache.inner.borrow();
        assert!(inner.lru.index.contains_key("first"));
        assert!(!inner.lru.index.contains_key("second"));
        assert!(inner.lru.index.contains_key("third"));
    }

    #[test]
    fn lru_evicts_least_recently_used_by_entry_limit() {
        let mut lru: LruCache<char, u8> = LruCache::new(2, 1024);
        assert!(lru.insert('a', 1, 100).is_empty());
        assert!(lru.insert('b', 2, 100).is_empty());
        assert_eq!(lru.get(&'a'), Some(&1)); // touch a: b is now oldest
        let evicted: Vec<_> = lru
            .insert('c', 3, 100)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(evicted, vec!['b']);
        assert_eq!(lru.get(&'b'), None);
        assert_eq!(lru.get(&'a'), Some(&1));
        assert_eq!(lru.get(&'c'), Some(&3));
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.total_bytes(), 200);
    }

    #[test]
    fn lru_evicts_by_byte_budget() {
        let mut lru: LruCache<char, u8> = LruCache::new(10, 250);
        assert!(lru.insert('a', 1, 100).is_empty());
        assert!(lru.insert('b', 2, 100).is_empty());
        assert_eq!(lru.total_bytes(), 200);
        // Inserting 180 bytes must evict both 'a' and 'b' (200 + 180 = 380 > 250;
        // removing 'a' leaves 280 > 250; removing 'b' leaves 180 <= 250).
        let evicted: Vec<_> = lru
            .insert('c', 3, 180)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(evicted, vec!['a', 'b']);
        assert_eq!(lru.len(), 1);
        assert_eq!(lru.total_bytes(), 180);
        assert_eq!(lru.get(&'c'), Some(&3));
    }

    #[test]
    fn lru_insert_existing_updates_bytes_and_recency() {
        let mut lru: LruCache<char, u8> = LruCache::new(3, 300);
        lru.insert('a', 1, 100);
        lru.insert('b', 2, 100);
        lru.insert('c', 3, 100);
        assert_eq!(lru.total_bytes(), 300);

        // Updating 'a' to 150 bytes refreshes 'a' to MRU and pushes total to 350 -> evicts 'b'.
        let evicted: Vec<_> = lru
            .insert('a', 10, 150)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(evicted, vec!['b']);
        assert_eq!(lru.get(&'a'), Some(&10));
        assert_eq!(lru.get(&'b'), None);
        assert_eq!(lru.get(&'c'), Some(&3));
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.total_bytes(), 250);

        // Shrinking 'a' updates total_bytes without eviction.
        assert!(lru.insert('a', 11, 50).is_empty());
        assert_eq!(lru.total_bytes(), 150);
    }

    #[test]
    fn lru_get_touches_recency() {
        let mut lru: LruCache<char, u8> = LruCache::new(3, 1024);
        for (k, v) in [('a', 1), ('b', 2), ('c', 3)] {
            lru.insert(k, v, 10);
        }
        // Touch head ('a'), then middle ('c'), verify 'b' is evicted first.
        assert_eq!(lru.get(&'a'), Some(&1));
        assert_eq!(lru.get(&'c'), Some(&3));
        let evicted: Vec<_> = lru.insert('d', 4, 10).into_iter().map(|(k, _)| k).collect();
        assert_eq!(evicted, vec!['b']);
        assert_eq!(lru.get(&'a'), Some(&1));
        assert_eq!(lru.get(&'c'), Some(&3));
        assert_eq!(lru.get(&'d'), Some(&4));
    }

    #[test]
    fn lru_oversized_entry_does_not_wipe_cache() {
        let mut lru: LruCache<char, u8> = LruCache::new(4, 200);
        lru.insert('a', 1, 80);
        lru.insert('b', 2, 80);
        assert_eq!(lru.total_bytes(), 160);

        // New key exceeding max_bytes is ignored; existing entries stay intact.
        assert!(lru.insert('x', 9, 250).is_empty());
        assert_eq!(lru.get(&'x'), None);
        assert_eq!(lru.get(&'a'), Some(&1));
        assert_eq!(lru.get(&'b'), Some(&2));
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.total_bytes(), 160);

        // Existing key replaced by oversized entry drops the stale entry without wiping 'b'.
        assert!(lru.insert('a', 99, 250).is_empty());
        assert_eq!(lru.get(&'a'), None);
        assert_eq!(lru.get(&'b'), Some(&2));
        assert_eq!(lru.len(), 1);
        assert_eq!(lru.total_bytes(), 80);
    }

    #[test]
    fn lru_single_capacity_and_slot_reuse() {
        let mut lru: LruCache<u32, u32> = LruCache::new(1, 100);
        assert!(lru.insert(1, 10, 50).is_empty());
        assert_eq!(lru.get(&1), Some(&10));
        for i in 2..=10 {
            let evicted = lru.insert(i, i * 10, 50);
            assert_eq!(evicted, vec![(i - 1, (i - 1) * 10)]);
            assert_eq!(lru.len(), 1);
            assert_eq!(lru.total_bytes(), 50);
            assert_eq!(lru.get(&i), Some(&(i * 10)));
        }
    }

    #[test]
    fn scheduler_caps_concurrency_at_max() {
        let mut sched = FetchScheduler::<u64>::new(MAX_CONCURRENT_FETCH);
        for i in 0..(MAX_CONCURRENT_FETCH + 4) {
            assert_eq!(sched.enqueue(&format!("u{i}")), EnqueueOutcome::Queued);
        }
        let mut started = Vec::new();
        while let (Some((url, id)), discarded) = sched.pop_next_live(|_| true) {
            assert!(discarded.is_empty());
            sched.mark_in_flight(url.clone(), id, id);
            started.push((url, id));
        }
        assert_eq!(started.len(), MAX_CONCURRENT_FETCH);
        assert_eq!(sched.in_flight_len(), MAX_CONCURRENT_FETCH);
        assert_eq!(sched.queued_len(), 4);

        // No more pops while at cap.
        assert_eq!(sched.pop_next_live(|_| true), (None, Vec::new()));

        // Finishing one opens exactly one slot.
        let (done_url, done_id) = started.remove(0);
        assert!(sched.finish(&done_url, done_id));
        let (next, _) = sched.pop_next_live(|_| true);
        assert!(next.is_some());
    }

    #[test]
    fn scheduler_pops_in_lifo_order() {
        let mut sched = FetchScheduler::<()>::new(6);
        sched.enqueue("u1");
        sched.enqueue("u2");
        sched.enqueue("u3");

        let mut order = Vec::new();
        while let (Some((url, id)), _) = sched.pop_next_live(|_| true) {
            sched.mark_in_flight(url.clone(), id, ());
            order.push(url);
        }
        assert_eq!(order, vec!["u3", "u2", "u1"]);
    }

    #[test]
    fn scheduler_merges_in_flight_and_promotes_queued() {
        let mut sched = FetchScheduler::<()>::new(1);
        assert_eq!(sched.enqueue("u1"), EnqueueOutcome::Queued);
        let (Some((url, id1)), _) = sched.pop_next_live(|_| true) else {
            panic!("expected u1");
        };
        assert_eq!(url, "u1");
        sched.mark_in_flight(url, id1, ());

        // Re-enqueueing an in-flight URL merges.
        assert_eq!(sched.enqueue("u1"), EnqueueOutcome::AlreadyInFlight);
        assert_eq!(sched.queued_len(), 0);

        // Queue u2 then u3, then re-enqueue u2 -> promoted above u3.
        assert_eq!(sched.enqueue("u2"), EnqueueOutcome::Queued);
        assert_eq!(sched.enqueue("u3"), EnqueueOutcome::Queued);
        assert_eq!(sched.enqueue("u2"), EnqueueOutcome::Promoted);
        assert_eq!(sched.queued_len(), 2);

        assert!(sched.finish("u1", id1));
        let (Some((first, id2)), _) = sched.pop_next_live(|_| true) else {
            panic!("expected u2");
        };
        assert_eq!(first, "u2");
        sched.mark_in_flight(first, id2, ());
        assert!(sched.finish("u2", id2));
        let (Some((second, _)), _) = sched.pop_next_live(|_| true) else {
            panic!("expected u3");
        };
        assert_eq!(second, "u3");
    }

    #[test]
    fn scheduler_discards_dead_queued_entries_without_taking_slots() {
        let mut sched = FetchScheduler::<()>::new(2);
        sched.enqueue("live_old");
        sched.enqueue("dead_mid");
        sched.enqueue("dead_top");

        let (next, discarded) = sched.pop_next_live(|u| u.starts_with("live"));
        assert_eq!(discarded, vec!["dead_top", "dead_mid"]);
        let Some((url, id)) = next else {
            panic!("expected live_old");
        };
        assert_eq!(url, "live_old");
        sched.mark_in_flight(url, id, ());
        assert_eq!(sched.in_flight_len(), 1);
        assert_eq!(sched.queued_len(), 0);
    }

    #[test]
    fn scheduler_reaps_dead_in_flight_and_allows_replacement() {
        let mut sched = FetchScheduler::<u64>::new(2);
        sched.enqueue("old1");
        sched.enqueue("old2");
        let (Some((u, id)), _) = sched.pop_next_live(|_| true) else {
            panic!();
        };
        sched.mark_in_flight(u, id, 101);
        let (Some((u, id)), _) = sched.pop_next_live(|_| true) else {
            panic!();
        };
        sched.mark_in_flight(u, id, 102);
        assert_eq!(sched.in_flight_len(), 2);

        // Queue visible replacements while slots are full.
        sched.enqueue("vis1");
        sched.enqueue("vis2");
        assert_eq!(sched.pop_next_live(|_| true), (None, Vec::new()));

        // Scroll away: old1 & old2 die, vis1 & vis2 are alive.
        let mut reaped = sched.reap_dead_in_flight(|u| u.starts_with("vis"));
        reaped.sort_by_key(|(_, _, handle)| *handle);
        assert_eq!(reaped.len(), 2);
        assert_eq!(reaped[0].2, 101);
        assert_eq!(reaped[1].2, 102);
        assert_eq!(sched.in_flight_len(), 0);

        // Both visible items immediately fill the freed slots (LIFO: vis2 then vis1).
        let (Some((first, id_a)), _) = sched.pop_next_live(|u| u.starts_with("vis")) else {
            panic!();
        };
        sched.mark_in_flight(first.clone(), id_a, 201);
        let (Some((second, id_b)), _) = sched.pop_next_live(|u| u.starts_with("vis")) else {
            panic!();
        };
        sched.mark_in_flight(second.clone(), id_b, 202);
        assert_eq!((first.as_str(), second.as_str()), ("vis2", "vis1"));
        assert_eq!(sched.in_flight_len(), 2);
    }

    #[test]
    fn scheduler_ignores_stale_fetch_id_on_finish() {
        let mut sched = FetchScheduler::<u64>::new(2);
        sched.enqueue("u1");
        let (Some((u, id1)), _) = sched.pop_next_live(|_| true) else {
            panic!();
        };
        sched.mark_in_flight(u, id1, 1);

        // Reap generation 1 (simulating scroll-away abort), then immediately
        // re-request the same URL (generation 2).
        let reaped = sched.reap_dead_in_flight(|_| false);
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].1, id1);

        assert_eq!(sched.enqueue("u1"), EnqueueOutcome::Queued);
        let (Some((u, id2)), _) = sched.pop_next_live(|_| true) else {
            panic!();
        };
        assert_ne!(id1, id2);
        sched.mark_in_flight(u, id2, 2);

        // Late callback from aborted generation 1 must be ignored without
        // disturbing generation 2.
        assert!(!sched.is_current("u1", id1));
        assert!(!sched.finish("u1", id1));
        assert!(sched.is_current("u1", id2));
        assert_eq!(sched.in_flight_len(), 1);

        // Generation 2 completes normally, and double-finish returns false.
        assert!(sched.finish("u1", id2));
        assert!(!sched.finish("u1", id2));
        assert_eq!(sched.in_flight_len(), 0);
    }

    #[test]
    fn gif_cache_is_isolated_from_static_cover_lru_and_sync_hits() {
        use crate::gif_decode::{AnimatedFrame, AnimatedImage};
        use gtk4::prelude::Cast;
        use std::cell::Cell;

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);

        let make_tex = |w: i32, h: i32| {
            let bytes = vec![128u8; (w * h * 4) as usize];
            gdk::MemoryTexture::new(
                w,
                h,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(bytes),
                (w * 4) as usize,
            )
            .upcast::<gdk::Texture>()
        };

        // Populate static cover cache.
        let static_url = "https://i0.hdslb.com/bfs/archive/static.jpg@480w_270h_1c.jpg";
        let static_tex = make_tex(100, 100);
        cache
            .inner
            .borrow_mut()
            .lru
            .insert(static_url.to_owned(), static_tex, 40_000);
        assert_eq!(cache.inner.borrow().lru.len(), 1);

        // Fill GIF LRU past its 64 MiB byte budget so older GIFs evict.
        let gif_a = "https://i0.hdslb.com/bfs/new_dyn/a.gif";
        let gif_b = "https://i0.hdslb.com/bfs/new_dyn/b.gif";
        let anim = |bytes: usize| {
            DecodedImage::Animated(AnimatedImage::from_frames(
                vec![
                    AnimatedFrame {
                        texture: make_tex(4, 4),
                        delay_ms: 80,
                    },
                    AnimatedFrame {
                        texture: make_tex(4, 4),
                        delay_ms: 80,
                    },
                ],
                4,
                4,
                bytes,
            ))
        };
        let half_plus = GIF_CACHE_MAX_BYTES / 2 + 1024;
        assert!(
            cache
                .gif
                .borrow_mut()
                .lru
                .insert(gif_a.to_owned(), anim(half_plus), half_plus)
                .is_empty()
        );
        let evicted =
            cache
                .gif
                .borrow_mut()
                .lru
                .insert(gif_b.to_owned(), anim(half_plus), half_plus);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, gif_a);
        assert!(cache.gif.borrow().lru.total_bytes() <= GIF_CACHE_MAX_BYTES);

        // Populate animated emote lane and verify all three lanes stay strictly isolated.
        let emote_a = "https://i0.hdslb.com/bfs/emote/a.webp";
        let emote_b = "https://i0.hdslb.com/bfs/emote/b.webp";
        let emote_half = EMOTE_ANIM_CACHE_MAX_BYTES / 2 + 1024;
        assert!(
            cache
                .emote_anim
                .borrow_mut()
                .lru
                .insert(emote_a.to_owned(), anim(emote_half), emote_half)
                .is_empty()
        );
        let evicted_emote = cache.emote_anim.borrow_mut().lru.insert(
            emote_b.to_owned(),
            anim(emote_half),
            emote_half,
        );
        assert_eq!(evicted_emote.len(), 1);
        assert_eq!(evicted_emote[0].0, emote_a);
        assert!(cache.emote_anim.borrow().lru.total_bytes() <= EMOTE_ANIM_CACHE_MAX_BYTES);

        // Neither static covers nor picture GIFs are evicted by emote lane pressure.
        assert_eq!(cache.inner.borrow().lru.len(), 1);
        assert!(cache.inner.borrow_mut().lru.get(static_url).is_some());
        assert_eq!(cache.gif.borrow().lru.len(), 1);
        assert!(cache.gif.borrow_mut().lru.get(gif_b).is_some());

        // Synchronous hit on gif_b runs callback immediately without keeping borrow.
        let got_frames = Rc::new(Cell::new(0usize));
        let got_frames_c = Rc::clone(&got_frames);
        cache.request_animated_while(
            gif_b,
            || true,
            move |img| {
                got_frames_c.set(img.map_or(0, |i| i.frame_count()));
            },
        );
        assert_eq!(got_frames.get(), 2);

        // Synchronous hit on emote_b runs callback immediately on the emote lane.
        let got_emote = Rc::new(Cell::new(0usize));
        let got_emote_c = Rc::clone(&got_emote);
        cache.request_animated_emote_while(
            emote_b,
            || true,
            move |img| {
                got_emote_c.set(img.map_or(0, |i| i.frame_count()));
            },
        );
        assert_eq!(got_emote.get(), 2);
    }
}
