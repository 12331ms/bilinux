//! Off-screen EGL context for the render thread: EGL device platform (no
//! window system, no surface), GLES 3.2, plus the two EGL extensions the
//! dmabuf path needs (`EGL_MESA_image_dma_buf_export`, fences).
//!
//! Device choice matters: in a process that has GTK loaded, EGL enumerates two
//! devices for `/dev/dri/renderD128` (NVIDIA's, and Mesa's, which fails to
//! initialize). The NVIDIA one is identified by `EGL_NV_device_cuda`; mpv's
//! nvdec interop also needs it.

use std::ffi::{CStr, c_char, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Mutex, OnceLock};

use khronos_egl as egl;

use crate::{Error, Result};

pub(crate) type Egl = egl::DynamicInstance<egl::EGL1_5>;

const EGL_PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;
const EGL_DRM_DEVICE_FILE_EXT: egl::Int = 0x3233;
const EGL_DRM_RENDER_NODE_FILE_EXT: egl::Int = 0x3377;

type EglDevice = *mut c_void;
type QueryDevicesExt =
    unsafe extern "system" fn(max: egl::Int, devices: *mut EglDevice, num: *mut egl::Int) -> u32;
type QueryDeviceStringExt =
    unsafe extern "system" fn(device: EglDevice, name: egl::Int) -> *const c_char;
type ExportDmabufQueryMesa = unsafe extern "system" fn(
    display: *mut c_void,
    image: *mut c_void,
    fourcc: *mut i32,
    num_planes: *mut i32,
    modifiers: *mut u64,
) -> u32;
/// `eglDupNativeFenceFDANDROID` (`EGL_ANDROID_native_fence_sync`).
type DupNativeFenceFd = unsafe extern "system" fn(display: *mut c_void, sync: *mut c_void) -> i32;
const EGL_SYNC_NATIVE_FENCE_ANDROID: egl::Enum = 0x3144;
const EGL_NO_NATIVE_FENCE_FD_ANDROID: i32 = -1;
type ExportDmabufMesa = unsafe extern "system" fn(
    display: *mut c_void,
    image: *mut c_void,
    fds: *mut i32,
    strides: *mut i32,
    offsets: *mut i32,
) -> u32;

// ---------------------------------------------------------------------------
// eglGetProcAddress as a plain function (mpv's get_proc_address and GL loading)

type RawGetProc = unsafe extern "system" fn(name: *const c_char) -> *mut c_void;

struct RawEgl {
    /// Keeps libEGL loaded so `get_proc` stays valid.
    _lib: libloading::Library,
    get_proc: RawGetProc,
}

static RAW_EGL: OnceLock<std::result::Result<RawEgl, String>> = OnceLock::new();

fn load_raw() -> Result<()> {
    RAW_EGL
        .get_or_init(|| {
            // SAFETY: dlopen of the system libEGL; eglGetProcAddress has
            // exactly the RawGetProc prototype.
            unsafe {
                let lib = libloading::Library::new("libEGL.so.1")
                    .map_err(|e| format!("load libEGL.so.1: {e}"))?;
                let get_proc = *lib
                    .get::<RawGetProc>(b"eglGetProcAddress\0")
                    .map_err(|e| format!("eglGetProcAddress: {e}"))?;
                Ok(RawEgl {
                    _lib: lib,
                    get_proc,
                })
            }
        })
        .as_ref()
        .map(|_| ())
        .map_err(|e| Error::Egl {
            op: "load",
            detail: e.clone(),
        })
}

/// `eglGetProcAddress` of the system libEGL; NULL if libEGL is not loaded
/// (yet) or the name is unknown. Usable as [`crate::GetProcAddress`].
pub(crate) fn get_proc_address(name: &CStr) -> *mut c_void {
    match RAW_EGL.get() {
        // SAFETY: eglGetProcAddress accepts any NUL-terminated name.
        Some(Ok(raw)) => unsafe { (raw.get_proc)(name.as_ptr()) },
        _ => std::ptr::null_mut(),
    }
}

fn proc<T: Copy>(name: &CStr) -> Result<T> {
    let p = get_proc_address(name);
    if p.is_null() {
        return Err(Error::Egl {
            op: "load",
            detail: format!("{} not available", name.to_string_lossy()),
        });
    }
    debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    // SAFETY: callers only instantiate `T` with the extern fn type matching
    // the named entry point; function pointers have pointer size.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
}

fn has_ext(list: &str, name: &str) -> bool {
    list.split_ascii_whitespace().any(|e| e == name)
}

