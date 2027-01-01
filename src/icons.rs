//! Painted glyphs for the controls. Drawn with the painter rather than typed
//! from a font or loaded from an image, so they look the same on every platform
//! and stay sharp at any size.

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};

use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Replay,
    Volume,
    Mute,
    Chat,
    Stats,
    Settings,
    Fullscreen,
    FullscreenExit,
    More,
    Expand,
    Stop,
    Close,
    Star,
    StarFilled,
    Plus,
    Home,
}

/// Paints one glyph centred in `rect`, using the smaller side as its scale.
pub fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let stroke = Stroke::new((s * 0.095).clamp(1.35, 1.9), color);

    match icon {
        Icon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + Vec2::new(-s * 0.26, -s * 0.32),
                    c + Vec2::new(-s * 0.26, s * 0.32),
                    c + Vec2::new(s * 0.34, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            let bar = s * 0.20;
            for dx in [-s * 0.21, s * 0.07] {
                painter.rect_filled(
                    Rect::from_min_size(
                        egui::pos2(c.x + dx, c.y - s * 0.30),
                        egui::vec2(bar, s * 0.60),
                    ),
                    egui::CornerRadius::same(2),
                    color,
                );
            }
        }
        Icon::Replay => {
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.34, c.y - s * 0.30),
                    egui::pos2(c.x - s * 0.34, c.y + s * 0.30),
                ],
                stroke,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + Vec2::new(s * 0.30, -s * 0.28),
                    c + Vec2::new(s * 0.30, s * 0.28),
                    c + Vec2::new(-s * 0.18, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Volume | Icon::Mute => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + Vec2::new(-s * 0.38, -s * 0.15),
                    c + Vec2::new(-s * 0.20, -s * 0.15),
                    c + Vec2::new(s * 0.02, -s * 0.36),
                    c + Vec2::new(s * 0.02, s * 0.36),
                    c + Vec2::new(-s * 0.20, s * 0.15),
                    c + Vec2::new(-s * 0.38, s * 0.15),
                ],
                color,
                Stroke::NONE,
            ));
            if icon == Icon::Volume {
                painter.line_segment(
                    [
                        egui::pos2(c.x + s * 0.16, c.y - s * 0.20),
                        egui::pos2(c.x + s * 0.30, c.y),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(c.x + s * 0.30, c.y),
                        egui::pos2(c.x + s * 0.16, c.y + s * 0.20),
                    ],
                    stroke,
                );
            } else {
                let arm = s * 0.18;
                let x = c.x + s * 0.17;
                painter.line_segment(
                    [
                        egui::pos2(x - arm, c.y - arm),
                        egui::pos2(x + arm, c.y + arm),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(x - arm, c.y + arm),
                        egui::pos2(x + arm, c.y - arm),
                    ],
                    stroke,
                );
            }
        }
        Icon::Chat => {
            let body = Rect::from_min_max(
                egui::pos2(c.x - s * 0.38, c.y - s * 0.32),
                egui::pos2(c.x + s * 0.38, c.y + s * 0.18),
            );
            painter.rect_stroke(
                body,
                egui::CornerRadius::same(5),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - s * 0.18, c.y + s * 0.18),
                    egui::pos2(c.x + s * 0.02, c.y + s * 0.18),
                    egui::pos2(c.x - s * 0.20, c.y + s * 0.40),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stats => {
            let bar = s * 0.16;
            let bottom = c.y + s * 0.34;
            for (index, height) in [0.36f32, 0.68, 0.50].iter().enumerate() {
                let x = c.x + (index as f32 - 1.0) * s * 0.28;
                let top = bottom - s * 0.70 * *height;
                painter.rect_filled(
                    Rect::from_min_max(egui::pos2(x - bar * 0.5, top), egui::pos2(x + bar * 0.5, bottom)),
                    egui::CornerRadius::same(1),
                    color,
                );
            }
        }
        Icon::Settings => {
            for (dy, knob) in [(-0.26f32, 0.12f32), (0.0, -0.16), (0.26, 0.06)] {
                let y = c.y + s * dy;
                painter.line_segment(
                    [
                        egui::pos2(c.x - s * 0.36, y),
                        egui::pos2(c.x + s * 0.36, y),
                    ],
                    stroke,
                );
                painter.circle_filled(egui::pos2(c.x + s * knob, y), s * 0.10, color);
            }
        }
        Icon::Fullscreen | Icon::Expand => {
            let reach = s * 0.32;
            let arm = s * 0.17;
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = c + Vec2::new(sx * reach, sy * reach);
                painter.line_segment(
                    [corner, egui::pos2(corner.x - sx * arm, corner.y)],
                    stroke,
                );
                painter.line_segment(
                    [corner, egui::pos2(corner.x, corner.y - sy * arm)],
                    stroke,
                );
            }
        }
        Icon::FullscreenExit => {
            let reach = s * 0.33;
            let arm = s * 0.17;
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = c + Vec2::new(sx * reach, sy * reach);
                painter.line_segment(
                    [corner, egui::pos2(corner.x + sx * arm * 0.4, corner.y)],
                    stroke,
                );
                painter.line_segment(
                    [corner, egui::pos2(corner.x, corner.y + sy * arm * 0.4)],
                    stroke,
                );
            }
            // A small centre square marks the restored window.
            let inner = Rect::from_center_size(c, egui::vec2(s * 0.32, s * 0.32));
            painter.rect_stroke(
                inner,
                egui::CornerRadius::same(1),
                Stroke::new(stroke.width * 0.85, color),
                egui::StrokeKind::Inside,
            );
        }
        Icon::More => {
            for dx in [-0.26f32, 0.0, 0.26] {
                painter.circle_filled(egui::pos2(c.x + s * dx, c.y), (s * 0.085).max(1.1), color);
            }
        }
        Icon::Stop => {
            let side = s * 0.42;
            painter.rect_filled(
                Rect::from_center_size(c, egui::vec2(side, side)),
                egui::CornerRadius::same(2),
                color,
            );
        }
        Icon::Close => {
            let arm = s * 0.30;
            painter.line_segment(
                [
                    egui::pos2(c.x - arm, c.y - arm),
                    egui::pos2(c.x + arm, c.y + arm),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - arm, c.y + arm),
                    egui::pos2(c.x + arm, c.y - arm),
                ],
                stroke,
            );
        }
        Icon::Star | Icon::StarFilled => {
            let points = star_points(c, s * 0.42, s * 0.19);
            if icon == Icon::StarFilled {
                for index in 0..10 {
                    painter.add(egui::Shape::convex_polygon(
                        vec![c, points[index], points[(index + 1) % 10]],
                        color,
                        Stroke::NONE,
                    ));
                }
            } else {
                for index in 0..10 {
                    painter.line_segment(
                        [points[index], points[(index + 1) % 10]],
                        Stroke::new(stroke.width * 0.9, color),
                    );
                }
            }
        }
        Icon::Plus => {
            let arm = s * 0.30;
            painter.line_segment(
                [egui::pos2(c.x - arm, c.y), egui::pos2(c.x + arm, c.y)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x, c.y - arm), egui::pos2(c.x, c.y + arm)],
                stroke,
            );
        }
        Icon::Home => {
            let roof = s * 0.38;
            let wall = s * 0.28;
            painter.line_segment(
                [
                    egui::pos2(c.x - roof, c.y - s * 0.02),
                    egui::pos2(c.x, c.y - roof),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - roof),
                    egui::pos2(c.x + roof, c.y - s * 0.02),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - wall, c.y - s * 0.10),
                    egui::pos2(c.x - wall, c.y + s * 0.36),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - wall, c.y + s * 0.36),
                    egui::pos2(c.x + wall, c.y + s * 0.36),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + wall, c.y + s * 0.36),
                    egui::pos2(c.x + wall, c.y - s * 0.10),
                ],
                stroke,
            );
            let door = Stroke::new(stroke.width * 0.85, color);
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.10, c.y + s * 0.10),
                    egui::pos2(c.x + s * 0.10, c.y + s * 0.10),
                ],
                door,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - s * 0.10, c.y + s * 0.10),
                    egui::pos2(c.x - s * 0.10, c.y + s * 0.36),
                ],
                door,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + s * 0.10, c.y + s * 0.10),
                    egui::pos2(c.x + s * 0.10, c.y + s * 0.36),
                ],
                door,
            );
        }
    }
}

