//! One event-driven MPRIS endpoint for the mounted player. All GIO callbacks
//! run on the GTK context and hold only weak references to their owners.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::glib::{Variant, variant::ObjectPath};
use gtk4::{gio, glib, prelude::*};
use player::{Player, PlayerEvent};

use crate::pages::player::PlayerPage;
use crate::vod::{PreparedVod, VodContent};
use crate::{APP_ID, runtime};

const NAME: &str = "org.mpris.MediaPlayer2.bilinux";
const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

const XML: &str = r#"<node>
  <interface name="org.mpris.MediaPlayer2">
    <method name="Raise"/>
    <method name="Quit"/>
    <property name="CanQuit" type="b" access="read"/>
    <property name="CanRaise" type="b" access="read"/>
    <property name="CanSetFullscreen" type="b" access="read"/>
    <property name="Fullscreen" type="b" access="readwrite"/>
    <property name="HasTrackList" type="b" access="read"/>
    <property name="Identity" type="s" access="read"/>
    <property name="DesktopEntry" type="s" access="read"/>
    <property name="SupportedUriSchemes" type="as" access="read"/>
    <property name="SupportedMimeTypes" type="as" access="read"/>
  </interface>
  <interface name="org.mpris.MediaPlayer2.Player">
    <method name="Play"/>
    <method name="Pause"/>
    <method name="PlayPause"/>
    <method name="Stop"/>
    <method name="Next"/>
    <method name="Previous"/>
    <method name="Seek"><arg name="Offset" type="x" direction="in"/></method>
    <method name="SetPosition">
      <arg name="TrackId" type="o" direction="in"/>
      <arg name="Position" type="x" direction="in"/>
    </method>
    <signal name="Seeked"><arg name="Position" type="x"/></signal>
    <property name="PlaybackStatus" type="s" access="read"/>
    <property name="Rate" type="d" access="readwrite"/>
    <property name="MinimumRate" type="d" access="read"/>
    <property name="MaximumRate" type="d" access="read"/>
    <property name="Metadata" type="a{sv}" access="read"/>
    <property name="Volume" type="d" access="readwrite"/>
    <property name="Position" type="x" access="read">
      <annotation name="org.freedesktop.DBus.Property.EmitsChangedSignal" value="false"/>
    </property>
    <property name="CanGoNext" type="b" access="read"/>
    <property name="CanGoPrevious" type="b" access="read"/>
    <property name="CanPlay" type="b" access="read"/>
    <property name="CanPause" type="b" access="read"/>
    <property name="CanSeek" type="b" access="read"/>
    <property name="CanControl" type="b" access="read"/>
  </interface>
</node>"#;

// Stable dictionary order makes Variant equality reliable for nested metadata.
type Properties = BTreeMap<&'static str, Variant>;

fn micros(seconds: f64) -> i64 {
    if seconds.is_finite() && seconds > 0.0 {
        (seconds * 1_000_000.0).round() as i64
    } else {
        0
    }
}

fn volume(percent: f64, muted: bool) -> f64 {
    if muted || !percent.is_finite() {
        0.0
    } else {
        (percent / 100.0).clamp(0.0, 1.0)
    }
}

fn track_id() -> ObjectPath {
    thread_local! { static SEQ: Cell<u64> = const { Cell::new(0) }; }
    let seq = SEQ.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    ObjectPath::try_from(format!("/io/github/_12331ms/Bilinux/track/{seq}"))
        .expect("decimal sequence is a valid path component")
}

pub(crate) struct Track {
    id: ObjectPath,
    title: String,
    artist: String,
    album: String,
    public_url: String,
    live: bool,
    cover: Option<(bili_api::Client, String)>,
}

impl Track {
    pub fn file(title: &str) -> Self {
        Self {
            id: track_id(),
            title: title.into(),
            artist: String::new(),
            album: String::new(),
            public_url: String::new(),
            live: false,
            cover: None,
        }
    }

    pub fn vod(prepared: &PreparedVod) -> Self {
        let mut track = Self::from_content(&prepared.content, prepared.session.cid());
        let cover = match &prepared.content {
            VodContent::Archive(info) => &info.pic,
            VodContent::Pgc { season, current } if current.cover.is_empty() => &season.cover,
            VodContent::Pgc { current, .. } => &current.cover,
        };
        track.cover = Some((prepared.session.client(), cover.clone()));
        track
    }

