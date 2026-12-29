//! Shared plugin-owned runtime for `Lab::Training` and `Lab::Assembly`.
//!
//! Keeps `UnifiedOrchService` and `ClosedLoopService` strictly inside `dorobot-robotics-ui`
//! so `dorobot-flex`, `dorobot-studio-core`, and `dorobot-sim-protocol` stay untouched.

use crate::{
    closed_loop::{ClosedLoopIntent, ClosedLoopService, ClosedLoopState},
    unified_orchestration::{UnifiedOrchIntent, UnifiedOrchService, UnifiedOrchSnapshot},
};
#[cfg(test)]
use dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer;
use dorobot_studio_core::real_teleop::controller::RealCaptureController;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

pub struct RoboticsPluginRuntime {
    pub unified_orch: UnifiedOrchService,
    pub closed_loop: ClosedLoopService,
    pub real_capture: RealCaptureController,
}

impl Default for RoboticsPluginRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl RoboticsPluginRuntime {
    pub fn new() -> Self {
        Self {
            unified_orch: UnifiedOrchService::default(),
            closed_loop: ClosedLoopService::default(),
            real_capture: RealCaptureController::default(),
        }
    }

    pub fn poll(&mut self) {
        self.unified_orch.poll();
        self.closed_loop.poll();
        self.real_capture.poll(Instant::now());
    }

    pub fn start_local_cloud_demo(&mut self) -> Result<(String, String), String> {
        dorobot_studio_core::cloud_bridge::start_local_demo_server()
    }

    pub fn stop_local_cloud_demo(&mut self) {
        dorobot_studio_core::cloud_bridge::stop_local_demo_server();
    }

    pub fn local_cloud_demo_info(&self) -> Option<(String, String)> {
        dorobot_studio_core::cloud_bridge::local_demo_info()
    }

    pub fn is_local_cloud_url(&self, url: &str) -> bool {
        dorobot_studio_core::cloud_bridge::is_local_demo_url(url)
    }

    pub fn shutdown(&mut self) {
        self.stop_local_cloud_demo();
        self.real_capture.shutdown();
        self.unified_orch.shutdown();
        self.closed_loop.shutdown();
    }
}

static SHARED_RUNTIME: OnceLock<Arc<Mutex<RoboticsPluginRuntime>>> = OnceLock::new();

pub fn shared() -> Arc<Mutex<RoboticsPluginRuntime>> {
    Arc::clone(SHARED_RUNTIME.get_or_init(|| Arc::new(Mutex::new(RoboticsPluginRuntime::new()))))
}

