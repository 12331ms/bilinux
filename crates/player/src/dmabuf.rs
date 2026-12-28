//! Render targets shared with the compositor: a GL texture + FBO whose
//! storage is exported as a dmabuf (`EGL_MESA_image_dma_buf_export`).
//!
//! Option (b) of research/path2-dmabuf-offload.md §1: `glTexStorage2D(RGBA8)`
//! → EGLImage → export. On NVIDIA this yields `AB24` with a block-linear
//! modifier that GDK, niri and EGL all accept.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use std::os::fd::OwnedFd;

use khronos_egl as egl;

use crate::egl::EglContext;
use crate::gl::{self, Gl};
use crate::{Error, Result};

/// `fourcc_code(a, b, c, d)` from `drm_fourcc.h`.
const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*code)
}

pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b"AB24");
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b"XB24");
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b"AR24");
pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b"XR24");

/// The same memory layout without alpha. mpv writes opaque pixels, and an
/// opaque format is what lets GTK place the offloaded subsurface below the
/// window when other widgets are drawn on top (niri has no
/// single-pixel-buffer, so a black background cannot be used instead).
pub(crate) fn opaque_fourcc(fourcc: u32) -> u32 {
    match fourcc {
        DRM_FORMAT_ABGR8888 => DRM_FORMAT_XBGR8888,
        DRM_FORMAT_ARGB8888 => DRM_FORMAT_XRGB8888,
        other => other,
    }
}

/// One render target. GL objects are tied to the [`EglContext`] that created
/// them; call [`destroy`](Self::destroy) with that context current.
pub(crate) struct DmabufSlot {
    pub fbo: u32,
    tex: u32,
    image: egl::Image,
    pub width: u32,
    pub height: u32,
    /// Shared with every [`crate::FrameRelease`] handed out for this slot, so
    /// the fd stays valid for the consumer even after the slot is destroyed.
    pub fd: Arc<OwnedFd>,
    /// Opaque variant of the exported format (see [`opaque_fourcc`]).
    pub fourcc: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    /// Process-wide unique id of this allocation (never reused), so a
    /// consumer caching per-buffer state can tell a reallocated slot from
    /// the buffer it replaced.
    pub id: u64,
}

/// Source of [`DmabufSlot::id`].
static NEXT_BUFFER_ID: AtomicU64 = AtomicU64::new(1);

impl DmabufSlot {
    pub fn new(ctx: &EglContext, gl: &Gl, width: u32, height: u32) -> Result<Self> {
        let (w, h) = match (i32::try_from(width), i32::try_from(height)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => (w, h),
            _ => {
                return Err(Error::Gl {
                    op: "slot size",
                    detail: format!("{width}x{height}"),
                });
            }
        };
        let (mut tex, mut fbo) = (0u32, 0u32);
        // SAFETY: the context is current (caller contract); out pointers are
        // locals.
        let status = unsafe {
            (gl.gen_textures)(1, &mut tex);
            (gl.bind_texture)(gl::TEXTURE_2D, tex);
            (gl.tex_storage_2d)(gl::TEXTURE_2D, 1, gl::RGBA8, w, h);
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
        let delete_gl = || {
            // SAFETY: names created above; the context is current.
            unsafe {
                (gl.delete_framebuffers)(1, &fbo);
                (gl.delete_textures)(1, &tex);
            }
        };
        if status != gl::FRAMEBUFFER_COMPLETE {
            delete_gl();
            return Err(Error::Gl {
                op: "framebuffer",
                detail: format!("incomplete: {status:#x}"),
            });
        }
        let (image, exported) = match ctx.export_texture(tex) {
            Ok(v) => v,
            Err(e) => {
                delete_gl();
                return Err(e);
            }
        };
        Ok(Self {
            fbo,
            tex,
            image,
            width,
            height,
            fd: Arc::new(exported.fd),
            fourcc: opaque_fourcc(exported.fourcc),
            modifier: exported.modifier,
            stride: exported.stride,
            offset: exported.offset,
            id: NEXT_BUFFER_ID.fetch_add(1, Ordering::Relaxed),
        })
    }

    /// Deletes the GL objects and the EGLImage. The dmabuf memory lives on
    /// while any fd (ours via `Arc`, or an importer's) references it.
    pub fn destroy(self, ctx: &EglContext, gl: &Gl) {
        // SAFETY: names owned by this slot; the context is current (caller
        // contract).
        unsafe {
            (gl.delete_framebuffers)(1, &self.fbo);
            (gl.delete_textures)(1, &self.tex);
        }
        ctx.destroy_image(self.image);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fourcc_codes_match_drm() {
        // Values from drm_fourcc.h.
        assert_eq!(DRM_FORMAT_ABGR8888, 0x3432_4241);
        assert_eq!(DRM_FORMAT_XBGR8888, 0x3432_4258);
        assert_eq!(opaque_fourcc(DRM_FORMAT_ABGR8888), DRM_FORMAT_XBGR8888);
        assert_eq!(opaque_fourcc(DRM_FORMAT_ARGB8888), DRM_FORMAT_XRGB8888);
        assert_eq!(opaque_fourcc(DRM_FORMAT_XRGB8888), DRM_FORMAT_XRGB8888);
    }
}