    fn from_content(content: &VodContent, cid: u64) -> Self {
        let mut track = Self::file(&content.title());
        track.artist = content.owner().map_or_else(String::new, |o| o.name);
        match content {
            VodContent::Archive(info) => {
                if info.pages.len() > 1
                    && let Some(part) = info.pages.iter().find(|p| p.cid == cid)
                    && !part.part.trim().is_empty()
                    && part.part != info.title
                {
                    track.title = format!("{} · {}", info.title, part.part);
                }
                if let Some(season) = &info.season {
                    track.album.clone_from(&season.title);
                }
                if info.bvid.starts_with("BV")
                    && info.bvid.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    track.public_url = format!("https://www.bilibili.com/video/{}", info.bvid);
                }
            }
            VodContent::Pgc { season, current } => {
                track.album.clone_from(&season.title);
                track.public_url =
                    format!("https://www.bilibili.com/bangumi/play/ep{}", current.ep_id);
            }
        }
        track
    }

    pub fn live(session: &crate::live::LiveSession) -> Self {
        let room = session.room();
        let mut track = Self::room(room);
        track.cover = Some((session.client(), room.cover.clone()));
        track
    }

    fn room(room: &bili_api::LiveRoom) -> Self {
        Self {
            live: true,
            artist: room.uname.clone().unwrap_or_default(),
            album: "Bilibili 直播".into(),
            public_url: format!("https://live.bilibili.com/{}", room.room_id),
            ..Self::file(&room.title)
        }
    }

    fn metadata(&self, length: i64, art: Option<&Art>) -> Variant {
        let mut fields = Properties::from([
            ("mpris:trackid", self.id.to_variant()),
            ("xesam:title", self.title.to_variant()),
        ]);
        if !self.artist.trim().is_empty() {
            fields.insert(
                "xesam:artist",
                [self.artist.as_str()].as_slice().to_variant(),
            );
        }
        if !self.album.trim().is_empty() {
            fields.insert("xesam:album", self.album.to_variant());
        }
        if !self.public_url.is_empty() {
            fields.insert("xesam:url", self.public_url.to_variant());
        }
        if !self.live && length > 0 {
            fields.insert("mpris:length", length.to_variant());
        }
        if let Some(art) = art {
            fields.insert(
                "mpris:artUrl",
                gio::File::for_path(&art.0).uri().to_variant(),
            );
        }
        fields.to_variant()
    }
}

// The file belongs to the result itself, so failed writes and late results
// discarded after a track switch also unlink their own files.
struct Art(PathBuf);

fn art_extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "img"
    }
}

impl Art {
    fn write(dir: &Path, bytes: &[u8]) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let ext = art_extension(bytes);
        let path = dir.join(format!("{}.{ext}", glib::uuid_string_random()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let art = Self(path);
        file.write_all(bytes)?;
        Ok(art)
    }
}

impl Drop for Art {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Quit,
    Raise,
    Fullscreen(bool),
    Play,
    Pause,
    PlayPause,
    Stop,
    Step(bool),
    SeekTo(i64),
    Volume(f64),
    Rate(f64),
}

struct Export {
    bus: gio::DBusConnection,
    ids: Vec<gio::RegistrationId>,
}

impl Drop for Export {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            let _ = self.bus.unregister_object(id);
        }
    }
}

pub(crate) struct MprisService {
    owner: RefCell<Option<gio::OwnerId>>,
    export: RefCell<Option<Export>>,
    fullscreen: RefCell<
        Option<(
            glib::WeakRef<libadwaita::ApplicationWindow>,
            glib::SignalHandlerId,
        )>,
    >,
    track: RefCell<Track>,
    length: Cell<i64>,
    stopped: Cell<bool>,
    seeking: Cell<bool>,
    art: RefCell<Option<Art>>,
    download: RefCell<Option<tokio::task::AbortHandle>>,
    props: RefCell<Properties>,
    dispatch: Box<dyn Fn(Command)>,
    position: Box<dyn Fn() -> i64>,
}

impl Drop for MprisService {
    fn drop(&mut self) {
        if let Some((window, id)) = self.fullscreen.get_mut().take()
            && let Some(window) = window.upgrade()
        {
            window.disconnect(id);
        }
        if let Some(download) = self.download.get_mut().take() {
            download.abort();
        }
        self.export.get_mut().take();
        if let Some(owner) = self.owner.get_mut().take() {
            gio::bus_unown_name(owner);
        }
    }
}

fn changed(current: &mut Properties, mut updates: Properties) -> Properties {
    updates.retain(|name, value| current.get(name) != Some(value));
    current.extend(updates.clone());
    updates
}