fn star_points(c: Pos2, outer: f32, inner: f32) -> Vec<Pos2> {
    (0..10)
        .map(|index| {
            let radius = if index % 2 == 0 { outer } else { inner };
            let angle =
                -std::f32::consts::FRAC_PI_2 + index as f32 * std::f32::consts::PI / 5.0;
            c + Vec2::new(angle.cos() * radius, angle.sin() * radius)
        })
        .collect()
}

fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    selected: bool,
    size: f32,
    tooltip: &str,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), sense);
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let response = if tooltip.is_empty() {
        response
    } else {
        response.on_hover_text(tooltip)
    };
    let label = if tooltip.is_empty() { "button" } else { tooltip };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let hovered = enabled && response.hovered();
    let radius = egui::CornerRadius::same(8);
    if selected {
        ui.painter().rect_filled(rect, radius, theme::ACCENT_SOFT);
    } else if hovered {
        ui.painter().rect_filled(rect, radius, theme::CONTROL_HOVER);
    }
    let color = if !enabled {
        theme::FAINT
    } else if selected {
        theme::ACCENT_LIGHT
    } else if hovered {
        theme::TEXT
    } else {
        theme::MUTED
    };
    let icon_size = (size * 0.56).clamp(15.0, 18.0);
    paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), egui::vec2(icon_size, icon_size)),
        icon,
        color,
    );
    response
}

/// A 32-point icon button for the player's control bar.
pub fn button(ui: &mut egui::Ui, icon: Icon, selected: bool, tooltip: &str) -> egui::Response {
    icon_button(ui, icon, selected, 32.0, tooltip, true)
}

/// A 24-point icon button for a row or an overlay.
pub fn compact(ui: &mut egui::Ui, icon: Icon, selected: bool, tooltip: &str) -> egui::Response {
    icon_button(ui, icon, selected, 24.0, tooltip, true)
}

/// An icon button that does nothing while disabled.
pub fn disabled(
    ui: &mut egui::Ui,
    icon: Icon,
    selected: bool,
    tooltip: &str,
    enabled: bool,
) -> egui::Response {
    icon_button(ui, icon, selected, 32.0, tooltip, enabled)
}
