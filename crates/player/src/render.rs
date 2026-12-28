//! OpenGL render context (`mpv_render_context`) wrapper.
//!
//! Implemented directly on `libmpv2-sys` rather than `libmpv2::render`:
//! - the render context must own an `Arc<Player>` so it is always freed
//!   before the mpv handle (libmpv2 only offers a borrow);
//! - FFI callbacks must not panic across the boundary (libmpv2's wrappers
//!   can), so ours catch unwinds;
//! - `render` runs once per video frame and must not allocate (libmpv2 builds
//!   a `HashMap` and several boxes per call).

use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::Arc;

use libmpv2_sys as sys;

use crate::{Error, MpvCode, Player, Result};

/// Resolves an OpenGL function by name for the GL context the renderer is
/// created on (e.g. a thin wrapper around `eglGetProcAddress`). Returns NULL
/// if the function is unknown.
pub type GetProcAddress = fn(name: &CStr) -> *mut c_void;

type UpdateCallback = Box<dyn Fn() + Send + 'static>;

/// mpv's OpenGL renderer, bound to one GL context.
///
/// Not `Send`: every method, including `Drop`, must run on the thread that
/// owns the GL context, with that context current.
pub struct VideoRenderer {
    ctx: NonNull<sys::mpv_render_context>,
    /// Passed to mpv as `get_proc_address_ctx`; kept alive for the lifetime
    /// of the context in case mpv resolves functions after creation.
    _get_proc: Box<GetProcAddress>,
    /// Currently registered update callback (double boxed so the pointer
    /// given to mpv is thin).
    update_cb: Option<Box<UpdateCallback>>,
    /// Keeps the mpv core alive until the render context is freed.
    player: Arc<Player>,
}

