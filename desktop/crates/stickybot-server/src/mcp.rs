//! The stick tools: an MCP server inside the app, so any Claude session can page you on the stick
//! (a port of `mcp_server.py`).
//!
//! `POST http://127.0.0.1:<port>/mcp` (MCP "Streamable HTTP", JSON-RPC 2.0, one message per POST)
//!
//! Who uses it: this app's own voice session (`brain.rs` passes `--mcp-config`) and, after
//! `POST /api/mcp/terminal/install`, every Claude Code session in a terminal (`claude mcp add
//! --scope user`). Guarded like the rest of the API (`Host`, the token as `Authorization: Bearer` or
//! `X-Stick-Token`, even for GET), plus: an `Origin` header must be the dashboard's own; off in
//! Settings (`mcp_server: false`) -> 503.
//!
//! Protocol (both eras, as mcp_server.py documents them): legacy clients (`initialize`, then
//! `tools/list` / `tools/call` / `ping`, no session ids); modern 2026-07-28 clients (no handshake,
//! `params._meta["io.modelcontextprotocol/protocolVersion"]` mirrored in `MCP-Protocol-Version`,
//! `Mcp-Method`, `Mcp-Name`; `server/discover`; `"resultType": "complete"`). `ask` can wait a minute:
//! with `Accept: text/event-stream` it answers as an SSE stream with keep-alives, and the client
//! closing it clears the question on the stick. Bad arguments are tool errors (`isError`), an unknown
//! tool is a JSON-RPC error. Everything fails closed without the stick, except `stick_status`.
//! Alerts are rate-limited.

use crate::AppState;
use crate::talk::stick_text;
use crate::tool_policy::{self, Caller, Context, Prepared, Profile};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The server's name: Claude Code calls the tools `mcp__stick__<tool>`.
pub const SERVER_NAME: &str = "stick";
pub const SERVER_VERSION: &str = "1.0.0";
pub const MODERN: &[&str] = &["2026-07-28"];
pub const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const META: &str = "io.modelcontextprotocol/";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;

/// notify / celebrate / speak / stick_open: at least this far apart (all sessions together), at most 20 a minute.
pub const ALERT_GAP: Duration = Duration::from_secs(1);
pub const ALERT_PER_MIN: usize = 20;
pub const SSE_KEEPALIVE: Duration = Duration::from_secs(15);
/// progress / pin_home: the card goes to the stick at most this often.
pub const CARD_PUSH_GAP: Duration = Duration::from_millis(500);
/// A progress line stays this long after its last update, or this long once done == total.
pub const PROGRESS_S: f64 = 600.0;
pub const PROGRESS_DONE_S: f64 = 120.0;
pub const NOT_CONNECTED: &str = "stick not connected";

/// These tools always require exact stick approval inside the broker.
pub const MAC_TOOLS: &[&str] = &["open_url", "open_app", "quick_command", "calendar_join"];
/// The calendar tools read the Mac's Calendar, not the stick: they work with no stick connected.
pub const CALENDAR_TOOLS: &[&str] = &["calendar_next", "calendar_today", "calendar_join"];

pub const INSTRUCTIONS: &str = "Tools for the user's M5StickS3, a small device on their desk with a 135x240 screen, two buttons (A, B) and a speaker. Use it like a pager: notify() when a long task finishes or needs them, ask() for a quick A/B decision instead of waiting in the terminal, progress() for long jobs, celebrate() for real wins. Keep texts short (a few words). Don't notify for every small step. stick_status() tells whether they're at their desk.";

/// Brokered tools as Claude Code names them (the broker owns approval).
pub fn allowed_tool_names() -> Vec<String> {
    tools().iter().map(|t| format!("mcp__{SERVER_NAME}__{}", t["name"].as_str().unwrap())).collect()
}

fn text(maxlen: u64, desc: &str) -> Value {
    json!({"type": "string", "maxLength": maxlen, "description": desc})
}

/// The tools, in mcp_server.py's order and words.
pub fn tools() -> &'static [Value] {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let mut tools = vec![
            json!({"name": "notify", "title": "Notify on the stick",
                "description": "Show a short message on the user's stick (a toast, with a sound). Use it when a long task finishes, fails, or needs the user's attention — e.g. 'Tests passed', 'Build failed: 3 errors'. level: info (quiet toast), nice (toast + chime), celebrate (full-screen confetti), heads_up (orange, stays until a button press). At most one per second. Returns 'shown' or why not.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["text"], "properties": {
                    "text": text(130, "What to say, a few words (the first ~40 characters are the title)."),
                    "level": {"type": "string", "enum": ["info", "nice", "celebrate", "heads_up"], "default": "info"},
                    "sound": {"type": "boolean", "description": "Play a sound (default: info no, the others yes)."}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false}}),
            json!({"name": "ask", "title": "Ask on the stick",
                "description": "Ask the user a quick question on the stick and wait for the answer: button A picks the first option, B the second (default options: Yes / No). Shaking the stick dismisses it. Returns the chosen option's label, or 'timeout', 'dismissed', 'busy: …' (another prompt or a voice request is in progress — try again later) or 'stick not connected'. Use for small decisions; keep the question under ~100 characters.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["question"], "properties": {
                    "question": text(160, "The question, short."),
                    "options": {"type": "array", "items": {"type": "string", "maxLength": 16}, "minItems": 1, "maxItems": 2,
                                "description": "1-2 short labels (<= 16 characters): A, then B."},
                    "timeout_s": {"type": "integer", "minimum": 5, "maximum": 120, "default": 60}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
            json!({"name": "celebrate", "title": "Celebrate on the stick",
                "description": "Full-screen confetti and a fanfare on the stick, for real wins (a release, a green CI after a long fight). At most one per second.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "text": text(130, "What happened (default 'Done!').")}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
            json!({"name": "progress", "title": "Progress on the stick",
                "description": "Show progress of a long job on the stick's home screen card, e.g. text='Running tests', done=40, total=120. Call again to update (replaces the line); it disappears 10 minutes after the last update, 2 minutes after done == total. Silent — no sound.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["text"], "properties": {
                    "text": text(140, "What's happening, short."),
                    "done": {"type": "integer", "minimum": 0},
                    "total": {"type": "integer", "minimum": 1}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}}),
            json!({"name": "pin_home", "title": "Pin a line on the stick",
                "description": "Pin a line on the stick's home screen card (instead of the facts/news rotation) for `minutes` (default 30), e.g. 'PR #123 waiting for review'. A new pin replaces the old one; empty text removes it.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["text"], "properties": {
                    "text": text(140, "The line to show ('' removes the pin)."),
                    "minutes": {"type": "integer", "minimum": 1, "maximum": 480, "default": 30}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}}),
            json!({"name": "open_url", "title": "Open a URL on the Mac",
                "description": "Open an http(s) URL in the user's browser on their Mac. Needs the user's approval.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["url"], "properties": {
                    "url": {"type": "string", "maxLength": 2000, "description": "http:// or https:// only."}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true}}),
            json!({"name": "open_app", "title": "Open an app on the Mac",
                "description": "Open (or bring to the front) an installed Mac app by name, e.g. 'Slack', 'VS Code'. Needs the user's approval.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["name"], "properties": {
                    "name": {"type": "string", "maxLength": 60, "description": "The app's name."}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
            json!({"name": "quick_command", "title": "Run a quick command",
                "description": "Run one of the user's quick commands (the phrases they set up for the stick, e.g. 'PR 1234', 'open slack'). Needs the user's approval. Returns the command's result, or 'no quick command matches'.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["phrase"], "properties": {
                    "phrase": {"type": "string", "maxLength": 120, "description": "The phrase, as the user would say it."}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true}}),
            json!({"name": "stick_status", "title": "Stick status",
                "description": "The stick's state: connected, battery, on USB, what its screen shows, when a button was last pressed, and a hint whether the user is at their desk. Read-only.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
                "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
            json!({"name":"stick_open", "title":"Open a stick app",
                "description":"Open a built-in app on the selected stick screen. Use air for Air mouse, remote for the IR remote, and quick for Quick settings. Opens the screen only; controls stay with the user.",
                "inputSchema":{"type":"object", "additionalProperties":false, "required":["app"], "properties":{
                    "app":{"type":"string", "enum":stick_link::proto::LAUNCHER_TILES.map(|tile| tile.0)}}},
                "annotations":{"readOnlyHint":false, "destructiveHint":false, "openWorldHint":false}}),
            json!({"name": "speak", "title": "Speak on the stick",
                "description": "Say a short sentence out loud (the stick's speaker or the Mac's, as the user set it). Use sparingly — only when a spoken word is worth it. Silent in quiet hours. At most one per second.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["text"], "properties": {
                    "text": text(300, "What to say, one or two short sentences.")}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}}),
            json!({"name": "ir_list", "title": "List the IR remotes",
                "description": "The infrared remotes the stick can play (TV, AC, soundbar...) and their buttons, as {device: [button, ...]}: buttons learned on the stick plus built-in TV code sets. Read-only. Call it before ir_send to pick the button whose name fits the request (e.g. 'set the AC to 24' -> device 'ac', button 'cool 24').",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
                "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
            json!({"name": "ir_send", "title": "Press a remote button",
                "description": "Send an infrared remote button from the stick (it must point roughly at the device), e.g. device='tv', button='power'. Names as ir_list() gives them. repeat: extra presses (volume steps). Returns 'tv: power sent' or why not.",
                "inputSchema": {"type": "object", "additionalProperties": false, "required": ["device", "button"],
                    "properties": {
                        "device": {"type": "string", "maxLength": 32, "description": "The remote, e.g. 'tv'."},
                        "button": {"type": "string", "maxLength": 32, "description": "The button, e.g. 'volume up'."},
                        "repeat": {"type": "integer", "minimum": 0, "maximum": 10, "default": 0}}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true}}),
            json!({"name": "calendar_next", "title": "Next meeting",
                "description": "The user's next meeting from their Mac's Calendar (the Calendar connection in the dashboard must be on): what is on now and what starts next today, with times. Read-only. Works without the stick.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
                "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
            json!({"name": "calendar_today", "title": "The day's meetings",
                "description": "The user's meetings for today or tomorrow from their Mac's Calendar (the Calendar connection must be on): one line each with the times, title and where (a meeting service or the location), at most 12 lines. Read-only. Works without the stick.",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
                    "day": {"type": "string", "enum": ["today", "tomorrow"], "default": "today"}}},
                "annotations": {"readOnlyHint": true, "openWorldHint": false}}),
            json!({"name": "calendar_join", "title": "Join the meeting",
                "description": "Open the video-call link (Google Meet, Zoom, Microsoft Teams or Webex) of the meeting that is on now, else of the next one today that has a link, in the user's browser or app. Needs the user's approval. Returns what it opened, or 'No meeting link found.'",
                "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}},
                "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": true}}),
        ];
        tools.extend(crate::assistant::schemas());
        tools.extend(crate::memory::tool_defs());
        for tool in &mut tools { tool["inputSchema"]["properties"]["device_id"] = text(128,"Optional configured device ID; omitted uses the saved default."); }
        tools
    })
}

pub fn tool(name: &str) -> Option<&'static Value> {
    tools().iter().find(|t| t["name"] == name)
}

/// The same tools as OpenAI-style function definitions (the OpenRouter brain).
pub fn openai_tools() -> Vec<Value> {
    openai_tools_for(Profile::Default)
}

pub fn openai_tools_for(profile: Profile) -> Vec<Value> {
    tools()
        .iter()
        .filter(|t| profile.allows(t["name"].as_str().unwrap()))
        .map(|t| {
            json!({"type": "function", "function": {"name": t["name"], "description": t["description"],
                                                          "parameters": t["inputSchema"]}})
        })
        .collect()
}

/// `k='v', n=3` for logs and the activity feed (values cut to `n`).
pub fn summarize(args: &Value, n: usize) -> String {
    let Some(o) = args.as_object() else { return String::new() };
    o.iter()
        .map(|(k, v)| {
            let s = match v {
                Value::String(s) => format!("'{s}'"),
                v => v.to_string(),
            };
            let cut: String = s.chars().take(n).collect();
            format!("{k}={}", if cut.len() < s.len() { format!("{cut}…") } else { s })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A small JSON Schema check for our own schemas (mcp_server.py `check_args`): too-long strings are
/// cut, not refused; defaults are filled in. `Err` is the tool error's text.
pub fn check_args(schema: &Value, args: &Value) -> Result<Map<String, Value>, String> {
    let empty = Map::new();
    let args = match args {
        Value::Null => &empty,
        Value::Object(o) => o,
        _ => return Err("arguments must be an object".into()),
    };
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    let mut extra: Vec<&String> = args.keys().filter(|k| !props.contains_key(*k)).collect();
    if !extra.is_empty() {
        extra.sort();
        let names: Vec<&str> = props.keys().map(String::as_str).collect();
        return Err(format!(
            "unknown argument(s): {} (expected: {})",
            extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            if names.is_empty() { "none".to_string() } else { names.join(", ") }
        ));
    }
    for r in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if args.get(r).is_none_or(Value::is_null) {
            return Err(format!("missing argument: {r}"));
        }
    }
    let mut out = Map::new();
    for (name, p) in &props {
        let v = match args.get(name) {
            None | Some(Value::Null) => {
                if let Some(d) = p.get("default") {
                    out.insert(name.clone(), d.clone());
                }
                continue;
            }
            Some(v) => v,
        };
        let v = match p["type"].as_str() {
            Some("string") => {
                let s = v.as_str().ok_or_else(|| format!("{name} must be a string"))?;
                match p["maxLength"].as_u64() {
                    Some(n) => json!(s.chars().take(n as usize).collect::<String>()),
                    None => json!(s),
                }
            }
            Some("integer") => {
                let n = match v {
                    Value::Number(n) if n.is_i64() => n.as_i64(),
                    Value::Number(n) => n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64),
                    _ => None,
                }
                .ok_or_else(|| format!("{name} must be an integer"))?;
                let (lo, hi) = (p["minimum"].as_i64(), p["maximum"].as_i64());
                if lo.is_some_and(|lo| n < lo) || hi.is_some_and(|hi| n > hi) {
                    let f = |x: Option<i64>, d: &str| x.map(|x| x.to_string()).unwrap_or_else(|| d.into());
                    return Err(format!("{name} must be between {} and {}", f(lo, "-inf"), f(hi, "inf")));
                }
                json!(n)
            }
            Some("boolean") => {
                if !v.is_boolean() {
                    return Err(format!("{name} must be true or false"));
                }
                v.clone()
            }
            Some("array") => {
                let a = v
                    .as_array()
                    .filter(|a| a.iter().all(Value::is_string))
                    .ok_or_else(|| format!("{name} must be a list of strings"))?;
                let (min, max) = (p["minItems"].as_u64().unwrap_or(0) as usize, p["maxItems"].as_u64());
                if a.len() < min || max.is_some_and(|m| a.len() > m as usize) {
                    return Err(format!(
                        "{name} takes {min}-{} items",
                        max.map(|m| m.to_string()).unwrap_or_else(|| "None".into())
                    ));
                }
                let cap = p["items"]["maxLength"].as_u64();
                json!(
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| match cap {
                            Some(c) => s.chars().take(c as usize).collect::<String>(),
                            None => s.to_string(),
                        })
                        .collect::<Vec<_>>()
                )
            }
            _ => v.clone(),
        };
        if let Some(e) = p["enum"].as_array()
            && !e.contains(&v)
        {
            let opts: Vec<&str> = e.iter().filter_map(Value::as_str).collect();
            return Err(format!("{name} must be one of: {}", opts.join(", ")));
        }
        out.insert(name.clone(), v);
    }
    Ok(out)
}

