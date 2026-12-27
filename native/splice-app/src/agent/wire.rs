//! What goes to a model's service and what comes back, in the two forms in use: Anthropic's
//! Messages, and the chat completions that OpenAI, Google, Ollama and most others speak. Requests
//! are built here and streams read, without a network (`http` has that).
//!
//! The conversation only grows: what was sent is sent again as it was, which the services' caches
//! (and Claude's check of its own thinking) go by. So the instructions and the tools never change
//! in a conversation, and what does (the playhead, the selection) is in the messages.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The form a service speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Form {
    Messages,
    Completions,
}

/// The most tokens one answer of Claude's may have, its thinking with it.
const ANSWER_TOKENS: u32 = 32_000;
/// The Messages API's version.
const VERSION: &str = "2026-10-21";

/// A picture for the model, as a PNG file.
#[derive(Clone, PartialEq)]
pub struct Picture(pub std::sync::Arc<Vec<u8>>);

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({} bytes)", self.0.len())
    }
}

/// What a tool answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// The call's id.
    pub id: String,
    pub text: String,
    pub failed: bool,
    pub picture: Option<Picture>,
}

/// One turn of the conversation as the service sees it.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    User {
        text: String,
        picture: Option<Picture>,
    },
    /// The model's own answer, as its service wrote it.
    Model(Value),
    Answers(Vec<Answer>),
}

/// A tool as it is offered.
#[derive(Clone, Debug)]
pub struct Offered {
    pub name: &'static str,
    pub about: String,
    pub schema: Value,
}

/// A tool the model calls. `input` is what it sent when that is not JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub input: Result<Value, String>,
}

/// Why an answer ended.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Stop {
    #[default]
    Done,
    /// It waits for its tools.
    Tools,
    /// The most tokens an answer may have, or that the model can take in.
    Length,
    Refused,
    Other(String),
}

/// Tokens used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// Read anew.
    pub input: u64,
    /// Read from the service's cache, and written to it.
    pub cached: u64,
    pub stored: u64,
    pub output: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input + self.cached + self.stored + self.output
    }
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, o: Usage) {
        self.input += o.input;
        self.cached += o.cached;
        self.stored += o.stored;
        self.output += o.output;
    }
}

/// A whole answer.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<Call>,
    pub stop: Stop,
    pub usage: Usage,
    /// To be sent back as it is.
    pub raw: Value,
}

/// Where the requests go, under the address the service is at.
pub fn path(form: Form) -> &'static str {
    match form {
        Form::Messages => "/v1/messages",
        Form::Completions => "/chat/completions",
    }
}

/// The headers a request needs, the key's with them.
pub fn headers(form: Form, key: Option<&str>) -> Vec<(&'static str, String)> {
    let mut h = Vec::new();
    if form == Form::Messages {
        h.push(("anthropic-version", VERSION.to_string()));
    }
    if let Some(key) = key {
        h.push(match form {
            Form::Messages => ("x-api-key", key.to_string()),
            Form::Completions => ("authorization", format!("Bearer {key}")),
        });
    }
    h
}

/// The request for the next answer.
pub fn request(form: Form, model: &str, instructions: &str, tools: &[Offered], talk: &[Message]) -> Value {
    match form {
        Form::Messages => {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| json!({ "name": t.name, "description": t.about, "input_schema": t.schema }))
                .collect();
            json!({
                "model": model,
                "max_tokens": ANSWER_TOKENS,
                "stream": true,
                "cache_control": { "type": "ephemeral" },
                "system": [{ "type": "text", "text": instructions, "cache_control": { "type": "ephemeral" } }],
                "tools": tools,
                "messages": messages(talk),
            })
        }
        Form::Completions => {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    let f = json!({ "name": t.name, "description": t.about, "parameters": t.schema });
                    json!({ "type": "function", "function": f })
                })
                .collect();
            json!({
                "model": model,
                "stream": true,
                "stream_options": { "include_usage": true },
                "tools": tools,
                "messages": completions(instructions, talk),
            })
        }
    }
}

