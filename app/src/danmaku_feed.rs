//! Convert `bili-api` segment elements into the `danmaku` crate model.

use bili_api::DmElem;
use danmaku::{Danmaku, Kind};

/// `attr` bit marking a comment the viewer posted.
const OWN_ATTR: i32 = 1 << 18;

/// Mode 1–3 → Scroll, 4 → Bottom, 5 → Top; anything else, empty text, or a
/// negative id is dropped.
pub fn from_elem(elem: DmElem) -> Option<Danmaku> {
    let kind = match elem.mode {
        1..=3 => Kind::Scroll,
        4 => Kind::Bottom,
        5 => Kind::Top,
        _ => return None,
    };
    if elem.content.trim().is_empty() {
        return None;
    }
    let id = u64::try_from(elem.id).ok()?;
    Some(Danmaku {
        id,
        time_ms: elem.progress_ms,
        kind,
        color: elem.color,
        size: u8::try_from(elem.fontsize.max(0)).unwrap_or(u8::MAX),
        text: elem.content,
        weight: elem.weight,
        mid_hash: elem.mid_hash,
        own: elem.attr & OWN_ATTR != 0,
        rich: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(mode: i32, content: &str) -> DmElem {
        DmElem {
            id: 1,
            progress_ms: 10,
            mode,
            fontsize: 25,
            color: 0x00ff_ffff,
            content: content.to_owned(),
            weight: 0,
            mid_hash: String::new(),
            attr: 0,
        }
    }

    #[test]
    fn maps_supported_modes() {
        assert_eq!(from_elem(sample(1, "a")).unwrap().kind, Kind::Scroll);
        assert_eq!(from_elem(sample(2, "a")).unwrap().kind, Kind::Scroll);
        assert_eq!(from_elem(sample(3, "a")).unwrap().kind, Kind::Scroll);
        assert_eq!(from_elem(sample(4, "a")).unwrap().kind, Kind::Bottom);
        assert_eq!(from_elem(sample(5, "a")).unwrap().kind, Kind::Top);
    }

    #[test]
    fn drops_unsupported_and_empty() {
        assert!(from_elem(sample(7, "a")).is_none());
        assert!(from_elem(sample(6, "a")).is_none());
        assert!(from_elem(sample(1, "")).is_none());
        assert!(from_elem(sample(1, "  \t")).is_none());
    }

    #[test]
    fn copies_fields_and_clamps_size() {
        let mut elem = sample(1, "hi");
        elem.fontsize = 300;
        elem.color = 0x112233;
        elem.progress_ms = 42;
        elem.weight = 7;
        elem.mid_hash = "d2b24dbe".into();
        let got = from_elem(elem).expect("mapped");
        assert_eq!(got.weight, 7);
        assert_eq!(got.mid_hash, "d2b24dbe");
        assert_eq!(got.size, 255);
        assert_eq!(got.color, 0x112233);
        assert_eq!(got.time_ms, 42);
        assert_eq!(got.text, "hi");

        let mut neg = sample(1, "x");
        neg.fontsize = -3;
        assert_eq!(from_elem(neg).expect("mapped").size, 0);

        assert!(!got.own);

        let mut bad_id = sample(1, "x");
        bad_id.id = -1;
        assert!(from_elem(bad_id).is_none());
    }

    #[test]
    fn attr_bit_18_marks_own() {
        let mut elem = sample(1, "mine");
        elem.attr = (1 << 18) | 0b101;
        assert!(from_elem(elem).expect("mapped").own);
        let mut other = sample(1, "x");
        other.attr = (1 << 20) | (1 << 4) | 1;
        assert!(!from_elem(other).expect("mapped").own);
    }
}