/// At least `gap` between, at most `per_min` a minute (times in seconds, any origin).
#[derive(Debug)]
pub struct RateLimit {
    pub gap: f64,
    pub per_min: usize,
    times: Vec<f64>,
}

impl RateLimit {
    pub fn new(gap: f64, per_min: usize) -> Self {
        Self { gap, per_min, times: Vec::new() }
    }

    /// "" if allowed now (and counts it), else why not.
    pub fn take(&mut self, now: f64) -> String {
        self.times.retain(|t| now - t < 60.0);
        if let Some(last) = self.times.last()
            && now - last < self.gap
        {
            return format!("rate limited: wait {:.1} s (at most one alert a second)", self.gap - (now - last));
        }
        if self.times.len() >= self.per_min {
            return format!("rate limited: {} alerts in the last minute — wait a bit", self.per_min);
        }
        self.times.push(now);
        String::new()
    }
}

/// "Tests passed: 120 of 120, 3 skipped" -> a title that fits the stick (40) and the rest.
pub fn split_title(text: &str, width: usize) -> (String, String) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return (text, String::new());
    }
    let head: String = chars[..width].iter().collect();
    let cut = head.rfind(' ').map(|i| head[..i].chars().count()).filter(|&c| c > width / 2).unwrap_or(width);
    let title: String = chars[..cut].iter().collect();
    let rest: String = chars[cut..].iter().collect();
    (title.trim_end_matches([' ', ',', ';', ':', '-']).to_string(), rest.trim().to_string())
}

/// Who's calling: the voice session sends `X-Stick-Client: voice`; terminal installs send
/// `X-Stick-Cwd: ${PWD}` (expanded by Claude Code).
pub fn caller(headers: &HeaderMap) -> String {
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    if h("x-stick-client") == "voice" {
        return "Agent".into();
    }
    let cwd = h("x-stick-cwd");
    if !cwd.is_empty() && !cwd.contains("${") {
        let cwd = percent_decode(cwd);
        if let Some(name) = cwd.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty()) {
            return stick_text(name).chars().take(24).collect();
        }
    }
    "Claude Code".into()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The tools' shared state (in [`AppState`]).
pub struct McpState {
    pub(crate) voice_token: String,
    /// the local assistant's credential (Goose); always the assistant profile
    pub(crate) local_token: String,
    pub(crate) session: Arc<tool_policy::Session>,
    pub alerts: Mutex<RateLimit>,
    pub calls: Mutex<u64>,
    pub last_call: Mutex<Value>,
    /// the last home-card push, and a later one already planned
    card_at: Mutex<f64>,
    card_later: std::sync::atomic::AtomicBool,
    /// Every tool call while `Some` (the agent test runner, `evals.rs`): in memory only, never on
    /// by default, never logged or saved.
    pub trace: Mutex<Option<Vec<Value>>>,
}

impl Default for McpState {
    fn default() -> Self {
        Self {
            voice_token: crate::config::new_token(),
            local_token: crate::config::new_token(),
            session: Arc::new(tool_policy::Session::default()),
            alerts: Mutex::new(RateLimit::new(ALERT_GAP.as_secs_f64(), ALERT_PER_MIN)),
            calls: Mutex::new(0),
            last_call: Mutex::new(Value::Null),
            card_at: Mutex::new(f64::MIN),
            card_later: std::sync::atomic::AtomicBool::new(false),
            trace: Mutex::new(None),
        }
    }
}

impl McpState {
    /// The brain a bearer credential belongs to: Claude Code (voice) or the local assistant.
    pub(crate) fn brain_caller(&self, bearer: &[u8]) -> Option<Caller> {
        if crate::api::same(bearer, self.voice_token.as_bytes()) {
            Some(Caller::Claude)
        } else if crate::api::same(bearer, self.local_token.as_bytes()) {
            Some(Caller::Local)
        } else {
            None
        }
    }
}

const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);

/// Transport ownership is Mac-wide; changing the destination does not change a client session.
/// Voice credentials remain scoped to their device, even though the store is shared.
#[derive(Clone, PartialEq, Eq)]
struct HttpPrincipal {
    caller: Caller,
    device: Option<String>,
}
impl HttpPrincipal {
    fn new(st: &AppState, headers: &HeaderMap) -> Self {
        let bearer = headers
            .get("authorization")
            .map(|v| v.as_bytes())
            .unwrap_or_default()
            .strip_prefix(b"Bearer ")
            .unwrap_or_default();
        if let Some(caller) = st.mcp.brain_caller(bearer) {
            Self { caller, device: Some(st.device_id.clone()) }
        } else {
            Self { caller: Caller::Mcp, device: None }
        }
    }
}

#[derive(Default)]
pub(crate) struct HttpState {
    sessions: Mutex<HashMap<String, (HttpPrincipal, Instant)>>,
    /// (server-issued MCP session, typed JSON request id) -> call; never a display header.
    inflight: Mutex<HashMap<(String, String), tokio::task::AbortHandle>>,
}

impl HttpState {
    fn session(&self, headers: &HeaderMap, principal: HttpPrincipal, initialize: bool) -> Result<String, RpcError> {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, (_, touched)| touched.elapsed() < SESSION_IDLE);
        if let Some(id) = headers.get("mcp-session-id").and_then(|id| id.to_str().ok())
            && let Some((_, touched)) = sessions.get_mut(id).filter(|(owner, _)| *owner == principal)
        {
            *touched = Instant::now();
            return Ok(id.to_string());
        }
        let id = crate::config::new_token();
        if initialize {
            if sessions.len() >= 256 {
                return Err(RpcError::new(INTERNAL, "Too many MCP sessions").status(StatusCode::SERVICE_UNAVAILABLE));
            }
            sessions.insert(id.clone(), (principal, Instant::now()));
        }
        // Unknown/expired/foreign sessions degrade to stateless requests, including after a
        // restart. Never adopt a client-supplied ID: each such request has an independent owner.
        // Dropping its HTTP/SSE response still cancels that request.
        Ok(id)
    }
}

/// End a client's transport session, including its pending calls. Authentication is in api::guard.
pub async fn delete(st: Arc<AppState>, headers: HeaderMap) -> Response {
    if !ok_origin(&headers, st.port) {
        return rpc_error(None, RpcError::new(INVALID_REQUEST, "bad origin").status(StatusCode::FORBIDDEN));
    }
    let Some(id) = headers.get("mcp-session-id").and_then(|id| id.to_str().ok()) else {
        return rpc_error(
            None,
            RpcError::new(INVALID_REQUEST, "Mcp-Session-Id required").status(StatusCode::BAD_REQUEST),
        );
    };
    let principal = HttpPrincipal::new(&st, &headers);
    let mut sessions = st.mcp_http.sessions.lock().unwrap();
    if sessions.get(id).is_some_and(|(owner, _)| *owner == principal) {
        sessions.remove(id);
        st.mcp_http.inflight.lock().unwrap().retain(|(owner, _), handle| {
            if owner == id {
                handle.abort();
                false
            } else {
                true
            }
        });
    }
    StatusCode::NO_CONTENT.into_response()
}

fn mono() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// A tool's outcome: `(text, is_error, structured)`.
pub type Outcome = (String, bool, Option<Value>);

/// The only tool execution entry point. Identity comes from server-selected credentials, not headers.
/// Every caller, including internal calls, is subject to profile and approval enforcement.
pub async fn call(st: &Arc<AppState>, name: &str, args: &Value, ctx: &Context) -> Outcome {
    let out = call_checked(st, name, args, ctx).await;
    if let Some(trace) = st.mcp.trace.lock().unwrap().as_mut() {
        trace.push(json!({"tool": name, "args": args, "error": out.1, "text": crate::talk::cut(&out.0, 4000),
                          "structured": out.2.clone().unwrap_or(Value::Null)}));
    }
    out
}

async fn call_checked(st: &Arc<AppState>, name: &str, args: &Value, ctx: &Context) -> Outcome {
    let _call = ctx.guard();
    let who = &ctx.who;
    if !ctx.active() || !tool_policy::allowed(st, ctx.caller, name) {
        return ("Tool is not allowed by this caller's profile or turn".into(), true, None);
    }
    let origin = st.clone();
    if ctx.caller.brain() && args.get("device_id").and_then(Value::as_str).is_some_and(|id| id != st.device_id) {
        return ("The voice credential belongs to a different device".into(), true, None);
    }
    if args.get("device_id").is_some_and(|id| !id.is_string()) {
        return ("device_id must be a string".into(), true, None);
    }
    let explicit_target = args.get("device_id").is_some() || crate::events::device_targeted();
    let selected;
    let st = if let Some(id) = args.get("device_id").and_then(Value::as_str) {
        selected = match st.devices.resolve(id) {
            Some(device) => device,
            None => return ("Unknown device".into(), true, None),
        };
        &selected
    } else {
        st
    };
    if !tool_policy::allowed(st, ctx.caller, name) {
        return ("Tool is not allowed by the destination profile".into(), true, None);
    }
    let mut args = args.clone();
    if let Some(obj) = args.as_object_mut() {
        obj.remove("device_id");
    }
    let args = &args;
    // Keep file paths, queries, and results out of the activity feed and persistent logs,
    // including on invalid arguments or a concurrent profile change.
    // memory: the text stays out of the activity feed and logs; saving and forgetting ask on the stick
    if crate::memory::TOOLS.contains(&name) {
        let parsed = match check_args(&tool(name).unwrap()["inputSchema"], args) {
            Ok(a) => a,
            Err(e) => return (e, true, None),
        };
        return match crate::memory::run(st, name, &parsed, who).await {
            Ok((text, structured)) => (text, false, structured),
            Err(e) => (e, true, None),
        };
    }
    if crate::assistant::TOOLS.contains(&name) {
        let parsed = match check_args(&tool(name).unwrap()["inputSchema"], args) {
            Ok(a) => a,
            Err(e) => return (e, true, None),
        };
        return match tokio::time::timeout(Duration::from_secs(10), crate::assistant::run(st, name, &parsed)).await {
            Ok(Ok((text, structured)))
                if ctx.active()
                    && tool_policy::allowed(st, ctx.caller, name)
                    && tool_policy::allowed(&origin, ctx.caller, name) =>
            {
                (text, false, structured)
            }
            Ok(Err(e)) => (e, true, None),
            _ => ("not readable".into(), true, None),
        };
    }
    let started = Instant::now();
    let out = match tool(name) {
        None => Err(format!("unknown tool: {name}")),
        Some(t) => match check_args(&t["inputSchema"], args) {
            Err(e) => Err(e),
            Ok(_) if name != "stick_status" && !CALENDAR_TOOLS.contains(&name) && !st.link.connected() => {
                if MAC_TOOLS.contains(&name) && crate::talk::mac_agent_owner(st, ctx).is_some() {
                    Err("Stick approval is required. Connect your stick and try again.".into())
                } else {
                    Err(NOT_CONNECTED.to_string())
                }
            }
            Ok(a) if MAC_TOOLS.contains(&name) => run_mac(&origin, st, name, &a, ctx).await,
            Ok(a) => {
                if explicit_target {
                    crate::events::for_device(run_tool(st, name, &a, who)).await
                } else {
                    run_tool(st, name, &a, who).await
                }
            }
        },
    };
    let (text, err, structured) = match out {
        Ok((t, s)) => (t, false, s),
        Err(e) => (e, true, None),
    };
    let ms = started.elapsed().as_millis() as u64;
    *st.mcp.calls.lock().unwrap() += 1;
    *st.mcp.last_call.lock().unwrap() = json!({"t": crate::hub::now(), "tool": name, "from": who});
    // what the Calendar tools answer is the person's day: the log and the activity feed keep that it
    // was asked, not the meetings
    let shown: String = if CALENDAR_TOOLS.contains(&name) || MAC_TOOLS.contains(&name) {
        "(private tool result)".into()
    } else {
        text.clone()
    };
    let short: String = shown.chars().take(80).collect();
    let logged_args = if MAC_TOOLS.contains(&name) { "(private action)".into() } else { summarize(args, 60) };
    log::info!("{who}: {name}({}) -> {}{short} ({ms} ms)", logged_args, if err { "error: " } else { "" });
    st.hub.emit(
        "mcp",
        json!({"tool": name, "origin": who, "args": logged_args,
               "result": shown.chars().take(200).collect::<String>(), "ok": !err, "ms": ms}),
    );
    (text, err, structured)
}