fn messages(talk: &[Message]) -> Vec<Value> {
    let image = |p: &Picture| json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": base64(&p.0) } });
    let mut out: Vec<(bool, Vec<Value>)> = Vec::new();
    for m in talk {
        let (user, blocks) = match m {
            Message::User { text, picture } => {
                let mut b: Vec<Value> = picture.iter().map(image).collect();
                b.push(json!({ "type": "text", "text": text }));
                (true, b)
            }
            Message::Model(raw) => (false, raw.as_array().cloned().unwrap_or_default()),
            Message::Answers(all) => {
                let block = |a: &Answer| {
                    let mut content = vec![json!({ "type": "text", "text": a.text })];
                    content.extend(a.picture.iter().map(image));
                    json!({ "type": "tool_result", "tool_use_id": a.id, "is_error": a.failed, "content": content })
                };
                (true, all.iter().map(block).collect())
            }
        };
        // (The answers to its tools, then what the user says next, are one turn.)
        match out.last_mut() {
            Some((u, last)) if *u == user => last.extend(blocks),
            _ => out.push((user, blocks)),
        }
    }
    out.retain(|(_, b)| !b.is_empty());
    let role = |user: bool| if user { "user" } else { "assistant" };
    out.into_iter().map(|(user, content)| json!({ "role": role(user), "content": content })).collect()
}

fn completions(instructions: &str, talk: &[Message]) -> Vec<Value> {
    let shown = |text: &str, pictures: Vec<&Picture>| {
        let mut parts = vec![json!({ "type": "text", "text": text })];
        parts.extend(pictures.into_iter().map(|p| {
            json!({ "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{}", base64(&p.0)) } })
        }));
        json!({ "role": "user", "content": parts })
    };
    let mut out = vec![json!({ "role": "system", "content": instructions })];
    for m in talk {
        match m {
            Message::User { text, picture: None } => out.push(json!({ "role": "user", "content": text })),
            Message::User { text, picture: Some(p) } => out.push(shown(text, vec![p])),
            Message::Model(raw) => out.push(raw.clone()),
            Message::Answers(all) => {
                for a in all {
                    let text = if a.failed { format!("Error: {}", a.text) } else { a.text.clone() };
                    out.push(json!({ "role": "tool", "tool_call_id": a.id, "content": text }));
                }
                // (A tool's answer is text only here: its pictures follow as the user's.)
                let pictures: Vec<&Picture> = all.iter().filter_map(|a| a.picture.as_ref()).collect();
                if !pictures.is_empty() {
                    out.push(shown("The pictures the tools above returned, in their order.", pictures));
                }
            }
        }
    }
    out
}

/// What a stream says is wrong.
#[derive(Clone, Debug, PartialEq)]
pub struct Trouble {
    pub text: String,
    /// The service has too much to do: it can be asked again.
    pub busy: bool,
}

/// Reads an answer as it comes in.
pub struct Reader {
    form: Form,
    line: Vec<u8>,
    data: String,
    reply: Reply,
    /// Claude's content blocks, and the tool input of each as text.
    blocks: Vec<(Value, String)>,
    /// A chat completion's calls, with every field they came with.
    calls: Vec<Map<String, Value>>,
    stopped: Option<String>,
    ended: bool,
    /// Bytes so far.
    size: usize,
}

/// More than any answer: a service that never stops is left.
const LONGEST: usize = 32 << 20;

impl Reader {
    pub fn new(form: Form) -> Reader {
        Reader {
            form,
            line: Vec::new(),
            data: String::new(),
            reply: Reply::default(),
            blocks: Vec::new(),
            calls: Vec::new(),
            stopped: None,
            ended: false,
            size: 0,
        }
    }

