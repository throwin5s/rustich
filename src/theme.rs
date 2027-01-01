//! Shared colors, type and spacing. Graphite surfaces keep the video in focus;
//! purple marks primary actions, links and selection.

use eframe::egui;

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(139, 92, 246);
pub const ACCENT_LIGHT: egui::Color32 = egui::Color32::from_rgb(196, 181, 253);
pub const ACCENT_SOFT: egui::Color32 = egui::Color32::from_rgb(48, 38, 82);
pub const ON_ACCENT: egui::Color32 = egui::Color32::WHITE;
pub const BACKGROUND: egui::Color32 = egui::Color32::from_rgb(13, 14, 18);
pub const CARD: egui::Color32 = egui::Color32::from_rgb(21, 22, 28);
pub const SURFACE: egui::Color32 = egui::Color32::from_rgb(28, 30, 39);
pub const CONTROL: egui::Color32 = egui::Color32::from_rgb(35, 37, 47);
pub const CONTROL_HOVER: egui::Color32 = egui::Color32::from_rgb(51, 53, 68);
pub const CONTROL_BORDER: egui::Color32 = egui::Color32::from_rgb(63, 65, 82);
const BORDER_HOVER: egui::Color32 = egui::Color32::from_rgb(88, 90, 118);
pub const HAIRLINE: egui::Color32 = egui::Color32::from_rgb(40, 42, 54);
pub const TEXT: egui::Color32 = egui::Color32::from_rgb(244, 244, 249);
pub const MUTED: egui::Color32 = egui::Color32::from_rgb(166, 168, 186);
pub const FAINT: egui::Color32 = egui::Color32::from_rgb(128, 130, 152);
pub const DANGER: egui::Color32 = egui::Color32::from_rgb(248, 113, 113);
pub const DANGER_SOFT: egui::Color32 = egui::Color32::from_rgb(66, 30, 36);
pub const LIVE: egui::Color32 = egui::Color32::from_rgb(74, 222, 128);
pub const WARN: egui::Color32 = egui::Color32::from_rgb(251, 191, 36);

/// The name at the top of the home screen.
pub const TITLE: f32 = 26.0;
/// The title of a card on the home screen.
pub const CARD_TITLE: f32 = 16.5;
/// Chart labels, below the smallest text style.
pub const CAPTION: f32 = 11.0;

/// One radius scale: controls, overlays, then cards and windows.
pub const RADIUS_SMALL: u8 = 6;
pub const RADIUS_MEDIUM: u8 = 10;
pub const RADIUS_LARGE: u8 = 14;

const SMALL: u8 = RADIUS_SMALL;
const MEDIUM: u8 = RADIUS_MEDIUM;
const LARGE: u8 = RADIUS_LARGE;

/// A rounded card, for a group of controls on the home screen.
pub fn card() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .corner_radius(egui::CornerRadius::same(LARGE))
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::same(18))
}

/// An inset pane inside a card or a settings panel.
pub fn group(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(SURFACE)
        .corner_radius(egui::CornerRadius::same(RADIUS_MEDIUM))
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new(title)
                    .size(11.0)
                    .strong()
                    .color(FAINT),
            );
            ui.add_space(8.0);
            add(ui);
        });
}

/// A panel floating over the video: dark enough to read, hairline edge.
pub fn overlay() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_black_alpha(230))
        .corner_radius(egui::CornerRadius::same(RADIUS_LARGE))
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::symmetric(10, 8))
}

/// The chat column down the right side: a card the height of the window, with
/// no rounding where it meets the window's own edge. (The left divider hairline
/// is painted in `ui_column` so it never double-boxes the window edges.)
pub fn chat_column() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .inner_margin(egui::Margin::symmetric(14, 12))
}

/// The title at the top of a home card.
pub fn card_title(ui: &mut egui::Ui, title: &str) -> egui::Response {
    ui.label(
        egui::RichText::new(title)
            .size(CARD_TITLE)
            .strong()
            .color(TEXT),
    )
}

/// A small heading above a group of settings.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(title).small().strong().color(FAINT));
    ui.add_space(2.0);
}

/// Stack the label over the control so the same form fits the player sidebar.
pub fn setting(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.push_id(label, |ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(egui::RichText::new(label).small().color(MUTED));
        add(ui);
    });
}

/// A checkbox with its own label, and an optional hint on hover.
pub fn toggle(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    value: &mut bool,
) -> egui::Response {
    let response = ui
        .checkbox(value, egui::RichText::new(label).color(TEXT))
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if hint.is_empty() {
        response
    } else {
        response.on_hover_text(hint)
    }
}

/// A small tinted tag, for a status beside a name or in an overlay.
pub fn tag(ui: &mut egui::Ui, label: &str, color: egui::Color32) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), egui::FontId::proportional(10.5), color);
    let size = egui::vec2(galley.size().x + 12.0, 18.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(5), tint(color, 38));
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, color);
    response
}

