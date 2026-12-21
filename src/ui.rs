//! The egui front-end.

use crate::api::{Item, Kind};
use crate::api::{Device, Playback};
use crate::backend::{Cmd, Ev, TabId, ENGINE_DEVICE};
use crate::engine::EngineState;
use crate::theme::{self, Glyph};
use eframe::egui::{
    self, vec2, Align, Align2, Color32, CornerRadius, Key, Layout, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui,
};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const TIPS: &[&str] = &[
    "Double-click a song to play it right away. Use “Add to Queue” to line it up for later instead.",
    "Right-click any result for more options, such as browsing the whole album.",
    "Press Space to pause or resume, Ctrl+F to jump to the search box, Ctrl+← / Ctrl+→ to skip.",
    "Search for albums or playlists and double-click one to browse everything in it.",
    "Use the filter box to narrow down a big result list without searching again.",
    "Click a column header to sort. Click it again to reverse the order.",
    "Searches like  artist:\"Daft Punk\"  or  year:1999  narrow results down.",
];

#[derive(PartialEq)]
enum Auth {
    Starting,
    NeedSetup,
    NeedLogin,
    Waiting,
    Failed(String),
    In,
}

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Search,
    Library,
    Monitor,
}

#[derive(Clone, Copy, PartialEq)]
enum PlayState {
    Stopped,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Col {
    Quality,
    Name,
    Type,
    Length,
    Artist,
    Album,
    Year,
    Count,
}

impl Col {
    fn title(self, kind: Kind) -> &'static str {
        match self {
            Col::Quality => "Quality",
            Col::Name => "Name",
            Col::Type => "Type",
            Col::Length => "Length",
            Col::Artist => match kind {
                Kind::Playlist => "Owner",
                _ => "Artist",
            },
            Col::Album => "Album",
            Col::Year => "Year",
            Col::Count => match kind {
                Kind::Artist => "Followers",
                _ => "Tracks",
            },
        }
    }
}

fn columns_for(kind: Kind) -> &'static [Col] {
    match kind {
        Kind::Track => &[
            Col::Quality,
            Col::Name,
            Col::Length,
            Col::Artist,
            Col::Album,
            Col::Year,
        ],
        Kind::Album => &[Col::Quality, Col::Name, Col::Artist, Col::Count, Col::Year, Col::Type],
        Kind::Artist => &[Col::Quality, Col::Name, Col::Count, Col::Type],
        Kind::Playlist => &[Col::Name, Col::Artist, Col::Count, Col::Type],
    }
}

struct ResultTab {
    id: TabId,
    title: String,
    kind: Kind,
    items: Vec<Item>,
    seen: HashSet<String>,
    total: u64,
    done: bool,
    error: Option<String>,
    selected: Option<String>,
    filter: String,
    sort: Option<(Col, bool)>,
    /// For browse tabs: what's being browsed.
    source: Option<Item>,
}

impl ResultTab {
    fn new(id: TabId, title: String, kind: Kind) -> Self {
        ResultTab {
            id,
            title,
            kind,
            items: vec![],
            seen: HashSet::new(),
            total: 0,
            done: false,
            error: None,
            selected: None,
            filter: String::new(),
            sort: None,
            source: None,
        }
    }

    /// Indices of visible rows after filtering and sorting.
    fn view(&self) -> Vec<usize> {
        let f = self.filter.to_lowercase();
        let mut v: Vec<usize> = (0..self.items.len())
            .filter(|&i| {
                f.is_empty() || {
                    let it = &self.items[i];
                    it.name.to_lowercase().contains(&f)
                        || it.artist.to_lowercase().contains(&f)
                        || it.album.to_lowercase().contains(&f)
                }
            })
            .collect();
        if let Some((col, asc)) = self.sort {
            let it = &self.items;
            v.sort_by(|&a, &b| {
                let (a, b) = (&it[a], &it[b]);
                let o = match col {
                    Col::Quality => quality(a).cmp(&quality(b)).then(a.popularity.cmp(&b.popularity)),
                    Col::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    Col::Artist => a.artist.to_lowercase().cmp(&b.artist.to_lowercase()),
                    Col::Album => a.album.to_lowercase().cmp(&b.album.to_lowercase()),
                    Col::Length => a.duration_ms.cmp(&b.duration_ms),
                    Col::Year => a.year.cmp(&b.year),
                    Col::Count => a.count.cmp(&b.count),
                    Col::Type => std::cmp::Ordering::Equal,
                };
                if asc {
                    o
                } else {
                    o.reverse()
                }
            });
        }
        v
    }

    fn selected_item(&self) -> Option<&Item> {
        let s = self.selected.as_ref()?;
        self.items.iter().find(|i| &i.uri == s)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum QStatus {
    Queued,
    Connecting,
    Streaming,
    Paused,
    Complete,
    Stopped,
    Unavailable,
}

impl QStatus {
    fn label(self) -> &'static str {
        match self {
            QStatus::Queued => "Queued",
            QStatus::Connecting => "Connecting…",
            QStatus::Streaming => "Streaming",
            QStatus::Paused => "Paused",
            QStatus::Complete => "Complete",
            QStatus::Stopped => "Stopped",
            QStatus::Unavailable => "Unavailable",
        }
    }
    fn active(self) -> bool {
        matches!(self, QStatus::Queued | QStatus::Connecting | QStatus::Streaming | QStatus::Paused)
    }
}

struct QItem {
    item: Item,
    status: QStatus,
    /// Unique per queue entry, so duplicates of one song stay distinct.
    key: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum TabRef {
    Search(usize),
    Library,
}

enum Action {
    Select(TabRef, String),
    Sort(TabRef, Col),
    Activate(TabRef, Item),
    PlayNow(Item),
    Enqueue(Vec<Item>),
    PlayAll(Vec<Item>, usize),
    Browse(Item),
    FindArtist(String),
    Copy(String),
    StopSearch(TabId),
}

pub struct App {
    rt: Option<tokio::runtime::Runtime>,
    cmd: UnboundedSender<Cmd>,
    rx: Receiver<Ev>,
    auth: Auth,
    user: String,
    product: String,
    status: String,
    page: Page,

    query: String,
    search_kind: Kind,
    max_results: u32,
    focus_search: bool,
    tabs: Vec<ResultTab>,
    active_tab: usize,
    next_id: TabId,

    playlists: Vec<Item>,
    playlists_loaded: bool,
    lib_tab: Option<ResultTab>,
    lib_key: String,
    liked_total: Option<u64>,

    queue: Vec<QItem>,
    current: Option<usize>,
    q_selected: Option<u64>,
    next_key: u64,
    play: PlayState,
    pos_ms: u32,
    pos_at: Instant,
    volume: u8,
    vol_dragging: bool,
    shuffle: bool,
    /// When we last asked Spotify to start a track (state polls lag a bit).
    play_requested: Option<Instant>,
    /// Furthest position seen for the current track (to spot its natural end).
    last_progress: u32,
    /// Something not started by Zest is playing (picked on another device).
    external: Option<Item>,
    poll_fast_sent: bool,
    devices: Vec<Device>,
    device_sel: Option<String>,
    client_id_input: String,
    soloist_key_input: String,
    engine: EngineState,
    redirect_uri: String,
    repeat: bool,
    rng: u64,

    log: VecDeque<(String, String)>,
    started: Instant,
    show_about: bool,
    tip: usize,
    copy_buf: Option<String>,
}

impl Drop for App {
    fn drop(&mut self) {
        // Stop audio promptly and don't block the UI thread on shutdown.
        // Closing Zest stops the music, like closing any player would.
        if matches!(self.play, PlayState::Playing | PlayState::Loading) {
            let _ = self.cmd.send(Cmd::Pause);
        }
        let _ = self.cmd.send(Cmd::Shutdown);
        std::thread::sleep(Duration::from_millis(600));
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_millis(300));
        }
    }
}

impl App {
    pub fn new(rt: tokio::runtime::Runtime, cmd: UnboundedSender<Cmd>, rx: Receiver<Ev>) -> Self {
        let demo_var = std::env::var("ZEST_DEMO").unwrap_or_default();
        let demo = !demo_var.is_empty() && demo_var != "0";
        if !demo {
            let _ = cmd.send(Cmd::Startup);
        }
        let mut app = Self::blank(rt, cmd, rx);
        if demo {
            app.load_demo();
            app.page = match demo_var.as_str() {
                "library" => Page::Library,
                "monitor" => Page::Monitor,
                _ => Page::Search,
            };
        }
        app
    }

    /// Offline preview with made-up data (`ZEST_DEMO=1`), for trying the UI
    /// without signing in.
    fn load_demo(&mut self) {
        let songs = [
            ("The Static Hearts", "Dial-Up Love", "Modem Nights", 2001, 214, 81),
            ("Pixel Parade", "Burned CD Summer", "Mixtape Vol. 2", 2003, 187, 64),
            ("Neon Orchard", "Lime Light", "Citrus Season", 2005, 242, 92),
            ("Kilobyte Kids", "Buffering…", "Slow Connection", 2002, 199, 47),
            ("The Static Hearts", "Away Message", "Modem Nights", 2001, 231, 73),
            ("Marina Vale", "Screen Name", "Chatroom Diaries", 2004, 205, 58),
            ("Pixel Parade", "Shared Folder", "Mixtape Vol. 2", 2003, 266, 39),
            ("Juniper & The Jpegs", "Low Bitrate Heart", "Compression", 2006, 178, 66),
            ("Neon Orchard", "Peel", "Citrus Season", 2005, 221, 55),
            ("Kilobyte Kids", "Turbo Button", "Slow Connection", 2002, 193, 88),
            ("Marina Vale", "Firewall", "Chatroom Diaries", 2004, 248, 30),
            ("Juniper & The Jpegs", "Fragmented", "Compression", 2006, 202, 71),
        ];
        let items: Vec<Item> = songs
            .iter()
            .enumerate()
            .map(|(i, (artist, name, album, year, secs, pop))| Item {
                kind: Kind::Track,
                id: format!("demo{i}"),
                uri: format!("spotify:track:demo{i}"),
                name: name.to_string(),
                artist: artist.to_string(),
                album: album.to_string(),
                album_id: format!("album{}", album.len()),
                duration_ms: *secs as u64 * 1000,
                popularity: Some(*pop),
                explicit: i == 7,
                playable: i != 10,
                count: None,
                owner: String::new(),
                year: year.to_string(),
            })
            .collect();
        self.auth = Auth::In;
        self.user = "Demo User".into();
        self.product = "premium".into();
        self.liked_total = Some(1337);
        self.status = "Demo mode: made-up data, nothing is streamed".into();
        let mut t = ResultTab::new(2, "lime".into(), Kind::Track);
        t.items = items.clone();
        t.total = 240;
        t.done = true;
        t.selected = Some(items[2].uri.clone());
        let mut t2 = ResultTab::new(3, "static hearts".into(), Kind::Track);
        t2.items = items.iter().filter(|i| i.artist.contains("Static")).cloned().collect();
        t2.done = false;
        self.tabs = vec![t, t2];
        let mut lib = ResultTab::new(4, "Liked Songs".into(), Kind::Track);
        lib.items = items.clone();
        lib.done = true;
        self.lib_tab = Some(lib);
        self.lib_key = "liked".into();
        self.playlists = ["Road Trip 2004", "Late Night Coding", "Burned CDs", "Chill Lime"]
            .iter()
            .enumerate()
            .map(|(i, n)| Item {
                kind: Kind::Playlist,
                uri: format!("spotify:playlist:demo{i}"),
                name: n.to_string(),
                count: Some(12 + i as u64 * 17),
                owner: "Demo User".into(),
                ..items[0].clone()
            })
            .collect();
        self.playlists_loaded = true;
        for (i, it) in items.iter().take(6).enumerate() {
            let mut q = self.make_q(it.clone());
            q.status = match i {
                0 | 1 => QStatus::Complete,
                2 => QStatus::Streaming,
                _ => QStatus::Queued,
            };
            self.queue.push(q);
        }
        self.current = Some(2);
        self.play = PlayState::Playing;
        self.pos_ms = 97_000;
        self.pos_at = Instant::now();
        self.log("Demo mode started");
    }

