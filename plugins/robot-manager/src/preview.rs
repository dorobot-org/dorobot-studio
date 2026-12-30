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
enum PreviewTarget {
    Asset(Arc<RobotAsset>),
    BuiltinProfile(String),
}
#[derive(Default)]
pub struct PreviewLoader {
    generation: u64,
    pending: Option<(u64, PathBuf, PreviewTarget)>,
    active: Option<(Receiver<(u64, Result<Robot, String>)>, JoinHandle<()>)>,
}
impl PreviewLoader {
    pub fn request(&mut self, root: PathBuf, asset: Arc<RobotAsset>) {
        self.generation += 1;
        self.pending = Some((self.generation, root, PreviewTarget::Asset(asset)));
        self.start_pending();
    }
    pub fn request_builtin_profile(&mut self, root: PathBuf, profile_id: String) {
        self.generation += 1;
        self.pending = Some((
            self.generation,
            root,
            PreviewTarget::BuiltinProfile(profile_id),
        ));
        self.start_pending();
    }
    fn start_pending(&mut self) {
        if self.active.is_some() {
            return;
        }
        if let Some((generation, root, target)) = self.pending.take() {
            let (tx, rx) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| match target {
                    PreviewTarget::Asset(asset) => robot_assets::load_preview(&root, &asset),
                    PreviewTarget::BuiltinProfile(profile_id) => {
                        robot_assets::load_robot_for_profile_or_asset(&root, &profile_id, None)
                            .map(|(robot, _)| robot)
                    }
                })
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
