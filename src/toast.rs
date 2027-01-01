//! A toast for a channel that just went live: laid over the window in the
//! corner (or the middle) the settings pick, expanding from a small bar, with a
//! short chime. Clicking it opens the channel.
//!
//! Window managers each have their own notifications, and none of them lets a
//! position be picked, so this one is painted by the app itself: it looks the
//! same on every platform, works while Rustich is fullscreen, and needs no
//! permission prompt.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::theme;

const CARD_WIDTH: f32 = 300.0;
const CARD_HEIGHT: f32 = 64.0;
const MARGIN: f32 = 14.0;
/// How long the card takes to open and to fold back up, in seconds.
const IN: f32 = 0.28;
const OUT: f32 = 0.22;
/// How long it stays open in between, in seconds.
const HOLD: f32 = 4.6;
const TOTAL: f32 = IN + HOLD + OUT;
const FRAME: Duration = Duration::from_millis(16);
/// How many channels wait their turn behind the toast on screen.
const MAX_QUEUE: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Position {
    TopLeft,
    #[default]
    TopRight,
    TopMiddle,
    BottomLeft,
    BottomMiddle,
    BottomRight,
}

impl Position {
    pub const ALL: [Position; 6] = [
        Position::TopLeft,
        Position::TopMiddle,
        Position::TopRight,
        Position::BottomLeft,
        Position::BottomMiddle,
        Position::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Position::TopLeft => "Top left",
            Position::TopRight => "Top right",
            Position::TopMiddle => "Top middle",
            Position::BottomLeft => "Bottom left",
            Position::BottomMiddle => "Bottom middle",
            Position::BottomRight => "Bottom right",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Position::TopLeft => "top-left",
            Position::TopRight => "top-right",
            Position::TopMiddle => "top-middle",
            Position::BottomLeft => "bottom-left",
            Position::BottomMiddle => "bottom-middle",
            Position::BottomRight => "bottom-right",
        }
    }

    pub fn parse(value: &str) -> Position {
        match value.trim().to_ascii_lowercase().as_str() {
            "top-left" => Position::TopLeft,
            "top-right" => Position::TopRight,
            "top-middle" | "top-center" | "top-centre" => Position::TopMiddle,
            "bottom-left" => Position::BottomLeft,
            "bottom-middle" | "bottom-center" | "bottom-centre" => Position::BottomMiddle,
            "bottom-right" => Position::BottomRight,
            _ => Position::TopRight,
        }
    }

    fn pivot(self) -> egui::Align2 {
        match self {
            Position::TopLeft => egui::Align2::LEFT_TOP,
            Position::TopRight => egui::Align2::RIGHT_TOP,
            Position::TopMiddle => egui::Align2::CENTER_TOP,
            Position::BottomLeft => egui::Align2::LEFT_BOTTOM,
            Position::BottomMiddle => egui::Align2::CENTER_BOTTOM,
            Position::BottomRight => egui::Align2::RIGHT_BOTTOM,
        }
    }
}

struct Active {
    channel: String,
    started: Instant,
}

#[derive(Default)]
pub struct Toasts {
    queue: VecDeque<String>,
    active: Option<Active>,
}

impl Toasts {
    /// Queues a channel that just went live. One toast is on screen at a time;
    /// a burst waits its turn instead of landing on top of itself.
    pub fn push(&mut self, channel: String, sound: bool) {
        if self.active.as_ref().is_some_and(|a| a.channel == channel)
            || self.queue.iter().any(|queued| queued == &channel)
            || self.queue.len() >= MAX_QUEUE
        {
            return;
        }
        if self.active.is_none() {
            self.start(channel, sound);
        } else {
            self.queue.push_back(channel);
        }
    }

    /// Shows a channel now, dropping whatever was on screen or waiting.
    pub fn preview(&mut self, channel: String, sound: bool) {
        self.queue.clear();
        self.active = None;
        self.start(channel, sound);
    }

