//! StickyBot's dashboard and local API, served by axum, on top of the stick link.
//!
//! It serves the Python agent's own page (`mac-agent/stick_agent/dashboard.html` + `static/`), so
//! the two apps look the same; the API is ported one vertical slice at a time ([`api::PORTED`]).
//! Everything else answers 404, which the page already shows as "not available in this version".

pub mod api;
pub mod appctl;
pub mod approvals;
mod assistant;
pub mod brain;
pub mod brains;
mod buttons;
pub mod clips;
pub mod commands;
pub mod config;
pub mod connections;
pub mod devices;
pub mod evals;
pub mod events;
pub mod faces;
pub mod feed;
pub mod feedback;
pub mod firmware;
pub mod flasher;
pub mod github;
pub mod home;
pub mod hooks;
pub mod hosts;
pub mod hub;
pub mod ir;
pub mod keys;
pub mod local;
pub mod login;
pub mod logs;
pub mod mcp;
pub mod memory;
pub mod migrate;
pub mod net;
pub mod openrouter;
pub mod pet;
pub mod python_agent;
pub mod releases;
pub mod sandbox;
pub mod selfupdate;
pub mod setup;
pub mod speak;
pub mod speech;
pub mod switch;
pub mod sysrun;
pub mod talk;
pub mod tool_policy;
pub mod updates;
pub mod usb;
pub mod weather;
pub mod wmic;

use serde_json::{Map, Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use stick_link::{Backend, Link, LinkState, Target};

pub use config::DEFAULT_PORT;

/// How to start.
#[derive(Debug, Clone)]
pub struct Options {
    pub port: u16,
    pub home: PathBuf,
    /// a stick in memory instead of Bluetooth (demos, screenshots, UI work while the Python agent
    /// has the real stick)
    pub fake_stick: bool,
    /// the Python app's folder to import from (first start, Settings → Import); `None`: never
    /// (tests). `from_env` sets it (`$STICKYBOT_RS_IMPORT_FROM`, else `~/.stick-agent`).
    pub import_from: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self { port: DEFAULT_PORT, home: config::default_home(), fake_stick: false, import_from: None }
    }
}

impl Options {
    /// From `STICKYBOT_RS_PORT`, `STICKYBOT_RS_HOME`, `STICKYBOT_RS_FAKE_STICK=1`.
    pub fn from_env() -> Self {
        let mut o = Self::default();
        o.fake_stick = std::env::var("STICKYBOT_RS_FAKE_STICK").is_ok_and(|v| v == "1");
        o.import_from = migrate::default_source();
        o.port = o.start_port(python_port(), switch::listening_now);
        if let Some(p) = std::env::var("STICKYBOT_RS_PORT").ok().and_then(|p| p.parse().ok()) {
            o.port = p;
        }
        o
    }

    /// The port to serve: the Python app's (8660) once switched over — or right away on a Mac
    /// without the Python app (`switch::adopt_if_fresh`, first start only, not with the fake
    /// stick) — else 8670, next to it.
    pub fn start_port(&self, python_port: u16, listening: impl Fn(u16) -> bool) -> u16 {
        if !self.fake_stick {
            switch::adopt_if_fresh(&self.home, self.import_from.as_deref(), python_port, listening);
        }
        if switch::switched(&self.home) { switch::PORT } else { DEFAULT_PORT }
    }
}

