//! The Max route is a separate task. Neither the simulation run button nor
//! a localization confirmation can submit a physical navigation request.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_AGE: Duration = Duration::from_millis(650);

struct Request {
    api: Api,
    field: bool,
    canceled: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct MaxUi {
    pub(crate) field: bool,
    pub(crate) mapping_active: bool,
    request: Option<Request>,
    stop: Task<()>,
    displayed_ticket: Option<String>,
    displayed_route: Option<u64>,
    executed: bool,
}

impl MaxUi {
    pub(super) fn begin(&mut self, api: &Api, field: bool) {
        self.request = Some(Request {
            api: api.clone(),
            field,
            canceled: Arc::default(),
        });
        self.executed = false;
        self.displayed_ticket = None;
    }

    pub(super) fn stopping(&self) -> bool {
        self.stop.busy()
            || self
                .request
                .as_ref()
                .is_some_and(|r| r.canceled.load(Ordering::Acquire))
    }

    pub(super) fn watching(&self) -> bool {
        self.field && !self.stopping() && self.request.as_ref().is_some_and(|r| r.field)
    }

    fn stop(&mut self, api: &Api) {
        if let Some(request) = &self.request {
            request.canceled.store(true, Ordering::Release);
        }
        // Stop bypasses the ordinary command queue, including a stalled prepare.
        let api = api.clone();
        self.stop.spawn(move || Command::MaxStop.send(&api));
    }

    pub(super) fn stop_on_leave(&mut self) {
        if let Some(request) = self.request.as_ref().filter(|r| r.field) {
            self.stop(&request.api.clone());
        }
    }
}

impl ServiceNavigation {
    fn max_status(&self) -> Option<&service::MaxNav> {
        self.service.status.as_ref()?.max_nav.as_ref()
    }

    pub(crate) fn cancel_max_on_estop(&mut self, cx: &mut Cx) {
        if let Some(request) = &self.max_ui.request {
            request.canceled.store(true, Ordering::Release);
        }
        self.max_ui.displayed_ticket = None;
        self.clear_confirmation(cx);
    }

    pub(super) fn max_active(&self) -> bool {
        self.local_session.is_some()
            && (self.max_ui.request.is_some() || self.max_status().is_some_and(|m| m.active))
    }

    pub(super) fn max_field_active(&self) -> bool {
        self.max_ui.request.as_ref().is_some_and(|r| r.field)
            || self
                .max_status()
                .is_some_and(|m| m.active && m.mode == "field")
    }

    pub(super) fn update_max_session(&mut self, now: Instant, changed: bool) {
        if let Some(result) = self.max_ui.stop.poll() {
            if let Err(error) = result {
                self.service.command_message = error;
            }
            self.service.status_poll = None;
        }
        // An old GET must not release a route while its request is still in flight.
        if changed
            && !self.service.command.busy()
            && self
                .service
                .fresh(now)
                .and_then(|s| s.max_nav.as_ref())
                .is_some_and(|m| !m.active)
        {
            self.max_ui.request = None;
            self.max_ui.displayed_ticket = None;
        }
    }

    fn max_fresh(&self, now: Instant) -> bool {
        self.service
            .status_received
            .is_some_and(|at| now.saturating_duration_since(at) <= MAX_AGE)
    }

    pub(super) fn max_route_ready(&self, now: Instant, source: &str) -> bool {
        let Some(status) = self.max_status() else {
            return false;
        };
        if !self.max_fresh(now)
            || self.max_active()
            || self.tool.is_some()
            || !self.can_start_localization(now, source)
        {
            return false;
        }
        let Some(grid) = self.effective_map().and_then(|m| m.grid.as_ref()) else {
            return false;
        };
        let goals = self.waypoints.goals();
        !goals.is_empty()
            && goals.len() <= MAX_WAYPOINTS
            && goals
                .iter()
                .all(|p| p.yaw.is_finite() && grid.contains(p.x, p.y))
            && (source == "replay"
                || (source == "live"
                    && self.max_ui.field
                    && !self.max_ui.mapping_active
                    && status.available
                    && status.can_prepare))
    }

