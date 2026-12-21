//! Keep the official Spotify app out of the way: Zest is the interface, the
//! Spotify app is only the audio engine. (X11 only; a no-op elsewhere.)

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask};

/// Ask the window manager to minimize every Spotify window.
/// Returns how many windows were found.
pub fn minimize_spotify_windows() -> usize {
    try_minimize().unwrap_or(0)
}

fn try_minimize() -> Option<usize> {
    if std::env::var_os("DISPLAY").is_none() {
        return None;
    }
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
    let client_list = atom("_NET_CLIENT_LIST")?;
    let change_state = atom("WM_CHANGE_STATE")?;
    let net_wm_state = atom("_NET_WM_STATE")?;
    let hidden = atom("_NET_WM_STATE_HIDDEN")?;
    let list = conn.get_property(false, root, client_list, AtomEnum::WINDOW, 0, 4096).ok()?.reply().ok()?;
    let mut n = 0;
    for w in list.value32().into_iter().flatten() {
        let Some(class) = conn
            .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            continue;
        };
        // WM_CLASS is "instance\0Class\0"; the Spotify app uses "spotify\0Spotify\0".
        let class = String::from_utf8_lossy(&class.value).to_lowercase();
        if !class.split('\0').any(|c| c == "spotify") {
            continue;
        }
        log::debug!("minimizing window {w:#x} class {class:?}");
        // Two ways of asking, since window managers differ in which they honour:
        // EWMH "_NET_WM_STATE add HIDDEN" (Cinnamon/GNOME) and ICCCM "iconify".
        const NET_WM_STATE_ADD: u32 = 1;
        const SOURCE_APPLICATION: u32 = 1;
        const ICONIC_STATE: u32 = 3;
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let ewmh = ClientMessageEvent::new(32, w, net_wm_state, [NET_WM_STATE_ADD, hidden, 0, SOURCE_APPLICATION, 0]);
        let icccm = ClientMessageEvent::new(32, w, change_state, [ICONIC_STATE, 0, 0, 0, 0]);
        let a = conn.send_event(false, root, mask, ewmh).map(|c| c.check());
        let b = conn.send_event(false, root, mask, icccm).map(|c| c.check());
        match (a, b) {
            (Ok(Ok(())), _) | (_, Ok(Ok(()))) => n += 1,
            other => log::warn!("minimize request failed: {other:?}"),
        }
    }
    conn.flush().ok()?;
    Some(n)
}
