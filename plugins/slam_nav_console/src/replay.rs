use std::sync::Arc;
use std::time::Duration;

const SCAN_PERIOD_MS: u128 = 200;
const SCAN_COUNT: usize = 42;

#[derive(Default)]
pub(crate) struct Replay {
    map: Vec<[f32; 3]>,
    path: Vec<[f32; 3]>,
}

pub(crate) struct ReplayFrame {
    pub map: Arc<[[f32; 3]]>,
    pub scan: Arc<[[f32; 3]]>,
    pub path: Arc<[[f32; 3]]>,
    pub pose: [f32; 3],
    pub finished: bool,
}

impl Replay {
    pub(crate) fn duration() -> Duration {
        Duration::from_millis(((SCAN_COUNT as u128 - 1) * SCAN_PERIOD_MS) as u64)
    }

    /// Advances a deterministic preview at the same cadence as the live cloud.
    pub(crate) fn seek(&mut self, elapsed: Duration) -> Option<ReplayFrame> {
        let target = (elapsed.as_millis() / SCAN_PERIOD_MS + 1).min(SCAN_COUNT as u128) as usize;
        if target <= self.path.len() {
            return None;
        }

        let mut scan = Vec::new();
        while self.path.len() < target {
            let x = self.path.len() as f32 * 0.6 - 12.0;
            scan = corridor_scan(x, self.path.len());
            self.map.extend_from_slice(&scan);
            self.path.push([x, 0.0, 0.08]);
        }
        Some(ReplayFrame {
            map: Arc::from(self.map.as_slice()),
            scan: scan.into(),
            path: Arc::from(self.path.as_slice()),
            pose: *self.path.last()?,
            finished: target == SCAN_COUNT,
        })
    }
}

fn corridor_scan(x: f32, index: usize) -> Vec<[f32; 3]> {
    let mut scan = Vec::with_capacity(260);
    for col in 0..5 {
        let x = x + col as f32 * 0.12;
        for row in 0..24 {
            let z = row as f32 * 0.13;
            scan.push([x, -4.2, z]);
            scan.push([x, 4.2, z]);
        }
        for row in 0..35 {
            let y = row as f32 * 0.24 - 4.08;
            if (row + col + index) % 3 == 0 {
                scan.push([x, y, 0.0]);
            }
        }
        if (index % 12) < 2 {
            for row in 0..17 {
                scan.push([x, 2.5, row as f32 * 0.13]);
                scan.push([x, -2.5, row as f32 * 0.13]);
            }
        }
    }
    scan
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn fixture_replay_grows_exploration_cloud_and_resets() {
        let mut replay = Replay::default();
        let first = replay.seek(Duration::ZERO).unwrap();
        let later = replay.seek(Duration::from_secs(4)).unwrap();
        assert!(!first.scan.is_empty());
        assert!(later.map.len() > first.map.len());
        assert_eq!(&later.map[..first.map.len()], &*first.map);
        assert!(later.path.len() > first.path.len());
        assert!(replay.seek(Duration::from_secs(4)).is_none());

        let restarted = Replay::default().seek(Duration::ZERO).unwrap();
        assert_eq!(restarted.map, first.map);
        assert_eq!(restarted.pose, first.pose);
    }
}
