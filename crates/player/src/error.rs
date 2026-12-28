use std::ffi::CStr;
use std::fmt;

/// Result type of the `player` crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors from libmpv, always tagged with the option, property, command or
/// render operation that failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("libmpv client API mismatch: built against {linked:#x}, loaded {loaded:#x}")]
    VersionMismatch { linked: u64, loaded: u64 },
    #[error("mpv_create failed")]
    Create,
    #[error("mpv initialize: {0}")]
    Initialize(Reason),
    /// Option values are deliberately not included: they may carry stream
    /// URLs or HTTP headers with credentials.
    #[error("mpv option `{name}`: {reason}")]
    Option { name: String, reason: Reason },
    #[error("mpv property `{name}`: {reason}")]
    Property { name: String, reason: Reason },
    #[error("mpv command `{name}`: {reason}")]
    Command { name: String, reason: Reason },
    /// Media validation only carries static field/reason names, never values
    /// (a location or per-file option may contain a signed URL).
    #[error("media input `{field}`: {reason}")]
    MediaInput {
        field: &'static str,
        reason: &'static str,
    },
    #[error("mpv render {op}: {code}")]
    Render { op: &'static str, code: MpvCode },
    /// Off-screen EGL setup or dmabuf export (render thread).
    #[error("EGL {op}: {detail}")]
    Egl { op: &'static str, detail: String },
    /// OpenGL object setup on the render thread.
    #[error("GL {op}: {detail}")]
    Gl { op: &'static str, detail: String },
    #[error("render thread: {0}")]
    RenderThread(&'static str),
    #[error("mpv events: {0}")]
    Events(&'static str),
}

/// Why a single libmpv call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Mpv(MpvCode),
    /// A name or string argument contained an interior NUL byte.
    InteriorNul,
    /// mpv returned a string that is not valid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::Mpv(code) => code.fmt(f),
            Reason::InteriorNul => f.write_str("argument contains a NUL byte"),
            Reason::InvalidUtf8 => f.write_str("mpv returned invalid UTF-8"),
        }
    }
}

/// A raw `mpv_error` code; `Display` shows mpv's own description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MpvCode(pub i32);

impl fmt::Display for MpvCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SAFETY: mpv_error_string accepts any value and returns a pointer to a
        // static NUL-terminated string (never NULL).
        let msg = unsafe { CStr::from_ptr(libmpv2_sys::mpv_error_string(self.0)) };
        write!(f, "{} ({})", msg.to_string_lossy(), self.0)
    }
}

impl Reason {
    pub(crate) fn from_libmpv(err: libmpv2::Error) -> Self {
        match err {
            libmpv2::Error::Raw(code) => Reason::Mpv(MpvCode(code)),
            libmpv2::Error::InvalidUtf8 => Reason::InvalidUtf8,
            // libmpv2 maps `NulError` to `Null`; it is not produced otherwise
            // by the calls this crate makes (mpv_create is checked separately).
            libmpv2::Error::Null => Reason::InteriorNul,
            libmpv2::Error::VersionMismatch { .. } => {
                Reason::Mpv(MpvCode(libmpv2_sys::mpv_error_MPV_ERROR_GENERIC))
            }
        }
    }
}

/// Maps errors from `libmpv2::Mpv::with_initializer` (which only fails before
/// any option is touched, or in `mpv_initialize`).
// `c_ulong` is `u64` on the 64-bit Linux targets we build for, but not everywhere.
#[allow(clippy::useless_conversion)]
pub(crate) fn from_init(err: libmpv2::Error) -> Error {
    match err {
        libmpv2::Error::VersionMismatch { linked, loaded } => Error::VersionMismatch {
            linked: linked.into(),
            loaded: loaded.into(),
        },
        libmpv2::Error::Null => Error::Create,
        other => Error::Initialize(Reason::from_libmpv(other)),
    }
}
