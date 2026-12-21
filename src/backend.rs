//! Async backend: Web API (search, library) plus playback through Zest's own
//! player, Spotify Soloist (see `engine.rs`).
//! The UI talks to it with [`Cmd`]s and receives [`Ev`]s.

use crate::api::{Api, ApiError, Device, Item, Kind, Playback};
use crate::engine::{Engine, EngineState};
use serde_json::json;
use anyhow::{anyhow, bail, Result};
use librespot_oauth::{OAuthClient, OAuthClientBuilder};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::Notify;

const SCOPES: &[&str] = &[
    "user-read-private",
    "user-read-email",
    "playlist-read-private",
    "playlist-read-collaborative",
    "user-library-read",
    "user-read-playback-state",
    "user-modify-playback-state",
    "user-read-currently-playing",
];

pub type TabId = u64;

#[derive(Debug)]
pub enum Cmd {
    /// Load config and saved sign-in.
    Startup,
    /// Save the user's Spotify app Client ID, then sign in.
    SetClientId(String),
    /// Forget the Client ID and go back to setup.
    ResetSetup,
    Login,
    Logout,
    Search { tab: TabId, query: String, kind: Kind, max: u32 },
    Browse { tab: TabId, item: Item },
    Liked { tab: TabId },
    Playlists,
    Cancel(TabId),
    /// Play `uris[0]` now; any following URIs play after it.
    Play { uris: Vec<String>, position_ms: u32 },
    Pause,
    Resume,
    Seek(u32),
    Volume(u8),
    RefreshDevices,
    SelectDevice(String),
    /// Poll playback quickly (while something is playing).
    PollFast(bool),
    /// Save the user's Spotify Soloist API key, then start the player.
    SaveSoloistKey(String),
    /// Look for / restart Zest's player (after installing or updating Soloist).
    EngineRetry,
    /// Zest is closing.
    Shutdown,
}

#[derive(Debug)]
pub enum Ev {
    Status(String),
    NeedSetup { redirect_uri: String },
    NeedLogin,
    LoginWaiting,
    LoginFailed(String),
    LoggedIn { user: String, product: String },
    LoggedOut,
    Results { tab: TabId, items: Vec<Item>, total: u64, done: bool },
    TabError { tab: TabId, msg: String },
    Playlists(Vec<Item>),
    Devices { list: Vec<Device>, selected: Option<String> },
    Playback(Option<Playback>),
    PlayFailed(String),
    Engine(EngineState),
    Log(String),
}

/// Sends events to the UI thread and wakes it up.
#[derive(Clone)]
pub struct UiLink {
    pub tx: std::sync::mpsc::Sender<Ev>,
    pub ctx: eframe::egui::Context,
}

impl UiLink {
    pub fn send(&self, ev: Ev) {
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
    }
}

pub fn spawn(rt: &tokio::runtime::Runtime, ui: UiLink) -> UnboundedSender<Cmd> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    rt.spawn(async move {
        let mut b = Backend::new(ui);
        b.run(rx).await;
    });
    tx
}

pub fn oauth_port() -> u16 {
    std::env::var("ZEST_OAUTH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5588)
}

pub fn redirect_uri() -> String {
    format!("http://127.0.0.1:{}/login", oauth_port())
}

// ───────────────────────────── storage ─────────────────────────────

#[derive(Serialize, Deserialize, Default, Clone)]
struct Config {
    client_id: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Tokens {
    access: String,
    refresh: String,
    expires_unix: u64,
}

fn config_path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("zest").join("config.json")
}

fn token_path() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("zest").join("token.json")
}

fn load_json<T: for<'a> Deserialize<'a>>(p: &PathBuf) -> Option<T> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

