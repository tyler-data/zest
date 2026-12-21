//! Set Zest's window icon directly on X11.
//!
//! winit currently writes an empty `_NET_WM_ICON` on X11, so docks, alt-tab and
//! window lists show a generic icon. We write the property ourselves, in the
//! standard EWMH format, at several sizes.

use eframe::egui::IconData;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
use x11rb::wrapper::ConnectionExt as _;

const SIZES: [u32; 5] = [128, 64, 48, 32, 16];

/// Box-filter downscale of a square RGBA image.
fn scale(src: &IconData, size: u32) -> Vec<u8> {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let n = size as usize;
    let mut out = vec![0u8; n * n * 4];
    for y in 0..n {
        let (y0, y1) = (y * sh / n, ((y + 1) * sh / n).max(y * sh / n + 1));
        for x in 0..n {
            let (x0, x1) = (x * sw / n, ((x + 1) * sw / n).max(x * sw / n + 1));
            // Average in premultiplied alpha so edges don't go dark.
            let mut acc = [0u64; 4];
            let mut cnt = 0u64;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = (sy * sw + sx) * 4;
                    let a = src.rgba[i + 3] as u64;
                    acc[0] += src.rgba[i] as u64 * a;
                    acc[1] += src.rgba[i + 1] as u64 * a;
                    acc[2] += src.rgba[i + 2] as u64 * a;
                    acc[3] += a;
                    cnt += 1;
                }
            }
            let o = (y * n + x) * 4;
            if acc[3] > 0 {
                out[o] = (acc[0] / acc[3]) as u8;
                out[o + 1] = (acc[1] / acc[3]) as u8;
                out[o + 2] = (acc[2] / acc[3]) as u8;
            }
            out[o + 3] = (acc[3] / cnt) as u8;
        }
    }
    out
}

/// EWMH `_NET_WM_ICON` data: [width, height, ARGB pixels…] per size.
fn icon_cardinals(icon: &IconData) -> Vec<u32> {
    let mut data = vec![];
    for size in SIZES {
        let px = scale(icon, size);
        data.push(size);
        data.push(size);
        data.extend(px.chunks_exact(4).map(|p| {
            (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
        }));
    }
    data
}

/// Set the icon on every top-level window belonging to this process.
/// Returns how many windows were updated.
pub fn apply(icon: &IconData) -> usize {
    try_apply(icon).unwrap_or(0)
}

fn try_apply(icon: &IconData) -> Option<usize> {
    std::env::var_os("DISPLAY")?;
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
    let (client_list, wm_pid, wm_icon) = (atom("_NET_CLIENT_LIST")?, atom("_NET_WM_PID")?, atom("_NET_WM_ICON")?);
    let me = std::process::id();
    let list = conn.get_property(false, root, client_list, AtomEnum::WINDOW, 0, 4096).ok()?.reply().ok()?;
    let data = icon_cardinals(icon);
    let mut n = 0;
    for w in list.value32().into_iter().flatten() {
        let pid = conn
            .get_property(false, w, wm_pid, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()));
        if pid != Some(me) {
            continue;
        }
        if conn.change_property32(PropMode::REPLACE, w, wm_icon, AtomEnum::CARDINAL, &data).is_ok() {
            n += 1;
        }
    }
    conn.flush().ok()?;
    Some(n)
}

/// Keep applying for the first few seconds (the window appears after start-up,
/// and the toolkit may overwrite the property once more).
pub fn apply_in_background(icon: IconData) {
    std::thread::spawn(move || {
        for delay in [700u64, 1500, 3000, 6000] {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            let n = apply(&icon);
            log::debug!("set window icon on {n} window(s)");
        }
    });
}
