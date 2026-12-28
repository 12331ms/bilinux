//! Headless render probe (M0 acceptance A2).
//!
//! Creates an off-screen desktop-GL context through EGL (device platform,
//! falling back to Mesa surfaceless), attaches mpv's OpenGL renderer to a
//! 1920x1080 RGBA8 FBO and renders every frame mpv announces for `--seconds`
//! of wall time, then prints one summary line on stdout:
//!
//! ```text
//! probe hwdec=nvdec frames=903 seconds=15.0 drops=0 delayed=0 vf_fps=60.000
//! ```
//!
//! Usage: `headless_probe [--hwdec <v>] [--seconds <N>] [--ao <v>] [--gles]
//! [--dmabuf [--size WxH]] [--vf-toggle] <file>`
//!
//! - `--dmabuf` exercises video path 2 instead: `player::RenderThread` (own
//!   EGL device context, GLES 3.2, dmabuf-exported render targets, EGL fence
//!   instead of `glFinish`). The consumer holds the latest frame and releases
//!   the previous one, like a compositor would. `--size` sets the buffer size
//!   (default 1920x1080).
//! - `--vf-toggle` adds `@bilinux-dmfps:fps=60` at 1.5 s of playback and
//!   removes it at 3 s, printing `hwdec-current` / drops / frames before,
//!   during, and after. Use with `--dmabuf` (`vo=null` reports `hwdec=no`).
//! - Both modes print `probe: cpu ...` on stderr: CPU time of the rendering
//!   thread and of the whole process between the first and last frame.
//!
//! - `seconds` is wall-clock time measured from the first rendered frame to
//!   the last one; with `video-sync=audio` it equals playback time (mpv
//!   paces frames against the audio clock, and `render` blocks until each
//!   frame's target time).
//! - Audio goes to `ao=null` by default so the probe never makes sound; the
//!   null AO still advances a real-time audio clock, so pacing stays
//!   identical to a real output.
//!
//! Diagnostics (EGL platform, device, GL renderer, mpv logs) go to stderr;
//! `RUST_LOG` controls their verbosity (`RUST_LOG=mpv=debug` for mpv `-v`).

use std::error::Error;
use std::ffi::{CStr, c_char, c_void};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use khronos_egl as egl;
use player::{
    Frame, FrameSink, Player, PlayerOptions, RenderThread, RenderThreadOptions, VideoRenderer,
};

type BoxError = Box<dyn Error>;
type Egl = egl::DynamicInstance<egl::EGL1_5>;

const WIDTH: i32 = 1920;
const HEIGHT: i32 = 1080;
const PREFERRED_RENDER_NODE: &str = "/dev/dri/renderD128";

// EGL extension constants not exported by khronos-egl.
const EGL_PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;
const EGL_PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
const EGL_DRM_DEVICE_FILE_EXT: egl::Int = 0x3233;
const EGL_DRM_RENDER_NODE_FILE_EXT: egl::Int = 0x3377;

type EglDevice = *mut c_void;
type QueryDevicesExt =
    unsafe extern "system" fn(max: egl::Int, devices: *mut EglDevice, num: *mut egl::Int) -> u32;
type QueryDeviceStringExt =
    unsafe extern "system" fn(device: EglDevice, name: egl::Int) -> *const c_char;

// ---------------------------------------------------------------------------
// GL function table (resolved through eglGetProcAddress).

mod gl {
    pub type Enum = u32;
    pub const TEXTURE_2D: Enum = 0x0DE1;
    pub const RGBA8: i32 = 0x8058;
    pub const RGBA: Enum = 0x1908;
    pub const UNSIGNED_BYTE: Enum = 0x1401;
    pub const TEXTURE_MIN_FILTER: Enum = 0x2801;
    pub const TEXTURE_MAG_FILTER: Enum = 0x2800;
    pub const LINEAR: i32 = 0x2601;
    pub const FRAMEBUFFER: Enum = 0x8D40;
    pub const COLOR_ATTACHMENT0: Enum = 0x8CE0;
    pub const FRAMEBUFFER_COMPLETE: Enum = 0x8CD5;
    pub const VENDOR: Enum = 0x1F00;
    pub const RENDERER: Enum = 0x1F01;
    pub const VERSION: Enum = 0x1F02;
}

