use dorobot_studio_core::ui::frame::Themed;
use dorobot_studio_plugin::*;

pub(super) const THEMED: &[(&[LiveId], Themed)] = &[
    (ids!(occupancy_card), Themed::Bg),
    (ids!(map_tools), Themed::Bg),
    (ids!(map_title), Themed::Text),
    (ids!(local_cost), Themed::Text),
    (ids!(navigation_steps), Themed::Bg),
    (ids!(map_heading), Themed::Text),
    (ids!(map_source), Themed::Both),
    (ids!(map_import), Themed::Both),
    (ids!(extent_label), Themed::Text),
    (ids!(map_extent), Themed::Text),
    (ids!(resolution_label), Themed::Text),
    (ids!(map_resolution), Themed::Text),
    (ids!(source_label), Themed::Text),
    (ids!(map_robot), Themed::Text),
    (ids!(points_label), Themed::Text),
    (ids!(map_points), Themed::Text),
    (ids!(simulation_heading), Themed::Text),
    (ids!(simulation_state), Themed::Text),
    (ids!(world_label), Themed::Text),
    (ids!(world_value), Themed::Text),
    (ids!(started_label), Themed::Text),
    (ids!(started_value), Themed::Text),
    (ids!(start_simulation), Themed::Both),
    (ids!(navigation_heading), Themed::Text),
    (ids!(navigation_state), Themed::Text),
    (ids!(variant_label), Themed::Text),
    (ids!(variant_value), Themed::Text),
    (ids!(start_navigation), Themed::Both),
    (ids!(goal_heading), Themed::Text),
    (ids!(cancel_goal), Themed::Both),
    (ids!(cancel_status), Themed::Text),
    (ids!(speed_group), Themed::Bg),
    (ids!(speed_label), Themed::Text),
    (ids!(speed_value), Themed::Text),
    (ids!(footer), Themed::Bg),
    (ids!(backend_status), Themed::Text),
    (ids!(connection_settings), Themed::Both),
];