fn egl_err(op: &'static str) -> impl FnOnce(egl::Error) -> Error {
    move |e| Error::Egl {
        op,
        detail: e.to_string(),
    }
}

// ---------------------------------------------------------------------------

/// One plane of an exported dmabuf.
pub(crate) struct ExportedDmabuf {
    pub fd: OwnedFd,
    pub fourcc: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
}

struct Candidate {
    handle: EglDevice,
    render_node: Option<String>,
    device_file: Option<String>,
    nv_cuda: bool,
}

impl Candidate {
    fn describe(&self) -> String {
        format!(
            "render_node={} drm={}{}",
            self.render_node.as_deref().unwrap_or("-"),
            self.device_file.as_deref().unwrap_or("-"),
            if self.nv_cuda { " (NV cuda)" } else { "" }
        )
    }
}

/// A surfaceless GLES 3.2 context on an EGL device, current on the thread
/// that created it. Not `Send`: create, use and drop it on one thread.
pub(crate) struct EglContext {
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
    export_query: ExportDmabufQueryMesa,
    export: ExportDmabufMesa,
    /// Present when the display has `EGL_ANDROID_native_fence_sync`.
    dup_native_fence: Option<DupNativeFenceFd>,
    nv_cuda: bool,
    description: String,
    _not_send: std::marker::PhantomData<*mut ()>,
}

/// Device selection priority:
/// 1. Compositor render node + `EGL_NV_device_cuda` (beats Mesa shim on the same NVIDIA node)
/// 2. Compositor render node (AMD/Intel/hybrid iGPU beats an off-compositor CUDA GPU)
/// 3. `EGL_NV_device_cuda` (fallback when no compositor render node matched)
/// 4. Any device with a DRM render node
/// 5. Remaining devices
fn candidate_rank(matches_pref: bool, nv_cuda: bool, has_render_node: bool) -> u8 {
    match (matches_pref, nv_cuda, has_render_node) {
        (true, true, _) => 0,
        (true, false, _) => 1,
        (false, true, _) => 2,
        (false, false, true) => 3,
        (false, false, false) => 4,
    }
}

const FENCE_WAIT_TIMEOUT_NS: u64 = 2_000_000_000;

