//! Shared plugin-owned runtime for `Lab::Training` and `Lab::Assembly`.
//!
//! Keeps `UnifiedOrchService` and `ClosedLoopService` strictly inside `dorobot-robotics-ui`
//! so `dorobot-flex`, `dorobot-studio-core`, and `dorobot-sim-protocol` stay untouched.

use crate::{
    closed_loop::{ClosedLoopIntent, ClosedLoopService, ClosedLoopState},
    unified_orchestration::{
        UnifiedOrchError, UnifiedOrchIntent, UnifiedOrchService, UnifiedOrchSnapshot,
    },
};
#[cfg(test)]
use dorobot_studio_core::local_cloud_demo_server::LocalCloudDemoServer;
use dorobot_studio_core::real_teleop::controller::RealCaptureController;
use std::cell::OnceCell;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{Receiver, Sender, TryRecvError},
    Arc, Mutex, OnceLock,
};
use std::time::Instant;

static NEXT_HOST_REARM_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_host_rearm_id() -> u64 {
    NEXT_HOST_REARM_ID.fetch_add(1, Ordering::Relaxed)
}

/// Per-request handle for tracking an asynchronous backend host E-STOP rearm attempt
/// without relying on a global sequence counter that can be overwritten by retries or
/// requests from other panels.
pub struct HostRearmTicket {
    request_id: u64,
    rx: Receiver<Result<UnifiedOrchSnapshot, UnifiedOrchError>>,
    cached: OnceCell<Result<(), String>>,
}

