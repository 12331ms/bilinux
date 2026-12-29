//! Bilibili live danmaku over websocket, without GTK or video.
//!
//! [`LiveDanmaku::spawn`] runs one tokio task per room: `getDanmuInfo`
//! (through the shared [`bili_api::Client`]) → `wss://…/sub` → auth →
//! heartbeats → packet decoding ([`decode_frame`], protover 0/1/2/3) →
//! command projection → bounded [`EventQueue`] of [`LiveDanmakuEvent`], plus
//! a second bounded queue of [`LiveScEvent`] (Super Chats).
//! Consumers only see domain events, a status `watch`, an audience snapshot `watch` and a cancel handle.
//!
//! See [`LiveDanmakuEvent`] for the time semantics: event times are delivery
//! facts, never a clock for danmaku position.

mod command;
mod event;
mod packet;
mod queue;
mod worker;

pub use event::{
    DanmakuMode, LiveCommand, LiveDanmakuEmotes, LiveDanmakuEvent, LiveEmote, LiveScEvent,
    LiveSender, LiveSuperChat, SC_CAPACITY,
};
pub use packet::{
    HEADER_LEN, MAX_DECOMPRESSED, Packet, PacketError, decode_frame, encode_packet, encode_with,
    heartbeat_popularity, op, proto,
};
pub use queue::{DEFAULT_CAPACITY, EventQueue};
pub use worker::{
    ConnState, LiveAudience, LiveDanmaku, LiveDanmakuConfig, LiveDanmakuHandle, LiveDanmakuStats,
    LiveDanmakuStatus,
};
