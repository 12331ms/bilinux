//! Bounded drop-oldest queue between the websocket worker and a consumer.
//!
//! tokio `mpsc` cannot drop the *oldest* entry when full, so this is a
//! `Mutex<VecDeque>` plus a `Notify`. The worker pushes one frame's events
//! under one lock; the consumer takes everything with one [`EventQueue::drain`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::Notify;

use crate::event::{LiveDanmakuEmotes, LiveDanmakuEvent, LiveEmote, LiveScEvent};

/// Default capacity: a few seconds of a busy room.
pub const DEFAULT_CAPACITY: usize = 512;

/// Default memory budget per queue, including event storage and payloads.
pub const DEFAULT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Approximate owned bytes retained while an event is queued.
pub trait QueueByteSize {
    fn approx_bytes(&self) -> usize;
}

fn emote_heap_bytes(emote: &LiveEmote) -> usize {
    emote
        .text
        .capacity()
        .saturating_add(emote.url.capacity())
        .saturating_add(emote.anim_url.as_ref().map_or(0, String::capacity))
}

impl QueueByteSize for LiveDanmakuEvent {
    fn approx_bytes(&self) -> usize {
        let emotes = match &self.emotes {
            LiveDanmakuEmotes::None => 0,
            LiveDanmakuEmotes::Big(emote) => emote_heap_bytes(emote),
            LiveDanmakuEmotes::Inline(emotes) => emotes.iter().fold(
                emotes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<LiveEmote>()),
                |bytes, emote| bytes.saturating_add(emote_heap_bytes(emote)),
            ),
        };
        std::mem::size_of::<Self>()
            .saturating_add(self.text.capacity())
            .saturating_add(
                self.sender
                    .as_ref()
                    .map_or(0, |sender| sender.uname.capacity()),
            )
            .saturating_add(emotes)
    }
}

impl QueueByteSize for LiveScEvent {
    fn approx_bytes(&self) -> usize {
        let heap = match self {
            Self::Add(sc) => sc
                .uname
                .capacity()
                .saturating_add(sc.face.capacity())
                .saturating_add(sc.message.capacity()),
            Self::Delete(ids) => ids.capacity().saturating_mul(std::mem::size_of::<u64>()),
        };
        std::mem::size_of::<Self>().saturating_add(heap)
    }
}

/// Cheap-to-clone handle to the shared queue.
///
/// The item type defaults to [`LiveDanmakuEvent`]; the worker also uses an
/// `EventQueue<LiveScEvent>` for Super Chats (same semantics).
pub struct EventQueue<T = LiveDanmakuEvent> {
    inner: Arc<Inner<T>>,
}

impl<T> Clone for EventQueue<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct Inner<T> {
    items: Mutex<Queued<T>>,
    capacity: usize,
    max_bytes: usize,
    pushed: AtomicU64,
    dropped: AtomicU64,
    closed: AtomicBool,
    notify: Notify,
}

struct Queued<T> {
    // Cache the charge at insertion so eviction subtracts exactly that amount.
    items: VecDeque<(T, usize)>,
    bytes: usize,
}

impl<T> std::fmt::Debug for EventQueue<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventQueue")
            .field("len", &self.len())
            .field("capacity", &self.inner.capacity)
            .field("bytes", &self.bytes())
            .field("max_bytes", &self.max_bytes())
            .field("dropped", &self.dropped())
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl EventQueue {
    /// Creates an empty danmaku queue; `capacity` is clamped to at least 1.
    ///
    /// Public for tests and diagnostics only (e.g. a synthetic flood
    /// producer). In normal use the queue comes from
    /// [`LiveDanmaku::spawn`](crate::LiveDanmaku::spawn) and the worker is its
    /// only producer.
    pub fn new(capacity: usize) -> Self {
        Self::with_capacity(capacity)
    }
}

