//! Turns the "a meeting app holds the mic" signal, polled every few seconds, into call events.
//!
//! Recording starts at the first sign of a call so nothing is lost. A call counts once it
//! has lasted `confirm_after`; shorter ones (a device test, a missed ring) are discarded.
//! It ends when the app has released the mic for `end_after`, so rejoining continues it.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Begin,
    Confirm,
    End { confirmed: bool },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Idle,
    Call {
        began: Duration,
        last_seen: Duration,
        confirmed: bool,
    },
    /// The user stopped this call's recording: ignore it until it ends.
    Dismissed { last_seen: Duration },
}

pub struct Detector {
    confirm_after: Duration,
    end_after: Duration,
    state: State,
}

impl Detector {
    pub fn new(confirm_after: Duration, end_after: Duration) -> Self {
        Self {
            confirm_after,
            end_after,
            state: State::Idle,
        }
    }

    /// `now` is the time since any fixed point; `in_call` is the latest poll.
    pub fn update(&mut self, now: Duration, in_call: bool) -> Option<Event> {
        match self.state {
            State::Idle => {
                if in_call {
                    self.state = State::Call {
                        began: now,
                        last_seen: now,
                        confirmed: false,
                    };
                    Some(Event::Begin)
                } else {
                    None
                }
            }
            State::Call {
                began,
                last_seen,
                confirmed,
            } => {
                if in_call {
                    let confirm_now = !confirmed && now.saturating_sub(began) >= self.confirm_after;
                    self.state = State::Call {
                        began,
                        last_seen: now,
                        confirmed: confirmed || confirm_now,
                    };
                    confirm_now.then_some(Event::Confirm)
                } else if now.saturating_sub(last_seen) >= self.end_after {
                    self.state = State::Idle;
                    Some(Event::End { confirmed })
                } else {
                    None
                }
            }
            State::Dismissed { last_seen } => {
                if in_call {
                    self.state = State::Dismissed { last_seen: now };
                } else if now.saturating_sub(last_seen) >= self.end_after {
                    self.state = State::Idle;
                }
                None
            }
        }
    }

    /// Stop following the current call until it ends (the user stopped or discarded it, or
    /// records it with Record now). With no call, a call that starts within `end_after` is
    /// ignored too.
    pub fn dismiss(&mut self, now: Duration) {
        self.state = State::Dismissed { last_seen: now };
    }

    /// Forget everything; the next poll that sees a call begins a new one.
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    pub fn recording(&self) -> bool {
        matches!(self.state, State::Call { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn detector() -> Detector {
        Detector::new(s(10), s(60))
    }

    #[test]
    fn short_blip_is_not_confirmed() {
        let mut d = detector();
        assert_eq!(d.update(s(0), true), Some(Event::Begin));
        assert_eq!(d.update(s(4), true), None);
        assert_eq!(d.update(s(6), false), None);
        assert_eq!(d.update(s(66), false), Some(Event::End { confirmed: false }));
    }

    #[test]
    fn call_is_confirmed_once() {
        let mut d = detector();
        d.update(s(0), true);
        assert_eq!(d.update(s(10), true), Some(Event::Confirm));
        assert_eq!(d.update(s(12), true), None);
        assert_eq!(d.update(s(80), false), Some(Event::End { confirmed: true }));
    }

    #[test]
    fn rejoin_within_grace_continues_the_call() {
        let mut d = detector();
        d.update(s(0), true);
        d.update(s(20), true);
        assert_eq!(d.update(s(30), false), None);
        assert_eq!(d.update(s(70), true), None);
        assert!(d.recording());
        assert_eq!(d.update(s(131), false), Some(Event::End { confirmed: true }));
    }

    #[test]
    fn dismissed_call_is_ignored_until_it_ends() {
        let mut d = detector();
        d.update(s(0), true);
        d.dismiss(s(5));
        assert_eq!(d.update(s(30), true), None);
        assert!(!d.recording());
        assert_eq!(d.update(s(100), false), None);
        assert_eq!(d.update(s(102), true), Some(Event::Begin));
    }
}