/// Declares the GL function table and its loader in one place, so each
/// function's name and prototype are written once.
macro_rules! gl_functions {
    ($($field:ident: $name:literal => fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Gl {
            $($field: unsafe extern "system" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Gl {
            /// Resolves every function; the GL context must be current.
            fn load() -> Result<Self, BoxError> {
                Ok(Self {
                    $($field: {
                        let p = get_proc_address(
                            CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes())?,
                        );
                        if p.is_null() {
                            return Err(format!("GL function {} not found", $name).into());
                        }
                        // SAFETY: `p` is the address eglGetProcAddress
                        // returned for this GL entry point, and the target
                        // type is its C prototype.
                        unsafe {
                            std::mem::transmute::<
                                *mut c_void,
                                unsafe extern "system" fn($($arg),*) $(-> $ret)?,
                            >(p)
                        }
                    },)*
                })
            }
        }
    };
}

gl_functions! {
    get_string: "glGetString" => fn(gl::Enum) -> *const u8;
    gen_textures: "glGenTextures" => fn(i32, *mut u32);
    delete_textures: "glDeleteTextures" => fn(i32, *const u32);
    bind_texture: "glBindTexture" => fn(gl::Enum, u32);
    tex_parameteri: "glTexParameteri" => fn(gl::Enum, gl::Enum, i32);
    tex_image_2d: "glTexImage2D" =>
        fn(gl::Enum, i32, i32, i32, i32, i32, gl::Enum, gl::Enum, *const c_void);
    gen_framebuffers: "glGenFramebuffers" => fn(i32, *mut u32);
    delete_framebuffers: "glDeleteFramebuffers" => fn(i32, *const u32);
    bind_framebuffer: "glBindFramebuffer" => fn(gl::Enum, u32);
    framebuffer_texture_2d: "glFramebufferTexture2D" =>
        fn(gl::Enum, gl::Enum, gl::Enum, u32, i32);
    check_framebuffer_status: "glCheckFramebufferStatus" => fn(gl::Enum) -> gl::Enum;
    finish: "glFinish" => fn();
}

impl Gl {
    fn string(&self, name: gl::Enum) -> String {
        // SAFETY: a context is current; glGetString returns NULL or a static
        // NUL-terminated string.
        let p = unsafe { (self.get_string)(name) };
        if p.is_null() {
            return "?".to_owned();
        }
        // SAFETY: non-null, NUL-terminated per the GL spec.
        unsafe { CStr::from_ptr(p.cast()) }
            .to_string_lossy()
            .into_owned()
    }
}

/// `eglGetProcAddress` of the loaded libEGL, used by both the probe and mpv.
type RawGetProc = unsafe extern "system" fn(*const c_char) -> *mut c_void;
static EGL_GET_PROC: OnceLock<RawGetProc> = OnceLock::new();

fn get_proc_address(name: &CStr) -> *mut c_void {
    match EGL_GET_PROC.get() {
        // SAFETY: `f` is eglGetProcAddress; `name` is NUL-terminated.
        Some(f) => unsafe { f(name.as_ptr()) },
        None => std::ptr::null_mut(),
    }
}

// ---------------------------------------------------------------------------
// EGL setup.

struct GlContext {
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
}

impl Drop for GlContext {
    fn drop(&mut self) {
        // Best effort teardown at process end; failures are irrelevant here.
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

fn client_extensions(egl: &Egl) -> String {
    egl.query_string(None, egl::EXTENSIONS)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn has_ext(list: &str, name: &str) -> bool {
    list.split_ascii_whitespace().any(|e| e == name)
}

fn proc_or_err(name: &CStr) -> Result<*mut c_void, BoxError> {
    let p = get_proc_address(name);
    if p.is_null() {
        Err(format!("{} not available", name.to_string_lossy()).into())
    } else {
        Ok(p)
    }
}

/// Candidate EGL displays in order of preference, each with a description.
fn candidate_displays(egl: &Egl) -> Vec<(String, egl::Display)> {
    let exts = client_extensions(egl);
    let mut out = Vec::new();

    if has_ext(&exts, "EGL_EXT_platform_device")
        && (has_ext(&exts, "EGL_EXT_device_enumeration") || has_ext(&exts, "EGL_EXT_device_base"))
    {
        match enumerate_devices() {
            Ok(mut devices) => {
                // Preferred render node first, then the rest in EGL order.
                devices.sort_by_key(|d| d.render_node.as_deref() != Some(PREFERRED_RENDER_NODE));
                for d in devices {
                    // SAFETY: `d.handle` is an EGLDeviceEXT from eglQueryDevicesEXT.
                    let display = unsafe {
                        egl.get_platform_display(
                            EGL_PLATFORM_DEVICE_EXT,
                            d.handle,
                            &[egl::ATTRIB_NONE],
                        )
                    };
                    match display {
                        Ok(disp) => out.push((format!("device {}", d.describe()), disp)),
                        Err(e) => eprintln!("probe: device {}: no display: {e}", d.describe()),
                    }
                }
            }
            Err(e) => eprintln!("probe: EGL device enumeration failed: {e}"),
        }
    } else {
        eprintln!("probe: EGL_EXT_platform_device not supported");
    }

    if has_ext(&exts, "EGL_MESA_platform_surfaceless") {
        // SAFETY: the surfaceless platform takes EGL_DEFAULT_DISPLAY.
        let display = unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_SURFACELESS_MESA,
                egl::DEFAULT_DISPLAY,
                &[egl::ATTRIB_NONE],
            )
        };
        match display {
            Ok(disp) => out.push(("surfaceless (Mesa)".to_owned(), disp)),
            Err(e) => eprintln!("probe: surfaceless platform: no display: {e}"),
        }
    }
    out
}

struct Device {
    handle: EglDevice,
    index: usize,
    render_node: Option<String>,
    device_file: Option<String>,
}

impl Device {
    fn describe(&self) -> String {
        format!(
            "#{} render_node={} drm={}",
            self.index,
            self.render_node.as_deref().unwrap_or("-"),
            self.device_file.as_deref().unwrap_or("-")
        )
    }
}

fn enumerate_devices() -> Result<Vec<Device>, BoxError> {
    // SAFETY: the addresses are the named EGL extension entry points, whose
    // prototypes match the declared types.
    let (query_devices, query_string) = unsafe {
        (
            std::mem::transmute::<*mut c_void, QueryDevicesExt>(proc_or_err(
                c"eglQueryDevicesEXT",
            )?),
            std::mem::transmute::<*mut c_void, QueryDeviceStringExt>(proc_or_err(
                c"eglQueryDeviceStringEXT",
            )?),
        )
    };
    let mut handles = [std::ptr::null_mut(); 16];
    let mut num: egl::Int = 0;
    // SAFETY: the buffer holds `handles.len()` entries.
    let ok = unsafe { query_devices(handles.len() as egl::Int, handles.as_mut_ptr(), &mut num) };
    if ok != egl::TRUE {
        return Err("eglQueryDevicesEXT failed".into());
    }
    let n = usize::try_from(num).unwrap_or(0).min(handles.len());
    let query = |dev: EglDevice, name: egl::Int| -> Option<String> {
        // SAFETY: `dev` is a valid device; returns NULL or a static string.
        let p = unsafe { query_string(dev, name) };
        // SAFETY: non-null, NUL-terminated per the extension spec.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    };
    Ok(handles[..n]
        .iter()
        .enumerate()
        .map(|(index, &handle)| {
            let exts = query(handle, egl::EXTENSIONS).unwrap_or_default();
            let render_node = has_ext(&exts, "EGL_EXT_device_drm_render_node")
                .then(|| query(handle, EGL_DRM_RENDER_NODE_FILE_EXT))
                .flatten();
            let device_file = has_ext(&exts, "EGL_EXT_device_drm")
                .then(|| query(handle, EGL_DRM_DEVICE_FILE_EXT))
                .flatten();
            Device {
                handle,
                index,
                render_node,
                device_file,
            }
        })
        .collect())
}

/// Desktop-GL core context (or GLES 3.2 with `gles`, matching what GTK 4.24
/// gives a GLArea by default) without a surface, made current on this thread.
fn create_context(egl: &Egl, display: egl::Display, gles: bool) -> Result<egl::Context, BoxError> {
    let (major, minor) = egl.initialize(display)?;
    let exts = egl
        .query_string(Some(display), egl::EXTENSIONS)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !has_ext(&exts, "EGL_KHR_surfaceless_context") {
        let _ = egl.terminate(display); // best effort, display unusable anyway
        return Err("EGL_KHR_surfaceless_context missing".into());
    }
    let vendor = egl
        .query_string(Some(display), egl::VENDOR)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    eprintln!("probe: EGL {major}.{minor} vendor={vendor}");

    egl.bind_api(if gles {
        egl::OPENGL_ES_API
    } else {
        egl::OPENGL_API
    })?;
    let config = egl
        .choose_first_config(
            display,
            &[
                egl::RENDERABLE_TYPE,
                if gles {
                    egl::OPENGL_ES3_BIT
                } else {
                    egl::OPENGL_BIT
                },
                // 0 = no surface type required (we never create a surface).
                egl::SURFACE_TYPE,
                0,
                egl::RED_SIZE,
                8,
                egl::GREEN_SIZE,
                8,
                egl::BLUE_SIZE,
                8,
                egl::NONE,
            ],
        )?
        .ok_or("no EGL config with desktop OpenGL")?;
    // Prefer 4.6 core (what GTK's GLArea gets on NVIDIA); fall back to 3.3
    // core, the minimum mpv's GL renderer needs.
    let mut context = Err(egl::Error::BadMatch);
    let versions: &[(i32, i32)] = if gles { &[(3, 2)] } else { &[(4, 6), (3, 3)] };
    let profile = if gles {
        egl::NONE
    } else {
        egl::CONTEXT_OPENGL_PROFILE_MASK
    };
    for &(major, minor) in versions {
        context = egl.create_context(
            display,
            config,
            None,
            &[
                egl::CONTEXT_MAJOR_VERSION,
                major,
                egl::CONTEXT_MINOR_VERSION,
                minor,
                profile,
                egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                egl::NONE,
            ],
        );
        if context.is_ok() {
            break;
        }
    }
    let context = context?;
    if let Err(e) = egl.make_current(display, None, None, Some(context)) {
        let _ = egl.destroy_context(display, context); // best effort cleanup
        return Err(e.into());
    }
    Ok(context)
}

fn init_gl(gles: bool) -> Result<GlContext, BoxError> {
    // SAFETY: loading the system libEGL; its initializers are trusted.
    let egl = unsafe { Egl::load_required() }.map_err(|e| format!("load libEGL.so.1: {e}"))?;
    let raw = load_raw_get_proc()?;
    // Ignore "already set": init_gl runs once per process.
    let _ = EGL_GET_PROC.set(raw);

    let mut last_err: Option<BoxError> = None;
    for (desc, display) in candidate_displays(&egl) {
        match create_context(&egl, display, gles) {
            Ok(context) => {
                eprintln!("probe: EGL platform: {desc}");
                return Ok(GlContext {
                    egl,
                    display,
                    context,
                });
            }
            Err(e) => {
                eprintln!("probe: {desc}: {e}");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| "no usable EGL display".into()))
}

/// Keeps libEGL loaded for the process lifetime so the raw
/// `eglGetProcAddress` pointer stays valid.
static EGL_LIB: OnceLock<libloading::Library> = OnceLock::new();

/// Raw `eglGetProcAddress` (khronos-egl only exposes an allocating `&str`
/// wrapper; mpv needs a plain function taking a C string).
fn load_raw_get_proc() -> Result<RawGetProc, BoxError> {
    // SAFETY: dlopen of the system libEGL (already loaded by khronos-egl, so
    // this only bumps the refcount).
    let lib = unsafe { libloading::Library::new("libEGL.so.1") }?;
    let lib = EGL_LIB.get_or_init(|| lib);
    // SAFETY: eglGetProcAddress has exactly the RawGetProc prototype.
    let sym = unsafe { lib.get::<RawGetProc>(b"eglGetProcAddress\0") }?;
    Ok(*sym)
}

// ---------------------------------------------------------------------------
// Off-screen target.

struct Fbo<'a> {
    gl: &'a Gl,
    fbo: u32,
    tex: u32,
}

impl<'a> Fbo<'a> {
    fn new(gl: &'a Gl) -> Result<Self, BoxError> {
        let (mut fbo, mut tex) = (0u32, 0u32);
        // SAFETY: the GL context is current; all pointers are to locals.
        let status = unsafe {
            (gl.gen_textures)(1, &mut tex);
            (gl.bind_texture)(gl::TEXTURE_2D, tex);
            (gl.tex_parameteri)(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR);
            (gl.tex_parameteri)(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR);
            (gl.tex_image_2d)(
                gl::TEXTURE_2D,
                0,
                gl::RGBA8,
                WIDTH,
                HEIGHT,
                0,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                std::ptr::null(),
            );
            (gl.bind_texture)(gl::TEXTURE_2D, 0);
            (gl.gen_framebuffers)(1, &mut fbo);
            (gl.bind_framebuffer)(gl::FRAMEBUFFER, fbo);
            (gl.framebuffer_texture_2d)(
                gl::FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                tex,
                0,
            );
            let status = (gl.check_framebuffer_status)(gl::FRAMEBUFFER);
            (gl.bind_framebuffer)(gl::FRAMEBUFFER, 0);
            status
        };
        let this = Self { gl, fbo, tex };
        if status != gl::FRAMEBUFFER_COMPLETE {
            return Err(format!("FBO incomplete: {status:#x}").into());
        }
        Ok(this)
    }
}

impl Drop for Fbo<'_> {
    fn drop(&mut self) {
        // SAFETY: the context is still current (dropped before GlContext).
        unsafe {
            (self.gl.delete_framebuffers)(1, &self.fbo);
            (self.gl.delete_textures)(1, &self.tex);
        }
    }
}

// ---------------------------------------------------------------------------

struct Args {
    hwdec: String,
    seconds: f64,
    ao: String,
    gles: bool,
    dmabuf: bool,
    vf_toggle: bool,
    size: (u32, u32),
    file: String,
}

const VF_LABEL: &str = "@bilinux-dmfps:fps=60";
const VF_ADD_AT: f64 = 1.5;
const VF_REMOVE_AT: f64 = 3.0;
const VF_DURING_AT: f64 = 2.25;
const VF_AFTER_AT: f64 = 3.75;

fn parse_args() -> Result<Args, BoxError> {
    let mut hwdec = "nvdec".to_owned();
    let mut seconds: f64 = 15.0;
    let mut ao = "null".to_owned();
    let mut gles = false;
    let mut dmabuf = false;
    let mut vf_toggle = false;
    let mut size = (WIDTH as u32, HEIGHT as u32);
    let mut file = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--hwdec" => hwdec = value("--hwdec")?,
            "--seconds" => seconds = value("--seconds")?.parse()?,
            "--ao" => ao = value("--ao")?,
            "--gles" => gles = true,
            "--dmabuf" => dmabuf = true,
            "--vf-toggle" => vf_toggle = true,
            "--size" => {
                let v = value("--size")?;
                let (w, h) = v.split_once('x').ok_or("--size needs WxH")?;
                size = (w.parse()?, h.parse()?);
            }
            "-h" | "--help" => {
                return Err(
                    "usage: headless_probe [--hwdec <v>] [--seconds <N>] [--ao <v>] [--gles] [--dmabuf [--size WxH]] [--vf-toggle] <file>".into(),
                );
            }
            s if s.starts_with("--") => return Err(format!("unknown option {s}").into()),
            _ => file = Some(arg),
        }
    }
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("--seconds must be positive".into());
    }
    if vf_toggle && seconds < VF_AFTER_AT + 0.5 {
        seconds = VF_AFTER_AT + 0.5;
    }
    Ok(Args {
        hwdec,
        seconds,
        ao,
        gles,
        dmabuf,
        vf_toggle,
        size,
        file: file.ok_or("missing <file>")?,
    })
}