    pub fn clear(&mut self) {
        self.queue.clear();
        self.active = None;
    }

    fn start(&mut self, channel: String, sound: bool) {
        if sound {
            chime();
        }
        self.active = Some(Active {
            channel,
            started: Instant::now(),
        });
    }

    /// Moves to the next toast once one is done, and asks for the frames the
    /// entrance and exit animations need.
    pub fn tick(&mut self, ctx: &egui::Context, sound: bool) {
        while self
            .active
            .as_ref()
            .is_some_and(|active| active.started.elapsed().as_secs_f32() >= TOTAL)
        {
            self.active = None;
            if let Some(channel) = self.queue.pop_front() {
                self.start(channel, sound);
            }
        }

        let Some(active) = &self.active else {
            return;
        };
        let age = active.started.elapsed().as_secs_f32();
        if age < IN || age >= IN + HOLD {
            ctx.request_repaint_after(FRAME);
        } else {
            ctx.request_repaint_after(Duration::from_secs_f32((IN + HOLD - age).max(0.0)));
        }
    }

    /// Paints the toast on screen. Returns the channel if it was clicked.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        position: Position,
        screen: egui::Rect,
        top: f32,
        bottom: f32,
        bar_top: Option<f32>,
    ) -> Option<String> {
        let active = self.active.as_ref()?;
        let age = active.started.elapsed().as_secs_f32();
        let (expand, fade) = animation(age);
        if expand <= 0.001 || fade <= 0.001 {
            return None;
        }
        let channel = active.channel.clone();

        let width = (screen.width() - MARGIN * 2.0).clamp(120.0, CARD_WIDTH);
        let height = CARD_HEIGHT.min((screen.height() - MARGIN * 2.0).max(32.0));
        let anchor = match position {
            Position::TopLeft => egui::pos2(screen.left() + MARGIN, top),
            Position::TopRight => egui::pos2(screen.right() - MARGIN, top),
            Position::TopMiddle => egui::pos2(screen.center().x, top),
            Position::BottomLeft => egui::pos2(screen.left() + MARGIN, bottom),
            Position::BottomRight => egui::pos2(screen.right() - MARGIN, bottom),
            Position::BottomMiddle => egui::pos2(screen.center().x, bottom),
        };
        // A toast along the bottom stays above the player bar instead of
        // landing across its controls.
        let anchor = match position {
            Position::BottomLeft | Position::BottomMiddle | Position::BottomRight => {
                egui::pos2(anchor.x, bar_top.unwrap_or(anchor.y))
            }
            _ => anchor,
        };
        let final_rect = final_rect(position, anchor, egui::vec2(width, height));
        // The bar opens from the edge it is anchored to: a thin bar that
        // widens and grows into the card, while its contents fade in.
        let reveal = egui::vec2(
            lerp(64.0f32.min(width), width, expand),
            lerp(8.0f32.min(height), height, expand),
        );

        let shown = egui::Area::new(egui::Id::unique("rustich-toast"))
            .order(egui::Order::Tooltip)
            .fixed_pos(anchor)
            .pivot(position.pivot())
            .show(ctx, |ui| {
                let (rect, response) = ui.allocate_exact_size(reveal, egui::Sense::click());
                let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

                let painter = ui.painter();
                let radius = egui::CornerRadius::same(10);
                painter.rect_filled(
                    rect.translate(egui::vec2(0.0, 3.0)).expand(1.0),
                    radius,
                    faded(egui::Color32::from_black_alpha(80), fade),
                );
                painter.rect_filled(rect, radius, faded(theme::CARD, fade));
                painter.rect_stroke(
                    rect,
                    radius,
                    egui::Stroke::new(1.0, faded(theme::LIVE, 0.45 * fade)),
                    egui::StrokeKind::Inside,
                );

                // The content stays where the full card has it and is simply
                // uncovered as the bar grows, rather than reflowing each frame.
                let content = fade * ((expand - 0.15) / 0.55).clamp(0.0, 1.0);
                if content > 0.001 {
                    let clip = painter.with_clip_rect(rect.intersect(final_rect));
                    let accent = egui::Rect::from_min_size(
                        final_rect.left_top() + egui::vec2(4.0, 12.0),
                        egui::vec2(3.0, (height - 24.0).max(1.0)),
                    );
                    clip.rect_filled(
                        accent,
                        egui::CornerRadius::same(2),
                        faded(theme::LIVE, content),
                    );

                    let dot = egui::pos2(final_rect.left() + 21.0, final_rect.center().y);
                    clip.circle_filled(dot, 4.5, faded(theme::LIVE, content));
                    clip.circle_stroke(
                        dot,
                        8.0,
                        egui::Stroke::new(1.5, faded(theme::LIVE, 0.28 * content)),
                    );

                    let text_x = final_rect.left() + 37.0;
                    let mut name = egui::text::LayoutJob::single_section(
                        channel.clone(),
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(15.0),
                            color: faded(theme::TEXT, content),
                            ..Default::default()
                        },
                    );
                    name.wrap = egui::text::TextWrapping {
                        max_width: (final_rect.right() - 14.0 - text_x).max(1.0),
                        max_rows: 1,
                        break_anywhere: true,
                        overflow_character: Some('…'),
                    };
                    let name = clip.layout_job(name);
                    clip.galley(
                        egui::pos2(
                            text_x,
                            final_rect.center().y - 9.0 - name.size().y * 0.5,
                        ),
                        name,
                        faded(theme::TEXT, content),
                    );
                    clip.text(
                        egui::pos2(text_x, final_rect.center().y + 10.0),
                        egui::Align2::LEFT_CENTER,
                        "is live now · click to watch",
                        egui::FontId::proportional(12.0),
                        faded(theme::MUTED, content),
                    );
                }

                response
            });

        if shown.inner.clicked() {
            self.active = None;
            return Some(channel);
        }
        None
    }
}

