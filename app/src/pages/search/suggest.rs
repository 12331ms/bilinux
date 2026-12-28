//! Suggestion request throttle (pure, no GTK): at most one request in
//! flight. Input changes while one is out only record the wanted term; when
//! the answer lands it is shown if it still matches, otherwise dropped and
//! the latest term is sent. No timers, no debounce.

/// What to do with a landed answer (success or failure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Landed {
    /// Still the wanted term: show it (or hide on failure).
    Show,
    /// The list was closed meanwhile: drop it.
    Drop,
    /// The input changed: drop it and send this term.
    Resend(String),
}

#[derive(Debug, Default)]
pub(super) struct SuggestThrottle {
    in_flight: Option<String>,
    wanted: Option<String>,
}

impl SuggestThrottle {
    /// The input now wants suggestions for `term` (`None`: none, list
    /// closed). Returns the term to send now, if any.
    pub fn want(&mut self, term: Option<String>) -> Option<String> {
        self.wanted = term;
        if self.in_flight.is_some() {
            return None;
        }
        let next = self.wanted.clone()?;
        self.in_flight = Some(next.clone());
        Some(next)
    }

    /// The answer for `term` landed. On [`Landed::Resend`] the new request
    /// is already counted as in flight.
    pub fn landed(&mut self, term: &str) -> Landed {
        self.in_flight = None;
        match self.wanted.clone() {
            None => Landed::Drop,
            Some(wanted) if wanted == term => Landed::Show,
            Some(wanted) => {
                self.in_flight = Some(wanted.clone());
                Landed::Resend(wanted)
            }
        }
    }

    /// The currently wanted term.
    #[cfg(test)]
    pub fn wanted(&self) -> Option<&str> {
        self.wanted.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    #[test]
    fn one_request_in_flight_and_latest_wins() {
        let mut t = SuggestThrottle::default();
        assert_eq!(t.want(s("原")), s("原"), "idle: send now");
        assert_eq!(t.want(s("原神")), None, "in flight: only remembered");
        assert_eq!(t.want(s("原神攻")), None);
        assert_eq!(
            t.landed("原"),
            Landed::Resend("原神攻".into()),
            "stale answer dropped, latest sent"
        );
        assert_eq!(t.want(s("原神攻略")), None, "resend is in flight");
        assert_eq!(t.landed("原神攻"), Landed::Resend("原神攻略".into()));
        assert_eq!(t.landed("原神攻略"), Landed::Show);
        assert_eq!(t.want(s("x")), s("x"), "idle again");
    }

    #[test]
    fn closing_drops_the_answer() {
        let mut t = SuggestThrottle::default();
        assert_eq!(t.want(s("a")), s("a"));
        assert_eq!(t.want(None), None);
        assert_eq!(t.wanted(), None);
        assert_eq!(t.landed("a"), Landed::Drop);
        assert_eq!(t.want(None), None, "nothing to send");
        // Back to the same term while in flight: shown when it lands.
        assert_eq!(t.want(s("b")), s("b"));
        assert_eq!(t.want(None), None);
        assert_eq!(t.want(s("b")), None);
        assert_eq!(t.landed("b"), Landed::Show);
    }
}