pub(super) fn create(vm: &mut ScriptVm) -> ScriptValue {
    script_eval!(vm, {
        use mod.prelude.widgets.*
        use mod.widgets.*

        let Card = mod.widgets.ux.Card{draw_bg +: {border_radius: 13.0}}
        let Bar = mod.widgets.ux.Card{draw_bg +: {border_radius: 9.0}}
        let Step = View{width: Fill height: Fit flow: Down spacing: 8.0}
        let Row = View{width: Fill height: Fit flow: Right spacing: 8.0 align: Align{y: 0.5}}
        let Space = View{width: Fill height: 1.0}
        let Caption = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{font_size: 10.0}}}
        let Title = mod.widgets.DvizLabel{padding: 0.0 draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
        let Subtle = Caption{draw_text +: {
            get_color: fn() {return mix(#xA9B5C6, #x66758D, self.light)}
        }}
        let Detail = Subtle{draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{}}}
        let Value = Caption{draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{}}}
        let Layer = mod.widgets.DvizCheckBox{padding: 0.0 spacing: 4.0
            draw_text +: {text_style: mod.widgets.ux.TEXT_BODY{font_size: 10.0}}}
        let LegendRow = View{width: Fill height: Fit flow: Right spacing: 5.0 align: Align{y: 0.5}}
        let Swatch = mod.widgets.SolidView{width: 9.0 height: 3.0}
        let Rule = mod.widgets.SolidView{width: Fill height: 1.0 draw_bg +: {color: #xC9D2DF60}}
        let StepButton = mod.widgets.ux.SegmentButton{width: Fill}
        let Disabled = StepButton{enabled: false
            draw_text +: {get_color: fn() {return mix(#x98A5B7, #x738094, self.light)}}}
        let Emergency = mod.widgets.nx.HotBtn{
            grab_key_focus: false height: 33.0
            draw_bg +: {pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 8.0)
                let stripe = step(0.5, fract((self.pos.x * self.rect_size.x + self.pos.y * self.rect_size.y) / 20.0))
                let red = mix(mod.widgets.nx.ESTOP_BG_L, mod.widgets.nx.ESTOP_BG_D, stripe)
                sdf.fill_keep(mix(red, #xA51D2A, self.down * 0.6))
                sdf.stroke(#xFF8790, 1.0)
                return sdf.result
            }}
            draw_text +: {get_color: fn() {return mod.widgets.nx.ESTOP_FG}}
        }

        View{width: Fill height: Fill flow: Down spacing: 9.0
            heading := mod.widgets.DvizLabel{text: "Navigation"
                draw_text +: {text_style: mod.widgets.ux.TEXT_TITLE{}}}
            navigation_columns := View{width: Fill height: Fill flow: Right spacing: 9.0
                occupancy_card := Card{width: Fill height: Fill flow: Down padding: 9.0 spacing: 5.0
                    map_tools := Bar{width: Fill height: 32.0 flow: Right padding: 5.0 spacing: 6.0 align: Align{y: 0.5}
                        map_title := Title{text: "2D occupancy grid"}
                        layer_costmap := Layer{text: "Global cost" active: false}
                        local_cost := Subtle{text: "□ Local cost"}
                        Space{}
                        fit := StepButton{width: Fit height: 25.0 min_height: 25.0 text: "Fit"}
                    }
                    map := mod.widgets.DvizMap2D{reference_style: true}
                    legend := Bar{width: Fill height: Fit flow: Down padding: 5.0 spacing: 2.0
                        LegendRow{
                            swatch_footprint := Swatch{draw_bg +: {color: #x0891B2}}
                            layer_footprint := Layer{text: "Robot" active: true}
                            swatch_scan := Swatch{draw_bg +: {color: #xEC284E}}
                            layer_scan := Layer{text: "Laser" active: true}
                            swatch_plan := Swatch{draw_bg +: {color: #x2563EB}}
                            layer_plan := Layer{text: "Global path" active: true}
                            swatch_goal := Swatch{draw_bg +: {color: #x109C57}}
                            layer_goal := Layer{text: "Goal" active: true}
                        }
                        LegendRow{
                            swatch_trail := Swatch{draw_bg +: {color: #xED782B}}
                            layer_trail := Layer{text: "Trail" active: true}
                            swatch_costmap := Swatch{draw_bg +: {color: #xD63F61}}
                            legend_label := Subtle{text: "Cost (light to dark)"}
                        }
                    }
                }
                viewport_mount := View{width: Fill height: Fill}
                navigation_steps := Card{width: 276.0 height: Fill padding: Inset{left: 14.0 right: 6.0 top: 14.0 bottom: 14.0}
                    ScrollYView{width: Fill height: Fill flow: Down spacing: 12.0 padding: Inset{right: 8.0}
                        map_step := Step{
                            map_heading := Title{text: "① Choose a map"}
                            map_source := Disabled{text: "Waiting for map"}
                            map_import := Disabled{text: "Import your own map"}
                            Row{extent_label := Detail{text: "Extent"} Space{} map_extent := Value{text: "—"}}
                            Row{resolution_label := Detail{text: "Resolution"} Space{} map_resolution := Value{text: "—"}}
                            Row{source_label := Detail{text: "Source"} Space{} map_robot := Value{text: "—"}}
                            Row{points_label := Detail{text: "3D points"} Space{} map_points := Value{text: "—"}}
                        }
                        Rule{}
                        simulation_step := Step{
                            Row{simulation_heading := Title{text: "② Simulation"} Space{} simulation_state := Detail{text: "Unavailable"}}
                            Row{world_label := Detail{text: "World"} Space{} world_value := Value{text: "—"}}
                            Row{started_label := Detail{text: "Started on"} Space{} started_value := Value{text: "—"}}
                            start_simulation := Disabled{text: "Start simulation"}
                        }
                        Rule{}
                        navigation_step := Step{
                            Row{navigation_heading := Title{text: "③ Start navigation"} Space{} navigation_state := Detail{text: "Idle"}}
                            Row{variant_label := Detail{text: "Parameter variant"} Space{} variant_value := Value{text: "—"}}
                            start_navigation := Disabled{text: "Start navigation"}
                            status := mod.widgets.DvizNavStatus{width: Fill max_lines: 3 text: "Waiting for nav status"}
                        }
                        Rule{}
                        goal_step := Step{
                            goal_heading := Title{text: "④ Initial pose & goal"}
                            Row{
                                pose_tool := StepButton{text: "Set initial pose"}
                                goal_tool := StepButton{text: "Pick goal"}
                            }
                            cancel_goal := StepButton{text: "Cancel navigation" enabled: false}
                            cancel_status := mod.widgets.DvizLabel{width: Fill max_lines: 2 visible: false}
                            command := mod.widgets.DvizNavCommand{width: Fill max_lines: 2 text: "" visible: false}
                            tool_reason := mod.widgets.DvizNavCommand{width: Fill max_lines: 2 text: "" visible: false}
                            speed_group := Bar{width: Fill height: Fit flow: Down spacing: 4.0 padding: 7.0
                                Row{speed_label := Detail{text: "Navigation speed"} Space{} speed_value := Value{text: "Unavailable"}}
                            }
                            follow := StepButton{text: "Follow robot on map"}
                            disclaimer := Subtle{width: Fill max_lines: 3 text: "Wi-Fi e-stop is not a safety device; switch the remote to RC."}
                        }
                    }
                }
            }
            footer := Card{width: Fill height: Fit flow: Right spacing: 7.0 padding: 6.0 align: Align{y: 0.5}
                backend_dot := mod.widgets.SolidView{width: 7.0 height: 7.0 draw_bg +: {color: #x9BA8B8}}
                backend_status := Caption{text: "Backend disconnected"}
                connection_settings := mod.widgets.ux.QuietButton{text: "Connection"}
                Space{}
                disarm := mod.widgets.nx.MiniHot{text: "Disarm" grab_key_focus: false}
                estop := Emergency{text: "E-STOP"}
            }
        }
    })
}