/// How open the toast is, 0 to 1, and how opaque it is.
fn animation(age: f32) -> (f32, f32) {
    if age < 0.0 {
        return (0.0, 0.0);
    }
    if age < IN {
        let t = (age / IN).clamp(0.0, 1.0);
        // Fast at first, easing into the full size rather than stopping dead.
        let open = 1.0 - (1.0 - t).powi(3);
        return (open, (age / 0.06).clamp(0.0, 1.0));
    }
    if age <= IN + HOLD {
        return (1.0, 1.0);
    }
    let t = ((age - IN - HOLD) / OUT).clamp(0.0, 1.0);
    let close = (1.0 - t).powi(2);
    (close, (1.0 - t).clamp(0.0, 1.0))
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn final_rect(position: Position, anchor: egui::Pos2, size: egui::Vec2) -> egui::Rect {
    let min = match position {
        Position::TopLeft | Position::BottomLeft => anchor,
        Position::TopMiddle | Position::BottomMiddle => {
            egui::pos2(anchor.x - size.x / 2.0, anchor.y)
        }
        Position::TopRight | Position::BottomRight => egui::pos2(anchor.x - size.x, anchor.y),
    };
    let min = match position {
        Position::BottomLeft | Position::BottomMiddle | Position::BottomRight => {
            egui::pos2(min.x, min.y - size.y)
        }
        _ => min,
    };
    egui::Rect::from_min_size(min, size)
}

fn faded(color: egui::Color32, alpha: f32) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        (color.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8,
    )
}

/// Plays the chime for a toast: a short two-note rise, generated here rather
/// than taken from a sound pack, so it is the same on every platform and the
/// release carries nothing extra for it.
pub fn chime() {
    let Some(path) = chime_file() else {
        return;
    };
    play(&path);
}

