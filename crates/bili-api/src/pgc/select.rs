//! Pure media choice. Segment order is a timeline, not a CDN candidate list.

use std::fmt;

use super::{Access, PgcMedia, PgcPlayback};
use crate::{Preference, Selection, select, url_candidates};

#[derive(Clone)]
pub struct SegmentChoice {
    pub order: u64,
    pub length_ms: u64,
    pub candidates: Vec<String>,
    pub candidate_index: usize,
}

impl SegmentChoice {
    pub fn current_url(&self) -> Option<&str> {
        self.candidates
            .get(self.candidate_index)
            .map(String::as_str)
    }

    pub fn length_s(&self) -> f64 {
        self.length_ms as f64 / 1000.0
    }
}

impl fmt::Debug for SegmentChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SegmentChoice")
            .field("order", &self.order)
            .field("length_ms", &self.length_ms)
            .field("urls", &self.candidates.len())
            .field("candidate_index", &self.candidate_index)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct SegmentSelection {
    pub qn: u32,
    pub segments: Vec<SegmentChoice>,
}

impl SegmentSelection {
    /// No failure-segment attribution: advance every segment with a backup
    /// once per round. Exhaustion returns false without changing the timeline.
    /// Retry/time/refresh budgets remain the app session's responsibility.
    pub fn advance_candidates(&mut self) -> bool {
        let mut advanced = false;
        for segment in &mut self.segments {
            if segment.candidate_index.saturating_add(1) < segment.candidates.len() {
                segment.candidate_index += 1;
                advanced = true;
            }
        }
        advanced
    }

    pub fn duration_s(&self) -> Option<f64> {
        self.segments
            .iter()
            .try_fold(0u64, |sum, s| sum.checked_add(s.length_ms))
            .map(|ms| ms as f64 / 1000.0)
    }
}

#[derive(Debug, Clone)]
pub enum SelectedMedia {
    Dash(Selection),
    Segments(SegmentSelection),
}

/// Unknown access/DRM is never silently promoted to a playable selection.
pub fn select_pgc(play: &PgcPlayback, pref: &Preference) -> Option<SelectedMedia> {
    if !matches!(play.access, Access::Full | Access::Preview) {
        return None;
    }
    match play.media.as_ref()? {
        PgcMedia::Dash(dash) => select(dash, pref).map(SelectedMedia::Dash),
        PgcMedia::Segments { quality, segments } => {
            if segments.is_empty() {
                return None;
            }
            let segments: Vec<_> = segments
                .iter()
                .enumerate()
                .map(|(i, segment)| {
                    if segment.order != i as u64 + 1 || segment.length_ms == 0 {
                        return None;
                    }
                    let candidates = url_candidates(&segment.url, &segment.backup_urls);
                    if candidates.is_empty() {
                        return None;
                    }
                    Some(SegmentChoice {
                        order: segment.order,
                        length_ms: segment.length_ms,
                        candidates,
                        candidate_index: 0,
                    })
                })
                .collect::<Option<_>>()?;
            let selection = SegmentSelection {
                qn: *quality,
                segments,
            };
            selection.duration_s()?;
            Some(SelectedMedia::Segments(selection))
        }
    }
}