async fn run_mac(
    origin: &Arc<AppState>,
    st: &Arc<AppState>,
    name: &str,
    args: &Map<String, Value>,
    ctx: &Context,
) -> ToolResult {
    let prepared = Prepared::resolve(st, name, args).await?;
    if let Some(reply) = prepared.informational_reply() {
        return Ok((reply.into(), None));
    }
    let mut permit = crate::approvals::approve_tool(st, ctx, name, &prepared, crate::approvals::WAIT).await?;
    let (st, origin, ctx, name) = (st.clone(), origin.clone(), ctx.clone(), name.to_string());
    tokio::task::spawn_blocking(move || {
        if !tool_policy::allowed(&origin, ctx.caller, &name) || !tool_policy::allowed(&st, ctx.caller, &name) {
            return Err("The tool profile changed before execution".into());
        }
        let runner = st.runner();
        permit.consume(&st, &ctx, &name, &prepared.arguments)?;
        Ok((prepared.run(&runner), None))
    })
    .await
    .map_err(|_| "The tool could not run".to_string())?
}

type ToolResult = Result<(String, Option<Value>), String>;

async fn run_tool(st: &Arc<AppState>, name: &str, a: &Map<String, Value>, who: &str) -> ToolResult {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match name {
        "notify" => {
            let level = a.get("level").and_then(Value::as_str).unwrap_or("info");
            let sound = a.get("sound").and_then(Value::as_bool).unwrap_or(level != "info");
            let lvl = match level {
                "celebrate" => "celebrate",
                "heads_up" => "headsup",
                _ => "nice",
            };
            let t = s("text");
            let t = if t.trim().is_empty() { "Ping".to_string() } else { t.trim().to_string() };
            event(st, lvl, &t, who, sound).await.map(|r| (r, None))
        }
        "celebrate" => {
            let t = s("text");
            let t = if t.trim().is_empty() { "Done!".to_string() } else { t.trim().to_string() };
            event(st, "celebrate", &t, who, true).await.map(|r| (r, None))
        }
        "ask" => {
            let question = s("question").split_whitespace().collect::<Vec<_>>().join(" ");
            if question.is_empty() {
                return Err("the question is empty".into());
            }
            let options: Vec<String> = match a.get("options").and_then(Value::as_array) {
                Some(o) => o
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|o| o.split_whitespace().collect::<Vec<_>>().join(" "))
                    .collect(),
                None => vec!["Yes".into(), "No".into()],
            };
            if options.iter().any(String::is_empty) {
                return Err("options can't be empty".into());
            }
            if options.len() == 2 && options[0].to_lowercase() == options[1].to_lowercase() {
                return Err("the two options must differ".into());
            }
            let secs = a.get("timeout_s").and_then(Value::as_u64).unwrap_or(60);
            let answer = crate::approvals::ask_user(st, &question, &options, Duration::from_secs(secs), who).await;
            if answer == NOT_CONNECTED {
                return Err(answer);
            }
            Ok((answer.clone(), Some(json!({"answer": answer}))))
        }
        "progress" => {
            let (done, total) = (a.get("done").and_then(Value::as_u64), a.get("total").and_then(Value::as_u64));
            if let (Some(d), Some(t)) = (done, total)
                && d > t
            {
                return Err("done can't be more than total".into());
            }
            let head = match (done, total) {
                (Some(d), Some(t)) => format!("{who}: {d}/{t} ({}%)", d * 100 / t),
                (Some(d), None) => format!("{who}: {d} done"),
                _ => format!("{who}: working"),
            };
            let finished = matches!((done, total), (Some(d), Some(t)) if d >= t);
            let secs = if finished { PROGRESS_DONE_S } else { PROGRESS_S };
            card(st, "progress", &head, stick_text(&s("text")).trim(), secs).await;
            Ok(("shown on the home screen".into(), None))
        }
        "pin_home" => {
            let text = stick_text(&s("text")).trim().to_string();
            if text.is_empty() {
                let had = crate::home::clear(st, "pin");
                crate::home::push_home(st).await;
                return Ok((if had { "pin removed" } else { "nothing was pinned" }.into(), None));
            }
            let mins = a.get("minutes").and_then(Value::as_u64).unwrap_or(30);
            card(st, "pin", &format!("Pinned · {who}"), &text, mins as f64 * 60.0).await;
            Ok((format!("pinned for {mins} min"), None))
        }
        "speak" => {
            let text = s("text").split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return Err("nothing to say".into());
            }
            let cfg = st.cfg.lock().unwrap().clone();
            if crate::events::quiet_now(&cfg) {
                return Ok(("quiet hours: not spoken".into(), None));
            }
            let why = st.mcp.alerts.lock().unwrap().take(mono());
            if !why.is_empty() {
                return Err(why);
            }
            let out = crate::speak::output(st);
            crate::speak::say(st, &text, true).await;
            Ok((format!("speaking on the {out}"), None))
        }
        "stick_status" => Ok(stick_status(st).await),
        "stick_open" => stick_open(st, a["app"].as_str().unwrap()).await,
        "ir_list" => {
            let devices = crate::ir::listing(st).await?;
            if devices.is_empty() {
                return Ok((
                    "no remotes yet: learn one on the stick (menu: Remote) or in the dashboard".into(),
                    Some(json!({"devices": {}})),
                ));
            }
            let text = devices
                .iter()
                .map(|(d, b)| format!("{d}: {}", if b.is_empty() { "(no buttons)".to_string() } else { b.join(", ") }))
                .collect::<Vec<_>>()
                .join("; ");
            let map: Map<String, Value> = devices.into_iter().map(|(d, b)| (d, json!(b))).collect();
            Ok((text, Some(json!({"devices": map}))))
        }
        "ir_send" => {
            let repeat = a.get("repeat").and_then(Value::as_i64).unwrap_or(0);
            crate::ir::send(st, &s("device"), &s("button"), repeat).await.map(|t| (t, None))
        }
        "calendar_next" => crate::connections::calendar::answer_next(st).map(|t| (t, None)),
        "calendar_today" => {
            let tomorrow = a.get("day").and_then(Value::as_str) == Some("tomorrow");
            crate::connections::calendar::day_lines(st, tomorrow).map(|t| (t, None))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

/// notify / celebrate: an event on the stick (events.py `notify`, kind `claude_tool`).
async fn event(st: &Arc<AppState>, level: &str, text: &str, who: &str, sound: bool) -> Result<String, String> {
    let cfg = st.cfg.lock().unwrap().clone();
    if cfg.get("event_rules").and_then(|r| r.get("claude_tool")).and_then(Value::as_str) == Some("off") {
        return Err("the user turned notifications from Claude sessions off (dashboard → Events)".into());
    }
    let why = st.mcp.alerts.lock().unwrap().take(mono());
    if !why.is_empty() {
        return Err(why);
    }
    let (title, rest) = split_title(&stick_text(text), 40);
    let sub = if rest.is_empty() { format!("from {who}") } else { rest };
    let ev =
        crate::events::notify(st, "claude_tool", &title, &sub, Some("claude"), Some(level), (!sound).then_some("off"))
            .await
            .ok_or_else(|| NOT_CONNECTED.to_string())?;
    let quiet = ev["sound"] == "off" && sound;
    Ok(format!("shown{}", if quiet { " (quiet hours: no sound)" } else { "" }))
}

/// progress / pin_home: the home card's slot, pushed to the stick at most every 0.5 s (the newest
/// line a little later, coalesced; the rest rides on the next hello).
async fn card(st: &Arc<AppState>, slot: &str, a: &str, b: &str, secs: f64) {
    crate::home::put(st, slot, a, b, secs);
    let now = mono();
    let push_now = {
        let mut at = st.mcp.card_at.lock().unwrap();
        if now - *at >= CARD_PUSH_GAP.as_secs_f64() {
            *at = now;
            true
        } else {
            false
        }
    };
    if push_now {
        crate::home::push_home(st).await;
    } else if !st.mcp.card_later.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let st = st.clone();
        tokio::spawn(async move {
            tokio::time::sleep(CARD_PUSH_GAP).await;
            st.mcp.card_later.store(false, std::sync::atomic::Ordering::Relaxed);
            *st.mcp.card_at.lock().unwrap() = mono();
            crate::home::push_home(&st).await;
        });
    }
}

/// The stick's status (core.py `stick_report`): `{"cmd":"status"}` -> `{"ack":"status","data"}`.
pub async fn stick_report(st: &Arc<AppState>, wait: Duration) -> Option<Value> {
    let mut rx = st.link.messages();
    if !st.link.send(&json!({"cmd": "status"})).await {
        return None;
    }
    tokio::time::timeout(wait, async {
        loop {
            match rx.recv().await {
                Ok(m) if m.get("ack").and_then(Value::as_str) == Some("status") => {
                    return m.get("data").cloned().unwrap_or(json!({}));
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return json!({}),
            }
        }
    })
    .await
    .ok()
}

fn ago(s: u64) -> String {
    if s < 90 {
        format!("{s} s")
    } else if s < 5400 {
        format!("{} min", s / 60)
    } else {
        format!("{} h", s / 3600)
    }
}

tokio::task_local! {
    static NAVIGATION_TURN: Context;
}

/// Retain the voice owner across HTTP and native brain calls. Every tool still executes via the broker.
pub(crate) async fn call_from_client(st: &Arc<AppState>, name: &str, args: &Value, ctx: &Context) -> Outcome {
    let dispatch = call(st, name, args, ctx);
    if name != "stick_open" || !(ctx.caller.brain() || ctx.caller == Caller::OpenRouter) {
        return dispatch.await;
    }
    if args.get("device_id").and_then(Value::as_str).is_some_and(|id| id != st.device_id) {
        return ("This voice turn belongs to a different device".into(), true, None);
    }
    let Some(generation) = crate::talk::voice_tool_generation(st, ctx) else {
        return ("The voice turn has ended".into(), true, None);
    };
    NAVIGATION_TURN.scope(ctx.clone(), st.link.with_generation(generation, dispatch)).await
}

/// Pin the capability query and navigation to the same live BLE peer, including voice turns
/// whose originating connection has already gone away. Never retry navigation over USB.
async fn stick_open(st: &AppState, app: &str) -> ToolResult {
    let link = &st.link;
    let generation = link.bound_generation();
    let selected = || {
        let turn_active = NAVIGATION_TURN
            .try_with(|ctx| crate::talk::voice_tool_generation(st, ctx) == Some(generation))
            .unwrap_or(true);
        turn_active
            && link.connected_peer().is_some_and(|(live, address)| {
                live == generation
                    && !link.paused()
                    && link.target().is_some_and(|target| target.address.eq_ignore_ascii_case(&address))
            })
    };
    link.with_generation(generation, async {
        if !selected() {
            return Err(NOT_CONNECTED.into());
        }
        let state = link.request("@state").await.ok_or("The stick didn't answer")?;
        if state["ok"] != true || state["stickOpen"] != 1 {
            return Err("This stick firmware does not support opening apps".into());
        }
        if !selected() {
            return Err(NOT_CONNECTED.into());
        }
        if state["launcher"].as_str().is_some_and(|layout| !stick_link::proto::launcher_shows(layout, app)) {
            return Err("Tile is hidden".into());
        }
        let limit = st.mcp.alerts.lock().unwrap().take(mono());
        if !limit.is_empty() {
            return Err(limit);
        }
        let line = stick_link::proto::proto_line("stick-open", &[("app", app)]);
        let reply = link.request(&line).await.ok_or("The stick didn't confirm navigation")?;
        if reply["ok"] == true && reply["app"] == app {
            Ok((format!("Opened {app} on the stick"), Some(json!({"app":app}))))
        } else if reply["error"] == "Select this Mac on the stick first" {
            Err("Select this Mac on the stick first".into())
        } else if reply["error"] == "Stick app is hidden" {
            Err("Tile is hidden".into())
        } else if reply["error"] == "Stick is busy" {
            Err("The stick is busy; finish the current interaction first".into())
        } else {
            Err("The stick didn't confirm navigation".into())
        }
    })
    .await
}

async fn stick_status(st: &Arc<AppState>) -> (String, Option<Value>) {
    let connected = st.link.connected();
    let mut info = json!({"connected": connected});
    let usb = st.wmic.stick_usb().unwrap_or(false);
    if connected {
        let rep = stick_report(st, Duration::from_secs(2)).await.unwrap_or(json!({}));
        info["battery_pct"] = rep["bat"]["pct"].clone();
        info["usb_power"] = rep["bat"]["usb"].clone();
        info["plugged_into_computer"] = json!(st.wmic.stick_usb());
        info["uptime_s"] = rep["sys"]["up"].clone();
    }
    let ago_s = st.last_input().map(|t| (crate::hub::now() - t).max(0.0) as u64);
    info["last_button_press_s_ago"] = json!(ago_s);
    let state = st.agent_state();
    let screen = if st.approvals.pending_for(&st.device_id) {
        "an approval prompt".to_string()
    } else if st.approvals.asking_for(&st.device_id) {
        "a question".to_string()
    } else if matches!(state.as_str(), "listening" | "transcribing" | "thinking" | "working") {
        format!("the agent ({state})")
    } else {
        "the home screen (or asleep)".to_string()
    };
    info["screen"] = if connected { json!(screen) } else { Value::Null };
    let desk = if !connected {
        "unknown (the stick isn't connected — it may be off, asleep or out of range)"
    } else if usb || ago_s.is_some_and(|a| a < 300) {
        "likely"
    } else if ago_s.is_none_or(|a| a > 1800) {
        "maybe not (no button pressed for a while)"
    } else {
        "unknown"
    };
    info["at_desk"] = json!(desk);
    if !connected {
        return ("stick not connected (it may be off, asleep or out of range)".into(), Some(info));
    }
    let mut parts = vec!["connected".to_string()];
    if let Some(p) = info["battery_pct"].as_u64() {
        let power = if info["usb_power"] == true { " (charging / on USB power)" } else { "" };
        parts.push(format!("battery {p}%{power}"));
    }
    if usb {
        parts.push("plugged into a computer".into());
    }
    parts.push(format!("screen: {screen}"));
    parts.push(format!(
        "last button press: {}",
        ago_s.map(|a| format!("{} ago", ago(a))).unwrap_or_else(|| "not since the agent started".into())
    ));
    parts.push(format!("at the desk: {desk}"));
    (parts.join(" · "), Some(info))
}

// --- the JSON-RPC endpoint ------------------------------------------------------------------------

struct RpcError {
    code: i64,
    message: String,
    status: StatusCode,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), status: StatusCode::OK, data: None }
    }
    fn status(mut self, s: StatusCode) -> Self {
        self.status = s;
        self
    }
    fn data(mut self, d: Value) -> Self {
        self.data = Some(d);
        self
    }
}