    fn blank(rt: tokio::runtime::Runtime, cmd: UnboundedSender<Cmd>, rx: Receiver<Ev>) -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
        App {
            rt: Some(rt),
            cmd,
            rx,
            auth: Auth::Starting,
            user: String::new(),
            product: String::new(),
            status: "Starting up…".into(),
            page: Page::Search,
            query: String::new(),
            search_kind: Kind::Track,
            max_results: 100,
            focus_search: true,
            tabs: vec![],
            active_tab: 0,
            next_id: 1,
            playlists: vec![],
            playlists_loaded: false,
            lib_tab: None,
            lib_key: String::new(),
            liked_total: None,
            queue: vec![],
            current: None,
            q_selected: None,
            next_key: 1,
            play: PlayState::Stopped,
            pos_ms: 0,
            pos_at: Instant::now(),
            volume: 70,
            vol_dragging: false,
            play_requested: None,
            last_progress: 0,
            external: None,
            poll_fast_sent: false,
            devices: vec![],
            device_sel: None,
            client_id_input: String::new(),
            soloist_key_input: String::new(),
            engine: EngineState::Starting,
            redirect_uri: crate::backend::redirect_uri(),
            shuffle: false,
            repeat: false,
            rng: seed,
            log: VecDeque::new(),
            started: Instant::now(),
            show_about: false,
            tip: (seed % TIPS.len() as u64) as usize,
            copy_buf: None,
        }
    }

    fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    fn log(&mut self, msg: impl Into<String>) {
        let t = self.started.elapsed().as_secs();
        let stamp = format!("{:02}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60);
        self.log.push_front((stamp, msg.into()));
        self.log.truncate(500);
    }

    fn new_id(&mut self) -> TabId {
        self.next_id += 1;
        self.next_id
    }

    // ───────────────────────────── events ─────────────────────────────

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Ev::Status(s) => {
                    self.log(s.clone());
                    self.status = s;
                }
                Ev::NeedLogin => {
                    self.auth = Auth::NeedLogin;
                    self.status = "Not signed in".into();
                }
                Ev::LoginWaiting => {
                    self.auth = Auth::Waiting;
                    self.status = "Waiting for you to sign in through your browser…".into();
                }
                Ev::LoginFailed(e) => {
                    self.log(format!("Sign-in failed: {e}"));
                    self.auth = Auth::Failed(friendly_login_error(&e));
                    self.status = "Sign-in failed".into();
                }
                Ev::NeedSetup { redirect_uri } => {
                    self.auth = Auth::NeedSetup;
                    self.redirect_uri = redirect_uri;
                    self.status = "One-time setup needed".into();
                }
                Ev::Engine(state) => {
                    let msg = match &state {
                        EngineState::Starting => "Starting Zest's player…".to_string(),
                        EngineState::Missing => "Zest's player (Spotify Soloist) isn't installed".into(),
                        EngineState::NeedKey { rejected: false } => "Zest's player needs your Soloist key".into(),
                        EngineState::NeedKey { rejected: true } => "Spotify rejected the Soloist key".into(),
                        EngineState::NeedPairing { name } => format!("Zest's player “{name}” is waiting for its one-time sign-in"),
                        EngineState::Ready { name } => format!("Zest's player “{name}” is ready"),
                        EngineState::Expired => "Zest's player build expired; download the latest Soloist".into(),
                        EngineState::Failed(e) => format!("Zest's player stopped: {e}"),
                    };
                    self.log(msg);
                    self.engine = state;
                }
                Ev::Devices { list, selected } => {
                    self.devices = list;
                    self.device_sel = selected;
                }
                Ev::Playback(p) => self.on_playback(p),
                Ev::PlayFailed(msg) => {
                    self.log(format!("Playback problem: {msg}"));
                    self.status = msg;
                    if self.play == PlayState::Loading {
                        self.play = PlayState::Stopped;
                        self.play_requested = None;
                        self.set_cur_status(QStatus::Stopped);
                    }
                }
                Ev::LoggedIn { user, product } => {
                    self.log(format!("Connected as {user}"));
                    self.auth = Auth::In;
                    self.user = user;
                    self.product = product;
                    self.status = "Connected. Search for something to play.".into();
                    self.send(Cmd::Playlists);
                    self.open_liked(false);
                }
                Ev::LoggedOut => self.reset_after_logout(),
                Ev::Results { tab, items, total, done } => {
                    let liked = self.lib_key == "liked"
                        && self.lib_tab.as_ref().is_some_and(|l| l.id == tab);
                    if let Some(t) = self.tab_by_id(tab) {
                        for it in items {
                            if t.seen.insert(it.uri.clone()) {
                                t.items.push(it);
                            }
                        }
                        t.total = t.total.max(total);
                        t.done = done;
                        let n = t.total.max(t.items.len() as u64);
                        if liked {
                            self.liked_total = Some(n);
                        }
                    }
                }
                Ev::TabError { tab, msg } => {
                    self.log(format!("Error: {msg}"));
                    if let Some(t) = self.tab_by_id(tab) {
                        t.error = Some(msg);
                        t.done = true;
                    }
                }
                Ev::Playlists(p) => {
                    self.log(format!("Loaded {} playlists", p.len()));
                    self.playlists = p;
                    self.playlists_loaded = true;
                }
                Ev::Log(s) => self.log(s),
            }
        }
    }

    fn reset_after_logout(&mut self) {
        self.auth = Auth::NeedLogin;
        self.user.clear();
        self.product.clear();
        self.status = "Signed out".into();
        self.tabs.clear();
        self.playlists.clear();
        self.playlists_loaded = false;
        self.lib_tab = None;
        self.lib_key.clear();
        self.liked_total = None;
        self.queue.clear();
        self.current = None;
        self.play = PlayState::Stopped;
        self.pos_ms = 0;
        self.log("Signed out and forgot saved credentials");
    }

    fn tab_by_id(&mut self, id: TabId) -> Option<&mut ResultTab> {
        if self.lib_tab.as_ref().is_some_and(|t| t.id == id) {
            return self.lib_tab.as_mut();
        }
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn cur_uri(&self) -> Option<&str> {
        self.current.and_then(|i| self.queue.get(i)).map(|q| q.item.uri.as_str())
    }

    /// Mirror the player's state into Zest's queue and player bar.
    fn on_playback(&mut self, p: Option<Playback>) {
        let grace = self.play_requested.is_some_and(|t| t.elapsed() < Duration::from_secs(7));
        let Some(p) = p else {
            // Nothing is active in Spotify.
            if !grace && matches!(self.play, PlayState::Playing | PlayState::Paused) {
                self.play = PlayState::Stopped;
                self.set_cur_status(QStatus::Stopped);
            }
            return;
        };
        if !self.vol_dragging {
            if let Some(v) = p.volume {
                self.volume = v;
            }
        }
        let Some(item) = p.item.clone() else { return };
        let state = if p.is_playing { PlayState::Playing } else { PlayState::Paused };
        let cur = self.current.and_then(|i| self.queue.get(i)).map(|q| q.item.clone());

        // 1. Spotify is playing our current song.
        if let Some(c) = cur.as_ref().filter(|c| c.uri == item.uri) {
            self.external = None;
            let dur = c.duration_ms as u32;
            let near_end = dur > 0 && self.last_progress + 5000 >= dur;
            let at_rest = p.progress_ms == 0 || p.progress_ms + 1500 >= dur;
            if !p.is_playing && !grace && near_end && at_rest && self.play == PlayState::Playing {
                // It finished and Spotify stopped: carry on with our queue.
                self.set_cur_status(QStatus::Complete);
                self.advance(true);
                return;
            }
            if p.is_playing || !grace {
                self.play = state;
                self.play_requested = None;
                self.set_cur_status(if p.is_playing { QStatus::Streaming } else { QStatus::Paused });
            }
            self.pos_ms = p.progress_ms;
            self.pos_at = Instant::now();
            self.last_progress = p.progress_ms;
            return;
        }

        // 2. Spotify moved on to a song we lined up for it.
        let expected = if self.shuffle {
            self.queue.iter().position(|q| q.status == QStatus::Queued && q.item.uri == item.uri)
        } else {
            self.peek_next().filter(|&i| self.queue[i].item.uri == item.uri)
        };
        if let (Some(i), false) = (expected, grace) {
            self.set_cur_status(QStatus::Complete);
            self.current = Some(i);
            self.queue[i].status = if p.is_playing { QStatus::Streaming } else { QStatus::Paused };
            self.play = state;
            self.external = None;
            self.pos_ms = p.progress_ms;
            self.pos_at = Instant::now();
            self.last_progress = p.progress_ms;
            self.status = format!("Now playing: {}", display_name(&self.queue[i].item));
            return;
        }
        if grace {
            return; // our play request hasn't taken effect yet
        }

        // 3. Our song ended and Spotify wandered off (autoplay): resume our queue.
        if let Some(c) = &cur {
            let dur = c.duration_ms as u32;
            if self.play == PlayState::Playing && self.external.is_none() && dur > 0 && self.last_progress + 5000 >= dur {
                self.set_cur_status(QStatus::Complete);
                self.advance(true);
                return;
            }
        }

        // 4. Something else was picked from another Spotify app (e.g. a phone).
        if self.external.as_ref().is_none_or(|e| e.uri != item.uri) {
            self.log(format!("Now playing “{}” (picked outside Zest)", display_name(&item)));
        }
        if self.current.is_some() && self.external.is_none() {
            self.set_cur_status(QStatus::Stopped);
        }
        self.external = Some(item);
        self.play = state;
        self.pos_ms = p.progress_ms;
        self.pos_at = Instant::now();
    }

    fn set_cur_status(&mut self, s: QStatus) {
        if let Some(q) = self.current.and_then(|i| self.queue.get_mut(i)) {
            q.status = s;
        }
    }

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    /// Next queue index for in-order playback.
    fn peek_next(&self) -> Option<usize> {
        let start = self.current.map(|c| c + 1).unwrap_or(0);
        (start..self.queue.len()).find(|&i| self.queue[i].status == QStatus::Queued).or_else(|| {
            if self.repeat {
                (0..self.queue.len()).find(|&i| self.queue[i].item.playable && Some(i) != self.current)
            } else {
                None
            }
        })
    }

    fn pick_next(&mut self) -> Option<usize> {
        if !self.shuffle {
            return self.peek_next();
        }
        let mut pending: Vec<usize> = (0..self.queue.len())
            .filter(|&i| self.queue[i].status == QStatus::Queued && Some(i) != self.current)
            .collect();
        if pending.is_empty() && self.repeat {
            for q in &mut self.queue {
                if q.status == QStatus::Complete {
                    q.status = QStatus::Queued;
                }
            }
            pending = (0..self.queue.len())
                .filter(|&i| self.queue[i].status == QStatus::Queued && Some(i) != self.current)
                .collect();
        }
        if pending.is_empty() {
            None
        } else {
            let r = self.rand() as usize % pending.len();
            Some(pending[r])
        }
    }

    fn advance(&mut self, auto: bool) {
        match self.pick_next() {
            Some(i) => self.play_index(i),
            None if auto => {
                self.play = PlayState::Stopped;
                self.pos_ms = 0;
                self.status = "Queue finished".into();
                // Don't let Spotify's autoplay carry on behind our back.
                self.send(Cmd::Pause);
            }
            None => {}
        }
    }

    /// Upcoming songs after `i`, in the order Zest will play them.
    fn upcoming(&mut self, i: usize) -> Vec<String> {
        let mut idx: Vec<usize> = (i + 1..self.queue.len())
            .chain(0..i)
            .filter(|&j| self.queue[j].status == QStatus::Queued)
            .filter(|&j| j > i || self.repeat)
            .collect();
        if self.shuffle {
            for k in (1..idx.len()).rev() {
                let r = (self.rand() % (k as u64 + 1)) as usize;
                idx.swap(k, r);
            }
        }
        idx.truncate(60);
        idx.into_iter().map(|j| self.queue[j].item.uri.clone()).collect()
    }

    fn play_index(&mut self, i: usize) {
        if let Some(c) = self.current.filter(|&c| c != i) {
            if let Some(q) = self.queue.get_mut(c) {
                if matches!(q.status, QStatus::Connecting | QStatus::Streaming | QStatus::Paused) {
                    q.status = QStatus::Complete;
                }
            }
        }
        let Some(q) = self.queue.get(i) else { return };
        if !q.item.playable {
            return;
        }
        let name = display_name(&q.item);
        let mut uris = vec![q.item.uri.clone()];
        self.queue[i].status = QStatus::Connecting;
        self.current = Some(i);
        // Hand Spotify the songs that follow too, so tracks flow without gaps.
        uris.extend(self.upcoming(i));
        self.play = PlayState::Loading;
        self.play_requested = Some(Instant::now());
        self.external = None;
        self.pos_ms = 0;
        self.last_progress = 0;
        self.pos_at = Instant::now();
        self.status = format!("Now playing: {name}");
        self.send(Cmd::Play { uris, position_ms: 0 });
    }

    fn make_q(&mut self, item: Item) -> QItem {
        self.next_key += 1;
        let status = if item.playable { QStatus::Queued } else { QStatus::Unavailable };
        QItem { item, status, key: self.next_key }
    }

    fn play_now(&mut self, item: Item) {
        if !item.playable {
            self.log(format!("“{}” can't be played in your region", item.name));
            return;
        }
        let at = self.current.map(|c| c + 1).unwrap_or(self.queue.len());
        let q = self.make_q(item);
        self.queue.insert(at, q);
        self.play_index(at);
    }

    fn enqueue(&mut self, items: Vec<Item>) {
        let tracks: Vec<Item> = items.into_iter().filter(|i| i.kind == Kind::Track).collect();
        let n = tracks.len();
        for it in tracks {
            let q = self.make_q(it);
            self.queue.push(q);
        }
        let msg = if n == 1 { "Added 1 song to the queue".to_string() } else { format!("Added {n} songs to the queue") };
        self.log(msg.clone());
        self.status = msg;
        if self.current.is_none() || self.play == PlayState::Stopped {
            if let Some(i) = (0..self.queue.len()).find(|&i| self.queue[i].status == QStatus::Queued) {
                self.play_index(i);
            }
        }
    }

    /// Drop everything still queued and line up `items` from `start`.
    fn play_all(&mut self, items: Vec<Item>, start: usize) {
        let cur_key = self.current.map(|c| self.queue[c].key);
        self.queue.retain(|q| q.status != QStatus::Queued);
        self.current = cur_key.and_then(|k| self.queue.iter().position(|q| q.key == k));
        let base = self.queue.len();
        let items: Vec<Item> = items.into_iter().filter(|i| i.kind == Kind::Track).collect();
        let n = items.len().saturating_sub(start);
        for it in items.into_iter().skip(start) {
            let q = self.make_q(it);
            self.queue.push(q);
        }
        self.log(format!("Queued {n} song(s)"));
        let first = if self.shuffle {
            let pending: Vec<usize> =
                (base..self.queue.len()).filter(|&i| self.queue[i].status == QStatus::Queued).collect();
            if pending.is_empty() {
                None
            } else {
                let r = self.rand() as usize % pending.len();
                Some(pending[r])
            }
        } else {
            (base..self.queue.len()).find(|&i| self.queue[i].status == QStatus::Queued)
        };
        if let Some(i) = first {
            self.play_index(i);
        }
    }

    fn toggle_play(&mut self) {
        match self.play {
            PlayState::Playing => {
                self.send(Cmd::Pause);
                self.pos_ms = self.position_ms();
                self.pos_at = Instant::now();
                self.play = PlayState::Paused;
                if self.external.is_none() {
                    self.set_cur_status(QStatus::Paused);
                }
            }
            PlayState::Paused => {
                self.send(Cmd::Resume);
                self.pos_at = Instant::now();
                self.play = PlayState::Playing;
                if self.external.is_none() {
                    self.set_cur_status(QStatus::Streaming);
                }
            }
            PlayState::Loading => {}
            PlayState::Stopped => match self.current {
                Some(c) => self.play_index(c),
                None => self.advance(false),
            },
        }
    }

    fn stop(&mut self) {
        if matches!(self.play, PlayState::Playing | PlayState::Loading) {
            self.send(Cmd::Pause);
        }
        self.send(Cmd::Seek(0));
        self.play = PlayState::Stopped;
        self.pos_ms = 0;
        self.last_progress = 0;
        if self.external.is_none() {
            self.set_cur_status(QStatus::Stopped);
        }
    }

    fn prev(&mut self) {
        if self.position_ms() > 3000 {
            self.send(Cmd::Seek(0));
            self.pos_ms = 0;
            self.pos_at = Instant::now();
            return;
        }
        if let Some(c) = self.current {
            if let Some(p) = (0..c).rev().find(|&i| self.queue[i].item.playable) {
                self.play_index(p);
            }
        }
    }

    fn position_ms(&self) -> u32 {
        let extra = if self.play == PlayState::Playing { self.pos_at.elapsed().as_millis() as u32 } else { 0 };
        let p = self.pos_ms.saturating_add(extra);
        match self.shown_item() {
            Some(it) if it.duration_ms > 0 => p.min(it.duration_ms as u32),
            _ => p,
        }
    }

    /// What the player shows: a song picked outside Zest, or ours.
    fn shown_item(&self) -> Option<&Item> {
        self.external.as_ref().or_else(|| self.current.and_then(|i| self.queue.get(i)).map(|q| &q.item))
    }

    fn start_search(&mut self) {
        let q = self.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        let id = self.new_id();
        let kind = self.search_kind;
        self.tabs.push(ResultTab::new(id, q.clone(), kind));
        self.active_tab = self.tabs.len() - 1;
        self.page = Page::Search;
        self.log(format!("Searching {} for “{q}”", kind_plural(kind)));
        self.status = format!("Searching for “{q}”…");
        self.send(Cmd::Search { tab: id, query: q, kind, max: self.max_results });
    }

    fn open_browse(&mut self, item: Item) {
        match item.kind {
            Kind::Album | Kind::Playlist => {
                let id = self.new_id();
                let mut t = ResultTab::new(id, format!("Browse: {}", item.name), Kind::Track);
                t.source = Some(item.clone());
                self.tabs.push(t);
                self.active_tab = self.tabs.len() - 1;
                self.page = Page::Search;
                self.log(format!("Browsing {} “{}”", item.kind.api_name(), item.name));
                self.send(Cmd::Browse { tab: id, item });
            }
            Kind::Artist => self.find_artist(item.name),
            Kind::Track => {
                if !item.album_id.is_empty() {
                    let mut album = item.clone();
                    album.kind = Kind::Album;
                    album.id = item.album_id.clone();
                    album.uri = format!("spotify:album:{}", item.album_id);
                    album.name = item.album.clone();
                    self.open_browse(album);
                }
            }
        }
    }

    fn find_artist(&mut self, artist: String) {
        let first = artist.split(", ").next().unwrap_or(&artist).to_string();
        self.query = format!("artist:\"{first}\"");
        self.search_kind = Kind::Track;
        self.start_search();
    }

    fn open_liked(&mut self, switch: bool) {
        let id = self.new_id();
        if let Some(old) = &self.lib_tab {
            self.send(Cmd::Cancel(old.id));
        }
        self.lib_tab = Some(ResultTab::new(id, "Liked Songs".into(), Kind::Track));
        self.lib_key = "liked".into();
        self.send(Cmd::Liked { tab: id });
        if switch {
            self.page = Page::Library;
        }
    }

    fn open_playlist_in_library(&mut self, pl: Item) {
        let id = self.new_id();
        if let Some(old) = &self.lib_tab {
            self.send(Cmd::Cancel(old.id));
        }
        let mut t = ResultTab::new(id, pl.name.clone(), Kind::Track);
        t.source = Some(pl.clone());
        self.lib_tab = Some(t);
        self.lib_key = pl.uri.clone();
        self.send(Cmd::Browse { tab: id, item: pl });
    }

    fn apply(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Select(r, uri) => {
                    if let Some(t) = self.tab_mut(r) {
                        t.selected = Some(uri);
                    }
                }
                Action::Sort(r, col) => {
                    if let Some(t) = self.tab_mut(r) {
                        t.sort = match t.sort {
                            Some((c, asc)) if c == col => Some((col, !asc)),
                            _ => Some((col, matches!(col, Col::Name | Col::Artist | Col::Album | Col::Type))),
                        };
                    }
                }
                Action::Activate(r, item) => match item.kind {
                    Kind::Track if r == TabRef::Library => {
                        // Library: play this one and line up the rest of the list.
                        if let Some(t) = &self.lib_tab {
                            let list: Vec<Item> = t.view().iter().map(|&i| t.items[i].clone()).collect();
                            let start = list.iter().position(|i| i.uri == item.uri).unwrap_or(0);
                            self.play_all(list, start);
                        }
                    }
                    Kind::Track => self.play_now(item),
                    _ => self.open_browse(item),
                },
                Action::PlayNow(item) => self.play_now(item),
                Action::Enqueue(items) => self.enqueue(items),
                Action::PlayAll(items, start) => self.play_all(items, start),
                Action::Browse(item) => self.open_browse(item),
                Action::FindArtist(a) => self.find_artist(a),
                Action::Copy(s) => {
                    self.log(format!("Copied {s}"));
                    self.status = "Link copied to clipboard".into();
                    self.copy_buf = Some(s);
                }
                Action::StopSearch(id) => {
                    self.send(Cmd::Cancel(id));
                    if let Some(t) = self.tab_by_id(id) {
                        t.done = true;
                    }
                }
            }
        }
    }

    fn tab_mut(&mut self, r: TabRef) -> Option<&mut ResultTab> {
        match r {
            TabRef::Search(i) => self.tabs.get_mut(i),
            TabRef::Library => self.lib_tab.as_mut(),
        }
    }

    fn any_loading(&self) -> bool {
        self.tabs.iter().any(|t| !t.done) || self.lib_tab.as_ref().is_some_and(|t| !t.done)
    }
}

