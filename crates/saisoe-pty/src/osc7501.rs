use saisoe_core::SessionStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Normal,
    Esc,
    Osc,
    OscEsc,
}

/// Streaming parser for OSC 7501 Program Status Protocol sequences:
/// `\x1b]7501;<payload>\x07` or `\x1b]7501;<payload>\x1b\\`
pub struct Osc7501Parser {
    state: State,
    buf: Vec<u8>,
}

impl Default for Osc7501Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc7501Parser {
    pub fn new() -> Self {
        Self {
            state: State::Normal,
            buf: Vec::with_capacity(64),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<SessionStatus> {
        let mut statuses = Vec::new();
        for &b in bytes {
            match self.state {
                State::Normal => {
                    if b == 0x1b {
                        self.state = State::Esc;
                    }
                }
                State::Esc => {
                    if b == b']' {
                        self.state = State::Osc;
                        self.buf.clear();
                    } else if b == 0x1b {
                        self.state = State::Esc;
                    } else {
                        self.state = State::Normal;
                    }
                }
                State::Osc => {
                    if b == 0x07 {
                        if let Some(status) = parse_payload(&self.buf) {
                            statuses.push(status);
                        }
                        self.buf.clear();
                        self.state = State::Normal;
                    } else if b == 0x1b {
                        self.state = State::OscEsc;
                    } else if self.buf.len() < 4096 {
                        self.buf.push(b);
                    } else {
                        self.buf.clear();
                        self.state = State::Normal;
                    }
                }
                State::OscEsc => {
                    if b == b'\\' {
                        if let Some(status) = parse_payload(&self.buf) {
                            statuses.push(status);
                        }
                        self.buf.clear();
                        self.state = State::Normal;
                    } else {
                        self.buf.clear();
                        self.state = if b == b']' { State::Osc } else { State::Normal };
                    }
                }
            }
        }
        statuses
    }
}

fn parse_payload(buf: &[u8]) -> Option<SessionStatus> {
    let text = std::str::from_utf8(buf).ok()?;
    let rest = text.strip_prefix("7501;")?;
    let trimmed = rest.trim();

    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(s) = val.get("state").or_else(|| val.get("status")).and_then(|v| v.as_str()) {
                return map_status_word(s);
            }
        }
    }

    // Support `working`, `state=blocked`, `working;msg=...`, `done:ok`
    for part in trimmed.split([';', ':', ',', ' ']) {
        let token = part.trim();
        if let Some(rhs) = token
            .strip_prefix("state=")
            .or_else(|| token.strip_prefix("status="))
        {
            if let Some(s) = map_status_word(rhs) {
                return Some(s);
            }
        } else if let Some(s) = map_status_word(token) {
            return Some(s);
        }
    }
    None
}

fn map_status_word(word: &str) -> Option<SessionStatus> {
    match word.to_ascii_lowercase().as_str() {
        "working" | "running" | "busy" | "thinking" => Some(SessionStatus::Working),
        "blocked" | "waiting" | "approval" | "input" | "needs_input" => {
            Some(SessionStatus::Blocked)
        }
        "done" | "completed" | "finished" | "ok" => Some(SessionStatus::Done),
        "idle" | "ready" | "clear" => Some(SessionStatus::Idle),
        "error" | "failed" | "fail" => Some(SessionStatus::Error),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_osc7501_bel_st_and_split_chunks() {
        let mut p = Osc7501Parser::new();
        assert_eq!(p.feed(b"normal text \x1b]7501;working\x07more"), vec![SessionStatus::Working]);
        assert!(p.feed(b"\x1b]750").is_empty());
        assert_eq!(p.feed(b"1;state=blocked;msg=approve\x1b\\"), vec![SessionStatus::Blocked]);
        assert_eq!(p.feed(b"\x1b]7501;{\"status\":\"done\"}\x07"), vec![SessionStatus::Done]);
        assert!(p.feed(b"\x1b]0;Window Title\x07").is_empty());
        assert_eq!(p.feed(b"\x1b]7501;error\x07"), vec![SessionStatus::Error]);
    }
}
