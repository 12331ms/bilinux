//! The handful of OpenGL (ES) entry points the render thread needs, resolved
//! through `eglGetProcAddress` (see [`crate::egl::get_proc_address`]).

use std::ffi::{CStr, c_void};

use crate::{Error, Result};

pub type Enum = u32;
pub const TEXTURE_2D: Enum = 0x0DE1;
pub const RGBA8: Enum = 0x8058;
pub const FRAMEBUFFER: Enum = 0x8D40;
pub const COLOR_ATTACHMENT0: Enum = 0x8CE0;
pub const FRAMEBUFFER_COMPLETE: Enum = 0x8CD5;
pub const VENDOR: Enum = 0x1F00;
pub const RENDERER: Enum = 0x1F01;
pub const VERSION: Enum = 0x1F02;

/// Declares the function table and its loader so each function's name and
/// prototype are written once.
macro_rules! gl_functions {
    ($($field:ident: $name:literal => fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        pub struct Gl {
            $(pub $field: unsafe extern "system" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Gl {
            /// Resolves every function; the GL context must be current.
            pub fn load() -> Result<Self> {
                Ok(Self {
                    $($field: {
                        let name: &CStr = $name;
                        let p = crate::egl::get_proc_address(name);
                        if p.is_null() {
                            return Err(Error::Gl {
                                op: "load",
                                detail: format!("{} not found", name.to_string_lossy()),
                            });
                        }
                        // SAFETY: `p` is the address eglGetProcAddress
                        // returned for this entry point; the target type is
                        // its C prototype.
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
    get_string: c"glGetString" => fn(Enum) -> *const u8;
    gen_textures: c"glGenTextures" => fn(i32, *mut u32);
    delete_textures: c"glDeleteTextures" => fn(i32, *const u32);
    bind_texture: c"glBindTexture" => fn(Enum, u32);
    tex_storage_2d: c"glTexStorage2D" => fn(Enum, i32, Enum, i32, i32);
    gen_framebuffers: c"glGenFramebuffers" => fn(i32, *mut u32);
    delete_framebuffers: c"glDeleteFramebuffers" => fn(i32, *const u32);
    bind_framebuffer: c"glBindFramebuffer" => fn(Enum, u32);
    framebuffer_texture_2d: c"glFramebufferTexture2D" => fn(Enum, Enum, Enum, u32, i32);
    check_framebuffer_status: c"glCheckFramebufferStatus" => fn(Enum) -> Enum;
    finish: c"glFinish" => fn();
}

impl Gl {
    /// `glGetString`, or `?` if unavailable. A context must be current.
    pub fn string(&self, name: Enum) -> String {
        // SAFETY: a context is current; glGetString returns NULL or a static
        // NUL-terminated string.
        let p = unsafe { (self.get_string)(name) };
        if p.is_null() {
            return "?".to_owned();
        }
        // SAFETY: non-null and NUL-terminated per the GL spec.
        unsafe { CStr::from_ptr(p.cast()) }
            .to_string_lossy()
            .into_owned()
    }
}