fn chime_file() -> Option<PathBuf> {
    let dir = crate::config::directory().unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("live-chime-v1.wav");
    let ready = std::fs::metadata(&path)
        .map(|meta| meta.len() > 44)
        .unwrap_or(false);
    if !ready && std::fs::write(&path, chime_wav()).is_err() {
        return None;
    }
    Some(path)
}

fn chime_wav() -> Vec<u8> {
    const RATE: u32 = 44_100;
    let seconds = 0.6f32;
    let frames = (RATE as f32 * seconds) as usize;
    let mut pcm = Vec::with_capacity(frames * 2);

    for i in 0..frames {
        let t = i as f32 / RATE as f32;
        let mut sample = 0.0f32;
        for (start, frequency, amplitude) in [(0.0f32, 880.0f32, 0.28f32), (0.11, 1318.51, 0.25)] {
            if t < start {
                continue;
            }
            let local = t - start;
            let attack = (local / 0.008).min(1.0);
            let decay = (-local * 6.5).exp();
            let envelope = attack * decay;
            let phase = std::f32::consts::TAU * frequency * local;
            sample += (phase.sin() + 0.18 * (phase * 2.0).sin()) * amplitude * envelope;
        }
        // A short fade at the very end so the buffer never cuts with a click.
        let tail = ((seconds - t) / 0.025).clamp(0.0, 1.0);
        let value = (sample * tail).clamp(-1.0, 1.0);
        pcm.extend_from_slice(&((value * f32::from(i16::MAX)) as i16).to_le_bytes());
    }

    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);
    wav
}

fn play(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = std::process::Command::new("/usr/bin/afplay")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            // Reap the player on its own thread so no zombie is left behind.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    #[cfg(windows)]
    play_windows(path);

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for program in ["pw-play", "paplay", "aplay"] {
            if let Ok(mut child) = std::process::Command::new(program)
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return;
            }
        }
    }
}

#[cfg(windows)]
fn play_windows(path: &Path) {
    use std::os::windows::ffi::OsStrExt;

    const SND_FILENAME: u32 = 0x0002_0000;
    const SND_NODEFAULT: u32 = 0x0002;

    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut std::ffi::c_void, flags: u32) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // On its own thread so the UI never waits for the sound to finish, and the
    // path is kept alive until the call returns.
    std::thread::spawn(move || unsafe {
        PlaySoundW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            SND_FILENAME | SND_NODEFAULT,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_round_trip_and_fall_back() {
        for position in Position::ALL {
            assert_eq!(Position::parse(position.as_str()), position);
        }
        assert_eq!(Position::parse("bottom-center"), Position::BottomMiddle);
        assert_eq!(Position::parse("somewhere"), Position::TopRight);
        assert_eq!(Position::parse(""), Position::TopRight);
    }

    #[test]
    fn animation_opens_and_folds_back_up() {
        let (open, alpha) = animation(0.0);
        assert_eq!(open, 0.0);
        assert_eq!(alpha, 0.0);
        let (open, alpha) = animation(IN);
        assert_eq!(open, 1.0);
        assert_eq!(alpha, 1.0);
        let (open, _) = animation(IN + HOLD + OUT);
        assert!(open < 0.001);
    }

    #[test]
    fn chime_is_a_valid_wav() {
        let wav = chime_wav();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            44_100
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        let data = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
        assert_eq!(data, wav.len() - 44);
        assert!(wav[44..].iter().any(|byte| *byte != 0));
    }

    #[test]
    fn rects_are_anchored_to_the_picked_position() {
        let anchor = egui::pos2(100.0, 50.0);
        let size = egui::vec2(300.0, 64.0);
        let top_right = final_rect(Position::TopRight, anchor, size);
        assert_eq!(top_right.right_top(), anchor);
        let bottom_middle = final_rect(Position::BottomMiddle, anchor, size);
        assert_eq!(bottom_middle.center_bottom(), anchor);
        let top_left = final_rect(Position::TopLeft, anchor, size);
        assert_eq!(top_left.left_top(), anchor);
    }
}