fn save_json<T: Serialize>(p: &PathBuf, v: &T, private: bool) -> Result<()> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(p, serde_json::to_vec_pretty(v)?)?;
    if private {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn oauth_client(client_id: &str, open_browser: bool) -> Result<OAuthClient> {
    let mut b =
        OAuthClientBuilder::new(client_id, &redirect_uri(), SCOPES.to_vec()).with_custom_message(SIGNED_IN_PAGE);
    if open_browser {
        b = b.open_in_browser();
    }
    b.build().map_err(|e| anyhow!("{e}"))
}

// ───────────────────────────── shared web state ─────────────────────────────

/// Authenticated Web API access with automatic token refresh.
struct Web {
    api: Api,
    client_id: String,
    tokens: tokio::sync::Mutex<Tokens>,
}

impl Web {
    async fn token(&self) -> Result<String> {
        let mut t = self.tokens.lock().await;
        if now_unix() + 60 >= t.expires_unix {
            let client = oauth_client(&self.client_id, false)?;
            let fresh = client
                .refresh_token_async(&t.refresh)
                .await
                .map_err(|e| anyhow!(SessionExpired(e.to_string())))?;
            t.access = fresh.access_token;
            if !fresh.refresh_token.is_empty() {
                t.refresh = fresh.refresh_token;
            }
            t.expires_unix = now_unix() + fresh.expires_at.saturating_duration_since(Instant::now()).as_secs();
            save_json(&token_path(), &*t, true)?;
        }
        Ok(t.access.clone())
    }
}

#[derive(Debug)]
struct SessionExpired(String);
impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "your Spotify sign-in expired ({})", self.0)
    }
}
impl std::error::Error for SessionExpired {}

fn api_status(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<ApiError>().map(|a| a.status)
}

// ───────────────────────────── backend ─────────────────────────────

struct Backend {
    ui: UiLink,
    web: Option<Arc<Web>>,
    config: Config,
    login_pending: bool,
    login_gen: u64,
    login_tx: UnboundedSender<(u64, Result<Tokens, String>)>,
    login_rx: Option<UnboundedReceiver<(u64, Result<Tokens, String>)>>,
    tasks: std::collections::HashMap<TabId, tokio::task::AbortHandle>,
    player_tx: Option<UnboundedSender<Cmd>>,
    background: Vec<tokio::task::AbortHandle>,
    fast: Arc<AtomicBool>,
    poke: Arc<Notify>,
    engine: Arc<Engine>,
}

impl Backend {
    fn new(ui: UiLink) -> Self {
        let (login_tx, login_rx) = tokio::sync::mpsc::unbounded_channel();
        Backend {
            ui: ui.clone(),
            web: None,
            config: load_json(&config_path()).unwrap_or_default(),
            login_pending: false,
            login_gen: 0,
            login_tx,
            login_rx: Some(login_rx),
            tasks: Default::default(),
            player_tx: None,
            background: vec![],
            fast: Arc::new(AtomicBool::new(false)),
            poke: Arc::new(Notify::new()),
            engine: Engine::start(ui.clone()),
        }
    }

