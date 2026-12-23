//! The window around the repos: no frame from the system, so its rounded corners, the strip on
//! the left, its buttons, and moving and resizing it are all drawn and handled here.

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Popup, Rect, ResizeDirection, Response, Sense,
    Stroke, StrokeKind, Ui, ViewportCommand, pos2, vec2,
};

use ramo::text::tr;

use crate::theme::{self, Palette};

pub const STRIP: f32 = 68.0;
const CORNER: u8 = 12;
/// How far from the edge, and along it from a corner, a drag resizes the window.
const EDGE: f32 = 5.0;
const CORNER_REACH: f32 = 14.0;

fn corner(ctx: &egui::Context) -> u8 {
    if is_filling(ctx) { 0 } else { CORNER }
}

/// Maximized or full screen.
pub fn is_filling(ctx: &egui::Context) -> bool {
    ctx.input(|i| {
        let v = i.viewport();
        v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false)
    })
}

/// Each part is painted once, with its outline: edges smoothed twice look jagged.
pub fn background(ui: &Ui, p: &Palette) {
    let window = ui.ctx().viewport_rect();
    let round = corner(ui.ctx());
    let line = match round {
        0 => Stroke::NONE,
        _ => Stroke::new(1.0, p.hairline),
    };
    let (strip, body) = window.split_left_right_at_x(window.left() + STRIP);
    ui.painter().with_clip_rect(body).rect(
        window,
        CornerRadius::same(round),
        p.base,
        line,
        StrokeKind::Inside,
    );
    let left = CornerRadius {
        nw: round,
        sw: round,
        ..CornerRadius::ZERO
    };
    ui.painter().rect_filled(strip, left, theme::STRIP);
}

/// Behind a question. The one egui draws is a rectangle, which shows in the rounded corners.
pub fn dim(ui: &Ui) {
    let round = CornerRadius::same(corner(ui.ctx()));
    ui.painter().rect_filled(
        ui.ctx().viewport_rect(),
        round,
        Color32::from_black_alpha(140),
    );
}

/// Moves the window, and fills the screen on a double click. To be laid before the buttons
/// it holds.
pub fn grip(ui: &Ui, rect: Rect, name: &str) {
    // Sensitive to clicks as well: a grip for drags only would move the window as soon as a
    // button on it is pressed, and Linux desktops then keep the release to themselves.
    let grip = ui.interact(rect, egui::Id::unique(name), Sense::click_and_drag());
    if grip.double_clicked() {
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if grip.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// To be laid last, over everything that touches the edges. True on a double click on the top
/// or bottom one, which asks for the height of the content.
pub fn resize_edges(ui: &Ui) -> bool {
    if is_filling(ui.ctx()) {
        return false;
    }
    let mut fit = false;
    let w = ui.ctx().viewport_rect();
    let (inner, reach) = (w.shrink(EDGE), w.shrink(CORNER_REACH));
    let zone = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
    use ResizeDirection as To;
    let sides = [
        (
            To::North,
            zone(reach.left(), w.top(), reach.right(), inner.top()),
        ),
        (
            To::South,
            zone(reach.left(), inner.bottom(), reach.right(), w.bottom()),
        ),
        (
            To::West,
            zone(w.left(), reach.top(), inner.left(), reach.bottom()),
        ),
        (
            To::East,
            zone(inner.right(), reach.top(), w.right(), reach.bottom()),
        ),
    ];
    // Two bars per corner, so that a corner covers the edges without covering a button.
    let corners = [
        (To::NorthWest, w.left_top()),
        (To::NorthEast, w.right_top()),
        (To::SouthWest, w.left_bottom()),
        (To::SouthEast, w.right_bottom()),
    ]
    .into_iter()
    .flat_map(|(to, at)| {
        let inward = (w.center() - at).to_pos2();
        let (x, y) = (inward.x.signum(), inward.y.signum());
        [(CORNER_REACH, EDGE), (EDGE, CORNER_REACH)]
            .map(|(along, down)| (to, Rect::from_two_pos(at, at + vec2(x * along, y * down))))
    });
    for (n, (to, rect)) in sides.into_iter().chain(corners).enumerate() {
        let id = egui::Id::unique("edge").with(n);
        let edge = ui.interact(rect, id, Sense::click_and_drag());
        if edge.hovered() || edge.dragged() {
            ui.ctx().set_cursor_icon(cursor(to));
        }
        if edge.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(to));
        }
        fit |= edge.double_clicked() && matches!(to, To::North | To::South);
    }
    fit
}

fn cursor(to: ResizeDirection) -> CursorIcon {
    match to {
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
    }
}

/// Close then minimize, for a layout that goes from right to left.
pub fn window_buttons(ui: &mut Ui, p: &Palette) {
    ui.spacing_mut().item_spacing.x = 4.0;
    if bare_button(ui, p, tr("Close", "Fermer"), p.red, paint_cross).clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }
    if bare_button(ui, p, tr("Minimize", "Réduire"), p.text, paint_dash).clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }
}