struct VfToggle {
    added: bool,
    removed: bool,
    during: bool,
    after: bool,
}

impl VfToggle {
    fn new(enabled: bool) -> Option<Self> {
        enabled.then_some(Self {
            added: false,
            removed: false,
            during: false,
            after: false,
        })
    }

    fn tick(&mut self, player: &Player, elapsed: f64, frames: u64) {
        if !self.added && elapsed >= VF_ADD_AT {
            snapshot_vf(player, frames, "before");
            match player.command("vf", &["add", VF_LABEL]) {
                Ok(()) => eprintln!("probe vf-toggle added {VF_LABEL}"),
                Err(e) => eprintln!("probe vf-toggle add failed: {e}"),
            }
            self.added = true;
        }
        if self.added && !self.during && elapsed >= VF_DURING_AT {
            snapshot_vf(player, frames, "during");
            self.during = true;
        }
        if self.added && !self.removed && elapsed >= VF_REMOVE_AT {
            snapshot_vf(player, frames, "before-remove");
            match player.command("vf", &["remove", "@bilinux-dmfps"]) {
                Ok(()) => eprintln!("probe vf-toggle removed @bilinux-dmfps"),
                Err(e) => eprintln!("probe vf-toggle remove failed: {e}"),
            }
            self.removed = true;
        }
        if self.removed && !self.after && elapsed >= VF_AFTER_AT {
            snapshot_vf(player, frames, "after");
            self.after = true;
        }
    }
}