/// A segmented control: options in one rounded tray, the selected one lit.
/// Returns the option that was picked, if the selection changed.
pub fn segmented(
    ui: &mut egui::Ui,
    id_salt: &str,
    labels: &[&str],
    selected: usize,
) -> Option<usize> {
    let font = egui::FontId::proportional(13.0);
    let text_widths: Vec<f32> = labels
        .iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), font.clone(), TEXT)
                .size()
                .x
        })
        .collect();
    let text_total: f32 = text_widths.iter().sum();
    // Give each label 20 points of breathing room when there is space, and
    // tighten the padding on a narrow panel rather than running off its edge.
    let pad = ((ui.available_width() - text_total) / labels.len().max(1) as f32).clamp(8.0, 20.0);
    let widths: Vec<f32> = text_widths.into_iter().map(|width| width + pad).collect();
    let total: f32 = widths.iter().sum();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(total, 28.0), egui::Sense::hover());
    let radius = egui::CornerRadius::same(8);
    ui.painter().rect_filled(rect, radius, CONTROL);
    ui.painter().rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, HAIRLINE),
        egui::StrokeKind::Inside,
    );

    let mut clicked = None;
    let mut x = rect.left();
    for (index, width) in widths.iter().enumerate() {
        let seg = egui::Rect::from_min_size(
            egui::pos2(x, rect.top() + 2.0),
            egui::vec2(*width, rect.height() - 4.0),
        );
        x += *width;
        let response = ui
            .interact(
                seg,
                ui.scope_id().with((id_salt, index)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, labels[index])
        });
        let is_selected = index == selected;
        let color = if is_selected {
            ACCENT_LIGHT
        } else if response.hovered() {
            TEXT
        } else {
            MUTED
        };
        if is_selected {
            ui.painter()
                .rect_filled(seg, egui::CornerRadius::same(SMALL), ACCENT_SOFT);
            ui.painter().rect_stroke(
                seg,
                egui::CornerRadius::same(SMALL),
                egui::Stroke::new(1.0, ACCENT),
                egui::StrokeKind::Inside,
            );
        } else if response.hovered() {
            ui.painter()
                .rect_filled(seg, egui::CornerRadius::same(SMALL), CONTROL_HOVER);
        }
        let galley = ui
            .painter()
            .layout_no_wrap(labels[index].to_owned(), font.clone(), color);
        ui.painter()
            .galley(seg.center() - galley.size() * 0.5, galley, color);
        if response.clicked() && !is_selected {
            clicked = Some(index);
        }
    }
    clicked
}

fn tint(color: egui::Color32, alpha: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// The one filled button of a screen, for the action that screen is for.
pub fn primary(label: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label).strong().color(ON_ACCENT))
        .fill(ACCENT)
        .corner_radius(egui::CornerRadius::same(8))
}

/// Applies the visuals and the spacing once, at startup.
pub fn apply(ctx: &egui::Context) {
    // Pin Dark so native title bars (notably Windows 10/11) stay dark even when
    // the OS is in Light Mode, and custom visuals land in the active Dark slot.
    ctx.set_theme(egui::Theme::Dark);
    let mut visuals = egui::Visuals::dark();

    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = egui::Color32::from_rgb(14, 15, 20);
    visuals.faint_bg_color = SURFACE;
    visuals.hyperlink_color = ACCENT_LIGHT;
    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = egui::Stroke::new(1.0, ACCENT_LIGHT);
    visuals.window_corner_radius = egui::CornerRadius::same(LARGE);
    visuals.menu_corner_radius = egui::CornerRadius::same(MEDIUM);
    visuals.window_stroke = egui::Stroke::new(1.0, HAIRLINE);
    visuals.window_shadow = shadow(12);
    visuals.popup_shadow = shadow(10);
    // Everything that can be pressed gets the hand: tabs, buttons, the
    // picture, the checks. egui only asks for it on buttons, so the widgets
    // that are labels with a click sense ask for it themselves.
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    visuals.widgets.noninteractive.fg_stroke.color = TEXT;
    visuals.widgets.noninteractive.bg_stroke.color = HAIRLINE;
    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.weak_bg_fill = CARD;

    let pressed = ACCENT_SOFT;
    for (widget, fill, stroke) in [
        (&mut visuals.widgets.inactive, CONTROL, CONTROL_BORDER),
        (&mut visuals.widgets.hovered, CONTROL_HOVER, BORDER_HOVER),
        (&mut visuals.widgets.active, pressed, ACCENT),
        (&mut visuals.widgets.open, pressed, ACCENT),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = egui::Stroke::new(1.0, stroke);
        widget.fg_stroke.color = TEXT;
        widget.corner_radius = egui::CornerRadius::same(8);
        widget.expansion = 0.0;
    }

    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        // Room to hit: a control the height of the text it holds is a control
        // you miss.
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.slider_width = 140.0;
        style.spacing.interact_size.y = 28.0;
        style.text_styles = [
            (egui::TextStyle::Heading, egui::FontId::proportional(20.0)),
            (egui::TextStyle::Body, egui::FontId::proportional(14.0)),
            (egui::TextStyle::Button, egui::FontId::proportional(13.5)),
            (egui::TextStyle::Small, egui::FontId::proportional(12.0)),
            (egui::TextStyle::Monospace, egui::FontId::monospace(13.0)),
        ]
        .into();
    });
}

#[cfg(test)]
#[test]
fn update_button_fits_narrow_sidebar() {
    let ctx = egui::Context::default();
    apply(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 420.0));
    for _ in 0..2 {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::Panel::right("test-sidebar")
                    .exact_size(260.0)
                    .frame(chat_column())
                    .show(root, |ui| {
                        setting(ui, "Updates", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(&mut true, "Check for updates");
                                let button = ui.small_button("Check now");
                                assert_eq!(button.rect, button.interact_rect);
                                assert!(screen.contains_rect(button.rect));
                            });
                        });
                    });
            },
        );
        output.textures_delta.clear();
    }
}

fn shadow(blur: u8) -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 4],
        blur,
        spread: 0,
        color: egui::Color32::from_black_alpha(140),
    }
}