    async fn run(&mut self, mut rx: UnboundedReceiver<Cmd>) {
        let mut login_rx = self.login_rx.take().expect("login channel");
        loop {
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(cmd) => self.handle(cmd).await,
                    None => break,
                },
                Some((gen, res)) = login_rx.recv() => {
                    if gen != self.login_gen {
                        continue; // an abandoned earlier attempt
                    }
                    self.login_pending = false;
                    match res {
                        Ok(tokens) => {
                            let _ = save_json(&token_path(), &tokens, true);
                            self.go_online(tokens).await;
                        }
                        Err(e) => self.ui.send(Ev::LoginFailed(e)),
                    }
                }
            }
        }
    }

    fn client_id(&self) -> Option<String> {
        self.config.client_id.clone().filter(|c| !c.is_empty())
    }

    async fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Startup => {
                // Earlier Zest builds saved librespot credentials; they're no longer used.
                let old = dirs::cache_dir().unwrap_or_default().join("zest").join("credentials.json");
                let _ = std::fs::remove_file(old);
                if self.client_id().is_none() {
                    self.ui.send(Ev::NeedSetup { redirect_uri: redirect_uri() });
                    return;
                }
                match load_json::<Tokens>(&token_path()) {
                    Some(t) if !t.refresh.is_empty() => {
                        self.ui.send(Ev::Status("Connecting…".into()));
                        self.go_online(t).await;
                    }
                    _ => self.ui.send(Ev::NeedLogin),
                }
            }
            Cmd::SetClientId(id) => {
                self.config.client_id = Some(id.trim().to_string());
                if let Err(e) = save_json(&config_path(), &self.config, false) {
                    self.ui.send(Ev::LoginFailed(format!("Couldn't save settings: {e:#}")));
                    return;
                }
                let _ = std::fs::remove_file(token_path());
                self.start_oauth();
            }
            Cmd::ResetSetup => {
                self.go_offline();
                self.config.client_id = None;
                let _ = save_json(&config_path(), &self.config, false);
                let _ = std::fs::remove_file(token_path());
                self.ui.send(Ev::NeedSetup { redirect_uri: redirect_uri() });
            }
            Cmd::Login => self.start_oauth(),
            Cmd::Logout => {
                if let Some(p) = &self.player_tx {
                    let _ = p.send(Cmd::Pause);
                }
                self.go_offline();
                let _ = std::fs::remove_file(token_path());
                self.ui.send(Ev::LoggedOut);
            }
            Cmd::Search { tab, query, kind, max } => {
                let Some(web) = self.web_or_error(tab) else { return };
                let ui = self.ui.clone();
                self.track_task(tab, async move {
                    // Results trickle in page by page, like hits arriving from peers.
                    // First page small so hits show up fast, then bigger pages.
                    let mut offset = 0u32;
                    let mut page_size = 10u32;
                    let mut small_only = false;
                    while offset < max {
                        let want = page_size.min(max - offset);
                        let res = match web.token().await {
                            Ok(tok) => web.api.search(&tok, &query, kind, offset, want).await,
                            Err(e) => Err(e),
                        };
                        match res {
                            Ok(p) => {
                                let done = !p.has_more || offset + want >= max || p.items.is_empty();
                                ui.send(Ev::Results { tab, items: p.items, total: p.total, done });
                                if done {
                                    return;
                                }
                            }
                            Err(e) if want > 10 && api_status(&e) == Some(400) => {
                                // Development-mode apps cap search pages at 10.
                                small_only = true;
                                page_size = 10;
                                continue;
                            }
                            Err(e) => {
                                ui.send(Ev::TabError { tab, msg: friendly(&e) });
                                return;
                            }
                        }
                        offset += want;
                        if !small_only {
                            page_size = 50;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    ui.send(Ev::Results { tab, items: vec![], total: 0, done: true });
                });
            }
            Cmd::Browse { tab, item } => {
                let Some(web) = self.web_or_error(tab) else { return };
                let ui = self.ui.clone();
                self.track_task(tab, async move {
                    let res: Result<()> = async {
                        match item.kind {
                            Kind::Album => {
                                let items = web.api.album_tracks(&web.token().await?, &item).await?;
                                let total = items.len() as u64;
                                ui.send(Ev::Results { tab, items, total, done: true });
                            }
                            Kind::Playlist => {
                                let mut offset = 0;
                                loop {
                                    let p = web.api.playlist_page(&web.token().await?, &item.id, offset).await?;
                                    let done = !p.has_more || offset > 10_000;
                                    ui.send(Ev::Results { tab, items: p.items, total: p.total, done });
                                    if done {
                                        break;
                                    }
                                    offset += 50;
                                }
                            }
                            _ => bail!("nothing to browse"),
                        }
                        Ok(())
                    }
                    .await;
                    if let Err(e) = res {
                        ui.send(Ev::TabError { tab, msg: friendly(&e) });
                    }
                });
            }
            Cmd::Liked { tab } => {
                let Some(web) = self.web_or_error(tab) else { return };
                let ui = self.ui.clone();
                self.track_task(tab, async move {
                    let mut offset = 0;
                    loop {
                        let res = match web.token().await {
                            Ok(t) => web.api.liked_page(&t, offset).await,
                            Err(e) => Err(e),
                        };
                        match res {
                            Ok(p) => {
                                let done = !p.has_more || offset > 20_000;
                                ui.send(Ev::Results { tab, items: p.items, total: p.total, done });
                                if done {
                                    break;
                                }
                            }
                            Err(e) => {
                                ui.send(Ev::TabError { tab, msg: friendly(&e) });
                                break;
                            }
                        }
                        offset += 50;
                    }
                });
            }
            Cmd::Playlists => {
                let Some(web) = self.web.clone() else { return };
                let ui = self.ui.clone();
                tokio::spawn(async move {
                    let res = match web.token().await {
                        Ok(t) => web.api.my_playlists(&t).await,
                        Err(e) => Err(e),
                    };
                    match res {
                        Ok(p) => ui.send(Ev::Playlists(p)),
                        Err(e) => ui.send(Ev::Log(format!("Couldn't load playlists: {}", friendly(&e)))),
                    }
                });
            }
            Cmd::Cancel(tab) => {
                if let Some(h) = self.tasks.remove(&tab) {
                    h.abort();
                }
            }
            Cmd::SaveSoloistKey(key) => {
                let (ui, engine) = (self.ui.clone(), self.engine.clone());
                tokio::spawn(async move {
                    // Soloist locks its data folder while running; stop it first.
                    engine.stop_running().await;
                    match crate::engine::save_api_key(&key).await {
                        Ok(()) => {
                            ui.send(Ev::Status("Soloist key saved. Starting Zest's player…".into()));
                            engine.retry();
                        }
                        Err(e) => ui.send(Ev::Status(format!("{e:#}"))),
                    }
                });
            }
            Cmd::EngineRetry => self.engine.retry(),
            Cmd::Shutdown => self.engine.shutdown(),
            Cmd::PollFast(f) => {
                self.fast.store(f, Ordering::Relaxed);
                self.poke.notify_one();
            }
            // Everything else is playback: handled in order by the player worker.
            other => match &self.player_tx {
                Some(p) => {
                    let _ = p.send(other);
                }
                None => self.ui.send(Ev::PlayFailed("Not signed in.".into())),
            },
        }
    }

    fn web_or_error(&self, tab: TabId) -> Option<Arc<Web>> {
        if self.web.is_none() {
            self.ui.send(Ev::TabError { tab, msg: "Not signed in.".into() });
        }
        self.web.clone()
    }

    fn track_task(&mut self, tab: TabId, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        if let Some(old) = self.tasks.remove(&tab) {
            old.abort();
        }
        let h = tokio::spawn(fut);
        self.tasks.retain(|_, h| !h.is_finished());
        self.tasks.insert(tab, h.abort_handle());
    }

    fn go_offline(&mut self) {
        for h in self.background.drain(..) {
            h.abort();
        }
        for (_, h) in self.tasks.drain() {
            h.abort();
        }
        self.player_tx = None;
        self.web = None;
    }

    async fn go_online(&mut self, tokens: Tokens) {
        let Some(client_id) = self.client_id() else {
            self.ui.send(Ev::NeedSetup { redirect_uri: redirect_uri() });
            return;
        };
        self.go_offline();
        let web = Arc::new(Web { api: Api::new(), client_id, tokens: tokio::sync::Mutex::new(tokens) });
        let profile = match web.token().await {
            Ok(tok) => web.api.profile(&tok).await,
            Err(e) => Err(e),
        };
        let profile = match profile {
            Ok(p) => p,
            Err(e) => {
                if e.downcast_ref::<SessionExpired>().is_some() || api_status(&e) == Some(401) {
                    let _ = std::fs::remove_file(token_path());
                    self.ui.send(Ev::NeedLogin);
                } else {
                    self.ui.send(Ev::LoginFailed(friendly(&e)));
                }
                return;
            }
        };
        self.web = Some(web.clone());

        // Player worker: runs playback commands strictly in order.
        let (ptx, prx) = tokio::sync::mpsc::unbounded_channel();
        let player = Arc::new(Player {
            web: web.clone(),
            ui: self.ui.clone(),
            engine: self.engine.clone(),
            device: Mutex::new(None),
            poke: self.poke.clone(),
        });
        let h = tokio::spawn(player.clone().run(prx));
        self.background.push(h.abort_handle());
        self.player_tx = Some(ptx.clone());
        let _ = ptx.send(Cmd::RefreshDevices);

        // Poller: mirrors playback on *other* speakers via the Web API. Zest's own
        // player pushes its state over its local connection instead.
        let (ui, fast, poke) = (self.ui.clone(), self.fast.clone(), self.poke.clone());
        let h = tokio::spawn(async move {
            loop {
                let wait = if fast.load(Ordering::Relaxed) { 1000 } else { 4000 };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(wait)) => {}
                    _ = poke.notified() => {}
                }
                if player.remote().is_none() {
                    continue;
                }
                let res = match web.token().await {
                    Ok(t) => web.api.playback(&t).await,
                    Err(e) => Err(e),
                };
                match res {
                    Ok(p) => {
                        ui.send(Ev::Playback(p));
                    }
                    Err(e) => {
                        log::warn!("playback poll failed: {e:#}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        });
        self.background.push(h.abort_handle());

        self.ui.send(Ev::LoggedIn { user: profile.display_name, product: profile.product });
    }

    fn start_oauth(&mut self) {
        let Some(client_id) = self.client_id() else {
            self.ui.send(Ev::NeedSetup { redirect_uri: redirect_uri() });
            return;
        };
        let port = oauth_port();
        if self.login_pending {
            // A previous browser attempt is still waiting (e.g. the tab was closed).
            // Poke its listener so it gives up and frees the port, then start over.
            let _ = std::net::TcpStream::connect(("127.0.0.1", port)).and_then(|mut s| {
                use std::io::Write;
                s.write_all(b"GET /login?error=restarted HTTP/1.1\r\n\r\n")
            });
            std::thread::sleep(Duration::from_millis(150));
        }
        self.login_pending = true;
        self.login_gen += 1;
        let gen = self.login_gen;
        self.ui.send(Ev::LoginWaiting);
        let tx = self.login_tx.clone();
        tokio::task::spawn_blocking(move || {
            let res = (|| -> Result<Tokens> {
                let tok = oauth_client(&client_id, true)?.get_access_token().map_err(|e| anyhow!("{e}"))?;
                Ok(Tokens {
                    access: tok.access_token,
                    refresh: tok.refresh_token,
                    expires_unix: now_unix() + tok.expires_at.saturating_duration_since(Instant::now()).as_secs(),
                })
            })();
            let _ = tx.send((gen, res.map_err(|e| format!("{e:#}"))));
        });
    }
}

// ───────────────────────────── player worker ─────────────────────────────

/// Speaker-menu id for Zest's own player (Soloist).
pub const ENGINE_DEVICE: &str = "zest-player";

struct Player {
    web: Arc<Web>,
    ui: UiLink,
    engine: Arc<Engine>,
    /// `None` = Zest's own player; otherwise a Spotify Connect device id
    /// the user picked in the Speaker menu.
    device: Mutex<Option<String>>,
    poke: Arc<Notify>,
}

impl Player {
    async fn run(self: Arc<Self>, mut rx: UnboundedReceiver<Cmd>) {
        while let Some(cmd) = rx.recv().await {
            let quiet = matches!(cmd, Cmd::Pause | Cmd::Resume | Cmd::Volume(_) | Cmd::Seek(_) | Cmd::RefreshDevices);
            if let Err(e) = self.handle(cmd).await {
                let msg = friendly(&e);
                if quiet {
                    self.ui.send(Ev::Log(msg));
                } else {
                    self.ui.send(Ev::PlayFailed(msg));
                }
            }
            self.poke.notify_one();
        }
    }

    fn remote(&self) -> Option<String> {
        self.device.lock().unwrap().clone()
    }

    fn remote_q(dev: &str) -> Vec<(&'static str, String)> {
        vec![("device_id", dev.to_string())]
    }

    /// Zest's player as the Web API sees it (lets us hand it a whole list).
    async fn engine_web_device(&self, tok: &str) -> Option<Device> {
        let list = self.web.api.devices(tok).await.ok()?;
        list.into_iter().find(|d| d.name.eq_ignore_ascii_case(&self.engine.name))
    }

    async fn handle(&self, cmd: Cmd) -> Result<()> {
        let tok = self.web.token().await?;
        let api = &self.web.api;
        let remote = self.remote();
        match cmd {
            Cmd::Play { uris, position_ms } => {
                if let Some(dev) = remote {
                    match api.play(&tok, &dev, &uris, position_ms).await {
                        Err(e) if api_status(&e) == Some(404) => {
                            *self.device.lock().unwrap() = None;
                            self.ui.send(Ev::Log("That speaker went away; switching to Zest's player.".into()));
                            self.ui.send(Ev::Devices { list: vec![], selected: None });
                        }
                        r => return r,
                    }
                }
                if !self.engine.is_ready() {
                    bail!(crate::engine::NotReady);
                }
                // Preferred: hand the whole list to Zest's player via the Web API,
                // so songs flow into each other without gaps.
                if let Some(d) = self.engine_web_device(&tok).await {
                    match api.play(&tok, &d.id, &uris, position_ms).await {
                        Ok(()) => return Ok(()),
                        Err(e) => log::info!("Web API play on Zest's player failed ({e:#}); using local control"),
                    }
                }
                // Fallback: local control, one song at a time.
                let first = uris.first().ok_or_else(|| anyhow!("nothing to play"))?;
                self.engine.command("play", json!({ "uri": first }))?;
                if position_ms > 0 {
                    self.engine.command("seek", json!({ "position_ms": position_ms }))?;
                }
            }
            Cmd::Pause => match remote {
                Some(d) => api.player_cmd(&tok, Method::PUT, "/me/player/pause", &Self::remote_q(&d)).await?,
                None => self.engine.command("pause", json!({}))?,
            },
            Cmd::Resume => match remote {
                Some(d) => api.player_cmd(&tok, Method::PUT, "/me/player/play", &Self::remote_q(&d)).await?,
                None => self.engine.command("play", json!({}))?,
            },
            Cmd::Seek(ms) => match remote {
                Some(d) => {
                    let mut q = Self::remote_q(&d);
                    q.push(("position_ms", ms.to_string()));
                    api.player_cmd(&tok, Method::PUT, "/me/player/seek", &q).await?
                }
                None => self.engine.command("seek", json!({ "position_ms": ms }))?,
            },
            Cmd::Volume(v) => match remote {
                Some(d) => {
                    let mut q = Self::remote_q(&d);
                    q.push(("volume_percent", v.min(100).to_string()));
                    api.player_cmd(&tok, Method::PUT, "/me/player/volume", &q).await?
                }
                None => self.engine.command("set_volume", json!({ "volume": v.min(100) }))?,
            },
            Cmd::RefreshDevices => {
                let list: Vec<Device> = api
                    .devices(&tok)
                    .await?
                    .into_iter()
                    .filter(|d| !d.name.eq_ignore_ascii_case(&self.engine.name))
                    .collect();
                let mut sel = self.remote();
                if sel.as_ref().is_some_and(|s| !list.iter().any(|d| &d.id == s)) {
                    sel = None;
                    *self.device.lock().unwrap() = None;
                }
                self.ui.send(Ev::Devices { list, selected: sel });
            }
            Cmd::SelectDevice(id) => {
                if id == ENGINE_DEVICE {
                    *self.device.lock().unwrap() = None;
                    // Bring playback home if it was on another speaker.
                    if remote.is_some() {
                        if let Some(d) = self.engine_web_device(&tok).await {
                            if let Err(e) = api.transfer(&tok, &d.id, false).await {
                                log::info!("transfer to Zest's player: {e:#}");
                            }
                        }
                    }
                } else {
                    *self.device.lock().unwrap() = Some(id.clone());
                    if let Err(e) = api.transfer(&tok, &id, false).await {
                        log::info!("transfer: {e:#}");
                    }
                }
                let list = api
                    .devices(&tok)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|d| !d.name.eq_ignore_ascii_case(&self.engine.name))
                    .collect();
                self.ui.send(Ev::Devices { list, selected: self.remote() });
            }
            _ => {}
        }
        Ok(())
    }
}

/// Turn API errors into something a person can act on.
fn friendly(e: &anyhow::Error) -> String {
    if let Some(s) = e.downcast_ref::<SessionExpired>() {
        return format!("{s}. Use File → Sign In Again.");
    }
    if let Some(a) = e.downcast_ref::<ApiError>() {
        let m = a.message.to_lowercase();
        return match a.status {
            401 => "Spotify sign-in expired. Use File → Sign In Again.".into(),
            403 if m.contains("premium") => "Spotify Premium is required to control playback.".into(),
            403 if m.contains("not registered") || m.contains("developer") => {
                "This Spotify account isn't on your developer app's user list. In the Spotify developer \
                 dashboard, open your app → User Management and add your account's email."
                    .into()
            }
            403 if m.contains("restriction") => "Spotify didn't allow that right now (restriction violated).".into(),
            404 if m.contains("device") => "That speaker isn't available any more. Pick another in the Speaker menu.".into(),
            429 => "Spotify is rate-limiting requests. Wait a minute and try again.".into(),
            _ => a.to_string(),
        };
    }
    format!("{e:#}")
}

const SIGNED_IN_PAGE: &str = "<!doctype html><html><head><meta charset=utf-8><title>Zest</title></head>\
<body style=\"font-family:Tahoma,Verdana,sans-serif;background:#e8e8e2;display:flex;align-items:center;justify-content:center;height:90vh\">\
<div style=\"background:#fff;border:1px solid #888;padding:24px 32px;box-shadow:3px 3px 0 #aaa\">\
<h2 style=\"margin:0 0 8px;color:#4c8a1c\">&#127819; Zest is connected</h2>\
<p>You're signed in. You can close this tab and go back to Zest.</p></div></body></html>";