impl EglContext {
    /// Picks a device preferring `preferred_render_node` (with
    /// `EGL_NV_device_cuda` breaking ties on the same NVIDIA node), creates the
    /// context and makes it current on the calling thread.
    pub fn new(preferred_render_node: Option<&str>) -> Result<Self> {
        // SAFETY: loading the system libEGL; its initializers are trusted.
        let egl = unsafe { Egl::load_required() }.map_err(|e| Error::Egl {
            op: "load",
            detail: e.to_string(),
        })?;
        load_raw()?;

        let client = egl
            .query_string(None, egl::EXTENSIONS)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !has_ext(&client, "EGL_EXT_platform_device") {
            return Err(Error::Egl {
                op: "device",
                detail: "EGL_EXT_platform_device not supported".to_owned(),
            });
        }
        let mut candidates = enumerate_devices()?;
        candidates.sort_by_key(|c| {
            let matches_pref = preferred_render_node.is_some()
                && c.render_node.as_deref() == preferred_render_node;
            candidate_rank(matches_pref, c.nv_cuda, c.render_node.is_some())
        });

        let mut last_err = Error::Egl {
            op: "device",
            detail: "no EGL device".to_owned(),
        };
        for c in &candidates {
            match Self::on_device(&egl, c) {
                Ok((display, context, description, native_fence)) => {
                    let export_query =
                        match proc::<ExportDmabufQueryMesa>(c"eglExportDMABUFImageQueryMESA") {
                            Ok(f) => f,
                            Err(e) => {
                                destroy(&egl, display, context);
                                return Err(e);
                            }
                        };
                    let export = match proc::<ExportDmabufMesa>(c"eglExportDMABUFImageMESA") {
                        Ok(f) => f,
                        Err(e) => {
                            destroy(&egl, display, context);
                            return Err(e);
                        }
                    };
                    let dup_native_fence = native_fence
                        .then(|| proc::<DupNativeFenceFd>(c"eglDupNativeFenceFDANDROID").ok())
                        .flatten();
                    return Ok(Self {
                        egl,
                        display,
                        context,
                        export_query,
                        export,
                        dup_native_fence,
                        nv_cuda: c.nv_cuda,
                        description,
                        _not_send: std::marker::PhantomData,
                    });
                }
                Err(e) => {
                    tracing::debug!(device = %c.describe(), error = %e, "EGL device rejected");
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    /// The display, current context, a description and whether the display
    /// has `EGL_ANDROID_native_fence_sync`.
    fn on_device(egl: &Egl, c: &Candidate) -> Result<(egl::Display, egl::Context, String, bool)> {
        // SAFETY: `c.handle` is an EGLDeviceEXT returned by eglQueryDevicesEXT.
        let display = unsafe {
            egl.get_platform_display(EGL_PLATFORM_DEVICE_EXT, c.handle, &[egl::ATTRIB_NONE])
        }
        .map_err(egl_err("get display"))?;
        let (major, minor) = initialize_shared(egl, display).map_err(egl_err("initialize"))?;
        let fail = |op: &'static str, detail: String| {
            // Best effort: the display is unusable anyway.
            terminate_shared(egl, display);
            Error::Egl { op, detail }
        };
        let exts = egl
            .query_string(Some(display), egl::EXTENSIONS)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        for need in [
            "EGL_KHR_surfaceless_context",
            "EGL_MESA_image_dma_buf_export",
            "EGL_KHR_gl_texture_2D_image",
        ] {
            if !has_ext(&exts, need) {
                return Err(fail("display", format!("{need} missing")));
            }
        }
        if let Err(e) = egl.bind_api(egl::OPENGL_ES_API) {
            return Err(fail("bind GLES", e.to_string()));
        }
        let config = match egl.choose_first_config(
            display,
            &[
                egl::RENDERABLE_TYPE,
                egl::OPENGL_ES3_BIT,
                // 0 = no surface type required (no surface is ever created).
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
        ) {
            Ok(Some(c)) => c,
            Ok(None) => return Err(fail("config", "no GLES3 config".to_owned())),
            Err(e) => return Err(fail("config", e.to_string())),
        };
        let context = match egl.create_context(
            display,
            config,
            None,
            &[
                egl::CONTEXT_MAJOR_VERSION,
                3,
                egl::CONTEXT_MINOR_VERSION,
                2,
                egl::NONE,
            ],
        ) {
            Ok(ctx) => ctx,
            Err(e) => return Err(fail("create context", e.to_string())),
        };
        if let Err(e) = egl.make_current(display, None, None, Some(context)) {
            destroy(egl, display, context);
            return Err(Error::Egl {
                op: "make current",
                detail: e.to_string(),
            });
        }
        let vendor = egl
            .query_string(Some(display), egl::VENDOR)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let description = format!("EGL {major}.{minor} {vendor} device {}", c.describe());
        let native_fence = has_ext(&exts, "EGL_ANDROID_native_fence_sync");
        Ok((display, context, description, native_fence))
    }

    /// Device and EGL version, for logs.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Whether the selected EGL device advertises `EGL_NV_device_cuda`.
    pub(crate) fn is_nv_cuda(&self) -> bool {
        self.nv_cuda
    }

    /// Waits on the CPU until all GL commands issued so far have completed,
    /// via an EGL fence (`eglClientWaitSync` with the flush bit and a bounded
    /// timeout so a wedged GPU cannot hang teardown forever).
    pub fn fence_wait(&self) -> Result<()> {
        // SAFETY: the context is current on this thread (type contract); the
        // attribute list is terminated; the sync is destroyed on the same
        // display it was created on.
        unsafe {
            let sync = self
                .egl
                .create_sync(
                    self.display,
                    egl::SYNC_FENCE as egl::Enum,
                    &[egl::ATTRIB_NONE],
                )
                .map_err(egl_err("create fence"))?;
            let waited = self.egl.client_wait_sync(
                self.display,
                sync,
                egl::SYNC_FLUSH_COMMANDS_BIT,
                FENCE_WAIT_TIMEOUT_NS,
            );
            // Best effort: a sync that cannot be destroyed only leaks.
            let _ = self.egl.destroy_sync(self.display, sync);
            match waited {
                Ok(egl::CONDITION_SATISFIED) => Ok(()),
                Ok(egl::TIMEOUT_EXPIRED) => Err(Error::Egl {
                    op: "fence wait",
                    detail: "timed out".to_owned(),
                }),
                Ok(other) => Err(Error::Egl {
                    op: "fence wait",
                    detail: format!("status {other:#x}"),
                }),
                Err(e) => Err(egl_err("fence wait")(e)),
            }
        }
    }

    /// Whether [`Self::create_native_fence`] is available.
    pub fn has_native_fence(&self) -> bool {
        self.dup_native_fence.is_some()
    }

    /// Inserts a native fence (`EGL_SYNC_NATIVE_FENCE_ANDROID`) after the GL
    /// commands issued so far. Its sync_file only exists once the fence is
    /// flushed: flush GL, then [`Self::native_fence_fd`].
    pub fn create_native_fence(&self) -> Result<egl::Sync> {
        if self.dup_native_fence.is_none() {
            return Err(Error::Egl {
                op: "native fence",
                detail: "EGL_ANDROID_native_fence_sync not supported".to_owned(),
            });
        }
        // SAFETY: the context is current on this thread (type contract); the
        // attribute list is terminated.
        unsafe {
            self.egl.create_sync(
                self.display,
                EGL_SYNC_NATIVE_FENCE_ANDROID,
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(egl_err("create native fence"))
    }

    /// Duplicates the sync_file of a flushed native fence (readable once
    /// the GPU passed it) and destroys the sync.
    pub fn native_fence_fd(&self, sync: egl::Sync) -> Result<OwnedFd> {
        let Some(dup) = self.dup_native_fence else {
            return Err(Error::Egl {
                op: "native fence fd",
                detail: "EGL_ANDROID_native_fence_sync not supported".to_owned(),
            });
        };
        // SAFETY: `sync` is a native fence created on this display by
        // `create_native_fence`; it is destroyed exactly once, here.
        let fd = unsafe { dup(self.display.as_ptr(), sync.as_ptr()) };
        let err = (fd == EGL_NO_NATIVE_FENCE_FD_ANDROID).then(|| self.egl.get_error());
        // SAFETY: as above; best effort (a leaked sync only costs memory).
        let _ = unsafe { self.egl.destroy_sync(self.display, sync) };
        if fd < 0 {
            return Err(Error::Egl {
                op: "native fence fd",
                detail: format!("{err:?}"),
            });
        }
        // SAFETY: eglDupNativeFenceFDANDROID returns a new fd we own.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Wraps GL texture `tex` (complete, immutable storage) in an EGLImage
    /// and exports it as a single-plane dmabuf. The returned image must be
    /// destroyed with [`destroy_image`](Self::destroy_image).
    pub fn export_texture(&self, tex: u32) -> Result<(egl::Image, ExportedDmabuf)> {
        // SAFETY: a GL texture name is passed as the client buffer of an
        // EGL_GL_TEXTURE_2D image, as the extension specifies.
        let buffer = unsafe { egl::ClientBuffer::from_ptr(tex as usize as *mut c_void) };
        let image = self
            .egl
            .create_image(
                self.display,
                self.context,
                egl::GL_TEXTURE_2D as egl::Enum,
                buffer,
                &[egl::ATTRIB_NONE],
            )
            .map_err(egl_err("create image"))?;
        match self.export_image(image) {
            Ok(exported) => Ok((image, exported)),
            Err(e) => {
                self.destroy_image(image);
                Err(e)
            }
        }
    }

    fn export_image(&self, image: egl::Image) -> Result<ExportedDmabuf> {
        let (mut fourcc, mut planes) = (0i32, 0i32);
        let mut modifiers = [0u64; 4];
        // SAFETY: valid display and image; the spec allows up to 4 planes so
        // `modifiers` holds 4 entries even if the driver exports a multi-plane
        // image before we reject `planes != 1`.
        let ok = unsafe {
            (self.export_query)(
                self.display.as_ptr(),
                image.as_ptr(),
                &mut fourcc,
                &mut planes,
                modifiers.as_mut_ptr(),
            )
        };
        if ok != egl::TRUE {
            return Err(Error::Egl {
                op: "dmabuf export query",
                detail: format!("{:?}", self.egl.get_error()),
            });
        }
        if planes != 1 {
            return Err(Error::Egl {
                op: "dmabuf export query",
                detail: format!("{planes} planes (want 1)"),
            });
        }
        let mut fds = [-1i32; 4];
        let mut strides = [0i32; 4];
        let mut offsets = [0i32; 4];
        // SAFETY: valid display and image; each array has room for more
        // planes than the single one reported above.
        let ok = unsafe {
            (self.export)(
                self.display.as_ptr(),
                image.as_ptr(),
                fds.as_mut_ptr(),
                strides.as_mut_ptr(),
                offsets.as_mut_ptr(),
            )
        };
        if ok != egl::TRUE || fds[0] < 0 {
            for fd in fds.into_iter().filter(|&fd| fd >= 0) {
                // SAFETY: a freshly exported fd we own and close exactly once.
                drop(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            return Err(Error::Egl {
                op: "dmabuf export",
                detail: format!("{:?}", self.egl.get_error()),
            });
        }
        // SAFETY: eglExportDMABUFImageMESA hands ownership of the fd to us.
        let fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        Ok(ExportedDmabuf {
            fd,
            fourcc: fourcc as u32,
            modifier: modifiers[0],
            stride: u32::try_from(strides[0]).unwrap_or(0),
            offset: u32::try_from(offsets[0]).unwrap_or(0),
        })
    }

    pub fn destroy_image(&self, image: egl::Image) {
        // Best effort: failure only leaks the image until eglTerminate.
        let _ = self.egl.destroy_image(self.display, image);
    }
}

impl Drop for EglContext {
    fn drop(&mut self) {
        destroy(&self.egl, self.display, self.context);
    }
}

/// Releases the context and the display (best effort: nothing useful can be
/// done about failures during teardown).
fn destroy(egl: &Egl, display: egl::Display, context: egl::Context) {
    let _ = egl.make_current(display, None, None, None);
    let _ = egl.destroy_context(display, context);
    terminate_shared(egl, display);
}

/// Users per initialized display (pointer). The device platform hands every
/// context on the same device the same `EGLDisplay`, and `eglInitialize` /
/// `eglTerminate` are not reference counted: one context's terminate would
/// pull the display from under another thread (the video render thread and
/// the danmaku compositor share the device).
static DISPLAY_USERS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn initialize_shared(
    egl: &Egl,
    display: egl::Display,
) -> std::result::Result<(egl::Int, egl::Int), egl::Error> {
    let mut users = DISPLAY_USERS.lock().unwrap_or_else(|p| p.into_inner());
    let version = egl.initialize(display)?;
    let key = display.as_ptr() as usize;
    match users.iter_mut().find(|(d, _)| *d == key) {
        Some((_, n)) => *n += 1,
        None => users.push((key, 1)),
    }
    Ok(version)
}

/// Terminates `display` when its last user is gone.
fn terminate_shared(egl: &Egl, display: egl::Display) {
    let mut users = DISPLAY_USERS.lock().unwrap_or_else(|p| p.into_inner());
    let key = display.as_ptr() as usize;
    if let Some(i) = users.iter().position(|(d, _)| *d == key) {
        users[i].1 -= 1;
        if users[i].1 > 0 {
            return;
        }
        users.swap_remove(i);
    }
    let _ = egl.terminate(display);
}

fn enumerate_devices() -> Result<Vec<Candidate>> {
    let query_devices = proc::<QueryDevicesExt>(c"eglQueryDevicesEXT")?;
    let query_string = proc::<QueryDeviceStringExt>(c"eglQueryDeviceStringEXT")?;
    let mut handles = [std::ptr::null_mut(); 16];
    let mut num: egl::Int = 0;
    // SAFETY: the buffer holds `handles.len()` entries.
    let ok = unsafe { query_devices(handles.len() as egl::Int, handles.as_mut_ptr(), &mut num) };
    if ok != egl::TRUE {
        return Err(Error::Egl {
            op: "device",
            detail: "eglQueryDevicesEXT failed".to_owned(),
        });
    }
    let n = usize::try_from(num).unwrap_or(0).min(handles.len());
    let query = |dev: EglDevice, name: egl::Int| -> Option<String> {
        // SAFETY: `dev` is a valid device; returns NULL or a static string.
        let p = unsafe { query_string(dev, name) };
        // SAFETY: non-null and NUL-terminated per the extension spec.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    };
    Ok(handles[..n]
        .iter()
        .map(|&handle| {
            let exts = query(handle, egl::EXTENSIONS).unwrap_or_default();
            Candidate {
                handle,
                render_node: has_ext(&exts, "EGL_EXT_device_drm_render_node")
                    .then(|| query(handle, EGL_DRM_RENDER_NODE_FILE_EXT))
                    .flatten(),
                device_file: has_ext(&exts, "EGL_EXT_device_drm")
                    .then(|| query(handle, EGL_DRM_DEVICE_FILE_EXT))
                    .flatten(),
                nv_cuda: has_ext(&exts, "EGL_NV_device_cuda"),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::candidate_rank;

    #[test]
    fn device_priority_prefers_compositor_node_and_nv_cuda_tiebreak() {
        // NVIDIA primary compositor: NV CUDA on preferred node beats Mesa shim on same node.
        assert!(candidate_rank(true, true, true) < candidate_rank(true, false, true));
        // Hybrid iGPU compositor (e.g. AMD/Intel driving display): compositor node beats off-GPU CUDA.
        assert!(candidate_rank(true, false, true) < candidate_rank(false, true, true));
        // No preferred node matched: NV CUDA still beats arbitrary Mesa / headless devices.
        assert!(candidate_rank(false, true, true) < candidate_rank(false, false, true));
        assert!(candidate_rank(false, false, true) < candidate_rank(false, false, false));
    }
}
