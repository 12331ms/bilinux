//! Embeddable player page: video, OSD, danmaku, VOD events.
//!
//! The page does not own the last `Player` reference; the caller drops that.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk4::{gdk, glib, prelude::*};
use libadwaita as adw;
use player::{EndReason, Player, PlayerEvent};

use crate::controls::{Controls, ControlsMode, DragEvent, TopBarChrome};
use crate::cover_cache::CoverCache;
use crate::danmaku_layer::{DanmakuLayer, DanmakuSource, DmRender, EnvRender, PathReason, resolve};
use crate::danmaku_menu::DanmakuMenu;
use crate::live::{LiveSession, LiveState};
use crate::live_driver::LiveDriver;
use crate::mpris::{Command, MprisService, Track};
use crate::playback_mode::{self, EofGate, NearEofStallGuard, QualityPref, VideoAspectMode};
use crate::presentation::{Cover, Presenter};
use crate::quality_menu::QualityMenu;
use crate::stats::{OffloadState, Stats};
use crate::subtitles::Subtitles;
use crate::vod::{self, DmFirst, OwnerRef, Retry, VodContent, VodSession};
use crate::watch_progress::{self, Reporter, Sample};
use crate::widgets::danmaku_overlay::DanmakuOverlay;
use crate::widgets::video_area::VideoArea;
use crate::widgets::video_offload::VideoView;
use crate::{Args, VideoPath, runtime};

/// Optional VOD overlay: quality text + retry session (main thread only).
pub struct VodBind {
    pub quality_line: String,
    pub session: Rc<RefCell<VodSession>>,
    /// Start segment requested with playurl; adopted by the danmaku layer.
    pub dm_first: Option<DmFirst>,
    /// Watch-progress heartbeats; `None` when not reporting (logged out,
    /// history paused, CLI).
    pub reporter: Option<Reporter>,
}

/// Live room stream state (main thread only).
pub struct LiveBind {
    pub session: LiveSession,
}

/// What the page plays.
pub enum PageSource {
    Vod(VodBind),
    Live(LiveBind),
    /// CLI local file / URL (`args.uri`).
    File,
}

