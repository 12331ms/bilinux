/// Result type of the `bili-api` crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors from the Bilibili HTTP client.
///
/// Messages never include URL query strings, cookie values, or response bodies.
#[derive(thiserror::Error)]
pub enum Error {
    #[error("network error during {op}")]
    Network {
        op: &'static str,
        #[source]
        source: reqwest::Error,
    },
    #[error("HTTP {status} during {op}")]
    Http { op: &'static str, status: u16 },
    #[error("request blocked by risk control (HTTP 412) during {op}")]
    Blocked { op: &'static str },
    #[error("API error {code} during {op}")]
    Api {
        op: &'static str,
        code: i64,
        message: String,
    },
    #[error("not logged in")]
    NotLoggedIn,
    #[error("csrf check failed during {op}; please log in again")]
    CsrfInvalid { op: &'static str },
    #[error("rate limited (code -799) during {op}")]
    RateLimited { op: &'static str },
    #[error("comments closed during {op}")]
    CommentsClosed { op: &'static str },
    /// The resource exists but its kind is not supported by this client
    /// (e.g. a forward or article dynamic opened as a picture dynamic).
    /// Callers show their own message and offer no retry.
    #[error("unsupported content during {op}")]
    Unsupported { op: &'static str },
    /// An opus id that names a plain picture / text dynamic, not an
    /// article (`opus/N` links do not tell them apart). `dyn_id` is the
    /// dynamic's `id_str`, so the caller can open the dynamic page instead.
    #[error("dynamic is not an article")]
    NotArticle { dyn_id: String },
    #[error("unexpected response during {op}: {detail}")]
    Decode { op: &'static str, detail: String },
    #[error("keyring error: {0}")]
    Keyring(String),
    #[error("crypto error: {0}")]
    Crypto(String),
    #[error("risk verification required during {op}")]
    RiskVerification { op: &'static str },
}

impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network { op, source } => f
                .debug_struct("Network")
                .field("op", op)
                // Even a directly constructed variant must not reveal a URL.
                .field("timeout", &source.is_timeout())
                .field("connect", &source.is_connect())
                .field("status", &source.status())
                .finish_non_exhaustive(),
            Self::Http { op, status } => f
                .debug_struct("Http")
                .field("op", op)
                .field("status", status)
                .finish(),
            Self::Api { op, code, .. } => f
                .debug_struct("Api")
                .field("op", op)
                .field("code", code)
                .field("message", &"<redacted>")
                .finish(),
            Self::NotLoggedIn => f.write_str("NotLoggedIn"),
            Self::NotArticle { dyn_id } => f
                .debug_struct("NotArticle")
                .field("dyn_id", dyn_id)
                .finish(),
            Self::Decode { op, detail } => f
                .debug_struct("Decode")
                .field("op", op)
                .field("detail", detail)
                .finish(),
            Self::Keyring(detail) => f.debug_tuple("Keyring").field(detail).finish(),
            Self::Crypto(detail) => f.debug_tuple("Crypto").field(detail).finish(),
            Self::Blocked { op } => f.debug_struct("Blocked").field("op", op).finish(),
            Self::CsrfInvalid { op } => f.debug_struct("CsrfInvalid").field("op", op).finish(),
            Self::RateLimited { op } => f.debug_struct("RateLimited").field("op", op).finish(),
            Self::CommentsClosed { op } => {
                f.debug_struct("CommentsClosed").field("op", op).finish()
            }
            Self::Unsupported { op } => f.debug_struct("Unsupported").field("op", op).finish(),
            Self::RiskVerification { op } => {
                f.debug_struct("RiskVerification").field("op", op).finish()
            }
        }
    }
}

impl Error {
    /// True when this error is a network timeout (e.g. a slow upload exceeding
    /// the per-request timeout).
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Network { source, .. } if source.is_timeout())
    }

    pub(crate) fn network(op: &'static str, err: reqwest::Error) -> Self {
        Self::Network {
            op,
            source: err.without_url(),
        }
    }

    /// `Decode` from a serde_json error. serde quotes offending string values
    /// (`invalid type: string "<value>"`), which may be a credential, so every
    /// double-quoted span is replaced with `"…"`. Field names in backticks stay.
    pub(crate) fn decode_json(op: &'static str, context: &str, err: &serde_json::Error) -> Self {
        Self::Decode {
            op,
            detail: format!("{context}: {}", strip_quoted(&err.to_string())),
        }
    }

    pub(crate) fn decode(op: &'static str, detail: impl Into<String>) -> Self {
        Self::Decode {
            op,
            detail: detail.into(),
        }
    }
}

fn strip_quoted(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut in_quote = false;
    for c in msg.chars() {
        if c == '"' {
            if in_quote {
                out.push_str("…\"");
            } else {
                out.push('"');
            }
            in_quote = !in_quote;
        } else if !in_quote {
            out.push(c);
        }
    }
    if in_quote {
        out.push_str("…\"");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_formatting_hides_message_but_keeps_the_field() {
        let message = "fixture-server-echo-token";
        let error = Error::Api {
            op: "test",
            code: -1,
            message: message.into(),
        };
        assert_eq!(error.to_string(), "API error -1 during test");
        for formatted in [format!("{error:?}"), format!("{error:#?}")] {
            assert!(!formatted.contains(message));
            assert!(formatted.contains("<redacted>"));
            assert!(formatted.contains("test"));
        }
        assert!(matches!(error, Error::Api { message: value, .. } if value == message));
    }

    #[test]
    fn other_debug_variants_keep_safe_diagnostics() {
        for (error, expected) in [
            (
                Error::Decode {
                    op: "test",
                    detail: "missing .code".into(),
                },
                "Decode",
            ),
            (Error::Keyring("service unavailable".into()), "Keyring"),
            (Error::Crypto("invalid key length".into()), "Crypto"),
        ] {
            let debug = format!("{error:?}");
            assert!(debug.starts_with(expected));
            assert!(debug.contains(match &error {
                Error::Decode { detail, .. } | Error::Keyring(detail) | Error::Crypto(detail) =>
                    detail,
                _ => unreachable!(),
            }));
        }
        let source = reqwest::Client::new()
            .get("https://[invalid")
            .build()
            .unwrap_err();
        let error = Error::Network { op: "test", source };
        let debug = format!("{error:?}");
        assert!(debug.starts_with("Network"));
        assert!(debug.contains("test"));
        assert!(!debug.contains("https://"));
        assert!(!error.is_timeout());
    }

    #[test]
    fn decode_json_hides_string_values() {
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code)] // Only deserialization is exercised.
        struct T {
            n: i64,
        }
        let err = serde_json::from_str::<T>(r#"{"n":"test-sessdata"}"#).expect_err("type mismatch");
        let e = Error::decode_json("t", ".data", &err);
        let text = e.to_string();
        assert!(!text.contains("test-sessdata"), "{text}");
        assert!(text.contains("invalid type"), "{text}");
    }
}
