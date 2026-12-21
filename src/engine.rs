//! Zest's audio engine: Spotify Soloist, Spotify's official headless player.
//!
//! Zest starts `soloist` in the background as a Spotify Connect speaker named
//! "Zest (<hostname>)", drives it over its local WebSocket API and turns its
//! events into [`Playback`] updates for the UI. Soloist must be downloaded by
//! the user from Spotify (it may not be redistributed).

use crate::api::{Item, Kind, Playback};
use crate::backend::{Ev, UiLink};
use anyhow::{anyhow, bail, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

pub const DOWNLOAD_PAGE: &str = "https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates";
pub const KEY_PAGE: &str = "https://developer.spotify.com/dashboard/soloist";

#[derive(Clone, Debug, PartialEq)]
pub enum EngineState {
    Starting,
    /// `soloist` isn't installed.
    Missing,
    /// Soloist needs the user's Soloist API key. `rejected`: Spotify refused
    /// the key that was saved.
    NeedKey { rejected: bool },
    /// Running, but not signed in to Spotify yet (one-time pairing).
    NeedPairing { name: String },
    Ready { name: String },
    /// The 90-day Soloist build expired.
    Expired,
    Failed(String),
}

#[derive(Default, Clone)]
struct Snap {
    status: String,
    item: Option<Item>,
    position_ms: u64,
    timestamp_ms: u64,
    speed: f64,
    volume: Option<u8>,
    is_active: bool,
}

pub struct Engine {
    pub name: String,
    ui: UiLink,
    ws_tx: Mutex<Option<UnboundedSender<String>>>,
    state: Mutex<EngineState>,
    snap: Mutex<Snap>,
    logged_in: AtomicBool,
    restart: Notify,
    shutdown: AtomicBool,
    pid: Mutex<Option<u32>>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("soloist")
}

fn log_path() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("zest").join("soloist.log")
}

