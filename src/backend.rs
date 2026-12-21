//! Async backend: owns the librespot session + player and the Web API client.
//! The UI talks to it with [`Cmd`]s and receives [`Ev`]s.

use crate::api::{Api, Item, Kind};
use anyhow::{anyhow, Context as _, Result};
use librespot_core::{
    authentication::Credentials, cache::Cache, config::SessionConfig, session::Session, SpotifyUri,
};
use librespot_oauth::OAuthClientBuilder;
use librespot_playback::{
    audio_backend,
    config::{AudioFormat, Bitrate, PlayerConfig},
    mixer::{self, Mixer, MixerConfig},
    player::{Player, PlayerEvent},
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// Scopes for Web API tokens minted through the authenticated session.
const WEB_SCOPES: &str = "user-read-private,user-read-email,playlist-read-private,playlist-read-collaborative,user-library-read";
/// Scopes requested during the one-time browser sign-in.
const OAUTH_SCOPES: &[&str] = &[
    "streaming",
    "user-read-private",
    "user-read-email",
    "playlist-read-private",
    "playlist-read-collaborative",
    "user-library-read",
];

pub type TabId = u64;

#[derive(Debug)]
pub enum Cmd {
    /// Try cached credentials; emits `NeedLogin` if there are none.
    Startup,
    /// Run the browser OAuth flow.
    Login,
    Logout,
    Search { tab: TabId, query: String, kind: Kind, max: u32 },
    /// Load the tracks of an album or playlist into a tab.
    Browse { tab: TabId, item: Item },
    Liked { tab: TabId },
    Playlists,
    Play { uri: String, position_ms: u32 },
    Preload { uri: String },
    Pause,
    Resume,
    Stop,
    Seek(u32),
    Volume(u16),
    Cancel(TabId),
}

#[derive(Debug)]
pub enum Ev {
    Status(String),
    NeedLogin,
    LoginWaiting,
    LoginFailed(String),
    LoggedIn { user: String, product: String, country: String, volume: u16 },
    LoggedOut,
    Results { tab: TabId, items: Vec<Item>, total: u64, done: bool },
    TabError { tab: TabId, msg: String },
    Playlists(Vec<Item>),
    Player(PlayerUpdate),
    Log(String),
}

#[derive(Debug, Clone)]
pub enum PlayerUpdate {
    Loading { uri: String },
    Playing { uri: String, position_ms: u32 },
    Paused { uri: String, position_ms: u32 },
    Stopped { uri: String },
    EndOfTrack { uri: String },
    Unavailable { uri: String },
    PreloadNext { uri: String },
}

pub fn spawn(rt: &tokio::runtime::Runtime, ui: UiLink) -> UnboundedSender<Cmd> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    rt.spawn(async move {
        let mut b = Backend::new(ui);
        b.run(rx).await;
    });
    tx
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

struct Live {
    session: Session,
    player: Arc<Player>,
    mixer: Arc<dyn Mixer>,
}

struct Backend {
    ui: UiLink,
    api: Arc<Api>,
    live: Option<Live>,
    dir: PathBuf,
    login_pending: bool,
    login_tx: UnboundedSender<(u64, Result<Credentials, String>)>,
    login_gen: u64,
    login_rx: Option<UnboundedReceiver<(u64, Result<Credentials, String>)>>,
    tasks: std::collections::HashMap<TabId, tokio::task::AbortHandle>,
}

fn oauth_port() -> u16 {
    std::env::var("ZEST_OAUTH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5588)
}

impl Backend {
    fn new(ui: UiLink) -> Self {
        let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("zest");
        let (login_tx, login_rx) = tokio::sync::mpsc::unbounded_channel();
        Backend {
            ui,
            api: Arc::new(Api::new()),
            live: None,
            dir,
            login_pending: false,
            login_tx,
            login_gen: 0,
            login_rx: Some(login_rx),
            tasks: Default::default(),
        }
    }

    fn cache(&self) -> Result<Cache> {
        Ok(Cache::new(
            Some(self.dir.clone()),
            Some(self.dir.clone()),
            Some(self.dir.join("audio")),
            Some(1 << 30), // 1 GiB of audio cache
        )?)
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
                        Ok(creds) => self.connect(creds).await,
                        Err(e) => self.ui.send(Ev::LoginFailed(e)),
                    }
                }
            }
        }
        if let Some(l) = &self.live {
            l.player.stop();
        }
    }

    async fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Startup => match self.cache().ok().and_then(|c| c.credentials()) {
                Some(creds) => {
                    self.ui.send(Ev::Status("Connecting to the network…".into()));
                    self.connect(creds).await;
                }
                None => self.ui.send(Ev::NeedLogin),
            },
            Cmd::Login => self.start_oauth(),
            Cmd::Logout => {
                if let Some(l) = self.live.take() {
                    l.player.stop();
                    l.session.shutdown();
                }
                let _ = std::fs::remove_file(self.dir.join("credentials.json"));
                self.ui.send(Ev::LoggedOut);
            }
            Cmd::Search { tab, query, kind, max } => {
                let Some(api_tok) = self.web_ready().await else {
                    self.ui.send(Ev::TabError { tab, msg: "Not connected to Spotify. Try again in a moment.".into() });
                    return;
                };
                let (api, ui) = (self.api.clone(), self.ui.clone());
                let session = self.live.as_ref().map(|l| l.session.clone());
                self.track_task(tab, async move {
                    // Results trickle in page by page, like hits arriving from peers.
                    let mut offset = 0u32;
                    let mut tok = api_tok;
                    // First page small so hits show up fast, then bigger pages.
                    let mut page_size = 10u32;
                    let mut small_only = false;
                    while offset < max {
                        let want = page_size.min(max - offset);
                        match api.search(&tok, &query, kind, offset, want).await {
                            Ok(p) => {
                                let done = !p.has_more || offset + want >= max || p.items.is_empty();
                                let total = p.total;
                                ui.send(Ev::Results { tab, items: p.items, total, done });
                                if done {
                                    return;
                                }
                            }
                            Err(e) if want > 10 && e.downcast_ref::<crate::api::ApiError>().is_some_and(|a| a.status == 400) => {
                                // Some app tiers cap search pages at 10.
                                small_only = true;
                                page_size = 10;
                                continue;
                            }
                            Err(e) => {
                                ui.send(Ev::TabError { tab, msg: format!("{e:#}") });
                                return;
                            }
                        }
                        offset += want;
                        if !small_only {
                            page_size = 50;
                        }
                        tokio::time::sleep(Duration::from_millis(220)).await;
                        if let Some(s) = &session {
                            if let Ok(t) = s.token_provider().get_token(WEB_SCOPES).await {
                                tok = t.access_token;
                            }
                        }
                    }
                    ui.send(Ev::Results { tab, items: vec![], total: 0, done: true });
                });
            }
            Cmd::Browse { tab, item } => {
                let Some(tok) = self.web_ready().await else {
                    self.ui.send(Ev::TabError { tab, msg: "Not connected to Spotify. Try again in a moment.".into() });
                    return;
                };
                let (api, ui) = (self.api.clone(), self.ui.clone());
                self.track_task(tab, async move {
                    match item.kind {
                        Kind::Album => match api.album_tracks(&tok, &item).await {
                            Ok(items) => {
                                let total = items.len() as u64;
                                ui.send(Ev::Results { tab, items, total, done: true })
                            }
                            Err(e) => ui.send(Ev::TabError { tab, msg: format!("{e:#}") }),
                        },
                        Kind::Playlist => {
                            let mut offset = 0;
                            loop {
                                match api.playlist_page(&tok, &item.id, offset).await {
                                    Ok(p) => {
                                        let done = !p.has_more || offset > 10_000;
                                        ui.send(Ev::Results { tab, items: p.items, total: p.total, done });
                                        if done {
                                            break;
                                        }
                                    }
                                    Err(e) => {
                                        ui.send(Ev::TabError { tab, msg: format!("{e:#}") });
                                        break;
                                    }
                                }
                                offset += 50;
                            }
                        }
                        _ => ui.send(Ev::TabError { tab, msg: "nothing to browse".into() }),
                    }
                });
            }
            Cmd::Liked { tab } => {
                let Some(tok) = self.web_ready().await else {
                    self.ui.send(Ev::TabError { tab, msg: "Not connected to Spotify. Try again in a moment.".into() });
                    return;
                };
                let (api, ui) = (self.api.clone(), self.ui.clone());
                self.track_task(tab, async move {
                    let mut offset = 0;
                    loop {
                        match api.liked_page(&tok, offset).await {
                            Ok(p) => {
                                let done = !p.has_more || offset > 20_000;
                                ui.send(Ev::Results { tab, items: p.items, total: p.total, done });
                                if done {
                                    break;
                                }
                            }
                            Err(e) => {
                                ui.send(Ev::TabError { tab, msg: format!("{e:#}") });
                                break;
                            }
                        }
                        offset += 50;
                    }
                });
            }
            Cmd::Playlists => {
                let Some(tok) = self.web_ready().await else { return };
                let (api, ui) = (self.api.clone(), self.ui.clone());
                tokio::spawn(async move {
                    match api.my_playlists(&tok).await {
                        Ok(p) => ui.send(Ev::Playlists(p)),
                        Err(e) => ui.send(Ev::Log(format!("Couldn't load playlists: {e:#}"))),
                    }
                });
            }
            Cmd::Cancel(tab) => {
                if let Some(h) = self.tasks.remove(&tab) {
                    h.abort();
                }
            }
            Cmd::Play { uri, position_ms } => {
                if !self.ensure_session().await {
                    return;
                }
                match SpotifyUri::from_uri(&uri) {
                    Ok(id) => {
                        if let Some(l) = &self.live {
                            l.player.load(id, true, position_ms)
                        }
                    }
                    Err(e) => self.ui.send(Ev::Log(format!("Bad track URI {uri}: {e}"))),
                }
            }
            Cmd::Preload { uri } => {
                if let (Some(l), Ok(id)) = (&self.live, SpotifyUri::from_uri(&uri)) {
                    l.player.preload(id);
                }
            }
            Cmd::Pause => self.with_player(|p| p.pause()),
            Cmd::Resume => self.with_player(|p| p.play()),
            Cmd::Stop => self.with_player(|p| p.stop()),
            Cmd::Seek(ms) => self.with_player(|p| p.seek(ms)),
            Cmd::Volume(v) => {
                if let Some(l) = &self.live {
                    l.mixer.set_volume(v);
                    if let Some(c) = l.session.cache() {
                        c.save_volume(v);
                    }
                }
            }
        }
    }

    fn track_task(&mut self, tab: TabId, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        if let Some(old) = self.tasks.remove(&tab) {
            old.abort();
        }
        let h = tokio::spawn(fut);
        self.tasks.retain(|_, h| !h.is_finished());
        self.tasks.insert(tab, h.abort_handle());
    }

    fn with_player(&self, f: impl FnOnce(&Player)) {
        if let Some(l) = &self.live {
            f(&l.player);
        }
    }

    /// Fresh Web API token, reconnecting the session first if it dropped.
    async fn web_ready(&mut self) -> Option<String> {
        if !self.ensure_session().await {
            return None;
        }
        let session = self.live.as_ref()?.session.clone();
        match session.token_provider().get_token(WEB_SCOPES).await {
            Ok(t) => Some(t.access_token),
            Err(e) => {
                self.ui.send(Ev::Log(format!("Couldn't get a Web API token: {e}")));
                None
            }
        }
    }

    async fn ensure_session(&mut self) -> bool {
        let Some(l) = &self.live else {
            self.ui.send(Ev::Log("Not signed in.".into()));
            return false;
        };
        if !l.session.is_invalid() {
            return true;
        }
        self.ui.send(Ev::Status("Connection dropped — reconnecting…".into()));
        let creds = match self.cache().ok().and_then(|c| c.credentials()) {
            Some(c) => c,
            None => {
                self.ui.send(Ev::NeedLogin);
                return false;
            }
        };
        let Ok(cache) = self.cache() else { return false };
        let session = Session::new(session_config(), Some(cache));
        match session.connect(creds, true).await {
            Ok(()) => {
                if let Some(l) = &mut self.live {
                    l.player.set_session(session.clone());
                    l.session = session;
                }
                self.ui.send(Ev::Status("Reconnected.".into()));
                true
            }
            Err(e) => {
                self.ui.send(Ev::Status(format!("Reconnect failed: {e}")));
                false
            }
        }
    }

    fn start_oauth(&mut self) {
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
        let client_id = SessionConfig::default().client_id;
        tokio::task::spawn_blocking(move || {
            let res = (|| -> Result<Credentials> {
                let client = OAuthClientBuilder::new(
                    &client_id,
                    &format!("http://127.0.0.1:{port}/login"),
                    OAUTH_SCOPES.to_vec(),
                )
                .open_in_browser()
                .with_custom_message(SIGNED_IN_PAGE)
                .build()
                .map_err(|e| anyhow!("{e}"))?;
                let tok = client.get_access_token().map_err(|e| anyhow!("{e}"))?;
                Ok(Credentials::with_access_token(tok.access_token))
            })();
            let _ = tx.send((gen, res.map_err(|e| format!("{e:#}"))));
        });
    }

    async fn connect(&mut self, creds: Credentials) {
        match self.try_connect(creds).await {
            Ok(()) => {}
            Err(e) => {
                log::error!("connect failed: {e:#}");
                self.ui.send(Ev::LoginFailed(format!("{e:#}")));
            }
        }
    }

    async fn try_connect(&mut self, creds: Credentials) -> Result<()> {
        let cache = self.cache()?;
        let saved_volume = cache.volume();
        let session = Session::new(session_config(), Some(cache));
        session.connect(creds, true).await.context("Spotify login failed")?;

        let mixer_fn = mixer::find(None).ok_or_else(|| anyhow!("no mixer"))?;
        let mixer = mixer_fn(MixerConfig::default())?;
        let volume = saved_volume.unwrap_or(u16::MAX / 10 * 7);
        mixer.set_volume(volume);
        let backend = audio_backend::find(None).ok_or_else(|| anyhow!("no audio backend"))?;
        let config = PlayerConfig { bitrate: Bitrate::Bitrate320, ..Default::default() };
        let player = Player::new(config, session.clone(), mixer.get_soft_volume(), move || {
            backend(None, AudioFormat::default())
        });

        // Forward player events to the UI.
        let mut events = player.get_player_event_channel();
        let ui = self.ui.clone();
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                let uri = |u: &SpotifyUri| u.to_uri().unwrap_or_default();
                let upd = match ev {
                    PlayerEvent::Loading { track_id, .. } => PlayerUpdate::Loading { uri: uri(&track_id) },
                    PlayerEvent::Playing { track_id, position_ms, .. } => {
                        PlayerUpdate::Playing { uri: uri(&track_id), position_ms }
                    }
                    PlayerEvent::Paused { track_id, position_ms, .. } => {
                        PlayerUpdate::Paused { uri: uri(&track_id), position_ms }
                    }
                    PlayerEvent::Seeked { track_id, position_ms, .. }
                    | PlayerEvent::PositionCorrection { track_id, position_ms, .. }
                    | PlayerEvent::PositionChanged { track_id, position_ms, .. } => {
                        PlayerUpdate::Playing { uri: uri(&track_id), position_ms }
                    }
                    PlayerEvent::Stopped { track_id, .. } => PlayerUpdate::Stopped { uri: uri(&track_id) },
                    PlayerEvent::EndOfTrack { track_id, .. } => PlayerUpdate::EndOfTrack { uri: uri(&track_id) },
                    PlayerEvent::Unavailable { track_id, .. } => PlayerUpdate::Unavailable { uri: uri(&track_id) },
                    PlayerEvent::TimeToPreloadNextTrack { track_id, .. } => {
                        PlayerUpdate::PreloadNext { uri: uri(&track_id) }
                    }
                    _ => continue,
                };
                ui.send(Ev::Player(upd));
            }
        });

        let username = session.username();
        let mut product = session.get_user_attribute("type").unwrap_or_default();
        let mut country = session.country();
        self.live = Some(Live { session, player, mixer });

        // Prefer the display name from the Web API when available.
        let mut user = username;
        if let Some(tok) = self.web_ready().await {
            if let Ok(p) = self.api.profile(&tok).await {
                user = p.display_name;
                if product.is_empty() {
                    product = p.product;
                }
                if country.is_empty() {
                    country = p.country;
                }
            }
        }
        self.ui.send(Ev::LoggedIn { user, product, country, volume });
        Ok(())
    }
}

fn session_config() -> SessionConfig {
    SessionConfig::default()
}

const SIGNED_IN_PAGE: &str = "<!doctype html><html><head><meta charset=utf-8><title>Zest</title></head>\
<body style=\"font-family:Tahoma,Verdana,sans-serif;background:#e8e8e2;display:flex;align-items:center;justify-content:center;height:90vh\">\
<div style=\"background:#fff;border:1px solid #888;padding:24px 32px;box-shadow:3px 3px 0 #aaa\">\
<h2 style=\"margin:0 0 8px;color:#4c8a1c\">&#127819; Zest is connected</h2>\
<p>You're signed in. You can close this tab and go back to Zest.</p></div></body></html>";
