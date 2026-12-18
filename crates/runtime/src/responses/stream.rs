//! Incremental display is independent of authority to perform an action.
//! A partial stream can never yield a tool call.
mod messages;

use super::{
    ApiKey, Block, Item, MAX_RESPONSE, MAX_RESULT, Protocol, Response, Service, Turn, TurnError,
    Value, decode, interrupted, parse_items, parse_response, protocol,
};
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read};
use zeroize::Zeroizing;

// SSE repeats identifiers and envelope fields with every token. Bound the
// complete wire stream as well as each individual JSON event and final output.
const MAX_STREAM: usize = 16 * MAX_RESPONSE;

fn events(input: impl Read) -> impl Iterator<Item = Result<String, TurnError>> {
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
struct Preview<'a> {
    key: &'a str,
    text: Zeroizing<String>,
    shown: usize,
    chars: usize,
    on_text: &'a mut dyn FnMut(&str),
}

impl Preview<'_> {
    fn push(&mut self, part: &str) -> Result<(), TurnError> {
        self.chars += part.chars().count();
        if self.chars > MAX_RESULT || part.contains('\0') {
            return Err(protocol());
        }
        self.text.push_str(part);
        let pending = &self.text[self.shown..];
        if pending.contains(self.key) {
            return Err(protocol());
        }
        // API keys are ASCII, so any matching suffix starts on a UTF-8 boundary.
        let hold = (1..=pending.len().min(self.key.len() - 1))
            .rev()
            .find(|&n| pending.ends_with(&self.key[..n]))
            .unwrap_or(0);
        self.emit(self.text.len() - hold);
        Ok(())
    }

    fn emit(&mut self, end: usize) {
        if self.shown < end {
            (self.on_text)(&self.text[self.shown..end]);
            self.shown = end;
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
    let mut preview = Preview {
        key: key.expose(),
        text: Zeroizing::new(String::new()),
        shown: 0,
        chars: 0,
        on_text,
    };
    let mut events = events(input);
    let turn = match service.protocol {
        Protocol::Openai => {
            let items = responses(&mut events, &mut preview)?;
            parse_items(items, service, key, history)?
        }
        kind => {
            let bytes = messages::read(kind, &mut events, &mut |part| preview.push(part))?;
            if bytes.len() > MAX_RESPONSE {
                return Err(protocol());
            }
            parse_response(&bytes, service, key, history)?
        }
    };
    preview.emit(preview.text.len());
    Ok(turn)
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.output_text.delta")]
    Text { delta: String },
    #[serde(rename = "response.output_item.done")]
    ItemDone { item: Item },
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(
        rename = "response.created",
        alias = "response.queued",
        alias = "response.in_progress",
        alias = "response.output_item.added",
        alias = "response.content_part.added",
        alias = "response.content_part.done",
        alias = "response.output_text.done",
        alias = "response.output_text.annotation.added",
        alias = "response.function_call_arguments.delta",
        alias = "response.function_call_arguments.done",
        alias = "response.reasoning_summary_part.added",
        alias = "response.reasoning_summary_part.done",
        alias = "response.reasoning_summary_text.delta",
        alias = "response.reasoning_summary_text.done",
        alias = "response.reasoning_text.delta",
        alias = "response.reasoning_text.done",
        alias = "ping"
    )]
    Metadata,
}

fn responses(
    events: &mut impl Iterator<Item = Result<String, TurnError>>,
    preview: &mut Preview<'_>,
) -> Result<Vec<Item>, TurnError> {
    let mut done = Vec::new();
    for data in events {
        match decode::<Event>(data?.as_bytes())? {
            Event::Text { delta } => preview.push(&delta)?,
            Event::ItemDone { item } => done.push(item),
            Event::Metadata => (),
            Event::Completed { response } => {
                let output = response.completed()?;
                if !done.is_empty() && done != output {
                    return Err(protocol());
                }
                let mut visible = String::new();
                for item in &output {
                    if let Item::Message { content, .. } = item {
                        for Block::OutputText { text } in content {
                            visible.push_str(text);
                        }
                    }
                }
                // A gateway may send completed items without text deltas.
                // Never allow the terminal frame to substitute different text.
                let rest = visible
                    .strip_prefix(preview.text.as_str())
                    .ok_or_else(protocol)?;
                preview.push(rest)?;
                return Ok(output);
            }
        }
    }
    Err(interrupted())
}
