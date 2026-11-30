use std::time::{Duration, Instant};

use dorobot_studio_core::ui::frame::{self, Themed};
use dorobot_studio_plugin::*;

use crate::{
    cloud_panel::CloudPanel,
    mapping_panel::update_label,
    replay::Replay,
    viewport::{CameraMode, CloudScene},
};

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    let Section = View{width: Fill height: Fit flow: Down spacing: 6.0}
    let Heading = mod.widgets.DvizLabel{padding: 0.0
        draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{font_size: 12.0}}}
    let Caption = mod.widgets.DvizLabel{width: Fill padding: 0.0 max_lines: 3
        draw_text +: {wrap: Words text_style: mod.widgets.ux.TEXT_BODY{font_size: 11.0}
            get_color: fn() {return mix(#xAAB5C6, #x506178, self.light)}}}
    let Disabled = mod.widgets.ux.ToolButton{width: Fill enabled: false
        draw_text +: {get_color: fn() {return mix(#x9EA8B6, #x6D7B8B, self.light)}}}
    let Rate = mod.widgets.ux.SegmentButton{width: Fill height: 26.0 min_height: 26.0
        padding: Inset{left: 3.0 right: 3.0 top: 0.0 bottom: 0.0}}

    mod.widgets.SlamPlaybackPage = View{width: Fill height: Fill flow: Right spacing: 12.0
        View{width: Fill height: Fill flow: Down spacing: 8.0
            playback_cloud := mod.widgets.SlamCloudPanel{
                cloud +: {reference_style: true}
            }
            playback_metrics := mod.widgets.ux.Card{
                width: Fill height: Fit flow: Right spacing: 15.0 padding: 10.0
                playback_points := Caption{width: Fit text: "Map points —"}
                playback_poses := Caption{width: Fit text: "Trajectory samples —"}
            }
        }
        playback_controls := mod.widgets.ux.Card{width: 262.0 height: Fill padding: 12.0
            ScrollYView{width: Fill height: Fill flow: Down spacing: 16.0
                Section{
                    source_heading := Heading{text: "Source"}
                    source_name := mod.widgets.DvizLabel{width: Fill padding: 0.0 text: "Bundled corridor preview"}
                    source_note := Caption{text: "Synthetic LiDAR frames · local preview"}
                    import_bag := Disabled{text: "Import ROS bag"}
                }
                Section{
                    setup_heading := Heading{text: "SLAM setup"}
                    setup_note := Caption{text: "Bag import and SLAM configuration require the playback backend."}
                    slam_config := Disabled{text: "Configure SLAM"}
                }
                Section{
                    transport_heading := Heading{text: "Playback"}
                    play_status := Caption{text: "Ready"}
                    scrub := Slider{width: Fill height: 34.0 min: 0.0 max: 1.0 default: 0.0
                        precision: 0.0 display_scale: 100.0 unit: "%" text: "Timeline"
                        draw_bg +: {
                            color: #xACBBD0 color_hover: #xACBBD0
                            color_focus: #xACBBD0 color_drag: #xACBBD0
                            val_color: #x2379D5 val_color_hover: #x2379D5
                            val_color_focus: #x2379D5 val_color_drag: #x2379D5
                        }
                        draw_text +: {light: instance(0.0)
                            get_color: fn() {return mix(#xD9E2EE, #x26384E, self.light)}}
                        text_input +: {draw_text +: {color: #x65788F color_hover: #x65788F}}
                    }
                    play_time := Caption{text: "0.0 s"}
                    View{width: Fill height: Fit flow: Right spacing: 5.0
                        play_toggle := mod.widgets.ux.PrimaryButton{width: Fill text: "Play"}
                        playback_restart := mod.widgets.ux.ToolButton{width: Fill text: "Restart"}
                    }
                    speed_label := Caption{text: "Speed"}
                    View{width: Fill height: Fit flow: Right spacing: 4.0
                        speed_half := Rate{text: "0.5×"}
                        speed_normal := Rate{text: "1×"}
                        speed_double := Rate{text: "2×"}
                        speed_quad := Rate{text: "4×"}
                    }
                }
                Section{
                    output_heading := Heading{text: "Map output"}
                    save_note := Caption{text: "Map saving requires a SLAM run."}
                    save_map := Disabled{text: "Save map"}
                }
            }
        }
    }
}

const SPEEDS: [(&[LiveId], f64); 4] = [
    (ids!(speed_half), 0.5),
    (ids!(speed_normal), 1.0),
    (ids!(speed_double), 2.0),
    (ids!(speed_quad), 4.0),
];

pub(crate) struct PlaybackPage {
    root: WidgetRef,
    cloud: CloudPanel,
    replay: Replay,
    clock: PlaybackClock,
    rendered_position: Option<Duration>,
    themed: Option<(f64, f64)>,
}

impl PlaybackPage {
    pub(crate) fn new(cx: &Cx, root: WidgetRef) -> Self {
        Self {
            cloud: CloudPanel::new(root.widget(cx, ids!(playback_cloud))),
            root,
            replay: Replay::default(),
            clock: PlaybackClock::default(),
            rendered_position: None,
            themed: None,
        }
    }

    pub(crate) fn sync(&mut self, cx: &mut Cx) {
        if self.themed.is_none() {
            let viewport = self.root.widget(cx, ids!(playback_cloud));
            update_label(cx, &viewport, ids!(title), "Playback point cloud");
            self.cloud.set_camera_mode(cx, CameraMode::Follow);
        }
        self.clock.advance(Instant::now());
        self.theme(cx);
        self.render(cx);
    }

    pub(crate) fn suspend(&mut self, cx: &mut Cx) {
        self.clock.pause(Instant::now());
        self.cloud.suspend(cx);
    }

    pub(crate) fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        let now = Instant::now();
        let timeline = self.root.slider(cx, ids!(scrub));
        let changed = if self.root.button(cx, ids!(play_toggle)).clicked(actions) {
            self.clock.toggle(now);
            true
        } else if self
            .root
            .button(cx, ids!(playback_restart))
            .clicked(actions)
        {
            self.clock.seek(Duration::ZERO, now);
            true
        } else if let Some(fraction) = timeline
            .slided(actions)
            .or_else(|| timeline.end_slide(actions))
        {
            if fraction.is_finite() {
                self.clock.pause(now);
                self.clock
                    .seek(Replay::duration().mul_f64(fraction.clamp(0.0, 1.0)), now);
            }
            true
        } else if timeline.start_slide(actions) {
            self.clock.pause(now);
            true
        } else if let Some((_, rate)) = SPEEDS
            .iter()
            .find(|(path, _)| self.root.button(cx, path).clicked(actions))
        {
            self.clock.set_rate(*rate, now);
            true
        } else {
            false
        };
        self.cloud.handle_actions(cx, actions) || changed
    }

    fn render(&mut self, cx: &mut Cx) {
        let position = self.clock.position;
        let duration = Replay::duration();
        if self
            .rendered_position
            .is_some_and(|previous| position < previous)
        {
            self.replay = Replay::default();
        }
        if let Some(frame) = self.replay.seek(position) {
            self.rendered_position = Some(position);
            update_label(
                cx,
                &self.root,
                ids!(playback_points),
                &format!("Map points · {}", frame.map.len()),
            );
            update_label(
                cx,
                &self.root,
                ids!(playback_poses),
                &format!("Trajectory samples · {}", frame.path.len()),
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

        let (status, action) = if self.clock.last_tick.is_some() {
            ("Playing", "Pause")
        } else if position == duration {
            ("Complete", "Play again")
        } else if position.is_zero() {
            ("Ready", "Play")
        } else {
            ("Paused", "Resume")
        };
        update_label(cx, &self.root, ids!(play_status), status);
        update_label(
            cx,
            &self.root,
            ids!(play_time),
            &format!(
                "{:.1} s / {:.1} s",
                position.as_secs_f64(),
                duration.as_secs_f64()
            ),
        );
        let toggle = self.root.button(cx, ids!(play_toggle));
        if toggle.text() != action {
            toggle.set_text(cx, action);
        }
        self.root
            .slider(cx, ids!(scrub))
            .set_value(cx, position.as_secs_f64() / duration.as_secs_f64());
    }

    fn theme(&mut self, cx: &mut Cx) {
        use Themed::{Bg, Both, Text};
        let light = frame::light_mode();
        self.cloud.theme(cx, light);
        if self.themed == Some((light, self.clock.rate)) {
            return;
        }
        self.themed = Some((light, self.clock.rate));
        frame::apply_light(
            cx,
            &self.root,
            &[
                (ids!(playback_metrics), Bg),
                (ids!(playback_controls), Bg),
                (ids!(playback_points), Text),
                (ids!(playback_poses), Text),
                (ids!(source_heading), Text),
                (ids!(source_name), Text),
                (ids!(source_note), Text),
                (ids!(import_bag), Both),
                (ids!(setup_heading), Text),
                (ids!(setup_note), Text),
                (ids!(slam_config), Both),
                (ids!(transport_heading), Text),
                (ids!(play_status), Text),
                (ids!(scrub), Text),
                (ids!(play_time), Text),
                (ids!(play_toggle), Both),
                (ids!(playback_restart), Both),
                (ids!(speed_label), Text),
                (ids!(output_heading), Text),
                (ids!(save_note), Text),
                (ids!(save_map), Both),
            ],
            light,
        );
        for (path, rate) in SPEEDS {
            frame::sync_nav_button(
                cx,
                &self.root.widget(cx, path),
                self.clock.rate == rate,
                light,
            );
        }
    }
}

struct PlaybackClock {
    position: Duration,
    last_tick: Option<Instant>,
    rate: f64,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self {
            position: Duration::ZERO,
            last_tick: None,
            rate: 1.0,
        }
    }
}

impl PlaybackClock {
    fn advance(&mut self, now: Instant) {
        if let Some(last) = self.last_tick {
            self.seek(
                self.position + now.duration_since(last).mul_f64(self.rate),
                now,
            );
        }
    }

    fn seek(&mut self, position: Duration, now: Instant) {
        self.position = position.min(Replay::duration());
        if self.position == Replay::duration() {
            self.last_tick = None;
        } else if self.last_tick.is_some() {
            self.last_tick = Some(now);
        }
    }

    fn pause(&mut self, now: Instant) {
        self.advance(now);
        self.last_tick = None;
    }

    fn set_rate(&mut self, rate: f64, now: Instant) {
        self.advance(now);
        self.rate = rate;
    }

    fn toggle(&mut self, now: Instant) {
        if self.last_tick.is_some() {
            self.pause(now);
        } else {
            if self.position == Replay::duration() {
                self.position = Duration::ZERO;
            }
            self.last_tick = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_clock_preserves_elapsed_time_when_rate_changes_or_pauses() {
        let start = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.toggle(start);
        clock.set_rate(2.0, start + Duration::from_secs(1));
        clock.pause(start + Duration::from_secs(2));
        clock.advance(start + Duration::from_secs(6));
        assert_eq!(clock.position, Duration::from_secs(3));
        clock.toggle(start + Duration::from_secs(6));
        clock.advance(start + Duration::from_secs(7));
        assert_eq!(clock.position, Duration::from_secs(5));
    }

    #[test]
    fn playback_clock_stops_at_the_tail_and_restarts_from_the_first_frame() {
        let start = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.toggle(start);
        let end = start + Replay::duration() + Duration::from_secs(1);
        clock.advance(end);
        assert_eq!(clock.position, Replay::duration());
        assert!(clock.last_tick.is_none());
        clock.toggle(end);
        assert!(clock.position.is_zero());
        clock.advance(end + Duration::from_secs(1));
        assert_eq!(clock.position, Duration::from_secs(1));
    }
}