// ───────────────────────────── helpers ─────────────────────────────

fn friendly_login_error(e: &str) -> String {
    let l = e.to_lowercase();
    if l.contains("premium") {
        "Spotify only lets third-party players stream on Premium accounts. Sign in with a Premium account to play music.".into()
    } else if l.contains("bind") || l.contains("address already in use") {
        format!(
            "Couldn't listen for the browser sign-in on port {}. Close whatever is using it, or set ZEST_OAUTH_PORT.",
            std::env::var("ZEST_OAUTH_PORT").unwrap_or_else(|_| "5588".into())
        )
    } else if l.contains("restarted") || (l.contains("code") && l.contains("pars")) {
        "The browser sign-in was cancelled. Try again.".into()
    } else {
        e.to_string()
    }
}

fn kind_plural(k: Kind) -> &'static str {
    match k {
        Kind::Track => "songs",
        Kind::Album => "albums",
        Kind::Artist => "artists",
        Kind::Playlist => "playlists",
    }
}

fn display_name(it: &Item) -> String {
    if it.kind == Kind::Track && !it.artist.is_empty() {
        format!("{} - {}", it.artist, it.name)
    } else {
        it.name.clone()
    }
}

fn quality(it: &Item) -> u32 {
    match it.popularity {
        Some(p) => 1 + (p * 4 / 101).min(3),
        None => 3,
    }
}

fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn type_label(it: &Item) -> &'static str {
    match it.kind {
        Kind::Track => "song",
        Kind::Album => "album",
        Kind::Artist => "artist",
        Kind::Playlist => "playlist",
    }
}

