// The shared widget toolkit: everything the dashboard and the pop-up cards are
// built from. Same vocabulary as Monadeck's overlay (page header, titled
// section cards, label-left / control-right rows, pills, a progress ring), plus
// what a sleep remote needs: big toggle tiles, an animated switch, status tiles.
//
// Every control is custom-painted over an `allocate_exact_size` rect, sized for
// a laser (nothing interactive under ~52 pt), eases its hover/press state, and
// reports hover through [`note_hover`] so the controller can tick.
use std::sync::Arc;

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, Sense, Stroke, StrokeKind};

use crate::theme;

// --- hover reporting (haptics) -------------------------------------------------

fn hover_slot() -> egui::Id {
    egui::Id::new("nx-hovered-control")
}

/// Record that the laser is on this control this frame.
pub fn note_hover(ui: &egui::Ui, resp: &Response) {
    if resp.hovered() {
        ui.ctx().data_mut(|d| d.insert_temp(hover_slot(), resp.id));
    }
}

/// The control hovered during the frame just built, if any (clears the slot).
pub fn take_hover(ctx: &egui::Context) -> Option<egui::Id> {
    ctx.data_mut(|d| {
        let v = d.get_temp::<egui::Id>(hover_slot());
        d.remove::<egui::Id>(hover_slot());
        v
    })
}

/// Eased 0..1 hover amount for a response.
pub fn hover_t(ui: &egui::Ui, resp: &Response) -> f32 {
    ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12)
}

// --- painting helpers ---------------------------------------------------------

/// A rounded rect filled with an exact top→bottom gradient. Built as a triangle
/// fan over the rounded outline with per-vertex colours: a linear gradient
/// interpolated linearly is reproduced exactly by any triangulation. A raw mesh
/// isn't feathered, so follow it with a 1 px stroke to soften the rim.
pub fn gradient_rect(painter: &egui::Painter, rect: Rect, radius: f32, top: Color32, bottom: Color32) {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let colour_at = |p: Pos2| theme::mix(top, bottom, (p.y - rect.top()) / rect.height().max(1.0));
    let mut mesh = egui::Mesh::default();
    let centre = rect.center();
    mesh.colored_vertex(centre, colour_at(centre));
    let corners = [
        (Pos2::new(rect.right() - r, rect.top() + r), -90.0f32),
        (Pos2::new(rect.right() - r, rect.bottom() - r), 0.0),
        (Pos2::new(rect.left() + r, rect.bottom() - r), 90.0),
        (Pos2::new(rect.left() + r, rect.top() + r), 180.0),
    ];
    const STEPS: usize = 10;
    for (c, start) in corners {
        for i in 0..=STEPS {
            let a = (start + 90.0 * i as f32 / STEPS as f32).to_radians();
            let p = Pos2::new(c.x + r * a.cos(), c.y + r * a.sin());
            mesh.colored_vertex(p, colour_at(p));
        }
    }
    let n = (corners.len() * (STEPS + 1)) as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// A circular track with a progress arc sweeping clockwise from 12 o'clock,
/// rounded at both ends. `frac` is how much of the ring is lit.
pub fn ring(painter: &egui::Painter, centre: Pos2, radius: f32, width: f32, frac: f32, accent: Color32) {
    use std::f32::consts::{FRAC_PI_2, TAU};
    painter.circle_stroke(centre, radius, Stroke::new(width, theme::alpha(Color32::WHITE, 0.07)));
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.001 {
        return;
    }
    let start = -FRAC_PI_2;
    let sweep = frac * TAU;
    let n = 96;
    let at = |a: f32| Pos2::new(centre.x + radius * a.cos(), centre.y + radius * a.sin());
    let pts: Vec<Pos2> = (0..=n).map(|i| at(start + sweep * (i as f32 / n as f32))).collect();
    painter.add(egui::Shape::line(pts, Stroke::new(width, accent)));
    painter.circle_filled(at(start), width * 0.5, accent);
    painter.circle_filled(at(start + sweep), width * 0.5, accent);
}

/// One line of text, cut with an ellipsis if it would pass `max_w`.
pub fn fit_text(ui: &egui::Ui, text: &str, size: f32, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(size), color, max_w);
    job.wrap = egui::text::TextWrapping { max_width: max_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    ui.fonts(|f| f.layout_job(job))
}

/// A tinted rounded square carrying a glyph — the icon chip on tiles and rows.
pub fn icon_chip(painter: &egui::Painter, rect: Rect, glyph: &str, accent: Color32, lit: f32) {
    let fill = theme::mix(theme::alpha(Color32::WHITE, 0.06), theme::alpha(accent, 0.20), lit);
    painter.rect_filled(rect, CornerRadius::same((rect.height() * 0.3) as u8), fill);
    let fg = theme::mix(theme::ON_SURFACE_VAR, accent, lit);
    painter.text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(rect.height() * 0.52), fg);
}