/// A button of the strip, its name below its drawing.
pub fn strip_button(ui: &mut Ui, label: &str, paint: fn(&Ui, Rect, Color32)) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(60.0, 48.0), Sense::click());
    let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    let lit = ui.is_enabled() && (open || response.hovered());
    if lit {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(6),
            theme::ON_STRIP.gamma_multiply(0.18),
        );
    }
    let color = match ui.is_enabled() {
        true => theme::ON_STRIP,
        false => theme::ON_STRIP.gamma_multiply(0.5),
    };
    let icon = Rect::from_center_size(pos2(rect.center().x, rect.top() + 16.0), vec2(17.0, 17.0));
    paint(ui, icon, color);
    ui.painter().text(
        pos2(rect.center().x, rect.bottom() - 7.0),
        egui::Align2::CENTER_BOTTOM,
        label,
        FontId::new(11.0, theme::medium()),
        color,
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A drawing without a frame around it.
pub fn bare_button(
    ui: &mut Ui,
    p: &Palette,
    hover: &str,
    hover_color: Color32,
    paint: fn(&Ui, Rect, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    let color = match response.hovered() {
        true => hover_color,
        false => p.muted,
    };
    paint(
        ui,
        Rect::from_center_size(rect.center(), vec2(16.0, 16.0)),
        color,
    );
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(hover)
}

fn paint_dash(ui: &Ui, rect: Rect, color: Color32) {
    let y = rect.center().y;
    ui.painter().line_segment(
        [pos2(rect.left() + 2.5, y), pos2(rect.right() - 2.5, y)],
        Stroke::new(1.4, color),
    );
}

pub fn paint_cross(ui: &Ui, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    let r = rect.shrink(rect.width() * 0.2);
    ui.painter()
        .line_segment([r.left_top(), r.right_bottom()], stroke);
    ui.painter()
        .line_segment([r.right_top(), r.left_bottom()], stroke);
}

/// Open and closed lines, in a square of 24 by 24.
fn paint_lines(ui: &Ui, rect: Rect, color: Color32, width: f32, lines: &[&[(f32, f32)]]) {
    let scale = rect.width() / 24.0;
    for line in lines {
        let points = line
            .iter()
            .map(|(x, y)| rect.min + vec2(*x, *y) * scale)
            .collect();
        ui.painter().line(points, Stroke::new(width, color));
    }
}

/// An arrow into a tray.
pub fn paint_fetch(ui: &Ui, rect: Rect, color: Color32) {
    paint_lines(
        ui,
        rect,
        color,
        1.5,
        &[
            &[
                (4.0, 16.5),
                (4.0, 19.0),
                (5.0, 20.0),
                (19.0, 20.0),
                (20.0, 19.0),
                (20.0, 16.5),
            ],
            &[(7.0, 11.0), (12.0, 16.0), (17.0, 11.0)],
            &[(12.0, 3.5), (12.0, 16.0)],
        ],
    );
}

/// An arrow down, for what comes in, and one up, for what goes out.
pub fn paint_sync(ui: &Ui, rect: Rect, color: Color32) {
    paint_lines(
        ui,
        rect,
        color,
        1.5,
        &[
            &[(7.5, 4.0), (7.5, 20.0)],
            &[(3.0, 15.5), (7.5, 20.0), (12.0, 15.5)],
            &[(16.5, 20.0), (16.5, 4.0)],
            &[(12.0, 8.5), (16.5, 4.0), (21.0, 8.5)],
        ],
    );
}

pub fn paint_trash(ui: &Ui, rect: Rect, color: Color32) {
    paint_lines(
        ui,
        rect,
        color,
        1.3,
        &[
            &[(4.0, 7.0), (20.0, 7.0)],
            &[
                (5.0, 7.0),
                (6.0, 20.0),
                (7.0, 21.0),
                (17.0, 21.0),
                (18.0, 20.0),
                (19.0, 7.0),
            ],
            &[
                (9.0, 7.0),
                (9.0, 4.0),
                (10.0, 3.0),
                (14.0, 3.0),
                (15.0, 4.0),
                (15.0, 7.0),
            ],
            &[(10.0, 11.0), (10.0, 17.0)],
            &[(14.0, 11.0), (14.0, 17.0)],
        ],
    );
}

pub fn paint_scissors(ui: &Ui, rect: Rect, color: Color32) {
    let scale = rect.width() / 24.0;
    for y in [7.0, 17.0] {
        ui.painter().circle_stroke(
            rect.min + vec2(6.0, y) * scale,
            3.0 * scale,
            Stroke::new(1.5, color),
        );
    }
    paint_lines(
        ui,
        rect,
        color,
        1.5,
        &[&[(8.6, 8.6), (19.5, 19.5)], &[(8.6, 15.4), (19.5, 4.5)]],
    );
}

pub fn paint_folders(ui: &Ui, rect: Rect, color: Color32) {
    paint_lines(
        ui,
        rect,
        color,
        1.5,
        &[
            &[
                (8.5, 3.0),
                (12.0, 3.0),
                (14.0, 5.5),
                (20.0, 5.5),
                (21.0, 6.5),
                (21.0, 15.0),
                (20.0, 16.0),
                (8.5, 16.0),
                (7.5, 15.0),
                (7.5, 4.0),
                (8.5, 3.0),
            ],
            &[
                (17.0, 16.0),
                (17.0, 19.0),
                (16.0, 20.0),
                (4.0, 20.0),
                (3.0, 19.0),
                (3.0, 8.0),
                (4.0, 7.0),
                (7.5, 7.0),
            ],
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, PointerButton, Pos2, RawInput, ViewportId};

    const SIZE: egui::Vec2 = vec2(760.0, 400.0);

    /// One frame per event, the way a slow hand sends them; returns what the window is told,
    /// the clicks on the button, and how many times the content's height is asked for.
    fn play(events: Vec<Event>) -> (Vec<ViewportCommand>, u32, u32) {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut told = Vec::new();
        let (mut clicks, mut fits) = (0, 0);
        let frames = std::iter::once(None).chain(events.into_iter().map(Some));
        for (n, event) in frames.enumerate() {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
                time: Some(n as f64 * 0.02),
                events: event.into_iter().collect(),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let window = ui.ctx().viewport_rect();
                grip(ui, window, "header");
                let button = Rect::from_min_size(pos2(4.0, 60.0), vec2(60.0, 48.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(button), |ui| {
                    if strip_button(ui, "Fetch all", paint_fetch).clicked() {
                        clicks += 1;
                    }
                });
                fits += u32::from(resize_edges(ui));
            });
            output.textures_delta.clear();
            if let Some(root) = output.viewport_output.get(&ViewportId::ROOT) {
                let about_the_window =
                    |c: &&ViewportCommand| !matches!(c, ViewportCommand::SetTheme(_));
                told.extend(root.commands.iter().filter(about_the_window).cloned());
            }
        }
        (told, clicks, fits)
    }

    fn press(at: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }

    fn drag(from: Pos2, to: Pos2) -> Vec<ViewportCommand> {
        play(vec![
            Event::PointerMoved(from),
            press(from, true),
            Event::PointerMoved(to),
        ])
        .0
    }

    #[test]
    fn edges_and_corners_resize() {
        use ResizeDirection as To;
        let (w, h) = (SIZE.x, SIZE.y);
        for (at, to) in [
            (pos2(w - 2.0, h / 2.0), To::East),
            (pos2(2.0, h / 2.0), To::West),
            (pos2(w / 2.0, 2.0), To::North),
            (pos2(w / 2.0, h - 2.0), To::South),
            (pos2(w - 2.0, h - 2.0), To::SouthEast),
            (pos2(w - 10.0, h - 2.0), To::SouthEast),
            (pos2(2.0, 10.0), To::NorthWest),
            (pos2(w - 2.0, 2.0), To::NorthEast),
            (pos2(2.0, h - 2.0), To::SouthWest),
        ] {
            let told = drag(at, pos2(w / 2.0, h / 2.0));
            assert_eq!(told, vec![ViewportCommand::BeginResize(to)], "{at:?}");
        }
    }

    #[test]
    fn the_rest_moves_the_window() {
        let told = drag(pos2(300.0, 20.0), pos2(340.0, 60.0));
        assert_eq!(told, vec![ViewportCommand::StartDrag]);
    }

    #[test]
    fn a_double_click_fills_the_screen() {
        let at = pos2(300.0, 20.0);
        let events = [true, false, true, false].map(|pressed| press(at, pressed));
        let (told, _, fits) = play(events.to_vec());
        assert_eq!((told, fits), (vec![ViewportCommand::Maximized(true)], 0));
    }

    #[test]
    fn a_double_click_on_the_top_or_bottom_edge_fits_the_height() {
        let (w, h) = (SIZE.x, SIZE.y);
        for (at, expected) in [
            (pos2(w / 2.0, 2.0), 1),
            (pos2(w / 2.0, h - 2.0), 1),
            (pos2(2.0, h / 2.0), 0),
            (pos2(w - 2.0, h - 2.0), 0),
        ] {
            let events = [true, false, true, false].map(|pressed| press(at, pressed));
            let (told, _, fits) = play(events.to_vec());
            assert_eq!((told, fits), (vec![], expected), "{at:?}");
        }
    }

    #[test]
    fn a_click_on_a_button_does_not_move_the_window() {
        let at = pos2(30.0, 80.0);
        let (told, clicks, _) = play(vec![
            Event::PointerMoved(at),
            press(at, true),
            press(at, false),
        ]);
        assert_eq!((told, clicks), (vec![], 1));
    }
}
