//! One ticket and one active browser session per local web process. A second
//! successful sign-in replaces the first. Generating a link alone does not.
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

const LINK: Duration = Duration::from_secs(120);
const SESSION: Duration = Duration::from_secs(8 * 60 * 60);

struct Secret {
    value: String,
    expires: Instant,
}

impl Secret {
    fn new(lifetime: Duration) -> Result<Self, &'static str> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| "无法生成本机会话，请稍后重试。")?;
        let value = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self {
            value,
            expires: Instant::now() + lifetime,
        })
    }

    fn matches(&self, candidate: &str) -> bool {
        Instant::now() < self.expires
            && bool::from(candidate.as_bytes().ct_eq(self.value.as_bytes()))
    }
}

#[derive(Default)]
pub(super) struct Sessions {
    ticket: Option<Secret>,
    token: Option<Secret>,
}

impl Sessions {
    pub(super) fn issue(&mut self) -> Result<String, &'static str> {
        let ticket = Secret::new(LINK)?;
        let value = ticket.value.clone();
        self.ticket = Some(ticket);
        Ok(value)
    }

    pub(super) fn exchange(&mut self, candidate: &str) -> Option<String> {
        if !self.ticket.as_ref()?.matches(candidate) {
            return None;
        }
        self.ticket = None;
        let token = Secret::new(SESSION).ok()?;
        let value = token.value.clone();
        self.token = Some(token);
        Some(value)
    }

    pub(super) fn authorized(&self, header: &str) -> bool {
        header.strip_prefix("Bearer ").is_some_and(|value| {
            self.token
                .as_ref()
                .is_some_and(|token| token.matches(value))
        })
    }

    pub(super) fn logout(&mut self) {
        self.token = None;
        self.ticket = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_use_expiry_replacement_and_logout() {
        let mut s = Sessions::default();
        let old = s.issue().unwrap();
        let valid = s.issue().unwrap();
        assert!(!s.authorized(&format!("Bearer {valid}")));
        assert!(s.exchange(&old).is_none());
        let header = format!("Bearer {}", s.exchange(&valid).unwrap());
        assert!(s.exchange(&valid).is_none());
        assert!(s.authorized(&header));
        let expired = s.issue().unwrap();
        s.ticket.as_mut().unwrap().expires = Instant::now();
        assert!(s.exchange(&expired).is_none());
        let ticket = s.issue().unwrap();
        let fresh = format!("Bearer {}", s.exchange(&ticket).unwrap());
        assert!(!s.authorized(&header));
        assert!(s.authorized(&fresh));
        s.token.as_mut().unwrap().expires = Instant::now();
        assert!(!s.authorized(&fresh));
        let ticket = s.issue().unwrap();
        let fresh = format!("Bearer {}", s.exchange(&ticket).unwrap());
        let ticket = s.issue().unwrap();
        s.logout();
        assert!(!s.authorized(&fresh));
        assert!(s.exchange(&ticket).is_none());
    }
}