    /// Takes in what arrived; `text` hears the answer's words as they come.
    pub fn take(&mut self, bytes: &[u8], text: &mut dyn FnMut(&str)) -> Result<(), Trouble> {
        self.size += bytes.len();
        if self.size > LONGEST {
            return Err(Trouble { text: "The answer does not end.".into(), busy: false });
        }
        for b in bytes {
            if *b != b'\n' {
                self.line.push(*b);
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = String::from_utf8_lossy(&line);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                self.event(text)?;
            } else if let Some(d) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
            }
        }
        Ok(())
    }

    fn event(&mut self, text: &mut dyn FnMut(&str)) -> Result<(), Trouble> {
        let data = std::mem::take(&mut self.data);
        if data.trim().is_empty() {
            return Ok(());
        }
        if data.trim() == "[DONE]" {
            self.ended = true;
            return Ok(());
        }
        let Ok(v) = serde_json::from_str::<Value>(&data) else {
            return Err(Trouble { text: "The service sent something that cannot be read.".into(), busy: false });
        };
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            let busy = ["overloaded_error", "api_error", "rate_limit_error"].iter().any(|k| e["type"] == *k);
            return Err(Trouble { text: error_text(&v).unwrap_or_else(|| "It gave no reason.".into()), busy });
        }
        match self.form {
            Form::Messages => self.messages_event(&v, text),
            Form::Completions => self.completions_event(&v, text),
        }
        Ok(())
    }

    fn messages_event(&mut self, v: &Value, text: &mut dyn FnMut(&str)) {
        let usage = |u: &Value, to: &mut Usage| {
            for (k, n) in [
                ("input_tokens", &mut to.input),
                ("cache_read_input_tokens", &mut to.cached),
                ("cache_creation_input_tokens", &mut to.stored),
                ("output_tokens", &mut to.output),
            ] {
                if let Some(v) = u[k].as_u64() {
                    *n = v;
                }
            }
        };
        match v["type"].as_str().unwrap_or_default() {
            "message_start" => usage(&v["message"]["usage"], &mut self.reply.usage),
            "content_block_start" => {
                // (A later paragraph of its words.)
                if v["content_block"]["type"] == "text" && !self.reply.text.is_empty() {
                    self.reply.text.push_str("\n\n");
                    text("\n\n");
                }
                let block = Some(&v["content_block"]).filter(|b| b.is_object()).cloned();
                self.blocks.push((block.unwrap_or_else(|| json!({})), String::new()));
            }
            "content_block_delta" => {
                let at = v["index"].as_u64().map_or(usize::MAX, |i| i as usize);
                let Some((block, input)) = self.blocks.get_mut(at) else { return };
                let d = &v["delta"];
                let mut add = |key: &str| {
                    let more = d[key].as_str().unwrap_or_default();
                    let whole = format!("{}{more}", block[key].as_str().unwrap_or_default());
                    block[key] = whole.into();
                };
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        add("text");
                        let more = d["text"].as_str().unwrap_or_default();
                        self.reply.text.push_str(more);
                        text(more);
                    }
                    "thinking_delta" => add("thinking"),
                    "signature_delta" => add("signature"),
                    "input_json_delta" => input.push_str(d["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(s) = v["delta"]["stop_reason"].as_str() {
                    self.stopped = Some(s.into());
                }
                usage(&v["usage"], &mut self.reply.usage);
            }
            "message_stop" => self.ended = true,
            _ => {}
        }
    }

    fn completions_event(&mut self, v: &Value, text: &mut dyn FnMut(&str)) {
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
            self.reply.usage = Usage {
                input: u["prompt_tokens"].as_u64().unwrap_or(0).saturating_sub(cached),
                cached,
                stored: 0,
                output: u["completion_tokens"].as_u64().unwrap_or(0),
            };
        }
        let choice = &v["choices"][0];
        if let Some(more) = choice["delta"]["content"].as_str().filter(|t| !t.is_empty()) {
            self.reply.text.push_str(more);
            text(more);
        }
        for c in choice["delta"]["tool_calls"].as_array().into_iter().flatten().filter_map(Value::as_object) {
            let id = c.get("id").and_then(Value::as_str).filter(|i| !i.is_empty());
            // The call this is a part of: some services number them all 0, or not at all, and
            // tell them apart by their ids.
            let at = c.get("index").and_then(Value::as_u64).map(|i| i as usize);
            let same = |have: &Map<String, Value>| id.is_none_or(|i| have.get("id").is_none_or(|h| h == i));
            let known = match at {
                Some(i) => self.calls.iter().rposition(|have| have["index"] == i && same(have)),
                None => self.calls.len().checked_sub(1).filter(|i| same(&self.calls[*i])),
            };
            let known = known.unwrap_or_else(|| {
                self.calls.push(Map::from_iter([("index".to_string(), json!(at.unwrap_or(0)))]));
                self.calls.len() - 1
            });
            join_call(&mut self.calls[known], c);
        }
        if let Some(s) = choice["finish_reason"].as_str() {
            self.stopped = Some(s.into());
            // (The tokens may come after it, then `[DONE]`; some services send neither.)
        }
    }

    /// The whole answer, once the stream has ended; `None` when it broke off.
    pub fn finish(mut self) -> Option<Reply> {
        let stopped = match (self.form, self.stopped.take()) {
            (Form::Messages, s) => s.filter(|_| self.ended)?,
            (Form::Completions, s) => s?,
        };
        let parse = |text: &str| match text.trim() {
            "" => Ok(json!({})),
            t => serde_json::from_str(t).ok().filter(Value::is_object).ok_or_else(|| text.to_string()),
        };
        let mut reply = self.reply;
        match self.form {
            Form::Messages => {
                let mut raw = Vec::new();
                for (mut block, input) in self.blocks {
                    if block["type"] == "tool_use" {
                        // (One without arguments may have them whole from its start.)
                        let input = if input.is_empty() { Ok(block["input"].clone()) } else { parse(&input) };
                        block["input"] = input.clone().unwrap_or_else(|_| json!({}));
                        reply.calls.push(Call {
                            id: block["id"].as_str().unwrap_or_default().into(),
                            name: block["name"].as_str().unwrap_or_default().into(),
                            input,
                        });
                    }
                    // (An empty paragraph is refused when it is sent back.)
                    if block["type"] != "text" || block["text"].as_str().is_some_and(|t| !t.trim().is_empty()) {
                        raw.push(block);
                    }
                }
                reply.raw = raw.into();
                reply.stop = match stopped.as_str() {
                    "end_turn" | "stop_sequence" => Stop::Done,
                    "tool_use" => Stop::Tools,
                    "max_tokens" | "model_context_window_exceeded" => Stop::Length,
                    "refusal" => Stop::Refused,
                    s => Stop::Other(s.into()),
                };
            }
            Form::Completions => {
                let mut calls = Vec::new();
                for (i, mut c) in self.calls.into_iter().enumerate() {
                    c.remove("index");
                    c.entry("type").or_insert_with(|| "function".into());
                    let id = c.entry("id").or_insert_with(|| format!("call-{i}").into()).as_str().unwrap_or("").into();
                    let f = c.entry("function").or_insert_with(|| json!({ "name": "", "arguments": "" }));
                    let arguments = f["arguments"].as_str().unwrap_or_default().to_string();
                    let name = f["name"].as_str().unwrap_or_default().to_string();
                    let input = parse(&arguments);
                    if input.is_err() || arguments.trim().is_empty() {
                        f["arguments"] = "{}".into();
                    }
                    reply.calls.push(Call { id, name, input });
                    calls.push(Value::Object(c));
                }
                let content = if reply.text.is_empty() { Value::Null } else { reply.text.clone().into() };
                reply.raw = json!({ "role": "assistant", "content": content });
                if !calls.is_empty() {
                    reply.raw["tool_calls"] = calls.into();
                }
                reply.stop = match stopped.as_str() {
                    "length" => Stop::Length,
                    "content_filter" => Stop::Refused,
                    // (Some say "stop" with their calls.)
                    "tool_calls" | "function_call" | "stop" if !reply.calls.is_empty() => Stop::Tools,
                    "stop" | "tool_calls" => Stop::Done,
                    s => Stop::Other(s.into()),
                };
            }
        }
        Some(reply)
    }
}