/// An animated on/off switch centred at `c`. `t` is the eased 0..1 on-amount.
pub fn switch(painter: &egui::Painter, c: Pos2, t: f32, hover: f32) {
    let (w, h) = (50.0, 28.0);
    let track = Rect::from_center_size(c, egui::vec2(w, h));
    let off = theme::mix(theme::SURFACE_CONTAINER_HIGH, theme::HOVER, hover);
    painter.rect_filled(track, CornerRadius::same((h / 2.0) as u8), theme::mix(off, theme::PRIMARY, t));
    let x = track.left() + h / 2.0 + (w - h) * t;
    let knob = theme::mix(theme::ON_SURFACE_VAR, Color32::WHITE, t);
    painter.circle_filled(Pos2::new(x, c.y), h / 2.0 - 4.0, knob);
}

// --- structure ------------------------------------------------------------------

/// A page heading: accent glyph + title, with a quieter line under it.
pub fn page_header(ui: &mut egui::Ui, glyph: &str, title: &str, sub: &str) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(glyph).size(27.0).color(theme::PRIMARY));
        ui.add_space(6.0);
        ui.label(egui::RichText::new(title).size(27.0).strong().color(Color32::WHITE));
    });
    if !sub.is_empty() {
        ui.add_space(-6.0);
        ui.label(egui::RichText::new(sub).size(14.0).color(theme::ON_SURFACE_VAR));
    }
    ui.add_space(8.0);
}

/// A small caps-style label above a group.
pub fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text.to_uppercase()).size(12.0).strong().color(theme::ON_SURFACE_VAR));
    ui.add_space(-4.0);
}

/// A rounded container card.
pub fn card<R>(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::default()
        .fill(theme::SURFACE_CONTAINER)
        .stroke(Stroke::new(1.0f32, theme::alpha(Color32::WHITE, 0.05)))
        .corner_radius(18)
        .inner_margin(egui::Margin::symmetric(18, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(contents).inner
        })
        .inner
}

/// A faint full-width separator between rows in a card.
pub fn divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0f32, theme::alpha(Color32::WHITE, 0.07)));
}

// --- controls -------------------------------------------------------------------

/// A label-left / switch-right row inside a card; the whole row is the target.
/// Returns true if the value changed.
pub fn switch_row(ui: &mut egui::Ui, title: &str, sub: &str, value: &mut bool, enabled: bool) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), sense);
    note_hover(ui, &resp);
    let h = if enabled { hover_t(ui, &resp) } else { 0.0 };
    let on = ui.ctx().animate_bool_with_time(resp.id.with("on"), *value, 0.16);
    let p = ui.painter();
    if h > 0.001 {
        p.rect_filled(rect.expand2(egui::vec2(8.0, 0.0)), CornerRadius::same(12), theme::alpha(Color32::WHITE, 0.04 * h));
    }
    let dim = if enabled { 1.0 } else { 0.45 };
    let text_w = rect.width() - 70.0;
    p.galley(Pos2::new(rect.left(), rect.center().y - 20.0), fit_text(ui, title, 17.0, theme::alpha(theme::ON_SURFACE, dim), text_w), Color32::WHITE);
    p.galley(Pos2::new(rect.left(), rect.center().y + 3.0), fit_text(ui, sub, 13.0, theme::alpha(theme::ON_SURFACE_VAR, dim), text_w), Color32::WHITE);
    switch(p, Pos2::new(rect.right() - 27.0, rect.center().y), on * dim, h);
    if resp.clicked() {
        *value = !*value;
        true
    } else {
        false
    }
}