impl MprisService {
    pub fn attach(
        window: &libadwaita::ApplicationWindow,
        page: &Rc<PlayerPage>,
        track: Track,
        quit: impl Fn() + 'static,
    ) -> Rc<Self> {
        let target = Rc::downgrade(page);
        let position = target.clone();
        let win = window.downgrade();
        let service = Self::new(
            track,
            move |command| {
                let Some(window) = win.upgrade() else { return };
                match command {
                    Command::Quit => quit(),
                    Command::Raise => window.present(),
                    Command::Fullscreen(true) => window.fullscreen(),
                    Command::Fullscreen(false) => window.unfullscreen(),
                    _ => {
                        if let Some(page) = target.upgrade() {
                            page.media_command(command);
                        }
                    }
                }
            },
            move || {
                position
                    .upgrade()
                    .map_or(0, |page| micros(page.media_position()))
            },
        );
        page.bind_mpris(&service);
        service.set_fullscreen(window.is_fullscreen());
        let weak = Rc::downgrade(&service);
        let id = window.connect_fullscreened_notify(move |window| {
            if let Some(service) = weak.upgrade() {
                service.set_fullscreen(window.is_fullscreen());
            }
        });
        service.fullscreen.replace(Some((window.downgrade(), id)));
        service
    }

    fn new(
        track: Track,
        dispatch: impl Fn(Command) + 'static,
        position: impl Fn() -> i64 + 'static,
    ) -> Rc<Self> {
        let service = Self::new_unexported(track, dispatch, position);
        let register = Rc::downgrade(&service);
        let acquired = register.clone();
        let lost = register.clone();
        let owner = gio::bus_own_name(
            gio::BusType::Session,
            NAME,
            gio::BusNameOwnerFlags::DO_NOT_QUEUE,
            move |bus, _| {
                if let Some(s) = register.upgrade()
                    && let Err(err) = s.register(bus)
                {
                    tracing::debug!(%err, "MPRIS registration failed");
                    if let Some(owner) = s.owner.take() {
                        gio::bus_unown_name(owner);
                    }
                }
            },
            move |_, _| {
                if let Some(s) = acquired.upgrade() {
                    s.fetch_art();
                }
            },
            move |bus, _| {
                let Some(s) = lost.upgrade() else { return };
                let Some(bus) = bus else {
                    tracing::debug!("MPRIS session bus unavailable");
                    return;
                };
                if s.export.borrow().is_none() {
                    return;
                }
                let weak = Rc::downgrade(&s);
                let fallback = gio::bus_own_name_on_connection(
                    &bus,
                    &format!("{NAME}.instance{}", std::process::id()),
                    gio::BusNameOwnerFlags::DO_NOT_QUEUE,
                    move |_, _| {
                        if let Some(s) = weak.upgrade() {
                            s.fetch_art();
                        }
                    },
                    |_, _| tracing::debug!("MPRIS instance name unavailable"),
                );
                if let Some(owner) = s.owner.replace(Some(fallback)) {
                    gio::bus_unown_name(owner);
                }
            },
        );
        service.owner.replace(Some(owner));
        service
    }

    fn new_unexported(
        track: Track,
        dispatch: impl Fn(Command) + 'static,
        position: impl Fn() -> i64 + 'static,
    ) -> Rc<Self> {
        let live = track.live;
        let props = Properties::from([
            ("CanQuit", true.to_variant()),
            ("CanRaise", true.to_variant()),
            ("CanSetFullscreen", true.to_variant()),
            ("Fullscreen", false.to_variant()),
            ("HasTrackList", false.to_variant()),
            ("Identity", "bilinux".to_variant()),
            ("DesktopEntry", APP_ID.to_variant()),
            ("SupportedUriSchemes", Vec::<String>::new().to_variant()),
            ("SupportedMimeTypes", Vec::<String>::new().to_variant()),
            ("PlaybackStatus", "Stopped".to_variant()),
            ("Rate", 1.0f64.to_variant()),
            ("MinimumRate", if live { 1.0f64 } else { 0.5 }.to_variant()),
            ("MaximumRate", if live { 1.0f64 } else { 2.0 }.to_variant()),
            ("Metadata", track.metadata(0, None)),
            ("Volume", 1.0f64.to_variant()),
            ("CanGoNext", false.to_variant()),
            ("CanGoPrevious", false.to_variant()),
            ("CanPlay", true.to_variant()),
            ("CanPause", true.to_variant()),
            ("CanSeek", (!live).to_variant()),
            ("CanControl", true.to_variant()),
        ]);
        Rc::new(Self {
            owner: Default::default(),
            export: Default::default(),
            fullscreen: Default::default(),
            track: RefCell::new(track),
            length: Cell::new(0),
            stopped: Cell::new(false),
            seeking: Cell::new(false),
            art: Default::default(),
            download: Default::default(),
            props: RefCell::new(props),
            dispatch: Box::new(dispatch),
            position: Box::new(position),
        })
    }