/// The Python app's port (`$STICKYBOT_RS_PYTHON_PORT`, else 8660).
pub fn python_port() -> u16 {
    std::env::var("STICKYBOT_RS_PYTHON_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(python_agent::PORT)
}

/// Everything the API handlers share.
pub struct AppState {
    pub link: Link<Backend>,
    pub cfg: Mutex<Map<String, Value>>,
    pub paths: config::Paths,
    pub token: String,
    pub hub: hub::Hub,
    pub port: u16,
    pub started: f64,
    pub fake: bool,
    /// speech to text (the model download + its worker thread)
    pub speech: Arc<speech::Speech>,
    pub commands: Arc<commands::Store>,
    pub apps: Arc<commands::Apps>,
    /// runs quick commands' `open` / shell (tests swap it)
    runner: Arc<Mutex<commands::Runner>>,
    brain: Mutex<Arc<dyn talk::Brain>>,
    pub(crate) voice_owner: Mutex<Option<Arc<talk::Owner>>>,
    /// what the agent is doing beyond the link: `(state, detail)` while it listens, transcribes,
    /// thinks or works; `None` = idle
    activity: Mutex<Option<(String, String)>>,
    stats: Mutex<Map<String, Value>>,
    /// The last successful stick-destined brain reply `{"t", "text"}` for its Home card.
    pub last_reply: Mutex<Option<Value>>,
    /// the last answer the stick showed ("done"): what its "listen" reads (firmware 2.6.0)
    pub last_done: Mutex<String>,
    /// the full reply's id for the stick's reply view (talk.rs `tell_stick`)
    pub reply_id: std::sync::atomic::AtomicU64,
    /// the runtime, for the bye on quit (called from outside it)
    rt: OnceLock<tokio::runtime::Handle>,
    /// firmware update jobs (Bluetooth)
    pub jobs: firmware::Jobs,
    /// Claude Code permission prompts waiting on the stick
    pub approvals: Arc<approvals::Approvals>,
    /// how long a firmware update waits for things (tests shorten it)
    pub ota_timings: Mutex<firmware::UpdateTimings>,
    /// the wireless Wispr mic (the "<stick>-bt-mic" device and the stick's audio played into it)
    pub wmic: wmic::WirelessMic,
    /// the home card, weather, feed, events, GitHub watcher, pet (home.rs)
    pub home: Arc<home::Home>,
    /// the IR remote (firmware 2.5.0; `ir.rs`)
    pub ir: ir::Ir,
    /// release checks + firmware downloads (`updates.rs`)
    pub updates: Arc<updates::Updates>,
    /// the stick on USB: `@…` lines, the list with versions, flashing (`usb.rs`, `flasher.rs`).
    /// With the fake stick there's no USB at all (tests never open a real port).
    pub usb: Arc<usb::UsbSticks>,
    /// runs esptool for USB flashing (tests swap it: they never run the real one)
    esptool: Arc<Mutex<Arc<dyn flasher::Esptool>>>,
    /// how long a USB flash waits for the bootloader (tests shorten it)
    pub flash_timings: Mutex<flasher::FlashTimings>,
    /// the Python app's folder (read-only; see `migrate.rs`)
    pub import_from: Option<PathBuf>,
    /// reading replies aloud
    pub speaker: speak::Speaker,
    /// the stick tools (MCP): rate limit, calls
    pub mcp: mcp::McpState,
    /// Mac-wide MCP transport sessions and pending requests, independent of the default device.
    pub(crate) mcp_http: Arc<mcp::HttpState>,
    /// runs `claude mcp …` for terminal sessions (tests swap it)
    pub claude_runner: Arc<Mutex<mcp::ClaudeRunner>>,
    /// when a button was last pressed on the stick (`hub::now()` seconds)
    last_input: Mutex<Option<f64>>,
    /// the stick's sound settings as it last reported them (`{"on", "volume", …}`; the menu bar)
    sounds: Mutex<Option<Value>>,
    sound_request: tokio::sync::Mutex<()>,
    /// start at login (the menu bar app sets the real one)
    pub login_item: Arc<Mutex<Arc<dyn login::LoginItem>>>,
    /// API keys (the Keychain; in memory with the fake stick: tests never reach the Keychain)
    pub keys: Arc<keys::Keys>,
    /// face packages: the catalog, installs (`faces.rs`)
    pub faces: Arc<faces::Faces>,
    openrouter: OnceLock<openrouter::OpenRouterBrain>,
    /// the local assistant's downloads and model server: one per Mac (`local/`)
    pub local_runtime: Arc<local::runtime::Runtime>,
    pub local_model: Arc<local::llama::Llama>,
    local: OnceLock<local::LocalBrain>,
    /// the setup page, the components, restart / window (`setup.rs`); with the fake stick a
    /// pretend Mac (`sysrun::FakeSystem`: tests never run gh / claude or touch ~/.claude)
    pub setup: Arc<setup::Setup>,
    /// "Report an issue": the rate limit and the form poster (`feedback.rs`; fake: never posts)
    pub feedback: Arc<feedback::Feedback>,
    /// the Mac's Calendar, read-only (`connections/calendar.rs`); with the fake stick a made-up day:
    /// the real Calendar is never touched there
    pub calendar: Arc<connections::calendar::Calendar>,
    me: OnceLock<Weak<AppState>>,
    pub device_id: String,
    pub devices: Arc<devices::DeviceManager>,
    pub host: Arc<hosts::HostIdentity>,
    pub host_state: Mutex<Value>,
    backend: Backend,
    owner: Weak<AppState>,
    pub audio_owner: Arc<Mutex<Option<String>>>,
    workers: Mutex<Vec<tokio::task::AbortHandle>>,
}

impl AppState {
    pub fn new(opts: &Options, backend: Backend) -> Result<Arc<Self>, String> {
        Self::new_session(opts, backend, None, "primary".into(), None, Arc::new(commands::Apps::system()))
    }

    fn new_session(
        opts: &Options,
        backend: Backend,
        parent: Option<&Arc<Self>>,
        device_id: String,
        session_cfg: Option<Map<String, Value>>,
        apps: Arc<commands::Apps>,
    ) -> Result<Arc<Self>, String> {
        let paths = config::Paths::new(&opts.home)?;
        paths.ensure().map_err(|e| format!("{}: {e}", paths.home.display()))?;
        let token = paths.token_value().map_err(|e| format!("token: {e}"))?;
        let paths_home = paths.home.clone();
        let cfg = session_cfg.unwrap_or_else(|| config::load(&paths));
        let fake = backend.is_fake();
        let commands = commands::Store::new(paths.commands());
        if let Err(e) = commands.ensure() {
            log::warn!("{}: {e}", commands.path.display());
        }
        let started = hub::now();
        // the fake stick (tests, demos): no network, no gh, no processes counted
        let home = if fake {
            home::Home::new(
                &paths.home,
                Arc::new(net::FakeHttp::default()),
                Arc::new(github::FakeGh::default()),
                Arc::new(|| 0),
            )
        } else {
            home::Home::new(
                &paths.home,
                Arc::new(net::Ureq::default()),
                Arc::new(github::GhCli),
                Arc::new(home::claude_sessions),
            )
        };
        let host = if let Some(parent) = parent {
            parent.host.clone()
        } else {
            Arc::new(hosts::HostIdentity::load(&paths, fake)?)
        };
        let initial_state = cfg.get("device_states").and_then(|s| s.get(&device_id)).cloned().unwrap_or(Value::Null);
        let st = Arc::new(Self {
            link: Link::new(backend.clone()),
            cfg: Mutex::new(cfg),
            paths,
            token,
            hub: hub::Hub::default(),
            port: opts.port,
            started,
            fake,
            speech: parent.map(|p| p.speech.clone()).unwrap_or_else(|| Arc::new(speech::Speech::default())),
            commands: parent.map(|p| p.commands.clone()).unwrap_or_else(|| Arc::new(commands)),
            apps,
            runner: parent.map(|p| p.runner.clone()).unwrap_or_else(|| Arc::new(Mutex::new(commands::system_runner()))),
            brain: Mutex::new(Arc::new(talk::NoBrain)),
            voice_owner: Mutex::default(),
            activity: Mutex::new(None),
            stats: Mutex::new(
                json!({"requests": 0, "quick": 0, "claude": 0, "started": started})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            ),
            last_reply: Mutex::new(None),
            last_done: Mutex::new(String::new()),
            reply_id: std::sync::atomic::AtomicU64::new(0),
            rt: OnceLock::new(),
            jobs: firmware::Jobs::default(),
            approvals: parent.map(|p| p.approvals.clone()).unwrap_or_else(|| Arc::new(approvals::Approvals::default())),
            ota_timings: Mutex::new(firmware::UpdateTimings::default()),
            wmic: wmic::WirelessMic::new(),
            home: parent.map(|p| Arc::new(p.home.for_device())).unwrap_or_else(|| Arc::new(home)),
            ir: ir::Ir::default(),
            updates: parent.map(|p| p.updates.clone()).unwrap_or_else(|| Arc::new(updates::Updates::new(&paths_home))),
            usb: parent.map(|p| p.usb.clone()).unwrap_or_else(|| {
                Arc::new(if fake {
                    usb::UsbSticks::new(Arc::new(usb::FakeUsb::default()))
                } else {
                    usb::UsbSticks::default()
                })
            }),
            esptool: parent
                .map(|p| p.esptool.clone())
                .unwrap_or_else(|| Arc::new(Mutex::new(Arc::new(flasher::SystemEsptool)))),
            flash_timings: Mutex::new(flasher::FlashTimings::default()),
            import_from: parent.map(|p| p.import_from.clone()).unwrap_or_else(|| opts.import_from.clone()),
            speaker: speak::Speaker::default(),
            mcp: mcp::McpState::default(),
            mcp_http: parent.map(|p| p.mcp_http.clone()).unwrap_or_default(),
            claude_runner: parent
                .map(|p| p.claude_runner.clone())
                .unwrap_or_else(|| Arc::new(Mutex::new(mcp::system_claude_runner()))),
            last_input: Mutex::new(None),
            sounds: Mutex::new(None),
            sound_request: tokio::sync::Mutex::new(()),
            login_item: parent
                .map(|p| p.login_item.clone())
                .unwrap_or_else(|| Arc::new(Mutex::new(Arc::new(login::NoLoginItem)))),
            keys: parent.map(|p| p.keys.clone()).unwrap_or_else(|| {
                Arc::new(if fake {
                    keys::Keys::new(Arc::new(keys::MemoryStore::default()))
                } else {
                    keys::Keys::system()
                })
            }),
            faces: Arc::new(faces::Faces::new(fake)),
            openrouter: OnceLock::new(),
            local_runtime: parent.map(|p| p.local_runtime.clone()).unwrap_or_else(|| {
                let user = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
                Arc::new(local::runtime::Runtime::new(&paths_home, user))
            }),
            local_model: parent.map(|p| p.local_model.clone()).unwrap_or_default(),
            local: OnceLock::new(),
            setup: parent.map(|p| p.setup.clone()).unwrap_or_else(|| {
                Arc::new(setup::Setup::new(if fake {
                    Arc::new(sysrun::FakeSystem::new(&paths_home))
                } else {
                    Arc::new(sysrun::MacSystem)
                }))
            }),
            feedback: parent.map(|p| p.feedback.clone()).unwrap_or_else(|| Arc::new(feedback::Feedback::new(fake))),
            calendar: parent.map(|p| p.calendar.clone()).unwrap_or_else(|| {
                Arc::new(connections::calendar::Calendar::new(if fake {
                    Arc::new(macos_calendar::fake::FakeCalendar::sample(hub::now() as i64))
                } else {
                    macos_calendar::system()
                }))
            }),
            me: OnceLock::new(),
            devices: parent.map(|p| p.devices.clone()).unwrap_or_default(),
            host,
            host_state: Mutex::new(initial_state),
            backend,
            owner: parent.map(Arc::downgrade).unwrap_or_default(),
            device_id,
            audio_owner: parent.map(|p| p.audio_owner.clone()).unwrap_or_default(),
            workers: Mutex::new(Vec::new()),
        });
        let _ = st.me.set(Arc::downgrade(&st));
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let _ = st.rt.set(h);
        }
        st.hub.set_device(&st.device_id);
        let identity = st.host.clone();
        st.link.set_host(move || identity.wire());
        wmic::init(&st);
        let weak = Arc::downgrade(&st);
        if parent.is_none() {
            st.speech.on_change(move |p| {
                if let Some(st) = weak.upgrade() {
                    st.hub.emit("speech", p.to_json());
                }
            });
        }
        Ok(st)
    }

    /// Firmware bundles on this Mac, best first (`~/.stickybot-rs/firmware`, `$STICKYBOT_RS_FIRMWARE`).
    pub fn esptool(&self) -> Arc<dyn flasher::Esptool> {
        self.esptool.lock().unwrap().clone()
    }

    pub fn set_esptool(&self, t: Arc<dyn flasher::Esptool>) {
        *self.esptool.lock().unwrap() = t;
    }

    pub fn firmware(&self) -> Vec<Value> {
        let extra = std::env::var_os("STICKYBOT_RS_FIRMWARE").map(std::path::PathBuf::from);
        firmware::bundles(&firmware::firmware_root(&self.paths.home), extra.as_deref())
    }

    /// The OpenRouter brain (made on first use).
    pub fn openrouter(&self) -> openrouter::OpenRouterBrain {
        let me = self.me.get().cloned().unwrap_or_default();
        self.openrouter.get_or_init(|| openrouter::OpenRouterBrain::new(me)).clone()
    }

    /// The local brain (made on first use).
    pub fn local(&self) -> local::LocalBrain {
        let me = self.me.get().cloned().unwrap_or_default();
        self.local
            .get_or_init(|| local::LocalBrain::new(me, self.local_runtime.clone(), self.local_model.clone()))
            .clone()
    }

    pub fn runner(&self) -> commands::Runner {
        self.runner.lock().unwrap().clone()
    }

    pub fn set_runner(&self, r: commands::Runner) {
        *self.runner.lock().unwrap() = r;
    }

    pub fn brain(&self) -> Arc<dyn talk::Brain> {
        self.brain.lock().unwrap().clone()
    }

    pub fn set_brain(&self, b: Arc<dyn talk::Brain>) {
        *self.brain.lock().unwrap() = b;
    }

    /// The agent is busy with a talk / request (core.py `set_state`).
    pub fn set_activity(&self, state: &str, detail: &str) {
        *self.activity.lock().unwrap() = Some((state.to_string(), detail.to_string()));
        self.hub.emit("state", json!({"state": state, "detail": detail}));
    }

    /// Back to idle: the pill follows the link again.
    pub fn set_idle(&self) {
        *self.activity.lock().unwrap() = None;
        self.hub.emit("state", json!({"state": self.agent_state(), "detail": self.detail()}));
    }

    pub fn count(&self, what: &str) {
        let mut s = self.stats.lock().unwrap();
        let n = s.get(what).and_then(Value::as_u64).unwrap_or(0);
        s.insert(what.into(), json!(n + 1));
    }

    /// One line in `history.jsonl` (the Activity page).
    pub fn history(&self, entry: &Value) {
        use std::io::Write;
        let mut entry = entry.clone();
        if let Some(object) = entry.as_object_mut() {
            object.insert("device_id".into(), json!(self.device_id));
        } else {
            entry = json!({"device_id":self.device_id,"entry":entry});
        }
        let r = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.paths.history())
            .and_then(|mut f| writeln!(f, "{entry}"));
        if let Err(e) = r {
            log::warn!("history: {e}");
        }
    }

    /// The word hints for the speech model (config `stt_hints`).
    pub fn stt_hints(&self) -> Vec<String> {
        let cfg = self.cfg.lock().unwrap();
        match cfg.get("stt_hints").and_then(Value::as_array) {
            Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
            None => speech::DEFAULT_HINTS.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Gets the speech model if needed (progress as `speech` events), then loads it.
    pub fn spawn_speech(self: &Arc<Self>) {
        let st = self.clone();
        tokio::task::spawn_blocking(move || {
            let models = st.paths.models();
            let s2 = st.clone();
            match speech::ensure_model(&models, &speech::ModelSource::default(), &|p| s2.speech.set_phase(p)) {
                Ok(dir) => st.speech.start(speech::parakeet(&dir, &st.stt_hints())),
                Err(e) => {
                    log::error!("speech model: {e:#}");
                    st.speech.set_phase(speech::Phase::Failed(format!("{e:#}")));
                }
            }
        });
    }

    pub fn url(&self) -> String {
        format!("http://localhost:{}/", self.port)
    }

    pub fn stick(&self) -> Option<Target> {
        let cfg = self.cfg.lock().unwrap();
        cfg.get("stick").and_then(|s| serde_json::from_value(s.clone()).ok())
    }

    /// What the agent is doing, for the status pill: `ready` when the stick is connected
    /// (there's no speech model to wait for yet), else the link's state.
    pub fn agent_state(&self) -> String {
        if let Some((s, _)) = self.activity.lock().unwrap().as_ref() {
            return s.clone();
        }
        match self.link.state() {
            LinkState::Connected => "ready".into(),
            s => s.as_str().into(),
        }
    }

    /// The status line under the pill: why the link waits / searches, else what this app is.
    pub fn detail(&self) -> String {
        if let Some((_, d)) = self.activity.lock().unwrap().as_ref() {
            return d.clone();
        }
        match (self.fake, self.link.held_back(), self.link.reason()) {
            (true, _, _) => "Rust preview with a fake stick".to_string(),
            (false, Some(why), _) => format!("Waiting: {why}"),
            (false, None, Some(why)) => format!("Searching: {why}"),
            (false, None, None) => "Rust preview".to_string(),
        }
    }

    /// Quit / Ctrl-C: nothing left behind (the wireless mic's device and tap outlive the process
    /// otherwise). Blocking; call it outside the runtime's worker threads.
    pub fn shutdown(&self) {
        if self.owner.upgrade().is_none() {
            for child in self.devices.all() {
                if child.device_id != self.device_id {
                    child.bye_blocking(std::time::Duration::from_millis(1500));
                    wmic::shutdown(&child);
                }
            }
        }
        self.bye_blocking(std::time::Duration::from_millis(1500));
        wmic::shutdown(self);
        if self.owner.upgrade().is_none() {
            // the model server and agents: kill_on_drop doesn't run on process::exit
            local::shutdown(self.local_runtime.root());
        }
    }

    /// Quitting: tells the stick ("Agent offline" at once instead of after 25 s). Waits at most
    /// `timeout`; on a runtime worker thread it only starts it (blocking there would stall it).
    pub fn bye_blocking(&self, timeout: std::time::Duration) -> bool {
        let Some(h) = self.rt.get() else { return false };
        if !self.link.connected() {
            return false;
        }
        let link = self.link.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        h.spawn(async move {
            let _ = tx.send(link.bye().await);
        });
        if tokio::runtime::Handle::try_current().is_ok() {
            return true;
        }
        rx.recv_timeout(timeout).unwrap_or(false)
    }

    /// `GET /api/status`: the Python shape, with what isn't ported left empty (the pages cope).
    pub fn status(&self) -> Value {
        // the brain and the wireless mic read the settings themselves: ask them before taking the lock
        let brain = self.brain();
        let (brain_status, busy) = (brain.status(), brain.busy());
        let wireless_mic = wmic::status(self);
        let cfg = self.cfg.lock().unwrap();
        json!({
            "state": self.agent_state(),
            "detail": self.detail(),
            "held_back": self.link.held_back(),
            "link": self.link.state().as_str(),
            "stick": cfg.get("stick").cloned().unwrap_or(Value::Null),
            "stt_ready": self.speech.ready(),
            "speech": self.speech.phase().to_json(),
            "busy": busy,
            "mtu": self.link.mtu(),
            "stats": Value::Object(self.stats.lock().unwrap().clone()),
            "prompts": self.approvals.list_for(&self.device_id),
            "asks": self.approvals.asks_for(&self.device_id),
            "mcp": cfg.get("mcp_server").cloned().unwrap_or(json!(true)),
            "model": cfg.get("model").cloned().unwrap_or(Value::Null),
            "weather": self.home.weather.lock().unwrap().now.clone(),
            "github": self.home.github_status(),
            "stick_approvals": cfg.get("stick_approvals").cloned().unwrap_or(json!(true)),
            "wireless_mic": wireless_mic,
            "update": self.updates.status(&cfg, false),
            "brain": brain_status,
            "app": {"name": self.app_name(), "window": true, "rust": true, "fake_stick": self.fake},
        })
    }

    /// A button press or a gesture on the stick (for the stick tools' `stick_status`).
    pub fn pressed(&self) {
        *self.last_input.lock().unwrap() = Some(hub::now());
    }

    pub fn last_input(&self) -> Option<f64> {
        *self.last_input.lock().unwrap()
    }

    /// The stick's sound settings as it last reported them (core.py `agent.sounds`), `None` until
    /// it has (asked on every connect).
    pub fn sounds(&self) -> Option<Value> {
        self.sounds.lock().unwrap().clone()
    }

    /// A sound report from the stick: kept, and the pages told.
    fn sounds_seen(&self, s: &Value) {
        *self.sounds.lock().unwrap() = Some(s.clone());
        self.hub.emit("sounds", json!({"sounds": s}));
    }

    /// Sends `{"get":1}` / `{"set":{event: tune}}` / `{"play": name}` / `{"on"}` / `{"volume"}` to
    /// the stick and waits up to 3 s for its report (core.py `sound`) -> its sound settings.
    pub async fn sound(&self, payload: Value) -> Option<Value> {
        // Sound replies have no request ID. Match one write/read at a time per stick.
        let _request = self.sound_request.lock().await;
        let mut rx = self.link.messages();
        if !self.link.send(&stick_link::proto::sound(payload)).await {
            return None;
        }
        let s = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                match rx.recv().await {
                    Ok(m) => {
                        if let Some(s) = stick_link::proto::sounds_report(&m) {
                            return Some(s.clone());
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()?;
        self.sounds_seen(&s);
        Some(s)
    }

    /// Permission prompts waiting on the stick (the menu bar's "Waiting for approval (n)").
    pub fn prompts_waiting(&self) -> usize {
        self.approvals.list_for(&self.device_id).as_array().map_or(0, Vec::len)
    }

    /// "StickyBot" once this app has taken the Python app's place (port 8660), else
    /// "StickyBot (Rust)" (the two run side by side).
    pub fn app_name(&self) -> &'static str {
        app_name(self.port)
    }

    /// Takes over the Python app's settings (see `migrate.rs`) and applies them to the running app.
    pub fn import_python(&self, mode: migrate::Mode) -> Result<migrate::Report, String> {
        if let Some(root) = self.owner.upgrade() {
            return root.import_python(mode);
        }
        let from = self.import_from.clone().ok_or("no StickyBot (Python) folder to import from")?;
        let sounds = clips::sounds_dir(&self.paths.home);
        let config_guard = self.cfg.lock().unwrap();
        let r = migrate::import(&from, &self.paths, &sounds, mode);
        drop(config_guard);
        match &r {
            Ok(r) => {
                log::info!("imported from {}: {}", from.display(), r.imported.join("; "));
                self.home.reload(&self.paths.home);
                if !r.skipped.is_empty() {
                    log::info!("not imported: {}", r.skipped.join("; "));
                }
                if !r.config.is_empty()
                    && let Err(e) = self.update_config(r.config.clone())
                {
                    log::warn!("import: {e}");
                }
            }
            Err(e) if mode == migrate::Mode::FirstRun => log::info!("nothing to import: {e}"),
            Err(e) => log::warn!("import: {e}"),
        }
        r
    }

    /// Settings changed (PUT /api/config): save, tell the pages, follow a new stick.
    pub fn update_config(&self, changes: Map<String, Value>) -> Result<Map<String, Value>, String> {
        if changes.contains_key("assistant_folders") {
            return Err("Use Assistant folder settings".into());
        }
        if let Some(root) = self.owner.upgrade() {
            return self.devices.update_session(&root, self, changes);
        }
        let stick_changed;
        let hints_changed;
        let changed_keys: Map<String, Value> = changes.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let snapshot = {
            let mut cfg = self.cfg.lock().unwrap();
            stick_changed = changes.get("stick").is_some_and(|s| cfg.get("stick") != Some(s));
            hints_changed = changes.get("stt_hints").is_some_and(|s| cfg.get("stt_hints") != Some(s));
            let changes = connections::merge_changes(&cfg, changes);
            cfg.extend(changes);
            config::save(&self.paths, &cfg).map_err(|e| format!("couldn't save the settings: {e}"))?;
            cfg.clone()
        };
        if changed_keys.contains_key("brain") {
            self.brain().switched(); // the old brain forgets (Claude's session stops)
        }
        if stick_changed {
            self.link.set_target(self.stick());
        }
        let dir = self.paths.models().join(speech::MODEL_NAME);
        if hints_changed && self.speech.ready() && speech::model_ready(&dir) {
            log::info!("word hints changed: reloading the speech model");
            self.speech.start(speech::parakeet(&dir, &self.stt_hints()));
        }
        if let Some(st) = self.me.get().and_then(Weak::upgrade) {
            wmic::config_changed(&st, &changed_keys);
            home::config_changed(&st, &changed_keys);
            connections::config_changed(&st, &changed_keys);
        }
        self.devices.refresh_children(&snapshot);
        self.hub.emit("config", json!({"config": snapshot}));
        Ok(snapshot)
    }
}

/// How long start-up waits for its port: a restart's old process (or the Python app quitting) may
/// still hold it for a moment.
pub const BIND_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Listens on 127.0.0.1:`port`, trying again for up to `wait` while it's taken.
pub async fn bind(port: u16, wait: std::time::Duration) -> Result<tokio::net::TcpListener, String> {
    let until = tokio::time::Instant::now() + wait;
    loop {
        match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => return Ok(l),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && tokio::time::Instant::now() < until => {
                log::warn!("port {port} is taken; trying again");
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            Err(e) => {
                let who = if port == switch::PORT {
                    " (is StickyBot (Python) running? see desktop/SWITCHOVER.md)"
                } else {
                    ""
                };
                return Err(format!("can't listen on 127.0.0.1:{port}: {e}{who}"));
            }
        }
    }
}

/// The name to show for an app serving on `port` (see [`AppState::app_name`]).
pub fn app_name(port: u16) -> &'static str {
    if port == switch::PORT { "StickyBot" } else { "StickyBot (Rust)" }
}

/// A running server.
pub struct Running {
    pub state: Arc<AppState>,
    pub addr: SocketAddr,
}

/// Binds 127.0.0.1:`port`, starts the link (only if a stick was picked in *this* app's settings)
/// and serves the dashboard. Needs a tokio runtime.
pub async fn start(opts: Options) -> Result<Running, String> {
    let backend = if opts.fake_stick { Backend::Fake(stick_link::fake::FakeStick::new()) } else { Backend::system() };
    let state = AppState::new(&opts, backend)?;
    if !state.fake && migrate::first_run(&state.paths) {
        let _ = state.import_python(migrate::Mode::FirstRun);
    }
    ir::ensure_voice_commands(&state); // the TV phrases, once (2.5.0); before the fake stick's pick
    if state.fake && state.stick().is_none() {
        // the fake stick is "picked" so the pages show a connected stick right away (not saved)
        state.cfg.lock().unwrap().insert("stick".into(), json!({"address": "FAKE", "name": "StickyBot (fake)"}));
    }
    let listener = bind(opts.port, BIND_WAIT).await?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let weak = Arc::downgrade(&state);
    let cfg: brain::Config =
        Arc::new(move || weak.upgrade().map(|s| s.cfg.lock().unwrap().clone()).unwrap_or_else(config::defaults));
    let claude = brain::ClaudeBrain::new(cfg, state.paths.home.join("workspace"));
    let (home, port, token) = (state.paths.home.clone(), addr.port(), state.mcp.voice_token.clone());
    claude.set_tool_session(state.mcp.session.clone());
    claude.set_mcp(move || mcp::brain_config_device(&home, port, &token, "primary"));
    let or = Arc::new(state.openrouter());
    if !state.fake {
        // a crash or a hard quit can leave the model server running and agent folders behind
        let root = state.local_runtime.root().to_path_buf();
        tokio::task::spawn_blocking(move || local::shutdown(&root));
    }
    let local = Arc::new(state.local());
    state.set_brain(Arc::new(brains::Brains::new(Arc::new(claude), or, local, Arc::downgrade(&state))));
    let weak = Arc::downgrade(&state);
    logs::set_live(Some(Box::new(move |text| {
        if let Some(st) = weak.upgrade() {
            st.hub.emit("log", json!({"text": text}));
        }
    })));
    spawn_link_watcher(state.clone());
    ir::spawn(state.clone());
    talk::spawn(state.clone());
    updates::spawn(state.clone());
    wmic::spawn(state.clone());
    home::spawn(state.clone());
    connections::spawn(state.clone());
    tokio::spawn(wmic::startup(state.clone())); // left-overs of a crashed run, then the tap check
    if !state.fake {
        wmic::install_crash_cleanup(&state); // a crash / SIGTERM removes the device on the way out
    }
    if std::env::var("STICKYBOT_RS_NO_STT").as_deref() != Ok("1") {
        state.spawn_speech();
    }
    if !state.fake
        && !switch::switched(&state.paths.home)
        && std::env::var("STICKYBOT_RS_ALLOW_SHARED").as_deref() != Ok("1")
    {
        let port = python_port();
        let weak = Arc::downgrade(&state);
        state.link.set_gate(Arc::new(move || {
            Box::pin(python_agent::check_target(port, weak.upgrade().and_then(|s| s.stick()).map(|s| s.address)))
        }));
    }
    state.link.spawn();
    state.link.set_target(state.stick());
    state.devices.init(&state)?;
    if state.cfg.lock().unwrap().get("primary_paused") == Some(&json!(true)) {
        state.link.pause(true);
    }
    let app = api::router(state.clone());
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            log::error!("dashboard server stopped: {e}");
        }
    });
    log::info!("dashboard on {}", state.url());
    Ok(Running { state, addr })
}