pub(crate) const CSS: &str = r":root, window {
  --osd-accent: var(--accent-bg-color);
  --osd-focus-ring: color-mix(in srgb, var(--accent-bg-color) 70%, transparent);
}
.bilinux-osd, popover.bilinux-dm-popover, popover.bilinux-osd-popover {
  --osd-popover-bg: rgb(0 0 0 / 0.80);
  --osd-fg: rgb(255 255 255 / 0.90);
  --osd-dim: rgb(255 255 255 / 0.55);
  --osd-line: rgb(255 255 255 / 0.12);
  --osd-fill: rgb(255 255 255 / 0.10);
  --osd-fill-hover: rgb(255 255 255 / 0.16);
  --osd-fill-press: rgb(255 255 255 / 0.22);
  --osd-fill-select: rgb(255 255 255 / 0.26);
  --osd-trough: rgb(255 255 255 / 0.20);
  --osd-field: rgb(255 255 255 / 0.08);
  --osd-destructive: #ff7b72;
  --osd-knob: #ffffff;
}
popover.bilinux-dm-popover, popover.bilinux-osd-popover {
  text-shadow: none;
  -gtk-icon-shadow: none;
}
popover.bilinux-dm-popover, popover.bilinux-dm-popover *:not(spinner) {
  transition: none;
  animation: none;
}
popover.bilinux-dm-popover > contents > *:focus,
popover.bilinux-osd-popover > contents > *:focus {
  outline: none;
}
popover.bilinux-dm-popover, popover.bilinux-dm-popover label,
popover.bilinux-dm-popover image, popover.bilinux-dm-popover button,
popover.bilinux-dm-popover spinner, popover.bilinux-dm-popover text {
  color: var(--osd-fg);
  font-size: 14px;
}
popover.bilinux-dm-popover > contents {
  background-color: var(--osd-popover-bg);
  background-image: none;
  border-radius: var(--bilinux-radius-xl);
  padding: 8px 12px;
  box-shadow: none;
  border: 1px solid var(--osd-line);
}
popover.bilinux-dm-popover label { line-height: 20px; }
popover.bilinux-dm-popover label.bilinux-dm-dim,
popover.bilinux-dm-popover image.bilinux-dm-dim { color: var(--osd-dim); }
popover.bilinux-dm-popover label.bilinux-dm-error,
popover.bilinux-dm-popover image.bilinux-dm-error,
popover.bilinux-dm-popover label.bilinux-dm-bad { color: var(--osd-destructive); }
popover.bilinux-dm-popover image.bilinux-dm-accent { color: var(--osd-accent); }
popover.bilinux-dm-popover label.bilinux-dm-note,
popover.bilinux-dm-popover label.bilinux-dm-bad { font-size: 12px; line-height: 16px; }
popover.bilinux-dm-popover label.bilinux-dm-bad { font-weight: 600; }
popover.bilinux-dm-popover label.bilinux-dm-title { font-weight: 700; }
popover.bilinux-dm-popover .bilinux-dm-row { min-height: 36px; }
popover.bilinux-dm-popover separator.bilinux-dm-sep {
  min-height: 1px;
  background-color: var(--osd-line);
  background-image: none;
  margin: 4px 0;
}
popover.bilinux-dm-popover button {
  background-color: transparent;
  background-image: none;
  border: 0;
  box-shadow: none;
  border-radius: var(--bilinux-radius-md);
  padding: 0 8px;
}
popover.bilinux-dm-popover button:hover { background-color: var(--osd-fill-hover); }
popover.bilinux-dm-popover button:active { background-color: var(--osd-fill-press); }
popover.bilinux-dm-popover button.bilinux-dm-nav-row { min-height: 36px; padding: 0; }
popover.bilinux-dm-popover button.bilinux-dm-icon-btn {
  min-width: 32px; min-height: 32px; padding: 0;
}
popover.bilinux-dm-popover button.bilinux-dm-icon-btn-sm {
  min-width: 28px; min-height: 28px; padding: 0;
}
popover.bilinux-dm-popover button.bilinux-dm-icon-btn-sm image { color: var(--osd-dim); }
popover.bilinux-dm-popover scale.bilinux-dm-scale {
  min-width: 140px; padding: 0; margin: 0;
}
popover.bilinux-dm-popover scale.bilinux-dm-scale trough {
  min-height: 4px; border-radius: 2px; background-color: var(--osd-trough); background-image: none;
}
popover.bilinux-dm-popover scale.bilinux-dm-scale highlight {
  min-height: 4px; border-radius: 2px; background-color: var(--osd-accent); background-image: none;
}
popover.bilinux-dm-popover scale.bilinux-dm-scale slider {
  min-width: 20px; min-height: 20px; margin: -8px 0;
  background-color: white; background-image: none; border: 0; box-shadow: none;
}
popover.bilinux-dm-popover label.bilinux-dm-val {
  min-width: 52px; font-feature-settings: 'tnum';
}
popover.bilinux-dm-popover .bilinux-dm-seg button {
  min-height: 28px; padding: 0 8px; border-radius: 0;
  background-color: var(--osd-fill); background-image: none; border-right: 1px solid var(--osd-line);
}
popover.bilinux-dm-popover .bilinux-dm-seg button:first-child {
  border-top-left-radius: var(--bilinux-radius-md); border-bottom-left-radius: var(--bilinux-radius-md);
}
popover.bilinux-dm-popover .bilinux-dm-seg button:last-child {
  border-top-right-radius: var(--bilinux-radius-md); border-bottom-right-radius: var(--bilinux-radius-md); border-right: 0;
}
popover.bilinux-dm-popover .bilinux-dm-seg button:hover { background-color: var(--osd-fill-hover); }
popover.bilinux-dm-popover .bilinux-dm-seg button:active { background-color: var(--osd-fill-press); }
popover.bilinux-dm-popover .bilinux-dm-seg button:checked {
  background-color: var(--osd-fill-select); font-weight: 600;
}
popover.bilinux-dm-popover .bilinux-dm-seg-full button { min-height: 32px; }
popover.bilinux-dm-popover switch.bilinux-dm-switch {
  min-width: 44px; min-height: 24px; padding: 0; border: 0;
  background-color: var(--osd-trough); background-image: none; box-shadow: none;
}
popover.bilinux-dm-popover switch.bilinux-dm-switch-sm { min-width: 36px; min-height: 20px; }
popover.bilinux-dm-popover switch.bilinux-dm-switch:checked { background-color: var(--osd-accent); }
popover.bilinux-dm-popover switch.bilinux-dm-switch slider {
  min-width: 20px; min-height: 20px; margin: 2px; background-color: white; background-image: none; border: 0; box-shadow: none;
}
popover.bilinux-dm-popover switch.bilinux-dm-switch-sm slider { min-width: 16px; min-height: 16px; }
popover.bilinux-dm-popover button.bilinux-dm-opt { min-height: 52px; padding: 0 8px; }
popover.bilinux-dm-popover button.bilinux-dm-opt-one { min-height: 36px; }
popover.bilinux-dm-popover checkbutton { padding: 0; margin: 0; min-width: 0; min-height: 0; }
popover.bilinux-dm-popover checkbutton radio {
  min-width: 12px; min-height: 12px; padding: 0; margin: 0;
  -gtk-icon-size: 10px; border-radius: var(--bilinux-radius-pill);
  border: 2px solid var(--osd-dim); background-color: transparent; background-image: none; box-shadow: none;
}
popover.bilinux-dm-popover checkbutton radio:checked {
  border-color: var(--osd-accent); background-color: var(--osd-accent); color: white;
}
popover.bilinux-dm-popover *:disabled { opacity: 1; filter: none; }
popover.bilinux-dm-popover .bilinux-dm-dimmed:disabled { opacity: 0.5; }
popover.bilinux-dm-popover button:disabled,
popover.bilinux-dm-popover switch:disabled { opacity: 0.5; }
popover.bilinux-dm-popover .bilinux-dm-dimmed:disabled button,
popover.bilinux-dm-popover .bilinux-dm-dimmed:disabled switch { opacity: 1; }
popover.bilinux-dm-popover entry.bilinux-dm-block-entry {
  min-height: 34px; padding: 0 8px; border: 0; border-radius: var(--bilinux-radius-md);
  background-color: var(--osd-field); background-image: none; color: var(--osd-fg); box-shadow: none; outline: none;
}
popover.bilinux-dm-popover entry.bilinux-dm-block-entry text { color: var(--osd-fg); }
popover.bilinux-dm-popover entry.bilinux-dm-block-entry text placeholder { color: var(--osd-dim); }
popover.bilinux-dm-popover entry.bilinux-dm-block-entry:focus-within {
  box-shadow: inset 0 0 0 2px var(--osd-focus-ring);
}
popover.bilinux-dm-popover button.bilinux-dm-add { min-height: 34px; background-color: var(--osd-fill); }
popover.bilinux-dm-popover .bilinux-dm-rule { min-height: 36px; }
popover.bilinux-dm-popover .bilinux-dm-rule-two { min-height: 52px; }
popover.bilinux-dm-popover .bilinux-dm-rule-off label:not(.bilinux-dm-bad) { color: var(--osd-dim); }
popover.bilinux-dm-popover label.bilinux-dm-mono { font-family: monospace; }
.bilinux-osd, .bilinux-osd *:not(spinner),
popover.bilinux-osd-popover, popover.bilinux-osd-popover *:not(spinner) {
  transition: none; animation: none;
}
.bilinux-osd {
  background-color: transparent; background-image: none;
  border-radius: 0; padding: 0; margin: 0;
  border: 0; box-shadow: none;
  text-shadow: 0 1px 2px rgb(0 0 0 / 0.72);
  -gtk-icon-shadow: 0 1px 2px rgb(0 0 0 / 0.72);
}
.bilinux-osd.bilinux-osd-bottom {
  padding: 24px 12px 8px 12px;
  background-image: linear-gradient(to top, rgb(0 0 0 / 0.72) 0%, rgb(0 0 0 / 0.32) 55%, rgb(0 0 0 / 0) 100%);
}
.bilinux-osd.bilinux-osd-top {
  padding: 8px 12px 24px 12px;
  background-image: linear-gradient(to bottom, rgb(0 0 0 / 0.56) 0%, rgb(0 0 0 / 0.22) 60%, rgb(0 0 0 / 0) 100%);
}
label.bilinux-osd.bilinux-osd-hold-speed {
  background-color: var(--osd-popover-bg); background-image: none;
  color: var(--osd-fg);
  border-radius: var(--bilinux-radius-md); padding: 6px 14px;
  font-weight: 600; font-feature-settings: 'tnum';
  text-shadow: none; box-shadow: none; border: 0;
}
.bilinux-osd, .bilinux-osd label, .bilinux-osd image,
.bilinux-osd button, .bilinux-osd text,
popover.bilinux-osd-popover, popover.bilinux-osd-popover label,
popover.bilinux-osd-popover image, popover.bilinux-osd-popover button,
popover.bilinux-osd-popover text {
  color: var(--osd-fg); font-size: 14px;
}
.bilinux-osd label.bilinux-osd-title { font-size: 15px; font-weight: 700; }
.bilinux-osd label.bilinux-osd-dim,
popover.bilinux-osd-popover label.bilinux-osd-dim,
popover.bilinux-osd-popover label.bilinux-osd-reason { color: var(--osd-dim); }
.bilinux-osd label.bilinux-osd-time,
popover.bilinux-osd-popover label.bilinux-osd-time { font-feature-settings: 'tnum'; }
.bilinux-osd button, popover.bilinux-osd-popover button {
  background-color: transparent; background-image: none;
  box-shadow: none; border: 0; border-radius: var(--bilinux-radius-md); outline: none;
}
.bilinux-osd button:hover:not(:disabled) { background-color: var(--osd-fill-hover); }
.bilinux-osd button:active:not(:disabled) { background-color: var(--osd-fill-press); }
popover.bilinux-osd-popover button:not(.bilinux-dm-swatch):not(.bilinux-dm-send-btn):not(:checked):hover:not(:disabled) {
  background-color: var(--osd-fill-hover);
}
popover.bilinux-osd-popover button:not(.bilinux-dm-swatch):not(.bilinux-dm-send-btn):not(:checked):active:not(:disabled) {
  background-color: var(--osd-fill-press);
}
.bilinux-osd button.bilinux-osd-icon,
.bilinux-osd menubutton.bilinux-osd-icon > button,
popover.bilinux-osd-popover button.bilinux-osd-icon {
  min-width: 32px; min-height: 32px; padding: 0;
}
.bilinux-osd button.bilinux-osd-icon image,
.bilinux-osd menubutton.bilinux-osd-icon > button image,
.bilinux-osd menubutton.bilinux-osd-volume > button image,
popover.bilinux-osd-popover button.bilinux-osd-icon image { -gtk-icon-size: 16px; }
.bilinux-osd menubutton.bilinux-osd-val > button {
  min-height: 32px; padding: 0 10px; background-color: transparent;
}
.bilinux-osd menubutton.bilinux-osd-val > button:hover { background-color: var(--osd-fill-hover); }
.bilinux-osd menubutton.bilinux-osd-val > button:active { background-color: var(--osd-fill-press); }
.bilinux-osd menubutton.bilinux-osd-chapters > button image { -gtk-icon-size: 16px; }
.bilinux-osd menubutton.bilinux-osd-open > button,
.bilinux-osd menubutton.bilinux-osd-open > button:hover,
.bilinux-osd menubutton.bilinux-osd-open > button:active { background-color: var(--osd-fill-select); }
.bilinux-osd button.bilinux-osd-up { min-height: 24px; padding: 4px 8px; }
.bilinux-osd menubutton.bilinux-osd-volume > button { min-height: 32px; padding: 0; }
.bilinux-osd menubutton.bilinux-osd-volume > button:hover { background-color: var(--osd-fill-hover); }
.bilinux-osd menubutton.bilinux-osd-volume > button:active { background-color: var(--osd-fill-press); }
.bilinux-osd separator.bilinux-osd-vsep {
  min-width: 1px; min-height: 20px; margin: 0 8px;
  background-color: var(--osd-line); background-image: none;
}
.bilinux-osd-heatmap { color: var(--osd-accent); }
.bilinux-osd.bilinux-osd-seek-preview {
  background-color: var(--osd-popover-bg); color: var(--osd-fg);
  border-radius: var(--bilinux-radius-xl); padding: 6px;
  border: 0; box-shadow: none; text-shadow: none;
}
.bilinux-osd-seek-preview > picture {
  border-radius: var(--bilinux-radius-sm);
}
.bilinux-osd scale.bilinux-osd-seek {
  min-height: 24px; min-width: 40px; padding: 0; margin: 0;
}
.bilinux-osd scale.bilinux-osd-seek trough,
.bilinux-osd scale.bilinux-osd-seek highlight {
  min-height: 4px; border-radius: 2px; border: 0; box-shadow: none; background-image: none;
}
.bilinux-osd scale.bilinux-osd-seek trough { background-color: var(--osd-trough); }
.bilinux-osd scale.bilinux-osd-seek highlight { background-color: var(--osd-accent); }
.bilinux-osd scale.bilinux-osd-seek slider {
  min-width: 12px; min-height: 12px; margin: -4px 0; padding: 0;
  border: 0; border-radius: var(--bilinux-radius-pill);
  box-shadow: 0 1px 3px rgb(0 0 0 / 0.45);
  background-color: var(--osd-knob); background-image: none;
}
.bilinux-osd scale.bilinux-osd-seek.bilinux-osd-dragging slider {
  min-width: 14px; min-height: 14px; margin: -5px 0;
}
popover.bilinux-osd-popover > contents {
  background-color: var(--osd-popover-bg); background-image: none;
  border-radius: var(--bilinux-radius-xl); padding: 6px; border: 0; box-shadow: none;
}
popover.bilinux-osd-popover label.bilinux-osd-subpage-title { font-weight: 700; }
popover.bilinux-osd-popover button.bilinux-osd-item {
  min-height: 36px; padding: 0 12px; border-radius: var(--bilinux-radius-md);
}
popover.bilinux-osd-popover button.bilinux-osd-item:checked { background-color: var(--osd-fill-select); }
popover.bilinux-osd-chapters-popover > contents { padding: 6px; }
popover.bilinux-osd-volume-popover > contents { padding: 10px 8px 8px 8px; min-width: 48px; }
popover.bilinux-osd-popover scale.bilinux-osd-volume-scale {
  min-width: 24px; min-height: 112px; padding: 0; margin: 0;
}
popover.bilinux-osd-popover scale.bilinux-osd-volume-scale trough,
popover.bilinux-osd-popover scale.bilinux-osd-volume-scale highlight {
  min-width: 4px; border-radius: 2px; border: 0; box-shadow: none; background-image: none;
}
popover.bilinux-osd-popover scale.bilinux-osd-volume-scale trough { background-color: var(--osd-trough); }
popover.bilinux-osd-popover scale.bilinux-osd-volume-scale highlight { background-color: var(--osd-accent); }
popover.bilinux-osd-popover scale.bilinux-osd-volume-scale slider {
  min-width: 12px; min-height: 12px; margin: 0 -4px; padding: 0;
  border: 0; border-radius: var(--bilinux-radius-pill);
  box-shadow: none; background-color: var(--osd-knob); background-image: none;
}
popover.bilinux-osd-popover button.bilinux-osd-chapter-row { min-height: 40px; padding: 6px 10px; }
popover.bilinux-osd-popover .bilinux-osd-chapter-thumb {
  background-color: var(--osd-field); border-radius: var(--bilinux-radius-sm);
}
popover.bilinux-osd-popover label.bilinux-osd-reason { font-size: 12px; }
.bilinux-osd *:disabled, popover.bilinux-osd-popover *:disabled { opacity: 1; filter: none; }
.bilinux-osd button.bilinux-osd-icon:disabled,
.bilinux-osd menubutton:disabled > button { opacity: 0.5; }
popover.bilinux-osd-popover .bilinux-osd-item-dis label:not(.bilinux-osd-reason) { opacity: 0.5; }
popover.bilinux-osd-popover .bilinux-osd-item-dis:disabled { background-color: transparent; }
popover.bilinux-osd-popover .bilinux-dm-entry-box {
  min-width: 120px; min-height: 34px; padding: 0 10px; border-radius: var(--bilinux-radius-md);
  background-color: var(--osd-field); background-image: none; border: 0; box-shadow: none;
}
popover.bilinux-osd-popover entry.bilinux-dm-entry {
  min-width: 0; min-height: 0; padding: 0; border: 0; outline: none; box-shadow: none;
  background-color: transparent; background-image: none; color: var(--osd-fg);
}
popover.bilinux-osd-popover entry.bilinux-dm-entry text placeholder { color: var(--osd-dim); }
popover.bilinux-osd-popover .bilinux-dm-entry-box.bilinux-dm-focused {
  box-shadow: inset 0 0 0 2px var(--osd-focus-ring);
}
popover.bilinux-osd-popover .bilinux-dm-entry-box.bilinux-dm-sending { box-shadow: none; }
popover.bilinux-osd-popover .bilinux-dm-sending text { color: var(--osd-dim); }
popover.bilinux-osd-popover .bilinux-dm-disabled,
popover.bilinux-osd-popover .bilinux-dm-disabled * { opacity: 1; filter: none; }
popover.bilinux-osd-popover label.bilinux-dm-count {
  font-size: 12px; color: var(--osd-dim); font-feature-settings: 'tnum';
}
popover.bilinux-osd-popover button.bilinux-dm-send-btn {
  min-height: 34px; padding: 0 14px; border-radius: var(--bilinux-radius-md);
  background-color: var(--osd-accent); color: #ffffff; font-weight: 600;
}
popover.bilinux-osd-popover button.bilinux-dm-send-btn:hover:not(:disabled) {
  background-color: var(--osd-accent);
  background-image: image(rgb(255 255 255 / 0.14));
}
popover.bilinux-osd-popover button.bilinux-dm-send-btn:active:not(:disabled) {
  background-color: var(--osd-accent);
  background-image: image(rgb(0 0 0 / 0.14));
}
popover.bilinux-osd-popover button.bilinux-dm-send-btn:disabled {
  background-color: var(--osd-fill); color: var(--osd-dim);
}
.bilinux-osd-bottom.bilinux-osd-fullscreen {
  padding: 32px 20px 14px 20px;
}
.bilinux-osd-bottom.bilinux-osd-portrait {
  padding-left: 4px; padding-right: 4px;
}
.bilinux-osd-top.bilinux-osd-fullscreen {
  padding: 14px 20px 32px 20px;
}
.bilinux-osd-fullscreen, .bilinux-osd-fullscreen label,
.bilinux-osd-fullscreen button, .bilinux-osd-fullscreen text {
  font-size: 16px;
}
.bilinux-osd-fullscreen label.bilinux-osd-title {
  font-size: 18px;
}
.bilinux-osd-fullscreen button.bilinux-osd-icon,
.bilinux-osd-fullscreen menubutton.bilinux-osd-icon > button {
  min-width: 42px; min-height: 42px;
}
.bilinux-osd-fullscreen button.bilinux-osd-icon image,
.bilinux-osd-fullscreen menubutton.bilinux-osd-icon > button image,
.bilinux-osd-fullscreen menubutton.bilinux-osd-chapters > button image,
.bilinux-osd-fullscreen menubutton.bilinux-osd-volume > button image {
  -gtk-icon-size: 20px;
}
.bilinux-osd-fullscreen menubutton.bilinux-osd-val > button {
  min-height: 42px; padding: 0 14px;
}
.bilinux-osd-fullscreen menubutton.bilinux-osd-volume > button {
  min-height: 42px;
}
.bilinux-osd-fullscreen button.bilinux-osd-up {
  min-height: 42px; padding: 0 12px;
}
.bilinux-osd-fullscreen separator.bilinux-osd-vsep {
  min-height: 24px; margin: 0 10px;
}
.bilinux-osd-fullscreen scale.bilinux-osd-seek {
  min-height: 34px;
}
.bilinux-osd-fullscreen scale.bilinux-osd-seek trough,
.bilinux-osd-fullscreen scale.bilinux-osd-seek highlight {
  min-height: 6px; border-radius: var(--bilinux-radius-pill);
}
.bilinux-osd-fullscreen scale.bilinux-osd-seek slider {
  min-width: 16px; min-height: 16px; margin: -5px 0;
}
.bilinux-osd-fullscreen scale.bilinux-osd-seek.bilinux-osd-dragging slider {
  min-width: 18px; min-height: 18px; margin: -6px 0;
}
popover.bilinux-dm-compose-popover > contents { padding: 10px 12px; }
popover.bilinux-dm-compose-popover separator.bilinux-osd-hsep { margin: 8px 0 4px 0; }
popover.bilinux-osd-popover .bilinux-dm-style-content { min-width: 316px; }
popover.bilinux-osd-popover .bilinux-dm-style-seg button {
  min-height: 28px; padding: 0 14px; border-radius: 0;
  background-color: var(--osd-fill); border-right: 1px solid var(--osd-line);
}
popover.bilinux-osd-popover .bilinux-dm-style-seg button:first-child {
  border-top-left-radius: var(--bilinux-radius-md); border-bottom-left-radius: var(--bilinux-radius-md);
}
popover.bilinux-osd-popover .bilinux-dm-style-seg button:last-child {
  border-top-right-radius: var(--bilinux-radius-md); border-bottom-right-radius: var(--bilinux-radius-md); border-right: 0;
}
popover.bilinux-osd-popover .bilinux-dm-style-seg button:checked {
  background-color: var(--osd-fill-select); font-weight: 600;
}
popover.bilinux-osd-popover .bilinux-dm-style-seg button:disabled label { color: rgb(255 255 255 / 0.45); }
popover.bilinux-osd-popover button.bilinux-dm-swatch {
  min-width: 24px; min-height: 24px; padding: 0; border-radius: var(--bilinux-radius-pill);
  border: 1px solid var(--osd-line); outline: none; background-image: none;
}
popover.bilinux-osd-popover button.bilinux-dm-swatch:checked {
  outline: 2px solid var(--osd-fg); outline-offset: 2px;
}
popover.bilinux-osd-popover button.bilinux-dm-swatch:disabled { opacity: 0.3; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-0 { background-color: #ffffff; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-1 { background-color: #fe0302; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-2 { background-color: #ff7204; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-3 { background-color: #ffaa02; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-4 { background-color: #ffd302; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-5 { background-color: #ffff00; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-6 { background-color: #a0ee00; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-7 { background-color: #00cd00; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-8 { background-color: #019899; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-9 { background-color: #4266be; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-10 { background-color: #89d5ff; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-11 { background-color: #cc0273; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-12 { background-color: #222222; }
popover.bilinux-osd-popover button.bilinux-dm-swatch-13 { background-color: #9b9b9b; }
popover.bilinux-dm-context-popover button.bilinux-osd-item { min-height: 34px; }
popover.bilinux-dm-context-popover label.bilinux-dm-context-title {
  font-size: 12px; font-weight: 600; color: var(--osd-dim);
}
popover.bilinux-osd-popover separator.bilinux-osd-hsep {
  min-height: 1px; margin: 4px 0; background-color: var(--osd-line); background-image: none;
}
entry.bilinux-dm-keyword-entry { min-height: 34px; border-radius: var(--bilinux-radius-md); }
graphicsoffload.bilinux-video { background-color: black; }
overlay.bilinux-player-root:focus { outline: none; }
";

/// How the page is hosted: CLI hides back; a navigation shell supplies it.
pub struct PageOptions {
    pub show_back: bool,
    /// True when the hosting page provides an external header bar (`DetailPage` /
    /// `LivePage`); the in-video top OSD bar stays hidden while windowed and
    /// appears in fullscreen and window-fill.
    pub has_external_header: bool,
    pub title: String,
    pub on_back: Option<Box<dyn Fn()>>,
    /// Top-bar owner row (UP avatar + name, opening their upload list);
    /// `None` (CLI playback) hides the row.
    pub owner_row: Option<OwnerRow>,
    /// Hosting window's toast overlay: `Presenter` watches only this overlay
    /// for `Cover::Toast` so toasts on other windows keep own presentation.
    pub toasts: Option<adw::ToastOverlay>,
}

/// Shell-provided pieces of the top-bar owner row: which owner to show, the
/// shared cover cache for the avatar texture, and the callback opening the
/// UP's upload list.
pub struct OwnerRow {
    pub owner: Option<OwnerRef>,
    pub cache: Rc<CoverCache>,
    pub open: Rc<dyn Fn(i64, String)>,
}

type OnDisplayAspect = Rc<RefCell<Option<Rc<dyn Fn(f64)>>>>;
type OnFileLoaded = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;
type OnChanged = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type OnEof = Rc<RefCell<Option<Rc<dyn Fn(bool)>>>>;
type Toast = Rc<dyn Fn(&str)>;

/// Watch-progress state shared by the page and its VOD event loop / timer.
#[derive(Clone, Default)]
struct ProgressHooks {
    mpris: Rc<RefCell<std::rc::Weak<MprisService>>>,
    navigation: Rc<Cell<(bool, bool)>>,
    reporter: Rc<RefCell<Option<Reporter>>>,
    /// Local loadfile is asynchronous. Seek only after the replacement file loads.
    local_resume: Rc<Cell<Option<f64>>>,
    /// Runs once on the current file's next `FileLoaded` (resume toast).
    on_loaded: OnFileLoaded,
    /// The current VOD file reached `FileLoaded` (reset by `restream`):
    /// `eof-reached` before that belongs to a replaced file.
    loaded: Rc<Cell<bool>>,
    /// End-of-file hook (detail page autoplay): `true` at the end of the
    /// current file, `false` when playback leaves the end.
    on_eof: OnEof,
    /// Holds the end while the seek bar is dragged (run on release).
    eof_gate: Rc<RefCell<EofGate>>,
    /// Near-EOF cache-stall fallback and late real-EOF deduplicator.
    stall_guard: Rc<RefCell<NearEofStallGuard>>,
    on_changed: OnChanged,
    /// CC / AI subtitles (detail page); re-added on every current
    /// `FileLoaded`.
    subtitles: Rc<RefCell<Option<Rc<Subtitles>>>>,
}

impl ProgressHooks {
    fn resume_local_file(&self, player: &Player) {
        if let Some(pos) = self.local_resume.take()
            && player.seek(pos, player::SeekMode::Absolute).is_err()
        {
            tracing::warn!("cannot restore local playback position");
        }
    }
}

/// Projection of `(VideoAspectMode, natural_dar, detail_fill_crop)` onto mpv
/// properties and video-widget geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct EffectiveAspect {
    pub keepaspect: bool,
    /// Value for mpv `video-aspect-override`: `"no"`, `"16:9"`, or `"4:3"`.
    pub aspect_override: &'static str,
    pub panscan: f64,
    /// DAR passed to `VideoView` (`None` when unknown); combined with
    /// `fills_cell` to decide letterbox vs full-cell buffers.
    pub view_dar: Option<f64>,
    /// Whether the picture covers the entire aligned cell (crop-to-fill,
    /// stretch, or `Auto` with `detail-fit` fill crop).
    pub fills_cell: bool,
    /// Explicit DAR override for `VideoArea` (GLArea fallback); `None` uses
    /// the decoded stream's natural dimensions.
    pub override_dar: Option<f64>,
}

pub(crate) fn effective_video_aspect(
    mode: VideoAspectMode,
    natural_dar: Option<f64>,
    detail_fill_crop: bool,
) -> EffectiveAspect {
    let natural = natural_dar.filter(|d| d.is_finite() && *d > 0.0);
    match mode {
        VideoAspectMode::Auto => EffectiveAspect {
            keepaspect: true,
            aspect_override: "no",
            panscan: if detail_fill_crop { 1.0 } else { 0.0 },
            view_dar: natural,
            fills_cell: detail_fill_crop,
            override_dar: None,
        },
        VideoAspectMode::Ratio16x9 => EffectiveAspect {
            keepaspect: true,
            aspect_override: "16:9",
            panscan: 0.0,
            view_dar: Some(16.0 / 9.0),
            fills_cell: false,
            override_dar: Some(16.0 / 9.0),
        },
        VideoAspectMode::Ratio4x3 => EffectiveAspect {
            keepaspect: true,
            aspect_override: "4:3",
            panscan: 0.0,
            view_dar: Some(4.0 / 3.0),
            fills_cell: false,
            override_dar: Some(4.0 / 3.0),
        },
        VideoAspectMode::FillCrop => EffectiveAspect {
            keepaspect: true,
            aspect_override: "no",
            panscan: 1.0,
            view_dar: natural,
            fills_cell: true,
            override_dar: None,
        },
        VideoAspectMode::Stretch => EffectiveAspect {
            keepaspect: false,
            aspect_override: "no",
            panscan: 0.0,
            view_dar: natural,
            fills_cell: true,
            override_dar: None,
        },
    }
}

/// Shared state reconciling the user's temporary OSD aspect mode, natural
/// stream DAR (`PlaybackRestart`), and `detail-fit` crop into mpv + widget
/// state. Main thread only.
struct AspectController {
    player: Arc<Player>,
    vo_host: glib::WeakRef<gtk4::Widget>,
    mode: Cell<VideoAspectMode>,
    natural_dar: Cell<Option<f64>>,
    detail_fill_crop: Cell<bool>,
    last_mpv: Cell<Option<(bool, &'static str, f64)>>,
}

impl AspectController {
    fn new(player: Arc<Player>, vo_host: &gtk4::Widget) -> Rc<Self> {
        Rc::new(Self {
            player,
            vo_host: vo_host.downgrade(),
            mode: Cell::new(VideoAspectMode::Auto),
            natural_dar: Cell::new(None),
            detail_fill_crop: Cell::new(false),
            last_mpv: Cell::new(None),
        })
    }

    fn set_mode(&self, mode: VideoAspectMode) {
        let changed = self.mode.replace(mode) != mode;
        self.apply(changed);
    }

    fn set_natural_dar(&self, dar: Option<f64>) {
        let dar = dar.filter(|d| d.is_finite() && *d > 0.0);
        if self.natural_dar.replace(dar) != dar {
            self.apply(false);
        }
    }

    fn clear_natural_dar(&self) {
        self.natural_dar.set(None);
    }

    fn set_detail_fill_crop(&self, on: bool) {
        if self.detail_fill_crop.replace(on) != on {
            self.apply(false);
        }
    }

    fn apply(&self, force_redraw: bool) {
        let eff = effective_video_aspect(
            self.mode.get(),
            self.natural_dar.get(),
            self.detail_fill_crop.get(),
        );
        let next_mpv = (eff.keepaspect, eff.aspect_override, eff.panscan);
        let prev = self.last_mpv.get();
        let mpv_changed = prev != Some(next_mpv);
        if prev.map(|p| p.1) != Some(eff.aspect_override)
            && let Err(e) = self.player.set_video_aspect_override(eff.aspect_override)
        {
            tracing::debug!(error = %e, aspect = eff.aspect_override, "video-aspect-override");
        }
        if prev.map(|p| p.0) != Some(eff.keepaspect)
            && let Err(e) = self.player.set("keepaspect", eff.keepaspect)
        {
            tracing::debug!(error = %e, keepaspect = eff.keepaspect, "keepaspect");
        }
        if prev.map(|p| p.2) != Some(eff.panscan)
            && let Err(e) = self.player.set("panscan", eff.panscan)
        {
            tracing::debug!(error = %e, panscan = eff.panscan, "panscan");
        }
        self.last_mpv.set(Some(next_mpv));
        let Some(host) = self.vo_host.upgrade() else {
            return;
        };
        if let Some(view) = host.downcast_ref::<VideoView>() {
            view.set_aspect_state(eff.view_dar, eff.fills_cell, force_redraw || mpv_changed);
        } else if let Some(area) = host.downcast_ref::<VideoArea>() {
            area.set_aspect_state(eff.override_dar, eff.keepaspect, eff.panscan > 0.5);
        }
    }
}

/// RAII guard keeping `VideoView`'s render thread / mpv stream alive across a
/// synchronous layout-tree reparent.
pub(crate) struct ReparentGuard {
    view: Option<VideoView>,
    area: Option<VideoArea>,
}

impl Drop for ReparentGuard {
    fn drop(&mut self) {
        if let Some(view) = &self.view {
            view.set_reparenting(false);
        }
        if let Some(area) = &self.area {
            area.set_reparenting(false);
        }
    }
}

#[derive(Clone)]
struct GlFallback {
    local_uri: Option<String>,
    hwdec: String,
    stats: Arc<Stats>,
    danmaku: Option<glib::WeakRef<DanmakuOverlay>>,
    toasts: Option<glib::WeakRef<adw::ToastOverlay>>,
}

#[derive(Clone, Copy)]
struct PlaybackSnapshot {
    position: Option<f64>,
    paused: bool,
}

impl PlaybackSnapshot {
    fn capture(player: &Player) -> Self {
        Self {
            position: player
                .get::<f64>("time-pos")
                .ok()
                .filter(|p| p.is_finite() && *p > 0.0),
            paused: player.get::<bool>("pause").unwrap_or(false),
        }
    }
}

/// Embeddable playback page.
///
/// After `teardown()` every holder of an `Rc<PlayerPage>` must drop its own
/// reference: teardown detaches the page's sources and breaks its internal
/// cycles, but cannot drop the page itself. `PageOptions::on_back` closures
/// must not capture a strong page reference (that cycle teardown cannot
/// break); capture a `Weak` reference instead.
pub struct PlayerPage {
    overlay: gtk4::Overlay,
    controls: Rc<Controls>,
    danmaku: Option<Rc<DanmakuLayer>>,
    vod_events: VodEvents,
    sources: RefCell<Vec<glib::SourceId>>,
    monitor: RefCell<Option<(gdk::Surface, glib::SignalHandlerId)>>,
    torn_down: Cell<bool>,
    player: Arc<Player>,
    session: Option<Rc<RefCell<VodSession>>>,
    live: Option<Rc<LiveDriver>>,
    title_label: gtk4::Label,
    owner: Option<Rc<OwnerChrome>>,
    on_display_aspect: OnDisplayAspect,
    aspect: Rc<AspectController>,
    /// True for in-app pages: `restream` resets aspect mode to the saved
    /// setting; false (CLI) resets to `Auto`.
    reset_aspect_from_settings: Cell<bool>,
    /// Own vs GTK presentation (`--video-path surface`).
    presenter: RefCell<Option<Rc<Presenter>>>,
    already_fell_back: Cell<bool>,
    progress: ProgressHooks,
    /// VOD quality picker (detail page) and its failure toast.
    quality_menu: RefCell<Option<(Rc<QualityMenu>, Toast)>>,
    /// Bumped by every quality switch and `restream`; late playurl results
    /// of an older switch are dropped.
    quality_gen: Cell<u64>,
    selection_listener: RefCell<Option<Rc<dyn Fn()>>>,
    sender_toast: RefCell<Option<Toast>>,
}

impl PlayerPage {
    pub fn new(
        player: Arc<Player>,
        args: &Args,
        stats: &Arc<Stats>,
        source: PageSource,
        opts: PageOptions,
    ) -> Rc<Self> {
        install_css();
        let (mut vod, live) = match source {
            PageSource::Vod(v) => (Some(v), None),
            PageSource::Live(l) => (None, Some(l.session)),
            PageSource::File => (None, None),
        };
        let dm_first = vod.as_mut().and_then(|v| v.dm_first.take());
        let progress = ProgressHooks::default();
        *progress.reporter.borrow_mut() = vod.as_mut().and_then(|v| v.reporter.take());
        // The live danmaku source: the room's long id and the session client.
        let live_dm = live.as_ref().map(|s| (s.client(), s.room().room_id));

        // Danmaku / video paths for this page: the panel setting, unless
        // `BILINUX_DM_RENDER` or `--video-path` override it. Fixed until the
        // page is gone.
        let setting = crate::danmaku_settings::load(&crate::danmaku_settings::settings_path());
        let mut plan = resolve(
            setting.render,
            EnvRender::from_env(),
            args.video_path,
            live.is_some(),
            || {
                let probed = gdk::Display::default()
                    .ok_or_else(|| "no default display".to_owned())
                    .and_then(|d| crate::widgets::video_surface::probe(&d));
                if let Err(e) = &probed {
                    log_surface_fallback(e);
                }
                probed
            },
        );
        let own = plan.own_video;
        let offload = match args.video_path {
            VideoPath::Surface | VideoPath::Offload => {
                match VideoView::new(&player, args.uri.as_deref(), &args.hwdec, stats, own) {
                    Ok(view) => {
                        if vod.is_some() || live.is_some() {
                            // Hold frames until the active VOD / Live stream
                            // reaches playback-restart (`begin_presentation`),
                            // preventing stale or premature frames from being
                            // offloaded across startup or reloads.
                            view.hold_frames();
                        }
                        Some(view)
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "offload video path unavailable");
                        tracing::warn!("falling back to --video-path glarea");
                        // Explains a GTK layer that should have been the
                        // subsurface (libass keeps its own reason).
                        if plan.own_video
                            && plan.dm == DmRender::Overlay
                            && plan.reason != PathReason::LiveNoAss
                        {
                            plan.reason = PathReason::GlAreaFallback;
                        }
                        plan.own_video = false;
                        None
                    }
                }
            }
            VideoPath::GlArea => None,
        };
        // `vod_host` is the video widget (`VideoView` / `VideoArea`) itself
        // rather than the outer `GraphicsOffload` wrapper. Realize is
        // RUN_FIRST, so the widget's class realize initializes the render
        // thread / GL context (and skips `load_once` when `args.uri` is
        // `None`) before our handler starts the VOD / Live stream.
        let (video, vod_host): (gtk4::Widget, gtk4::Widget) = match offload {
            Some(view) => {
                let host = view.clone().upcast();
                stats.set_offload(OffloadState::Unknown);
                // Black background stays off (the default): it needs
                // wp_single_pixel_buffer_manager_v1, which niri lacks, and GTK
                // would silently fall back to compositing. The letterbox bars
                // come from this widget's CSS background instead: it is drawn
                // outside the subsurface node, so GSK damages it correctly
                // when the cell changes (`VideoView` sizes the buffer to the
                // picture only).
                let video = gtk4::GraphicsOffload::builder()
                    .child(&view)
                    .enabled(gtk4::GraphicsOffloadEnabled::Enabled)
                    .css_classes(["bilinux-video"])
                    .hexpand(true)
                    .vexpand(true)
                    .build()
                    .upcast();
                (video, host)
            }
            None => {
                stats.set_offload(OffloadState::No);
                let area: gtk4::Widget =
                    VideoArea::new(&player, args.uri.as_deref(), &args.hwdec, stats).upcast();
                (area.clone(), area)
            }
        };
        let initial = match (&vod, &live) {
            (Some(v), _) => v.quality_line.clone(),
            (None, Some(l)) => l.status_text(l.initial_state()),
            (None, None) => String::new(),
        };
        let label = gtk4::Label::builder()
            .label(&initial)
            .can_target(false)
            .css_classes(["bilinux-osd-dim"])
            .build();
        let quality = Rc::new(RefCell::new(match (&vod, &live) {
            (Some(v), _) => v.quality_line.clone(),
            (None, Some(_)) => initial.clone(),
            (None, None) => String::new(),
        }));

        let overlay = gtk4::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_focusable(true);
        overlay.add_css_class("bilinux-player-root");
        overlay.set_child(Some(&video));

        // The danmaku overlay must sit below the OSD, so it is added before
        // the top panel; the danmaku layer is attached once it exists.
        tracing::info!(
            requested = ?plan.requested,
            env = ?plan.env,
            dm = ?plan.dm,
            own_video = plan.own_video,
            reason = ?plan.reason,
            "danmaku render plan"
        );
        let dm_overlay = (plan.dm == DmRender::Overlay
            && (args.dm_file.is_some() || vod.is_some() || live.is_some()))
        .then(|| {
            let w = DanmakuOverlay::new(&vod_host, stats);
            overlay.add_overlay(&w);
            w
        });

        let on_back = opts.on_back.map(|f| Rc::from(f) as Rc<dyn Fn()>);
        let (chrome, title, owner) =
            build_top_chrome(opts.show_back, &opts.title, opts.owner_row.as_ref(), &label);
        let back_btn = chrome.back_btn.clone();
        overlay.add_overlay(&chrome.top);

        let session = vod.as_ref().map(|v| Rc::clone(&v.session));
        let controls = Controls::attach(
            &overlay,
            &video,
            chrome,
            Arc::clone(&player),
            Rc::clone(&quality),
            match live {
                Some(_) => ControlsMode::Live,
                None => ControlsMode::Vod(session.clone()),
            },
            opts.has_external_header,
        );
        controls.set_on_back(on_back.clone());
        if let Some(back) = back_btn {
            let weak = Rc::downgrade(&controls);
            back.connect_clicked(move |_| {
                if let Some(controls) = weak.upgrade() {
                    controls.go_back();
                }
            });
        }
        if on_back.is_some() {
            let mouse_back = gtk4::GestureClick::new();
            mouse_back.set_button(8);
            let weak = Rc::downgrade(&controls);
            mouse_back.connect_pressed(move |_, _, _, _| {
                if let Some(controls) = weak.upgrade() {
                    controls.go_back();
                }
            });
            overlay.add_controller(mouse_back);
        }
        let live = live.map(|s| LiveDriver::new(Arc::clone(&player), s, Rc::clone(&controls)));
        if let Some(driver) = &live {
            let driver = Rc::downgrade(driver);
            let weak_controls = Rc::downgrade(&controls);
            controls.set_on_live_refresh(Some(Rc::new(move || {
                if let (Some(controls), Some(driver)) = (weak_controls.upgrade(), driver.upgrade())
                {
                    controls.resume_if_paused_for_refresh();
                    driver.retry();
                }
            })));
        }

        let danmaku = match (live_dm, &args.dm_file, vod.as_ref()) {
            (Some((client, room_id)), _, _) => Some(DanmakuLayer::new(
                Arc::clone(&player),
                Arc::clone(stats),
                DanmakuSource::Live { client, room_id },
                plan.clone(),
            )),
            (None, Some(path), _) => match crate::danmaku_layer::load_fixture(path) {
                Ok(items) => {
                    tracing::info!(n = items.len(), "loaded danmaku fixture");
                    Some(DanmakuLayer::new(
                        Arc::clone(&player),
                        Arc::clone(stats),
                        DanmakuSource::File(items),
                        plan.clone(),
                    ))
                }
                Err(e) => {
                    tracing::error!(error = %e, "cannot load --dm-file");
                    None
                }
            },
            (None, None, Some(v)) => {
                let s = v.session.borrow();
                Some(DanmakuLayer::new(
                    Arc::clone(&player),
                    Arc::clone(stats),
                    DanmakuSource::Network {
                        client: s.client(),
                        cid: s.cid(),
                    },
                    plan.clone(),
                ))
            }
            (None, None, None) => None,
        };
        let aspect = AspectController::new(Arc::clone(&player), &vod_host);
        if let Some(dm) = &danmaku {
            controls.set_danmaku(Rc::clone(dm));
            if let Some(editor) = controls.block_editor() {
                // Right-click on a VOD danmaku: one hit test per click. The
                // picture rectangle comes from the video widget, so this
                // works on every danmaku path (libass included).
                let menu = DanmakuMenu::new(editor);
                let dm = Rc::downgrade(dm);
                let aspect = Rc::downgrade(&aspect);
                controls.set_on_context(Some(Rc::new(move |overlay, x, y| {
                    let (Some(dm), Some(host)) = (
                        dm.upgrade(),
                        aspect.upgrade().and_then(|a| a.vo_host.upgrade()),
                    ) else {
                        return false;
                    };
                    let Some(pic) = crate::widgets::danmaku_overlay::frame_in(
                        &host,
                        overlay,
                        dm.cover_letterbox_active(),
                    ) else {
                        return false;
                    };
                    match dm.hit_test(pic, x, y) {
                        Some(item) => {
                            menu.show(overlay, x, y, item);
                            true
                        }
                        None => false,
                    }
                })));
            }
            if let Some(w) = &dm_overlay {
                dm.attach_overlay(w);
            }
            if let Some(v) = &vod {
                dm.set_start_pos(v.session.borrow().last_pos);
            }
            if let Some(first) = dm_first {
                dm.adopt_first(first);
            }
        }

        let mut sources = Vec::new();
        if stats.enabled() {
            sources.extend(stats.start_reporter(&player));
        }

        // Own vs GTK presentation: GTK content over the video (OSD, toasts on
        // this window's overlay) switches to GTK presentation while shown.
        let presenter = vod_host
            .downcast_ref::<VideoView>()
            .and_then(|view| Presenter::new(view, dm_overlay.as_ref(), opts.toasts.as_ref()));
        if let Some(p) = &presenter {
            let osd = Rc::downgrade(p);
            controls.on_osd_visible(move |visible| {
                if let Some(p) = osd.upgrade() {
                    p.set_cover(Cover::Osd, visible);
                }
            });
        }

        let on_display_aspect: OnDisplayAspect = Rc::new(RefCell::new(None));
        // Always subscribe: the CLI local-file path (no VOD, no danmaku) also
        // relies on FileLoaded / PlaybackRestart to open the offload view's
        // presentation (`kick_vo_present`); without it every frame is dropped.
        if let Some(vod) = &vod {
            let session = Rc::clone(&vod.session);
            let player = Arc::clone(&player);
            let progress = progress.clone();
            // Fire once only: synchronous layout reparent re-realizes
            // `vod_host` and must not reload the active stream.
            let started = Cell::new(false);
            vod_host.connect_realize(move |_| {
                if started.replace(true) {
                    return;
                }
                if let Err(e) = load_vod_stream(&player, &session, &progress) {
                    tracing::error!(error = %e, "cannot start vod stream");
                }
            });
        }
        if let Some(live) = &live {
            // Same realize order as VOD: widget realize initializes the render
            // thread / GL context first (RUN_FIRST). Weak: the handler lives on
            // a widget the driver (through `Controls`) keeps alive.
            let live = Rc::downgrade(live);
            let started = Cell::new(false);
            vod_host.connect_realize(move |_| {
                if started.replace(true) {
                    return;
                }
                if let Some(live) = live.upgrade() {
                    live.start();
                }
            });
        }
        let vod_events = bind_playback(
            &player,
            &label,
            Rc::clone(&quality),
            vod,
            live.clone(),
            danmaku.as_ref().map(Rc::clone),
            Arc::clone(stats),
            &mut sources,
            Rc::clone(&on_display_aspect),
            Rc::clone(&aspect),
            progress.clone(),
            Rc::downgrade(&controls),
        );

        if let Some(session) = &session {
            // End reached mid-drag: handled on release if still at the end
            // (one property read per release, nothing periodic).
            let progress = progress.clone();
            let player = Arc::clone(&player);
            let session = Rc::clone(session);
            controls.set_on_drag(Some(Rc::new(move |event| {
                on_vod_drag(event, &player, &session, &progress);
            })));
        }

        let page = Rc::new(Self {
            overlay,
            controls,
            danmaku,
            vod_events,
            sources: RefCell::new(sources),
            monitor: RefCell::new(None),
            torn_down: Cell::new(false),
            player,
            session,
            live,
            title_label: title,
            owner,
            on_display_aspect,
            aspect,
            reset_aspect_from_settings: Cell::new(false),
            presenter: RefCell::new(presenter),
            already_fell_back: Cell::new(false),
            progress,
            quality_menu: RefCell::new(None),
            quality_gen: Cell::new(0),
            selection_listener: RefCell::new(None),
            sender_toast: RefCell::new(None),
        });
        if let Some(view) = vod_host.downcast_ref::<VideoView>() {
            let weak = Rc::downgrade(&page);
            let fallback = GlFallback {
                local_uri: if page.session.is_none() && page.live.is_none() {
                    args.uri.clone()
                } else {
                    None
                },
                hwdec: args.hwdec.clone(),
                stats: Arc::clone(stats),
                danmaku: dm_overlay.as_ref().map(|w| w.downgrade()),
                toasts: opts.toasts.as_ref().map(|w| w.downgrade()),
            };
            view.set_on_fatal_error(Some(Rc::new(move |_reason| {
                // Leave mailbox/Wayland dispatch before unparenting its widget.
                let weak = weak.clone();
                let fallback = fallback.clone();
                glib::idle_add_local_once(move || {
                    if let Some(page) = weak.upgrade() {
                        page.fall_back_to_gl(fallback);
                    }
                });
            })));
        }
        if page.danmaku.is_some() {
            let page_weak = Rc::downgrade(&page);
            page.overlay.connect_map(move |w| {
                let Some(page) = page_weak.upgrade() else {
                    return;
                };
                let Some(surface) = w.native().and_then(|n| n.surface()) else {
                    return;
                };
                if let Some(monitor) = surface.display().monitor_at_surface(&surface)
                    && let Some(dm) = &page.danmaku
                {
                    dm.set_display_hz(monitor.refresh_rate() as f64 / 1000.0);
                }
                if page.monitor.borrow().is_some() {
                    return;
                }
                let page_weak = Rc::downgrade(&page);
                let id = surface.connect_enter_monitor(move |_, monitor| {
                    if let Some(page) = page_weak.upgrade()
                        && let Some(dm) = &page.danmaku
                    {
                        dm.set_display_hz(monitor.refresh_rate() as f64 / 1000.0);
                    }
                });
                *page.monitor.borrow_mut() = Some((surface, id));
            });
        }
        let weak = Rc::downgrade(&page);
        *page.progress.on_changed.borrow_mut() = Some(Rc::new(move || {
            if let Some(page) = weak.upgrade() {
                page.sync_media_state();
            }
        }));
        if let Some(session) = &page.session {
            let session = session.borrow();
            page.controls
                .heatmap
                .set_target(session.client(), session.heatmap_target());
            page.controls
                .seek_preview
                .set_target(session.client(), session.heatmap_target());
        }
        page
    }

    fn fall_back_to_gl(self: &Rc<Self>, fallback: GlFallback) {
        if self.torn_down.get() || self.already_fell_back.replace(true) {
            return;
        }
        let saved = PlaybackSnapshot::capture(&self.player);
        tracing::warn!("video dmabuf presentation failed; switching to GLArea");
        if let Some(presenter) = self.presenter.take() {
            presenter.teardown();
        }
        // This removal is permanent, even if a layout guard is active.
        if let Some(view) = self.video_view() {
            view.set_reparenting(false);
        }
        // Unparenting synchronously unrealizes VideoView, stops playback and
        // joins the render thread. mpv permits only one render context.
        self.overlay.set_child(None::<&gtk4::Widget>);
        let area = VideoArea::new(
            &self.player,
            fallback.local_uri.as_deref(),
            &fallback.hwdec,
            &fallback.stats,
        );
        self.aspect.vo_host.set(Some(area.upcast_ref()));
        fallback.stats.set_offload(OffloadState::No);
        self.controls.set_video_widget(area.upcast_ref());
        if let Some(dm) = fallback.danmaku.and_then(|w| w.upgrade()) {
            dm.set_video_widget(area.upcast_ref());
        }
        self.aspect.apply(false);

        // RUN_FIRST initializes the new context (and starts a local file)
        // before this handler. Register before set_child, which may realize
        // synchronously. A later layout reparent must not restart playback.
        let weak = Rc::downgrade(self);
        let pending = Cell::new(Some(saved));
        area.connect_realize(move |_| {
            if let Some(saved) = pending.take()
                && let Some(page) = weak.upgrade()
                && !page.torn_down.get()
            {
                page.resume_after_fallback(saved);
            }
        });
        self.overlay.set_child(Some(&area));

        let toasts = fallback
            .toasts
            .and_then(|w| w.upgrade())
            .unwrap_or_else(|| {
                // Standalone CLI windows have no enclosing toast overlay.
                let toasts = adw::ToastOverlay::new();
                toasts.set_can_target(false);
                self.overlay.add_overlay(&toasts);
                toasts
            });
        crate::toasts::show(&toasts, "硬件零拷贝渲染失败，已自动切换至兼容渲染路径");
    }

    fn resume_after_fallback(&self, saved: PlaybackSnapshot) {
        if let Some(session) = &self.session {
            if session.borrow().is_failed() {
                return;
            }
            if let Some(pos) = saved.position {
                session.borrow_mut().last_pos = pos;
            }
            if load_vod_stream(&self.player, session, &self.progress).is_err() {
                tracing::warn!("cannot reload VOD after switching to GLArea");
                return;
            }
        } else if let Some(live) = &self.live {
            live.start();
        } else {
            self.progress.local_resume.set(saved.position);
        }
        if self.player.set_pause(saved.paused).is_err() {
            tracing::warn!("cannot restore pause state after switching to GLArea");
        }
    }

    pub fn park_focus(&self) {
        self.overlay.set_focusable(true);
        self.overlay.grab_focus();
    }

    pub fn editable_focused(&self) -> bool {
        self.controls.editable_focused()
    }

    pub fn set_on_selection_changed(&self, listener: Rc<dyn Fn()>) {
        *self.selection_listener.borrow_mut() = Some(listener);
    }

    fn sync_media_state(&self) {
        if self.torn_down.get() {
            return;
        }
        if let Some(session) = &self.session {
            let session = session.borrow();
            self.controls
                .heatmap
                .set_target(session.client(), session.heatmap_target());
            self.controls
                .seek_preview
                .set_target(session.client(), session.heatmap_target());
            if session.is_failed() {
                self.controls.heatmap.file_pending();
                self.controls.seek_preview.file_pending();
            }
            self.controls.set_quality(session.quality_line());
            self.controls.set_playback_mode_available(
                session.allows_autoplay(),
                session.playback_mode_unavailable_reason(),
            );
            if let Some((menu, _)) = self.quality_menu.borrow().as_ref() {
                menu.popdown();
                menu.set_options(session.quality_menu_options(), session.qn());
            }
            if session.is_failed() {
                self.progress.reporter.borrow_mut().take();
                if let Some(dm) = &self.danmaku {
                    dm.set_playing(false);
                }
            } else if let Some(extent) = session.playback_extent()
                && let Some(reporter) = self.progress.reporter.borrow_mut().as_mut()
            {
                reporter.set_extent(extent);
            }
        }
        let listener = self.selection_listener.borrow().clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    pub fn widget(&self) -> &gtk4::Widget {
        self.overlay.upcast_ref()
    }

    #[cfg(test)]
    pub(crate) fn test_session(&self) -> Rc<RefCell<VodSession>> {
        self.session.as_ref().expect("VOD session").clone()
    }

    #[cfg(test)]
    pub(crate) fn test_reload_current(&self) {
        load_vod_stream(
            &self.player,
            self.session.as_ref().expect("session"),
            &self.progress,
        )
        .expect("reload current source");
    }

    #[cfg(test)]
    pub(crate) fn test_subtitles(&self) -> Rc<Subtitles> {
        self.progress
            .subtitles
            .borrow()
            .as_ref()
            .expect("subtitles")
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn test_has_sender(&self) -> bool {
        self.controls.test_has_sender()
    }

    #[cfg(test)]
    pub(crate) fn test_danmaku_sender(&self) -> Option<Rc<crate::danmaku_send::DanmakuSender>> {
        self.controls.test_sender()
    }

    #[cfg(test)]
    pub(crate) fn test_assert_binding(&self, pgc: bool, expect_sender: bool, mode_available: bool) {
        assert_eq!(self.controls.test_has_sender(), expect_sender);
        if let Some(available) = self.controls.test_mode_available() {
            assert_eq!(available, mode_available);
        }
        if pgc {
            assert!(self.progress.reporter.borrow().is_none());
            if let Some(owner) = &self.owner {
                assert_eq!(owner.mid.get(), 0);
                assert!(!owner.widget.property::<bool>("visible"));
                assert!(owner.request_url.borrow().is_none());
            }
            if let Some(subs) = self.progress.subtitles.borrow().as_ref() {
                assert!(subs.menu_options().is_empty());
                assert!(!subs.toggle());
            }
        } else {
            let owner = self.owner.as_ref().expect("app owner hooks survive");
            assert!(owner.mid.get() > 0);
            assert!(owner.widget.property::<bool>("visible"));
        }
    }

    fn video_area(&self) -> Option<VideoArea> {
        self.aspect.vo_host.upgrade().and_downcast::<VideoArea>()
    }

    fn video_view(&self) -> Option<VideoView> {
        self.aspect.vo_host.upgrade().and_downcast::<VideoView>()
    }

    pub fn on_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        self.controls.on_key(key, mods)
    }

    pub fn on_key_released(&self, key: gdk::Key, mods: gdk::ModifierType) {
        self.controls.on_key_released(key, mods);
    }

    pub fn cancel_hold_speed(&self) {
        self.controls.clear_hold_speed();
    }

    pub fn on_capture_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        self.controls.on_capture_key(key, mods)
    }

    pub(crate) fn bind_mpris(&self, service: &Rc<MprisService>) {
        self.progress.mpris.replace(Rc::downgrade(service));
        let (prev, next) = self.progress.navigation.get();
        service.navigation(prev, next);
        service.refresh(&self.player);
    }

    pub(crate) fn live_title(&self, title: &str) {
        if let Some(service) = self.progress.mpris.borrow().upgrade() {
            service.live_title(title);
        }
    }

    pub(crate) fn media_position(&self) -> f64 {
        self.player.get("time-pos").unwrap_or(0.0)
    }

    pub(crate) fn media_command(&self, command: Command) {
        if self.torn_down.get() {
            return;
        }
        match command {
            Command::Play | Command::PlayPause | Command::Pause | Command::Stop => {
                let paused = self.player.get::<bool>("pause").unwrap_or(false);
                let eof =
                    self.live.is_none() && self.player.get::<bool>("eof-reached").unwrap_or(false);
                let play =
                    command == Command::Play || (command == Command::PlayPause && (paused || eof));
                if play && eof {
                    self.restart_from_zero();
                } else if play == paused {
                    self.toggle_pause();
                }
                if command == Command::Stop && self.live.is_none() {
                    self.seek_to(0.0);
                }
            }
            Command::Step(next) => self.controls.trigger_episode_step(next),
            Command::SeekTo(pos) => self.seek_to(pos as f64 / 1_000_000.0),
            Command::Rate(rate) => self.controls.apply_media_rate(rate),
            Command::Volume(volume) => {
                if self.player.set_volume(volume * 100.0).is_ok() && volume > 0.0 {
                    let _ = self.player.set_mute(false);
                }
            }
            Command::Quit | Command::Raise | Command::Fullscreen(_) => {}
        }
    }

    pub fn toggle_pause(&self) {
        self.controls.toggle_pause();
    }

    /// Whether the current VOD file is loaded and mpv reports `eof-reached`.
    pub fn is_at_eof(&self) -> bool {
        !self.torn_down.get()
            && self.progress.loaded.get()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.borrow().is_loaded())
            && self.player.get::<bool>("eof-reached").unwrap_or(false)
    }

    pub fn set_watching_count(&self, text: Option<&str>) {
        if !self.torn_down.get() {
            self.controls.set_watching_count(text);
        }
    }

    /// Whether the user explicitly paused playback (`Controls::is_paused`).
    pub fn is_user_paused(&self) -> bool {
        self.controls.is_paused()
    }

    /// Forward user pause toggles (`true` paused, `false` playing).
    pub fn set_on_user_pause(&self, f: Option<Rc<dyn Fn(bool)>>) {
        if f.is_none() || !self.torn_down.get() {
            self.controls.set_on_user_pause(f);
        }
    }

    /// Ensure playback stays paused after a switch when the user pressed pause
    /// while the switch request was in flight.
    pub fn ensure_paused(&self) {
        if !self.torn_down.get() {
            self.controls.ensure_paused("switch-user-pause");
        }
    }

    pub(crate) fn bind_expansion(&self, window: gtk4::Window, callback: Rc<dyn Fn(bool)>) {
        self.controls.bind_expansion(window, callback);
    }

    pub(crate) fn reset_window_fill(&self) {
        self.controls.reset_window_fill();
    }

    pub fn set_on_fit(&self, f: Rc<dyn Fn(bool) -> bool>) {
        self.controls.set_on_fit(f);
    }

    /// `q` / `w` / `e` handler (VOD only; see `Controls::on_key`).
    pub fn set_on_interact_key(&self, f: Option<crate::controls::InteractKeyHandler>) {
        self.controls.set_on_interact_key(f);
    }

    pub fn set_on_episode_step(&self, f: Option<crate::controls::EpisodeStepHook>) {
        if !self.torn_down.get() {
            self.controls.set_on_episode_step(f);
        }
    }

    pub fn set_episode_nav(&self, nav: &crate::controls::EpisodeNavView) {
        if !self.torn_down.get() {
            self.controls.set_episode_nav(nav);
            self.progress
                .navigation
                .set((nav.prev_enabled, nav.next_enabled));
            if let Some(service) = self.progress.mpris.borrow().upgrade() {
                service.navigation(nav.prev_enabled, nav.next_enabled);
            }
        }
    }

    pub fn set_chapters_cache(&self, cache: Rc<crate::cover_cache::CoverCache>) {
        if !self.torn_down.get() {
            self.controls.set_chapters_cache(cache);
        }
    }

    pub fn install_chapters(&self, chapters: Vec<bili_api::VideoChapter>) {
        if !self.torn_down.get() {
            self.controls.set_chapters(chapters);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_has_chapters(&self) -> bool {
        self.controls.test_has_chapters()
    }

    pub fn set_fit_toggle(&self, on: bool) {
        self.controls.set_fit_toggle(on);
    }

    pub fn clear_fit_toggle(&self) {
        self.controls.clear_fit_toggle();
    }

    pub fn set_fit_visible(&self, visible: bool) {
        self.controls.set_fit_visible(visible);
    }

    pub fn hide_osd_now(&self) {
        self.controls.hide_now();
    }

    pub fn set_on_display_aspect(&self, f: Rc<dyn Fn(f64)>) {
        *self.on_display_aspect.borrow_mut() = Some(f);
    }

    pub fn set_on_cell_resized(&self, f: Rc<dyn Fn(bool)>) {
        if let Some(view) = self.video_view() {
            view.set_on_cell_resized(f);
        } else if let Some(area) = self.video_area() {
            area.set_cell_resize_hook(Some(f));
        }
    }

    /// One-shot callback on the video view's next allocation. False when
    /// there is no `VideoView` (GtkGLArea fallback); the caller then runs
    /// its work without waiting.
    pub fn set_on_next_allocate(&self, f: Rc<dyn Fn()>) -> bool {
        match self.video_view() {
            Some(view) => {
                view.set_on_next_allocate(f);
                true
            }
            None => false,
        }
    }

    pub fn clear_on_next_allocate(&self) {
        if let Some(view) = self.video_view() {
            view.clear_on_next_allocate();
        }
    }

    /// Queue a layout pass on `VideoView` when mapped so a registered
    /// `set_on_next_allocate` callback is guaranteed to fire on the next frame
    /// clock tick even when `width_request` already settled on an earlier frame.
    pub fn queue_video_allocate(&self) -> bool {
        let Some(view) = self.video_view() else {
            return false;
        };
        if !view.is_mapped() {
            return false;
        }
        view.queue_allocate();
        true
    }

    /// Defer `VideoView`'s `render.resize` during a smooth external layout
    /// transition (such as `VerticalTabBar` expand/collapse) so Wayland
    /// viewport scaling handles intermediate frames without reallocating dmabuf
    /// slots; releasing deferral synchronizes buffer size once.
    pub fn set_video_resize_deferred(&self, deferred: bool) {
        if let Some(view) = self.video_view() {
            view.set_resize_deferred(deferred);
        }
    }

    pub fn clear_on_cell_resized(&self) {
        if let Some(view) = self.video_view() {
            view.clear_on_cell_resized();
        } else if let Some(area) = self.video_area() {
            area.set_cell_resize_hook(None);
        }
    }

    /// Natural picture DAR from mpv `video-dec-params` (fallback
    /// `video-params`). Ignores temporary `video-aspect-override`. None before
    /// a frame. Does not assume 16:9.
    pub fn video_display_aspect(&self) -> Option<f64> {
        read_natural_display_aspect(&self.player)
    }

    /// While fit is locked the cell is the picture's DAR give or take a
    /// grid step; `panscan=1` crops that pixel instead of letterboxing it
    /// (keepaspect stays on, so nothing stretches). Active only when the
    /// temporary aspect mode is `Auto`; stored otherwise so returning to
    /// `Auto` restores it immediately.
    pub fn set_fill_crop(&self, on: bool) {
        self.aspect.set_detail_fill_crop(on);
    }

    /// Install the 5-mode video aspect / scaling picker in the OSD 「更多」
    /// menu and apply `initial` immediately. When `reset_from_settings` is
    /// true (in-app pages), `restream` resets to `playback_mode::settings().aspect`;
    /// otherwise (CLI) `restream` resets to `VideoAspectMode::Auto`.
    pub fn add_aspect_menu(self: &Rc<Self>, initial: VideoAspectMode, reset_from_settings: bool) {
        if self.torn_down.get() {
            return;
        }
        self.reset_aspect_from_settings.set(reset_from_settings);
        self.aspect.set_mode(initial);
        let weak = Rc::downgrade(self);
        self.controls.add_aspect_menu(
            initial,
            Rc::new(move |mode| {
                if let Some(page) = weak.upgrade()
                    && !page.torn_down.get()
                {
                    page.aspect.set_mode(mode);
                }
            }),
        );
    }

    /// Guard a synchronous reparent of `self.widget()` into a rebuilt layout
    /// tree: closes open OSD popovers and keeps the render thread / mpv stream
    /// alive across `unparent` → `append`.
    pub(crate) fn begin_reparent(&self) -> ReparentGuard {
        self.controls.close_all_popovers();
        let view = self.video_view();
        if let Some(view) = &view {
            view.set_reparenting(true);
        }
        let area = self.video_area();
        if let Some(area) = &area {
            area.set_reparenting(true);
        }
        ReparentGuard { view, area }
    }

    #[cfg(test)]
    pub(crate) fn test_aspect_mode(&self) -> VideoAspectMode {
        self.aspect.mode.get()
    }

    #[cfg(test)]
    pub(crate) fn test_set_aspect_mode(&self, mode: VideoAspectMode) {
        self.aspect.set_mode(mode);
        self.controls.set_aspect_mode(mode);
    }

    #[cfg(test)]
    pub(crate) fn test_emit_display_aspect(&self, dar: f64) {
        self.aspect.set_natural_dar(Some(dar));
        let cb = self.on_display_aspect.borrow().clone();
        if let Some(cb) = cb {
            cb(dar);
        }
    }

    /// Replace the VOD session and load the new stream on the same mpv
    /// core. Danmaku follows the new cid. Does not reparent the video widget.
    /// The old cid's last heartbeat goes out before its session is replaced.
    /// `true` when a new `loadfile` went out (the old file is replaced).
    pub fn restream(&self, prepared: crate::vod::PreparedVod) -> bool {
        if self.torn_down.get() {
            return false;
        }
        let Some(session) = &self.session else {
            return false;
        };
        self.finish_report();
        if let Some(service) = self.progress.mpris.borrow().upgrade() {
            service.restream(Track::vod(&prepared));
        }
        self.aspect.clear_natural_dar();
        let next_aspect = if self.reset_aspect_from_settings.get() {
            playback_mode::settings().aspect
        } else {
            VideoAspectMode::Auto
        };
        self.aspect.set_mode(next_aspect);
        self.controls.set_aspect_mode(next_aspect);
        *self.progress.reporter.borrow_mut() = Reporter::for_prepared(&prepared);
        *self.progress.on_loaded.borrow_mut() = None;
        self.progress.loaded.set(false);
        self.progress.eof_gate.borrow_mut().reset();
        self.progress.stall_guard.borrow_mut().reset();
        self.controls.cancel_drag_seek();
        self.title_label.set_label(&prepared.content.title());
        self.controls.set_quality(prepared.quality_line);
        if let Some(owner) = &self.owner {
            owner.apply(prepared.owner.as_ref());
        }
        let cid = prepared.session.cid();
        let sender_aid = match &prepared.content {
            VodContent::Archive(info) => Some(info.aid),
            VodContent::Pgc { .. } if prepared.progress => {
                prepared.content.pgc_target().map(|t| t.aid())
            }
            VodContent::Pgc { .. } => None,
        };
        if let Some(aid) = sender_aid.filter(|&aid| aid > 0)
            && self.danmaku.as_ref().is_some_and(|d| d.client().is_some())
            && let Some(toast) = self.sender_toast.borrow().clone()
        {
            self.controls
                .add_danmaku_sender(prepared.session.client(), toast);
            self.controls
                .set_danmaku_target(aid, cid, prepared.dm_rights.clone());
        } else {
            self.controls.clear_danmaku_sender();
        }
        // A quality switch still in flight belonged to the old stream.
        self.quality_gen.set(self.quality_gen.get().wrapping_add(1));
        let menu = self
            .quality_menu
            .borrow()
            .as_ref()
            .map(|(m, _)| Rc::clone(m));
        if let Some(menu) = menu {
            menu.set_options(
                prepared.session.quality_menu_options(),
                prepared.session.qn(),
            );
        }
        self.controls.heatmap.file_pending();
        self.controls.seek_preview.file_pending();
        self.controls
            .heatmap
            .set_target(prepared.session.client(), prepared.session.heatmap_target());
        self.controls
            .seek_preview
            .set_target(prepared.session.client(), prepared.session.heatmap_target());
        *session.borrow_mut() = prepared.session;
        self.controls.set_chapters(prepared.chapters);
        self.sync_playback_mode();
        if let Some(dm) = &self.danmaku {
            dm.reset_cid(cid);
            dm.set_start_pos(session.borrow().last_pos);
        }
        // After `reset_cid`: a subtitle-band change re-lays out the (now
        // empty) store instead of the old part's comments.
        let subs = self.progress.subtitles.borrow().clone();
        if let Some(subs) = subs {
            subs.reset(cid, prepared.subtitles);
        }
        if let Some(dm) = &self.danmaku
            && let Some(first) = prepared.dm_first
        {
            dm.adopt_first(first);
        }
        match load_vod_stream(&self.player, session, &self.progress) {
            Ok(loaded) => loaded,
            Err(e) => {
                tracing::error!(error = %e, "cannot restream vod");
                false
            }
        }
    }

    /// Subscribe to concurrent and cumulative viewer counts when a live danmaku layer exists.
    pub fn live_audience(&self) -> Option<tokio::sync::watch::Receiver<bili_live::LiveAudience>> {
        self.danmaku.as_ref()?.live_audience()
    }

    /// Live state changes (loading, playing, reconnecting, offline,
    /// failed). No-op on VOD / file pages.
    pub fn set_on_live_state(&self, f: Rc<dyn Fn(LiveState)>) {
        if let Some(live) = &self.live {
            live.set_on_state(f);
        }
    }

    /// Live chat list consumers, danmaku and Super Chat (see
    /// `DanmakuLayer::set_live_chat_sink`). No-op without a live danmaku
    /// layer.
    pub fn set_live_chat_sink(
        &self,
        sinks: Option<(
            crate::danmaku_layer::LiveChatSink,
            crate::danmaku_layer::LiveScSink,
        )>,
    ) {
        if self.torn_down.get() {
            return;
        }
        if let Some(dm) = &self.danmaku {
            dm.set_live_chat_sink(sinks);
        }
    }

    /// Control-bar danmaku entry (live page with a live danmaku layer)
    /// posting to room `room_id` (the long id) as `client`'s session;
    /// `toast` reports results. Call once per page.
    pub fn add_live_danmaku_sender(
        &self,
        client: bili_api::Client,
        room_id: u64,
        toast: Rc<dyn Fn(&str)>,
    ) {
        if self.torn_down.get() || self.danmaku.as_ref().is_none_or(|d| !d.is_live()) {
            return;
        }
        self.controls.add_danmaku_sender(client, toast);
        self.controls.set_live_danmaku_target(room_id);
    }

    /// Manual live retry (after the final failure or while offline).
    pub fn live_retry(&self) {
        if !self.torn_down.get()
            && let Some(live) = &self.live
        {
            live.retry();
        }
    }

    /// `f` runs once on the current stream's next `FileLoaded` (VOD only);
    /// replaces a callback still pending. `restream` drops a pending one.
    pub fn on_next_file_loaded(&self, f: Box<dyn FnOnce()>) {
        if !self.torn_down.get() {
            *self.progress.on_loaded.borrow_mut() = Some(f);
        }
    }

    /// `f(true)` when the current VOD file reaches its end (after the
    /// watch-progress end beat went out), `f(false)` when playback leaves
    /// the end again. Replaces a previous hook; teardown drops it.
    pub fn set_on_eof(&self, f: Option<Rc<dyn Fn(bool)>>) {
        if !self.torn_down.get() {
            *self.progress.on_eof.borrow_mut() = f;
        }
    }

    /// Replay the current file from 0 without showing the OSD (loop).
    pub fn restart_from_zero(&self) {
        if !self.torn_down.get() {
            self.controls.restart_from_zero();
        }
    }

    /// Unpause after an autoplay switch: `keep-open` left `pause=yes` at
    /// the old file's end and it carries into the new `loadfile`. Call only
    /// after `restream` returned `true`, or it unpauses the old file.
    pub fn resume_playing(&self) {
        if !self.torn_down.get() {
            self.controls.unpause("autoplay");
        }
    }

    pub(crate) fn allows_autoplay(&self) -> bool {
        !self.torn_down.get()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.borrow().allows_autoplay())
    }

    pub(crate) fn vod_access(&self) -> Option<bili_api::pgc::Access> {
        self.session.as_ref().and_then(|s| s.borrow().access())
    }

    pub(crate) fn sync_playback_mode(&self) {
        if self.torn_down.get() {
            return;
        }
        if let Some(session) = &self.session {
            let session = session.borrow();
            self.controls.set_playback_mode_available(
                session.allows_autoplay(),
                session.playback_mode_unavailable_reason(),
            );
        }
    }

    /// Control-bar playback-mode picker (detail page).
    pub fn add_playback_mode_menu(&self) {
        if !self.torn_down.get() {
            self.controls.add_playback_mode_menu();
            self.sync_playback_mode();
        }
    }

    #[cfg(test)]
    pub(crate) fn test_mode_available(&self) -> Option<bool> {
        self.controls.test_mode_available()
    }

    #[cfg(test)]
    pub(crate) fn test_mode_tooltip(&self) -> Option<String> {
        self.controls.test_mode_tooltip()
    }

    #[cfg(test)]
    pub(crate) fn test_select_mode(&self, mode: crate::playback_mode::PlaybackMode) {
        self.controls.test_select_mode(mode);
    }

    #[cfg(test)]
    pub(crate) fn test_has_reporter(&self) -> bool {
        self.progress.reporter.borrow().is_some()
    }

    #[cfg(test)]
    pub(crate) fn test_reporter_extent(&self) -> Option<crate::watch_progress::PlaybackExtent> {
        self.progress
            .reporter
            .borrow()
            .as_ref()
            .map(Reporter::extent)
    }

    #[cfg(test)]
    pub(crate) fn test_sample_now(&self, pos: f64, paused: bool, stalled: bool, eof: bool) {
        let Some(session) = &self.session else {
            return;
        };
        session.borrow_mut().last_pos = pos;
        let beat = {
            let mut reporter = self.progress.reporter.borrow_mut();
            reporter.as_mut().and_then(|r| {
                r.sample(Sample {
                    pos,
                    paused,
                    stalled,
                    eof,
                })
            })
        };
        if let Some(beat) = beat {
            watch_progress::send(session.borrow().client(), beat, false);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_player(&self) -> Arc<Player> {
        Arc::clone(&self.player)
    }

    #[cfg(test)]
    pub(crate) fn test_switch_quality(self: &Rc<Self>, qn: u32) {
        self.switch_quality(qn);
    }

    #[cfg(test)]
    pub(crate) fn test_trigger_drag(&self, dragging: bool) {
        if let Some(session) = &self.session {
            on_vod_drag(
                DragEvent {
                    dragging,
                    seeked_away: false,
                    cancelled: false,
                },
                &self.player,
                session,
                &self.progress,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn test_set_dragging(&self, dragging: bool) {
        self.controls.test_set_dragging(dragging);
    }

    #[cfg(test)]
    pub(crate) fn test_drag_to(&self, value: f64) {
        self.controls.test_drag_to(value);
    }

    #[cfg(test)]
    pub(crate) fn test_show_osd(&self) {
        self.controls.test_show_osd();
    }

    #[cfg(test)]
    pub(crate) fn test_timeline_state(&self) -> (bool, Option<i64>, String, f64) {
        self.controls.test_timeline_state()
    }

    #[cfg(test)]
    pub(crate) fn test_trigger_eof(&self, on: bool) {
        if let Some(session) = &self.session {
            on_vod_eof(on, session, &self.progress);
        }
    }

    /// Control-bar speed picker and `[` / `]` (detail page); applies the
    /// saved speed now. `toast` reports `[` / `]` steps.
    pub fn add_speed_menu(&self, toast: Rc<dyn Fn(&str)>) {
        if !self.torn_down.get() && self.session.is_some() {
            self.controls.add_speed_menu(toast);
        }
    }

    /// Current playback position for local tab snapshots. Reads live mpv
    /// `time-pos` only once the current VOD file has reached `FileLoaded`;
    /// before that, returns the session's target `last_pos` so rapid switching
    /// neither loses a resumed timestamp nor reads a replaced file's position.
    pub fn snapshot_position(&self) -> Option<f64> {
        if self.torn_down.get() {
            return None;
        }
        let session = self.session.as_ref()?;
        if self.progress.loaded.get()
            && session.borrow().is_loaded()
            && let Ok(pos) = self.player.get::<f64>("time-pos")
            && pos.is_finite()
        {
            return Some(pos);
        }
        let cached = session.borrow().last_pos;
        cached.is_finite().then_some(cached)
    }

    /// Current playback speed applied to mpv (`None` for live or CLI without
    /// speed menu).
    pub fn current_speed(&self) -> Option<crate::playback_mode::Speed> {
        self.controls.current_speed()
    }

    /// Apply a per-tab saved speed without overwriting `playback.json`.
    pub fn apply_tab_speed(&self, speed: crate::playback_mode::Speed) {
        if !self.torn_down.get() && self.session.is_some() {
            self.controls.apply_tab_speed(speed);
        }
    }

    /// Control-bar subtitle picker and `c` (detail page) over the current
    /// part's `tracks`; the button hides while a part has none. `toast`
    /// reports a failed download. `restream` replaces the tracks.
    pub fn add_subtitle_menu(&self, tracks: Vec<bili_api::SubtitleTrack>, toast: Rc<dyn Fn(&str)>) {
        if self.torn_down.get() || self.progress.subtitles.borrow().is_some() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let (client, cid) = {
            let s = session.borrow();
            (s.client(), s.cid())
        };
        let dm = self.danmaku.as_ref().map(Rc::downgrade);
        let on_band: Rc<dyn Fn(bool)> = Rc::new(move |shown| {
            if let Some(dm) = dm.as_ref().and_then(std::rc::Weak::upgrade) {
                dm.set_subtitle_band(shown);
            }
        });
        let subs = Subtitles::new(
            Arc::clone(&self.player),
            client,
            cid,
            tracks,
            self.progress.loaded.get(),
            toast,
            on_band,
        );
        let weak = Rc::downgrade(&subs);
        let on_select: Rc<dyn Fn(u32)> = Rc::new(move |value| {
            if let Some(subs) = weak.upgrade() {
                subs.on_menu(value);
            }
        });
        let weak = Rc::downgrade(&subs);
        let on_key: Rc<dyn Fn() -> bool> =
            Rc::new(move || weak.upgrade().is_some_and(|subs| subs.toggle()));
        let menu = self.controls.add_subtitle_menu(
            subs.menu_options(),
            subs.menu_selected(),
            on_select,
            on_key,
        );
        subs.set_menu(menu);
        *self.progress.subtitles.borrow_mut() = Some(subs);
    }

    pub(crate) fn subtitle_media_available(&self) -> bool {
        !self.torn_down.get()
            && self
                .session
                .as_ref()
                .is_some_and(|s| !s.borrow().is_failed())
    }

    pub(crate) fn install_subtitle_tracks(&self, tracks: Vec<bili_api::SubtitleTrack>) {
        if self.subtitle_media_available()
            && let Some(subs) = self.progress.subtitles.borrow().clone()
        {
            subs.install_tracks(tracks);
        }
    }

    pub(crate) fn resolve_pgc_danmaku_rights(
        &self,
        aid: u64,
        cid: u64,
        rights: Option<crate::danmaku_send::DmRights>,
    ) {
        if !self.torn_down.get() {
            self.controls.resolve_danmaku_rights(aid, cid, rights);
        }
    }

    /// Control-bar danmaku entry (detail page, network VOD danmaku only)
    /// posting to archive `aid` / the current cid; `rights` says where the
    /// viewer's rights come from (deferred ones are fetched after the page
    /// is built); `toast` reports results. `restream` moves the target.
    pub fn add_danmaku_sender(
        &self,
        aid: u64,
        rights: crate::danmaku_send::RightsSource,
        toast: Rc<dyn Fn(&str)>,
    ) {
        *self.sender_toast.borrow_mut() = Some(Rc::clone(&toast));
        if aid == 0
            || self.torn_down.get()
            || self.danmaku.as_ref().is_none_or(|d| d.client().is_none())
        {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let (client, cid) = {
            let s = session.borrow();
            (s.client(), s.cid())
        };
        self.controls.add_danmaku_sender(client, toast);
        self.controls.set_danmaku_target(aid, cid, rights);
    }

    /// Control-bar VOD quality picker (detail page) over `qns` (the
    /// stream's available qns; HDR / DV left out). `toast` reports a failed
    /// switch. `restream` replaces the choices.
    pub fn add_vod_quality_menu(self: &Rc<Self>, qns: &[u32], toast: Rc<dyn Fn(&str)>) {
        if self.torn_down.get() || self.quality_menu.borrow().is_some() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let current = session.borrow().qn();
        let options = {
            let session = session.borrow();
            vod::quality_menu_options(qns, session.support_formats(), session.logged_in())
        };
        let weak = Rc::downgrade(self);
        let on_select: Rc<dyn Fn(u32)> = Rc::new(move |qn| {
            if let Some(page) = weak.upgrade() {
                page.switch_quality(qn);
            }
        });
        let menu = self.controls.add_quality_menu(options, current, on_select);
        *self.quality_menu.borrow_mut() = Some((menu, toast));
    }

    /// Reload the current cid at quality `qn` from the current position:
    /// fresh playurl + `select` on tokio, then the same-cid `loadfile` the
    /// CDN fallback uses (no `restream`: no heartbeat finish, no new
    /// `Reporter`, no danmaku `reset_cid`). `pause` and `speed` are global
    /// mpv properties and carry over. The picked qn becomes the default
    /// quality. A late result (newer switch, part change, teardown) is
    /// dropped; a failure keeps the current stream.
    fn switch_quality(self: &Rc<Self>, qn: u32) {
        if self.torn_down.get() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let generation = self.quality_gen.get().wrapping_add(1);
        self.quality_gen.set(generation);
        let (client, ticket) = {
            let mut s = session.borrow_mut();
            let mut pref = s.pref();
            // The session's codec order stays; only the cap changes.
            pref.max_qn = Some(qn);
            (
                s.client(),
                s.begin_request(vod::playback::RequestKind::Quality, pref),
            )
        };
        tracing::debug!(qn, "vod quality switch requested");
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let identity = ticket.identity.clone();
            let want = ticket.pref.clone();
            let result = runtime::spawn(async move {
                vod::playback::fetch_playback(&client, &identity, &want).await
            })
            .await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            if page.torn_down.get() || page.quality_gen.get() != generation {
                return;
            }
            let Some(session) = &page.session else {
                return;
            };
            if !session.borrow().accepts(&ticket) {
                return;
            }
            match result {
                Ok(Ok(selection)) => page.apply_quality(qn, selection, &ticket),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, qn, "quality switch failed");
                    if session.borrow_mut().commit(&ticket, Err(e), None)
                        == vod::playback::Commit::Blocked
                    {
                        page.controls.cancel_drag_seek();
                        stop_failed_vod(&page.player, &page.progress);
                    }
                    page.quality_failed();
                }
                Err(e) => {
                    tracing::warn!(error = %e, qn, "quality switch join failed");
                    session.borrow_mut().invalidate_requests();
                    page.quality_failed();
                }
            }
        });
    }

    fn apply_quality(
        &self,
        picked: u32,
        selection: vod::playback::PlaybackSelection,
        ticket: &vod::playback::RequestTicket,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        // Read at commit, not request time: preserve the current global
        // position and reject access/extent changes that cannot contain it.
        let pos = self
            .player
            .get::<f64>("time-pos")
            .ok()
            .filter(|p| p.is_finite())
            .or_else(|| session.borrow().is_pgc().then(|| session.borrow().last_pos));
        let committed = session.borrow_mut().commit(ticket, Ok(selection), pos);
        match committed {
            vod::playback::Commit::Unchanged => {}
            vod::playback::Commit::Applied => {
                self.controls.cancel_drag_seek();
                if let Err(e) = load_vod_stream(&self.player, session, &self.progress) {
                    tracing::error!(error = %e, "cannot load the new quality");
                    self.quality_failed();
                    return;
                }
            }
            vod::playback::Commit::Blocked => {
                self.controls.cancel_drag_seek();
                stop_failed_vod(&self.player, &self.progress);
                self.quality_failed();
                return;
            }
            vod::playback::Commit::Stale | vod::playback::Commit::Failed => {
                self.quality_failed();
                return;
            }
        }
        notify_media_changed(&self.progress);
        if let Some((menu, _)) = self.quality_menu.borrow().as_ref() {
            menu.set_selected(session.borrow().qn());
        }
        // The picked qn, not the fallback: a 1080P pick on a 720P-only
        // video still opens the next video at 1080P. A failed save is
        // logged by `update`.
        let _ = playback_mode::update(|s| s.quality = QualityPref::from_picked(picked));
    }

    fn quality_failed(&self) {
        if let (Some((menu, _)), Some(session)) =
            (self.quality_menu.borrow().as_ref(), &self.session)
        {
            menu.set_selected(session.borrow().qn());
        }
        self.toast("切换画质失败");
    }

    fn toast(&self, message: &str) {
        let toast = self
            .quality_menu
            .borrow()
            .as_ref()
            .map(|(_, t)| Rc::clone(t));
        if let Some(toast) = toast {
            toast(message);
        }
    }

    /// Absolute seek like the progress bar (VOD only).
    pub fn seek_to(&self, pos: f64) {
        if !self.torn_down.get() {
            self.controls.seek_absolute(pos);
        }
    }

    /// Sends the leaving beat for the current cid (once) and stops
    /// reporting it.
    fn finish_report(&self) {
        let Some(mut reporter) = self.progress.reporter.borrow_mut().take() else {
            return;
        };
        let Some(session) = &self.session else {
            return;
        };
        let pos = self
            .player
            .get::<f64>("time-pos")
            .unwrap_or_else(|_| session.borrow().last_pos);
        if let Some(beat) = reporter.finish(pos) {
            watch_progress::send(session.borrow().client(), beat, true);
        }
    }

    pub fn teardown(&self) {
        if self.torn_down.replace(true) {
            return;
        }
        *self.selection_listener.borrow_mut() = None;
        *self.progress.on_changed.borrow_mut() = None;
        if let Some(session) = &self.session {
            session.borrow_mut().invalidate_requests();
        }
        // First, so the beat reads `time-pos` if mpv still has the file (a
        // popped page may already be unrealized and stopped: then the 1 Hz
        // cached `last_pos`). The shell waits for this beat after the main
        // loop (`watch_progress::drain_pending`).
        self.finish_report();
        *self.progress.on_loaded.borrow_mut() = None;
        *self.progress.on_eof.borrow_mut() = None;
        self.progress.stall_guard.borrow_mut().reset();
        let subs = self.progress.subtitles.borrow_mut().take();
        if let Some(subs) = subs {
            subs.teardown();
        }
        self.quality_gen.set(self.quality_gen.get().wrapping_add(1));
        *self.quality_menu.borrow_mut() = None;
        self.controls.teardown();
        if let Some(view) = self.video_view() {
            view.teardown();
        }
        if let Some(p) = self.presenter.take() {
            p.teardown();
        }
        *self.on_display_aspect.borrow_mut() = None;
        self.clear_on_cell_resized();
        if let Some(dm) = &self.danmaku {
            dm.teardown();
        }
        if let Some(live) = &self.live {
            live.teardown();
        }
        self.vod_events.alive.set(false);
        self.vod_events.rx.close();
        if let Some((surface, id)) = self.monitor.borrow_mut().take() {
            surface.disconnect(id);
        }
        for id in self.sources.borrow_mut().drain(..) {
            id.remove();
        }
    }
}

struct VodEvents {
    rx: async_channel::Receiver<PlayerEvent>,
    alive: Rc<Cell<bool>>,
}

fn build_top_chrome(
    show_back: bool,
    title_text: &str,
    owner_row: Option<&OwnerRow>,
    label: &gtk4::Label,
) -> (TopBarChrome, gtk4::Label, Option<Rc<OwnerChrome>>) {
    // One 32px row inside the top gradient scrim; status remains inside the same OSD overlay.
    let top = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Start)
        .css_classes(["osd", "bilinux-osd", "bilinux-osd-top"])
        .visible(false)
        .build();
    let back_btn = show_back.then(|| {
        let back = crate::osd_more::icon_button(crate::icons::CHEVRON_LEFT, "返回");
        top.append(&back);
        back
    });
    let title = gtk4::Label::builder()
        .label(title_text)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .xalign(0.0)
        .css_classes(["bilinux-osd-title"])
        .build();
    top.append(&title);
    let watching_label = gtk4::Label::builder()
        .visible(false)
        .can_target(false)
        .valign(gtk4::Align::Center)
        .margin_end(8)
        .css_classes(["bilinux-osd-dim"])
        .build();
    top.append(&watching_label);
    let owner = owner_row.map(|row| {
        let (widget, chrome) = build_owner_row(row);
        top.append(&widget);
        chrome
    });
    let status_sep = gtk4::Separator::builder()
        .orientation(gtk4::Orientation::Vertical)
        .height_request(20)
        .valign(gtk4::Align::Center)
        .css_classes(["bilinux-osd-vsep"])
        .build();
    let status_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .can_target(false)
        .css_classes(["bilinux-osd-status"])
        .build();
    status_box.append(label);
    top.append(&status_sep);
    top.append(&status_box);
    let chrome = TopBarChrome {
        top,
        back_btn,
        owner_name: owner.as_ref().map(|o| o.name.clone()),
        status_sep,
        status_box,
        quality_label: label.clone(),
        watching_label,
    };
    (chrome, title, owner)
}

#[cfg(test)]
pub(crate) fn osd_test_chrome() -> TopBarChrome {
    install_css();
    build_top_chrome(true, "测试视频", None, &gtk4::Label::new(Some("1080P"))).0
}

struct OwnerChrome {
    widget: gtk4::Button,
    avatar: adw::Avatar,
    name: gtk4::Label,
    mid: Cell<i64>,
    uname: RefCell<String>,
    cache: Rc<CoverCache>,
    request_url: RefCell<Option<String>>,
    open: Rc<dyn Fn(i64, String)>,
}

impl OwnerChrome {
    fn apply(self: &Rc<Self>, owner: Option<&OwnerRef>) {
        self.widget.set_visible(owner.is_some());
        let Some(owner) = owner else {
            self.mid.set(0);
            self.widget.set_tooltip_text(None);
            self.uname.borrow_mut().clear();
            self.name.set_label("");
            self.avatar.set_text(None);
            self.avatar
                .set_custom_image(Option::<&gdk::Paintable>::None);
            *self.request_url.borrow_mut() = None;
            return;
        };
        self.mid.set(owner.mid);
        self.widget.set_tooltip_text(Some(&owner.name));
        *self.uname.borrow_mut() = owner.name.clone();
        self.name.set_label(&owner.name);
        self.avatar.set_text(Some(&owner.name));
        self.avatar
            .set_custom_image(Option::<&gdk::Paintable>::None);
        if owner.face.is_empty() {
            *self.request_url.borrow_mut() = None;
            return;
        }
        let url = crate::cover_cache::avatar_url(&owner.face);
        *self.request_url.borrow_mut() = Some(url.clone());
        let weak = Rc::downgrade(self);
        let guard = url.clone();
        self.cache.request_once(&url, move |texture| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.request_url.borrow().as_deref() != Some(guard.as_str()) {
                return;
            }
            if let Some(texture) = texture {
                crate::cover_cache::set_avatar_image(&this.avatar, texture);
            }
        });
    }
}

/// UP row for the top bar: 24px avatar (shared cover cache; falls back to
/// the name initial on failure) + name, opening the UP's upload list. The
/// gesture claims its clicks so the click never reaches the video area.
fn build_owner_row(row: &OwnerRow) -> (gtk4::Widget, Rc<OwnerChrome>) {
    let OwnerRow { owner, cache, open } = row;
    let owner_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let owner_button = gtk4::Button::builder()
        .child(&owner_box)
        .can_focus(false)
        .focusable(false)
        .focus_on_click(false)
        .css_classes(["bilinux-osd-up"])
        .build();
    let chrome = Rc::new(OwnerChrome {
        widget: owner_button.clone(),
        avatar: adw::Avatar::new(24, owner.as_ref().map(|o| o.name.as_str()), true),
        name: gtk4::Label::builder()
            .label(owner.as_ref().map_or("", |o| o.name.as_str()))
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(18)
            .build(),
        mid: Cell::new(0),
        uname: RefCell::new(String::new()),
        cache: Rc::clone(cache),
        request_url: RefCell::new(None),
        open: Rc::clone(open),
    });
    chrome.avatar.set_valign(gtk4::Align::Center);
    chrome.apply(owner.as_ref());
    owner_box.set_halign(gtk4::Align::Start);
    owner_box.append(&chrome.avatar);
    owner_box.append(&chrome.name);
    {
        let chrome = Rc::downgrade(&chrome);
        owner_button.connect_clicked(move |_| {
            if let Some(chrome) = chrome.upgrade()
                && chrome.mid.get() > 0
            {
                (chrome.open)(chrome.mid.get(), chrome.uname.borrow().clone());
            }
        });
    }
    (owner_button.upcast(), chrome)
}

#[allow(clippy::too_many_arguments)] // VOD event loop needs the VO widget to unstick after Reloaded
fn bind_playback(
    player: &Arc<Player>,
    label: &gtk4::Label,
    quality: Rc<RefCell<String>>,
    vod: Option<VodBind>,
    live: Option<Rc<LiveDriver>>,
    danmaku: Option<Rc<DanmakuLayer>>,
    stats: Arc<Stats>,
    sources: &mut Vec<glib::SourceId>,
    on_display_aspect: OnDisplayAspect,
    aspect: Rc<AspectController>,
    progress: ProgressHooks,
    controls: std::rc::Weak<Controls>,
) -> VodEvents {
    let session = vod.map(|v| v.session);
    let alive = Rc::new(Cell::new(true));
    // Last `CacheStall` state; heartbeats do not count stalled seconds.
    let stalled = Rc::new(Cell::new(false));

    let (tx, rx) = async_channel::unbounded::<PlayerEvent>();
    let rx_loop = rx.clone();
    if let Err(e) = player.subscribe_playback(move |ev| {
        // The receiver is closed when the page is torn down.
        let _ = tx.send_blocking(ev);
    }) {
        tracing::warn!(error = %e, "cannot subscribe to mpv events");
        return VodEvents { rx, alive };
    }

    {
        let player = Arc::clone(player);
        let label = label.clone();
        let session = session.clone();
        let danmaku = danmaku.clone();
        let quality = quality.clone();
        let alive = Rc::clone(&alive);
        let on_display_aspect = Rc::clone(&on_display_aspect);
        let aspect = Rc::clone(&aspect);
        let progress = progress.clone();
        let stalled = Rc::clone(&stalled);
        glib::spawn_future_local(async move {
            while let Some(ev) = next_playback_event(&rx_loop, &alive).await {
                if let Some(service) = progress.mpris.borrow().upgrade() {
                    service.event(&player, ev);
                }
                match ev {
                    PlayerEvent::PlaybackChanged => {}
                    PlayerEvent::EndFile {
                        reason: EndReason::Error | EndReason::Other,
                        playlist_entry_id,
                    } => {
                        if let Some(session) = &session
                            && session.borrow().is_current_entry(playlist_entry_id)
                        {
                            handle_end_error(&player, &label, &quality, session, &progress).await;
                        }
                        if let Some(live) = &live {
                            live.on_end_file(playlist_entry_id);
                        }
                    }
                    PlayerEvent::EndFile {
                        reason: EndReason::Eof,
                        playlist_entry_id,
                    } => {
                        // VOD holds the last frame (keep-open); a live EOF
                        // is a break.
                        if let Some(live) = &live {
                            live.on_end_file(playlist_entry_id);
                        }
                    }
                    PlayerEvent::EndFile {
                        reason: EndReason::Stop,
                        ..
                    } => {}
                    PlayerEvent::FileLoaded { playlist_entry_id } => {
                        let current = file_loaded_readiness(
                            playlist_entry_id,
                            session.as_deref(),
                            live.as_deref(),
                        );
                        if current && let Some(dm) = &danmaku {
                            dm.on_file_loaded(true);
                        }
                        if current
                            && session.is_some()
                            && let Some(controls) = controls.upgrade()
                        {
                            controls
                                .heatmap
                                .file_loaded(player.get::<f64>("duration").ok());
                            controls
                                .seek_preview
                                .file_loaded(player.get::<f64>("duration").ok());
                        }
                        if let Some(session) = &session {
                            on_vod_file_loaded(session, &progress, playlist_entry_id);
                        }
                        if let Some(live) = &live {
                            live.on_file_loaded(current);
                        }
                        if session.is_none() && live.is_none() {
                            if current {
                                progress.resume_local_file(&player);
                            }
                            if let Some(host) = aspect.vo_host.upgrade() {
                                kick_vo_present(&host);
                            }
                        } else if current && let Some(host) = aspect.vo_host.upgrade() {
                            kick_vo_resize(&host);
                        }
                    }
                    PlayerEvent::VideoReconfig => {
                        // The GLArea picture rectangle; the offload path
                        // reads its DAR on playback-restart instead.
                        if let Some(area) = aspect.vo_host.upgrade().and_downcast::<VideoArea>() {
                            area.on_video_reconfig();
                        }
                    }
                    PlayerEvent::CacheStall(on) => {
                        stalled.set(on);
                        if !on {
                            progress.stall_guard.borrow_mut().on_cache_recovered();
                        }
                        if let Some(dm) = &danmaku {
                            dm.on_cache_stall(on);
                        }
                        if let Some(live) = &live {
                            live.on_cache_stall(on);
                        }
                    }
                    PlayerEvent::EofReached(on) => {
                        // VOD only: live keeps `keep-open=no`, a local file
                        // has no session. Forward only, no property reads.
                        if let Some(session) = &session {
                            on_vod_eof(on, session, &progress);
                        }
                    }
                    PlayerEvent::Seeking => {
                        on_vod_seeking(&progress);
                        if let Some(dm) = &danmaku {
                            dm.on_seeking();
                        }
                    }
                    PlayerEvent::PlaybackRestart => {
                        if session.as_ref().is_some_and(|s| !s.borrow().is_loaded()) {
                            continue;
                        }
                        progress.stall_guard.borrow_mut().on_cache_recovered();
                        stats.count_restart();
                        if let Some(dm) = &danmaku {
                            dm.on_playback_restart();
                        }
                        if let Some(controls) = controls.upgrade() {
                            controls.on_playback_restart();
                        }
                        if let Some(host) = aspect.vo_host.upgrade() {
                            kick_vo_present(&host);
                        }
                        // video-dec-params is set by now; a new stream or a
                        // natural DAR change always passes through
                        // playback-restart without being polluted by a
                        // temporary `video-aspect-override`.
                        let dar = read_natural_display_aspect(&player);
                        aspect.set_natural_dar(dar);
                        if let Some(dar) = dar {
                            let cb = on_display_aspect.borrow().clone();
                            if let Some(cb) = cb {
                                cb(dar);
                            }
                        }
                    }
                }
            }
        });
    }

    if let Some(session) = session {
        let player = Arc::clone(player);
        let alive = Rc::clone(&alive);
        let progress = progress.clone();
        sources.push(glib::timeout_add_local(Duration::from_secs(1), move || {
            if !alive.get() {
                return glib::ControlFlow::Break;
            }
            sample_vod_tick(&player, &session, &progress, stalled.get());
            glib::ControlFlow::Continue
        }));
    }

    VodEvents { rx, alive }
}

/// Receive an owned notification, then apply the existing teardown gate.
/// Closing a receiver may leave queued values; none may escape a dead page.
async fn next_playback_event(
    rx: &async_channel::Receiver<PlayerEvent>,
    alive: &Cell<bool>,
) -> Option<PlayerEvent> {
    let event = rx.recv().await.ok()?;
    alive.get().then_some(event)
}

/// Shared gate for danmaku readiness and business-file presentation. Local
/// file fixtures have no business session, but still need an identified load;
/// their presentation-only kick remains independent below.
fn file_loaded_readiness(
    event_entry: Option<i64>,
    vod: Option<&RefCell<VodSession>>,
    live: Option<&LiveDriver>,
) -> bool {
    if let Some(vod) = vod {
        vod.borrow().loaded_is_current(event_entry)
    } else if let Some(live) = live {
        live.loaded_is_current(event_entry)
    } else {
        event_entry.is_some()
    }
}

/// Only this current-entry event can reset the refreshed-without-play
/// budget or expose subtitles/resume callbacks. LoadSent alone cannot.
fn on_vod_file_loaded(
    session: &RefCell<VodSession>,
    progress: &ProgressHooks,
    event_entry: Option<i64>,
) {
    if !session.borrow().loaded_is_current(event_entry) {
        return;
    }
    session.borrow_mut().mark_playing();
    progress.loaded.set(true);
    if let Some(reporter) = progress.reporter.borrow_mut().as_mut() {
        reporter.mark_loaded();
    }
    let subtitles = progress.subtitles.borrow().clone();
    if let Some(subtitles) = subtitles {
        subtitles.on_file_loaded();
    }
    let callback = progress.on_loaded.borrow_mut().take();
    if let Some(callback) = callback {
        callback();
    }
}

/// Existing 1 Hz VOD sampling tick: updates cached `last_pos`, feeds watch
/// progress, and—only while stalled near the end—advances `NearEofStallGuard`.
/// No new timer, no drawing, and zero extra property reads during normal play.
fn sample_vod_tick(
    player: &Player,
    session: &Rc<RefCell<VodSession>>,
    progress: &ProgressHooks,
    is_stalled: bool,
) {
    let Ok(pos) = player.get::<f64>("time-pos") else {
        return;
    };
    if !progress.loaded.get() || !session.borrow().is_loaded() {
        return;
    }
    session.borrow_mut().last_pos = pos;
    let has_reporter = progress.reporter.borrow().is_some();
    let (paused, eof) = if has_reporter || is_stalled {
        (
            player.get::<bool>("pause").unwrap_or(false),
            player.get::<bool>("eof-reached").unwrap_or(false),
        )
    } else {
        (false, false)
    };
    if has_reporter {
        let beat = {
            let mut reporter = progress.reporter.borrow_mut();
            reporter.as_mut().and_then(|r| {
                r.sample(Sample {
                    pos,
                    paused,
                    stalled: is_stalled,
                    eof,
                })
            })
        };
        if let Some(beat) = beat {
            watch_progress::send(session.borrow().client(), beat, false);
        }
    }
    let dragging = progress.eof_gate.borrow().is_dragging();
    if is_stalled && !eof && !paused && !dragging {
        if let Ok(duration) = player.get::<f64>("duration") {
            let triggered = progress
                .stall_guard
                .borrow_mut()
                .sample(pos, duration, true, false, false, false);
            if triggered {
                tracing::warn!(
                    pos,
                    duration,
                    "vod stalled buffering near EOF; triggering synthetic eof-reached"
                );
                dispatch_vod_eof_true(session, progress);
            }
        }
    } else {
        progress.stall_guard.borrow_mut().on_cache_recovered();
    }
}

/// Shared EOF-true close-out for both real `EofReached(true)` and the near-EOF
/// cache-stall fallback: holds preview EOF, then sends the watch-progress end
/// beat before the page hook so a loop or switch never loses 「已看完」.
fn dispatch_vod_eof_true(session: &Rc<RefCell<VodSession>>, progress: &ProgressHooks) {
    if !progress.loaded.get() || !session.borrow().is_loaded() {
        return;
    }
    let cached_pos = session.borrow().last_pos;
    let beat = progress
        .reporter
        .borrow_mut()
        .as_mut()
        .and_then(|r| r.on_eof(cached_pos));
    if let Some(beat) = beat {
        watch_progress::send(session.borrow().client(), beat, false);
    }
    if !progress.eof_gate.borrow_mut().on_eof(true) {
        tracing::debug!("vod end held until the seek bar is released");
        return;
    }
    run_eof_hook(true, progress);
}

/// `PlayerEvent::Seeking`: resets `NearEofStallGuard` and, when a synthetic
/// EOF had already fired while mpv's real `eof-reached` stayed `false`, emits
/// a matching `on_eof(false)` so any pending autoplay countdown is cancelled.
fn on_vod_seeking(progress: &ProgressHooks) {
    if progress.stall_guard.borrow_mut().on_seek() && progress.eof_gate.borrow_mut().on_eof(false) {
        tracing::debug!("vod seeking cancelled synthetic eof-reached");
        run_eof_hook(false, progress);
    }
}

/// `eof-reached` of the current VOD file: the end beat goes out first (a
/// loop or switch right after must not lose 「已看完」), then the page hook.
/// `true` before the file's `FileLoaded` belongs to a replaced file.
fn on_vod_eof(on: bool, session: &Rc<RefCell<VodSession>>, progress: &ProgressHooks) {
    if on {
        if !progress.loaded.get() || !session.borrow().is_loaded() {
            return;
        }
        if !progress.stall_guard.borrow_mut().on_real_eof(true) {
            tracing::debug!("deduplicated late real vod eof-reached after stall fallback");
            return;
        }
        tracing::debug!(on = true, "vod eof-reached");
        dispatch_vod_eof_true(session, progress);
    } else {
        progress.stall_guard.borrow_mut().on_real_eof(false);
        tracing::debug!(on = false, "vod eof-reached");
        if !progress.eof_gate.borrow_mut().on_eof(false) {
            return;
        }
        run_eof_hook(false, progress);
    }
}

/// Seek-bar drag state: an end held during the drag runs once on release
/// if the current file is still at its end,
/// unless the release just flushed a final seek away from the end.
fn on_vod_drag(
    event: DragEvent,
    player: &Player,
    session: &Rc<RefCell<VodSession>>,
    progress: &ProgressHooks,
) {
    let run_held = if event.dragging {
        progress.stall_guard.borrow_mut().on_cache_recovered();
        progress.eof_gate.borrow_mut().set_dragging(true)
    } else {
        progress
            .eof_gate
            .borrow_mut()
            .release(event.seeked_away || event.cancelled)
    };
    if !run_held || !progress.loaded.get() || !session.borrow().is_loaded() {
        return;
    }
    if !player.get::<bool>("eof-reached").unwrap_or(false) {
        tracing::debug!("seek bar released away from the end");
        return;
    }
    // Normally `None` (already ended); covers an end the reporter missed.
    let cached_pos = session.borrow().last_pos;
    let beat = progress
        .reporter
        .borrow_mut()
        .as_mut()
        .and_then(|r| r.on_eof(cached_pos));
    if let Some(beat) = beat {
        watch_progress::send(session.borrow().client(), beat, false);
    }
    tracing::debug!("vod end handled at seek bar release");
    run_eof_hook(true, progress);
}

fn run_eof_hook(on: bool, progress: &ProgressHooks) {
    // Bound first: the hook may switch videos and touch the page.
    let hook = progress.on_eof.borrow().clone();
    if let Some(f) = hook {
        f(on);
    }
}

async fn handle_end_error(
    player: &Arc<Player>,
    label: &gtk4::Label,
    quality: &Rc<RefCell<String>>,
    session: &Rc<RefCell<VodSession>>,
    progress: &ProgressHooks,
) {
    let retry = session.borrow_mut().bump_after_error();
    match retry {
        Retry::GiveUp(msg) => {
            if session.borrow().is_pgc() {
                session.borrow_mut().fail_load(anyhow::anyhow!(msg));
                stop_failed_vod(player, progress);
            }
            label.set_label(msg);
            tracing::warn!("{msg}");
        }
        Retry::NextUrl => {
            if let Err(e) = load_vod_stream(player, session, progress) {
                label.set_label(&format!("playback error: {e}"));
            }
        }
        Retry::NeedRefresh => {
            let (client, ticket) = {
                let mut s = session.borrow_mut();
                let pref = s.pref();
                (
                    s.client(),
                    s.begin_request(vod::playback::RequestKind::Refresh, pref),
                )
            };
            let identity = ticket.identity.clone();
            let pref = ticket.pref.clone();
            let result = runtime::spawn(async move {
                vod::playback::fetch_playback(&client, &identity, &pref).await
            })
            .await;
            // Restream replaces the facade, even when reopening the exact
            // same identity. Quality/load changes and teardown invalidate
            // this ticket as well. Do not update labels for a stale failure.
            if !session.borrow().accepts(&ticket) {
                return;
            }
            match result {
                Ok(Ok(selection)) => {
                    let position = session.borrow().last_pos;
                    if session
                        .borrow_mut()
                        .commit(&ticket, Ok(selection), Some(position))
                        != vod::playback::Commit::Applied
                    {
                        if session.borrow().is_pgc() {
                            stop_failed_vod(player, progress);
                        }
                        return;
                    }
                    notify_media_changed(progress);
                    if let Err(e) = load_vod_stream(player, session, progress) {
                        label.set_label(&format!("playback error: {e}"));
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "playurl refresh failed");
                    let committed = session.borrow_mut().commit(&ticket, Err(e), None);
                    if session.borrow().is_pgc() && committed != vod::playback::Commit::Blocked {
                        // Transport failure has no new access decision. The
                        // failed entry still stops, but keep a real denial's
                        // original typed reason when commit already blocked it.
                        session
                            .borrow_mut()
                            .fail_load(anyhow::anyhow!("playurl refresh failed"));
                    }
                    if session.borrow().is_pgc() {
                        stop_failed_vod(player, progress);
                        label.set_label(&session.borrow().quality_line());
                    } else {
                        let quality = quality.borrow().clone();
                        label.set_label(&format!("{quality} · refresh failed"));
                    }
                }
                Err(e) => {
                    label.set_label("playback failed (refresh)");
                    tracing::warn!(error = %e, "playurl refresh join failed");
                    session.borrow_mut().commit(&ticket, Err(e.into()), None);
                    if session.borrow().is_pgc() {
                        stop_failed_vod(player, progress);
                    }
                }
            }
        }
    }
}

fn kick_vo_resize(host: &gtk4::Widget) {
    if let Ok(view) = host.clone().downcast::<VideoView>() {
        view.reconfigure_vo();
    } else {
        host.queue_draw();
    }
}

fn kick_vo_present(host: &gtk4::Widget) {
    if let Ok(view) = host.clone().downcast::<VideoView>() {
        view.schedule_presentation();
    } else {
        host.queue_draw();
    }
}

fn notify_media_changed(progress: &ProgressHooks) {
    let callback = progress.on_changed.borrow().clone();
    if let Some(callback) = callback {
        callback();
    }
}

fn stop_failed_vod(player: &Player, progress: &ProgressHooks) {
    progress.loaded.set(false);
    if let Some(subs) = progress.subtitles.borrow().clone() {
        subs.on_media_failed();
    }
    progress.on_loaded.borrow_mut().take();
    progress.reporter.borrow_mut().take();
    progress.eof_gate.borrow_mut().reset();
    progress.stall_guard.borrow_mut().reset();
    if let Err(e) = player.command("stop", &[]) {
        tracing::warn!(error = %e, "cannot stop failed VOD");
    }
    notify_media_changed(progress);
}

/// LoadSent is not Loaded. All media paths use the same entry guard and
/// the same P5 source conversion; a PGC sync error explicitly stops old flow.
fn load_vod_stream(
    player: &Player,
    session: &RefCell<VodSession>,
    progress: &ProgressHooks,
) -> anyhow::Result<bool> {
    let source = session.borrow().playback_source();
    let result = source.and_then(|source| {
        match source {
            vod::playback::PlaybackSource::Dash(source) => player.load_stream(&source),
            vod::playback::PlaybackSource::Segments(source) => player.load_media(&source),
        }
        .map_err(anyhow::Error::from)
    });
    match result {
        Ok(entry) => {
            session.borrow_mut().note_load(entry);
            progress.loaded.set(false);
            if let Some(subs) = progress.subtitles.borrow().clone() {
                subs.on_load_sent();
            }
            progress.eof_gate.borrow_mut().reset();
            progress.stall_guard.borrow_mut().reset();
            Ok(true)
        }
        Err(error) => {
            if session.borrow().is_pgc() {
                session
                    .borrow_mut()
                    .fail_load(anyhow::anyhow!(error.to_string()));
                stop_failed_vod(player, progress);
            }
            Err(error)
        }
    }
}

/// Logs once per process why `--video-path surface` is not used.
fn log_surface_fallback(reason: &str) {
    thread_local! {
        static LOGGED: Cell<bool> = const { Cell::new(false) };
    }
    if !LOGGED.with(|l| l.replace(true)) {
        tracing::warn!(
            reason,
            "own video subsurface unavailable; using --video-path offload"
        );
    }
}

fn install_css() {
    // One provider per process: pages can be created repeatedly (account
    // window → play), and every install adds another provider to the display.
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
        let provider = crate::theme::new_provider("player");
        provider.load_from_string(CSS);
        // Above ~/.config/gtk-4.0/gtk.css: user themes commonly set `label { color }`
        // and `* { transition }`, which would make the OSD unreadable over video
        // and animate it. Selectors are limited to bilinux-* classes.
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            crate::theme::APP_STYLE_PRIORITY,
        );
        installed.set(true);
    });
}

