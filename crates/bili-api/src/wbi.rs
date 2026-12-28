//! WBI request signing (encodeURIComponent rules, not `application/x-www-form-urlencoded`).

use md5::{Digest, Md5};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// Mixin-key permutation table (64 entries; first 32 positions are used).
const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

/// Characters stripped from parameter *values* before signing (JS `chr_filter`).
const VALUE_STRIP: &[char] = &['!', '\'', '(', ')', '*'];

/// `encodeURIComponent` unreserved set: `A-Z a-z 0-9 - _ . ~`.
///
/// `utf8_percent_encode` emits uppercase hex. Space becomes `%20`, not `+`.
const ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Mix `img_key` and `sub_key` (each 32 hex chars) into the 32-char mixin key.
pub fn mixin_key(img_key: &str, sub_key: &str) -> String {
    let raw = format!("{img_key}{sub_key}");
    let bytes = raw.as_bytes();
    MIXIN_KEY_ENC_TAB
        .iter()
        .take(32)
        .filter_map(|&i| bytes.get(i).copied())
        .map(char::from)
        .collect()
}

/// Percent-encode a string the way JS `encodeURIComponent` does.
pub(crate) fn encode_uri_component(s: &str) -> String {
    utf8_percent_encode(s, ENCODE_SET).to_string()
}

fn filter_value(s: &str) -> String {
    s.chars().filter(|c| !VALUE_STRIP.contains(c)).collect()
}

/// Sign `params` with `mixin_key` and a Unix-seconds `wts`.
///
/// Returns `(query, w_rid)` where `query` already includes `wts` and uses the
/// filtered, encoded values. Append `&w_rid={w_rid}` as-is; do not re-encode
/// through `RequestBuilder::query()`.
pub fn sign(params: &[(&str, &str)], mixin_key: &str, wts: i64) -> (String, String) {
    let wts_s = wts.to_string();
    let mut pairs: Vec<(&str, String)> =
        params.iter().map(|(k, v)| (*k, filter_value(v))).collect();
    pairs.push(("wts", wts_s));
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    let query = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode_uri_component(k), encode_uri_component(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut hasher = Md5::new();
    hasher.update(query.as_bytes());
    hasher.update(mixin_key.as_bytes());
    let w_rid = hex::encode(hasher.finalize());
    (query, w_rid)
}

/// File-name stem of a WBI image URL (`…/wbi/<key>.png` → `<key>`).
pub(crate) fn key_from_url(url: &str) -> String {
    let path = url.split('?').next().unwrap_or(url);
    let file = path.rsplit('/').next().unwrap_or(path);
    file.rsplit_once('.')
        .map(|(stem, _)| stem.to_owned())
        .unwrap_or_else(|| file.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: &str = "7cd084941338484aae1ad9425b84077c";
    const SUB: &str = "4932caff0ff746eab6f01bf08b70ac45";
    const MIXIN: &str = "ea1db124af3c7062474693fa704f4ff8";

    #[test]
    fn wbi_mixin_key_matches_known_answer() {
        assert_eq!(mixin_key(IMG, SUB), MIXIN);
    }

    #[test]
    fn wbi_vector_foo_bar_zab() {
        let (query, w_rid) = sign(
            &[("foo", "114"), ("bar", "514"), ("zab", "1919810")],
            MIXIN,
            1702204169,
        );
        assert_eq!(query, "bar=514&foo=114&wts=1702204169&zab=1919810");
        assert_eq!(w_rid, "8f6f2b5b3d485fe1886cec6a0be8c5d4");
    }

    #[test]
    fn wbi_vector_playurl_params() {
        let (query, w_rid) = sign(
            &[
                ("bvid", "BV1GJ411x7h7"),
                ("cid", "137649199"),
                ("qn", "80"),
                ("fnval", "4048"),
                ("fourk", "1"),
            ],
            MIXIN,
            1700000000,
        );
        assert_eq!(
            query,
            "bvid=BV1GJ411x7h7&cid=137649199&fnval=4048&fourk=1&qn=80&wts=1700000000"
        );
        assert_eq!(w_rid, "a0eb332ca37bbc777847c943e82ee21d");
    }

    #[test]
    fn wbi_vector_filters_specials_and_encodes_space() {
        let (query, w_rid) = sign(
            &[
                ("keyword", "hello world (test)!'*"),
                ("search_type", "video"),
                ("page", "1"),
            ],
            MIXIN,
            1700000000,
        );
        assert_eq!(
            query,
            "keyword=hello%20world%20test&page=1&search_type=video&wts=1700000000"
        );
        assert_eq!(w_rid, "c470bca69a46e34ccc6e2d4e870869a1");
        // Plus-encoding (application/x-www-form-urlencoded) must not be used.
        assert_ne!(w_rid, "633cf4c3b3ce9febb753cbfcc79babaf");
    }

    #[test]
    fn wbi_vector_encodes_unicode_and_plus() {
        let (query, w_rid) = sign(&[("mid", "2"), ("name", "中文 a+b/c")], MIXIN, 1712345678);
        assert_eq!(
            query,
            "mid=2&name=%E4%B8%AD%E6%96%87%20a%2Bb%2Fc&wts=1712345678"
        );
        assert_eq!(w_rid, "35282fda039780f49d3dcc2ef3647f17");
        assert_ne!(w_rid, "99602e21166ac4899f1bc8036ae38802");
    }

    #[test]
    fn wbi_key_from_url_strips_extension() {
        assert_eq!(
            key_from_url("https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png"),
            IMG
        );
    }
}