fn snapshot_vf(player: &Player, frames: u64, label: &str) {
    let hw: String = player.get("hwdec-current").unwrap_or_default();
    let hw = if hw.is_empty() { "none" } else { hw.as_str() };
    let drops: i64 = player.get("frame-drop-count").unwrap_or(-1);
    let fps: f64 = player.get("estimated-vf-fps").unwrap_or(0.0);
    eprintln!("probe vf-toggle {label} hwdec={hw} frames={frames} drops={drops} vf_fps={fps:.3}");
}

/// Wakeup flag set by mpv's update callback (on an mpv thread).
#[derive(Default)]
struct Wakeup {
    pending: Mutex<bool>,
    cond: Condvar,
}

impl Wakeup {
    fn notify(&self) {
        // A poisoned lock only happens if the main thread panicked; then the
        // notification no longer matters.
        if let Ok(mut p) = self.pending.lock() {
            *p = true;
            self.cond.notify_one();
        }
    }

    /// Waits up to `timeout` for a notification; returns whether one arrived.
    fn wait(&self, timeout: Duration) -> bool {
        let Ok(guard) = self.pending.lock() else {
            return false;
        };
        let Ok((mut guard, _)) = self.cond.wait_timeout_while(guard, timeout, |p| !*p) else {
            return false;
        };
        std::mem::take(&mut *guard)
    }
}