/// Natural stream DAR ignoring temporary `video-aspect-override` (prefers
/// `video-dec-params` over `video-params`), adjusted for 90°/270° rotation
/// metadata when present.
fn read_natural_display_aspect(player: &Player) -> Option<f64> {
    read_aspect_from_prefix(player, "video-dec-params")
        .or_else(|| read_aspect_from_prefix(player, "video-params"))
}

fn read_aspect_from_prefix(player: &Player, prefix: &str) -> Option<f64> {
    let raw = if let Ok(aspect) = player.get::<f64>(&format!("{prefix}/aspect"))
        && aspect.is_finite()
        && aspect > 0.0
    {
        Some(aspect)
    } else if let (Some(dw), Some(dh)) = (
        player
            .get::<i64>(&format!("{prefix}/dw"))
            .ok()
            .filter(|w| *w > 0),
        player
            .get::<i64>(&format!("{prefix}/dh"))
            .ok()
            .filter(|h| *h > 0),
    ) {
        Some(dw as f64 / dh as f64)
    } else if let (Some(w), Some(h)) = (
        player
            .get::<i64>(&format!("{prefix}/w"))
            .ok()
            .filter(|w| *w > 0),
        player
            .get::<i64>(&format!("{prefix}/h"))
            .ok()
            .filter(|h| *h > 0),
    ) {
        Some(w as f64 / h as f64)
    } else {
        None
    }?;
    let rotate = player.get::<i64>(&format!("{prefix}/rotate")).unwrap_or(0);
    let aspect = if rotate.rem_euclid(180) == 90 {
        1.0 / raw
    } else {
        raw
    };
    (aspect.is_finite() && aspect > 0.0).then_some(aspect)
}