impl VideoRenderer {
    /// Creates mpv's OpenGL render context on the current GL context.
    ///
    /// `wl_display` must be the `struct wl_display*` of the toolkit's Wayland
    /// connection when `hwdec=vaapi` is used (mpv needs it to get a VA
    /// display); pass `None` otherwise.
    ///
    /// # Safety
    /// - The target GL context must be current on the calling thread, and must
    ///   be current again whenever [`render`](Self::render) is called or the
    ///   renderer is dropped.
    /// - `wl_display`, if given, must stay valid for the renderer's lifetime.
    pub unsafe fn new(
        player: &Arc<Player>,
        get_proc: GetProcAddress,
        wl_display: Option<NonNull<c_void>>,
    ) -> Result<Self> {
        let get_proc = Box::new(get_proc);
        let mut init = sys::mpv_opengl_init_params {
            get_proc_address: Some(get_proc_address_trampoline),
            get_proc_address_ctx: ptr::from_ref::<GetProcAddress>(&get_proc) as *mut c_void,
        };
        let mut params = [
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_API_TYPE,
                data: sys::MPV_RENDER_API_TYPE_OPENGL.as_ptr() as *mut c_void,
            },
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: ptr::from_mut(&mut init).cast(),
            },
            match wl_display {
                Some(display) => sys::mpv_render_param {
                    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_WL_DISPLAY,
                    data: display.as_ptr(),
                },
                None => END_PARAM,
            },
            END_PARAM,
        ];

        let mut raw: *mut sys::mpv_render_context = ptr::null_mut();
        // SAFETY: the player handle is valid (owned by the Arc); `params` is
        // terminated by END_PARAM and every pointer in it outlives the call;
        // the GL context is current per the caller contract.
        let err = unsafe {
            sys::mpv_render_context_create(&mut raw, player.raw_handle(), params.as_mut_ptr())
        };
        if err < 0 {
            return Err(Error::Render {
                op: "context create",
                code: MpvCode(err),
            });
        }
        let ctx = NonNull::new(raw).ok_or(Error::Render {
            op: "context create",
            code: MpvCode(sys::mpv_error_MPV_ERROR_GENERIC),
        })?;
        tracing::debug!(
            wayland_display = wl_display.is_some(),
            "mpv render context created"
        );
        Ok(Self {
            ctx,
            _get_proc: get_proc,
            update_cb: None,
            player: Arc::clone(player),
        })
    }

    /// The player this renderer draws.
    pub fn player(&self) -> &Arc<Player> {
        &self.player
    }

    /// Sets the callback mpv invokes (on one of its own threads) when a new
    /// frame is available or a redraw is needed. It must only hand off to the
    /// render thread; calling any mpv API from it is forbidden. Panics inside
    /// the callback are caught and discarded.
    ///
    /// mpv invokes the new callback once immediately, on the calling thread,
    /// while holding the same lock; so the callback must not block on
    /// anything the caller holds.
    pub fn set_update_callback(&mut self, f: impl Fn() + Send + 'static) {
        let cb: Box<UpdateCallback> = Box::new(Box::new(f));
        let data = ptr::from_ref::<UpdateCallback>(&cb) as *mut c_void;
        // SAFETY: ctx is valid; `data` points to a heap allocation that stays
        // alive until it is replaced here or the context is freed. mpv holds
        // its update lock while calling the callback and while swapping it,
        // so the old callback is not running anymore once this returns.
        unsafe {
            sys::mpv_render_context_set_update_callback(
                self.ctx.as_ptr(),
                Some(update_trampoline),
                data,
            );
        }
        self.update_cb = Some(cb);
    }

    /// Call on the render thread after the update callback fired. Returns
    /// `true` if mpv has a new video frame to draw
    /// (`MPV_RENDER_UPDATE_FRAME`); in that case [`render`](Self::render)
    /// should be scheduled.
    pub fn needs_frame(&self) -> bool {
        // SAFETY: ctx is valid; called from the render thread per the type's
        // contract (VideoRenderer is !Send).
        let flags = unsafe { sys::mpv_render_context_update(self.ctx.as_ptr()) };
        flags & u64::from(sys::mpv_render_update_flag_MPV_RENDER_UPDATE_FRAME) != 0
    }

    /// Renders the current video frame into `fbo` (0 = default framebuffer)
    /// of `width` x `height` pixels. `flip_y` draws upside down, as needed
    /// when rendering to the default framebuffer of a window.
    ///
    /// `block_for_target` maps to `MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME`:
    /// when `true` (mpv's default) the call sleeps until the frame's target
    /// display time, so the caller is paced by mpv. Toolkit main threads must
    /// pass `false`; they are paced by the update callback instead.
    ///
    /// The GL context the renderer was created on must be current.
    pub fn render(
        &self,
        fbo: i32,
        width: i32,
        height: i32,
        flip_y: bool,
        block_for_target: bool,
    ) -> Result<()> {
        let mut target = sys::mpv_opengl_fbo {
            fbo,
            w: width,
            h: height,
            internal_format: 0,
        };
        let mut flip: c_int = flip_y.into();
        let mut block: c_int = block_for_target.into();
        let mut params = [
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_OPENGL_FBO,
                data: ptr::from_mut(&mut target).cast(),
            },
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_FLIP_Y,
                data: ptr::from_mut(&mut flip).cast(),
            },
            sys::mpv_render_param {
                type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: ptr::from_mut(&mut block).cast(),
            },
            END_PARAM,
        ];
        // SAFETY: ctx is valid; `params` is terminated and its pointers
        // outlive the call; the GL context is current per the type's contract.
        let err = unsafe { sys::mpv_render_context_render(self.ctx.as_ptr(), params.as_mut_ptr()) };
        if err < 0 {
            return Err(Error::Render {
                op: "frame",
                code: MpvCode(err),
            });
        }
        Ok(())
    }
}

impl Drop for VideoRenderer {
    fn drop(&mut self) {
        // SAFETY: ctx is valid and freed exactly once; the GL context is
        // current per the type's contract. After this returns mpv no longer
        // calls the update callback or get_proc_address, so the boxes they
        // point to can be dropped (after this, in field order). `player` is
        // dropped after the context, keeping the mpv handle alive until here.
        unsafe { sys::mpv_render_context_free(self.ctx.as_ptr()) };
    }
}

const END_PARAM: sys::mpv_render_param = sys::mpv_render_param {
    type_: sys::mpv_render_param_type_MPV_RENDER_PARAM_INVALID,
    data: ptr::null_mut(),
};

unsafe extern "C" fn get_proc_address_trampoline(
    ctx: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    if ctx.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ctx` is the `Box<GetProcAddress>` owned by the renderer, which
    // outlives the render context; `name` is a NUL-terminated string from mpv.
    let (f, name) = unsafe { (*ctx.cast::<GetProcAddress>(), CStr::from_ptr(name)) };
    catch_unwind(|| f(name)).unwrap_or(ptr::null_mut())
}

unsafe extern "C" fn update_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` points to the `UpdateCallback` registered in
    // `set_update_callback`, alive until it is replaced or the context freed.
    let f = unsafe { &*ctx.cast::<UpdateCallback>() };
    // Unwinding into mpv is undefined behaviour; a panicking callback only
    // loses one notification.
    let _ = catch_unwind(AssertUnwindSafe(f));
}