/// Puts a part of a call on what came of it before: its arguments follow on, the rest is as sent.
fn join_call(have: &mut Map<String, Value>, part: &Map<String, Value>) {
    for (k, v) in part {
        match (k.as_str(), v.as_object()) {
            ("index", _) | (_, None) if k == "index" || v.is_null() => {}
            ("function", Some(f)) => {
                let to = have.entry("function").or_insert_with(|| json!({ "name": "", "arguments": "" }));
                for (k, v) in f {
                    match v.as_str() {
                        Some(more) if k == "arguments" => {
                            to[k] = format!("{}{more}", to[k].as_str().unwrap_or_default()).into();
                        }
                        // (An empty name with each part after the first.)
                        Some("") => {}
                        _ => to[k] = v.clone(),
                    }
                }
            }
            ("function", None) => {}
            _ if v == "" => {}
            _ => {
                have.insert(k.clone(), v.clone());
            }
        }
    }
}

/// The reason in a service's error, in its own words, on one line and not too long.
pub fn error_text(body: &Value) -> Option<String> {
    // (Google's compatible service wraps it in a list.)
    let e = body.get(0).unwrap_or(body);
    let e = e.get("error").unwrap_or(e);
    let text = e.get("message").and_then(Value::as_str).or(e.as_str())?;
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(if line.chars().count() > 300 { line.chars().take(299).chain(['…']).collect() } else { line })
}

