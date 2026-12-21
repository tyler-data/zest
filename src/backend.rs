//! Async backend. Zest doesn't decode audio itself: it plays music through the
//! official Spotify app (Spotify Connect), remote-controlled via the Web API.
//! The UI talks to it with [`Cmd`]s and receives [`Ev`]s.

use crate::api::{Api, ApiError, Device, Item, Kind, Playback};
use anyhow::{anyhow, bail, Context as _, Result};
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
}

impl Backend {
    fn new(ui: UiLink) -> Self {
        let (login_tx, login_rx) = tokio::sync::mpsc::unbounded_channel();
        Backend {
            ui,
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
            device: Mutex::new(None),
            last_launch: Mutex::new(None),
            poke: self.poke.clone(),
        });
        let h = tokio::spawn(player.clone().run(prx));
        self.background.push(h.abort_handle());
        self.player_tx = Some(ptx.clone());
        let _ = ptx.send(Cmd::RefreshDevices);

        // Poller: mirrors the Spotify app's playback state into the UI.
        let (ui, fast, poke) = (self.ui.clone(), self.fast.clone(), self.poke.clone());
        let h = tokio::spawn(async move {
            loop {
                let wait = if fast.load(Ordering::Relaxed) { 1000 } else { 4000 };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(wait)) => {}
                    _ = poke.notified() => {}
                }
                let res = match web.token().await {
                    Ok(t) => web.api.playback(&t).await,
                    Err(e) => Err(e),
                };
                match res {
                    Ok(p) => {
                        if let Some(p) = &p {
                            if !p.device_id.is_empty() {
                                *player.device.lock().unwrap() = Some(p.device_id.clone());
                            }
                        }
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

struct Player {
    web: Arc<Web>,
    ui: UiLink,
    device: Mutex<Option<String>>,
    last_launch: Mutex<Option<Instant>>,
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

    async fn handle(&self, cmd: Cmd) -> Result<()> {
        let tok = self.web.token().await?;
        let api = &self.web.api;
        match cmd {
            Cmd::Play { uris, position_ms } => {
                let dev = self.ensure_device().await?;
                match api.play(&tok, &dev, &uris, position_ms).await {
                    Err(e) if api_status(&e) == Some(404) => {
                        // The device went away; find (or start) one and retry once.
                        *self.device.lock().unwrap() = None;
                        let dev = self.ensure_device().await?;
                        api.play(&tok, &dev, &uris, position_ms).await?;
                    }
                    r => r?,
                }
            }
            Cmd::Pause => api.player_cmd(&tok, Method::PUT, "/me/player/pause", &self.dev_q()).await?,
            Cmd::Resume => api.player_cmd(&tok, Method::PUT, "/me/player/play", &self.dev_q()).await?,
            Cmd::Seek(ms) => {
                let mut q = self.dev_q();
                q.push(("position_ms", ms.to_string()));
                api.player_cmd(&tok, Method::PUT, "/me/player/seek", &q).await?
            }
            Cmd::Volume(v) => {
                let mut q = self.dev_q();
                q.push(("volume_percent", v.min(100).to_string()));
                api.player_cmd(&tok, Method::PUT, "/me/player/volume", &q).await?
            }
            Cmd::RefreshDevices => {
                let list = api.devices(&tok).await?;
                let mut sel = self.current_device();
                if sel.as_ref().is_none_or(|s| !list.iter().any(|d| &d.id == s)) {
                    sel = pick_device(&list).map(|d| d.id.clone());
                    *self.device.lock().unwrap() = sel.clone();
                }
                self.ui.send(Ev::Devices { list, selected: sel });
            }
            Cmd::SelectDevice(id) => {
                *self.device.lock().unwrap() = Some(id.clone());
                // Move playback over if something is playing; ignore "nothing to transfer".
                if let Err(e) = api.transfer(&tok, &id, false).await {
                    log::info!("transfer: {e:#}");
                }
                let list = api.devices(&tok).await.unwrap_or_default();
                self.ui.send(Ev::Devices { list, selected: Some(id) });
            }
            _ => {}
        }
        Ok(())
    }

    fn current_device(&self) -> Option<String> {
        self.device.lock().unwrap().clone()
    }

    fn dev_q(&self) -> Vec<(&'static str, String)> {
        self.current_device().map(|d| vec![("device_id", d)]).unwrap_or_default()
    }

    /// A Spotify app to play through. Starts the desktop app if none is running.
    async fn ensure_device(&self) -> Result<String> {
        if let Some(d) = self.current_device() {
            return Ok(d);
        }
        let tok = self.web.token().await?;
        let list = self.web.api.devices(&tok).await?;
        if let Some(d) = pick_device(&list) {
            let id = d.id.clone();
            *self.device.lock().unwrap() = Some(id.clone());
            self.ui.send(Ev::Devices { list, selected: Some(id.clone()) });
            return Ok(id);
        }
        let recently = self.last_launch.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if !recently {
            launch_spotify_app().context(
                "No Spotify app is open to play through, and the Spotify desktop app couldn't be started. \
                 Install Spotify (e.g. `flatpak install flathub com.spotify.Client`) or open it on any device",
            )?;
            *self.last_launch.lock().unwrap() = Some(Instant::now());
            // The Spotify app ignores --minimized on Linux; tuck its window away
            // once it appears (it sometimes re-shows itself while loading).
            tokio::task::spawn_blocking(|| {
                let mut seen = 0;
                for _ in 0..40 {
                    std::thread::sleep(Duration::from_millis(500));
                    if crate::x11::minimize_spotify_windows() > 0 {
                        seen += 1;
                        if seen >= 6 {
                            break;
                        }
                    }
                }
            });
        }
        self.ui.send(Ev::Status("Starting the Spotify app to play through…".into()));
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(750)).await;
            let tok = self.web.token().await?;
            let list = self.web.api.devices(&tok).await?;
            if let Some(d) = pick_device(&list) {
                let id = d.id.clone();
                let name = d.name.clone();
                *self.device.lock().unwrap() = Some(id.clone());
                self.ui.send(Ev::Devices { list, selected: Some(id.clone()) });
                self.ui.send(Ev::Status(format!("Playing through “{name}”")));
                return Ok(id);
            }
        }
        bail!(
            "The Spotify app didn't show up as a speaker. Open the Spotify app, make sure it's signed in \
             to the same account, then try again."
        )
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Prefer whatever is already playing, then this computer, then any computer.
fn pick_device(list: &[Device]) -> Option<&Device> {
    let host = hostname().to_lowercase();
    list.iter()
        .find(|d| d.active)
        .or_else(|| list.iter().find(|d| d.kind == "Computer" && !host.is_empty() && d.name.to_lowercase() == host))
        .or_else(|| list.iter().find(|d| d.kind == "Computer"))
        .or_else(|| list.first())
}

fn launch_spotify_app() -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let in_path = |b: &str| {
        std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(b).is_file()))
    };
    let mut cmd = if in_path("spotify") {
        Command::new("spotify")
    } else if in_path("flatpak")
        && Command::new("flatpak")
            .args(["info", "com.spotify.Client"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    {
        let mut c = Command::new("flatpak");
        c.args(["run", "com.spotify.Client"]);
        c
    } else if std::path::Path::new("/snap/bin/spotify").exists() {
        Command::new("/snap/bin/spotify")
    } else {
        bail!("Spotify desktop app not found");
    };
    cmd.arg("--minimized")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0) // keep running if Zest exits
        .spawn()?;
    Ok(())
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
            404 if m.contains("device") => "No active Spotify app found. Open Spotify and try again.".into(),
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