/// Idempotent shutdown called by plugin `on_shutdown()` and window close / `Event::Shutdown`.
/// Never lazily initializes the runtime if it was never started.
pub fn shutdown_shared() {
    if let Some(rt) = SHARED_RUNTIME.get() {
        let mut guard = rt.lock().unwrap_or_else(|e| e.into_inner());
        guard.shutdown();
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct MockPluginRuntime {
    pub unified: UnifiedOrchSnapshot,
    pub closed_loop: ClosedLoopState,
    pub orch_intents: Vec<UnifiedOrchIntent>,
    pub closed_loop_intents: Vec<ClosedLoopIntent>,
    pub real_capture: RealCaptureController,
    pub local_cloud_demo: Option<LocalCloudDemoServer>,
}

#[derive(Clone)]
pub(crate) enum PluginRuntimeHandle {
    Live(Arc<Mutex<RoboticsPluginRuntime>>),
    #[cfg(test)]
    Mock(Arc<Mutex<MockPluginRuntime>>),
}

impl PluginRuntimeHandle {
    pub(crate) fn shared_live() -> Self {
        Self::Live(shared())
    }

    #[cfg(test)]
    pub(crate) fn isolated_live() -> Self {
        Self::Live(Arc::new(Mutex::new(RoboticsPluginRuntime::new())))
    }

    #[cfg(test)]
    pub(crate) fn mock(state: Arc<Mutex<MockPluginRuntime>>) -> Self {
        Self::Mock(state)
    }

    pub(crate) fn poll(&self) {
        match self {
            Self::Live(rt) => {
                let mut g = rt.lock().unwrap_or_else(|e| e.into_inner());
                g.poll();
            }
            #[cfg(test)]
            Self::Mock(_) => {}
        }
    }

    pub(crate) fn shutdown(&self) {
        match self {
            Self::Live(rt) => {
                let mut g = rt.lock().unwrap_or_else(|e| e.into_inner());
                g.shutdown();
            }
            #[cfg(test)]
            Self::Mock(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                g.real_capture.shutdown();
                if let Some(mut srv) = g.local_cloud_demo.take() {
                    srv.stop();
                }
            }
        }
    }

    pub(crate) fn with_real_capture<R>(
        &self,
        f: impl FnOnce(&mut RealCaptureController) -> R,
    ) -> R {
        match self {
            Self::Live(rt) => {
                let mut g = rt.lock().unwrap_or_else(|e| e.into_inner());
                f(&mut g.real_capture)
            }
            #[cfg(test)]
            Self::Mock(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                f(&mut g.real_capture)
            }
        }
    }

    pub(crate) fn start_local_cloud_demo(&self) -> Result<(String, String), String> {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .start_local_cloud_demo(),
            #[cfg(test)]
            Self::Mock(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(srv) = g.local_cloud_demo.as_ref() {
                    return Ok((srv.base_url().to_string(), srv.token().to_string()));
                }
                let srv = LocalCloudDemoServer::start()?;
                let info = (srv.base_url().to_string(), srv.token().to_string());
                g.local_cloud_demo = Some(srv);
                Ok(info)
            }
        }
    }

    pub(crate) fn stop_local_cloud_demo(&self) {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop_local_cloud_demo(),
            #[cfg(test)]
            Self::Mock(m) => {
                let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(mut srv) = g.local_cloud_demo.take() {
                    srv.stop();
                }
            }
        }
    }

    pub(crate) fn local_cloud_demo_info(&self) -> Option<(String, String)> {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .local_cloud_demo_info(),
            #[cfg(test)]
            Self::Mock(m) => m
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .local_cloud_demo
                .as_ref()
                .map(|srv| (srv.base_url().to_string(), srv.token().to_string())),
        }
    }

    pub(crate) fn is_local_cloud_url(&self, url: &str) -> bool {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_local_cloud_url(url),
            #[cfg(test)]
            Self::Mock(m) => m
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .local_cloud_demo
                .as_ref()
                .is_some_and(|srv| srv.matches_url(url)),
        }
    }

    pub(crate) fn orch_snapshot(&self) -> UnifiedOrchSnapshot {
        match self {
            Self::Live(rt) => rt.lock().unwrap_or_else(|e| e.into_inner()).unified_orch.state().clone(),
            #[cfg(test)]
            Self::Mock(m) => m.lock().unwrap_or_else(|e| e.into_inner()).unified.clone(),
        }
    }

    pub(crate) fn closed_loop_snapshot(&self) -> ClosedLoopState {
        match self {
            Self::Live(rt) => rt.lock().unwrap_or_else(|e| e.into_inner()).closed_loop.state().clone(),
            #[cfg(test)]
            Self::Mock(m) => m.lock().unwrap_or_else(|e| e.into_inner()).closed_loop.clone(),
        }
    }

    pub(crate) fn dispatch_orch(&self, intent: UnifiedOrchIntent) {
        match self {
            Self::Live(rt) => {
                let mut g = rt.lock().unwrap_or_else(|e| e.into_inner());
                g.unified_orch.dispatch(intent);
            }
            #[cfg(test)]
            Self::Mock(m) => {
                m.lock().unwrap_or_else(|e| e.into_inner()).orch_intents.push(intent);
            }
        }
    }

    pub(crate) fn dispatch_closed_loop(&self, intent: ClosedLoopIntent) {
        match self {
            Self::Live(rt) => {
                let mut g = rt.lock().unwrap_or_else(|e| e.into_inner());
                g.closed_loop.dispatch(intent);
            }
            #[cfg(test)]
            Self::Mock(m) => {
                m.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .closed_loop_intents
                    .push(intent);
            }
        }
    }
}
