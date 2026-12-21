//! Early-2000s file-sharing-client look: grey Swing-era chrome, lime accents,
//! striped tables, chunky silver buttons and segmented progress bars.

use eframe::egui::{
    self, epaint::Mesh, pos2, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions,
    FontFamily, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, TextStyle,
    Ui,
};
use std::sync::Arc;

pub const WINDOW: Color32 = Color32::from_rgb(0xE4, 0xE4, 0xDE);
pub const PANEL: Color32 = Color32::from_rgb(0xEC, 0xEC, 0xE7);
pub const WHITE: Color32 = Color32::WHITE;
pub const BORDER: Color32 = Color32::from_rgb(0x8E, 0x8E, 0x88);
pub const BORDER_LIGHT: Color32 = Color32::from_rgb(0xBD, 0xBD, 0xB6);
pub const TEXT: Color32 = Color32::from_rgb(0x1E, 0x1E, 0x1E);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x6A, 0x6A, 0x66);
pub const LIME: Color32 = Color32::from_rgb(0x8C, 0xC6, 0x3F);
pub const LIME_DARK: Color32 = Color32::from_rgb(0x4C, 0x8A, 0x1C);
pub const LIME_PALE: Color32 = Color32::from_rgb(0xE3, 0xF2, 0xCC);
pub const SELECT: Color32 = Color32::from_rgb(0xC4, 0xE3, 0x96);
pub const STRIPE: Color32 = Color32::from_rgb(0xF2, 0xF6, 0xEC);
pub const HEADER_TOP: Color32 = Color32::from_rgb(0x6B, 0x6B, 0x66);
pub const HEADER_BOT: Color32 = Color32::from_rgb(0x3E, 0x3E, 0x3A);
pub const LCD_BG: Color32 = Color32::from_rgb(0x1D, 0x27, 0x12);
pub const LCD_FG: Color32 = Color32::from_rgb(0xB9, 0xF0, 0x6E);
pub const STAR: Color32 = Color32::from_rgb(0xF2, 0xB1, 0x1A);
pub const ERROR: Color32 = Color32::from_rgb(0xB0, 0x2A, 0x1A);

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);

    // DejaVu Sans descends from Bitstream Vera, the same family as Verdana —
    // exactly the kind of face these clients shipped with.
    let mut fonts = FontDefinitions::default();
    for (name, path) in [
        ("dejavu", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        ("dejavu-bold", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
            if name == "dejavu" {
                fonts.families.entry(FontFamily::Proportional).or_default().insert(0, name.into());
            } else {
                fonts.families.insert(FontFamily::Name("bold".into()), vec![name.into(), "dejavu".into()]);
            }
        }
    }
    if !fonts.families.contains_key(&FontFamily::Name("bold".into())) {
        let p = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(FontFamily::Name("bold".into()), p);
    }
    ctx.set_fonts(fonts);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(10.5)),
            (TextStyle::Body, FontId::proportional(12.5)),
            (TextStyle::Button, FontId::proportional(12.5)),
            (TextStyle::Heading, FontId::new(17.0, FontFamily::Name("bold".into()))),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = vec2(6.0, 4.0);
        s.button_padding = vec2(9.0, 3.0);
        s.interact_size.y = 21.0;

        let v = &mut style.visuals;
        v.dark_mode = false;
        v.override_text_color = None;
        v.panel_fill = PANEL;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(2);
        v.menu_corner_radius = CornerRadius::same(1);
        v.extreme_bg_color = WHITE;
        v.text_edit_bg_color = Some(WHITE);
        v.faint_bg_color = STRIPE;
        v.hyperlink_color = LIME_DARK;
        v.selection.bg_fill = SELECT;
        v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(0x2C, 0x4A, 0x10));
        v.table.striped = true;
        v.table.stripe_fill = Some(STRIPE);
        v.table.header_fill = Color32::from_rgb(0xDD, 0xDD, 0xD6);

        let w = &mut v.widgets;
        for (wv, fill, stroke) in [
            (&mut w.noninteractive, PANEL, BORDER_LIGHT),
            (&mut w.inactive, Color32::from_rgb(0xEE, 0xEE, 0xE9), BORDER),
            (&mut w.hovered, LIME_PALE, LIME_DARK),
            (&mut w.active, SELECT, LIME_DARK),
            (&mut w.open, LIME_PALE, LIME_DARK),
        ] {
            wv.bg_fill = fill;
            wv.weak_bg_fill = fill;
            wv.bg_stroke = Stroke::new(1.0, stroke);
            wv.corner_radius = CornerRadius::same(2);
            wv.fg_stroke = Stroke::new(1.0, TEXT);
            wv.expansion = 0.0;
        }
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    });
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// Vertical two-colour gradient.
pub fn vgrad(p: &Painter, r: Rect, top: Color32, bot: Color32) {
    let mut m = Mesh::default();
    m.colored_vertex(r.left_top(), top);
    m.colored_vertex(r.right_top(), top);
    m.colored_vertex(r.left_bottom(), bot);
    m.colored_vertex(r.right_bottom(), bot);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    p.add(Shape::mesh(m));
}

