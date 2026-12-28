//! Manual network smoke test against the real live danmaku service.
//!
//! ```sh
//! # A room that is not live: getDanmuInfo, auth_reply, heartbeat reply.
//! BILI_LIVE_SMOKE_ROOM=<room id> cargo test -p bili-live --test live_smoke -- --ignored --nocapture
//! # A busy live room: DANMU_MSG arrives and brotli bodies unpack.
//! BILI_LIVE_SMOKE_ROOM=<room id> BILI_LIVE_SMOKE_EXPECT_DANMAKU=1 \
//!     cargo test -p bili-live --test live_smoke -- --ignored --nocapture
//! ```
//!
//! Anonymous (no keyring session). Prints only counts, state and command
//! names; never the token, cookies, hosts or any danmaku text.

use std::time::Duration;

use bili_api::{Client, ClientConfig, LiveRoomRef};
use bili_live::{ConnState, LiveDanmaku, LiveDanmakuConfig};

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "network: connects to api.live.bilibili.com and the danmaku websocket"]
async fn live_smoke() {
    let room = env_u64("BILI_LIVE_SMOKE_ROOM").expect("set BILI_LIVE_SMOKE_ROOM=<room id>");
    let secs = env_u64("BILI_LIVE_SMOKE_SECS").unwrap_or(40);
    let expect_danmaku = env_u64("BILI_LIVE_SMOKE_EXPECT_DANMAKU") == Some(1);

    let client = Client::new(ClientConfig {
        persist_session: false,
        ..ClientConfig::default()
    })
    .expect("client");
    client
        .init()
        .await
        .expect("client init (buvid3 + WBI keys)");
    let info = client
        .live_room(&LiveRoomRef { room_id: room })
        .await
        .expect("live_room");
    println!("room status: {:?}", info.status);

    let (handle, queue, _sc_queue) = LiveDanmaku::spawn(
        &tokio::runtime::Handle::current(),
        client,
        info.room_id,
        LiveDanmakuConfig::default(),
    );
    let mut status = handle.status();
    let mut events = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < deadline {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => break,
            () = queue.wait() => events += queue.drain().len(),
        }
        if queue.is_closed() {
            break;
        }
    }
    let st = status.borrow_and_update().clone();
    handle.cancel();
    handle.join().await;

    let s = &st.stats;
    println!("state: {:?}", st.state);
    println!(
        "frames={} packets={} zlib_packets={} brotli_packets={} decode_errors={}",
        s.frames, s.packets, s.zlib_packets, s.brotli_packets, s.decode_errors
    );
    println!(
        "auth_ok={} heartbeat_replies={} popularity={:?} reconnects={}",
        s.auth_ok, s.heartbeat_replies, s.popularity, s.reconnects
    );
    println!(
        "danmaku={} drained={} dropped={} unsupported_mode={} malformed={}",
        s.danmaku, events, s.dropped, s.danmaku_unsupported_mode, s.malformed_messages
    );
    println!("other commands (name: count):");
    for (name, n) in &s.unknown_cmds {
        println!("  {name}: {n}");
    }
    println!("  (overflow): {}", s.unknown_cmds_overflow);

    assert!(s.auth_ok >= 1, "never authenticated");
    assert!(s.heartbeat_replies >= 1, "no heartbeat reply");
    assert_eq!(s.decode_errors, 0);
    assert_ne!(st.state, ConnState::Failed);
    if expect_danmaku {
        assert!(s.danmaku > 0, "no DANMU_MSG within {secs}s");
        assert!(s.brotli_packets > 0, "no brotli bodies within {secs}s");
    }
}