struct Summary {
    hwdec: String,
    frames: u64,
    seconds: f64,
    drops: i64,
    delayed: i64,
    vf_fps: f64,
    /// CPU seconds of the rendering thread / whole process between the
    /// first and the last rendered frame.
    thread_cpu: f64,
    process_cpu: f64,
}

/// CPU time of a clock (`CLOCK_THREAD_CPUTIME_ID` / `CLOCK_PROCESS_CPUTIME_ID`).
fn cpu_seconds(clock: libc::clockid_t) -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out pointer; both clocks always exist on Linux.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

fn run(args: &Args) -> Result<Summary, BoxError> {
    if args.dmabuf {
        return run_dmabuf(args);
    }
    let ctx = init_gl(args.gles)?;
    let gl = Gl::load()?;
    eprintln!(
        "probe: GL_VENDOR={} GL_RENDERER={} GL_VERSION={}",
        gl.string(gl::VENDOR),
        gl.string(gl::RENDERER),
        gl.string(gl::VERSION)
    );
    let fbo = Fbo::new(&gl)?;

    let player = Player::new(&PlayerOptions {
        hwdec: args.hwdec.clone(),
        extra: vec![("ao".to_owned(), args.ao.clone())],
        ..Default::default()
    })?;
    // SAFETY: the EGL context is current on this thread and stays current
    // until `renderer` is dropped (before `ctx`); no Wayland display needed.
    let mut renderer = unsafe { VideoRenderer::new(&player, get_proc_address, None) }?;
    let wakeup = Arc::new(Wakeup::default());
    let cb_wakeup = Arc::clone(&wakeup);
    renderer.set_update_callback(move || cb_wakeup.notify());

    player.load(&args.file)?;
    player.set_pause(false)?;

    let budget = Duration::from_secs_f64(args.seconds);
    let started = Instant::now();
    let mut first: Option<Instant> = None;
    let mut last = started;
    let mut frames = 0u64;
    let mut hwdec_logged = false;
    let mut vf = VfToggle::new(args.vf_toggle);
    let (mut thread_cpu0, mut process_cpu0) = (0.0, 0.0);
    let (mut thread_cpu1, mut process_cpu1) = (0.0, 0.0);
    loop {
        if first.is_none() && started.elapsed() > Duration::from_secs(10) {
            return Err("no video frame within 10 s".into());
        }
        if let Some(f) = first {
            if last.duration_since(f) >= budget {
                break;
            }
            // Without this a stall (EOF with keep-open, decoder hang) would
            // spin until the caller's timeout and print no summary at all.
            if last.elapsed() > Duration::from_secs(5) {
                return Err(format!("playback stalled after {frames} frames").into());
            }
        }
        if !wakeup.wait(Duration::from_millis(500)) {
            continue;
        }
        if !renderer.needs_frame() {
            continue;
        }
        // Block until the frame's target time: mpv paces this loop.
        renderer.render(fbo.fbo as i32, WIDTH, HEIGHT, false, true)?;
        // SAFETY: the context is current.
        unsafe { (gl.finish)() };
        last = Instant::now();
        frames += 1;
        thread_cpu1 = cpu_seconds(libc::CLOCK_THREAD_CPUTIME_ID);
        process_cpu1 = cpu_seconds(libc::CLOCK_PROCESS_CPUTIME_ID);
        if first.is_none() {
            first = Some(last);
            (thread_cpu0, process_cpu0) = (thread_cpu1, process_cpu1);
        }
        if !hwdec_logged && frames >= 2 {
            let hw: String = player.get("hwdec-current").unwrap_or_default();
            eprintln!("probe: playback started, hwdec-current={hw:?}");
            hwdec_logged = true;
        }
        if let (Some(vf), Some(f)) = (vf.as_mut(), first) {
            vf.tick(&player, last.duration_since(f).as_secs_f64(), frames);
        }
    }
    let seconds = first.map_or(0.0, |f| last.duration_since(f).as_secs_f64());

    let summary = Summary {
        hwdec: player.get("hwdec-current").unwrap_or_default(),
        frames,
        seconds,
        drops: player.get("frame-drop-count").unwrap_or(-1),
        delayed: player.get("vo-delayed-frame-count").unwrap_or(-1),
        vf_fps: player.get("estimated-vf-fps").unwrap_or(0.0),
        thread_cpu: thread_cpu1 - thread_cpu0,
        process_cpu: process_cpu1 - process_cpu0,
    };
    if let Ok(pos) = player.get::<f64>("time-pos") {
        eprintln!("probe: time-pos={pos:.3} wall={seconds:.3}");
    }

    // Teardown order: render context (needs the GL context current), then
    // the player, then GL objects, then the EGL context.
    drop(renderer);
    drop(player);
    drop(fbo);
    drop(ctx);
    Ok(summary)
}