    pub(super) fn max_ticket(&self, now: Instant) -> Option<&str> {
        if !self.max_ui.watching() || self.max_ui.executed || self.busy() || !self.max_fresh(now) {
            return None;
        }
        let status = self.service.scene(now, &self.rendered_map)?;
        let max = status.max_nav.as_ref()?;
        let loc = status.localization.as_ref()?;
        let map = self.effective_map()?;
        if !max.active
            || !max.available
            || max.mode != "field"
            || !max.can_start
            || status.sim_running
            || !loc.active
            || loc.source != "live"
            || map.source.as_deref() != Some("live")
            || map.algorithm.as_deref() != Some("FAST-LIO")
            || self.service.asset.map.as_ref() != Some(map)
            || self.service.asset.grid.is_none()
        {
            return None;
        }
        max.ticket.as_deref().filter(|t| !t.is_empty())
    }

    pub(super) fn refresh_max(&mut self, cx: &mut Cx, now: Instant, zh: bool) {
        let tr = |en, cn| if zh { cn } else { en };
        let active = self.max_active();
        let field = self.max_field_active();
        let live = self.max_route_ready(now, "live");
        let preview = self.max_route_ready(now, "replay");
        let ticket = self.max_ticket(now).map(str::to_owned);
        let route = live.then_some(self.waypoints.revision);
        let confirm = self.root.text_input(cx, ids!(max_live));
        let drive = self.root.text_input(cx, ids!(max_drive));
        if (route.is_none() || self.max_ui.displayed_route != route) && !confirm.text().is_empty() {
            confirm.set_text(cx, "");
        }
        if (ticket.is_none() || self.max_ui.displayed_ticket != ticket) && !drive.text().is_empty()
        {
            drive.set_text(cx, "");
        }
        let start = ticket.is_some();
        self.max_ui.displayed_route = route;
        self.max_ui.displayed_ticket = ticket;

        let status = self.service.status.as_ref();
        let info = self.max_status();
        let map = self
            .effective_map()
            .filter(|m| localizable(m.source.as_deref(), m.algorithm.as_deref()));
        let replay = map.is_some_and(|m| m.source.as_deref() == Some("replay"));
        let visible = active
            || (map.is_some()
                && info.is_some()
                && status.is_some_and(|s| !s.active() && !s.sim_running));
        let authorized = self.max_ui.field && info.is_some_and(|m| m.available);
        let prepare = visible && !active && !replay && authorized;
        let can_replay = visible && !active && replay;
        let heading = if (active && field) || (!active && !replay) {
            tr("Max field navigation", "Max 实车导航")
        } else {
            tr("Plan preview", "规划预演")
        };
        let count = self.waypoints.goals().len();
        let mut summary = if zh {
            format!("本次路线 · {count} 个航点")
        } else {
            format!("Route · {count} waypoints")
        };
        if let Some(m) = status
            .and_then(|s| s.mission.as_ref())
            .filter(|m| active && m.total > 0)
        {
            summary.push_str(&format!(
                " · {}/{}",
                m.index.saturating_add(1).min(m.total),
                m.total
            ));
        }
        let reason = info.map(|m| m.message.as_str()).unwrap_or("");
        let hint = if active {
            if self.max_ui.stopping() {
                tr("Stopping…", "正在停止任务…")
            } else if !self.max_fresh(now) {
                tr(
                    "No fresh status. Check the robot.",
                    "等待最新状态，请核实现场。",
                )
            } else if start {
                tr(
                    "Check surroundings and route. Type DRIVE to move.",
                    "核对现场及路线，输入 DRIVE 后确认。车辆将移动。",
                )
            } else if !reason.is_empty() {
                reason
            } else {
                tr("Waiting for feedback…", "正在等待反馈…")
            }
        } else if !replay && !authorized {
            tr("Field control not enabled.", "未启用实车控制。")
        } else if !replay && self.max_ui.mapping_active {
            tr(
                "Stop local mapping before preparing Max navigation.",
                "请先停止本地建图，再准备实车导航。",
            )
        } else if !reason.is_empty()
            && info.is_some_and(|m| !m.state.is_empty() && m.state != "idle")
        {
            reason
        } else if count == 0 || self.tool.is_some() {
            tr(
                "Add or load waypoints and finish picking.",
                "请先添加并结束选点，或载入路线。",
            )
        } else if replay {
            tr(
                "Recording to first goal only. No drive.",
                "使用录制定位规划到首点，不控制底盘。",
            )
        } else if live {
            tr(
                "At the robot confirm stopped and exclusive LiDAR. Type LIVE.",
                "车旁确认已停稳且雷达独占后输入 LIVE。",
            )
        } else if !reason.is_empty() {
            reason
        } else {
            tr("Not ready", "暂不能准备任务")
        };
        update_label(cx, &self.root, ids!(max_heading), heading);
        update_label(cx, &self.root, ids!(max_info), &summary);
        update_label(cx, &self.root, ids!(max_hint), hint);
        for (path, show) in [
            (ids!(max_panel) as &[LiveId], visible),
            (ids!(localization), !active),
            (ids!(ordinary_steps), !active),
            (ids!(max_live), live),
            (ids!(max_drive), start),
        ] {
            self.root.widget(cx, path).set_visible(cx, show);
        }
        for (path, show, enabled, label) in [
            (
                ids!(max_preview) as &[LiveId],
                can_replay,
                preview,
                tr("Preview plan", "规划预演"),
            ),
            (
                ids!(max_prepare),
                prepare,
                live && confirm.text() == "LIVE",
                tr("Prepare Max", "准备实车导航"),
            ),
            (
                ids!(max_execute),
                start,
                start && drive.text() == "DRIVE",
                tr("Confirm field route", "确认执行实车路线"),
            ),
            (
                ids!(max_stop),
                active,
                active,
                if field {
                    tr("Stop Max task", "停止实车任务")
                } else {
                    tr("Stop preview", "停止预演")
                },
            ),
        ] {
            self.root.widget(cx, path).set_visible(cx, show);
            self.root.button(cx, path).set_enabled(cx, show && enabled);
            set_text(&self.root, cx, path, label);
        }
    }