fn open_url_for(uri: &str) -> String {
    let parts: Vec<&str> = uri.split(':').collect();
    if parts.len() >= 3 {
        format!("https://open.spotify.com/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        uri.to_string()
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Split `avail` into a main area and a fixed-height footer strip.
fn split_footer(avail: Rect, footer_h: f32) -> (Rect, Rect) {
    let main = Rect::from_min_max(avail.min, egui::pos2(avail.right(), avail.bottom() - footer_h));
    let foot = Rect::from_min_max(egui::pos2(avail.left(), avail.bottom() - footer_h + 4.0), avail.max);
    (main, foot)
}

fn child(ui: &mut Ui, r: Rect, layout: Layout) -> Ui {
    ui.new_child(egui::UiBuilder::new().max_rect(r).layout(layout))
}

fn frame(fill: Color32, margin: egui::Margin) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(margin)
}

fn m4(left: i8, right: i8, top: i8, bottom: i8) -> egui::Margin {
    egui::Margin { left, right, top, bottom }
}

// ───────────────────────────── drawing ─────────────────────────────

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        let ctx = ui.ctx().clone();
        if let Some(s) = self.copy_buf.take() {
            ctx.copy_text(s);
        }
        if self.auth == Auth::In {
            self.shortcuts(&ctx);
            let fast = matches!(self.play, PlayState::Playing | PlayState::Loading);
            if fast != self.poll_fast_sent {
                self.poll_fast_sent = fast;
                self.send(Cmd::PollFast(fast));
            }
        }
        if matches!(self.play, PlayState::Playing | PlayState::Loading)
            || self.any_loading()
            || matches!(self.auth, Auth::Waiting | Auth::Starting)
        {
            ctx.request_repaint_after(Duration::from_millis(40));
        }

        egui::Panel::top("menu")
            .frame(frame(theme::PANEL, egui::Margin::symmetric(4, 1)))
            .show(ui, |ui| self.menu_bar(ui));

        egui::Panel::bottom("status")
            .exact_size(24.0)
            .frame(frame(theme::WINDOW, egui::Margin::symmetric(4, 2)))
            .show(ui, |ui| self.status_bar(ui));

        if self.auth != Auth::In {
            egui::CentralPanel::no_frame()
                .frame(egui::Frame::new().fill(theme::WINDOW))
                .show(ui, |ui| self.login_screen(ui));
            return;
        }

        egui::Panel::top("toolbar")
            .exact_size(74.0)
            .frame(frame(theme::WINDOW, egui::Margin::symmetric(8, 4)))
            .show(ui, |ui| self.toolbar(ui));

        if !matches!(self.engine, EngineState::Ready { .. }) {
            egui::Panel::top("engine_banner")
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(0xFF, 0xF8, 0xD2))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(0xC9, 0xB9, 0x6A)))
                        .inner_margin(egui::Margin::symmetric(12, 8)),
                )
                .show(ui, |ui| self.engine_banner(ui));
        }

        if self.page != Page::Monitor {
            egui::Panel::bottom("downloads")
                .resizable(true)
                .default_size(210.0)
                .min_size(120.0)
                .frame(frame(theme::WINDOW, m4(6, 6, 4, 4)))
                .show(ui, |ui| self.downloads(ui));
        }

        let mut actions = vec![];
        match self.page {
            Page::Search => {
                egui::Panel::left("search_side")
                    .resizable(false)
                    .exact_size(220.0)
                    .frame(frame(theme::WINDOW, m4(6, 4, 4, 4)))
                    .show(ui, |ui| self.search_sidebar(ui));
                egui::CentralPanel::no_frame()
                    .frame(frame(theme::WINDOW, m4(2, 6, 4, 2)))
                    .show(ui, |ui| self.search_results(ui, &mut actions));
            }
            Page::Library => {
                egui::Panel::left("lib_side")
                    .resizable(true)
                    .default_size(240.0)
                    .frame(frame(theme::WINDOW, m4(6, 4, 4, 4)))
                    .show(ui, |ui| self.library_sidebar(ui));
                egui::CentralPanel::no_frame()
                    .frame(frame(theme::WINDOW, m4(2, 6, 4, 2)))
                    .show(ui, |ui| self.library_main(ui, &mut actions));
            }
            Page::Monitor => {
                egui::CentralPanel::no_frame()
                    .frame(frame(theme::WINDOW, egui::Margin::same(6)))
                    .show(ui, |ui| self.monitor(ui));
            }
        }
        self.apply(actions);

        if self.show_about {
            let mut open = true;
            egui::Window::new("About Zest")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .show(&ctx, |ui| {
                    ui.set_max_width(380.0);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
                        theme::logo(ui.painter(), r.center(), 26.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Zest 0.1").font(theme::bold(18.0)));
                            ui.label("Spotify, the old-fashioned way.");
                            ui.label(
                                RichText::new("Rust · librespot playback · egui interface")
                                    .small()
                                    .color(theme::TEXT_DIM),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    ui.label(
                        "Zest is a retro front end for your Spotify account. Music streams through the \
                         Spotify's own headless player (Soloist) in the background; nothing is downloaded.",
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new("Shortcuts").strong());
                    ui.label("Space: play/pause · Ctrl+F: search · Ctrl+←/→: previous/next");
                });
            self.show_about = open;
        }
    }
}