impl<T> EventQueue<T> {
    /// Creates an empty queue of any item type (same rules as
    /// [`EventQueue::new`], which keeps the danmaku type inferable).
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_limits(capacity, DEFAULT_MAX_BYTES)
    }

    /// Creates a queue bounded by both item count and approximate owned bytes.
    /// A zero byte budget rejects every item with a nonzero charge.
    pub fn with_limits(capacity: usize, max_bytes: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            inner: Arc::new(Inner {
                items: Mutex::new(Queued {
                    items: VecDeque::with_capacity(capacity),
                    bytes: 0,
                }),
                capacity,
                max_bytes,
                pushed: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
                closed: AtomicBool::new(false),
                notify: Notify::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queued<T>> {
        // Events are plain data; a poisoned lock still holds a valid deque.
        self.inner.items.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Appends a batch under one lock, dropping the oldest entries beyond
    /// capacity or byte budget, then wakes waiters once. Returns how many were dropped.
    ///
    /// Public for tests and diagnostics only; in normal use the worker is the
    /// only producer.
    pub fn push_batch(&self, events: impl IntoIterator<Item = T>) -> u64
    where
        T: QueueByteSize,
    {
        let mut pushed = 0u64;
        let mut dropped = 0u64;
        {
            let mut q = self.lock();
            for ev in events {
                let bytes = ev.approx_bytes();
                if bytes > self.inner.max_bytes {
                    dropped += 1;
                    continue;
                }
                while q.items.len() >= self.inner.capacity || q.bytes > self.inner.max_bytes - bytes
                {
                    if let Some((_, old_bytes)) = q.items.pop_front() {
                        q.bytes -= old_bytes;
                        dropped += 1;
                    }
                }
                q.items.push_back((ev, bytes));
                q.bytes += bytes;
                pushed += 1;
            }
        }
        self.inner.pushed.fetch_add(pushed, Ordering::Relaxed);
        if dropped > 0 {
            self.inner.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
        if pushed > 0 {
            self.inner.notify.notify_waiters();
        }
        dropped
    }

    /// Takes every queued event, oldest first.
    pub fn drain(&self) -> Vec<T> {
        let mut out = Vec::new();
        self.drain_into(&mut out);
        out
    }

    /// Appends every queued event to `out`, oldest first.
    pub fn drain_into(&self, out: &mut Vec<T>) {
        let mut q = self.lock();
        out.extend(q.items.drain(..).map(|(event, _)| event));
        q.bytes = 0;
    }

    /// Resolves once the queue is non-empty or closed. Any number of
    /// consumers may wait; no wake-up is lost between the check and the wait.
    pub async fn wait(&self) {
        loop {
            let notified = self.inner.notify.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if !self.is_empty() || self.is_closed() {
                return;
            }
            notified.await;
        }
    }

    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().items.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    pub fn max_bytes(&self) -> usize {
        self.inner.max_bytes
    }

    /// Events ever accepted (including ones later dropped).
    pub fn pushed(&self) -> u64 {
        self.inner.pushed.load(Ordering::Relaxed)
    }

    /// Events evicted oldest-first or rejected for exceeding the byte budget.
    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// True once the worker has stopped; no more events will arrive.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Marks the queue closed and wakes every waiter; [`EventQueue::wait`]
    /// resolves immediately from then on. Queued events stay drainable.
    ///
    /// Public for tests and diagnostics only; in normal use the worker closes
    /// the queue when it stops.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.notify.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{DanmakuMode, LiveCommand, LiveDanmakuEmotes};
    use std::time::{Duration, Instant};

    fn ev(i: usize, at: Instant) -> LiveDanmakuEvent {
        LiveDanmakuEvent {
            text: i.to_string(),
            mode: DanmakuMode::Scroll,
            font_size: 25,
            color: 0xFF_FFFF,
            sent_unix_ms: Some(i as i64),
            received: at,
            source: LiveCommand::DanmuMsg,
            sender: None,
            emotes: LiveDanmakuEmotes::None,
        }
    }

    #[derive(Debug, PartialEq)]
    struct SizedEvent(usize);

    impl QueueByteSize for SizedEvent {
        fn approx_bytes(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn bytes_evict_oldest_and_drain_resets_accounting() {
        let q = EventQueue::with_limits(8, 10);
        assert_eq!(q.max_bytes(), 10);
        assert_eq!(
            q.push_batch([SizedEvent(3), SizedEvent(4), SizedEvent(5)]),
            1
        );
        assert_eq!(q.bytes(), 9);
        assert_eq!(q.len(), 2);
        let mut out = vec![SizedEvent(1)];
        q.drain_into(&mut out);
        assert_eq!(out, [SizedEvent(1), SizedEvent(4), SizedEvent(5)]);
        assert_eq!(q.bytes(), 0);
        assert!(q.is_empty());
        assert_eq!(q.push_batch([SizedEvent(10)]), 0);
        assert_eq!(q.drain(), [SizedEvent(10)]);
        assert_eq!(q.bytes(), 0);
    }

    #[test]
    fn oversized_items_are_counted_without_evicting_existing_items() {
        let q = EventQueue::with_limits(2, 5);
        assert_eq!(q.push_batch([SizedEvent(3)]), 0);
        assert_eq!(q.push_batch([SizedEvent(6)]), 1);
        assert_eq!(q.pushed(), 1);
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.bytes(), 3);
        assert_eq!(q.drain(), [SizedEvent(3)]);
        let empty = EventQueue::with_limits(1, 0);
        assert_eq!(empty.push_batch([SizedEvent(1)]), 1);
        assert_eq!(empty.bytes(), 0);
        assert!(empty.is_empty());
    }

    #[test]
    fn count_and_bytes_limits_apply_together() {
        let q = EventQueue::with_limits(2, 10);
        assert_eq!(
            q.push_batch([SizedEvent(2), SizedEvent(3), SizedEvent(4)]),
            1
        );
        assert_eq!(q.bytes(), 7);
        assert_eq!(q.push_batch([SizedEvent(8)]), 2);
        assert_eq!(q.bytes(), 8);
        assert_eq!(q.dropped(), 3);
        assert_eq!(q.drain(), [SizedEvent(8)]);
        assert_eq!(EventQueue::new(1).max_bytes(), DEFAULT_MAX_BYTES);
        assert_eq!(
            EventQueue::<LiveScEvent>::with_capacity(1).max_bytes(),
            DEFAULT_MAX_BYTES
        );
    }

    #[test]
    fn payload_estimates_include_owned_allocations() {
        let mut event = ev(1, Instant::now());
        let base = event.approx_bytes();
        event.text.reserve(128);
        assert!(event.approx_bytes() >= base + 128);
        event.emotes = LiveDanmakuEmotes::Inline(vec![LiveEmote {
            text: "fixture".into(),
            url: "fixture-url".into(),
            anim_url: Some("fixture-anim".into()),
            width: None,
            height: None,
            is_dynamic: true,
            in_player_area: true,
        }]);
        assert!(event.approx_bytes() >= base + 128 + std::mem::size_of::<LiveEmote>() + 30);
        let delete = LiveScEvent::Delete(Vec::with_capacity(10));
        assert_eq!(
            delete.approx_bytes(),
            std::mem::size_of::<LiveScEvent>() + 80
        );
        let add = LiveScEvent::Add(crate::event::LiveSuperChat {
            id: 1,
            uid: 1,
            uname: "fixture".into(),
            face: "fixture-face".into(),
            price: 1,
            message: "fixture-message".into(),
            start_time: 0,
            end_time: 1,
        });
        assert_eq!(add.approx_bytes(), std::mem::size_of::<LiveScEvent>() + 34);
    }

    #[test]
    fn flood_is_bounded_and_drops_oldest() {
        const N: usize = 100_000;
        let q = EventQueue::new(DEFAULT_CAPACITY);
        let at = Instant::now();
        // Mixed batch sizes, as frames carry 1..n events.
        let mut i = 0;
        let mut max_len = 0;
        while i < N {
            let n = (i % 37 + 1).min(N - i);
            q.push_batch((i..i + n).map(|k| ev(k, at)));
            i += n;
            max_len = max_len.max(q.len());
        }
        assert!(max_len <= DEFAULT_CAPACITY, "{max_len}");
        assert_eq!(q.pushed(), N as u64);
        assert_eq!(q.dropped(), (N - DEFAULT_CAPACITY) as u64);
        let got = q.drain();
        assert_eq!(got.len(), DEFAULT_CAPACITY);
        // The newest events survive, in order.
        let first = N - DEFAULT_CAPACITY;
        for (k, e) in got.iter().enumerate() {
            assert_eq!(e.text, (first + k).to_string());
        }
        assert!(q.is_empty());
    }

    #[test]
    fn single_batch_larger_than_capacity() {
        let q = EventQueue::new(4);
        let at = Instant::now();
        assert_eq!(q.push_batch((0..10).map(|k| ev(k, at))), 6);
        let texts: Vec<_> = q.drain().into_iter().map(|e| e.text).collect();
        assert_eq!(texts, ["6", "7", "8", "9"]);
        assert_eq!(EventQueue::new(0).capacity(), 1);
    }

    #[tokio::test]
    async fn wait_wakes_on_push_and_close() {
        let q = EventQueue::new(8);
        let q2 = q.clone();
        let waiter = tokio::spawn(async move {
            q2.wait().await;
            q2.drain().len()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        q.push_batch([ev(1, Instant::now())]);
        assert_eq!(waiter.await.expect("join"), 1);

        let q2 = q.clone();
        let waiter = tokio::spawn(async move { q2.wait().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        q.close();
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("woken by close")
            .expect("join");
        assert!(q.is_closed());
    }
}