impl HostRearmTicket {
    pub fn try_result(&self) -> Option<Result<(), String>> {
        if let Some(done) = self.cached.get() {
            return Some(done.clone());
        }
        let outcome = match self.rx.try_recv() {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(format!("[{}] {e}", e.contract().1)),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(format!(
                "[E_ORCH_UNREACHABLE] Unified orchestration worker stopped (rearm #{})",
                self.request_id
            )),
        };
        let _ = self.cached.set(outcome.clone());
        Some(outcome)
    }
}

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
    pub rearm_reply_txs: Vec<Sender<Result<UnifiedOrchSnapshot, UnifiedOrchError>>>,
    pub closed_loop_intents: Vec<ClosedLoopIntent>,
    pub real_capture: RealCaptureController,
    pub local_cloud_demo: Option<LocalCloudDemoServer>,
    pub has_detached_remote_job: bool,
    pub detached_remote_job_node_id: Option<String>,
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

    fn rearm_state_snapshot(&self) -> (UnifiedOrchSnapshot, u64) {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unified_orch
                .rearm_state_snapshot(),
            #[cfg(test)]
            Self::Mock(m) => (m.lock().unwrap_or_else(|e| e.into_inner()).unified.clone(), 0),
        }
    }

    pub(crate) fn closed_loop_snapshot(&self) -> ClosedLoopState {
        match self {
            Self::Live(rt) => rt.lock().unwrap_or_else(|e| e.into_inner()).closed_loop.state().clone(),
            #[cfg(test)]
            Self::Mock(m) => m.lock().unwrap_or_else(|e| e.into_inner()).closed_loop.clone(),
        }
    }

    pub(crate) fn has_detached_remote_job(&self) -> bool {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .closed_loop
                .has_detached_remote_job(),
            #[cfg(test)]
            Self::Mock(m) => m.lock().unwrap_or_else(|e| e.into_inner()).has_detached_remote_job,
        }
    }

    pub(crate) fn has_detached_remote_job_for_node(&self, node_id: &str) -> bool {
        match self {
            Self::Live(rt) => rt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .closed_loop
                .has_detached_remote_job_for_node(node_id),
            #[cfg(test)]
            Self::Mock(m) => {
                let g = m.lock().unwrap_or_else(|e| e.into_inner());
                g.detached_remote_job_node_id.as_deref() == Some(node_id)
                    || (g.detached_remote_job_node_id.is_none() && g.has_detached_remote_job)
            }
        }
    }

    /// Unified host E-STOP rearm gate: requires the UI-observed `expected_epoch` so a concurrent
    /// E-STOP between UI render and click fails closed (ABA-safe). Never clears the global host
    /// latch while real-capture has a pending/unconfirmed stop or backend `stop_confirmed` is
    /// false. When orchestration has an active session, holds the host latch until
    /// `RearmWithHostEpoch` succeeds. When no orchestration backend is attached, verifies
    /// real-capture confirmation and clears the host latch via CAS on `expected_epoch`.
    /// Returns `Ok(None)` if cleared immediately (no active orch session), or
    /// `Ok(Some(HostRearmTicket))` if queued for backend acknowledgment.
    pub(crate) fn request_tracked_host_rearm(
        &self,
        expected_epoch: u64,
    ) -> Result<Option<HostRearmTicket>, String> {
        let host_latched = dorobot_studio_core::whole_body::is_host_estop_latched();
        if dorobot_studio_core::whole_body::host_estop_epoch() != expected_epoch {
            return Err("Host E-STOP epoch changed concurrently (E_ESTOP_LATCHED)".into());
        }
        if self.with_real_capture(|rc| rc.has_pending_or_unconfirmed_stop()) {
            return Err(
                "Cannot clear host E-STOP before stop is confirmed (E_STOP_UNCONFIRMED)".into(),
            );
        }
        let (orch, backend_estop_epoch) = self.rearm_state_snapshot();
        if !orch.stop_confirmed {
            return Err(
                "Cannot clear host E-STOP before backend confirms E-STOP (E_STOP_UNCONFIRMED)"
                    .into(),
            );
        }
        let orch_active = orch.sim_loopback_active
            || orch.dsim_connected
            || orch.arp_state != dorobot_studio_core::arp_backend::ArpState::Disconnected;
        let backend_estopped =
            orch.arp_state == dorobot_studio_core::arp_backend::ArpState::Estopped
                || orch.dsim_phase == "estopped";
        if orch_active {
            // Route every active-session rearm/verification through the worker so it
            // inspects live `robot_state_sub`, `estop_pending`, and `stop_confirmed`
            // strictly behind queued E-STOP intents rather than trusting a stale snapshot.
            let mode = if host_latched {
                crate::unified_orchestration::service::TrackedRearmMode::HostEpoch {
                    expected_epoch,
                    expected_backend_epoch: backend_estop_epoch,
                }
            } else if backend_estopped {
                crate::unified_orchestration::service::TrackedRearmMode::BackendOnlyIfEstopped {
                    expected_host_epoch: expected_epoch,
                    expected_backend_epoch: backend_estop_epoch,
                }
            } else {
                crate::unified_orchestration::service::TrackedRearmMode::VerifyAlreadyCleared {
                    expected_host_epoch: expected_epoch,
                    expected_backend_epoch: backend_estop_epoch,
                }
            };
            let rx = match self {
                Self::Live(rt) => {
                    let g = rt.lock().unwrap_or_else(|e| e.into_inner());
                    g.unified_orch.dispatch_tracked_rearm_with_reply(mode)?
                }
                #[cfg(test)]
                Self::Mock(m) => {
                    let intent = if host_latched {
                        UnifiedOrchIntent::RearmWithHostEpoch { expected_epoch }
                    } else {
                        UnifiedOrchIntent::RearmAndReset
                    };
                    let (tx, rx) = std::sync::mpsc::channel();
                    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                    g.orch_intents.push(intent);
                    g.rearm_reply_txs.push(tx);
                    rx
                }
            };
            return Ok(Some(HostRearmTicket {
                request_id: alloc_host_rearm_id(),
                rx,
                cached: OnceCell::new(),
            }));
        }
        if host_latched
            && !dorobot_studio_core::whole_body::clear_host_estop_if_epoch(expected_epoch)
        {
            return Err("Host E-STOP epoch changed concurrently (E_ESTOP_LATCHED)".into());
        }
        self.with_real_capture(|rc| rc.clear_estop_if_active());
        Ok(None)
    }

    pub(crate) fn request_authorized_host_rearm(&self, expected_epoch: u64) -> Result<bool, String> {
        self.request_tracked_host_rearm(expected_epoch)
            .map(|ticket| ticket.is_none())
    }

    pub(crate) fn host_rearm_outcome(&self) -> (u64, Option<String>) {
        let (snap, _) = self.rearm_state_snapshot();
        (snap.rearm_seq, snap.last_rearm_error)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn make_ticket(
        request_id: u64,
    ) -> (Sender<Result<UnifiedOrchSnapshot, UnifiedOrchError>>, HostRearmTicket) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            HostRearmTicket {
                request_id,
                rx,
                cached: OnceCell::new(),
            },
        )
    }

    #[test]
    fn red_green_pr159_ticket_try_result_caches_terminal_outcomes_across_polls() {
        // 1. Success remains Ok(()) after sender drops (never flips to E_ORCH_UNREACHABLE).
        let (tx_ok, ticket_ok) = make_ticket(7);
        assert_eq!(ticket_ok.try_result(), None);
        tx_ok.send(Ok(UnifiedOrchSnapshot::default())).unwrap();
        drop(tx_ok);
        assert_eq!(ticket_ok.try_result(), Some(Ok(())));
        assert_eq!(ticket_ok.try_result(), Some(Ok(())));
        assert_eq!(ticket_ok.try_result(), Some(Ok(())));

        // 2. Backend error variants preserve S3 contract error codes across repeated polls.
        let cases = [
            (
                UnifiedOrchError::InvalidConfig("bad".into()),
                "[E_INPUT_INVALID]",
            ),
            (UnifiedOrchError::EstopLatched, "[E_ESTOP_LATCHED]"),
            (
                UnifiedOrchError::StopUnconfirmed("pending stop".into()),
                "[E_STOP_UNCONFIRMED]",
            ),
            (UnifiedOrchError::NotConnected, "[E_NOT_CONNECTED]"),
            (UnifiedOrchError::Cancelled, "[E_CANCELLED]"),
            (
                UnifiedOrchError::Timeout("rearm timeout".into()),
                "[E_ORCH_TIMEOUT]",
            ),
            (
                UnifiedOrchError::TransportUnreachable("socket down".into()),
                "[E_ORCH_UNREACHABLE]",
            ),
            (
                UnifiedOrchError::Internal("boom".into()),
                "[E_INTERNAL]",
            ),
        ];
        for (idx, (err, expected_code)) in cases.into_iter().enumerate() {
            let (tx_err, ticket_err) = make_ticket(100 + idx as u64);
            tx_err.send(Err(err)).unwrap();
            drop(tx_err);
            let first = ticket_err.try_result();
            let second = ticket_err.try_result();
            assert_eq!(first, second, "repeated poll must preserve error for {expected_code}");
            assert!(
                matches!(first, Some(Err(ref msg)) if msg.starts_with(expected_code)),
                "expected code {expected_code}, got {first:?}"
            );
        }

        // 3. True sender drop before sending returns and caches E_ORCH_UNREACHABLE.
        let (tx_drop, ticket_drop) = make_ticket(42);
        drop(tx_drop);
        let first_drop = ticket_drop.try_result();
        let second_drop = ticket_drop.try_result();
        assert_eq!(first_drop, second_drop);
        assert!(
            matches!(
                first_drop,
                Some(Err(ref msg)) if msg.contains("[E_ORCH_UNREACHABLE]") && msg.contains("rearm #42")
            ),
            "unexpected disconnect error: {first_drop:?}"
        );
    }
}