impl App {
    /// Guidance while Zest's player (Soloist) isn't ready.
    fn engine_banner(&mut self, ui: &mut Ui) {
        let heading = |ui: &mut Ui, t: &str| {
            ui.label(RichText::new(t).font(theme::bold(13.0)));
        };
        match self.engine.clone() {
            EngineState::Starting => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label("Starting Zest's player…");
                });
            }
            EngineState::Missing | EngineState::Expired => {
                let expired = self.engine == EngineState::Expired;
                heading(
                    ui,
                    if expired {
                        "Zest's player needs updating (Spotify Soloist builds last 90 days)"
                    } else {
                        "Zest's player isn't installed yet"
                    },
                );
                ui.label(
                    "Zest plays music with Spotify Soloist, Spotify's official background player. \
                     Spotify asks each user to download it themselves:",
                );
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open Soloist download page").clicked() {
                        let _ = open::that(crate::engine::DOWNLOAD_PAGE);
                    }
                    ui.label("Download the Linux x86_64 build, extract it, and put the");
                    ui.label(RichText::new("soloist").monospace());
                    ui.label("file in");
                    ui.label(RichText::new("~/.local/bin/").monospace());
                    if ui.button("Check again").clicked() {
                        self.send(Cmd::EngineRetry);
                    }
                });
            }
            EngineState::NeedKey { rejected } => {
                if rejected {
                    heading(ui, "Spotify didn't accept that Soloist key. Please enter it again");
                    ui.label(
                        RichText::new(
                            "Use the key from the “Spotify Soloist API Key” page (not your app's Client ID \
                             or Client Secret), generated while logged in to the same Premium account you \
                             pair from your phone. If unsure, generate a fresh key.",
                        )
                        .color(theme::ERROR),
                    );
                } else {
                    heading(ui, "Zest's player needs your Spotify Soloist key (one time)");
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("1.");
                    if ui.button("Open Soloist key page").clicked() {
                        let _ = open::that(crate::engine::KEY_PAGE);
                    }
                    ui.label("Log in, accept the terms, and click Generate. 2. Paste the key here:");
                });
                ui.horizontal(|ui| {
                    let te = ui.add(
                        egui::TextEdit::singleline(&mut self.soloist_key_input)
                            .password(true)
                            .desired_width(320.0)
                            .hint_text("Soloist API key"),
                    );
                    let ok = !self.soloist_key_input.trim().is_empty();
                    let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let btn = egui::Button::new(RichText::new("Save Key").strong().color(Color32::WHITE))
                        .fill(if ok { theme::LIME_DARK } else { Color32::from_gray(0xA8) });
                    if (ui.add_enabled(ok, btn).clicked() || (enter && ok)) && ok {
                        let key = std::mem::take(&mut self.soloist_key_input);
                        self.send(Cmd::SaveSoloistKey(key.trim().to_string()));
                        self.engine = EngineState::Starting;
                    }
                });
                ui.label(
                    RichText::new("The key is stored by Soloist itself (not by Zest) and is never shown on screen.")
                        .small()
                        .color(theme::TEXT_DIM),
                );
            }
            EngineState::NeedPairing { name } => {
                heading(ui, "Last step: sign in Zest's player (one time)");
                ui.label(format!(
                    "Soloist signs in through Spotify Connect. On your phone (on the same Wi-Fi as this \
                     computer), open Spotify, tap the speaker/devices icon and choose “{name}”. \
                     Zest picks it up automatically; after that you won't need your phone again."
                ));
            }
            EngineState::Failed(e) => {
                heading(ui, "Zest's player stopped");
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(e).color(theme::ERROR));
                    if ui.button("Try again").clicked() {
                        self.send(Cmd::EngineRetry);
                    }
                });
            }
            EngineState::Ready { .. } => {}
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        let (space, ctrl_f, ctrl_right, ctrl_left) = ctx.input(|i| {
            (
                i.key_pressed(Key::Space),
                i.modifiers.command && i.key_pressed(Key::F),
                i.modifiers.command && i.key_pressed(Key::ArrowRight),
                i.modifiers.command && i.key_pressed(Key::ArrowLeft),
            )
        });
        if space && !typing {
            self.toggle_play();
        }
        if ctrl_f {
            self.page = Page::Search;
            self.focus_search = true;
        }
        if ctrl_right {
            self.advance(false);
        }
        if ctrl_left {
            self.prev();
        }
    }

    fn menu_bar(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if self.auth == Auth::In {
                    if ui.button("Sign In Again").clicked() {
                        self.send(Cmd::Login);
                    }
                    if ui.button("Sign Out").clicked() {
                        self.send(Cmd::Logout);
                    }
                }
                if ui.button("Change Spotify App (Client ID)…").clicked() {
                    self.send(Cmd::ResetSetup);
                }
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            if self.auth != Auth::In {
                return;
            }
            ui.menu_button("View", |ui| {
                for (p, n) in [(Page::Search, "Search"), (Page::Library, "Library"), (Page::Monitor, "Monitor")] {
                    if ui.radio(self.page == p, n).clicked() {
                        self.page = p;
                    }
                }
            });
            ui.menu_button("Playback", |ui| {
                if ui.button("Play / Pause          Space").clicked() {
                    self.toggle_play();
                }
                if ui.button("Next                  Ctrl+→").clicked() {
                    self.advance(false);
                }
                if ui.button("Previous              Ctrl+←").clicked() {
                    self.prev();
                }
                if ui.button("Stop").clicked() {
                    self.stop();
                }
                ui.separator();
                ui.checkbox(&mut self.shuffle, "Shuffle");
                ui.checkbox(&mut self.repeat, "Repeat queue");
            });
            ui.menu_button("Tools", |ui| {
                if ui.button("Reload Library").clicked() {
                    self.send(Cmd::Playlists);
                    self.open_liked(true);
                }
                if ui.button("Close All Search Tabs").clicked() {
                    for t in &self.tabs {
                        let _ = self.cmd.send(Cmd::Cancel(t.id));
                    }
                    self.tabs.clear();
                }
            });
            ui.menu_button("Player", |ui| {
                if ui.button("Check Zest's Player Again").clicked() {
                    self.send(Cmd::EngineRetry);
                }
                if ui.button("Enter a New Soloist Key…").clicked() {
                    self.engine = EngineState::NeedKey { rejected: false };
                }
                if ui.button("Download Latest Soloist…").clicked() {
                    let _ = open::that(crate::engine::DOWNLOAD_PAGE);
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About Zest").clicked() {
                    self.show_about = true;
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let seg = |ui: &mut Ui, w: f32, f: &mut dyn FnMut(&mut Ui)| {
                let (r, _) = ui.allocate_exact_size(vec2(w, 19.0), Sense::hover());
                theme::sunken(ui.painter(), r, theme::PANEL);
                let mut c = child(ui, r.shrink2(vec2(5.0, 1.0)), Layout::left_to_right(Align::Center));
                f(&mut c);
            };
            let blink = (((self.started.elapsed().as_millis() / 300) % 6) as u32, "Connecting…");
            let (level, label) = match (&self.auth, &self.engine) {
                (Auth::In, EngineState::Ready { .. }) => (5, "Player: Ready"),
                (Auth::In, EngineState::Starting) => (blink.0, "Player: starting…"),
                (Auth::In, EngineState::NeedPairing { .. }) => (2, "Player: needs sign-in"),
                (Auth::In, EngineState::NeedKey { .. }) => (1, "Player: needs key"),
                (Auth::In, EngineState::Missing) => (0, "Player: not installed"),
                (Auth::In, EngineState::Expired) => (0, "Player: expired"),
                (Auth::In, _) => (0, "Player: stopped"),
                (auth, _) => match auth {
                Auth::Waiting | Auth::Starting => {
                    (((self.started.elapsed().as_millis() / 300) % 6) as u32, "Connecting…")
                }
                _ => (0, "Offline"),
                },
            };
            seg(ui, 180.0, &mut |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 14.0), Sense::hover());
                theme::signal_bars(ui.painter(), r.left_bottom() + vec2(0.0, -1.0), level);
                ui.label(RichText::new(label).small());
            });
            let who = if self.auth == Auth::In {
                let p = if self.product.is_empty() { String::new() } else { format!(" · {}", capitalize(&self.product)) };
                format!("{}{}", self.user, p)
            } else {
                "Not signed in".into()
            };
            seg(ui, 190.0, &mut |ui| {
                ui.add(egui::Label::new(RichText::new(&who).small()).truncate());
            });
            if self.auth == Auth::In {
                let name = self
                    .device_sel
                    .as_ref()
                    .and_then(|id| self.devices.iter().find(|d| &d.id == id))
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| "Zest player (this computer)".into());
                let mut pick = None;
                let mut refresh = false;
                seg(ui, 230.0, &mut |ui| {
                    ui.label(RichText::new("Speaker:").small());
                    egui::ComboBox::from_id_salt("device")
                        .selected_text(RichText::new(&name).small())
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(self.device_sel.is_none(), "Zest player (this computer)").clicked() {
                                pick = Some(ENGINE_DEVICE.to_string());
                            }
                            for d in &self.devices {
                                let label = format!("{} ({})", d.name, d.kind);
                                if ui.selectable_label(self.device_sel.as_deref() == Some(d.id.as_str()), label).clicked() {
                                    pick = Some(d.id.clone());
                                }
                            }
                            if self.devices.is_empty() {
                                ui.label(RichText::new("Other Spotify speakers on your account show up here").small());
                            }
                            ui.separator();
                            if ui.button("Refresh list").clicked() {
                                refresh = true;
                            }
                        });
                });
                if let Some(id) = pick {
                    self.device_sel = (id != ENGINE_DEVICE).then(|| id.clone());
                    self.send(Cmd::SelectDevice(id));
                }
                if refresh {
                    self.send(Cmd::RefreshDevices);
                }
            }
            let lib = match self.liked_total {
                Some(n) => format!("Library: {} liked songs", fmt_count(n)),
                None => "Library: —".into(),
            };
            seg(ui, 170.0, &mut |ui| {
                ui.label(RichText::new(&lib).small());
            });
            let w = ui.available_width() - 2.0;
            let status = self.status.clone();
            seg(ui, w.max(50.0), &mut |ui| {
                ui.add(egui::Label::new(RichText::new(&status).small()).truncate());
            });
        });
    }

    fn setup_screen(&mut self, ui: &mut Ui) {
        let avail = ui.max_rect();
        let size = vec2(600.0f32.min(avail.width() - 20.0), 430.0f32.min(avail.height() - 20.0));
        let r = Rect::from_center_size(avail.center(), size);
        let p = ui.painter();
        p.rect_filled(r.translate(vec2(4.0, 4.0)), 0.0, Color32::from_black_alpha(40));
        p.rect_filled(r, 0.0, theme::PANEL);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let mut ui = child(ui, r, Layout::top_down(Align::Min));
        theme::title_bar(&mut ui, "Zest — One-Time Setup");
        let mut ui = child(&mut ui, r.shrink2(vec2(18.0, 0.0)).with_min_y(r.top() + 34.0), Layout::top_down(Align::Min));
        ui.horizontal(|ui| {
            let (lr, _) = ui.allocate_exact_size(vec2(46.0, 46.0), Sense::hover());
            theme::logo(ui.painter(), lr.center(), 21.0);
            ui.vertical(|ui| {
                ui.label(RichText::new("Connect Zest to Spotify").font(theme::bold(17.0)));
                ui.label(
                    RichText::new("Free, about two minutes, and only needed once.").color(theme::TEXT_DIM),
                );
            });
        });
        ui.add_space(6.0);
        ui.label(
            "Zest needs its own connection to Spotify for searching and browsing. \
             Spotify asks you to create that yourself:",
        );
        ui.add_space(8.0);

        let step = |ui: &mut Ui, n: &str, text: &str| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(n).font(theme::bold(13.0)).color(theme::LIME_DARK));
                ui.label(text);
            });
        };
        step(&mut ui, "1.", "Open the Spotify developer dashboard and log in with your Spotify account.");
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            if ui.button("Open Developer Dashboard").clicked() {
                let _ = open::that("https://developer.spotify.com/dashboard");
            }
        });
        ui.add_space(4.0);
        step(
            &mut ui,
            "2.",
            "Click “Create app”. Any name and description work (e.g. “Zest”). Under Redirect URIs, add exactly:",
        );
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            let mut uri = self.redirect_uri.clone();
            ui.add(egui::TextEdit::singleline(&mut uri).font(egui::TextStyle::Monospace).desired_width(260.0));
            if ui.button("Copy").clicked() {
                self.copy_buf = Some(self.redirect_uri.clone());
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            ui.label("Tick “Web API”, accept the terms, and click Save.");
        });
        ui.add_space(4.0);
        step(&mut ui, "3.", "Open the app's Settings, copy its Client ID and paste it here:");
        let id = self.client_id_input.trim().to_string();
        let valid = id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit());
        let mut go = false;
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            let te = ui.add(
                egui::TextEdit::singleline(&mut self.client_id_input)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(300.0)
                    .hint_text("32-character Client ID"),
            );
            go |= te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && valid;
            let btn = egui::Button::new(RichText::new("Save & Sign In").strong().color(Color32::WHITE))
                .fill(if valid { theme::LIME_DARK } else { Color32::from_gray(0xA8) });
            go |= ui.add_enabled(valid, btn).clicked();
        });
        if !id.is_empty() && !valid {
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                ui.label(RichText::new("A Client ID is 32 letters and numbers (0–9, a–f).").small().color(theme::ERROR));
            });
        }
        if let Auth::Failed(e) = &self.auth {
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(e).color(theme::ERROR)).wrap());
        }
        ui.add_space(10.0);
        ui.label(
            RichText::new(
                "Playback needs Spotify Premium. Next, Zest will help you set up its player \
                 (Spotify Soloist). The Client ID is saved in ~/.config/zest/.",
            )
            .small()
            .color(theme::TEXT_DIM),
        );
        if go {
            self.send(Cmd::SetClientId(id));
        }
    }

    fn login_screen(&mut self, ui: &mut Ui) {
        if self.auth == Auth::NeedSetup {
            return self.setup_screen(ui);
        }
        let avail = ui.max_rect();
        let size = vec2(470.0, 340.0);
        let r = Rect::from_center_size(avail.center() - vec2(0.0, 20.0), size);
        let p = ui.painter();
        p.rect_filled(r.translate(vec2(4.0, 4.0)), 0.0, Color32::from_black_alpha(40));
        p.rect_filled(r, 0.0, theme::PANEL);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let mut ui = child(ui, r, Layout::top_down(Align::Center));
        theme::title_bar(&mut ui, "Zest — Sign In");
        ui.add_space(14.0);
        let (lr, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
        theme::logo(ui.painter(), lr.center(), 40.0);
        ui.add_space(4.0);
        ui.label(RichText::new("Zest").font(theme::bold(26.0)).color(theme::LIME_DARK));
        ui.label(RichText::new("Spotify, the old-fashioned way").color(theme::TEXT_DIM));
        ui.add_space(14.0);
        match &self.auth {
            Auth::Starting => {
                ui.add(egui::Spinner::new());
                ui.label("Connecting…");
            }
            Auth::Waiting => {
                let t = self.started.elapsed().as_secs_f32();
                let (br, _) = ui.allocate_exact_size(vec2(260.0, 16.0), Sense::hover());
                // indeterminate bouncing progress
                theme::sunken(ui.painter(), br, theme::WHITE);
                let x = ((t * 1.2).sin() + 1.0) / 2.0;
                let seg = Rect::from_min_size(
                    br.left_top() + vec2(2.0 + (br.width() - 54.0) * x, 2.0),
                    vec2(50.0, br.height() - 4.0),
                );
                let mut px = seg.left();
                while px < seg.right() {
                    let b = Rect::from_min_size(egui::pos2(px, seg.top()), vec2(6.0, seg.height()));
                    theme::vgrad(ui.painter(), b, theme::lighten(theme::LIME, 0.45), theme::LIME);
                    px += 8.0;
                }
                ui.add_space(8.0);
                ui.label("Finish signing in using the browser window that just opened.");
                ui.add_space(4.0);
                if ui.button("Open the sign-in page again").clicked() {
                    self.send(Cmd::Login);
                }
            }
            Auth::NeedLogin | Auth::Failed(_) => {
                if let Auth::Failed(e) = &self.auth {
                    ui.add(egui::Label::new(RichText::new(e).color(theme::ERROR)).wrap());
                    ui.add_space(4.0);
                }
                let btn = egui::Button::new(
                    RichText::new("Sign in with Spotify").font(theme::bold(14.0)).color(Color32::WHITE),
                )
                .fill(theme::LIME_DARK)
                .min_size(vec2(220.0, 32.0));
                if ui.add(btn).clicked() {
                    self.send(Cmd::Login);
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Your browser opens to log in. Playback requires Spotify Premium.")
                        .small()
                        .color(theme::TEXT_DIM),
                );
                if ui.small_button("Use a different Client ID…").clicked() {
                    self.send(Cmd::ResetSetup);
                }
            }
            Auth::In | Auth::NeedSetup => {}
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        ui.horizontal(|ui| {
            let (lr, _) = ui.allocate_exact_size(vec2(56.0, 62.0), Sense::hover());
            theme::logo(ui.painter(), lr.center(), 25.0);
            ui.vertical(|ui| {
                ui.add_space(10.0);
                ui.label(RichText::new("Zest").font(theme::bold(24.0)).color(theme::LIME_DARK));
                ui.label(RichText::new("retro music streaming").small().color(theme::TEXT_DIM))
                    .on_hover_text("Streams your Spotify account. Nothing is downloaded.");
            });
            ui.add_space(18.0);
            for (p, label) in [(Page::Search, "Search"), (Page::Library, "Library"), (Page::Monitor, "Monitor")] {
                if nav_button(ui, label, self.page == p).clicked() {
                    self.page = p;
                    if p == Page::Library && !self.playlists_loaded {
                        self.send(Cmd::Playlists);
                    }
                }
            }
        });
        // media player docked on the right
        let pw = 480.0f32.min(full.width() * 0.48);
        let pr = Rect::from_min_max(egui::pos2(full.right() - pw, full.top()), full.right_bottom());
        let mut pui = child(ui, pr, Layout::top_down(Align::Min));
        self.player(&mut pui);
    }

    fn player(&mut self, ui: &mut Ui) {
        let r = ui.max_rect();
        let p = ui.painter();
        theme::vgrad(p, r, Color32::from_gray(0xF4), Color32::from_gray(0xCF));
        p.rect_stroke(r, 3.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let inner = r.shrink2(vec2(8.0, 6.0));
        let mut ui = child(ui, inner, Layout::left_to_right(Align::Center));
        ui.spacing_mut().item_spacing.x = 3.0;
        let has = self.current.is_some();
        if theme::media_button(&mut ui, Glyph::Prev, 26.0, has).on_hover_text("Previous").clicked() {
            self.prev();
        }
        let playing = matches!(self.play, PlayState::Playing | PlayState::Loading);
        let g = if playing { Glyph::Pause } else { Glyph::Play };
        if theme::media_button(&mut ui, g, 34.0, true).on_hover_text("Play / Pause (Space)").clicked() {
            self.toggle_play();
        }
        if theme::media_button(&mut ui, Glyph::Stop, 26.0, has).on_hover_text("Stop").clicked() {
            self.stop();
        }
        if theme::media_button(&mut ui, Glyph::Next, 26.0, has).on_hover_text("Next").clicked() {
            self.advance(false);
        }
        ui.add_space(6.0);

        // LCD readout
        let rest = ui.available_rect_before_wrap();
        let lcd = Rect::from_min_size(rest.left_top() + vec2(0.0, 1.0), vec2(rest.width(), 28.0));
        let p = ui.painter().clone();
        p.rect_filled(lcd, 2.0, theme::LCD_BG);
        p.rect_stroke(lcd, 2.0, Stroke::new(1.0, Color32::from_gray(0x55)), StrokeKind::Inside);
        let cur = self.shown_item().cloned();
        let pos = self.position_ms();
        let (title, dur) = match &cur {
            Some(it) => (display_name(it), it.duration_ms),
            None => ("Nothing playing. Search for a song and double-click it.".to_string(), 0),
        };
        let state = match self.play {
            PlayState::Playing => "PLAY",
            PlayState::Paused => "PAUSE",
            PlayState::Loading => "LOAD",
            PlayState::Stopped => "STOP",
        };
        let time = if cur.is_some() {
            format!("{state} {} / {}", fmt_time(pos as u64), fmt_time(dur))
        } else {
            String::new()
        };
        let font = egui::FontId::monospace(12.0);
        let tg = p.layout_no_wrap(time, font.clone(), theme::LCD_FG);
        let tw = tg.size().x;
        p.galley(egui::pos2(lcd.right() - tw - 7.0, lcd.center().y - tg.size().y / 2.0), tg, theme::LCD_FG);
        let text_area = Rect::from_min_max(
            lcd.left_top() + vec2(6.0, 0.0),
            egui::pos2(lcd.right() - tw - 14.0, lcd.bottom()),
        );
        let clip = p.with_clip_rect(text_area);
        let g = clip.layout_no_wrap(title, font, theme::LCD_FG);
        let gw = g.size().x;
        let y = lcd.center().y - g.size().y / 2.0;
        if gw > text_area.width() && self.play == PlayState::Playing {
            let span = gw + 60.0;
            let off = (self.started.elapsed().as_secs_f32() * 35.0) % span;
            clip.galley(egui::pos2(text_area.left() - off, y), g.clone(), theme::LCD_FG);
            clip.galley(egui::pos2(text_area.left() - off + span, y), g, theme::LCD_FG);
        } else {
            clip.galley(egui::pos2(text_area.left(), y), g, theme::LCD_FG);
        }

        // seek bar
        let row_y = lcd.bottom() + 5.0;
        let vol_w = 90.0;
        let seek_r = Rect::from_min_size(egui::pos2(rest.left(), row_y), vec2(rest.width() - vol_w - 26.0, 18.0));
        let mut sui = child(&mut ui, seek_r, Layout::left_to_right(Align::Center));
        let frac = if dur > 0 { pos as f32 / dur as f32 } else { 0.0 };
        let (resp, hover) = theme::scrub(&mut sui, seek_r.size(), frac, theme::LIME);
        if let Some(f) = hover {
            if dur > 0 && (resp.drag_stopped() || resp.clicked()) {
                let ms = (f * dur as f32) as u32;
                self.send(Cmd::Seek(ms));
                self.pos_ms = ms;
                self.pos_at = Instant::now();
            }
        }
        if dur > 0 {
            if let Some(f) = hover {
                resp.on_hover_text_at_pointer(fmt_time((f * dur as f32) as u64));
            }
        }
        // volume
        let spk = Rect::from_min_size(egui::pos2(seek_r.right() + 8.0, row_y), vec2(16.0, 18.0));
        speaker_icon(&p, spk, self.volume);
        let vr = Rect::from_min_size(egui::pos2(spk.right() + 2.0, row_y), vec2(vol_w, 18.0));
        let mut vui = child(&mut ui, vr, Layout::left_to_right(Align::Center));
        let vf = self.volume as f32 / 100.0;
        let (vresp, vh) = theme::scrub(&mut vui, vr.size(), vf, theme::LIME_DARK);
        self.vol_dragging = vresp.is_pointer_button_down_on();
        if let Some(f) = vh {
            self.volume = (f * 100.0).round() as u8;
        }
        if vresp.drag_stopped() || vresp.clicked() {
            self.send(Cmd::Volume(self.volume));
        }
        vresp.on_hover_text(format!("Volume {:.0}%", vf * 100.0));
    }

    fn search_sidebar(&mut self, ui: &mut Ui) {
        theme::title_bar(ui, "Search");
        let boxed = egui::Frame::new()
            .fill(theme::PANEL)
            .stroke(Stroke::new(1.0, theme::BORDER_LIGHT))
            .inner_margin(egui::Margin::same(8));
        boxed.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Look for:").strong());
            for (k, label, color) in [
                (Kind::Track, "Songs", Color32::from_rgb(0x3E, 0x8E, 0xD0)),
                (Kind::Album, "Albums", Color32::from_rgb(0xD0, 0x7A, 0x2E)),
                (Kind::Artist, "Artists", Color32::from_rgb(0x9A, 0x4E, 0xC2)),
                (Kind::Playlist, "Playlists", Color32::from_rgb(0x4C, 0x9A, 0x3A)),
            ] {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui.painter().rect_filled(r, 2.0, color);
                    ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, Color32::from_black_alpha(90)), StrokeKind::Inside);
                    if ui.radio(self.search_kind == k, label).clicked() {
                        self.search_kind = k;
                    }
                });
            }
            ui.add_space(6.0);
            ui.label(RichText::new("Title, artist or keywords:").strong());
            let te = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(f32::INFINITY)
                    .hint_text("e.g. Numb"),
            );
            if self.focus_search {
                te.request_focus();
                self.focus_search = false;
            }
            let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label("Max results:");
                egui::ComboBox::from_id_salt("max")
                    .selected_text(self.max_results.to_string())
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        for n in [50, 100, 200, 500] {
                            ui.selectable_value(&mut self.max_results, n, n.to_string());
                        }
                    });
            });
            ui.add_space(4.0);
            let btn = egui::Button::new(RichText::new("Search").font(theme::bold(13.0)).color(Color32::WHITE))
                .fill(theme::LIME_DARK)
                .min_size(vec2(ui.available_width(), 28.0));
            if ui.add(btn).clicked() || enter {
                self.start_search();
            }
        });

        ui.add_space(6.0);
        theme::title_bar(ui, "Filter Results");
        boxed.show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(t) = self.tabs.get_mut(self.active_tab) {
                ui.add(
                    egui::TextEdit::singleline(&mut t.filter)
                        .desired_width(f32::INFINITY)
                        .hint_text("Type to filter…"),
                );
                let shown = t.view().len();
                ui.label(
                    RichText::new(format!("Showing {shown} of {}", t.items.len()))
                        .small()
                        .color(theme::TEXT_DIM),
                );
            } else {
                ui.label(RichText::new("Run a search to filter its results.").small().color(theme::TEXT_DIM));
            }
        });
    }

    fn search_results(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        if self.tabs.is_empty() {
            self.welcome(ui);
            return;
        }
        self.active_tab = self.active_tab.min(self.tabs.len() - 1);
        // tab strip
        let mut close = None;
        egui::ScrollArea::horizontal().id_salt("tabstrip").max_height(28.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (i, t) in self.tabs.iter().enumerate() {
                    let label = format!("{} ({})", t.title, t.items.len());
                    let (clicked, closed) = result_tab(ui, &label, i == self.active_tab, !t.done);
                    if clicked {
                        self.active_tab = i;
                    }
                    if closed {
                        close = Some(i);
                    }
                }
            });
        });
        if let Some(i) = close {
            let id = self.tabs[i].id;
            self.send(Cmd::Cancel(id));
            self.tabs.remove(i);
            if self.active_tab >= i && self.active_tab > 0 {
                self.active_tab -= 1;
            }
            if self.tabs.is_empty() {
                return;
            }
        }
        let ai = self.active_tab;
        let cur = self.cur_uri().map(str::to_owned);
        let t = &self.tabs[ai];
        let tref = TabRef::Search(ai);

        let (table_rect, footer_rect) = split_footer(ui.available_rect_before_wrap(), 30.0);
        let mut tui = child(ui, table_rect, Layout::top_down(Align::Min));
        results_table(&mut tui, t, cur.as_deref(), tref, actions);

        let mut fui = child(ui, footer_rect, Layout::left_to_right(Align::Center));
        let sel = t.selected_item().cloned();
        let is_track = sel.as_ref().is_some_and(|s| s.kind == Kind::Track);
        let main_label = if is_track || sel.is_none() { "Add to Queue" } else { "Browse" };
        if fui
            .add_enabled(sel.is_some(), egui::Button::new(main_label))
            .on_hover_text("Line the selected song up to play after the current one")
            .clicked()
        {
            if let Some(s) = sel.clone() {
                actions.push(if s.kind == Kind::Track { Action::Enqueue(vec![s]) } else { Action::Browse(s) });
            }
        }
        if fui.add_enabled(is_track, egui::Button::new("Play Now")).clicked() {
            if let Some(s) = sel.clone() {
                actions.push(Action::PlayNow(s));
            }
        }
        if fui.add_enabled(is_track, egui::Button::new("Browse Album")).clicked() {
            if let Some(s) = sel.clone() {
                actions.push(Action::Browse(s));
            }
        }
        let artist_ok = sel.as_ref().is_some_and(|s| !s.artist.is_empty() && s.kind != Kind::Playlist);
        if fui.add_enabled(artist_ok, egui::Button::new("Find Artist")).clicked() {
            if let Some(s) = sel.clone() {
                actions.push(Action::FindArtist(s.artist));
            }
        }
        if fui
            .add_enabled(t.kind == Kind::Track && !t.items.is_empty(), egui::Button::new("Queue All"))
            .clicked()
        {
            actions.push(Action::Enqueue(t.view().iter().map(|&i| t.items[i].clone()).collect()));
        }
        let busy = !t.done;
        let tid = t.id;
        fui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled(busy, egui::Button::new("Stop Search")).clicked() {
                actions.push(Action::StopSearch(tid));
            }
            let msg = if let Some(e) = &t.error {
                RichText::new(e).color(theme::ERROR)
            } else if busy {
                RichText::new(format!("Searching… {} results so far", t.items.len()))
            } else {
                let more = if t.total > t.items.len() as u64 {
                    format!(" (of {} on the network)", fmt_count(t.total))
                } else {
                    String::new()
                };
                RichText::new(format!("{} results{more}", t.items.len())).color(theme::TEXT_DIM)
            };
            ui.add(egui::Label::new(msg).truncate());
        });
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let r = ui.available_rect_before_wrap();
        theme::sunken(ui.painter(), r, theme::WHITE);
        let mut ui = child(ui, r.shrink(24.0), Layout::top_down(Align::Center));
        ui.add_space(20.0);
        let (lr, _) = ui.allocate_exact_size(vec2(110.0, 110.0), Sense::hover());
        theme::logo(ui.painter(), lr.center(), 52.0);
        ui.add_space(8.0);
        ui.label(RichText::new(format!("Welcome to Zest, {}!", self.user)).font(theme::bold(20.0)));
        ui.label(
            RichText::new("Type something in the Search box on the left to get started.").color(theme::TEXT_DIM),
        );
        ui.add_space(18.0);
        let w = 440.0f32.min(ui.available_width());
        egui::Frame::new()
            .fill(Color32::from_rgb(0xFF, 0xFC, 0xE0))
            .stroke(Stroke::new(1.0, Color32::from_rgb(0xC9, 0xB9, 0x6A)))
            .inner_margin(egui::Margin::same(10))
            .show(&mut ui, |ui| {
                ui.set_width(w);
                ui.label(RichText::new("Tip of the Day").font(theme::bold(13.0)));
                ui.add_space(2.0);
                ui.label(TIPS[self.tip]);
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Next Tip").clicked() {
                        self.tip = (self.tip + 1) % TIPS.len();
                    }
                });
            });
    }

    fn library_sidebar(&mut self, ui: &mut Ui) {
        theme::title_bar(ui, "Library");
        let r = ui.available_rect_before_wrap();
        theme::sunken(ui.painter(), r, theme::WHITE);
        let mut ui = child(ui, r.shrink(3.0), Layout::top_down(Align::Min));
        let mut open = None;
        let mut liked = false;
        egui::ScrollArea::vertical().auto_shrink(false).show(&mut ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            let liked_label = match self.liked_total {
                Some(n) => format!("♥  Liked Songs ({})", fmt_count(n)),
                None => "♥  Liked Songs".into(),
            };
            if tree_row(ui, &liked_label, self.lib_key == "liked", 0.0).clicked() {
                liked = true;
            }
            ui.add_space(4.0);
            ui.label(RichText::new("▾ Playlists").strong());
            if !self.playlists_loaded {
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label("Loading…");
                });
            }
            for pl in &self.playlists {
                let label = match pl.count {
                    Some(n) => format!("{} ({})", pl.name, n),
                    None => pl.name.clone(),
                };
                if tree_row(ui, &label, self.lib_key == pl.uri, 14.0)
                    .on_hover_text(format!("by {}", pl.owner))
                    .clicked()
                {
                    open = Some(pl.clone());
                }
            }
        });
        if liked {
            self.open_liked(false);
        }
        if let Some(pl) = open {
            self.open_playlist_in_library(pl);
        }
    }

    fn library_main(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let cur = self.cur_uri().map(str::to_owned);
        let Some(t) = &self.lib_tab else {
            ui.label("Pick something from your library.");
            return;
        };
        let n = t.total.max(t.items.len() as u64);
        let name = t.source.as_ref().map(|s| s.name.clone()).unwrap_or_else(|| t.title.clone());
        theme::title_bar(ui, &format!("{name} — {} songs", fmt_count(n)));
        let (table_rect, footer_rect) = split_footer(ui.available_rect_before_wrap(), 30.0);
        let mut tui = child(ui, table_rect, Layout::top_down(Align::Min));
        results_table(&mut tui, t, cur.as_deref(), TabRef::Library, actions);

        let mut fui = child(ui, footer_rect, Layout::left_to_right(Align::Center));
        let list: Vec<Item> = t.view().iter().map(|&i| t.items[i].clone()).collect();
        if fui.add_enabled(!list.is_empty(), egui::Button::new("Play All")).clicked() {
            actions.push(Action::PlayAll(list.clone(), 0));
        }
        let mut shuffle_all = false;
        if fui.add_enabled(!list.is_empty(), egui::Button::new("Shuffle All")).clicked() {
            shuffle_all = true;
            actions.push(Action::PlayAll(list.clone(), 0));
        }
        let sel = t.selected_item().cloned();
        if fui.add_enabled(sel.is_some(), egui::Button::new("Add to Queue")).clicked() {
            if let Some(s) = sel.clone() {
                actions.push(Action::Enqueue(vec![s]));
            }
        }
        if fui.add_enabled(sel.is_some(), egui::Button::new("Browse Album")).clicked() {
            if let Some(s) = sel.clone() {
                actions.push(Action::Browse(s));
            }
        }
        let busy = !t.done;
        let err = t.error.clone();
        fui.label("Filter:");
        if let Some(t) = &mut self.lib_tab {
            fui.add(egui::TextEdit::singleline(&mut t.filter).desired_width(150.0));
        }
        fui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(e) = err {
                ui.add(egui::Label::new(RichText::new(e).color(theme::ERROR)).truncate());
            } else if busy {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label("Loading…");
            }
        });
        if shuffle_all {
            self.shuffle = true;
        }
    }

    fn downloads(&mut self, ui: &mut Ui) {
        let active = self.queue.iter().filter(|q| q.status.active()).count();
        theme::title_bar(ui, &format!("Now Streaming  ({active} up next, {} in queue)", self.queue.len()));
        let avail = ui.available_rect_before_wrap();
        // Claim the whole area so the resizable panel keeps its height.
        ui.allocate_rect(avail, Sense::hover());
        let (table_rect, footer_rect) = split_footer(avail, 28.0);
        theme::sunken(ui.painter(), table_rect, theme::WHITE);

        let mut play_idx = None;
        let mut select = None;
        let mut remove = None;
        {
            let mut tui = child(ui, table_rect.shrink(1.0), Layout::top_down(Align::Min));
            let pos = self.position_ms();
            let queue = &self.queue;
            let current = self.current;
            let q_selected = self.q_selected;
            let h = tui.max_rect().height();
            TableBuilder::new(&mut tui)
                .id_salt("dl")
                .min_scrolled_height(0.0)
                .max_scroll_height((h - 22.0).max(0.0))
                .striped(true)
                .sense(Sense::click())
                .resizable(true)
                .auto_shrink(false)
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::remainder().at_least(160.0).clip(true))
                .column(Column::initial(180.0).clip(true))
                .column(Column::initial(95.0))
                .column(Column::initial(170.0))
                .column(Column::initial(70.0))
                .header(20.0, |mut h| {
                    for t in ["Name", "Album", "Status", "Progress", "Time"] {
                        h.col(|ui| {
                            ui.label(RichText::new(t).strong());
                        });
                    }
                })
                .body(|body| {
                    body.rows(20.0, queue.len(), |mut row| {
                        let i = row.index();
                        let q = &queue[i];
                        let is_cur = current == Some(i);
                        row.set_selected(q_selected == Some(q.key));
                        let frac = match q.status {
                            QStatus::Complete => 1.0,
                            QStatus::Streaming | QStatus::Paused if is_cur && q.item.duration_ms > 0 => {
                                pos as f32 / q.item.duration_ms as f32
                            }
                            _ => 0.0,
                        };
                        row.col(|ui| {
                            let txt = RichText::new(display_name(&q.item));
                            let txt = if is_cur {
                                txt.color(theme::LIME_DARK).strong()
                            } else if !q.status.active() {
                                txt.color(theme::TEXT_DIM)
                            } else {
                                txt
                            };
                            ui.add(egui::Label::new(txt).truncate().selectable(false));
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(&q.item.album).color(theme::TEXT_DIM)).truncate());
                        });
                        row.col(|ui| {
                            let c = match q.status {
                                QStatus::Streaming => theme::LIME_DARK,
                                QStatus::Unavailable => theme::ERROR,
                                QStatus::Complete | QStatus::Stopped => theme::TEXT_DIM,
                                _ => theme::TEXT,
                            };
                            ui.label(RichText::new(q.status.label()).color(c));
                        });
                        row.col(|ui| {
                            let r = ui.available_rect_before_wrap().shrink2(vec2(2.0, 3.0));
                            let color = match q.status {
                                QStatus::Complete => Color32::from_rgb(0x6F, 0x9F, 0xD8),
                                QStatus::Unavailable => theme::ERROR,
                                _ => theme::LIME,
                            };
                            theme::seg_progress(ui.painter(), r, frac, color);
                            ui.painter().text(
                                r.center(),
                                Align2::CENTER_CENTER,
                                format!("{:.0}%", frac * 100.0),
                                egui::FontId::proportional(10.0),
                                theme::TEXT,
                            );
                        });
                        row.col(|ui| {
                            if is_cur {
                                let left = q.item.duration_ms.saturating_sub(pos as u64);
                                ui.label(format!("-{}", fmt_time(left)));
                            } else {
                                ui.label(fmt_time(q.item.duration_ms));
                            }
                        });
                        let resp = row.response();
                        if resp.clicked() || resp.secondary_clicked() {
                            select = Some(q.key);
                        }
                        if resp.double_clicked() {
                            play_idx = Some(i);
                        }
                        resp.context_menu(|ui| {
                            if ui.button("Play").clicked() {
                                play_idx = Some(i);
                                ui.close();
                            }
                            if ui.button("Remove").clicked() {
                                remove = Some(i);
                                ui.close();
                            }
                        });
                    });
                });
            if queue.is_empty() {
                tui.painter().text(
                    table_rect.center(),
                    Align2::CENTER_CENTER,
                    "Nothing queued yet. Double-click a song to play it, or select one and click Add to Queue.",
                    egui::FontId::proportional(12.0),
                    theme::TEXT_DIM,
                );
            }
        }
        if let Some(k) = select {
            self.q_selected = Some(k);
        }
        if let Some(i) = play_idx {
            self.play_index(i);
        }
        let sel_idx = self.q_selected.and_then(|k| self.queue.iter().position(|q| q.key == k));
        let mut fui = child(ui, footer_rect, Layout::left_to_right(Align::Center));
        if fui.add_enabled(sel_idx.is_some(), egui::Button::new("Play")).clicked() {
            if let Some(i) = sel_idx {
                self.play_index(i);
            }
        }
        let pause_label = if self.play == PlayState::Paused { "Resume" } else { "Pause" };
        if fui.add_enabled(self.current.is_some(), egui::Button::new(pause_label)).clicked() {
            self.toggle_play();
        }
        if fui.add_enabled(sel_idx.is_some(), egui::Button::new("Remove")).clicked() {
            remove = sel_idx;
        }
        if fui
            .add_enabled(sel_idx.is_some_and(|i| i > 0), egui::Button::new("Move Up"))
            .clicked()
        {
            if let Some(i) = sel_idx {
                self.queue.swap(i, i - 1);
                self.current = self.current.map(|c| if c == i { i - 1 } else if c == i - 1 { i } else { c });
            }
        }
        if fui
            .add_enabled(sel_idx.is_some_and(|i| i + 1 < self.queue.len()), egui::Button::new("Move Down"))
            .clicked()
        {
            if let Some(i) = sel_idx {
                self.queue.swap(i, i + 1);
                self.current = self.current.map(|c| if c == i { i + 1 } else if c == i + 1 { i } else { c });
            }
        }
        if fui.button("Clear Inactive").clicked() {
            let cur_key = self.current.map(|c| self.queue[c].key);
            self.queue.retain(|q| q.status.active() || Some(q.key) == cur_key);
            self.current = cur_key.and_then(|k| self.queue.iter().position(|q| q.key == k));
        }
        fui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.checkbox(&mut self.repeat, "Repeat");
            ui.checkbox(&mut self.shuffle, "Shuffle");
        });

        if let Some(i) = remove {
            self.remove_from_queue(i);
        }
    }

    fn remove_from_queue(&mut self, i: usize) {
        if i >= self.queue.len() {
            return;
        }
        self.queue.remove(i);
        match self.current {
            Some(c) if c > i => self.current = Some(c - 1),
            Some(c) if c == i => {
                // Removing the playing song: stop, then carry on with whatever
                // followed it.
                self.send(Cmd::Pause);
                self.play = PlayState::Stopped;
                self.pos_ms = 0;
                self.current = i.checked_sub(1);
                if (i..self.queue.len()).any(|j| self.queue[j].status == QStatus::Queued) {
                    self.advance(false);
                } else {
                    self.current = None;
                }
            }
            _ => {}
        }
    }

    fn monitor(&mut self, ui: &mut Ui) {
        theme::title_bar(ui, "Now Playing");
        egui::Frame::new()
            .fill(theme::WHITE)
            .stroke(Stroke::new(1.0, theme::BORDER_LIGHT))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                match self.current.and_then(|i| self.queue.get(i)) {
                    Some(q) => {
                        ui.label(RichText::new(&q.item.name).font(theme::bold(20.0)));
                        ui.label(RichText::new(&q.item.artist).size(15.0));
                        let year = if q.item.year.is_empty() { String::new() } else { format!(" ({})", q.item.year) };
                        ui.label(RichText::new(format!("{}{year}", q.item.album)).color(theme::TEXT_DIM));
                        ui.add_space(4.0);
                        let via = self
                            .device_sel
                            .as_ref()
                            .and_then(|id| self.devices.iter().find(|d| &d.id == id))
                            .map(|d| format!("playing on “{}”", d.name))
                            .unwrap_or_else(|| "playing on Zest's player".into());
                        ui.label(
                            RichText::new(format!("{} · {} · {via}", fmt_time(q.item.duration_ms), q.status.label()))
                                .small(),
                        );
                        ui.hyperlink_to("Open in Spotify on the web", open_url_for(&q.item.uri));
                    }
                    None => {
                        ui.label(RichText::new("Nothing playing").color(theme::TEXT_DIM));
                    }
                }
            });
        ui.add_space(6.0);
        theme::title_bar(ui, "Incoming Events");
        let r = ui.available_rect_before_wrap();
        theme::sunken(ui.painter(), r, theme::WHITE);
        let mut lui = child(ui, r.shrink(4.0), Layout::top_down(Align::Min));
        egui::ScrollArea::vertical().auto_shrink(false).show(&mut lui, |ui| {
            for (t, m) in &self.log {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t).monospace().color(theme::TEXT_DIM));
                    ui.label(m);
                });
            }
        });
    }
}

