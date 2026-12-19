//! Incremental display is independent of authority to perform an action.
//! A partial stream can never yield a tool call.
mod messages;

use super::{
    ApiKey, MAX_RESPONSE, MAX_RESULT, Service, Turn, TurnError, Value, interrupted,
    parse_agent_response, protocol,
};
use std::io::{BufRead, BufReader, Read};
use zeroize::Zeroizing;

// SSE repeats identifiers and envelope fields with every token. Bound the
// complete wire stream as well as each individual JSON event and final output.
const MAX_STREAM: usize = 16 * MAX_RESPONSE;

pub(super) fn events(input: impl Read) -> impl Iterator<Item = Result<String, TurnError>> {
    let mut reader = BufReader::new(input);
    let mut remaining = MAX_STREAM;
    let mut line = String::new();
    std::iter::from_fn(move || {
        let mut data = String::new();
        loop {
            line.clear();
            let limit = remaining.min(MAX_RESPONSE);
            let n = match reader.by_ref().take(limit as u64 + 1).read_line(&mut line) {
                Ok(0) => return None,
                Ok(n) if n <= limit => n,
                Ok(_) => return Some(Err(protocol())),
                Err(_) => return Some(Err(interrupted())),
            };
            remaining -= n;
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() && !data.is_empty() {
                data.pop(); // final SSE data-line delimiter
                return Some(Ok(data));
            }
            if let Some(part) = line.strip_prefix("data:") {
                data.push_str(part.strip_prefix(' ').unwrap_or(part));
                data.push('\n');
                if data.len() > MAX_RESPONSE {
                    return Some(Err(protocol()));
                }
            }
        }
    })
}

// A secret may span multiple events. Hold back only a possible prefix, not
// the entire key length, so even a short reply is visible immediately.
pub(crate) struct Preview<'a> {
    key: &'a str,
    pending: Zeroizing<String>,
    chars: usize,
    on_text: &'a mut dyn FnMut(&str),
}

impl<'a> Preview<'a> {
    pub(crate) fn new(key: &'a ApiKey, on_text: &'a mut dyn FnMut(&str)) -> Self {
        Self {
            key: key.expose(),
            pending: Zeroizing::new(String::new()),
            chars: 0,
            on_text,
        }
    }

    pub(crate) fn push(&mut self, part: &str) -> Result<(), TurnError> {
        self.chars += part.chars().count();
        if self.chars > MAX_RESULT || part.contains('\0') {
            return Err(protocol());
        }
        self.pending.push_str(part);
        if self.pending.contains(self.key) {
            self.pending.clear();
            return Err(protocol());
        }
        // API keys are ASCII, so any matching suffix starts on a UTF-8 boundary.
        let hold = (1..=self.pending.len().min(self.key.len() - 1))
            .rev()
            .find(|&n| self.pending.ends_with(&self.key[..n]))
            .unwrap_or(0);
        let emit = self.pending.len() - hold;
        if emit > 0 {
            (self.on_text)(&self.pending[..emit]);
            self.pending.drain(..emit);
        }
        Ok(())
    }

    /// Only flush a held key prefix after successful terminal validation.
    pub(crate) fn finish(self) {
        if !self.pending.is_empty() {
            (self.on_text)(&self.pending);
        }
    }
}

pub(super) fn read(
    input: impl Read,
    service: &Service,
    key: &ApiKey,
    history: &[Value],
    on_text: &mut dyn FnMut(&str),
) -> Result<Turn, TurnError> {
    read_agent(input, service, key, history, false, on_text)
}

pub(super) fn read_agent(
    input: impl Read,
    service: &Service,
    key: &ApiKey,
    history: &[Value],
    project: bool,
    on_text: &mut dyn FnMut(&str),
) -> Result<Turn, TurnError> {
    let mut preview = Preview::new(key, on_text);
    let mut events = events(input);
    let bytes = messages::read(service.protocol, &mut events, &mut |part| {
        preview.push(part)
    })?;
    if bytes.len() > MAX_RESPONSE {
        return Err(protocol());
    }
    let turn = parse_agent_response(&bytes, service, key, history, project)?;
    preview.finish();
    Ok(turn)
}