/// Dark section title bar with white bold text, full available width.
pub fn title_bar(ui: &mut Ui, text: &str) -> Rect {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let p = ui.painter();
    vgrad(p, r, HEADER_TOP, HEADER_BOT);
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, Color32::from_gray(0x90)));
    p.text(r.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, text, bold(12.0), WHITE);
    r
}

/// Sunken white box border (Win9x/Swing style).
pub fn sunken(p: &Painter, r: Rect, fill: Color32) {
    p.rect_filled(r, CornerRadius::ZERO, fill);
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, BORDER));
    p.line_segment([r.left_top(), r.left_bottom()], Stroke::new(1.0, BORDER));
    p.line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0, WHITE));
    p.line_segment([r.right_top(), r.right_bottom()], Stroke::new(1.0, WHITE));
}

/// XP-era segmented progress bar.
pub fn seg_progress(p: &Painter, r: Rect, frac: f32, color: Color32) {
    sunken(p, r, WHITE);
    let inner = r.shrink(2.0);
    let fill_w = inner.width() * frac.clamp(0.0, 1.0);
    let (block, gap) = (6.0f32, 2.0f32);
    let mut x = inner.left();
    while x < inner.left() + fill_w - 0.5 {
        let w = block.min(inner.left() + fill_w - x);
        let b = Rect::from_min_size(pos2(x, inner.top()), vec2(w, inner.height()));
        vgrad(p, b, lighten(color, 0.45), color);
        x += block + gap;
    }
}

pub fn lighten(c: Color32, t: f32) -> Color32 {
    let l = |v: u8| (v as f32 + (255.0 - v as f32) * t) as u8;
    Color32::from_rgb(l(c.r()), l(c.g()), l(c.b()))
}

