//! Disposable view IO. One replaceable request/result prevents a hidden view backlog.
use makepad_widgets::SignalToUI;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameKey {
    pub scene_generation: u64,
    pub job_generation: u64,
    pub frame: u64,
    pub simulated_time: u64,
}
struct Request {
    key: FrameKey,
    paths: BTreeMap<String, PathBuf>,
    caption: String,
}
pub(crate) struct CameraImage {
    pub name: String,
    pub cache_key: PathBuf,
    pub bytes: Arc<Vec<u8>>,
}
pub(crate) struct CameraResult {
    pub key: FrameKey,
    pub caption: String,
    pub images: Vec<CameraImage>,
    pub errors: Vec<String>,
}
#[derive(Default)]
struct Mailbox {
    closed: bool,
    request: Option<Request>,
    result: Option<CameraResult>,
}
pub(crate) struct CameraFrames {
    shared: Arc<(Mutex<Mailbox>, Condvar)>,
}
impl CameraFrames {
    pub fn new() -> Self {
        let shared = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let worker = shared.clone();
        std::thread::spawn(move || loop {
            let request = {
                let (lock, wake) = &*worker;
                let mut state = lock.lock().unwrap();
                while !state.closed && state.request.is_none() {
                    state = wake.wait(state).unwrap();
                }
                if state.closed {
                    break;
                }
                state.request.take().unwrap()
            };
            let mut result = CameraResult {
                key: request.key.clone(),
                caption: request.caption,
                images: Vec::new(),
                errors: Vec::new(),
            };
            for (name, path) in request.paths {
                if !matches!(
                    name.as_str(),
                    "head"
                        | "head_camera"
                        | "left_wrist"
                        | "wrist_left"
                        | "right_wrist"
                        | "wrist_right"
                ) {
                    continue;
                }
                let bytes = std::fs::metadata(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|metadata| {
                        if metadata.len() > 32 * 1024 * 1024 {
                            Err("Image exceeds 32 MiB".into())
                        } else {
                            std::fs::read(&path).map_err(|e| e.to_string())
                        }
                    });
                match bytes {
                    Ok(bytes) => {
                        let cache_key = path.with_file_name(format!(
                            "robotics-camera-{}-{}-{}-{}-{name}.png",
                            request.key.scene_generation,
                            request.key.job_generation,
                            request.key.frame,
                            request.key.simulated_time
                        ));
                        result.images.push(CameraImage {
                            name,
                            cache_key,
                            bytes: Arc::new(bytes),
                        });
                    }
                    Err(error) => result.errors.push(format!("{name}: {error}")),
                }
            }
            let mut state = worker.0.lock().unwrap();
            if state.closed {
                break;
            }
            state.result = Some(result);
            drop(state);
            SignalToUI::set_ui_signal();
        });
        Self { shared }
    }
    pub fn request(&self, key: FrameKey, paths: BTreeMap<String, PathBuf>, caption: String) {
        let mut state = self.shared.0.lock().unwrap();
        state.request = Some(Request { key, paths, caption });
        self.shared.1.notify_one();
    }
    pub fn take(&self) -> Option<CameraResult> {
        self.shared.0.lock().unwrap().result.take()
    }
}
impl Drop for CameraFrames {
    fn drop(&mut self) {
        let mut state = self.shared.0.lock().unwrap();
        state.closed = true;
        state.request = None;
        state.result = None;
        self.shared.1.notify_one();
    }
}