    fn register(self: &Rc<Self>, bus: gio::DBusConnection) -> Result<(), glib::Error> {
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        let mut export = Export { bus, ids: vec![] };
        for interface in [ROOT, PLAYER] {
            let info = node
                .lookup_interface(interface)
                .expect("interface in static MPRIS XML");
            let method = Rc::downgrade(self);
            let read = method.clone();
            let write = method.clone();
            let id = export
                .bus
                .register_object(PATH, &info)
                .method_call(move |_, _, _, _, name, args, invocation| {
                    // Quit can close the last window and stop the main loop.
                    invocation.return_value(None);
                    if let Some(s) = method.upgrade() {
                        s.call(name, &args);
                    }
                })
                .property(move |_, _, _, _, name| {
                    let Some(s) = read.upgrade() else {
                        return ().to_variant();
                    };
                    if name == "Position" {
                        s.position().to_variant()
                    } else {
                        s.props.borrow()[name].clone()
                    }
                })
                .set_property(move |_, _, _, _, name, value| {
                    write.upgrade().is_some_and(|s| s.set(name, value))
                })
                .build()?;
            export.ids.push(id);
        }
        self.export.replace(Some(export));
        Ok(())
    }

    fn position(&self) -> i64 {
        if self.track.borrow().live {
            0
        } else {
            (self.position)()
        }
    }

    fn call(&self, method: &str, args: &Variant) {
        let enabled = |name: &str| self.props.borrow()[name].get::<bool>() == Some(true);
        let command = match method {
            "Quit" => Command::Quit,
            "Raise" => Command::Raise,
            "Play" => Command::Play,
            "Pause" => Command::Pause,
            "PlayPause" => Command::PlayPause,
            "Stop" => Command::Stop,
            "Next" if enabled("CanGoNext") => Command::Step(true),
            "Previous" if enabled("CanGoPrevious") => Command::Step(false),
            "Seek" if enabled("CanSeek") => {
                let Some((offset,)) = args.get::<(i64,)>() else {
                    return;
                };
                let target = self.position().saturating_add(offset).max(0);
                if self.length.get() > 0 && target > self.length.get() {
                    if !enabled("CanGoNext") {
                        return;
                    }
                    Command::Step(true)
                } else {
                    Command::SeekTo(target)
                }
            }
            "SetPosition" if enabled("CanSeek") => {
                let Some((id, pos)) = args.get::<(ObjectPath, i64)>() else {
                    return;
                };
                if id != self.track.borrow().id
                    || pos < 0
                    || (self.length.get() > 0 && pos > self.length.get())
                {
                    return;
                }
                Command::SeekTo(pos)
            }
            _ => return,
        };
        if command == Command::Stop {
            self.stopped.set(true);
            self.update(PLAYER, [("PlaybackStatus", "Stopped".to_variant())]);
        }
        (self.dispatch)(command);
    }

    fn set(&self, name: &str, value: Variant) -> bool {
        let command = match name {
            "Fullscreen" => Command::Fullscreen(value.get().unwrap_or_default()),
            "Rate" | "Volume" => {
                let Some(v) = value.get::<f64>().filter(|v| v.is_finite()) else {
                    return false;
                };
                if name == "Volume" {
                    Command::Volume(v.clamp(0.0, 1.0))
                } else if self.track.borrow().live {
                    return true;
                } else {
                    Command::Rate(v.clamp(0.5, 2.0))
                }
            }
            _ => return false,
        };
        (self.dispatch)(command);
        true
    }

    fn signal(&self, interface: &str, name: &str, args: &Variant) {
        if let Some(export) = self.export.borrow().as_ref() {
            let _ = export
                .bus
                .emit_signal(None, PATH, interface, name, Some(args));
        }
    }