#[test]
fn fallback_restores_a_paused_local_file_after_stop_and_reload() {
    crate::pin_c_numeric_locale();
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
        ..Default::default()
    })
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    player
        .subscribe_events(move |event| {
            let _ = tx.send(event);
        })
        .unwrap();
    let wait_for = |ready: fn(&PlayerEvent) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            if ready(&event) {
                break;
            }
        }
    };
    let path = std::env::temp_dir().join(format!("bilinux-gl-fallback-{}.wav", std::process::id()));
    crate::vod::page_tests::silent_wav(&path);
    let local = path.to_str().unwrap();
    assert!(PlaybackSnapshot::capture(&player).position.is_none());
    player.set_pause(true).unwrap();
    player.load(local).unwrap();
    wait_for(|e| matches!(e, PlayerEvent::PlaybackRestart));
    player.seek(7.5, player::SeekMode::Absolute).unwrap();
    wait_for(|e| matches!(e, PlayerEvent::PlaybackRestart));
    let saved = PlaybackSnapshot::capture(&player);
    assert!(saved.paused);
    assert!((saved.position.unwrap() - 7.5).abs() < 0.1);

    player.command("stop", &[]).unwrap();
    wait_for(|e| {
        matches!(
            e,
            PlayerEvent::EndFile {
                reason: EndReason::Stop,
                ..
            }
        )
    });
    player.load(local).unwrap();
    let progress = ProgressHooks::default();
    progress.local_resume.set(saved.position);
    player.set_pause(saved.paused).unwrap();
    wait_for(|e| matches!(e, PlayerEvent::FileLoaded { .. }));
    progress.resume_local_file(&player);
    assert_eq!(progress.local_resume.get(), None);
    // The initial restart from loadfile may be queued before our seek.
    wait_for(|e| matches!(e, PlayerEvent::Seeking));
    wait_for(|e| matches!(e, PlayerEvent::PlaybackRestart));
    let restored = PlaybackSnapshot::capture(&player);
    assert!(restored.paused);
    assert!((restored.position.unwrap() - 7.5).abs() < 0.1);
    std::fs::remove_file(path).unwrap();
}

#[cfg(test)]
mod tests;