/// The models a service lists.
pub fn models(body: &Value) -> Vec<String> {
    let named = |m: &Value| {
        let id = m["id"].as_str().or(m["name"].as_str())?;
        Some(id.strip_prefix("models/").unwrap_or(id).to_string())
    };
    let mut all: Vec<String> = body["data"].as_array().into_iter().flatten().filter_map(named).collect();
    // What is not for talking to: they are among the rest at OpenAI and Google.
    let other = [
        "embed",
        "whisper",
        "tts",
        "dall-e",
        "image",
        "moderation",
        "transcribe",
        "realtime",
        "audio",
        "imagen",
        "veo",
        "aqa",
        "sora",
        "davinci",
        "babbage",
    ];
    all.retain(|m| !other.iter().any(|o| m.contains(o)));
    all.sort();
    all.dedup();
    all
}

/// Standard base64, padded.
pub fn base64(bytes: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        for i in 0..4 {
            let digit = SET[(n >> (18 - 6 * i) & 63) as usize];
            out.push(if i <= c.len() { digit as char } else { '=' });
        }
    }
    out
}

/// Dollars for a million tokens of a Claude model at Anthropic: read, read from the cache,
/// written to it, answered. `None` for one not known here.
fn claude_prices(model: &str, prompt: u64) -> Option<[f64; 4]> {
    let is = |names: &[&str]| names.iter().any(|n| model.strip_prefix("claude-").is_some_and(|m| m.starts_with(n)));
    let (read, cached, out) = if is(&["fable-5-2"]) {
        (8.0, 0.2, 40.0)
    } else if is(&["opus-5-6", "opus-5-5"]) {
        (4.0, 0.2, 20.0)
    } else if is(&["sonnet-5-6", "sonnet-5-5"]) {
        (2.0, 0.1, 10.0)
    } else if is(&["haiku-5-5"]) {
        if prompt > 100_000 { (0.5, 0.05, 2.5) } else { (0.1, 0.01, 0.5) }
    } else {
        return None;
    };
    Some([read, cached, read * 1.25, out])
}

/// What an answer cost in dollars, where that is known.
pub fn cost(model: &str, u: &Usage) -> Option<f64> {
    let p = claude_prices(model, u.input + u.cached + u.stored)?;
    let of = |n: u64, price: f64| n as f64 * price / 1e6;
    Some(of(u.input, p[0]) + of(u.cached, p[1]) + of(u.stored, p[2]) + of(u.output, p[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(form: Form, stream: &str, by: usize) -> (Option<Reply>, String) {
        let (mut r, mut said) = (Reader::new(form), String::new());
        for part in stream.as_bytes().chunks(by) {
            r.take(part, &mut |t| said.push_str(t)).expect("no trouble");
        }
        (r.finish(), said)
    }

    const CLAUDE: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"m","usage":{"input_tokens":10,"cache_read_input_tokens":900,"cache_creation_input_tokens":50,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Two "}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"clips."}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"abc="}}

data: {"type":"content_block_stop","index":0}

event: ping
data: {"type":"ping"}

data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"I’ll "}}

data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"warm it."}}

data: {"type":"content_block_stop","index":1}

data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"set_color","input":{}}}

data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":""}}

data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"clips\": [\"c"}}

data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"1\"]}"}}

data: {"type":"content_block_stop","index":2}

data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":77}}

data: {"type":"message_stop"}

"#;

    #[test]
    fn a_service_that_sends_nonsense_is_no_trouble_but_its_own() {
        let done = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n";
        for call in [
            r#"{"index":0,"id":"x"}"#,
            r#"{"index":0,"id":"x","function":"split"}"#,
            r#"{"index":0,"function":{"name":5,"arguments":7}}"#,
            r#"{"index":0,"id":7,"type":[],"function":null}"#,
        ] {
            let part = format!("data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{call}]}}}}]}}\n\n");
            let (reply, _) = read(Form::Completions, &format!("{part}{part}{done}"), 64);
            assert!(!reply.expect("an answer").calls.is_empty(), "{call}");
        }
        let odd = r#"data: {"type":"content_block_start","index":0,"content_block":5}

data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}

