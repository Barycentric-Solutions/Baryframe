//! Codex native-thread retention policy; transport must validate frames before classifying them.
//! See proofs/CodexContinuity.lean. This module never grants permission or runs a tool.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadState { Live, Retired }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Validated event scoped to the expected thread/turn, with all semantics handled.
    Bound,
    /// A supported, exact-schema out-of-band notification. Unknown events are never in this class.
    SafeNotice,
    /// Unknown notification or a provider-side rewrite: don't trust this checkpoint again.
    Unverified,
    /// Identity mismatch, forbidden host action, or unresolved/blocked moderation.
    Reject,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome { Keep, Retire, Reject }

pub fn step(state: ThreadState, event: Event) -> (ThreadState, Outcome) {
    use ThreadState::*;
    match (state, event) {
        (Live, Event::Bound | Event::SafeNotice) => (Live, Outcome::Keep),
        (Live, Event::Unverified) => (Retired, Outcome::Retire),
        _ => (Retired, Outcome::Reject),
    }
}

#[cfg(test)]
mod tests {
    use super::{step, Event::*, Outcome, ThreadState::*};

    #[test]
    fn repeated_steps_keep_a_validated_thread() {
        let mut state = Live;
        for event in [Bound, SafeNotice, Bound, SafeNotice, Bound] {
            let (next, result) = step(state, event);
            assert_eq!(result, Outcome::Keep);
            state = next;
        }
        assert_eq!(state, Live);
    }

    #[test]
    fn unknowns_and_rejections_never_reopen_an_invalidated_binding() {
        for first in [Unverified, Reject] {
            let (retired, decision) = step(Live, first);
            assert_eq!(retired, Retired);
            assert_ne!(decision, Outcome::Keep);
            for next in [Bound, SafeNotice, Unverified, Reject] {
                assert_eq!(step(retired, next), (Retired, Outcome::Reject));
            }
        }
    }
}