// ---------------------------------------------------------------------------
// --dmabuf: video path 2 through player::RenderThread.

#[derive(Default)]
struct DmabufProgress {
    frames: u64,
    first: Option<Instant>,
    last: Option<Instant>,
    thread_cpu: (f64, f64),
    process_cpu: (f64, f64),
    format: Option<String>,
}

#[derive(Default)]
struct DmabufShared {
    progress: Mutex<DmabufProgress>,
    cond: Condvar,
}

/// Holds the newest frame (like a compositor showing it) and releases the
/// previous one.
struct ProbeSink {
    shared: Arc<DmabufShared>,
    held: Option<Frame>,
}

impl FrameSink for ProbeSink {
    fn deliver(&mut self, frame: Frame) {
        let now = Instant::now();
        let thread_cpu = cpu_seconds(libc::CLOCK_THREAD_CPUTIME_ID);
        let process_cpu = cpu_seconds(libc::CLOCK_PROCESS_CPUTIME_ID);
        if let Ok(mut p) = self.shared.progress.lock() {
            p.frames += 1;
            p.last = Some(now);
            p.thread_cpu.1 = thread_cpu;
            p.process_cpu.1 = process_cpu;
            if p.first.is_none() {
                p.first = Some(now);
                p.thread_cpu.0 = thread_cpu;
                p.process_cpu.0 = process_cpu;
                let fourcc: String = frame
                    .fourcc
                    .to_le_bytes()
                    .iter()
                    .map(|&b| b as char)
                    .collect();
                p.format = Some(format!(
                    "{}x{} {fourcc} modifier={:#x} stride={}",
                    frame.width, frame.height, frame.modifier, frame.stride
                ));
            }
        }
        self.shared.cond.notify_one();
        // Replacing drops (releases) the previous frame.
        self.held = Some(frame);
    }
}