    fn update<const N: usize>(&self, interface: &str, values: [(&'static str, Variant); N]) {
        let diff = changed(&mut self.props.borrow_mut(), values.into());
        if !diff.is_empty() {
            self.signal(
                PROPERTIES,
                "PropertiesChanged",
                &(interface, diff, Vec::<String>::new()).to_variant(),
            );
        }
    }

    fn set_fullscreen(&self, fullscreen: bool) {
        self.update(ROOT, [("Fullscreen", fullscreen.to_variant())]);
    }

    pub fn navigation(&self, prev: bool, next: bool) {
        self.update(
            PLAYER,
            [
                ("CanGoPrevious", prev.to_variant()),
                ("CanGoNext", next.to_variant()),
            ],
        );
    }

    fn metadata(&self) {
        let value = self
            .track
            .borrow()
            .metadata(self.length.get(), self.art.borrow().as_ref());
        self.update(PLAYER, [("Metadata", value)]);
    }

    pub fn live_title(&self, title: &str) {
        self.track.borrow_mut().title = title.to_owned();
        self.metadata();
    }

    // Only VOD hosts are reused. Live transitions replace the entire slot.
    pub fn restream(self: &Rc<Self>, track: Track) {
        if let Some(download) = self.download.take() {
            download.abort();
        }
        self.art.take();
        self.track.replace(track);
        self.length.set(0);
        self.seeking.set(false);
        self.stopped.set(false);
        self.metadata();
        if self.export.borrow().is_some() {
            self.fetch_art();
        }
    }

    fn fetch_art(self: &Rc<Self>) {
        let Some((client, url)) = self.track.borrow_mut().cover.take() else {
            return;
        };
        if url.is_empty() {
            return;
        }
        let url = if url.starts_with("//") {
            format!("https:{url}")
        } else {
            url
        };
        let id = self.track.borrow().id.clone();
        let weak = Rc::downgrade(self);
        let job = runtime::spawn(async move {
            let bytes = client.fetch_image(&url).await.ok()?;
            if bytes.is_empty() {
                return None;
            }
            runtime::spawn_blocking(move || {
                Art::write(&glib::user_cache_dir().join("bilinux/mpris-art"), &bytes).ok()
            })
            .await
            .ok()
            .flatten()
        });
        self.download.replace(Some(job.abort_handle()));
        glib::spawn_future_local(async move {
            if let Ok(Some(art)) = job.await
                && let Some(s) = weak.upgrade()
                && s.track.borrow().id == id
            {
                s.art.replace(Some(art));
                s.metadata();
            }
        });
    }

    pub fn event(&self, player: &Player, event: PlayerEvent) {
        match event {
            PlayerEvent::Seeking => self.seeking.set(true),
            PlayerEvent::PlaybackRestart => {
                self.refresh(player);
                if self.seeking.replace(false) && !self.track.borrow().live {
                    self.signal(PLAYER, "Seeked", &(self.position(),).to_variant());
                }
            }
            PlayerEvent::FileLoaded { .. } | PlayerEvent::EndFile { .. } => {
                self.seeking.set(false);
                self.refresh(player);
            }
            PlayerEvent::PlaybackChanged | PlayerEvent::EofReached(_) => self.refresh(player),
            _ => {}
        }
    }

    pub fn refresh(&self, player: &Player) {
        let paused = player.get::<bool>("pause").unwrap_or(false);
        if !paused {
            self.stopped.set(false);
        }
        let status = if self.stopped.get()
            || player.get::<bool>("idle-active").unwrap_or(true)
            || player.get::<bool>("eof-reached").unwrap_or(false)
        {
            "Stopped"
        } else if paused {
            "Paused"
        } else {
            "Playing"
        };
        let gain = volume(
            player.get("volume").unwrap_or(0.0),
            player.get("mute").unwrap_or(false),
        );
        let live = self.track.borrow().live;
        let rate = if live {
            1.0
        } else {
            player.get::<f64>("speed").unwrap_or(1.0)
        };
        self.update(
            PLAYER,
            [
                ("PlaybackStatus", status.to_variant()),
                ("Volume", gain.to_variant()),
                ("Rate", rate.to_variant()),
            ],
        );
        if !live {
            let length = micros(player.get("duration").unwrap_or(0.0));
            if self.length.replace(length) != length {
                self.metadata();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sample_archive(multi_part: bool) -> bili_api::VideoInfo {
        let mut pages = vec![bili_api::VideoPage {
            page: 1,
            cid: 101,
            part: "第一话".into(),
            duration: 120,
            width: 1920,
            height: 1080,
        }];
        if multi_part {
            pages.push(bili_api::VideoPage {
                page: 2,
                cid: 102,
                part: "第二话".into(),
                duration: 150,
                width: 1920,
                height: 1080,
            });
        }
        bili_api::VideoInfo {
            bvid: "BV1xx411c7mD".into(),
            aid: 7,
            title: "示例视频".into(),
            pic: String::new(),
            owner_name: "测试UP".into(),
            owner_mid: 42,
            owner_face: String::new(),
            pages,
            desc: String::new(),
            pubdate: 0,
            stat: bili_api::VideoStat::default(),
            season: Some(bili_api::Season {
                id: 9,
                title: "精选合集".into(),
                mid: 42,
                sections: Vec::new(),
            }),
            copyright: 1,
            no_reprint: false,
            argue_msg: String::new(),
        }
    }

    fn metadata_map(variant: &Variant) -> BTreeMap<String, Variant> {
        variant
            .get::<BTreeMap<String, Variant>>()
            .expect("metadata dictionary")
    }

    #[test]
    fn unit_conversions_and_xml_introspection() {
        assert_eq!(micros(-1.0), 0);
        assert_eq!(micros(f64::NAN), 0);
        assert_eq!(micros(f64::INFINITY), 0);
        assert_eq!(micros(12.5), 12_500_000);

        assert_eq!(volume(50.0, false), 0.5);
        assert_eq!(volume(150.0, false), 1.0);
        assert_eq!(volume(-5.0, false), 0.0);
        assert_eq!(volume(80.0, true), 0.0);
        assert_eq!(volume(f64::NAN, false), 0.0);

        let node = gio::DBusNodeInfo::for_xml(XML).expect("valid MPRIS introspection XML");
        assert!(node.lookup_interface(ROOT).is_some());
        assert!(node.lookup_interface(PLAYER).is_some());
    }

    #[test]
    fn metadata_covers_archive_pgc_live_and_local_file() {
        // Multi-part archive includes part title, season album, public URL, and length.
        let archive = Track::from_content(&VodContent::Archive(sample_archive(true)), 102);
        let map = metadata_map(&archive.metadata(150_000_000, None));
        assert!(
            map["mpris:trackid"]
                .get::<ObjectPath>()
                .unwrap()
                .as_str()
                .starts_with("/io/github/_12331ms/Bilinux/track/")
        );
        assert_eq!(
            map["xesam:title"].get::<String>().as_deref(),
            Some("示例视频 · 第二话")
        );
        assert_eq!(
            map["xesam:artist"].get::<Vec<String>>(),
            Some(vec!["测试UP".into()])
        );
        assert_eq!(
            map["xesam:album"].get::<String>().as_deref(),
            Some("精选合集")
        );
        assert_eq!(
            map["xesam:url"].get::<String>().as_deref(),
            Some("https://www.bilibili.com/video/BV1xx411c7mD")
        );
        assert_eq!(map["mpris:length"].get::<i64>(), Some(150_000_000));
        assert!(!map.contains_key("mpris:artUrl"));

        // Single-part archive keeps base title without duplicating part name.
        let single = Track::from_content(&VodContent::Archive(sample_archive(false)), 101);
        let single_map = metadata_map(&single.metadata(0, None));
        assert_eq!(
            single_map["xesam:title"].get::<String>().as_deref(),
            Some("示例视频")
        );
        assert!(!single_map.contains_key("mpris:length"));

        // Live room omits length even if passed non-zero, and uses live URL + album.
        let live = Track::room(&bili_api::LiveRoom {
            room_id: 2233,
            uid: 100,
            uname: Some("主播".into()),
            title: "直播标题".into(),
            cover: String::new(),
            status: bili_api::LiveStatus::Live,
            online: Some(123),
            live_time: None,
        });
        let live_map = metadata_map(&live.metadata(999_000_000, None));
        assert_eq!(
            live_map["xesam:title"].get::<String>().as_deref(),
            Some("直播标题")
        );
        assert_eq!(
            live_map["xesam:artist"].get::<Vec<String>>(),
            Some(vec!["主播".into()])
        );
        assert_eq!(
            live_map["xesam:album"].get::<String>().as_deref(),
            Some("Bilibili 直播")
        );
        assert_eq!(
            live_map["xesam:url"].get::<String>().as_deref(),
            Some("https://live.bilibili.com/2233")
        );
        assert!(!live_map.contains_key("mpris:length"));

        // Local file omits artist, album, and URL.
        let file = Track::file("demo.mp4");
        let file_map = metadata_map(&file.metadata(60_000_000, None));
        assert_eq!(
            file_map["xesam:title"].get::<String>().as_deref(),
            Some("demo.mp4")
        );
        assert!(!file_map.contains_key("xesam:artist"));
        assert!(!file_map.contains_key("xesam:album"));
        assert!(!file_map.contains_key("xesam:url"));
        assert_eq!(file_map["mpris:length"].get::<i64>(), Some(60_000_000));
    }

    #[test]
    fn art_cache_detects_extension_sets_private_perms_and_unlinks_on_drop() {
        let dir = std::env::temp_dir().join(format!(
            "bilinux-mpris-art-test-{}",
            glib::uuid_string_random()
        ));
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
        let jpg = [0xff, 0xd8, 0xff, 0xe0, 0x00];
        let webp = b"RIFF\x00\x00\x00\x00WEBP1234";
        let other = b"raw-bytes";

        for (bytes, ext) in [
            (png.as_slice(), "png"),
            (jpg.as_slice(), "jpg"),
            (webp.as_slice(), "webp"),
            (other.as_slice(), "img"),
        ] {
            let art = Art::write(&dir, bytes).expect("write art");
            let path = art.0.clone();
            assert_eq!(path.extension().and_then(|s| s.to_str()), Some(ext));
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);

            let meta = metadata_map(&Track::file("t").metadata(0, Some(&art)));
            assert!(
                meta["mpris:artUrl"]
                    .get::<String>()
                    .unwrap()
                    .starts_with("file://")
            );
            drop(art);
            assert!(!path.exists(), "art file must unlink on Drop");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_suppresses_unchanged_properties() {
        let mut current = Properties::from([
            ("PlaybackStatus", "Paused".to_variant()),
            ("Volume", 0.5f64.to_variant()),
        ]);
        let same = changed(
            &mut current,
            Properties::from([
                ("PlaybackStatus", "Paused".to_variant()),
                ("Volume", 0.5f64.to_variant()),
            ]),
        );
        assert!(same.is_empty());

        let diff = changed(
            &mut current,
            Properties::from([
                ("PlaybackStatus", "Playing".to_variant()),
                ("Volume", 0.5f64.to_variant()),
            ]),
        );
        assert_eq!(diff.len(), 1);
        assert_eq!(
            diff["PlaybackStatus"].get::<String>().as_deref(),
            Some("Playing")
        );
    }

    #[test]
    fn command_dispatch_validates_capabilities_trackid_and_bounds() {
        let commands = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&commands);
        let pos = Rc::new(Cell::new(10_000_000i64));
        let pos_read = Rc::clone(&pos);
        let service = MprisService::new_unexported(
            Track::file("clip.mp4"),
            move |cmd| sink.borrow_mut().push(cmd),
            move || pos_read.get(),
        );
        service.length.set(30_000_000);

        // Next / Previous blocked until navigation enables them.
        service.call("Next", &().to_variant());
        service.call("Previous", &().to_variant());
        assert!(commands.borrow().is_empty());

        service.navigation(true, true);
        service.call("Next", &().to_variant());
        service.call("Previous", &().to_variant());

        // Seek clamps lower bound to 0 and advances to Next when past duration.
        service.call("Seek", &(-25_000_000i64,).to_variant());
        service.call("Seek", &(5_000_000i64,).to_variant());
        service.call("Seek", &(25_000_000i64,).to_variant());

        // SetPosition ignores wrong trackid, negative, or past-duration positions.
        let good_id = service.track.borrow().id.clone();
        let bad_id = ObjectPath::try_from("/io/github/_12331ms/Bilinux/track/999999").unwrap();
        service.call("SetPosition", &(bad_id, 5_000_000i64).to_variant());
        service.call("SetPosition", &(good_id.clone(), -1i64).to_variant());
        service.call(
            "SetPosition",
            &(good_id.clone(), 40_000_000i64).to_variant(),
        );
        service.call("SetPosition", &(good_id, 12_000_000i64).to_variant());

        // Writable properties clamp finite inputs and reject NaN/inf.
        assert!(!service.set("Volume", f64::NAN.to_variant()));
        assert!(service.set("Volume", 1.5f64.to_variant()));
        assert!(service.set("Rate", 3.0f64.to_variant()));
        assert!(service.set("Rate", 0.1f64.to_variant()));
        assert!(service.set("Fullscreen", true.to_variant()));

        service.call("Stop", &().to_variant());
        assert_eq!(
            service.props.borrow()["PlaybackStatus"]
                .get::<String>()
                .as_deref(),
            Some("Stopped")
        );

        assert_eq!(
            *commands.borrow(),
            vec![
                Command::Step(true),
                Command::Step(false),
                Command::SeekTo(0),
                Command::SeekTo(15_000_000),
                Command::Step(true),
                Command::SeekTo(12_000_000),
                Command::Volume(1.0),
                Command::Rate(2.0),
                Command::Rate(0.5),
                Command::Fullscreen(true),
                Command::Stop,
            ]
        );
    }

    #[test]
    fn live_service_blocks_seek_and_ignores_rate_writes() {
        let commands = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&commands);
        let live = Track::room(&bili_api::LiveRoom {
            room_id: 1,
            uid: 2,
            uname: None,
            title: "live".into(),
            cover: String::new(),
            status: bili_api::LiveStatus::Live,
            online: None,
            live_time: None,
        });
        let service =
            MprisService::new_unexported(live, move |cmd| sink.borrow_mut().push(cmd), || 999);
        assert_eq!(service.position(), 0);
        service.call("Seek", &(5_000_000i64,).to_variant());
        assert!(service.set("Rate", 2.0f64.to_variant()));
        assert!(commands.borrow().is_empty());
    }

    // Run under an isolated bus:
    // dbus-run-session -- cargo test -p bilinux mpris::tests::dbus_round_trip -- --ignored --exact
    #[test]
    #[ignore = "requires isolated dbus-run-session"]
    fn dbus_round_trip() {
        let ctx = glib::MainContext::default();
        let pump = |until: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                while ctx.iteration(false) {}
                if until() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            until()
        };

        let commands = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&commands);
        let pos = Rc::new(Cell::new(42_000_000i64));
        let pos_read = Rc::clone(&pos);
        let track = Track::from_content(&VodContent::Archive(sample_archive(true)), 102);
        let track_path = track.id.clone();
        let service = MprisService::new(
            track,
            move |cmd| sink.borrow_mut().push(cmd),
            move || pos_read.get(),
        );
        service.length.set(150_000_000);
        service.navigation(false, true);
        service.update(PLAYER, [("PlaybackStatus", "Playing".to_variant())]);

        assert!(
            pump(&|| service.export.borrow().is_some()),
            "MPRIS object should register on isolated session bus"
        );

        let client =
            gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).expect("session bus");
        let prop_signals = Rc::new(RefCell::new(Vec::<String>::new()));
        let seek_signals = Rc::new(RefCell::new(Vec::<i64>::new()));
        let prop_sink = Rc::clone(&prop_signals);
        let prop_sub = client.subscribe_to_signal(
            Some(NAME),
            Some(PROPERTIES),
            Some("PropertiesChanged"),
            Some(PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let Some((iface, changed, _)) =
                    signal
                        .parameters
                        .get::<(String, BTreeMap<String, Variant>, Vec<String>)>()
                    && iface == PLAYER
                {
                    prop_sink.borrow_mut().extend(changed.into_keys());
                }
            },
        );
        let seek_sink = Rc::clone(&seek_signals);
        let seek_sub = client.subscribe_to_signal(
            Some(NAME),
            Some(PLAYER),
            Some("Seeked"),
            Some(PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let Some((pos_us,)) = signal.parameters.get::<(i64,)>() {
                    seek_sink.borrow_mut().push(pos_us);
                }
            },
        );

        let call_sync = |iface: &str, method: &str, params: Option<&Variant>| -> Variant {
            let reply: Rc<RefCell<Option<Result<Variant, glib::Error>>>> =
                Rc::new(RefCell::new(None));
            let done = Rc::clone(&reply);
            client.call(
                Some(NAME),
                PATH,
                iface,
                method,
                params,
                None,
                gio::DBusCallFlags::NONE,
                3_000,
                gio::Cancellable::NONE,
                move |res| {
                    *done.borrow_mut() = Some(res);
                },
            );
            assert!(pump(&|| reply.borrow().is_some()), "D-Bus call {method}");
            reply.borrow_mut().take().unwrap().expect(method)
        };

        let get_prop = |iface: &str, prop: &str| -> Variant {
            let res = call_sync(PROPERTIES, "Get", Some(&(iface, prop).to_variant()));
            res.child_value(0).as_variant().expect("boxed variant")
        };

        assert_eq!(
            get_prop(ROOT, "Identity").get::<String>().as_deref(),
            Some("bilinux")
        );
        assert_eq!(
            get_prop(ROOT, "DesktopEntry").get::<String>().as_deref(),
            Some(APP_ID)
        );
        assert_eq!(
            get_prop(PLAYER, "PlaybackStatus")
                .get::<String>()
                .as_deref(),
            Some("Playing")
        );
        assert_eq!(get_prop(PLAYER, "Position").get::<i64>(), Some(42_000_000));
        assert_eq!(get_prop(PLAYER, "CanGoNext").get::<bool>(), Some(true));
        let meta = metadata_map(&get_prop(PLAYER, "Metadata"));
        assert_eq!(
            meta["xesam:title"].get::<String>().as_deref(),
            Some("示例视频 · 第二话")
        );

        // Emit PropertiesChanged and Seeked signals.
        service.update(PLAYER, [("PlaybackStatus", "Paused".to_variant())]);
        service.signal(PLAYER, "Seeked", &(15_000_000i64,).to_variant());
        assert!(pump(&|| {
            prop_signals.borrow().iter().any(|k| k == "PlaybackStatus")
                && seek_signals.borrow().as_slice() == [15_000_000]
        }));

        // Invoke control methods and writable properties over D-Bus.
        call_sync(PLAYER, "PlayPause", None);
        call_sync(PLAYER, "Next", None);
        call_sync(PLAYER, "Seek", Some(&(3_000_000i64,).to_variant()));
        call_sync(
            PLAYER,
            "SetPosition",
            Some(&(track_path, 20_000_000i64).to_variant()),
        );
        call_sync(
            PROPERTIES,
            "Set",
            Some(&(PLAYER, "Volume", 0.75f64.to_variant()).to_variant()),
        );
        call_sync(ROOT, "Raise", None);

        assert_eq!(
            *commands.borrow(),
            vec![
                Command::PlayPause,
                Command::Step(true),
                Command::SeekTo(45_000_000),
                Command::SeekTo(20_000_000),
                Command::Volume(0.75),
                Command::Raise,
            ]
        );

        drop(prop_sub);
        drop(seek_sub);
        drop(service);
        assert!(pump(&|| {
            let reply: Rc<RefCell<Option<Result<Variant, glib::Error>>>> =
                Rc::new(RefCell::new(None));
            let done = Rc::clone(&reply);
            client.call(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                Some(&(NAME,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1_000,
                gio::Cancellable::NONE,
                move |res| {
                    *done.borrow_mut() = Some(res);
                },
            );
            while reply.borrow().is_none() {
                ctx.iteration(false);
            }
            reply
                .borrow_mut()
                .take()
                .unwrap()
                .ok()
                .and_then(|v| v.get::<(bool,)>())
                == Some((false,))
        }));
    }
}
