//! Latest preview frame and measured arrival rate for each camera thumbnail slot.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const THUMB_SLOTS: usize = 4;
pub const RATE_WINDOW: Duration = Duration::from_secs(2);
pub const RATE_DISPLAY_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Slot {
    camera: String,
    jpeg: Vec<u8>,
    arrivals: VecDeque<Instant>,
    dirty: bool,
    displayed_hz: f64,
    rate_updated_at: Option<Instant>,
}

impl Slot {
    fn prune(&mut self, now: Instant) {
        // `checked_sub` keeps an early `now` from panicking; then nothing is old enough to drop.
        let Some(cutoff) = now.checked_sub(RATE_WINDOW) else {
            return;
        };
        while self.arrivals.front().is_some_and(|at| *at <= cutoff) {
            self.arrivals.pop_front();
        }
    }
}

#[derive(Default)]
pub struct LiveThumbnails {
    slots: Vec<Slot>,
    cameras: Vec<String>,
    generation: u64,
}

impl LiveThumbnails {
    /// Keeps the first `THUMB_SLOTS` cameras. An unchanged list keeps the current frames.
    pub fn set_cameras(&mut self, cameras: &[String]) {
        let cameras = &cameras[..cameras.len().min(THUMB_SLOTS)];
        if self.cameras == cameras {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.cameras = cameras.to_vec();
        self.slots = cameras
            .iter()
            .map(|camera| Slot {
                camera: camera.clone(),
                ..Slot::default()
            })
            .collect();
    }

    pub fn cameras(&self) -> &[String] {
        &self.cameras
    }

    /// Monotonic counter incremented whenever `set_cameras` rebuilds the slot list.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns false for a camera that has no slot.
    pub fn push(&mut self, camera: &str, jpeg: &[u8], now: Instant) -> bool {
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.camera == camera) else {
            return false;
        };
        slot.prune(now);
        slot.arrivals.push_back(now);
        slot.jpeg.clear();
        slot.jpeg.extend_from_slice(jpeg);
        slot.dirty = true;
        true
    }

    /// Arrivals in `(now - RATE_WINDOW, now]` per second.
    pub fn rate_hz(&self, camera: &str, now: Instant) -> f64 {
        let Some(slot) = self.slots.iter().find(|slot| slot.camera == camera) else {
            return 0.0;
        };
        let count = slot
            .arrivals
            .iter()
            .filter(|at| {
                **at <= now
                    && now
                        .checked_sub(RATE_WINDOW)
                        .is_none_or(|cutoff| **at > cutoff)
            })
            .count();
        count as f64 / RATE_WINDOW.as_secs_f64()
    }