fn rpc_error(id: Option<&Value>, e: RpcError) -> Response {
    let mut err = json!({"code": e.code, "message": e.message});
    if let Some(d) = e.data {
        err["data"] = d;
    }
    let mut body = json!({"jsonrpc": "2.0", "error": err});
    if let Some(id) = id {
        body["id"] = id.clone();
    }
    (e.status, axum::Json(body)).into_response()
}

fn server_info() -> Value {
    json!({"name": SERVER_NAME, "title": "stick (M5StickS3 pager)", "version": SERVER_VERSION})
}

fn supported() -> Vec<&'static str> {
    MODERN.iter().chain(LEGACY).copied().collect()
}

fn decode_header(v: &str) -> Option<String> {
    if let Some(b) = v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        return base64::engine::general_purpose::STANDARD.decode(b).ok().and_then(|b| String::from_utf8(b).ok());
    }
    Some(v.to_string())
}

/// True for a modern (2026-07-28) request, false for a legacy one.
fn era(headers: &HeaderMap, method: &str, params: &Map<String, Value>) -> Result<bool, RpcError> {
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let version = params.get("_meta").and_then(|m| m.get(format!("{META}protocolVersion"))).and_then(Value::as_str);
    let header = h("mcp-protocol-version");
    let unsupported = |req: &str| {
        RpcError::new(UNSUPPORTED_VERSION, "Unsupported protocol version")
            .status(StatusCode::BAD_REQUEST)
            .data(json!({"supported": supported(), "requested": req}))
    };
    let Some(version) = version else {
        if let Some(hd) = &header {
            if MODERN.contains(&hd.as_str()) {
                return Err(RpcError::new(
                    HEADER_MISMATCH,
                    format!("MCP-Protocol-Version {hd} but no _meta protocol version"),
                )
                .status(StatusCode::BAD_REQUEST));
            }
            if !LEGACY.contains(&hd.as_str()) {
                return Err(unsupported(hd));
            }
        }
        return Ok(false);
    };
    if !MODERN.contains(&version) {
        return Err(unsupported(version));
    }
    let mismatch = |m: String| RpcError::new(HEADER_MISMATCH, m).status(StatusCode::BAD_REQUEST);
    if header.as_deref() != Some(version) {
        return Err(mismatch(format!("Header mismatch: MCP-Protocol-Version {header:?} vs body {version:?}")));
    }
    if h("mcp-method").as_deref() != Some(method) {
        return Err(mismatch(format!("Header mismatch: Mcp-Method {:?} vs body {method:?}", h("mcp-method"))));
    }
    if method == "tools/call" {
        let want = params.get("name").and_then(Value::as_str);
        let got = h("mcp-name").and_then(|v| decode_header(&v));
        if got.as_deref() != want {
            return Err(mismatch(format!("Header mismatch: Mcp-Name {got:?} vs body {want:?}")));
        }
    }
    Ok(true)
}

fn tool_result(text: &str, err: bool, structured: Option<Value>) -> Value {
    let mut out = json!({"content": [{"type": "text", "text": text}], "isError": err});
    if let Some(s) = structured.filter(|_| !err) {
        out["structuredContent"] = s;
    }
    out
}

/// `Origin` (browsers send one) must be the dashboard's own.
pub fn ok_origin(headers: &HeaderMap, port: u16) -> bool {
    match headers.get("origin").and_then(|v| v.to_str().ok()) {
        None => true,
        Some(o) => o == format!("http://localhost:{port}") || o == format!("http://127.0.0.1:{port}"),
    }
}

/// `POST /mcp`.
pub async fn post(st: Arc<AppState>, headers: HeaderMap, body: &[u8]) -> Response {
    if !ok_origin(&headers, st.port) {
        return rpc_error(None, RpcError::new(INVALID_REQUEST, "bad origin").status(StatusCode::FORBIDDEN));
    }
    if !st.cfg.lock().unwrap().get("mcp_server").and_then(Value::as_bool).unwrap_or(true) {
        return rpc_error(
            None,
            RpcError::new(INTERNAL, "the stick tools are turned off in the StickyBot dashboard")
                .status(StatusCode::SERVICE_UNAVAILABLE),
        );
    }
    let bad = |m: &str, code| rpc_error(None, RpcError::new(code, m).status(StatusCode::BAD_REQUEST));
    let Ok(msg) = serde_json::from_slice::<Value>(body) else { return bad("parse error", PARSE_ERROR) };
    if msg.is_array() {
        return bad("batches aren't supported", INVALID_REQUEST);
    }
    let Some(obj) = msg.as_object().filter(|o| o.get("jsonrpc").and_then(Value::as_str) == Some("2.0")) else {
        return bad("not a JSON-RPC 2.0 message", INVALID_REQUEST);
    };
    let id = obj.get("id");
    let Some(method) = obj.get("method") else {
        if obj.contains_key("result") || obj.contains_key("error") {
            return StatusCode::ACCEPTED.into_response(); // a response from a legacy client
        }
        return rpc_error(id, RpcError::new(INVALID_REQUEST, "no method").status(StatusCode::BAD_REQUEST));
    };
    let params = match obj.get("params") {
        None | Some(Value::Null) => Some(Map::new()),
        Some(Value::Object(p)) => Some(p.clone()),
        _ => None,
    };
    let (Some(method), Some(params)) = (method.as_str(), params) else {
        return rpc_error(id, RpcError::new(INVALID_REQUEST, "bad method or params").status(StatusCode::BAD_REQUEST));
    };
    let who = caller(&headers);
    let principal = HttpPrincipal::new(&st, &headers);
    let identity = principal.caller;
    let profile = Profile::configured(&st.cfg.lock().unwrap(), identity);
    let initializing = id.is_some() && matches!(method, "initialize" | "server/discover");
    let owner = match st.mcp_http.session(&headers, principal, initializing) {
        Ok(owner) => owner,
        Err(error) => return rpc_error(id, error),
    };
    let Some(id) = id.cloned() else {
        // a notification
        if method == "notifications/cancelled" {
            let rid = match params.get("requestId") {
                Some(v) => v.to_string(),
                None => String::new(),
            };
            if let Some(h) = st.mcp_http.inflight.lock().unwrap().get(&(owner.clone(), rid)) {
                h.abort();
            }
        }
        return StatusCode::ACCEPTED.into_response();
    };
    let modern = match era(&headers, method, &params) {
        Ok(m) => m,
        Err(e) => return rpc_error(Some(&id), e),
    };
    let reply = move |mut result: Value| {
        if modern {
            let mut m = Map::new();
            m.insert("resultType".into(), json!("complete"));
            if let Value::Object(r) = result {
                m.extend(r);
            }
            result = Value::Object(m);
        }
        json!({"jsonrpc": "2.0", "id": id, "result": result})
    };
    let id_ref = obj.get("id");
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if LEGACY.contains(&asked) { asked } else { LEGACY[0] };
            json!({"protocolVersion": version, "capabilities": {"tools": {"listChanged": false}},
                   "serverInfo": server_info(), "instructions": INSTRUCTIONS})
        }
        "server/discover" => {
            json!({"supportedVersions": supported(), "capabilities": {"tools": {"listChanged": false}},
                                    "_meta": {format!("{META}serverInfo"): server_info()}, "instructions": INSTRUCTIONS})
        }
        "ping" => json!({}),
        "tools/list" => {
            json!({"tools": tools().iter().filter(|t| profile.allows(t["name"].as_str().unwrap())).collect::<Vec<_>>()})
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            if tool(&name).is_none() {
                return rpc_error(id_ref, RpcError::new(INVALID_PARAMS, format!("Unknown tool: {name}")));
            }
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let accept = headers.get("accept").and_then(|v| v.to_str().ok()).unwrap_or("");
            let key = (
                owner.clone(),
                match id_ref {
                    Some(v) => v.to_string(),
                    None => String::new(),
                },
            );
            let ctx = if identity.brain() {
                match Context::brain(&st, identity) {
                    Ok(ctx) => ctx,
                    Err(e) => return axum::Json(reply(tool_result(&e, true, None))).into_response(),
                }
            } else {
                let mut ctx = Context::request(identity, &who);
                ctx.scope.session = owner.clone();
                ctx
            };
            let st2 = st.clone();
            let task = {
                let mut inflight = st.mcp_http.inflight.lock().unwrap();
                if inflight.contains_key(&key) {
                    return rpc_error(id_ref, RpcError::new(INVALID_REQUEST, "Request id is already running"));
                }
                let explicit_target = crate::events::device_targeted();
                let task = tokio::spawn(async move {
                    let _scope = (!identity.brain()).then(|| tool_policy::TurnGuard(ctx.scope.clone()));
                    let dispatch = call_from_client(&st2, &name, &args, &ctx);
                    if explicit_target { crate::events::for_device(dispatch).await } else { dispatch.await }
                });
                inflight.insert(key.clone(), task.abort_handle());
                task
            };
            if accept.contains("text/event-stream") {
                return streamed(st.clone(), task, key, reply).into_response();
            }
            let _guard = AbortOnDrop(task.abort_handle(), st.clone(), key);
            let r = task.await;
            match r {
                Ok((text, err, structured)) => tool_result(&text, err, structured),
                Err(_) => return rpc_error(id_ref, RpcError::new(INTERNAL, "cancelled")),
            }
        }
        _ => {
            let status = if modern { StatusCode::NOT_FOUND } else { StatusCode::OK };
            return rpc_error(
                id_ref,
                RpcError::new(METHOD_NOT_FOUND, format!("Method not found: {method}")).status(status),
            );
        }
    };
    let mut response = axum::Json(reply(result)).into_response();
    if initializing {
        response.headers_mut().insert("mcp-session-id", owner.parse().unwrap());
    }
    response
}

/// Stops the call when the SSE stream goes away (the client closed it).
struct AbortOnDrop(tokio::task::AbortHandle, Arc<AppState>, (String, String));

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
        self.1.mcp_http.inflight.lock().unwrap().remove(&self.2);
    }
}

/// `ask` as an SSE stream: keep-alives while the user decides; the client closing it cancels.
fn streamed(
    st: Arc<AppState>,
    task: tokio::task::JoinHandle<Outcome>,
    key: (String, String),
    reply: impl FnOnce(Value) -> Value + Send + 'static,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let guard = AbortOnDrop(task.abort_handle(), st, key);
    let stream = futures_util::stream::once(async move {
        let _guard = guard;
        let body = match task.await {
            Ok((text, err, structured)) => reply(tool_result(&text, err, structured)),
            Err(_) => json!({"jsonrpc": "2.0", "error": {"code": INTERNAL, "message": "cancelled"}}),
        };
        Ok(Event::default().event("message").data(body.to_string()))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE).text("keep-alive"))
}

// --- Claude Code's config for the voice session, and terminal sessions ----------------------------

/// The `--mcp-config` file for this app's own voice session (holds the token: 0600).
pub fn brain_config(home: &std::path::Path, port: u16, token: &str) -> Option<std::path::PathBuf> {
    brain_config_url(home, "mcp-voice.json", &url(port), token)
}

pub fn brain_config_device(home: &std::path::Path, port: u16, token: &str, id: &str) -> Option<std::path::PathBuf> {
    brain_config_url(home, &format!("mcp-{id}.json"), &format!("http://127.0.0.1:{port}/api/devices/{id}/mcp"), token)
}

fn brain_config_url(home: &std::path::Path, filename: &str, url: &str, token: &str) -> Option<std::path::PathBuf> {
    let path = home.join(filename);
    let cfg = json!({"mcpServers": {SERVER_NAME: {"type": "http", "url": url,
        "headers": {"Authorization": format!("Bearer {token}"), "X-Stick-Client": "voice"}}}});
    let text = serde_json::to_string_pretty(&cfg).ok()?;
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        return Some(path);
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    use std::io::Write;
    o.open(&path).and_then(|mut f| f.write_all(text.as_bytes())).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Some(path)
}

pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// `claude mcp add` for terminal sessions (mcp_setup.py `add_args`): Claude Code writes its own
/// config; `${PWD}` is left for Claude Code to expand.
pub fn add_args(port: u16, token: &str) -> Vec<String> {
    ["mcp", "add", "--transport", "http", "--scope", "user", SERVER_NAME]
        .iter()
        .map(|s| s.to_string())
        .chain([
            url(port),
            "--header".into(),
            format!("Authorization: Bearer {token}"),
            "--header".into(),
            "X-Stick-Cwd: ${PWD}".into(),
        ])
        .collect()
}

pub fn remove_args() -> Vec<String> {
    ["mcp", "remove", "--scope", "user", SERVER_NAME].iter().map(|s| s.to_string()).collect()
}

pub fn get_args() -> Vec<String> {
    ["mcp", "get", SERVER_NAME].iter().map(|s| s.to_string()).collect()
}

/// The command for people to read (the token replaced).
pub fn shown(args: &[String], token: &str) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|a| {
            let a = if a.starts_with("Authorization:") { a.replace(token, "<token>") } else { a.clone() };
            if a.chars().any(|c| " ${}".contains(c)) { format!("\"{a}\"") } else { a }
        })
        .collect();
    format!("claude {}", parts.join(" "))
}

/// Runs `claude …` (a list of arguments, never a shell); `(ok, stdout + stderr)`.
pub type ClaudeRunner = Arc<dyn Fn(&std::path::Path, &[String]) -> (bool, String) + Send + Sync>;

pub fn system_claude_runner() -> ClaudeRunner {
    Arc::new(|claude, args| match std::process::Command::new(claude).args(args).output() {
        Ok(o) => (
            o.status.success(),
            format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)).trim().to_string(),
        ),
        Err(e) => (false, e.to_string()),
    })
}