fn speaker_icon(p: &egui::Painter, r: Rect, vol: u8) {
    let c = r.center();
    let g = theme::TEXT;
    p.rect_filled(Rect::from_center_size(c + vec2(-4.0, 0.0), vec2(4.0, 6.0)), 0.0, g);
    p.add(egui::Shape::convex_polygon(
        vec![c + vec2(-3.0, -3.0), c + vec2(2.0, -7.0), c + vec2(2.0, 7.0), c + vec2(-3.0, 3.0)],
        g,
        Stroke::NONE,
    ));
    if vol > 0 {
        p.line_segment([c + vec2(5.0, -3.0), c + vec2(5.0, 3.0)], Stroke::new(1.2, g));
    }
    if vol > 50 {
        p.line_segment([c + vec2(7.5, -5.0), c + vec2(7.5, 5.0)], Stroke::new(1.2, g));
    }
}

fn nav_button(ui: &mut Ui, label: &str, active: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(92.0, 56.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter();
    if active {
        theme::vgrad(p, r, theme::WHITE, theme::LIME_PALE);
        p.rect_stroke(r, 3.0, Stroke::new(1.0, theme::LIME_DARK), StrokeKind::Inside);
    } else if resp.hovered() {
        theme::vgrad(p, r, theme::WHITE, Color32::from_gray(0xDE));
        p.rect_stroke(r, 3.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
    }
    let ic = r.center_top() + vec2(0.0, 19.0);
    let col = if active { theme::LIME_DARK } else { Color32::from_gray(0x55) };
    match label {
        "Search" => {
            p.circle_stroke(ic + vec2(-2.0, -2.0), 7.0, Stroke::new(2.5, col));
            p.line_segment([ic + vec2(3.0, 3.0), ic + vec2(9.0, 9.0)], Stroke::new(3.5, col));
        }
        "Library" => {
            for (i, h) in [14.0, 18.0, 12.0, 16.0].iter().enumerate() {
                let x = ic.x - 10.0 + i as f32 * 5.5;
                p.rect_filled(
                    Rect::from_min_max(egui::pos2(x, ic.y + 9.0 - h), egui::pos2(x + 4.0, ic.y + 9.0)),
                    1.0,
                    col,
                );
            }
        }
        _ => {
            p.rect_stroke(Rect::from_center_size(ic, vec2(22.0, 16.0)), 2.0, Stroke::new(2.0, col), StrokeKind::Inside);
            let pts = [vec2(-7.0, 2.0), vec2(-3.0, -3.0), vec2(1.0, 3.0), vec2(6.0, -4.0)];
            for w in pts.windows(2) {
                p.line_segment([ic + w[0], ic + w[1]], Stroke::new(1.5, col));
            }
        }
    }
    p.text(
        r.center_bottom() - vec2(0.0, 10.0),
        Align2::CENTER_CENTER,
        label,
        theme::bold(12.0),
        if active { theme::LIME_DARK } else { theme::TEXT },
    );
    resp
}

/// Folder-style result tab with a close box. Returns (clicked, close_clicked).
fn result_tab(ui: &mut Ui, label: &str, active: bool, busy: bool) -> (bool, bool) {
    let font = egui::FontId::proportional(12.0);
    let g = ui.painter().layout_no_wrap(label.to_string(), font, theme::TEXT);
    let extra = if busy { 16.0 } else { 0.0 };
    let w = (g.size().x + 40.0 + extra).min(260.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
    let p = ui.painter();
    let shape_r = if active { r } else { Rect::from_min_max(r.min + vec2(0.0, 2.0), r.max) };
    if active {
        theme::vgrad(p, shape_r, theme::WHITE, theme::LIME_PALE);
    } else {
        let bot = if resp.hovered() { 0xE2 } else { 0xD2 };
        theme::vgrad(p, shape_r, Color32::from_gray(0xF0), Color32::from_gray(bot));
    }
    p.rect_stroke(
        shape_r,
        CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 },
        Stroke::new(1.0, if active { theme::LIME_DARK } else { theme::BORDER }),
        StrokeKind::Inside,
    );
    let mut x = r.left() + 8.0;
    if busy {
        let t = ui.input(|i| i.time) as f32;
        let c = egui::pos2(x + 5.0, r.center().y);
        let lit = ((t * 10.0) as i32).rem_euclid(8);
        for k in 0..8 {
            let a = k as f32 / 8.0 * std::f32::consts::TAU;
            let col = if lit == k { theme::LIME_DARK } else { Color32::from_gray(0xA8) };
            p.circle_filled(c + vec2(a.cos(), a.sin()) * 4.0, 1.3, col);
        }
        x += 16.0;
    }
    let clip = p.with_clip_rect(Rect::from_min_max(egui::pos2(x, r.top()), egui::pos2(r.right() - 22.0, r.bottom())));
    clip.galley(egui::pos2(x, r.center().y - g.size().y / 2.0), g, theme::TEXT);
    let cb = Rect::from_center_size(egui::pos2(r.right() - 12.0, r.center().y), vec2(12.0, 12.0));
    let close_resp = ui.interact(cb, resp.id.with("close"), Sense::click());
    let cc = if close_resp.hovered() { theme::ERROR } else { Color32::from_gray(0x70) };
    p.line_segment([cb.left_top() + vec2(3.0, 3.0), cb.right_bottom() - vec2(3.0, 3.0)], Stroke::new(1.5, cc));
    p.line_segment([cb.right_top() + vec2(-3.0, 3.0), cb.left_bottom() + vec2(3.0, -3.0)], Stroke::new(1.5, cc));
    let closed = close_resp.clicked() || resp.middle_clicked();
    (resp.clicked() && !closed, closed)
}

fn tree_row(ui: &mut Ui, label: &str, selected: bool, indent: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click());
    let p = ui.painter();
    if selected {
        p.rect_filled(r, 0.0, theme::SELECT);
    } else if resp.hovered() {
        p.rect_filled(r, 0.0, theme::LIME_PALE);
    }
    p.with_clip_rect(r).text(
        r.left_center() + vec2(4.0 + indent, 0.0),
        Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        theme::TEXT,
    );
    resp
}

fn results_table(ui: &mut Ui, t: &ResultTab, now_uri: Option<&str>, tref: TabRef, actions: &mut Vec<Action>) {
    let r = ui.max_rect();
    theme::sunken(ui.painter(), r, theme::WHITE);
    let mut ui = child(ui, r.shrink(1.0), Layout::top_down(Align::Min));
    let cols = columns_for(t.kind);
    let view = t.view();
    let h = ui.max_rect().height();
    let mut tb = TableBuilder::new(&mut ui)
        .id_salt(("results", t.kind.api_name()))
        .min_scrolled_height(0.0)
        .max_scroll_height((h - 23.0).max(0.0))
        .striped(true)
        .sense(Sense::click())
        .resizable(true)
        .auto_shrink(false)
        .cell_layout(Layout::left_to_right(Align::Center));
    for (i, c) in cols.iter().enumerate() {
        let last = i + 1 == cols.len();
        let col = match c {
            Col::Quality => Column::initial(62.0).at_least(50.0),
            Col::Name => Column::initial(300.0).at_least(120.0).clip(true),
            Col::Type => Column::initial(56.0),
            Col::Length => Column::initial(52.0),
            Col::Artist => Column::initial(170.0).clip(true),
            Col::Album => Column::initial(190.0).clip(true),
            Col::Year => Column::initial(46.0),
            Col::Count => Column::initial(80.0),
        };
        tb = tb.column(if last { Column::remainder().at_least(40.0).clip(true) } else { col });
    }
    tb.header(21.0, |mut h| {
        for &c in cols {
            h.col(|ui| {
                let arrow = match t.sort {
                    Some((sc, true)) if sc == c => " ▲",
                    Some((sc, false)) if sc == c => " ▼",
                    _ => "",
                };
                let resp = ui.add(
                    egui::Label::new(RichText::new(format!("{}{arrow}", c.title(t.kind))).strong())
                        .sense(Sense::click())
                        .selectable(false),
                );
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    actions.push(Action::Sort(tref, c));
                }
            });
        }
    })
    .body(|body| {
        body.rows(20.0, view.len(), |mut row| {
            let it = &t.items[view[row.index()]];
            let is_sel = t.selected.as_deref() == Some(it.uri.as_str());
            let is_now = now_uri == Some(it.uri.as_str());
            row.set_selected(is_sel);
            let colr = if !it.playable {
                theme::TEXT_DIM
            } else if is_now {
                theme::LIME_DARK
            } else {
                theme::TEXT
            };
            for &c in cols {
                row.col(|ui| {
                    let txt = |s: String| egui::Label::new(RichText::new(s).color(colr)).truncate().selectable(false);
                    match c {
                        Col::Quality => {
                            let (qr, _) = ui.allocate_exact_size(vec2(48.0, 14.0), Sense::hover());
                            theme::stars(ui.painter(), qr.left_center(), quality(it), 4);
                        }
                        Col::Name => {
                            let mut s = String::new();
                            if is_now {
                                s.push_str("♪ ");
                            }
                            s.push_str(&display_name(it));
                            if it.explicit {
                                s.push_str("  [E]");
                            }
                            ui.add(txt(s));
                        }
                        Col::Type => {
                            ui.add(txt(type_label(it).into()));
                        }
                        Col::Length => {
                            ui.add(txt(fmt_time(it.duration_ms)));
                        }
                        Col::Artist => {
                            ui.add(txt(it.artist.clone()));
                        }
                        Col::Album => {
                            ui.add(txt(it.album.clone()));
                        }
                        Col::Year => {
                            ui.add(txt(it.year.clone()));
                        }
                        Col::Count => {
                            ui.add(txt(it.count.map(fmt_count).unwrap_or_default()));
                        }
                    }
                });
            }
            let resp = row.response();
            if resp.clicked() || resp.secondary_clicked() {
                actions.push(Action::Select(tref, it.uri.clone()));
            }
            if resp.double_clicked() {
                actions.push(Action::Activate(tref, it.clone()));
            }
            resp.context_menu(|ui| {
                match it.kind {
                    Kind::Track => {
                        if ui.add_enabled(it.playable, egui::Button::new("Play Now")).clicked() {
                            actions.push(Action::PlayNow(it.clone()));
                            ui.close();
                        }
                        if ui.add_enabled(it.playable, egui::Button::new("Add to Queue")).clicked() {
                            actions.push(Action::Enqueue(vec![it.clone()]));
                            ui.close();
                        }
                        if ui.button("Browse Album").clicked() {
                            actions.push(Action::Browse(it.clone()));
                            ui.close();
                        }
                    }
                    _ => {
                        let l = if it.kind == Kind::Artist { "Find Songs" } else { "Browse" };
                        if ui.button(l).clicked() {
                            actions.push(Action::Browse(it.clone()));
                            ui.close();
                        }
                    }
                }
                if !it.artist.is_empty()
                    && !matches!(it.kind, Kind::Playlist | Kind::Artist)
                    && ui.button("Find More by Artist").clicked()
                {
                    actions.push(Action::FindArtist(it.artist.clone()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Copy Spotify Link").clicked() {
                    actions.push(Action::Copy(open_url_for(&it.uri)));
                    ui.close();
                }
            });
        });
    });
    if view.is_empty() {
        let msg = if t.error.is_some() {
            "Something went wrong. See the message below."
        } else if !t.done {
            "Searching the network…"
        } else if t.items.is_empty() {
            "No results."
        } else {
            "Nothing matches the filter."
        };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, msg, egui::FontId::proportional(13.0), theme::TEXT_DIM);
    }
}
