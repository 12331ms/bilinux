//! A producer outside the crate (tests, the app's flood diagnostic) can build
//! events and drive an `EventQueue` with the same semantics as the worker.

use std::time::{Duration, Instant};

use bili_live::{DanmakuMode, EventQueue, LiveCommand, LiveDanmakuEmotes, LiveDanmakuEvent};

fn ev(i: usize, at: Instant) -> LiveDanmakuEvent {
    LiveDanmakuEvent {
        text: format!("flood {i}"),
        mode: DanmakuMode::Scroll,
        font_size: 25,
        color: 0xFF_FFFF,
        sent_unix_ms: None,
        received: at,
        source: LiveCommand::DanmuMsg,
        sender: None,
        emotes: LiveDanmakuEmotes::None,
    }
}

#[test]
fn external_push_batch_drops_oldest_and_counts() {
    let q = EventQueue::new(3);
    let at = Instant::now();
    assert_eq!(q.push_batch((0..5).map(|i| ev(i, at))), 2);
    assert_eq!(q.push_batch(std::iter::empty()), 0);
    assert_eq!(q.pushed(), 5);
    assert_eq!(q.dropped(), 2);
    let texts: Vec<_> = q.drain().into_iter().map(|e| e.text).collect();
    assert_eq!(texts, ["flood 2", "flood 3", "flood 4"]);
}

#[tokio::test]
async fn external_close_wakes_wait_and_keeps_events() {
    let q = EventQueue::new(8);
    let q2 = q.clone();
    let waiter = tokio::spawn(async move { q2.wait().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    q.close();
    tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("woken by close")
        .expect("join");
    assert!(q.is_closed());

    // Still drainable after close; wait() returns at once.
    q.push_batch([ev(0, Instant::now())]);
    tokio::time::timeout(Duration::from_millis(100), q.wait())
        .await
        .expect("wait resolves when closed");
    assert_eq!(q.drain().len(), 1);
}