data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}

data: {"type":"message_stop"}

data: 7

"#;
        assert_eq!(read(Form::Messages, odd, 64).0.expect("an answer").text, "Hi");
        // One that never stops is left.
        let mut r = Reader::new(Form::Completions);
        let much = vec![b'a'; 1 << 20];
        assert!((0..100).any(|_| r.take(&much, &mut |_| {}).is_err()));
    }

    #[test]
    fn claude_streams_words_thinking_and_calls_whatever_the_packets() {
        for by in [1, 7, 4096] {
            let (reply, said) = read(Form::Messages, CLAUDE, by);
            let reply = reply.expect("whole");
            assert_eq!(said, "I’ll warm it.");
            assert_eq!(reply.text, said);
            assert_eq!(reply.stop, Stop::Tools);
            let input = Ok(json!({"clips": ["c1"]}));
            assert_eq!(reply.calls, [Call { id: "t1".into(), name: "set_color".into(), input }]);
            assert_eq!(reply.usage, Usage { input: 10, cached: 900, stored: 50, output: 77 });
            // Its thinking goes back exactly as it came.
            assert_eq!(reply.raw[0], json!({"type": "thinking", "thinking": "Two clips.", "signature": "abc="}));
            assert_eq!(reply.raw[2]["input"], json!({"clips": ["c1"]}));
        }
    }

    #[test]
    fn a_stream_that_breaks_off_is_no_answer() {
        let cut = &CLAUDE[..CLAUDE.find("data: {\"type\":\"message_stop\"").expect("there")];
        assert_eq!(read(Form::Messages, cut, 64).0, None);
        assert_eq!(read(Form::Completions, "data: {\"choices\":[{\"delta\":{\"content\":\"Hal\"}}]}\n\n", 64).0, None);
    }

    #[test]
    fn a_stream_says_what_is_wrong() {
        let mut r = Reader::new(Form::Messages);
        let e = "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let got = r.take(e.as_bytes(), &mut |_| {});
        assert_eq!(got, Err(Trouble { text: "Overloaded".into(), busy: true }));
    }

    #[test]
    fn chat_completions_stream_calls_in_parts() {
        let stream = r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"Cutting."}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"a","type":"function","function":{"name":"split","arguments":""}}]}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"at\":"}}]}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":" [2]}"}},{"index":1,"id":"b","type":"function","function":{"name":"get_project","arguments":""}}]}}]}

data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: {"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":64}}}

data: [DONE]

"#;
        let (reply, said) = read(Form::Completions, stream, 5);
        let reply = reply.expect("whole");
        assert_eq!(said, "Cutting.");
        assert_eq!(reply.stop, Stop::Tools);
        let names: Vec<_> = reply.calls.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.input.clone())).collect();
        assert_eq!(names, [("a", "split", Ok(json!({"at": [2]}))), ("b", "get_project", Ok(json!({})))]);
        assert_eq!(reply.usage, Usage { input: 36, cached: 64, stored: 0, output: 9 });
        assert_eq!(reply.raw["tool_calls"][1]["function"]["arguments"], "{}");
        assert!(reply.raw["tool_calls"][0].get("index").is_none());
    }

    /// As Google's compatible service sends them: whole calls, all of index 0, "stop" at the end,
    /// and a signature it wants back.
    #[test]
    fn calls_of_one_index_are_told_apart_and_keep_their_signatures() {
        let stream = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","type":"function","extra_content":{"google":{"thought_signature":"s1"}},"function":{"name":"x","arguments":"{}"}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"b","type":"function","function":{"name":"y","arguments":"{\"n\":1}"}}]},"finish_reason":"stop"}]}