    pub(super) fn max_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        api: &Api,
        now: Instant,
    ) -> Option<bool> {
        let clicked = |id: &[LiveId]| self.root.button(cx, id).clicked(actions);
        if clicked(ids!(max_stop)) && self.max_active() {
            self.max_ui.stop(api);
            self.clear_confirmation(cx);
            return Some(true);
        }
        let session = self.local_session.clone()?;
        let command = if self.max_active() {
            if !clicked(ids!(max_execute))
                || self.root.text_input(cx, ids!(max_drive)).text() != "DRIVE"
            {
                return Some(false);
            }
            let ticket = self.max_ticket(now);
            if ticket.is_none() || ticket != self.max_ui.displayed_ticket.as_deref() {
                return Some(false);
            }
            let ticket = ticket.unwrap().to_owned();
            self.max_ui.executed = true;
            Command::MaxExecute { session, ticket }
        } else if clicked(ids!(max_preview)) && self.max_route_ready(now, "replay") {
            self.max_ui.begin(api, false);
            Command::MaxPreview {
                session,
                map: self.rendered_map.clone(),
                goals: self.waypoints.goals().to_vec(),
            }
        } else if clicked(ids!(max_prepare))
            && self.max_route_ready(now, "live")
            && self.max_ui.displayed_route == Some(self.waypoints.revision)
            && self.root.text_input(cx, ids!(max_live)).text() == "LIVE"
        {
            self.max_ui.begin(api, true);
            Command::MaxPrepare {
                session,
                map: self.rendered_map.clone(),
                goals: self.waypoints.goals().to_vec(),
            }
        } else {
            return None;
        };
        let cancellation = self.max_ui.request.as_ref()?.canceled.clone();
        let api = api.clone();
        if !self.service.command.spawn(move || {
            if cancellation.load(Ordering::Acquire) {
                return Ok(());
            }
            let result = command.send(&api);
            // A stop or tab switch can race the HTTP request.
            if cancellation.load(Ordering::Acquire) {
                Command::MaxStop.send(&api)?;
            }
            result
        }) {
            return Some(false);
        }
        self.clear_confirmation(cx);
        self.service.command_message = "Sending request…".to_owned();
        self.service.status_received = None;
        self.service.status_poll = None;
        self.service.status_task = Task::default();
        self.set_tool(cx, None);
        self.refresh_max(cx, now, self.offline_language == Some(Language::Chinese));
        Some(true)
    }
}
