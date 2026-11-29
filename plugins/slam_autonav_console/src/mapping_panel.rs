use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;
use std::sync::Arc;
use std::time::Instant;

use crate::cloud_panel::CloudPanel;
use crate::mapping_client::{MappingClient, MappingSnapshot, MappingStatus};
use crate::replay::Replay;
use crate::viewport::CloudScene;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    mod.widgets.SlamMappingPage = View{width: Fill height: Fill flow: Down spacing: 10.0
        View{width: Fill height: Fit flow: Down spacing: 3.0
            mapping_title := mod.widgets.DvizLabel{text: "Mapping"
                draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
            mapping_summary := mod.widgets.DvizLabel{text: "Waiting for mapping data"}
        }
        View{width: Fill height: Fill flow: Right spacing: 10.0
            mapping_viewport := mod.widgets.SlamCloudPanel{}
            mapping_inspector := mod.widgets.ux.Card{
                width: 230.0 height: Fill flow: Down spacing: 9.0 padding: 12.0
                source_title := mod.widgets.DvizLabel{text: "Mapping source"
                    draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
                endpoint_label := mod.widgets.DvizLabel{text: "Publisher endpoint"}
                mapping_endpoint := TextInput{width: Fill height: 32.0 empty_text: "tcp/<robot>:7461"}
                robot_label := mod.widgets.DvizLabel{text: "Robot ID"}
                mapping_robot := TextInput{width: Fill height: 32.0 text: "tracer"}
                live_connect := mod.widgets.ux.PrimaryButton{width: Fill text: "Connect live"}
                mapping_disconnect := mod.widgets.ux.ToolButton{width: Fill text: "Disconnect"}
                start_replay := mod.widgets.ux.ToolButton{width: Fill text: "Play demo replay"}
                source_details := mod.widgets.DvizLabel{width: Fill max_lines: 5 text: ""}
            }
        }
    }
}

pub(crate) struct MappingPanel {
    root: WidgetRef,
    cloud: CloudPanel,
    source: Source,
    displayed: Option<Arc<MappingSnapshot>>,
    themed: Option<f64>,
}

enum Source {
    Idle,
    Live(MappingClient),
    Replay { started: Instant, replay: Replay },
}

impl MappingPanel {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        let cloud = CloudPanel::new(root.widget(cx, ids!(mapping_viewport)));
        Self {
            root,
            cloud,
            source: Source::Idle,
            displayed: None,
            themed: None,
        }
    }

    pub(crate) fn suspend(&self, cx: &mut Cx) {
        self.cloud.suspend(cx);
    }

    pub(crate) fn is_replay(&self) -> bool {
        matches!(self.source, Source::Replay { .. })
    }

    pub(crate) fn leave_replay(&mut self, cx: &mut Cx) {
        if self.is_replay() {
            self.select(cx, Source::Idle);
        }
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        self.cloud.theme(cx, light);
        if self.themed != Some(light) {
            self.themed = Some(light);
            frame::apply_light(
                cx,
                &self.root,
                &[
                    (ids!(mapping_title), Themed::Text),
                    (ids!(mapping_summary), Themed::Text),
                    (ids!(source_title), Themed::Text),
                    (ids!(endpoint_label), Themed::Text),
                    (ids!(robot_label), Themed::Text),
                    (ids!(source_details), Themed::Text),
                    (ids!(mapping_inspector), Themed::Bg),
                    (ids!(live_connect), Themed::Both),
                    (ids!(mapping_disconnect), Themed::Both),
                    (ids!(start_replay), Themed::Both),
                ],
                light,
            );
        }

        match &mut self.source {
            Source::Idle => {}
            Source::Replay { started, replay } => {
                if let Some(frame) = replay.seek(started.elapsed()) {
                    let detail = if frame.finished {
                        "Demo replay complete"
                    } else {
                        "Demo replay"
                    };
                    update_label(
                        cx,
                        &self.root,
                        ids!(mapping_summary),
                        &format!(
                            "{detail} · {} map points · {} trajectory samples",
                            frame.map.len(),
                            frame.path.len(),
                        ),
                    );
                    self.cloud.show(
                        cx,
                        CloudScene {
                            map: frame.map,
                            scan: frame.scan,
                            trajectory: frame.path,
                            pose: Some(frame.pose),
                            ..CloudScene::default()
                        },
                    );
                }
            }
            Source::Live(client) => {
                let status = client.status();
                let status_text = match status {
                    MappingStatus::Connecting => "Connecting to the mapping publisher",
                    MappingStatus::Waiting => "Waiting for a mapping run",
                    MappingStatus::Live => "Mapping live",
                    MappingStatus::Recovering => "Recovering map snapshot",
                    MappingStatus::Stale => "Mapping stream is stale",
                    MappingStatus::Error => "Mapping connection failed",
                };
                if let Some(snapshot) = client.snapshot() {
                    let run: String = snapshot.identity.run_id.chars().take(12).collect();
                    update_label(
                        cx,
                        &self.root,
                        ids!(mapping_summary),
                        &format!(
                            "{status_text} · {} · {} / {} map points",
                            snapshot.identity.robot_id,
                            snapshot.map.len(),
                            snapshot.metadata.point_budget,
                        ),
                    );
                    update_label(cx, &self.root, ids!(source_details), &format!(
                        "{} · {}\nRun {run} · Revision {}\nScan {:.1} Hz · Odometry {:.1} Hz\nVoxel {:.2} m · Updated {:.1} s ago",
                        snapshot.metadata.profile, snapshot.identity.frame, snapshot.identity.revision, snapshot.metadata.cloud_hz,
                        snapshot.metadata.odom_hz, snapshot.metadata.voxel_size, snapshot.age().as_secs_f32(),
                    ));
                    let changed = self
                        .displayed
                        .as_ref()
                        .is_none_or(|previous| !Arc::ptr_eq(previous, &snapshot));
                    if changed {
                        self.cloud.show(
                            cx,
                            CloudScene {
                                map: snapshot.map.clone(),
                                scan: snapshot.scan.clone(),
                                trajectory: snapshot.path.clone(),
                                pose: snapshot.pose.as_ref().map(|pose| pose.position),
                                ..CloudScene::default()
                            },
                        );
                        self.displayed = Some(snapshot);
                    }
                } else {
                    update_label(cx, &self.root, ids!(mapping_summary), status_text);
                    update_label(
                        cx,
                        &self.root,
                        ids!(source_details),
                        &client.last_error().unwrap_or_default(),
                    );
                    if self.displayed.take().is_some() {
                        self.cloud.show(cx, CloudScene::default());
                    }
                }
            }
        }
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if self.root.button(cx, ids!(live_connect)).clicked(actions) {
            let endpoint = self.root.text_input(cx, ids!(mapping_endpoint)).text();
            let robot = self.root.text_input(cx, ids!(mapping_robot)).text();
            match MappingClient::connect(&endpoint, &robot) {
                Ok(client) => self.select(cx, Source::Live(client)),
                Err(error) => {
                    self.select(cx, Source::Idle);
                    update_label(cx, &self.root, ids!(source_details), &error);
                }
            }
            return true;
        }
        if self
            .root
            .button(cx, ids!(mapping_disconnect))
            .clicked(actions)
        {
            self.select(cx, Source::Idle);
            return true;
        }
        if self.root.button(cx, ids!(start_replay)).clicked(actions) {
            self.select(
                cx,
                Source::Replay {
                    started: Instant::now(),
                    replay: Replay::default(),
                },
            );
            return true;
        }
        self.cloud.handle_actions(cx, actions)
    }

    fn select(&mut self, cx: &mut Cx, source: Source) {
        self.source = source;
        self.displayed = None;
        self.cloud.show(cx, CloudScene::default());
        update_label(cx, &self.root, ids!(source_details), "");
        update_label(
            cx,
            &self.root,
            ids!(mapping_summary),
            "Waiting for mapping data",
        );
        self.sync(cx);
    }
}

pub(crate) fn update_label(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], message: &str) {
    let label = root.label(cx, path);
    if label.text() != message {
        label.set_text(cx, message);
    }
}