/// Only device-owned workers. The root startup owns pollers, credentials and the speech model.
fn start_device_session(state: Arc<AppState>) {
    if !state.fake {
        let weak = Arc::downgrade(&state);
        let cfg: brain::Config =
            Arc::new(move || weak.upgrade().map(|s| s.cfg.lock().unwrap().clone()).unwrap_or_default());
        let claude = brain::ClaudeBrain::new(cfg, state.paths.home.join("workspaces").join(&state.device_id));
        let (home, port, token, id) =
            (state.paths.home.clone(), state.port, state.mcp.voice_token.clone(), state.device_id.clone());
        claude.set_tool_session(state.mcp.session.clone());
        claude.set_mcp(move || mcp::brain_config_device(&home, port, &token, &id));
        state.set_brain(Arc::new(brains::Brains::new(
            Arc::new(claude),
            Arc::new(state.openrouter()),
            Arc::new(state.local()),
            Arc::downgrade(&state),
        )));
    }
    let mut workers = spawn_link_watcher(state.clone());
    workers.push(ir::spawn(state.clone()).abort_handle());
    workers.push(talk::spawn(state.clone()).abort_handle());
    workers.push(wmic::spawn(state.clone()).abort_handle());
    workers.push(home::spawn_observer(state.clone()).abort_handle());
    if !state.fake
        && !switch::switched(&state.paths.home)
        && std::env::var("STICKYBOT_RS_ALLOW_SHARED").as_deref() != Ok("1")
    {
        let weak = Arc::downgrade(&state);
        let port = python_port();
        state.link.set_gate(Arc::new(move || {
            Box::pin(python_agent::check_target(port, weak.upgrade().and_then(|s| s.stick()).map(|s| s.address)))
        }));
    }
    workers.push(state.link.spawn().abort_handle());
    *state.workers.lock().unwrap() = workers;
    state.link.set_target(state.stick());
}

