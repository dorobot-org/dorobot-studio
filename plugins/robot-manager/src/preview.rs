//! Dedicated finite background load: the author ModelLoader path is intentionally unused.
use dorobot_studio_core::api::robotics::robot_assets::robot::Robot;
use dorobot_studio_core::api::robotics::{robot_assets, RobotAsset};
use dorobot_studio_plugin::SignalToUI;
use std::{
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver},
        Arc,
    },
    thread::JoinHandle,
};
#[derive(Default)]
pub struct PreviewLoader {
    generation: u64,
    pending: Option<(u64, PathBuf, Arc<RobotAsset>)>,
    active: Option<(Receiver<(u64, Result<Robot, String>)>, JoinHandle<()>)>,
}
impl PreviewLoader {
    pub fn request(&mut self, root: PathBuf, asset: Arc<RobotAsset>) {
        self.generation += 1;
        self.pending = Some((self.generation, root, asset));
        self.start_pending();
    }
    fn start_pending(&mut self) {
        if self.active.is_some() {
            return;
        }
        if let Some((generation, root, asset)) = self.pending.take() {
            let (tx, rx) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| robot_assets::load_preview(&root, &asset))
                    .unwrap_or_else(|_| {
                        Err("Preview parser stopped unexpectedly / 预览解析异常终止".into())
                    });
                let _ = tx.send((generation, result));
                SignalToUI::set_ui_signal();
            });
            self.active = Some((rx, thread));
        }
    }
    pub fn take_ready(&mut self) -> Option<Result<Robot, String>> {
        let result = self.active.as_ref()?.0.try_recv();
        match result {
            Ok((generation, result)) => {
                if let Some((_, thread)) = self.active.take() {
                    let _ = thread.join();
                }
                self.start_pending();
                if generation == self.generation {
                    Some(result)
                } else {
                    None
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.active = None;
                self.start_pending();
                Some(Err("Preview worker disconnected / 预览任务已断开".into()))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
    pub fn clear(&mut self) {
        self.generation += 1;
        self.pending = None;
    }
}
