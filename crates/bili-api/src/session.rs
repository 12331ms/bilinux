//! Login session and a redacted secret newtype.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A credential string that never appears in `Debug` / `Display`.
///
/// There is no `Deref`. Call [`Secret::expose`] at the use site.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The raw secret. Do not log the return value.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Web login cookies plus the body-only `refresh_token`.
///
/// `Debug` hides all fields, including `dede_user_id`. Serde (keyring JSON) stores real values.
#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    sessdata: Secret,
    bili_jct: Secret,
    dede_user_id: String,
    dede_user_id_ckmd5: String,
    #[serde(default)]
    sid: Option<String>,
    refresh_token: Secret,
}

impl Session {
    pub fn new(
        sessdata: Secret,
        bili_jct: Secret,
        dede_user_id: String,
        dede_user_id_ckmd5: String,
        sid: Option<String>,
        refresh_token: Secret,
    ) -> Self {
        Self {
            sessdata,
            bili_jct,
            dede_user_id,
            dede_user_id_ckmd5,
            sid,
            refresh_token,
        }
    }

    pub fn sessdata(&self) -> &Secret {
        &self.sessdata
    }

    pub fn bili_jct(&self) -> &Secret {
        &self.bili_jct
    }

    pub fn dede_user_id(&self) -> &str {
        &self.dede_user_id
    }

    pub fn dede_user_id_ckmd5(&self) -> &str {
        &self.dede_user_id_ckmd5
    }

    pub fn sid(&self) -> Option<&str> {
        self.sid.as_deref()
    }

    pub fn refresh_token(&self) -> &Secret {
        &self.refresh_token
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Session {
        Session::new(
            Secret::new("test-sessdata"),
            Secret::new("test-bili-jct"),
            "12345".into(),
            "test-ckmd5".into(),
            Some("test-sid".into()),
            Secret::new("test-refresh-token"),
        )
    }

    #[test]
    fn session_debug_hides_secrets() {
        let s = sample();
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("12345"), "{dbg}");
        assert!(!dbg.contains("test-sessdata"), "{dbg}");
        assert!(!dbg.contains("test-bili-jct"), "{dbg}");
        assert!(!dbg.contains("test-refresh-token"), "{dbg}");
        assert!(!dbg.contains("test-ckmd5"), "{dbg}");
        assert!(!dbg.contains("test-sid"), "{dbg}");
        assert_eq!(format!("{}", s.sessdata()), "<redacted>");
        assert_eq!(format!("{:?}", s.refresh_token()), "<redacted>");
    }

    #[test]
    fn session_serde_roundtrip() {
        let s = sample();
        let json = serde_json::to_string(&s).expect("serialize");
        let back: Session = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.dede_user_id(), "12345");
        assert_eq!(back.sessdata().expose(), "test-sessdata");
        assert_eq!(back.bili_jct().expose(), "test-bili-jct");
        assert_eq!(back.dede_user_id_ckmd5(), "test-ckmd5");
        assert_eq!(back.sid(), Some("test-sid"));
        assert_eq!(back.refresh_token().expose(), "test-refresh-token");
    }
}
