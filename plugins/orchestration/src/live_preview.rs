//! Latest preview frame and measured arrival rate for each camera thumbnail slot.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const THUMB_SLOTS: usize = 4;
pub const RATE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Slot {
    camera: String,
    jpeg: Vec<u8>,
    arrivals: VecDeque<Instant>,
    dirty: bool,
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
}

impl LiveThumbnails {
    /// Keeps the first `THUMB_SLOTS` cameras. An unchanged list keeps the current frames.
    pub fn set_cameras(&mut self, cameras: &[String]) {
        let cameras = &cameras[..cameras.len().min(THUMB_SLOTS)];
        if self.cameras == cameras {
            return;
        }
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
        thumbs.set_cameras(&names(&["a"]));
        thumbs.push("a", JPEG, t0);
        thumbs.set_cameras(&names(&["a"]));
        assert!(thumbs.take_dirty(0).is_some());
        thumbs.push("a", JPEG, t0);
        thumbs.set_cameras(&names(&["b"]));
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
}
