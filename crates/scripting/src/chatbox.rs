// VRChat chatbox (`/chatbox/input s b n`) limits.
//
// VRChat shows at most 144 characters / 9 lines and times the chatbox out if
// messages arrive too quickly; tools like VRCOSC keep to one update every
// ~1.5 s. `Limiter` enforces that across all scripts: a message that comes too
// soon is held and sent when allowed, and a newer one replaces a held one
// (only the latest text matters for a chatbox).
use std::time::{Duration, Instant};

pub const MAX_CHARS: usize = 144;
pub const MAX_LINES: usize = 9;
pub const MIN_INTERVAL: Duration = Duration::from_millis(1500);

/// Cut `text` to VRChat's chatbox limits.
pub fn clamp_text(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').take(MAX_LINES).collect();
    lines.join("\n").chars().filter(|c| *c == '\n' || !c.is_control()).take(MAX_CHARS).collect()
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    /// Send now.
    Now,
    /// Hold it and send at this instant (replacing any held message).
    At(Instant),
}

#[derive(Default)]
pub struct Limiter {
    last_sent: Option<Instant>,
}

impl Limiter {
    pub fn decide(&mut self, now: Instant) -> Decision {
        match self.last_sent {
            Some(t) if now.duration_since(t) < MIN_INTERVAL => Decision::At(t + MIN_INTERVAL),
            _ => {
                self.last_sent = Some(now);
                Decision::Now
            }
        }
    }

    /// Record a held message going out.
    pub fn sent(&mut self, at: Instant) {
        self.last_sent = Some(at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_to_vrchat_limits() {
        assert_eq!(clamp_text(&"x".repeat(200)).chars().count(), MAX_CHARS);
        let many = (0..20).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        assert_eq!(clamp_text(&many).lines().count(), MAX_LINES);
        assert_eq!(clamp_text("a\u{7}b"), "ab");
    }

    #[test]
    fn spaces_messages_out() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        assert_eq!(l.decide(t0), Decision::Now);
        assert_eq!(l.decide(t0 + Duration::from_millis(100)), Decision::At(t0 + MIN_INTERVAL));
        l.sent(t0 + MIN_INTERVAL);
        assert_eq!(l.decide(t0 + MIN_INTERVAL * 2 + Duration::from_millis(1)), Decision::Now);
    }
}