/// Link changes become `link` + `state` events (the pill, Overview), like core.py `_on_link`.
fn spawn_link_watcher(state: Arc<AppState>) -> Vec<tokio::task::AbortHandle> {
    let mut w = state.link.watch_state();
    let mut why = state.link.watch_reason();
    let mut msgs = state.link.messages();
    let st = state.clone();
    let first = tokio::spawn(async move {
        let mut last = None;
        loop {
            let s = *w.borrow_and_update();
            why.borrow_and_update();
            if last != Some(s) {
                st.hub.emit("link", json!({"state": s.as_str()}));
                if s != LinkState::Connected {
                    *st.sounds.lock().unwrap() = None;
                }
                if s == LinkState::Connected {
                    st.brain().prewarm(); // Claude Code ready before the first request (if picked)
                    let st2 = st.clone();
                    tokio::spawn(async move { st2.sound(json!({"get": 1})).await }); // the menu bar's volume / sounds
                }
                last = Some(s);
            }
            st.hub.emit("state", json!({"state": st.agent_state(), "detail": st.detail()}));
            tokio::select! {
                r = w.changed() => if r.is_err() { return; },
                r = why.changed() => if r.is_err() { return; },
            }
        }
    });
    let second = tokio::spawn(async move {
        loop {
            match msgs.recv().await {
                Ok(m) => {
                    if m["evt"] == "proto" && m["reply"]["board"].is_string() {
                        let mut hosts = state.host_state.lock().unwrap();
                        if !hosts.is_object() {
                            *hosts = json!({});
                        }
                        for key in ["deviceId", "board", "multiHost", "maxHosts", "battery", "bat", "fw", "name"] {
                            if !m["reply"][key].is_null() {
                                hosts[key] = m["reply"][key].clone();
                            }
                        }
                        drop(hosts);
                        state.devices.note_identity(&state, &m["reply"]);
                    }
                    if m["evt"] == "hosts" {
                        let mut hosts = state.host_state.lock().unwrap();
                        let mut merged = hosts.as_object().cloned().unwrap_or_default();
                        if let Some(incoming) = m.as_object() {
                            merged.extend(incoming.clone());
                        }
                        *hosts = json!(merged);
                        drop(hosts);
                        state.devices.note_identity(&state, &m);
                        state.hub.emit("hosts", m);
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
    vec![first.abort_handle(), second.abort_handle()]
}

#[cfg(test)]
mod name_tests {
    #[test]
    fn the_name_says_rust_only_next_to_the_python_app() {
        assert_eq!(super::app_name(8670), "StickyBot (Rust)");
        assert_eq!(super::app_name(super::switch::PORT), "StickyBot");
    }

    /// A fresh Mac: no Python app folder, nothing on 8660 -> StickyBot on 8660 from the first start.
    /// With the Python app (its folder, or it running): side by side on 8670 as before.
    #[tokio::test]
    async fn the_port_on_a_fresh_mac_and_next_to_the_python_app() {
        let root = std::env::temp_dir().join(format!("stickybot-startport-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let opts = |name: &str, fake| super::Options {
            port: 0,
            home: root.join(name).join(".stickybot-rs"),
            fake_stick: fake,
            import_from: Some(root.join(name).join(".stick-agent")),
        };

        let fresh = opts("fresh", false);
        assert_eq!(fresh.start_port(8660, |_| false), super::switch::PORT);
        assert!(super::switch::fresh(&fresh.home));
        let st = super::AppState::new(
            &super::Options { port: 8660, ..fresh.clone() },
            stick_link::Backend::Fake(stick_link::fake::FakeStick::new()),
        )
        .unwrap();
        assert_eq!(st.app_name(), "StickyBot");
        assert!(!st.token.is_empty()); // its own token: there's no Python one
        // the next start: still StickyBot (the marker), the check isn't asked again
        assert_eq!(fresh.start_port(8660, |_| panic!("not asked once switched")), super::switch::PORT);

        let with_python = opts("python", false);
        std::fs::create_dir_all(with_python.import_from.as_ref().unwrap()).unwrap();
        assert_eq!(with_python.start_port(8660, |_| false), super::DEFAULT_PORT);
        assert!(!super::switch::switched(&with_python.home));

        let python_running = opts("running", false);
        assert_eq!(python_running.start_port(8660, |_| true), super::DEFAULT_PORT);
        assert!(!super::switch::switched(&python_running.home));

        // the fake stick (demos) never takes the place
        let demo = opts("demo", true);
        assert_eq!(demo.start_port(8660, |_| false), super::DEFAULT_PORT);
        assert!(!super::switch::switched(&demo.home));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn start_up_waits_a_moment_for_its_port() {
        use std::time::Duration;
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        let e = super::bind(port, Duration::ZERO).await.unwrap_err();
        assert!(e.contains(&format!("127.0.0.1:{port}")), "{e}");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        assert!(super::bind(port, Duration::from_secs(5)).await.is_ok());
    }
}