fn run_dmabuf(args: &Args) -> Result<Summary, BoxError> {
    let player = Player::new(&PlayerOptions {
        hwdec: args.hwdec.clone(),
        extra: vec![("ao".to_owned(), args.ao.clone())],
        ..Default::default()
    })?;
    let shared = Arc::new(DmabufShared::default());
    let render = RenderThread::spawn(
        &player,
        RenderThreadOptions {
            size: Some(args.size),
            ..Default::default()
        },
        None,
        ProbeSink {
            shared: Arc::clone(&shared),
            held: None,
        },
    )?;
    eprintln!("probe: render thread: {}", render.description());

    player.load(&args.file)?;
    player.set_pause(false)?;

    let budget = Duration::from_secs_f64(args.seconds);
    let started = Instant::now();
    let mut hwdec_logged = false;
    let mut vf = VfToggle::new(args.vf_toggle);
    let progress = loop {
        let guard = shared
            .progress
            .lock()
            .map_err(|_| "progress lock poisoned")?;
        let (p, _) = shared
            .cond
            .wait_timeout(guard, Duration::from_millis(200))
            .map_err(|_| "progress lock poisoned")?;
        match (p.first, p.last) {
            (Some(f), Some(l)) => {
                let elapsed = l.duration_since(f);
                if elapsed >= budget {
                    break (
                        p.frames,
                        elapsed.as_secs_f64(),
                        p.thread_cpu,
                        p.process_cpu,
                        p.format.clone(),
                    );
                }
                if l.elapsed() > Duration::from_secs(5) {
                    return Err(format!("playback stalled after {} frames", p.frames).into());
                }
                let frames = p.frames;
                drop(p);
                if !hwdec_logged && frames >= 2 {
                    let hw: String = player.get("hwdec-current").unwrap_or_default();
                    eprintln!("probe: playback started, hwdec-current={hw:?}");
                    hwdec_logged = true;
                }
                if let Some(vf) = vf.as_mut() {
                    vf.tick(&player, elapsed.as_secs_f64(), frames);
                }
            }
            _ if started.elapsed() > Duration::from_secs(10) => {
                return Err("no video frame within 10 s".into());
            }
            _ => {}
        }
    };
    let (frames, seconds, thread_cpu, process_cpu, format) = progress;
    if let Some(format) = format {
        eprintln!("probe: dmabuf {format}");
    }
    let summary = Summary {
        hwdec: player.get("hwdec-current").unwrap_or_default(),
        frames,
        seconds,
        drops: player.get("frame-drop-count").unwrap_or(-1),
        delayed: player.get("vo-delayed-frame-count").unwrap_or(-1),
        vf_fps: player.get("estimated-vf-fps").unwrap_or(0.0),
        thread_cpu: thread_cpu.1 - thread_cpu.0,
        process_cpu: process_cpu.1 - process_cpu.0,
    };
    // Stops playback and the thread: render context, buffers and EGL go
    // away there.
    let t0 = Instant::now();
    drop(render);
    let t1 = Instant::now();
    drop(player);
    eprintln!(
        "probe: teardown render_thread={:.0} ms player={:.0} ms",
        (t1 - t0).as_secs_f64() * 1e3,
        t1.elapsed().as_secs_f64() * 1e3
    );
    Ok(summary)
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("probe: {e}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(s) => {
            if s.seconds > 0.0 {
                eprintln!(
                    "probe: cpu render_thread={:.1}% process={:.1}% ({:.3} ms/frame on the render thread)",
                    s.thread_cpu / s.seconds * 100.0,
                    s.process_cpu / s.seconds * 100.0,
                    s.thread_cpu * 1e3 / s.frames.max(1) as f64
                );
            }
            println!(
                "probe hwdec={} frames={} seconds={:.3} drops={} delayed={} vf_fps={:.3}",
                if s.hwdec.is_empty() { "none" } else { &s.hwdec },
                s.frames,
                s.seconds,
                s.drops,
                s.delayed,
                s.vf_fps
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("probe: error: {e}");
            ExitCode::FAILURE
        }
    }
}