/// A big quick-settings tile: icon chip, switch, title, one line of what it
/// does. Lit with the accent while on. Returns true if the value changed.
pub fn toggle_tile(ui: &mut egui::Ui, size: egui::Vec2, glyph: &str, title: &str, sub: &str, value: &mut bool, enabled: bool) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    note_hover(ui, &resp);
    let h = if enabled { hover_t(ui, &resp) } else { 0.0 };
    let on = ui.ctx().animate_bool_with_time(resp.id.with("on"), *value, 0.18);
    let dim = if enabled { 1.0 } else { 0.45 };
    let lit = on * dim;

    let rect = rect.expand(h * 2.0);
    let p = ui.painter();
    let radius = CornerRadius::same(18);
    let base = theme::mix(theme::SURFACE_CONTAINER, theme::HOVER, h * 0.55);
    p.rect_filled(rect, radius, theme::mix(base, theme::PRIMARY_DEEP, 0.30 * lit));
    let rim = theme::mix(theme::alpha(Color32::WHITE, 0.05), theme::alpha(theme::PRIMARY, 0.55), lit);
    p.rect_stroke(rect, radius, Stroke::new(1.0f32, rim), StrokeKind::Inside);

    let pad = 16.0;
    let chip = Rect::from_min_size(rect.min + egui::vec2(pad, pad), egui::vec2(42.0, 42.0));
    icon_chip(p, chip, glyph, theme::PRIMARY, lit);
    switch(p, Pos2::new(rect.right() - pad - 25.0, chip.center().y), lit, h);
    // Text sits on the tile's floor, so a taller tile grows air in the middle.
    let text_w = rect.width() - pad * 2.0;
    p.galley(Pos2::new(rect.left() + pad, rect.bottom() - pad - 42.0), fit_text(ui, title, 17.5, theme::alpha(Color32::WHITE, dim), text_w), Color32::WHITE);
    p.galley(Pos2::new(rect.left() + pad, rect.bottom() - pad - 17.0), fit_text(ui, sub, 13.0, theme::alpha(theme::ON_SURFACE_VAR, dim), text_w), Color32::WHITE);

    if resp.clicked() {
        *value = !*value;
        true
    } else {
        false
    }
}

/// How a [`wide_button`] is dressed.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    /// A neutral surface button.
    Neutral,
    /// Currently in effect — tinted with `accent`.
    Active(Color32),
    /// The page's main action — filled with the brand accent.
    Primary,
    /// Outlined, turns red: destructive.
    Danger,
    /// Armed destructive action (second tap confirms) — filled red.
    DangerArmed,
}