/// Five-point star centred at `c`.
pub fn star(p: &Painter, c: Pos2, r: f32, fill: Color32) {
    let mut m = Mesh::default();
    m.colored_vertex(c, fill);
    for i in 0..10 {
        let a = std::f32::consts::PI * (i as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
        let rr = if i % 2 == 0 { r } else { r * 0.45 };
        m.colored_vertex(c + vec2(a.cos() * rr, a.sin() * rr), fill);
    }
    for i in 0..10u32 {
        m.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
    }
    p.add(Shape::mesh(m));
}

pub fn stars(p: &Painter, left_center: Pos2, n: u32, of: u32) {
    for i in 0..of {
        let c = left_center + vec2(6.0 + i as f32 * 11.0, 0.0);
        star(p, c, 5.0, if i < n { STAR } else { Color32::from_gray(0xD4) });
    }
}

/// The app's lime-slice logo.
pub fn logo(p: &Painter, c: Pos2, r: f32) {
    p.circle_filled(c, r, LIME_DARK);
    p.circle_filled(c, r * 0.88, Color32::from_rgb(0xF4, 0xFA, 0xE6));
    p.circle_filled(c, r * 0.8, LIME);
    for i in 0..8 {
        let a = std::f32::consts::TAU * i as f32 / 8.0;
        p.line_segment(
            [c + vec2(a.cos(), a.sin()) * r * 0.12, c + vec2(a.cos(), a.sin()) * r * 0.8],
            Stroke::new((r * 0.09).max(1.0), Color32::from_rgb(0xF4, 0xFA, 0xE6)),
        );
    }
    p.circle_filled(c, r * 0.14, Color32::from_rgb(0xF4, 0xFA, 0xE6));
}

/// Raster version of the logo for the window icon.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let c = size as f32 / 2.0;
    let r = c - 1.0;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let d = (dx * dx + dy * dy).sqrt() / r;
            let a = dy.atan2(dx).rem_euclid(std::f32::consts::TAU / 8.0);
            let seg_dist = (a.min(std::f32::consts::TAU / 8.0 - a)) * d * r;
            let px: [u8; 4] = if d > 1.0 {
                [0, 0, 0, 0]
            } else if d > 0.88 {
                [0x4C, 0x8A, 0x1C, 255]
            } else if d > 0.8 || d < 0.14 || (d > 0.12 && seg_dist < r * 0.05) {
                [0xF4, 0xFA, 0xE6, 255]
            } else {
                [0x8C, 0xC6, 0x3F, 255]
            };
            out.extend_from_slice(&px);
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
pub enum Glyph {
    Prev,
    Play,
    Pause,
    Stop,
    Next,
}

/// Round silver media button with a painted glyph.
pub fn media_button(ui: &mut Ui, glyph: Glyph, size: f32, enabled: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter();
    let c = r.center();
    let rad = size / 2.0 - 1.0;
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered() && enabled;
    p.circle_filled(c + vec2(0.0, 1.0), rad, Color32::from_gray(0x9A));
    p.circle_filled(c, rad, if hovered { LIME_DARK } else { Color32::from_gray(0x7C) });
    let (top, bot) = if pressed {
        (Color32::from_gray(0xC0), Color32::from_gray(0xEC))
    } else if hovered {
        (Color32::from_rgb(0xF6, 0xFC, 0xEC), Color32::from_rgb(0xBF, 0xDE, 0x92))
    } else {
        (Color32::from_gray(0xFA), Color32::from_gray(0xC6))
    };
    // circular gradient approximated by stacked circles
    let steps = 8;
    for i in 0..steps {
        let t = i as f32 / steps as f32;
        let col = lerp(top, bot, t);
        p.circle_filled(c + vec2(0.0, (t - 0.5) * rad * 0.25), (rad - 1.0) * (1.0 - t * 0.12), col);
    }
    let g = if enabled { Color32::from_gray(0x2E) } else { Color32::from_gray(0xA0) };
    let s = size * 0.2;
    match glyph {
        Glyph::Play => {
            let pts = vec![c + vec2(-s * 0.7, -s), c + vec2(s * 1.1, 0.0), c + vec2(-s * 0.7, s)];
            p.add(Shape::convex_polygon(pts, g, Stroke::NONE));
        }
        Glyph::Pause => {
            for dx in [-s * 0.55, s * 0.55] {
                p.rect_filled(Rect::from_center_size(c + vec2(dx, 0.0), vec2(s * 0.6, s * 1.9)), 0.0, g);
            }
        }
        Glyph::Stop => {
            p.rect_filled(Rect::from_center_size(c, vec2(s * 1.6, s * 1.6)), 1.0, g);
        }
        Glyph::Prev | Glyph::Next => {
            let dir = if glyph == Glyph::Next { 1.0 } else { -1.0 };
            let tri = vec![
                c + vec2(-s * 0.8 * dir, -s * 0.85),
                c + vec2(s * 0.5 * dir, 0.0),
                c + vec2(-s * 0.8 * dir, s * 0.85),
            ];
            p.add(Shape::convex_polygon(tri, g, Stroke::NONE));
            p.rect_filled(
                Rect::from_center_size(c + vec2(s * 0.75 * dir, 0.0), vec2(s * 0.35, s * 1.7)),
                0.0,
                g,
            );
        }
    }
    resp
}

pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Horizontal scrub bar (seek / volume). Returns the fraction the user is
/// pointing at while dragging/clicking.
pub fn scrub(ui: &mut Ui, size: egui::Vec2, frac: f32, color: Color32) -> (Response, Option<f32>) {
    let (r, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let p = ui.painter();
    let track = Rect::from_center_size(r.center(), vec2(r.width(), 7.0));
    sunken(p, track, Color32::from_gray(0xF7));
    let hover_frac = resp
        .interact_pointer_pos()
        .map(|pos| ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0));
    let f = hover_frac.unwrap_or(frac).clamp(0.0, 1.0);
    let filled = Rect::from_min_max(track.left_top() + vec2(1.0, 1.0), pos2(track.left() + track.width() * f, track.bottom() - 1.0));
    if filled.width() > 0.0 {
        vgrad(p, filled, lighten(color, 0.4), color);
    }
    // knob
    let kx = track.left() + track.width() * f;
    let knob = Rect::from_center_size(pos2(kx, r.center().y), vec2(9.0, 15.0));
    vgrad(p, knob, Color32::from_gray(0xFA), Color32::from_gray(0xBE));
    p.rect_stroke(knob, 1.0, Stroke::new(1.0, if resp.hovered() { LIME_DARK } else { BORDER }), StrokeKind::Inside);
    (resp, hover_frac)
}

/// Five little signal bars, as in a connection-quality meter.
pub fn signal_bars(p: &Painter, left_bottom: Pos2, level: u32) {
    for i in 0..5u32 {
        let h = 3.0 + i as f32 * 2.2;
        let r = Rect::from_min_size(left_bottom + vec2(i as f32 * 4.0, -h), vec2(3.0, h));
        p.rect_filled(r, 0.0, if i < level { LIME_DARK } else { Color32::from_gray(0xC4) });
    }
}
