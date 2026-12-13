use std::time::{Duration, Instant};

use crate::twitch::Variant;

pub const MEMORY_CEILING: u64 = 700 * 1024 * 1024;
const GRACE: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(8);
const STALL_MIN: Duration = Duration::from_millis(600);
const WARMUP: Duration = Duration::from_secs(12);
const RECOVER: Duration = Duration::from_secs(240);
const MAX_HEIGHT: u32 = 1080;

/// The quality policy for one tab, independent of the player and the clock.
pub struct Auto {
    checked: Instant,
    smooth_since: Instant,
    stall_since: Option<Instant>,
    counted_stall: bool,
    pending_stall: bool,
    ceiling: Option<(usize, Instant)>,
}

impl Auto {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            checked: now,
            smooth_since: now,
            stall_since: None,
            counted_stall: false,
            pending_stall: false,
            ceiling: None,
        }
    }

    pub fn reopened(&mut self, now: Instant) {
        self.checked = now;
        self.smooth_since = now;
        self.stall_since = None;
        self.counted_stall = false;
        self.pending_stall = false;
    }

    pub fn observe(&mut self, now: Instant, started: Instant, playing: bool, stalled: bool) {
        if !playing || stalled {
            self.smooth_since = now;
        }
        if !playing || !stalled || now.duration_since(started) < WARMUP {
            self.stall_since = None;
            self.counted_stall = false;
            return;
        }

        let since = *self.stall_since.get_or_insert(now);
        if !self.counted_stall && now.duration_since(since) >= STALL_MIN {
            self.counted_stall = true;
            self.pending_stall = true;
        }
    }

    pub fn step(
        &mut self,
        now: Instant,
        started: Instant,
        variants: &[Variant],
        current: usize,
        high_memory: impl FnOnce() -> bool,
    ) -> Option<usize> {
        if now.duration_since(started) < WARMUP || now.duration_since(self.checked) < SETTLE {
            return None;
        }
        self.checked = now;
        let height = variants.get(current)?.height?;
        if std::mem::take(&mut self.pending_stall) || high_memory() {
            return ((current + 1)..variants.len()).find(|&i| {
                !variants[i].audio_only && variants[i].height.is_some_and(|h| h < height)
            });
        }
        if self.stall_since.is_some() || now.duration_since(self.smooth_since) < GRACE {
            return None;
        }
        let ceiling = self
            .ceiling
            .filter(|(_, at)| now.duration_since(*at) < RECOVER);
        (0..current).rev().find(|&i| {
            !variants[i].audio_only
                && variants[i]
                    .height
                    .is_some_and(|h| h > height && h <= MAX_HEIGHT)
                && ceiling.is_none_or(|(blocked, _)| i > blocked)
        })
    }

    pub fn stepped_down(&mut self, from: usize, now: Instant) {
        self.ceiling = Some((from, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variants<const N: usize>(heights: [u32; N]) -> [Variant; N] {
        heights.map(|height| Variant {
            label: height.to_string(),
            height: Some(height),
            bandwidth: height.into(),
            audio_only: false,
            url: String::new(),
        })
    }

    #[test]
    fn one_step_per_continuous_stall() {
        let mut auto = Auto::new();
        let started = Instant::now();
        auto.reopened(started);
        let variants = variants([720, 720, 480]);
        auto.observe(started, started, true, true);
        let now = started + WARMUP;
        auto.observe(now, started, true, true);
        assert_eq!(auto.step(now, started, &variants, 0, || false), None);
        let now = now + SETTLE;
        auto.observe(now, started, true, true);
        assert_eq!(auto.step(now, started, &variants, 0, || false), Some(2));
        let now = now + SETTLE;
        auto.observe(now, started, true, true);
        assert_eq!(auto.step(now, started, &variants, 0, || false), None);
        auto.observe(now, started, true, false);
        auto.observe(now, started, true, true);
        let now = now + SETTLE;
        auto.observe(now, started, true, true);
        assert_eq!(auto.step(now, started, &variants, 0, || false), Some(2));
    }

    #[test]
    fn climb_waits_for_smooth_play_and_respects_caps() {
        let mut auto = Auto::new();
        let started = Instant::now();
        auto.reopened(started);
        let variants = variants([1440, 1080, 720, 480]);
        let paused = started + GRACE;
        auto.observe(paused, started, false, false);
        assert_eq!(
            auto.step(paused + SETTLE, started, &variants, 2, || false),
            None
        );
        let smooth = paused + GRACE;
        assert_eq!(auto.step(smooth, started, &variants, 2, || false), Some(1));
        auto.stepped_down(1, smooth);
        assert_eq!(
            auto.step(smooth + SETTLE, started, &variants, 2, || false),
            None
        );
        assert_eq!(
            auto.step(smooth + RECOVER, started, &variants, 2, || false),
            Some(1)
        );
        assert_eq!(
            auto.step(smooth + RECOVER + SETTLE, started, &variants, 1, || false),
            None
        );
    }
}