/// Where the `soloist` executable is, if installed.
pub fn find_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ZEST_SOLOIST").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let mut cands: Vec<PathBuf> = vec![];
    if let Some(h) = dirs::home_dir() {
        cands.push(h.join(".local/bin/soloist"));
        cands.push(h.join(".local/share/zest/soloist"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        cands.extend(std::env::split_paths(&path).map(|d| d.join("soloist")));
    }
    cands.into_iter().find(|p| p.is_file())
}

pub fn device_name() -> String {
    let host = std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
    if host.is_empty() {
        "Zest".into()
    } else {
        format!("Zest ({host})")
    }
}

impl Engine {
    pub fn start(ui: UiLink) -> Arc<Engine> {
        let e = Arc::new(Engine {
            name: device_name(),
            ui,
            ws_tx: Mutex::new(None),
            state: Mutex::new(EngineState::Starting),
            snap: Mutex::new(Snap::default()),
            logged_in: AtomicBool::new(false),
            restart: Notify::new(),
            shutdown: AtomicBool::new(false),
            pid: Mutex::new(None),
        });
        tokio::spawn(e.clone().supervise());
        e
    }

    pub fn is_ready(&self) -> bool {
        self.logged_in.load(Ordering::Relaxed) && self.ws_tx.lock().unwrap().is_some()
    }

    pub fn state(&self) -> EngineState {
        self.state.lock().unwrap().clone()
    }

    /// Try again now (after installing Soloist, saving a key, …).
    pub fn retry(&self) {
        self.restart.notify_one();
    }

    /// Stop the running Soloist (e.g. before saving a new key) and wait for it.
    pub async fn stop_running(&self) {
        let pid = *self.pid.lock().unwrap();
        if let Some(pid) = pid {
            let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
            for _ in 0..60 {
                if self.pid.lock().unwrap().is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }

    /// Stop Soloist gracefully (Zest is closing).
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(pid) = *self.pid.lock().unwrap() {
            let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
        }
    }

    /// Send a WebSocket command, e.g. `command("pause", json!({}))`.
    pub fn command(&self, name: &str, mut args: Value) -> Result<()> {
        let tx = self.ws_tx.lock().unwrap().clone().ok_or_else(|| anyhow!(NotReady))?;
        if !self.logged_in.load(Ordering::Relaxed) && name != "get_auth_state" {
            bail!(NotReady);
        }
        if !args.is_object() {
            args = json!({});
        }
        args["type"] = json!("command");
        args["command"] = json!(name);
        tx.send(args.to_string()).map_err(|_| anyhow!(NotReady))
    }

    fn set_state(&self, s: EngineState) {
        let changed = {
            let mut cur = self.state.lock().unwrap();
            let changed = *cur != s;
            *cur = s.clone();
            changed
        };
        if changed {
            self.ui.send(Ev::Engine(s));
        }
    }

    async fn supervise(self: Arc<Self>) {
        let mut failures = 0u32;
        loop {
            if self.shutdown.load(Ordering::Relaxed) {
                return;
            }
            let wait_for_user = match self.run_once().await {
                Ok(()) => {
                    failures = 0;
                    false
                }
                Err(e) => {
                    let s = self.state();
                    match s {
                        EngineState::Missing | EngineState::NeedKey { .. } | EngineState::Expired => true,
                        _ => {
                            failures += 1;
                            log::warn!("Soloist stopped: {e:#}");
                            self.set_state(EngineState::Failed(format!("{e:#}")));
                            failures >= 5
                        }
                    }
                }
            };
            *self.ws_tx.lock().unwrap() = None;
            *self.pid.lock().unwrap() = None;
            self.logged_in.store(false, Ordering::Relaxed);
            if self.shutdown.load(Ordering::Relaxed) {
                return;
            }
            if wait_for_user {
                // Until the user fixes something and presses "Check again".
                self.restart.notified().await;
                failures = 0;
            } else {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3 * failures.max(1) as u64)) => {}
                    _ = self.restart.notified() => {}
                }
            }
            self.set_state(EngineState::Starting);
        }
    }

    /// Start (or attach to) Soloist and pump its events until it stops.
    async fn run_once(self: &Arc<Self>) -> Result<()> {
        let dir = data_dir();
        // Attach to a Soloist that's already running (e.g. left over from a crash).
        if let Some(port) = running_instance_port(&dir) {
            log::info!("attaching to running Soloist on port {port}");
            return self.pump(port, None).await;
        }
        let Some(bin) = find_binary() else {
            self.set_state(EngineState::Missing);
            bail!("soloist not installed");
        };
        let _ = std::fs::remove_file(dir.join("ws.port"));
        let started = SystemTime::now();
        let mut child = tokio::process::Command::new(&bin)
            .args(["-n", &self.name, "-w", "127.0.0.1:0", "-z", "1024"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        *self.pid.lock().unwrap() = child.id();

        // Watch Soloist's log for things the user must act on.
        let need_key = Arc::new(AtomicBool::new(false));
        let expired = Arc::new(AtomicBool::new(false));
        let logf = Arc::new(Mutex::new(
            std::fs::create_dir_all(log_path().parent().unwrap())
                .and_then(|_| std::fs::File::create(log_path()))
                .ok(),
        ));
        for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
                       child.stderr.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>)]
            .into_iter()
            .flatten()
        {
            let (need_key, expired, logf, me) = (need_key.clone(), expired.clone(), logf.clone(), self.clone());
            tokio::spawn(async move {
                let mut lines = BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(f) = logf.lock().unwrap().as_mut() {
                        use std::io::Write;
                        let _ = writeln!(f, "{line}");
                    }
                    let l = line.to_lowercase();
                    if l.contains("api key") && (l.contains("incomplete") || l.contains("invalid") || l.contains("revoked")) {
                        need_key.store(true, Ordering::Relaxed);
                    }
                    if l.contains("expired") {
                        expired.store(true, Ordering::Relaxed);
                    }
                    if l.contains("login failed") {
                        // Pairing reached Spotify, which refused the Soloist key.
                        need_key.store(true, Ordering::Relaxed);
                        me.set_state(EngineState::NeedKey { rejected: true });
                        me.ui.send(Ev::Log(
                            "Spotify rejected the Soloist key while signing in Zest's player.".into(),
                        ));
                    }
                    if let Some(days) = l.split("client expires in ").nth(1) {
                        let days = days.split_whitespace().next().unwrap_or("").to_string();
                        if days.parse::<u32>().is_ok_and(|d| d <= 14) {
                            me.ui.send(Ev::Log(format!(
                                "Zest's player (Spotify Soloist) expires in {days} days. Download the latest build soon."
                            )));
                        }
                    }
                }
            });
        }

        // Wait for Soloist to publish its WebSocket port.
        let mut port = None;
        for _ in 0..60 {
            if let Some(st) = child.try_wait()? {
                return Err(self.classify_exit(st.code(), &need_key, &expired));
            }
            if let Some(p) = read_port(&dir, Some(started)) {
                port = Some(p);
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let Some(port) = port else {
            let _ = child.kill().await;
            bail!("Soloist didn't open its control port");
        };
        let res = self.pump(port, Some(&mut child)).await;
        if self.shutdown.load(Ordering::Relaxed) {
            return Ok(());
        }
        // Give it a moment to exit and report why.
        match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
            Ok(Ok(st)) => Err(self.classify_exit(st.code(), &need_key, &expired)),
            _ => {
                let _ = child.kill().await;
                res
            }
        }
    }

    fn classify_exit(&self, code: Option<i32>, need_key: &AtomicBool, expired: &AtomicBool) -> anyhow::Error {
        if code == Some(10) || expired.load(Ordering::Relaxed) {
            self.set_state(EngineState::Expired);
            anyhow!("Soloist build expired")
        } else if need_key.load(Ordering::Relaxed) {
            let rejected = matches!(self.state(), EngineState::NeedKey { rejected: true });
            self.set_state(EngineState::NeedKey { rejected });
            anyhow!("Soloist API key missing")
        } else {
            anyhow!("Soloist exited (code {code:?}); see {}", log_path().display())
        }
    }

    /// Connect to the WebSocket and translate events until it closes.
    async fn pump(self: &Arc<Self>, port: u16, mut child: Option<&mut tokio::process::Child>) -> Result<()> {
        let mut conn = None;
        for _ in 0..20 {
            match tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}")).await {
                Ok((ws, _)) => {
                    conn = Some(ws);
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
        let ws = conn.ok_or_else(|| anyhow!("couldn't connect to Soloist on port {port}"))?;
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        *self.ws_tx.lock().unwrap() = Some(tx.clone());
        let _ = tx.send(json!({"type": "command", "command": "get_auth_state"}).to_string());

        loop {
            let exited = async {
                match child.as_mut() {
                    Some(c) => {
                        let _ = c.wait().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                out = rx.recv() => {
                    let Some(out) = out else { break };
                    if sink.send(Message::text(out)).await.is_err() {
                        break;
                    }
                }
                msg = stream.next() => match msg {
                    Some(Ok(Message::Text(t))) => {
                        if let Ok(v) = serde_json::from_str::<Value>(t.as_str()) {
                            self.on_event(&v, &tx);
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                },
                _ = exited => break,
            }
        }
        *self.ws_tx.lock().unwrap() = None;
        self.logged_in.store(false, Ordering::Relaxed);
        bail!("Soloist connection closed")
    }

    fn on_event(&self, v: &Value, tx: &UnboundedSender<String>) {
        let ty = v["type"].as_str().unwrap_or_default();
        let mut emit = false;
        match ty {
            "auth_state" => {
                let logged_in = v["logged_in"].as_bool().unwrap_or(false);
                let was = self.logged_in.swap(logged_in, Ordering::Relaxed);
                self.snap.lock().unwrap().is_active = v["is_active"].as_bool().unwrap_or(false);
                self.set_state(if logged_in {
                    EngineState::Ready { name: self.name.clone() }
                } else {
                    EngineState::NeedPairing { name: self.name.clone() }
                });
                if logged_in && !was {
                    let _ = tx.send(json!({"type": "command", "command": "get_state"}).to_string());
                }
            }
            "playback_state" => {
                let mut s = self.snap.lock().unwrap();
                s.status = v["status"].as_str().unwrap_or_default().to_string();
                s.item = entity_to_item(&v["item"]);
                set_position(&mut s, &v["position"]);
                s.volume = v["volume"].as_u64().map(|x| x.min(100) as u8).or(s.volume);
                if let Some(a) = v["is_active"].as_bool() {
                    s.is_active = a;
                }
                emit = true;
            }
            "track_changed" => {
                self.snap.lock().unwrap().item = entity_to_item(&v["item"]);
                emit = true;
            }
            "playback_changed" => {
                self.snap.lock().unwrap().status = v["status"].as_str().unwrap_or_default().to_string();
                emit = true;
            }
            "position_sync" => {
                set_position(&mut self.snap.lock().unwrap(), &v["position"]);
                emit = true;
            }
            "volume_changed" => {
                self.snap.lock().unwrap().volume = v["volume"].as_u64().map(|x| x.min(100) as u8);
                emit = true;
            }
            "device_changed" => {
                self.snap.lock().unwrap().is_active = v["is_active"].as_bool().unwrap_or(false);
                emit = true;
            }
            "error" => {
                let msg = v["message"].as_str().unwrap_or("unknown error");
                log::warn!("Soloist error: {msg}");
                if msg.contains("authentication") {
                    let _ = tx.send(json!({"type": "command", "command": "get_auth_state"}).to_string());
                } else {
                    self.ui.send(Ev::Log(format!("Zest's player: {msg}")));
                }
            }
            _ => {}
        }
        if emit {
            let s = self.snap.lock().unwrap().clone();
            if s.is_active || s.item.is_some() {
                self.ui.send(Ev::Playback(snap_to_playback(&s)));
            }
        }
    }
}

#[derive(Debug)]
pub struct NotReady;
impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Zest's player isn't signed in yet. Follow the steps in the yellow banner.")
    }
}
impl std::error::Error for NotReady {}

fn set_position(s: &mut Snap, p: &Value) {
    if p.is_object() {
        s.position_ms = p["position_ms"].as_u64().unwrap_or(0);
        s.timestamp_ms = p["timestamp_ms"].as_u64().unwrap_or_else(now_ms);
        s.speed = p["speed"].as_f64().unwrap_or(1.0);
    }
}

fn snap_to_playback(s: &Snap) -> Option<Playback> {
    let item = s.item.clone()?;
    let playing = matches!(s.status.as_str(), "playing" | "buffering");
    let mut pos = s.position_ms;
    if s.status == "playing" && s.timestamp_ms > 0 {
        pos += ((now_ms().saturating_sub(s.timestamp_ms)) as f64 * s.speed.max(0.0)) as u64;
    }
    if item.duration_ms > 0 {
        pos = pos.min(item.duration_ms);
    }
    Some(Playback { is_playing: playing, progress_ms: pos as u32, volume: s.volume, item: Some(item) })
}

fn name_of(e: &Value) -> String {
    e.pointer("/decorations/identity/name")
        .or_else(|| e.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Soloist's entity → Zest's track item.
fn entity_to_item(e: &Value) -> Option<Item> {
    let uri = e.get("uri")?.as_str()?.to_string();
    if uri.is_empty() {
        return None;
    }
    let artist = e
        .pointer("/decorations/creators")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|c| {
                    let n = name_of(c);
                    if n.is_empty() { c.get("entity").map(name_of).unwrap_or_default() } else { n }
                })
                .filter(|n| !n.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let album = e
        .pointer("/decorations/parent/entity")
        .or_else(|| e.pointer("/decorations/parent"))
        .map(name_of)
        .unwrap_or_default();
    Some(Item {
        kind: Kind::Track,
        id: uri.rsplit(':').next().unwrap_or_default().to_string(),
        name: name_of(e),
        artist,
        album,
        album_id: String::new(),
        duration_ms: e.pointer("/decorations/playback/duration_ms").and_then(Value::as_u64).unwrap_or(0),
        popularity: None,
        explicit: false,
        playable: true,
        count: None,
        owner: String::new(),
        year: String::new(),
        uri,
    })
}

fn read_port(dir: &Path, newer_than: Option<SystemTime>) -> Option<u16> {
    let p = dir.join("ws.port");
    if let Some(t) = newer_than {
        let m = std::fs::metadata(&p).ok()?.modified().ok()?;
        if m + Duration::from_secs(2) < t {
            return None;
        }
    }
    std::fs::read_to_string(p).ok()?.trim().parse().ok().filter(|&p: &u16| p > 0)
}

/// Port of an already-running Soloist using our data directory, if any.
fn running_instance_port(dir: &Path) -> Option<u16> {
    let pid: u32 = std::fs::read_to_string(dir.join("soloist.pid")).ok()?.trim().parse().ok()?;
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if !String::from_utf8_lossy(&cmdline).contains("soloist") {
        return None;
    }
    read_port(dir, None)
}

/// Save the user's Soloist API key using `soloist setup-api-key` (read from
/// stdin, so the key never appears on a command line).
pub async fn save_api_key(key: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let bin = find_binary().ok_or_else(|| anyhow!("Spotify Soloist isn't installed yet"))?;
    let mut child = tokio::process::Command::new(bin)
        .arg("setup-api-key")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(key.trim().as_bytes()).await?;
        stdin.write_all(b"\n").await?;
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("Soloist didn't accept the key: {}", if msg.is_empty() { "unknown error".into() } else { msg });
    }
    Ok(())
}