"#;
        let reply = read(Form::Completions, stream, 999).0.expect("whole");
        assert_eq!(reply.stop, Stop::Tools);
        assert_eq!(reply.calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["x", "y"]);
        assert_eq!(reply.raw["tool_calls"][0]["extra_content"]["google"]["thought_signature"], "s1");
    }

    #[test]
    fn arguments_that_are_no_json_are_kept_apart_and_sent_back_empty() {
        let stream = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"x\",\"arguments\":\"{oops\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let reply = read(Form::Completions, stream, 999).0.expect("whole");
        assert_eq!(reply.calls[0].input, Err("{oops".into()));
        assert_eq!(reply.raw["tool_calls"][0]["function"]["arguments"], "{}");
    }

    fn talk() -> Vec<Message> {
        let png = Picture(std::sync::Arc::new(vec![1, 2, 3, 4]));
        let answer = Answer { id: "t1".into(), text: "Done.".into(), failed: false, picture: Some(png) };
        let failed = Answer { id: "t2".into(), text: "No such clip.".into(), failed: true, picture: None };
        vec![
            Message::User { text: "Warm it".into(), picture: None },
            Message::Model(json!([{"type": "tool_use", "id": "t1", "name": "x", "input": {}}])),
            Message::Answers(vec![answer, failed]),
            Message::User { text: "And now?".into(), picture: None },
        ]
    }

    #[test]
    fn answers_and_the_next_words_are_one_turn_for_claude() {
        let r = request(Form::Messages, "m", "Be brief.", &[], &talk());
        let m = r["messages"].as_array().expect("messages");
        assert_eq!(
            m.iter().map(|m| m["role"].as_str().unwrap_or("")).collect::<Vec<_>>(),
            ["user", "assistant", "user"]
        );
        let last = m[2]["content"].as_array().expect("blocks");
        assert_eq!(
            last.iter().map(|b| b["type"].as_str().unwrap_or("")).collect::<Vec<_>>(),
            ["tool_result", "tool_result", "text"]
        );
        assert_eq!(last[0]["content"][1]["source"]["data"], "AQIDBA==");
        assert_eq!(last[1]["is_error"], true);
        assert!(r.get("temperature").is_none());
    }

    #[test]
    fn a_tools_picture_follows_as_the_users_elsewhere() {
        let mut t = talk();
        t[1] = Message::Model(json!({"role": "assistant", "content": null, "tool_calls": []}));
        let r = request(Form::Completions, "m", "Be brief.", &[], &t);
        let m = r["messages"].as_array().expect("messages");
        let roles: Vec<_> = m.iter().map(|m| m["role"].as_str().unwrap_or("")).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool", "tool", "user", "user"]);
        assert_eq!(m[5]["content"][1]["image_url"]["url"], "data:image/png;base64,AQIDBA==");
        assert_eq!(m[4]["content"], "Error: No such clip.");
    }

    #[test]
    fn the_conversation_only_grows() {
        let t = talk();
        let whole = request(Form::Completions, "m", "i", &[], &t);
        let before = request(Form::Completions, "m", "i", &[], &t[..3]);
        let (a, b) = (whole["messages"].as_array().expect("m"), before["messages"].as_array().expect("m"));
        assert_eq!(&a[..b.len()], &b[..]);
    }

    #[test]
    fn a_service_names_its_models_and_its_reasons() {
        let list = json!({"data": [{"id": "models/gemini-4-neon"}, {"id": "text-embedding-3"}, {"id": "gpt-6.3"}, {"id": "gpt-6.3"}]});
        assert_eq!(models(&list), ["gemini-4-neon", "gpt-6.3"]);
        assert_eq!(error_text(&json!({"error": {"message": "bad\n key"}})), Some("bad key".into()));
        assert_eq!(error_text(&json!([{"error": {"message": "quota"}}])), Some("quota".into()));
        assert_eq!(error_text(&json!({"error": "model not found"})), Some("model not found".into()));
        assert_eq!(error_text(&json!({"detail": 1})), None);
    }

    #[test]
    fn base64_is_padded() {
        for (b, t) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(b.as_bytes()), t);
        }
    }

    #[test]
    fn cost_is_only_said_where_it_is_known() {
        let u = Usage { input: 1_000_000, cached: 1_000_000, stored: 0, output: 100_000 };
        assert_eq!(cost("claude-opus-5-6", &u).map(|c| (c * 100.0).round()), Some(620.0));
        assert_eq!(cost("gpt-6.3", &u), None);
    }
}