    /// Rate for UI display, throttled to `RATE_DISPLAY_INTERVAL` so sliding-window boundary
    /// ticks do not flicker on every frame, while still reacting immediately to start/stall
    /// on the next host periodic `sync()` tick (driven by `PLAYBACK_TIMER_FPS`).
    pub fn displayed_rate_hz(&mut self, camera: &str, now: Instant) -> f64 {
        let raw = self.rate_hz(camera, now);
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.camera == camera) else {
            return 0.0;
        };
        let state_changed =
            (raw == 0.0 && slot.displayed_hz != 0.0) || (raw > 0.0 && slot.displayed_hz == 0.0);
        let due = slot.rate_updated_at.is_none_or(|last| {
            now.checked_duration_since(last)
                .is_some_and(|elapsed| elapsed >= RATE_DISPLAY_INTERVAL)
        });
        if state_changed || due {
            slot.displayed_hz = raw;
            slot.rate_updated_at = Some(now);
        }
        slot.displayed_hz
    }

    /// The slot's camera and newest frame, once per new frame.
    pub fn take_dirty(&mut self, slot: usize) -> Option<(String, Vec<u8>)> {
        let slot = self.slots.get_mut(slot)?;
        if !slot.dirty {
            return None;
        }
        slot.dirty = false;
        Some((slot.camera.clone(), slot.jpeg.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xd9];

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn rates_follow_arrivals_over_two_seconds() {
        let t0 = Instant::now();
        let mut thumbs = LiveThumbnails::default();
        thumbs.set_cameras(&names(&["head_rgb", "left_wrist_rgb"]));
        for i in 0..40 {
            thumbs.push("head_rgb", JPEG, t0 + Duration::from_millis(100 * i));
        }
        for i in 0..8 {
            thumbs.push("left_wrist_rgb", JPEG, t0 + Duration::from_millis(500 * i));
        }
        let now = t0 + Duration::from_millis(3950);
        assert!((thumbs.rate_hz("head_rgb", now) - 10.0).abs() <= 0.5);
        assert!((thumbs.rate_hz("left_wrist_rgb", now) - 2.0).abs() <= 0.5);
    }

    #[test]
    fn unknown_camera_is_ignored_and_slots_are_capped() {
        let t0 = Instant::now();
        let mut thumbs = LiveThumbnails::default();
        thumbs.set_cameras(&names(&["a", "b", "c", "d", "e", "f"]));
        assert_eq!(thumbs.cameras(), names(&["a", "b", "c", "d"]).as_slice());
        assert!(!thumbs.push("nope", JPEG, t0));
        assert!(!thumbs.push("e", JPEG, t0));
        assert!(thumbs.push("d", JPEG, t0));
        assert_eq!(thumbs.rate_hz("nope", t0), 0.0);
    }

    #[test]
    fn take_dirty_returns_each_new_frame_once() {
        let t0 = Instant::now();
        let mut thumbs = LiveThumbnails::default();
        thumbs.set_cameras(&names(&["a", "b"]));
        assert_eq!(thumbs.take_dirty(0), None);
        thumbs.push("a", &[1], t0);
        thumbs.push("a", &[2], t0);
        assert_eq!(thumbs.take_dirty(0), Some(("a".into(), vec![2])));
        assert_eq!(thumbs.take_dirty(0), None);
        assert_eq!(thumbs.take_dirty(1), None);
        assert_eq!(thumbs.take_dirty(9), None);
    }

    #[test]
    fn same_camera_list_keeps_frames_and_a_new_list_clears_them() {
        let t0 = Instant::now();
        let mut thumbs = LiveThumbnails::default();
        assert_eq!(thumbs.generation(), 0);
        thumbs.set_cameras(&names(&["a"]));
        let gen1 = thumbs.generation();
        assert_eq!(gen1, 1);
        thumbs.push("a", JPEG, t0);
        thumbs.set_cameras(&names(&["a"]));
        assert_eq!(thumbs.generation(), gen1);
        assert!(thumbs.take_dirty(0).is_some());
        thumbs.push("a", JPEG, t0);
        thumbs.set_cameras(&names(&["b"]));
        assert_eq!(thumbs.generation(), gen1 + 1);
        assert_eq!(thumbs.take_dirty(0), None);
        assert_eq!(thumbs.rate_hz("a", t0), 0.0);
    }

    #[test]
    fn early_now_does_not_panic() {
        let t0 = Instant::now();
        let mut thumbs = LiveThumbnails::default();
        thumbs.set_cameras(&names(&["a"]));
        thumbs.push("a", JPEG, t0);
        let _ = thumbs.rate_hz("a", t0);
    }

    #[test]
    fn displayed_rate_throttles_jitter_and_reports_start_and_stall_immediately() {
        let t0 = Instant::now();
        let mut thumbs = LiveThumbnails::default();
        thumbs.set_cameras(&names(&["head_rgb"]));
        // Initially 0.0 before any frames arrive.
        assert_eq!(thumbs.displayed_rate_hz("head_rgb", t0), 0.0);

        // First frame transitions 0 -> >0 immediately even before RATE_DISPLAY_INTERVAL.
        let t1 = t0 + Duration::from_millis(100);
        thumbs.push("head_rgb", JPEG, t1);
        let first = thumbs.displayed_rate_hz("head_rgb", t1);
        assert!(first > 0.0);

        // Additional frames inside RATE_DISPLAY_INTERVAL do not flicker the displayed rate.
        let t2 = t1 + Duration::from_millis(100);
        thumbs.push("head_rgb", JPEG, t2);
        let t3 = t1 + Duration::from_millis(200);
        thumbs.push("head_rgb", JPEG, t3);
        assert_eq!(thumbs.displayed_rate_hz("head_rgb", t3), first);

        // Once RATE_DISPLAY_INTERVAL passes, the displayed rate refreshes.
        let t4 = t1 + RATE_DISPLAY_INTERVAL;
        let refreshed = thumbs.displayed_rate_hz("head_rgb", t4);
        assert!(refreshed > first);

        // When no frames arrive for RATE_WINDOW, displayed rate drops to 0.0 immediately
        // even if less than RATE_DISPLAY_INTERVAL elapsed since the last refresh.
        let t_near_end = t3 + RATE_WINDOW - Duration::from_millis(50);
        let before_stall = thumbs.displayed_rate_hz("head_rgb", t_near_end);
        assert!(before_stall > 0.0);
        let t_stalled = t3 + RATE_WINDOW + Duration::from_millis(1);
        assert_eq!(thumbs.displayed_rate_hz("head_rgb", t_stalled), 0.0);
    }
}