/// Are the stick tools in Claude Code's user config? (mcp_setup.py `status`)
pub fn terminal_status(claude: Option<&std::path::Path>, port: u16, token: &str, run: &ClaudeRunner) -> Value {
    let command = shown(&add_args(port, token), token);
    let Some(claude) = claude else {
        return json!({"installed": false, "detail": "Claude Code not found", "command": command});
    };
    let (ok, out) = run(claude, &get_args());
    let ours = out.contains(&url(port));
    let detail = if ok && ours {
        "added (user scope)".to_string()
    } else if ok {
        "a different \"stick\" server is configured".to_string()
    } else {
        "not added".to_string()
    };
    json!({"installed": ok && ours, "detail": detail, "command": command})
}

/// `claude mcp add|remove` for terminal sessions; `(ok, message, what ran)`.
pub fn terminal(
    action: &str,
    claude: Option<&std::path::Path>,
    port: u16,
    token: &str,
    run: &ClaudeRunner,
) -> (bool, String, Vec<String>) {
    let Some(claude) = claude else { return (false, "Claude Code not found".into(), Vec::new()) };
    let args = if action == "install" { add_args(port, token) } else { remove_args() };
    if action == "install" {
        let (ok, out) = run(claude, &get_args());
        if ok && out.contains(&url(port)) {
            return (true, "already added".into(), Vec::new());
        }
        if ok {
            // someone else's "stick" server: replace it with ours
            run(claude, &remove_args());
        }
    }
    let (ok, out) = run(claude, &args);
    let ran = vec![shown(&args, token)];
    let msg = if ok {
        if action == "install" { "added for all your Claude Code sessions" } else { "removed" }.to_string()
    } else {
        out.lines().last().unwrap_or("failed").to_string()
    };
    (ok, msg, ran)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_args_cuts_long_text_and_fills_defaults() {
        let schema = &tool("ask").unwrap()["inputSchema"];
        let out = check_args(schema, &json!({"question": "q".repeat(500), "options": ["x".repeat(40)]})).unwrap();
        assert_eq!(out["question"].as_str().unwrap().len(), 160);
        assert_eq!(out["options"], json!(["x".repeat(16)]));
        assert_eq!(out["timeout_s"], 60);
        assert!(
            check_args(schema, &json!({"question": "q", "timeout_s": 1})).unwrap_err().contains("between 5 and 120")
        );
        assert!(
            check_args(schema, &json!({"question": "q", "options": ["a", "b", "c"]}))
                .unwrap_err()
                .contains("1-2 items")
        );
        assert!(check_args(schema, &json!({"question": "q", "timeout_s": true})).unwrap_err().contains("integer"));
        assert_eq!(check_args(schema, &json!({"question": "q", "timeout_s": 10.0})).unwrap()["timeout_s"], 10);
        let n = &tool("notify").unwrap()["inputSchema"];
        for (args, why) in [
            (json!({}), "missing argument: text"),
            (json!({"text": 5}), "text must be a string"),
            (json!({"text": "hi", "level": "loud"}), "level must be one of"),
            (json!({"text": "hi", "sound": "yes"}), "sound must be true or false"),
            (json!({"text": "hi", "colour": "red"}), "unknown argument(s): colour"),
            (json!("x"), "arguments must be an object"),
        ] {
            assert!(check_args(n, &args).unwrap_err().contains(why), "{args}");
        }
    }

    #[test]
    fn rate_limit_window() {
        let mut r = RateLimit::new(1.0, 3);
        assert_eq!(r.take(0.0), "");
        assert!(r.take(0.5).starts_with("rate limited"));
        assert_eq!(r.take(1.0), "");
        assert_eq!(r.take(2.0), "");
        assert!(r.take(3.0).contains("3 alerts in the last minute"));
        assert_eq!(r.take(61.0), "");
    }

    #[test]
    fn titles_callers_and_quiet_hours() {
        assert_eq!(
            split_title("Build failed: 3 errors in the parser module, see the log", 40),
            ("Build failed: 3 errors in the parser".into(), "module, see the log".into())
        );
        assert_eq!(split_title("Tests  passed", 40), ("Tests passed".into(), String::new()));
        let mut h = HeaderMap::new();
        assert_eq!(caller(&h), "Claude Code");
        h.insert("x-stick-cwd", "/Users/me/src/web".parse().unwrap());
        assert_eq!(caller(&h), "web");
        h.insert("x-stick-cwd", "${PWD}".parse().unwrap());
        assert_eq!(caller(&h), "Claude Code");
        h.insert("x-stick-client", "voice".parse().unwrap());
        assert_eq!(caller(&h), "Agent");
    }

    #[test]
    fn tools_and_names() {
        let names: Vec<&str> = tools().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "notify",
                "ask",
                "celebrate",
                "progress",
                "pin_home",
                "open_url",
                "open_app",
                "quick_command",
                "stick_status",
                "stick_open",
                "speak",
                "ir_list",
                "ir_send",
                "calendar_next",
                "calendar_today",
                "calendar_join",
                "system_status",
                "network_status",
                "files_search",
                "files_info",
                "files_read_text",
                "git_status",
                "memory_save",
                "memory_search",
                "memory_forget"
            ]
        );
        assert_eq!(allowed_tool_names()[0], "mcp__stick__notify");
        assert_eq!(openai_tools()[0]["function"]["name"], "notify");
        assert_eq!(summarize(&json!({"text": "a"}), 60), "text='a'");
    }

    #[test]
    fn the_calendar_tools_ask_only_where_they_change_something() {
        // Claude permits entry to all brokered tools; the broker approves Mac actions.
        let allowed = allowed_tool_names();
        assert!(allowed.contains(&"mcp__stick__calendar_next".to_string()));
        assert!(allowed.contains(&"mcp__stick__calendar_today".to_string()));
        assert!(allowed.contains(&"mcp__stick__calendar_join".to_string()));
        assert!(MAC_TOOLS.contains(&"calendar_join") && !MAC_TOOLS.contains(&"calendar_next"));
        // the OpenRouter brain gets the same definitions
        let names: Vec<String> =
            openai_tools().iter().map(|t| t["function"]["name"].as_str().unwrap().to_string()).collect();
        for tool in CALENDAR_TOOLS {
            assert!(names.contains(&tool.to_string()), "{tool}");
        }
        let today = &tool("calendar_today").unwrap()["inputSchema"];
        assert_eq!(check_args(today, &json!({})).unwrap()["day"], "today");
        assert!(check_args(today, &json!({"day": "next week"})).unwrap_err().contains("one of: today, tomorrow"));
        assert!(check_args(&tool("calendar_next").unwrap()["inputSchema"], &json!({"day": "today"})).is_err());
    }

    // --- the endpoint on the fake stick (test_mcp.py) ---------------------------------------------

    use crate::talk::tests::{T, agent};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct C {
        t: T,
        app: axum::Router,
        n: u64,
    }

    impl C {
        async fn new(name: &str) -> Self {
            let t = agent(name, false).await;
            t.st.mcp.alerts.lock().unwrap().gap = 0.0; // tests call alerts back to back
            let app = crate::api::router(t.st.clone());
            C { t, app, n: 0 }
        }

        async fn raw(&self, method: &str, body: &str, headers: &[(&str, &str)]) -> (StatusCode, Value, String) {
            self.raw_path("/mcp", method, body, headers).await
        }

        async fn raw_path(
            &self,
            path: &str,
            method: &str,
            body: &str,
            headers: &[(&str, &str)],
        ) -> (StatusCode, Value, String) {
            let mut b = axum::http::Request::builder().method(method).uri(path).header("host", "localhost:8670");
            for (k, v) in headers {
                b = b.header(*k, *v);
            }
            let resp = self.app.clone().oneshot(b.body(Body::from(body.to_string())).unwrap()).await.unwrap();
            let status = resp.status();
            let ctype = resp.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
            let text = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
            let v = if ctype.contains("event-stream") {
                let data = text.lines().filter_map(|l| l.strip_prefix("data: ")).next_back().unwrap_or("null");
                serde_json::from_str(data).unwrap()
            } else {
                serde_json::from_str(&text).unwrap_or(Value::Null)
            };
            (status, v, ctype)
        }

        async fn rpc(
            &mut self,
            method: &str,
            params: Value,
            headers: &[(&str, &str)],
            modern: bool,
        ) -> (StatusCode, Value) {
            let auth = format!("Bearer {}", self.t.st.token);
            let mut params = params;
            let mut hdrs: Vec<(String, String)> =
                vec![("authorization".into(), auth), ("accept".into(), "application/json, text/event-stream".into())];
            if modern {
                params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": MODERN[0]});
                hdrs.push(("mcp-protocol-version".into(), MODERN[0].into()));
                hdrs.push(("mcp-method".into(), method.into()));
                if method == "tools/call" {
                    hdrs.push(("mcp-name".into(), params["name"].as_str().unwrap_or("").into()));
                }
            }
            for (k, v) in headers {
                hdrs.retain(|(hk, _)| !hk.eq_ignore_ascii_case(k));
                hdrs.push((k.to_string(), v.to_string()));
            }
            self.n += 1;
            let msg = json!({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params});
            let h: Vec<(&str, &str)> = hdrs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let (s, v, _) = self.raw("POST", &msg.to_string(), &h).await;
            (s, v)
        }

        async fn call(&mut self, name: &str, args: Value, headers: &[(&str, &str)]) -> (String, bool, Value) {
            let (s, body) = self.rpc("tools/call", json!({"name": name, "arguments": args}), headers, false).await;
            assert_eq!(s, StatusCode::OK, "{body}");
            let r = body["result"].clone();
            (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"].as_bool().unwrap(), r)
        }

        fn sent(&self) -> Vec<Value> {
            String::from_utf8(self.t.fake.writes().concat())
                .unwrap()
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        }

        fn events(&self) -> Vec<Value> {
            self.sent().into_iter().filter_map(|m| m.get("event").cloned()).collect()
        }

        fn asks_on_stick(&self) -> Vec<Value> {
            self.sent().into_iter().filter(|m| m["src"] == "cli").filter_map(|m| m.get("prompt").cloned()).collect()
        }
    }

    #[tokio::test]
    async fn the_calendar_tools_over_the_endpoint() {
        use macos_calendar::fake::FakeCalendar;
        let mut c = C::new("mcp-calendar").await;
        let cal = FakeCalendar::new();
        cal.set_events(vec![macos_calendar::Event {
            id: "s".into(),
            title: "Standup".into(),
            start: 1_800_000_900,
            end: 1_800_001_800,
            url: "https://meet.google.com/abc-defg-hij".into(),
            ..Default::default()
        }]);
        c.t.st.calendar.set_source(Arc::new(cal));
        c.t.st.calendar.set_clock(1_800_000_180, 0);
        let (_, v) = c.rpc("tools/list", json!({}), &[], false).await;
        let listed: Vec<&str> =
            v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        for tool in ["calendar_next", "calendar_today", "calendar_join"] {
            assert!(listed.contains(&tool), "{tool}");
        }
        // off: a tool error in words, not a protocol error
        let (text, err, _) = c.call("calendar_next", json!({}), &[]).await;
        assert!(err && text == crate::connections::calendar::NOT_CONNECTED, "{text}");
        crate::connections::calendar::connect(&c.t.st).await.unwrap();
        let (text, err, r) = c.call("calendar_next", json!({}), &[]).await;
        assert_eq!((text.as_str(), err), ("Standup in 12 min, at 08:15.", false), "{r}");
        let st = c.t.st.clone();
        let ((text, err, _), _) =
            tokio::join!(c.call("calendar_join", json!({}), &[]), crate::approvals::approve_next(&st, "once"));
        assert_eq!((text.as_str(), err), ("Opened Google Meet for Standup.", false));
        assert_eq!(
            *c.t.ran.lock().unwrap(),
            vec![crate::commands::Action::Open(vec!["https://meet.google.com/abc-defg-hij".into()])]
        );
        // the activity feed and the log keep that it was asked, not the answer
        assert_eq!(c.t.st.mcp.last_call.lock().unwrap()["tool"], "calendar_join");
    }

    #[tokio::test]
    async fn guards_token_origin_methods_and_switch() {
        let c = C::new("mcp-guard").await;
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let tok = c.t.st.token.clone();
        for h in [vec![], vec![("authorization", "Bearer wrong")], vec![("authorization", tok.as_str())]] {
            assert_eq!(c.raw("POST", ping, &h).await.0, StatusCode::FORBIDDEN);
        }
        assert_eq!(c.raw("GET", "", &[]).await.0, StatusCode::FORBIDDEN); // even a GET
        let (s, v, _) = c.raw("POST", ping, &[("x-stick-token", &tok)]).await;
        assert_eq!((s, v["result"].clone()), (StatusCode::OK, json!({})));
        let bearer = format!("Bearer {tok}");
        let auth = [("authorization", bearer.as_str())];
        assert_eq!(c.raw("GET", "", &auth).await.0, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(c.raw("DELETE", "", &auth).await.0, StatusCode::BAD_REQUEST);
        let evil = [auth[0], ("origin", "https://evil.example")];
        assert_eq!(c.raw("POST", ping, &evil).await.0, StatusCode::FORBIDDEN);
        let (s, v, _) = c.raw("POST", "{nope", &auth).await;
        assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(PARSE_ERROR)));
        assert_eq!(c.raw("POST", &format!("[{ping}]"), &auth).await.0, StatusCode::BAD_REQUEST);
        let (s, v, _) = c.raw("POST", r#"{"id":1,"method":"ping"}"#, &auth).await;
        assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(INVALID_REQUEST)));
        c.t.st.cfg.lock().unwrap().insert("mcp_server".into(), json!(false));
        let (s, v, _) = c.raw("POST", ping, &auth).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(v["error"]["message"].as_str().unwrap().contains("turned off"));
    }

    #[tokio::test]
    async fn both_protocol_eras() {
        let mut c = C::new("mcp-eras").await;
        let (s, v) = c.rpc("initialize", json!({"protocolVersion": "2025-06-18"}), &[], false).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert!(v["result"].get("resultType").is_none());
        let (_, v) = c.rpc("initialize", json!({"protocolVersion": "1999-01-01"}), &[], false).await;
        assert_eq!(v["result"]["protocolVersion"], "2025-11-25");
        let bearer = format!("Bearer {}", c.t.st.token);
        let (s, _, _) = c
            .raw("POST", r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &[("authorization", &bearer)])
            .await;
        assert_eq!(s, StatusCode::ACCEPTED);
        let (_, v) = c.rpc("tools/list", json!({}), &[("mcp-protocol-version", "2025-11-25")], false).await;
        let legacy = v["result"]["tools"].as_array().unwrap();
        assert!(legacy.iter().any(|tool| tool["name"] == "stick_open"));
        let (_, modern) = c.rpc("tools/list", json!({}), &[], true).await;
        assert_eq!(modern["result"]["tools"], json!(legacy));
        let (s, v) = c.rpc("tools/list", json!({}), &[("mcp-protocol-version", "1999-01-01")], false).await;
        assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(UNSUPPORTED_VERSION)));
        let (s, v) = c.rpc("nope/nope", json!({}), &[], false).await;
        assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::OK, Some(METHOD_NOT_FOUND)));
        // modern
        let (s, v) = c.rpc("server/discover", json!({}), &[], true).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["result"]["resultType"], "complete");
        assert_eq!(v["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "stick");
        let (s, v) = c.rpc("tools/call", json!({"name": "stick_status", "arguments": {}}), &[], true).await;
        assert_eq!((s, v["result"]["resultType"].as_str()), (StatusCode::OK, Some("complete")));
        for h in [("mcp-protocol-version", "2025-11-25"), ("mcp-method", "tools/call")] {
            let (s, v) = c.rpc("tools/list", json!({}), &[h], true).await;
            assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(HEADER_MISMATCH)));
        }
        let (s, _) = c
            .rpc("tools/call", json!({"name": "stick_status", "arguments": {}}), &[("mcp-name", "notify")], true)
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let enc = format!("=?base64?{}?=", base64::engine::general_purpose::STANDARD.encode("stick_status"));
        let (s, _) =
            c.rpc("tools/call", json!({"name": "stick_status", "arguments": {}}), &[("mcp-name", &enc)], true).await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = c.rpc("nope/nope", json!({}), &[], true).await;
        assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::NOT_FOUND, Some(METHOD_NOT_FOUND)));
        let (s, v) = c.rpc("tools/call", json!({"name": "rm_rf", "arguments": {}}), &[], false).await;
        assert_eq!((s, v["error"]["code"].as_i64()), (StatusCode::OK, Some(INVALID_PARAMS)));
    }

    #[tokio::test]
    async fn notify_celebrate_rate_limit_and_switch_off() {
        let mut c = C::new("mcp-notify").await;
        c.call("notify", json!({"text": "Tests passed"}), &[]).await;
        c.call(
            "notify",
            json!({"text": "Build failed: 3 errors in the parser module, see the log", "level": "heads_up"}),
            &[("x-stick-cwd", "/Users/me/src/web")],
        )
        .await;
        c.call("celebrate", json!({}), &[("x-stick-client", "voice")]).await;
        c.call("notify", json!({"text": "Café ✅ done"}), &[]).await;
        let evs = c.events();
        let lv: Vec<(&str, &str)> =
            evs.iter().map(|e| (e["level"].as_str().unwrap(), e["sound"].as_str().unwrap())).collect();
        assert_eq!(lv, [("nice", "off"), ("headsup", ""), ("celebrate", ""), ("nice", "off")]);
        assert_eq!(
            (evs[0]["title"].as_str(), evs[0]["sub"].as_str()),
            (Some("Tests passed"), Some("from Claude Code"))
        );
        assert_eq!(evs[1]["title"], "Build failed: 3 errors in the parser");
        assert_eq!(evs[2]["title"], "Done!");
        assert_eq!(evs[2]["sub"], "from Agent");
        assert_eq!(evs[3]["title"], "Cafe done");
        let (text, err, _) = c.call("notify", json!({"text": "hi", "colour": "red"}), &[]).await;
        assert!(err && text.contains("unknown argument(s): colour"));
        *c.t.st.mcp.alerts.lock().unwrap() = RateLimit::new(1.0, 20);
        assert!(!c.call("notify", json!({"text": "one"}), &[]).await.1);
        let (text, err, _) = c.call("celebrate", json!({}), &[]).await;
        assert!(err && text.starts_with("rate limited"));
        c.t.st.cfg.lock().unwrap().insert("event_rules".into(), json!({"claude_tool": "off"}));
        let (text, err, _) = c.call("notify", json!({"text": "hi"}), &[]).await;
        assert!(err && text.contains("turned notifications from Claude sessions off"));
        assert_eq!(*c.t.st.mcp.calls.lock().unwrap(), 8);
    }

    #[tokio::test]
    async fn progress_and_pin_on_the_home_card() {
        let mut c = C::new("mcp-card").await;
        let homes = |c: &C| c.sent().into_iter().filter_map(|m| m.get("home").cloned()).collect::<Vec<_>>();
        let (_, err, _) = c
            .call("progress", json!({"text": "Running tests", "done": 40, "total": 120}), &[("x-stick-cwd", "/x/web")])
            .await;
        assert!(!err);
        assert_eq!(homes(&c).last().unwrap(), &json!({"k": "claude", "a": "web: 40/120 (33%)", "b": "Running tests"}));
        let (text, err, _) = c.call("progress", json!({"text": "x", "done": 5, "total": 2}), &[]).await;
        assert!(err && text.contains("more than total"));
        tokio::time::sleep(CARD_PUSH_GAP).await;
        let (text, _, _) = c.call("pin_home", json!({"text": "PR #123 waiting", "minutes": 5}), &[]).await;
        assert_eq!(text, "pinned for 5 min");
        let card = crate::home::home_card(&c.t.st);
        assert_eq!((card["a"].as_str(), card["b"].as_str()), (Some("Pinned · Claude Code"), Some("PR #123 waiting")));
        let (text, _, _) = c.call("pin_home", json!({"text": ""}), &[]).await;
        assert_eq!(text, "pin removed");
        assert_eq!(crate::home::home_card(&c.t.st)["b"], "Running tests"); // the progress line is back
        // pushes are coalesced: one now, the newest a little later
        tokio::time::sleep(CARD_PUSH_GAP).await;
        let before = homes(&c).len();
        for i in 0..5 {
            c.call("progress", json!({"text": format!("step {i}"), "done": i, "total": 10}), &[]).await;
        }
        assert_eq!(homes(&c).len(), before + 1);
        tokio::time::sleep(CARD_PUSH_GAP + Duration::from_millis(200)).await;
        assert_eq!(homes(&c).len(), before + 2);
        assert_eq!(homes(&c).last().unwrap()["b"], "step 4");
    }

    #[tokio::test]
    async fn fail_closed_without_the_stick_and_stick_status() {
        let mut c = C::new("mcp-status").await;
        c.t.fake.notify(&json!({"src": "agent", "evt": "cancel"})); // a press
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (text, err, r) = c.call("stick_status", json!({}), &[]).await;
        let s = &r["structuredContent"];
        assert!(!err, "{text}");
        assert_eq!(s["battery_pct"], 87);
        assert_eq!(s["last_button_press_s_ago"], 0);
        assert_eq!(s["at_desk"], "likely");
        assert!(text.contains("battery 87%") && text.contains("screen: the home screen"), "{text}");
        c.t.st.link.pause(true);
        tokio::time::sleep(Duration::from_millis(100)).await;
        for (name, args) in [
            ("notify", json!({"text": "hi"})),
            ("ask", json!({"question": "ok?"})),
            ("open_url", json!({"url": "https://example.com"})),
            ("speak", json!({"text": "hi"})),
        ] {
            let (text, err, _) = c.call(name, args, &[]).await;
            assert!(err && text == NOT_CONNECTED, "{name}: {text}");
        }
        let (text, err, r) = c.call("stick_status", json!({}), &[]).await;
        assert!(!err && text.starts_with("stick not connected") && r["structuredContent"]["connected"] == false);
    }

    #[tokio::test]
    async fn stick_open_respects_tile_visibility_and_shares_the_device_alert_limit() {
        let mut c = C::new("stick-open-limit").await;
        *c.t.st.mcp.alerts.lock().unwrap() = RateLimit::new(30.0, 20);
        c.t.fake.set_stick("launcher", json!("qs"));
        let (text, err, _) = c.call("stick_open", json!({"app":"air"}), &[]).await;
        assert!(err && text == "Tile is hidden");
        assert!(c.t.fake.stick_state()["openTile"].is_null());
        assert!(!c.call("stick_open", json!({"app":"settings"}), &[]).await.1);
        let (text, err, _) = c.call("notify", json!({"text":"Later"}), &[]).await;
        assert!(err && text.contains("rate limited"), "{text}");
        c.t.fake.set_stick("openTile", Value::Null);
        let (text, err, _) = c.call("stick_open", json!({"app":"quick"}), &[]).await;
        assert!(err && text.contains("rate limited"), "{text}");
        assert!(c.t.fake.stick_state()["openTile"].is_null());
    }

    #[tokio::test]
    async fn stick_open_only_navigates_canonical_tiles_and_reports_failures() {
        let mut c = C::new("stick-open").await;
        c.t.st.cfg.lock().unwrap().insert("tool_profiles".into(), json!({"mcp":"assistant"}));
        for (app, _, _) in stick_link::proto::LAUNCHER_TILES {
            c.t.fake.set_stick("openTile", Value::Null); // the user returned to the Launcher
            let (text, error, result) = c.call("stick_open", json!({"app":app}), &[]).await;
            assert!(!error, "{text}");
            assert_eq!(result["structuredContent"]["app"], app);
            assert_eq!(c.t.fake.stick_state()["openTile"], app);
        }
        let open_count = |c: &C| {
            c.sent().iter().filter(|m| m["proto"].as_str().is_some_and(|line| line.starts_with("@stick-open"))).count()
        };
        for args in [
            json!({}),
            json!({"app":"a"}),
            json!({"app":"Slack"}),
            json!({"app":"air&unlock=1"}),
            json!({"app":"air","command":"send"}),
            json!({"app":true}),
        ] {
            assert!(c.call("stick_open", args, &[]).await.1);
        }
        assert_eq!(open_count(&c), 8);
        c.t.fake.set_old_firmware(true);
        let (text, error, _) = c.call("stick_open", json!({"app":"air"}), &[]).await;
        assert!(error && text.contains("firmware"), "{text}");
        assert_eq!(open_count(&c), 8);
        c.t.fake.set_old_firmware(false);
        let (text, error, _) = c.call("stick_open", json!({"app":"remote"}), &[]).await;
        assert!(error && text.contains("busy"), "{text}");
        assert_eq!(c.t.fake.stick_state()["openTile"], "settings");
        assert!(c.t.ran.lock().unwrap().is_empty());
        assert!(c.t.fake.ir(|ir| ir.sent.is_empty()));
        assert!(c.asks_on_stick().is_empty());
    }

    #[tokio::test]
    async fn stick_open_targets_one_device_and_rejects_a_stale_generation() {
        let mut c = C::new("stick-open-target").await;
        let st = c.t.st.clone();
        st.devices.init(&st).unwrap();
        let other = st.devices.add(&st, "SECOND", "Second").unwrap();
        let mut watch = other.link.watch_state();
        tokio::time::timeout(Duration::from_secs(5), watch.wait_for(|s| *s == stick_link::LinkState::Connected))
            .await
            .unwrap()
            .unwrap();
        let stick_link::Backend::Fake(other_fake) = &other.backend else { panic!("fake only") };
        let (text, err, _) = c.call("stick_open", json!({"app":"air","device_id":other.device_id}), &[]).await;
        assert!(!err, "{text}");
        assert_eq!(other_fake.stick_state()["openTile"], "air");
        assert!(c.t.fake.stick_state()["openTile"].is_null());
        let stale = st.link.generation().wrapping_sub(1);
        let ctx = Context::internal("test");
        let (_, err, _) = st.link.with_generation(stale, call(&st, "stick_open", &json!({"app":"remote"}), &ctx)).await;
        assert!(err && c.t.fake.stick_state()["openTile"].is_null());
        st.link.pause(true);
        assert!(c.call("stick_open", json!({"app":"games"}), &[]).await.1);
        assert_eq!(other_fake.stick_state()["openTile"], "air");
        st.devices.remove(&st, &other.device_id).unwrap();
    }

    async fn answer_when_shown(fake: &stick_link::fake::FakeStick, decision: &str, n: usize) {
        for _ in 0..200 {
            let sent: Vec<Value> = String::from_utf8(fake.writes().concat())
                .unwrap()
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            let asks: Vec<Value> =
                sent.into_iter().filter(|m| m["src"] == "cli").filter_map(|m| m.get("prompt").cloned()).collect();
            if asks.len() >= n {
                let id = asks.last().unwrap()["id"].as_str().unwrap().to_string();
                fake.notify(&json!({"cmd": "permission", "id": id, "decision": decision}));
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no question on the stick");
    }

    #[tokio::test]
    async fn memory_changes_only_after_the_stick_says_yes() {
        let mut c = C::new("mcp-memory").await;
        let fake = c.t.fake.clone();
        let home = c.t.st.paths.home.clone();
        let save = json!({"text": "my standup is at 10:30"});
        let (r, ()) = tokio::join!(c.call("memory_save", save.clone(), &[]), answer_when_shown(&fake, "deny", 1));
        assert!(!r.1 && r.0.contains("said no"), "{}", r.0);
        assert!(crate::memory::load(&home).is_empty());
        let p = &c.asks_on_stick()[0];
        assert_eq!(p["q"], "Remember: my standup is at 10:30?");
        let (r, ()) = tokio::join!(c.call("memory_save", save.clone(), &[]), answer_when_shown(&fake, "once", 2));
        assert!(!r.1 && r.0.starts_with("Remembered"), "{}", r.0);
        assert_eq!(crate::memory::load(&home).len(), 1);
        // saying it again asks nothing
        assert_eq!(c.call("memory_save", save, &[]).await.0, "Already remembered.");
        let (found, err, _) = c.call("memory_search", json!({"query": "when is standup"}), &[]).await;
        assert!(!err && found.contains("10:30"));
        let (r, ()) = tokio::join!(c.call("memory_forget", json!({"query": "standup"}), &[]), answer_when_shown(&fake, "once", 3));
        assert!(!r.1 && r.0.starts_with("Forgot"), "{}", r.0);
        assert!(crate::memory::load(&home).is_empty());
        // off in Settings: the tools say so and change nothing
        c.t.st.cfg.lock().unwrap().insert("memory_on".into(), json!(false));
        let (text, err, _) = c.call("memory_search", json!({}), &[]).await;
        assert!(err && text.contains("off"));
        // the memory text never reaches the activity feed or the log line
        assert!(!c.t.st.mcp.last_call.lock().unwrap().to_string().contains("10:30"));
    }

    #[tokio::test]
    async fn ask_answered_on_the_stick_sse_and_json() {
        for (i, (decision, options, want)) in [
            ("once", Some(json!(["Staging", "Prod"])), "Staging"),
            ("deny", Some(json!(["Staging", "Prod"])), "Prod"),
            ("deny", None, "No"),
            ("deny", Some(json!(["OK"])), "dismissed"),
            ("dismiss", Some(json!(["A", "B"])), "dismissed"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut c = C::new(&format!("mcp-ask{i}")).await;
            let mut args = json!({"question": "Deploy where?"});
            if let Some(o) = &options {
                args["options"] = o.clone();
            }
            let accept = if i % 2 == 0 { "application/json, text/event-stream" } else { "application/json" };
            let fake = c.t.fake.clone();
            let hdrs = [("x-stick-cwd", "/w/web"), ("accept", accept)];
            let (r, ()) = tokio::join!(c.call("ask", args, &hdrs), answer_when_shown(&fake, decision, 1));
            let (text, err, res) = r;
            assert!(!err && text == want, "{decision}: {text}");
            assert_eq!(res["structuredContent"], json!({"answer": want}));
            let p = &c.asks_on_stick()[0];
            assert_eq!(
                (p["kind"].as_str(), p["q"].as_str(), p["from"].as_str()),
                (Some("ask"), Some("Deploy where?"), Some("web"))
            );
            assert!(p["hint"].as_str().unwrap().starts_with("Deploy where? - A: "));
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(c.sent().last().unwrap(), &json!({"src": "cli"})); // cleared
            assert!(!c.t.st.approvals.asking());
        }
    }

    #[tokio::test]
    async fn ask_from_the_dashboard_busy_and_timeout() {
        let mut c = C::new("mcp-ask-dash").await;
        let st = c.t.st.clone();
        let first = tokio::spawn(async move {
            crate::approvals::ask_user(&st, "one?", &["Go".into(), "Stop".into()], Duration::from_secs(5), "x").await
        });
        for _ in 0..100 {
            if c.t.st.approvals.asking() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(c.t.st.status()["asks"][0]["options"], json!(["Go", "Stop"]));
        let (text, _, _) = c.call("ask", json!({"question": "two?"}), &[]).await;
        assert_eq!(text, "busy: another question is waiting on the stick");
        let id = c.t.st.approvals.asks()[0]["id"].as_str().unwrap().to_string();
        let tok = c.t.st.token.clone();
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/mcp/answer")
            .header("host", "localhost:8670")
            .header("x-stick-token", tok)
            .body(Body::from(json!({"id": id, "choice": 1}).to_string()))
            .unwrap();
        assert_eq!(c.app.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
        assert_eq!(first.await.unwrap(), "Stop");
        let a = crate::approvals::ask_user(&c.t.st, "still there?", &["Yes".into()], Duration::from_millis(200), "web")
            .await;
        assert_eq!(a, "timeout");
        let (text, err, _) = c.call("ask", json!({"question": "x", "options": ["Same", "same"]}), &[]).await;
        assert!(err && text.contains("differ"));
    }

    #[tokio::test]
    async fn assistant_catalog_and_calls_enforce_server_profile_despite_spoofed_headers() {
        let mut c = C::new("mcp-assistant").await;
        let (_, legacy) = c.rpc("tools/list", json!({}), &[], false).await;
        assert_eq!(
            legacy["result"]["tools"],
            json!(tools().iter().filter(|t| Profile::Default.allows(t["name"].as_str().unwrap())).collect::<Vec<_>>())
        );
        c.t.st.cfg.lock().unwrap().insert("tool_profiles".into(), json!({"mcp":"assistant","claude":"default"}));
        let headers = [("x-stick-client", "voice"), ("x-stick-profile", "default")];
        let (_, listed) = c.rpc("tools/list", json!({}), &headers, false).await;
        let names: Vec<_> =
            listed["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "ask",
                "open_url",
                "open_app",
                "stick_status",
                "stick_open",
                "ir_list",
                "calendar_next",
                "calendar_today",
                "calendar_join",
                "system_status",
                "network_status",
                "files_search",
                "files_info",
                "files_read_text",
                "git_status",
                "memory_save",
                "memory_search",
                "memory_forget"
            ]
        );
        for tool in ["quick_command", "ir_send", "notify", "speak", "pin_home", "progress", "celebrate"] {
            let (text, error, _) = c.call(tool, json!({}), &headers).await;
            assert!(error && text.contains("profile"), "{tool}: {text}");
        }
        assert!(!c.t.st.approvals.pending());
        assert!(c.t.ran.lock().unwrap().is_empty());
    }

    async fn initialize_client(c: &C) -> String {
        initialize_at(c, "/mcp", &c.t.st.token).await
    }

    async fn initialize_at(c: &C, path: &str, token: &str) -> String {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header("host", "localhost:8670")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string()))
            .unwrap();
        let response = c.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.headers()["mcp-session-id"].to_str().unwrap().to_string()
    }

    async fn pending_session_call(c: &C, session: &str) -> Response {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "localhost:8670")
            .header("authorization", format!("Bearer {}", c.t.st.token))
            .header("mcp-session-id", session)
            .header("accept", "text/event-stream")
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"open_url","arguments":{"url":"https://example.com"}}})
                .to_string(),
            ))
            .unwrap();
        let response = c.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        response
    }

    async fn list_and_call_with_session(c: &C, path: &str, token: &str, session: &str) {
        let bearer = format!("Bearer {token}");
        let headers = [("authorization", bearer.as_str()), ("mcp-session-id", session)];
        for (method, params) in
            [("tools/list", json!({})), ("tools/call", json!({"name":"stick_status","arguments":{}}))]
        {
            let msg = json!({"jsonrpc":"2.0","id":2,"method":method,"params":params});
            let (status, body, _) = c.raw_path(path, "POST", &msg.to_string(), &headers).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.get("error").is_none(), "{body}");
            if method == "tools/list" {
                assert!(body["result"]["tools"].as_array().is_some_and(|tools| !tools.is_empty()));
            } else {
                assert_eq!(body["result"]["isError"], false, "{body}");
            }
        }
    }

    #[tokio::test]
    async fn sessions_and_cancellation_survive_default_device_changes() {
        let c = C::new("mcp-default-session").await;
        let session = initialize_client(&c).await;
        let pending = pending_session_call(&c, &session).await;
        let child = c.t.st.devices.add(&c.t.st, "SECOND", "Second").unwrap();
        c.t.st.devices.default_to(&c.t.st, &child.device_id).unwrap();
        assert!(Arc::ptr_eq(&c.t.st.mcp_http, &child.mcp_http));
        list_and_call_with_session(&c, "/mcp", &c.t.st.token, &session).await;
        assert!(child.mcp_http.sessions.lock().unwrap().contains_key(&session));
        let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}});
        let bearer = format!("Bearer {}", c.t.st.token);
        assert_eq!(
            c.raw("POST", &cancel.to_string(), &[("authorization", &bearer), ("mcp-session-id", &session)]).await.0,
            StatusCode::ACCEPTED
        );
        let body = tokio::time::timeout(Duration::from_secs(2), pending.into_body().collect())
            .await
            .unwrap()
            .unwrap()
            .to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("cancelled"));
        assert!(c.t.ran.lock().unwrap().is_empty());
        c.t.st.devices.remove(&c.t.st, &child.device_id).unwrap();
    }

    #[tokio::test]
    async fn idle_sessions_recover_without_reinitializing() {
        let c = C::new("mcp-expired-session").await;
        for (path, token) in [("/mcp", &c.t.st.token), ("/api/devices/primary/mcp", &c.t.st.mcp.voice_token)] {
            let session = initialize_at(&c, path, token).await;
            c.t.st.mcp_http.sessions.lock().unwrap().get_mut(&session).unwrap().1 = Instant::now() - SESSION_IDLE;
            let _turn = c.t.st.mcp.session.begin();
            list_and_call_with_session(&c, path, token, &session).await;
            assert!(!c.t.st.mcp_http.sessions.lock().unwrap().contains_key(&session));
        }
    }

    #[tokio::test]
    async fn sessions_recover_after_server_restart() {
        let mut c = C::new("mcp-restart-session").await;
        let external = initialize_client(&c).await;
        let voice = initialize_at(&c, "/api/devices/primary/mcp", &c.t.st.mcp.voice_token).await;
        let opts =
            crate::Options { port: c.t.st.port, home: c.t.st.paths.home.clone(), fake_stick: true, import_from: None };
        let restarted =
            AppState::new_session(&opts, c.t.st.backend.clone(), None, "primary".into(), None, c.t.st.apps.clone())
                .unwrap();
        assert!(!Arc::ptr_eq(&restarted.mcp_http, &c.t.st.mcp_http));
        assert_eq!(restarted.token, c.t.st.token);
        c.app = crate::api::router(restarted.clone());
        list_and_call_with_session(&c, "/mcp", &restarted.token, &external).await;
        let _turn = restarted.mcp.session.begin();
        list_and_call_with_session(&c, "/api/devices/primary/mcp", &restarted.mcp.voice_token, &voice).await;
        assert!(restarted.mcp_http.sessions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unknown_sessions_are_isolated_stateless_requests() {
        let mut c = C::new("mcp-unknown-session").await;
        list_and_call_with_session(&c, "/mcp", &c.t.st.token, "unknown").await;
        let first = pending_session_call(&c, "unknown").await;
        let second = pending_session_call(&c, "unknown").await;
        let bearer = format!("Bearer {}", c.t.st.token);
        let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}});
        assert_eq!(
            c.raw("POST", &cancel.to_string(), &[("authorization", &bearer), ("mcp-session-id", "unknown")]).await.0,
            StatusCode::ACCEPTED
        );
        {
            let inflight = c.t.st.mcp_http.inflight.lock().unwrap();
            assert_eq!(inflight.len(), 2);
            assert!(inflight.values().all(|handle| !handle.is_finished()));
        }
        drop(first);
        assert_eq!(c.t.st.mcp_http.inflight.lock().unwrap().len(), 1);
        assert!(!c.t.st.mcp_http.inflight.lock().unwrap().values().next().unwrap().is_finished());
        drop(second);
        assert!(c.t.st.mcp_http.inflight.lock().unwrap().is_empty());
        assert!(c.t.ran.lock().unwrap().is_empty());
        // A stale header never bypasses credentials or the current tool profile.
        assert_eq!(c.raw("POST", &cancel.to_string(), &[("mcp-session-id", "unknown")]).await.0, StatusCode::FORBIDDEN);
        c.t.st.cfg.lock().unwrap().insert("tool_profiles".into(), json!({"mcp":"assistant"}));
        let (_, error, _) = c.call("quick_command", json!({"phrase":"launch"}), &[("mcp-session-id", "unknown")]).await;
        assert!(error);
    }

    #[tokio::test]
    async fn deleting_sessions_releases_capacity_and_cancels_only_their_calls() {
        let c = C::new("mcp-delete-session").await;
        let a = initialize_client(&c).await;
        let b = initialize_client(&c).await;
        let first = pending_session_call(&c, &a).await;
        let second = pending_session_call(&c, &b).await;
        let bearer = format!("Bearer {}", c.t.st.token);
        let headers = [("authorization", bearer.as_str()), ("mcp-session-id", a.as_str())];
        assert_eq!(c.raw("DELETE", "", &[("mcp-session-id", &a)]).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            c.raw("DELETE", "", &[headers[0], headers[1], ("origin", "https://evil.example")]).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(c.raw("DELETE", "", &headers).await.0, StatusCode::NO_CONTENT);
        assert_eq!(c.raw("DELETE", "", &headers).await.0, StatusCode::NO_CONTENT); // idempotent
        let body = tokio::time::timeout(Duration::from_secs(2), first.into_body().collect())
            .await
            .unwrap()
            .unwrap()
            .to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("cancelled"));
        assert_eq!(c.t.st.mcp_http.inflight.lock().unwrap().len(), 1);
        assert!(!c.t.st.mcp_http.inflight.lock().unwrap().values().next().unwrap().is_finished());
        drop(second);
        assert!(!c.t.st.mcp_http.sessions.lock().unwrap().contains_key(&a));
        assert!(c.t.st.mcp_http.sessions.lock().unwrap().contains_key(&b));
        list_and_call_with_session(&c, "/mcp", &c.t.st.token, &a).await;
        // Fill the bounded store; explicit termination frees one slot for initialization.
        {
            let mut sessions = c.t.st.mcp_http.sessions.lock().unwrap();
            for n in 1..256 {
                sessions.insert(
                    format!("fixture-{n}"),
                    (HttpPrincipal { caller: Caller::Mcp, device: None }, Instant::now()),
                );
            }
        }
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
        assert_eq!(c.raw("POST", &init.to_string(), &[headers[0]]).await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(c.raw("DELETE", "", &[headers[0], ("mcp-session-id", &b)]).await.0, StatusCode::NO_CONTENT);
        initialize_client(&c).await;
    }

    #[tokio::test]
    async fn shared_sessions_keep_voice_credentials_scoped_to_their_device() {
        let c = C::new("mcp-session-principals").await;
        let child = c.t.st.devices.add(&c.t.st, "SECOND", "Second").unwrap();
        let a = initialize_at(&c, "/api/devices/primary/mcp", &c.t.st.mcp.voice_token).await;
        let path = format!("/api/devices/{}/mcp", child.device_id);
        let bearer = format!("Bearer {}", child.mcp.voice_token);
        let headers = [("authorization", bearer.as_str()), ("mcp-session-id", a.as_str())];
        assert_eq!(c.raw_path(&path, "DELETE", "", &headers).await.0, StatusCode::NO_CONTENT);
        assert!(c.t.st.mcp_http.sessions.lock().unwrap().contains_key(&a));
        let header_map: HeaderMap =
            headers.iter().map(|(k, v)| (k.parse::<axum::http::HeaderName>().unwrap(), v.parse().unwrap())).collect();
        let owner =
            c.t.st
                .mcp_http
                .session(&header_map, HttpPrincipal::new(&child, &header_map), false)
                .map_err(|e| e.message)
                .unwrap();
        assert_ne!(owner, a);
        let owner2 =
            c.t.st
                .mcp_http
                .session(&header_map, HttpPrincipal::new(&child, &header_map), false)
                .map_err(|e| e.message)
                .unwrap();
        assert_ne!(owner, owner2);
        c.t.st.devices.remove(&c.t.st, &child.device_id).unwrap();
    }

    #[tokio::test]
    async fn clients_reuse_request_ids_without_collisions_or_cross_cancellation() {
        let c = C::new("mcp-client-sessions").await;
        let a = initialize_client(&c).await;
        let b = initialize_client(&c).await;
        assert_ne!(a, b);
        let start = |session: String, url: &'static str| {
            let app = c.app.clone();
            let token = c.t.st.token.clone();
            tokio::spawn(async move {
                let request = axum::http::Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "localhost:8670")
                    .header("authorization", format!("Bearer {token}"))
                    .header("mcp-session-id", session)
                    .body(Body::from(
                        json!({"jsonrpc":"2.0","id":5,"method":"tools/call",
                        "params":{"name":"open_url","arguments":{"url":url}}})
                        .to_string(),
                    ))
                    .unwrap();
                let response = app.oneshot(request).await.unwrap();
                serde_json::from_slice::<Value>(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
            })
        };
        let first = start(a.clone(), "https://example.com/a");
        tokio::time::timeout(Duration::from_secs(2), async {
            while !c.t.st.approvals.pending() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let second = start(b.clone(), "https://example.com/b");
        tokio::time::timeout(Duration::from_secs(2), async {
            while c.t.st.mcp_http.inflight.lock().unwrap().len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let bearer = format!("Bearer {}", c.t.st.token);
        let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}).to_string();
        // A stateless notification cannot cancel somebody else's request.
        assert_eq!(c.raw("POST", &cancel, &[("authorization", &bearer)]).await.0, StatusCode::ACCEPTED);
        assert!(!first.is_finished() && !second.is_finished());
        c.raw("POST", &cancel, &[("authorization", &bearer), ("mcp-session-id", &b)]).await;
        let cancelled = tokio::time::timeout(Duration::from_secs(2), second).await.unwrap().unwrap();
        assert_eq!(cancelled["error"]["message"], "cancelled");
        assert!(!first.is_finished());
        crate::approvals::approve_next(&c.t.st, "once").await;
        assert_eq!(first.await.unwrap()["result"]["isError"], false);
        assert_eq!(*c.t.ran.lock().unwrap(), [crate::commands::Action::Open(vec!["https://example.com/a".into()])]);
        assert_eq!(
            c.raw("POST", &cancel, &[("authorization", &bearer), ("mcp-session-id", "unknown")]).await.0,
            StatusCode::ACCEPTED
        );
    }

    #[tokio::test]
    async fn default_quick_commands_keep_deep_links_and_informational_replies() {
        let mut c = C::new("mcp-quick-compat").await;
        for url in ["obsidian://open?vault=Work", "slack://open", "zoommtg://zoom.us/join?id=123"] {
            c.t.st
                .commands
                .save(
                    json!({"commands":[{"name":"Saved link","phrases":["launch"],"open_url":url}]})
                        .as_object()
                        .unwrap(),
                )
                .unwrap();
            let st = c.t.st.clone();
            let ((reply, error, _), _) = tokio::join!(
                c.call("quick_command", json!({"phrase":"launch"}), &[]),
                crate::approvals::approve_next(&st, "once")
            );
            assert!(!error, "{reply}");
            assert_eq!(c.t.ran.lock().unwrap().last(), Some(&crate::commands::Action::Open(vec![url.into()])));
        }
        c.t.st
            .commands
            .save(
                json!({"commands":[{"name":"PR","phrases":["pr"],"open_url":"https://github.com/<org>/<repo>"}]})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
        let (reply, error, _) = c.call("quick_command", json!({"phrase":"pr"}), &[]).await;
        assert!(!error);
        assert_eq!(reply, "Set your repo in the dashboard (Commands).");
        assert!(!c.t.st.approvals.pending());
        assert_eq!(c.t.ran.lock().unwrap().len(), 3);
        c.t.st.cfg.lock().unwrap().insert("tool_profiles".into(), json!({"mcp":"assistant"}));
        assert!(c.call("quick_command", json!({"phrase":"pr"}), &[]).await.1);
        assert!(c.call("open_url", json!({"url":"slack://open"}), &[]).await.1);
        assert_eq!(c.t.ran.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn http_mac_calls_cannot_bypass_stick_approval() {
        let mut c = C::new("mcp-enforcement").await;
        let st = c.t.st.clone();
        let deny = async {
            let id = crate::approvals::approve_next(&st, "deny").await;
            assert!(!st.approvals.decide_from_device(&id, "once", &st));
        };
        let ((_, error, _), ()) = tokio::join!(c.call("open_url", json!({"url":"https://example.com/a"}), &[]), deny);
        assert!(error);
        assert!(c.t.ran.lock().unwrap().is_empty());
        st.cfg.lock().unwrap().insert("stick_approvals".into(), json!(false));
        assert!(c.call("open_url", json!({"url":"https://example.com/a"}), &[]).await.1);
        assert!(c.t.ran.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn changing_profile_while_approval_waits_refuses_execution() {
        let mut c = C::new("mcp-profile-change").await;
        c.t.st
            .commands
            .save(
                json!({"commands":[{"name":"Docs","phrases":["docs"],"open_url":"https://example.com/a"}]})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
        let st = c.t.st.clone();
        let change = async {
            tokio::time::timeout(Duration::from_secs(2), async {
                while !st.approvals.pending() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            st.cfg.lock().unwrap().insert("tool_profiles".into(), json!({"mcp":"assistant"}));
            crate::approvals::approve_next(&st, "once").await;
        };
        let ((text, error, _), ()) = tokio::join!(c.call("quick_command", json!({"phrase":"docs"}), &[]), change);
        assert!(error && text.contains("profile changed"), "{text}");
        assert!(c.t.ran.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn voice_credential_is_device_scoped_and_requires_a_live_turn() {
        let c = C::new("mcp-voice-auth").await;
        c.t.st.devices.init(&c.t.st).unwrap();
        let other = c.t.st.devices.add(&c.t.st, "OTHER", "Second").unwrap();
        c.t.st.cfg.lock().unwrap().insert("tool_profiles".into(), json!({"claude":"assistant","mcp":"default"}));
        let request = |path: String, method: &str, params: Value| {
            let app = c.app.clone();
            let token = c.t.st.mcp.voice_token.clone();
            let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
            async move {
                let req = axum::http::Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("host", "localhost:8670")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let response = app.oneshot(req).await.unwrap();
                let status = response.status();
                let value: Value =
                    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
                (status, value)
            }
        };
        for path in ["/mcp".into(), "/api/config".into(), format!("/api/devices/{}/mcp", other.device_id)] {
            assert_eq!(request(path, "tools/list", json!({})).await.0, StatusCode::FORBIDDEN);
        }
        let path = "/api/devices/primary/mcp".to_string();
        let (_, list) = request(path.clone(), "tools/list", json!({})).await;
        assert!(!list["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "quick_command"));
        let (_, old) = request(path.clone(), "tools/call", json!({"name":"stick_status"})).await;
        assert_eq!(old["result"]["isError"], true);
        let turn = c.t.st.mcp.session.begin();
        let (_, fresh) = request(path.clone(), "tools/call", json!({"name":"stick_status"})).await;
        assert_eq!(fresh["result"]["isError"], false);
        let (_, wrong) = request(
            path.clone(),
            "tools/call",
            json!({"name":"stick_status","arguments":{"device_id":other.device_id}}),
        )
        .await;
        assert_eq!(wrong["result"]["isError"], true);
        drop(turn);
        let (_, stale) = request(path, "tools/call", json!({"name":"stick_status"})).await;
        assert_eq!(stale["result"]["isError"], true);
    }

    #[tokio::test]
    async fn mac_tools_and_quick_commands() {
        let mut c = C::new("mcp-mac").await;
        let st = c.t.st.clone();
        let ((text, err, _), _) = tokio::join!(
            c.call("open_url", json!({"url": "https://github.com/acme/web/pull/1"}), &[]),
            crate::approvals::approve_next(&st, "once")
        );
        assert!(!err && text == "opened github.com", "{text}");
        for bad in
            ["file:///etc/passwd", "javascript:alert(1)", "https://a b.com", "https://", "https://ok.com/\n--args"]
        {
            assert!(c.call("open_url", json!({"url": bad}), &[]).await.1, "{bad}");
        }
        for bad in ["Slack; rm -rf ~", "$(reboot)", "`x`"] {
            assert!(c.call("open_app", json!({"name": bad}), &[]).await.1, "{bad}");
        }
        let cmds = json!({"commands": [{"name": "PR", "phrases": ["pr {n}"], "open_url": "https://x.test/pull/{n}"}]});
        std::fs::write(c.t.st.paths.commands(), cmds.to_string()).unwrap();
        let st = c.t.st.clone();
        let ((text, err, _), _) = tokio::join!(
            c.call("quick_command", json!({"phrase": "PR 42"}), &[]),
            crate::approvals::approve_next(&st, "once")
        );
        assert!(!err && text == "Opened PR #42", "{text}");
        let (text, err, _) = c.call("quick_command", json!({"phrase": "make coffee"}), &[]).await;
        assert!(err && text.contains("no quick command"));
        let ran = c.t.ran.lock().unwrap().clone();
        assert_eq!(ran[0], crate::commands::Action::Open(vec!["https://github.com/acme/web/pull/1".into()]));
        assert_eq!(ran.len(), 2);
    }

    #[tokio::test]
    async fn speak_and_the_dashboard_status() {
        let mut c = C::new("mcp-speak").await;
        let v = Arc::new(crate::speak::tests::FakeVoice::default());
        *c.t.st.speaker.voice.lock().unwrap() = Arc::new(v.clone());
        let (text, err, _) = c.call("speak", json!({"text": "Build  is green."}), &[]).await;
        assert!(!err && text == "speaking on the stick", "{text}");
        for _ in 0..100 {
            if !v.played.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*v.played.lock().unwrap(), [vec!["Build is green.".to_string()]]);
        let ran: Arc<Mutex<usize>> = Arc::default();
        let r2 = ran.clone();
        *c.t.st.claude_runner.lock().unwrap() = Arc::new(move |_, _| {
            *r2.lock().unwrap() += 1;
            (false, "not added".into())
        });
        c.t.st.cfg.lock().unwrap().insert("claude_path".into(), json!("/fake/claude"));
        let get = |path: &str, method: &str, body: &str| {
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("host", "localhost:8670")
                .header("x-stick-token", c.t.st.token.clone())
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let resp = c.app.clone().oneshot(get("/api/mcp", "GET", "")).await.unwrap();
        let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["enabled"], true);
        assert_eq!(body["terminal"]["installed"], false);
        assert!(body["url"].as_str().unwrap().ends_with("/mcp"));
        let approval: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["approval"] == true)
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(approval, ["open_url", "open_app", "quick_command", "calendar_join"]);
        assert!(body["calls"].as_u64().unwrap() >= 1);
        let resp = c.app.clone().oneshot(get("/api/mcp/terminal/install", "POST", "{}")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let n = *ran.lock().unwrap();
        let resp =
            c.app.clone().oneshot(get("/api/mcp/terminal/install", "POST", r#"{"confirm":true}"#)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR); // the fake claude refuses
        assert!(*ran.lock().unwrap() > n);
    }

    #[test]
    fn the_voice_sessions_config_file() {
        let d = std::env::temp_dir().join(format!("stickybot-mcp-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = brain_config(&d, 8670, "TOK").unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["stick"]["url"], "http://127.0.0.1:8670/mcp");
        assert_eq!(v["mcpServers"]["stick"]["headers"]["Authorization"], "Bearer TOK");
        assert_eq!(v["mcpServers"]["stick"]["headers"]["X-Stick-Client"], "voice");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn terminal_install_runs_claude_mcp_add() {
        let ran: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let r2 = ran.clone();
        let runner: ClaudeRunner = Arc::new(move |_, args| {
            r2.lock().unwrap().push(args.to_vec());
            if args[1] == "get" { (false, "No MCP server found".into()) } else { (true, String::new()) }
        });
        let claude = std::path::Path::new("/fake/claude");
        let (ok, msg, shown_cmd) = terminal("install", Some(claude), 8670, "SECRET", &runner);
        assert!(ok && msg.contains("added"), "{msg}");
        let all = ran.lock().unwrap().clone();
        assert_eq!(all[1][..7], ["mcp", "add", "--transport", "http", "--scope", "user", "stick"]);
        assert!(all[1].contains(&"Authorization: Bearer SECRET".to_string()));
        assert!(all[1].contains(&"X-Stick-Cwd: ${PWD}".to_string()));
        assert!(!shown_cmd[0].contains("SECRET") && shown_cmd[0].contains("<token>"));
        let st = terminal_status(Some(claude), 8670, "SECRET", &runner);
        assert_eq!(st["installed"], false);
        assert!(terminal("install", None, 8670, "SECRET", &runner).1.contains("not found"));
    }
}