/// A full-width button: glyph, label, optional second line.
pub fn wide_button(ui: &mut egui::Ui, size: egui::Vec2, glyph: &str, label: &str, sub: &str, tone: Tone, enabled: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    note_hover(ui, &resp);
    let h = if enabled { hover_t(ui, &resp) } else { 0.0 };
    let dim: f32 = if enabled { 1.0 } else { 0.45 };
    let rect = rect.expand(h * 1.5);
    let radius = CornerRadius::same(16);
    let p = ui.painter();
    let (fill, rim, fg, sub_fg, glyph_fg) = match tone {
        Tone::Neutral => (
            theme::mix(theme::SURFACE_CONTAINER, theme::HOVER, h * 0.7),
            theme::alpha(Color32::WHITE, 0.05),
            theme::ON_SURFACE,
            theme::ON_SURFACE_VAR,
            theme::mix(theme::ON_SURFACE_VAR, Color32::WHITE, h),
        ),
        Tone::Active(a) => (
            theme::mix(theme::mix(theme::SURFACE_CONTAINER, a, 0.24), a, h * 0.10),
            theme::alpha(a, 0.6),
            Color32::WHITE,
            theme::mix(theme::ON_SURFACE_VAR, a, 0.45),
            a,
        ),
        Tone::Primary => (theme::mix(theme::PRIMARY, Color32::WHITE, h * 0.14), Color32::TRANSPARENT, theme::ON_PRIMARY, theme::alpha(theme::ON_PRIMARY, 0.75), theme::ON_PRIMARY),
        Tone::Danger => (
            theme::mix(Color32::TRANSPARENT, theme::alpha(theme::DANGER, 0.16), h),
            theme::mix(theme::OUTLINE, theme::DANGER, h),
            theme::mix(theme::ON_SURFACE, theme::DANGER, h * 0.6),
            theme::ON_SURFACE_VAR,
            theme::mix(theme::ON_SURFACE_VAR, theme::DANGER, h),
        ),
        Tone::DangerArmed => (theme::mix(theme::DANGER, Color32::WHITE, h * 0.12), Color32::TRANSPARENT, Color32::WHITE, theme::alpha(Color32::WHITE, 0.8), Color32::WHITE),
    };
    p.rect_filled(rect, radius, theme::alpha(fill, dim.max(0.6)));
    if rim != Color32::TRANSPARENT {
        p.rect_stroke(rect, radius, Stroke::new(1.0f32, rim), StrokeKind::Inside);
    }
    let x = rect.left() + 22.0;
    p.text(Pos2::new(x + 12.0, rect.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(25.0), theme::alpha(glyph_fg, dim));
    let tx = x + 36.0;
    let text_w = rect.right() - tx - 16.0;
    if sub.is_empty() {
        let g = fit_text(ui, label, 17.5, theme::alpha(fg, dim), text_w);
        p.galley(Pos2::new(tx, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
    } else {
        p.galley(Pos2::new(tx, rect.center().y - 21.0), fit_text(ui, label, 17.0, theme::alpha(fg, dim), text_w), Color32::WHITE);
        p.galley(Pos2::new(tx, rect.center().y + 2.0), fit_text(ui, sub, 13.0, theme::alpha(sub_fg, dim), text_w), Color32::WHITE);
    }
    resp
}

/// A read-only status tile: icon chip, small label, the value, a quiet detail.
pub fn status_tile(ui: &mut egui::Ui, size: egui::Vec2, glyph: &str, label: &str, value: &str, detail: &str, accent: Option<Color32>) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    let radius = CornerRadius::same(16);
    p.rect_filled(rect, radius, theme::SURFACE_CONTAINER);
    p.rect_stroke(rect, radius, Stroke::new(1.0f32, theme::alpha(Color32::WHITE, 0.05)), StrokeKind::Inside);
    let chip = Rect::from_min_size(Pos2::new(rect.left() + 14.0, rect.center().y - 21.0), egui::vec2(42.0, 42.0));
    icon_chip(p, chip, glyph, accent.unwrap_or(theme::ON_SURFACE_VAR), if accent.is_some() { 1.0 } else { 0.0 });
    let tx = chip.right() + 12.0;
    let text_w = rect.right() - tx - 12.0;
    // A third line only fits a tall tile; a compact one folds the detail into
    // the value line (truncated if long).
    let compact = rect.height() < 78.0;
    let merged;
    let (value, detail) = if compact && !detail.is_empty() {
        merged = format!("{value}  ·  {detail}");
        (merged.as_str(), "")
    } else {
        (value, detail)
    };
    let top = rect.center().y - if detail.is_empty() { 20.0 } else { 27.0 };
    p.galley(Pos2::new(tx, top), fit_text(ui, label, 12.0, theme::ON_SURFACE_VAR, text_w), Color32::WHITE);
    let value_fg = if accent.is_some() { Color32::WHITE } else { theme::ON_SURFACE_VAR };
    p.galley(Pos2::new(tx, top + 16.0), fit_text(ui, value, 16.0, value_fg, text_w), Color32::WHITE);
    if !detail.is_empty() {
        p.galley(Pos2::new(tx, top + 38.0), fit_text(ui, detail, 12.0, theme::ON_SURFACE_VAR, text_w), Color32::WHITE);
    }
}

/// A small read-only pill (a saved pose's name, a fact).
pub fn chip(ui: &mut egui::Ui, glyph: &str, text: &str) {
    let g = ui.fonts(|f| f.layout_no_wrap(format!("{glyph}  {text}"), FontId::proportional(14.0), theme::ON_SURFACE));
    let (rect, _) = ui.allocate_exact_size(g.size() + egui::vec2(24.0, 14.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same((rect.height() / 2.0) as u8), theme::SURFACE_CONTAINER_HIGH);
    p.galley(rect.min + egui::vec2(12.0, 7.0), g, Color32::WHITE);
}

/// A selectable pill with a glyph and a name (the night-profile chips).
/// `selected` lights it with the accent. Returns the response.
pub fn choice_chip(ui: &mut egui::Ui, glyph: &str, label: &str, selected: bool, enabled: bool) -> Response {
    let max_w = 190.0;
    let g = fit_text(ui, label, 15.0, Color32::WHITE, max_w - 58.0);
    let size = egui::vec2(g.size().x + 58.0, 44.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    note_hover(ui, &resp);
    let h = if enabled { hover_t(ui, &resp) } else { 0.0 };
    let on = ui.ctx().animate_bool_with_time(resp.id.with("on"), selected, 0.16);
    let dim: f32 = if enabled { 1.0 } else { 0.45 };
    let p = ui.painter();
    let radius = CornerRadius::same(22);
    let fill = theme::mix(theme::mix(theme::SURFACE_CONTAINER_HIGH, theme::HOVER, h), theme::PRIMARY, on);
    p.rect_filled(rect, radius, theme::alpha(fill, dim));
    let rim = theme::mix(theme::alpha(Color32::WHITE, 0.06), theme::alpha(theme::PRIMARY, 0.0), on);
    p.rect_stroke(rect, radius, Stroke::new(1.0f32, rim), StrokeKind::Inside);
    let fg = theme::alpha(theme::mix(theme::mix(theme::ON_SURFACE, Color32::WHITE, h), theme::ON_PRIMARY, on), dim);
    p.text(Pos2::new(rect.left() + 24.0, rect.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(19.0), fg);
    let g = fit_text(ui, label, 15.0, fg, max_w - 58.0);
    p.galley(Pos2::new(rect.left() + 42.0, rect.center().y - g.size().y / 2.0), g, fg);
    resp
}

/// A pill like [`chip`] that can be tapped, as tall as a [`choice_chip`] so a
/// laser can hit it. `lit` fills it with the accent.
pub fn tap_chip(ui: &mut egui::Ui, glyph: &str, text: &str, lit: bool, enabled: bool) -> Response {
    let g = ui.fonts(|f| f.layout_no_wrap(format!("{glyph}  {text}"), FontId::proportional(14.5), Color32::WHITE));
    let size = egui::vec2(g.size().x + 32.0, 44.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    note_hover(ui, &resp);
    let h = if enabled { hover_t(ui, &resp) } else { 0.0 };
    let on = ui.ctx().animate_bool_with_time(resp.id.with("on"), lit, 0.16);
    let p = ui.painter();
    let radius = CornerRadius::same(22);
    let fill = theme::mix(theme::mix(theme::SURFACE_CONTAINER_HIGH, theme::HOVER, h), theme::PRIMARY, on);
    p.rect_filled(rect, radius, fill);
    let fg = theme::mix(theme::mix(theme::ON_SURFACE, Color32::WHITE, h), theme::ON_PRIMARY, on);
    p.galley(Pos2::new(rect.left() + 16.0, rect.center().y - g.size().y / 2.0), g, fg);
    resp
}

/// A square icon button (rail entries, the status bar's close).
pub fn icon_button(ui: &mut egui::Ui, side: f32, glyph: &str, active: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), Sense::click());
    note_hover(ui, &resp);
    let h = hover_t(ui, &resp);
    let on = ui.ctx().animate_bool_with_time(resp.id.with("on"), active, 0.16);
    let p = ui.painter();
    let fill = theme::mix(theme::alpha(Color32::WHITE, 0.07 * h), theme::PRIMARY, on);
    p.rect_filled(rect, CornerRadius::same((side * 0.29) as u8), fill);
    let fg = theme::mix(theme::mix(theme::ON_SURFACE_VAR, Color32::WHITE, h), theme::ON_PRIMARY, on);
    p.text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(side * 0.48), fg);
    resp
}

/// "Keys — what they do" line for the controls reference.
pub fn key_row(ui: &mut egui::Ui, keys: &str, what: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), Sense::hover());
    let p = ui.painter();
    let key_w = 178.0;
    p.galley(Pos2::new(rect.left(), rect.center().y - 10.0), fit_text(ui, keys, 14.5, theme::ON_SURFACE, key_w), Color32::WHITE);
    p.galley(Pos2::new(rect.left() + key_w + 10.0, rect.center().y - 9.0), fit_text(ui, what, 13.5, theme::ON_SURFACE_VAR, rect.width() - key_w - 10.0), Color32::WHITE);
}

/// What a slider's track shows.
#[derive(Clone, Copy)]
pub enum Track {
    /// Filled up to the knob in this colour.
    Fill(Color32),
    /// The color temperature curve, warm (left) to cool (right), from `min`
    /// to `max` Kelvin.
    Kelvin { min: u32, max: u32 },
}

/// A laser-sized slider card: icon + label on the left, the value on the
/// right, a thick track below, `note` under it (amber when `warn`). The whole
/// card is the target: press anywhere and drag. Returns the new value while
/// it's being moved (snapped to `step`), else `None`.
#[allow(clippy::too_many_arguments)]
pub fn slider(
    ui: &mut egui::Ui,
    glyph: &str,
    label: &str,
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    format: impl Fn(f32) -> String,
    track: Track,
    note: &str,
    warn: bool,
    enabled: bool,
) -> Option<f32> {
    let (lo, hi) = (*range.start(), *range.end());
    let height = if note.is_empty() { 96.0 } else { 116.0 };
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), sense);
    note_hover(ui, &resp);
    let h = if enabled { hover_t(ui, &resp) } else { 0.0 };
    let dim = if enabled { 1.0 } else { 0.42 };

    // While held, the knob follows the laser (not the engine's echo).
    let drag_id = resp.id.with("drag");
    let rail = Rect::from_min_max(Pos2::new(rect.left() + 22.0, rect.top() + 62.0), Pos2::new(rect.right() - 22.0, rect.top() + 76.0));
    let mut changed = None;
    let held = enabled && (resp.is_pointer_button_down_on() || resp.dragged());
    let shown = if held {
        if let Some(pos) = resp.interact_pointer_pos() {
            let t = ((pos.x - rail.left()) / rail.width()).clamp(0.0, 1.0);
            let mut v = lo + t * (hi - lo);
            if step > 0.0 {
                v = (v / step).round() * step;
            }
            let v = v.clamp(lo, hi);
            // Report each new value once: on press if it moved the knob, then
            // whenever the drag changes it (even back to where it started).
            let report = match ui.ctx().data(|d| d.get_temp::<f32>(drag_id)) {
                None => (v - value).abs() > f32::EPSILON,
                Some(prev) => (v - prev).abs() > f32::EPSILON,
            };
            if report {
                changed = Some(v);
            }
            ui.ctx().data_mut(|d| d.insert_temp(drag_id, v));
            v
        } else {
            value
        }
    } else {
        ui.ctx().data_mut(|d| d.remove::<f32>(drag_id));
        value
    };

    let p = ui.painter();
    let radius = CornerRadius::same(18);
    p.rect_filled(rect, radius, theme::mix(theme::SURFACE_CONTAINER, theme::HOVER, h * 0.5));
    p.rect_stroke(rect, radius, Stroke::new(1.0f32, theme::alpha(Color32::WHITE, 0.05 + 0.06 * h)), StrokeKind::Inside);
    let accent = match track {
        Track::Fill(c) => c,
        Track::Kelvin { .. } => theme::DAY,
    };
    let chip = Rect::from_min_size(Pos2::new(rect.left() + 18.0, rect.top() + 12.0), egui::vec2(36.0, 36.0));
    icon_chip(p, chip, glyph, theme::alpha(accent, dim), dim);
    p.galley(Pos2::new(chip.right() + 12.0, chip.center().y - 11.0), fit_text(ui, label, 17.0, theme::alpha(theme::ON_SURFACE, dim), rail.width() - 160.0), Color32::WHITE);
    p.text(Pos2::new(rect.right() - 22.0, chip.center().y), Align2::RIGHT_CENTER, format(shown), FontId::proportional(24.0), theme::alpha(Color32::WHITE, dim));

    // The track.
    let t = if hi > lo { ((shown - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 };
    let r = rail.height() / 2.0;
    p.rect_filled(rail, CornerRadius::same(r as u8), theme::alpha(theme::SURFACE_CONTAINER_HIGH, dim));
    match track {
        Track::Fill(c) => {
            let filled = Rect::from_min_max(rail.min, Pos2::new(rail.left() + rail.width() * t, rail.bottom()));
            if filled.width() > 1.0 {
                p.rect_filled(filled, CornerRadius::same(r as u8), theme::alpha(c, dim));
            }
        }
        Track::Kelvin { min, max } => {
            let colour = |f: f32| {
                let k = min as f32 + f * (max - min) as f32;
                let [cr, cg, cb] = nemurixr_core::color_temperature::kelvin_to_f32_gains(k.round() as u32);
                // Opaque, so the round caps don't double up over the strip.
                theme::mix(theme::SURFACE_CONTAINER_HIGH, Color32::from_rgb((cr * 255.0) as u8, (cg * 255.0) as u8, (cb * 255.0) as u8), 0.9 * dim)
            };
            let inner = rail.shrink2(egui::vec2(r, 0.0));
            let mut mesh = egui::Mesh::default();
            const N: usize = 24;
            for i in 0..=N {
                let f = i as f32 / N as f32;
                let x = inner.left() + inner.width() * f;
                let c = colour(f);
                mesh.colored_vertex(Pos2::new(x, inner.top()), c);
                mesh.colored_vertex(Pos2::new(x, inner.bottom()), c);
                if i > 0 {
                    let k = (i as u32) * 2;
                    mesh.add_triangle(k - 2, k - 1, k);
                    mesh.add_triangle(k - 1, k, k + 1);
                }
            }
            p.add(egui::Shape::mesh(mesh));
            p.circle_filled(Pos2::new(inner.left(), rail.center().y), r, colour(0.0));
            p.circle_filled(Pos2::new(inner.right(), rail.center().y), r, colour(1.0));
        }
    }
    let knob = Pos2::new(rail.left() + rail.width() * t, rail.center().y);
    let grow = if held { 3.0 } else { h * 2.0 };
    p.circle_filled(knob, 15.0 + grow + 4.0, theme::alpha(Color32::BLACK, 0.25 * dim));
    p.circle_filled(knob, 15.0 + grow, theme::alpha(Color32::WHITE, dim));
    if !note.is_empty() {
        let colour = if warn { theme::WARN } else { theme::ON_SURFACE_VAR };
        p.galley(Pos2::new(rect.left() + 22.0, rail.bottom() + 12.0), fit_text(ui, note, 13.0, theme::alpha(colour, if enabled || warn { 1.0 } else { 0.8 }), rect.width() - 44.0), Color32::WHITE);
    }
    changed
}
