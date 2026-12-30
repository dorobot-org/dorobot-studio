//! M5 Historical Model Registry UI mounted inside `Section::Models`.
//!
//! Preserves all existing `Section::Models` controls (`robotics_load_scene`,
//! `robotics_reset_before_test`, `robotics_details`, `robotics_more`, etc.).

use crate::model_metadata::{
    compare_model_entries, extract_task_ref_from_entry, filter_model_entries,
    render_loss_comparison_rgb8, ModelEvalStatus, ModelFilterQuery, ModelRegistryEntry,
};
use crate::viewport::rgb8_to_bgra_u32;
use crate::workspace::{Kind, RoboticsPanel, Section};
use dorobot_studio_core::api::robotics::{ResourceRef, RoboticsSnapshot};
use dorobot_studio_core::api::Backend;
use makepad_widgets::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct ModelRegistryUi {
    search_input: Option<WidgetRef>,
    btn_c3_filter: Option<WidgetRef>,
    btn_compare: Option<WidgetRef>,
    btn_clear_compare: Option<WidgetRef>,
    btn_back_detail: Option<WidgetRef>,
    list_host: Option<WidgetRef>,
    detail_card: Option<WidgetRef>,
    detail_title_lbl: Option<WidgetRef>,
    detail_eval_lbl: Option<WidgetRef>,
    detail_lineage_lbl: Option<WidgetRef>,
    pub(crate) detail_metrics_lbl: Option<WidgetRef>,
    detail_pins_lbl: Option<WidgetRef>,
    btn_load_test: Option<WidgetRef>,
    btn_bind_assembly: Option<WidgetRef>,
    btn_copy_rel_sha: Option<WidgetRef>,
    btn_copy_ckpt_sha: Option<WidgetRef>,
    compare_card: Option<WidgetRef>,
    compare_text_lbl: Option<WidgetRef>,
    compare_curve_img: Option<WidgetRef>,
    row_select_btns: Vec<(WidgetRef, ResourceRef)>,
    row_check_btns: Vec<(WidgetRef, ResourceRef)>,
    pub(crate) inspected_model: Option<ResourceRef>,
    pub(crate) eval_stage_open: bool,
    master_root: Option<WidgetRef>,
    insp_header_host: Option<WidgetRef>,
    insp_kv_host: Option<WidgetRef>,
    insp_close_btn: Option<WidgetRef>,
    btn_back_to_list: Option<WidgetRef>,
    c3_only: bool,
    compare_mode: bool,
    compare_keys: BTreeSet<String>,
    list_sig: String,
    insp_sig: String,
    curve_sig: String,
}

impl ModelRegistryUi {
    fn clear_widgets(&mut self) {
        self.master_root = None;
        self.insp_header_host = None;
        self.insp_kv_host = None;
        self.insp_close_btn = None;
        self.btn_back_to_list = None;
        self.search_input = None;
        self.btn_c3_filter = None;
        self.btn_compare = None;
        self.btn_clear_compare = None;
        self.btn_back_detail = None;
        self.list_host = None;
        self.detail_card = None;
        self.detail_title_lbl = None;
        self.detail_eval_lbl = None;
        self.detail_lineage_lbl = None;
        self.detail_metrics_lbl = None;
        self.detail_pins_lbl = None;
        self.btn_load_test = None;
        self.btn_bind_assembly = None;
        self.btn_copy_rel_sha = None;
        self.btn_copy_ckpt_sha = None;
        self.compare_card = None;
        self.compare_text_lbl = None;
        self.compare_curve_img = None;
        self.row_select_btns.clear();
        self.row_check_btns.clear();
        self.list_sig.clear();
        self.insp_sig.clear();
        self.curve_sig.clear();
    }
}

fn m_card(cx: &mut Cx) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Card{width:Fill height:Fit flow:Down padding:8 spacing:6}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn m_wrap_row(cx: &mut Cx, spacing: f64) -> WidgetRef {
    cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Right{wrap:true} spacing:#(spacing) align:Align{y:0.5}}
        });
        WidgetRef::script_from_value(vm, v)
    })
}

fn m_btn(cx: &mut Cx, text: &str, primary: bool) -> WidgetRef {
    let b = cx.with_vm(|vm| {
        let v = if primary {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Primary{width:Fit height:28 min_height:28 padding:Inset{left:10 right:10 top:0 bottom:0}}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Action{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    b.set_text(cx, text);
    b
}

fn m_input(cx: &mut Cx, placeholder: &str) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.robotics.Input{width:Fill height:26}
        });
        WidgetRef::script_from_value(vm, v)
    });
    w.as_text_input().set_empty_text(cx, placeholder.to_string());
    w
}

fn m_label(cx: &mut Cx, text: &str, caption: bool, max_lines: usize) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = if caption {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Caption{width:Fill max_lines:#(max_lines)}
            })
        } else {
            script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Body{width:Fill max_lines:#(max_lines)}
            })
        };
        WidgetRef::script_from_value(vm, v)
    });
    w.set_text(cx, text);
    w
}

fn m_clicked(slot: &Option<WidgetRef>, actions: &Actions) -> bool {
    slot.as_ref().is_some_and(|w| w.as_button().clicked(actions))
}

fn sparkline_ascii(values: &[f64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return "—".into();
    }
    let min_v = finite.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-9);
    finite
        .iter()
        .map(|v| {
            let idx = (((v - min_v) / span) * 7.0).round().clamp(0.0, 7.0) as usize;
            BARS[idx]
        })
        .collect()
}

fn short_sha_display(sha: &str) -> String {
    if sha.is_empty() {
        "—".into()
    } else if sha.len() >= 16 {
        format!("{}...{}", &sha[..8], &sha[sha.len() - 6..])
    } else {
        sha.to_string()
    }
}

impl RoboticsPanel {
    fn all_model_entries(&self, s: &RoboticsSnapshot) -> Vec<ModelRegistryEntry> {
        let cl = self.runtime.closed_loop_snapshot();
        s.resources
            .models
            .values()
            .map(|rec| ModelRegistryEntry::from_record(rec, &cl, &s.jobs))
            .collect()
    }

    pub(crate) fn build_model_registry_ui(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        self.model_registry_ui.clear_widgets();
        if self.section != Section::Models {
            return;
        }
        let light = crate::style::theme_key(cx, &self.root).0;
        let master_body = self.root.widget(cx, ids!(robotics_master_list_body));
        let use_master = self.lab == crate::workspace::Lab::Training && !master_body.is_empty();
        if use_master {
            let back_btn = m_btn(cx, self.tr("← 返回模型库列表", "← Back to Models"), false);
            Self::append(cx, parent, "mreg_btn_back_to_list", back_btn.clone());
            self.model_registry_ui.btn_back_to_list = Some(back_btn);
        }
        let root_host = if use_master {
            let outer = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fill flow:Right align:Align{x:0.5 y:0.0}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let split = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill{max:1280.0} height:Fill flow:Right spacing:14 padding:Inset{left:16 right:16 top:8 bottom:8}}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &outer, "mreg_master_frame", split.clone());
            Self::append(cx, &master_body, "mreg_master_root", outer.clone());
            self.model_registry_ui.master_root = Some(outer);
            split
        } else {
            parent.clone()
        };
        let card = if use_master {
            let left_col = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fill flow:Down spacing:10}
                });
                WidgetRef::script_from_value(vm, v)
            });
            Self::append(cx, &root_host, "mreg_card", left_col.clone());
            left_col
        } else {
            let c = crate::style::make_web_surface_card(cx, false, light);
            Self::append(cx, &root_host, "mreg_card", c.clone());
            c
        };

        let header = m_wrap_row(cx, 6.0);
        let title = m_label(
            cx,
            self.tr("历史模型库与并排对比", "Model Registry & Comparison"),
            false,
            1,
        );
        Self::append(cx, &header, "mreg_title", title);
        Self::append(cx, &card, "mreg_header", header);

        let filter_row = m_wrap_row(cx, 4.0);
        let search = m_input(
            cx,
            self.tr("搜模型名 / SHA / 任务...", "Search model / SHA / task..."),
        );
        Self::append(cx, &filter_row, "mreg_search", search.clone());
        self.model_registry_ui.search_input = Some(search);

        let c3_btn = m_btn(
            cx,
            if self.model_registry_ui.c3_only {
                self.tr("仅 C3 已签核 ✓", "C3 Signed ✓")
            } else {
                self.tr("仅 C3 已签核", "C3 Signed")
            },
            false,
        );
        Self::append(cx, &filter_row, "mreg_c3_filter", c3_btn.clone());
        self.model_registry_ui.btn_c3_filter = Some(c3_btn);

        let cmp_n = self.model_registry_ui.compare_keys.len();
        let cmp_btn = m_btn(
            cx,
            &format!("{} ({cmp_n})", self.tr("对比", "Compare")),
            true,
        );
        cmp_btn.as_button().set_enabled(cx, (2..=3).contains(&cmp_n));
        Self::append(cx, &filter_row, "mreg_compare_btn", cmp_btn.clone());
        self.model_registry_ui.btn_compare = Some(cmp_btn);

        let clr_btn = m_btn(cx, self.tr("清空对比", "Clear"), false);
        Self::append(cx, &filter_row, "mreg_compare_clear", clr_btn.clone());
        self.model_registry_ui.btn_clear_compare = Some(clr_btn);
        Self::append(cx, &card, "mreg_filters", filter_row);

        let list_scroll = if use_master {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    ScrollYView{width:Fill height:Fill flow:Down
                        mreg_list_inner := View{width:Fill height:Fit flow:Down spacing:8 padding:Inset{right:8}}
                    }
                });
                WidgetRef::script_from_value(vm, v)
            })
        } else {
            cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    ScrollYView{width:Fill height:148 flow:Down
                        mreg_list_inner := View{width:Fill height:Fit flow:Down spacing:3 padding:Inset{right:6}}
                    }
                });
                WidgetRef::script_from_value(vm, v)
            })
        };
        let list_host = list_scroll.widget(cx, ids!(mreg_list_inner));
        Self::append(cx, &card, "mreg_list", list_scroll);
        self.model_registry_ui.list_host = Some(list_host);

        // Detail drawer (contextual: hidden until a model is explicitly inspected in master mode)
        let (detail_outer, detail) = if use_master {
            let d = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.robotics.InspectorDrawer{width:440 visible:false}
                });
                WidgetRef::script_from_value(vm, v)
            });
            let d_scroll = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    ScrollYView{width:Fill height:Fill flow:Down
                        mreg_detail_body := View{width:Fill height:Fit flow:Down spacing:8 padding:Inset{right:8 bottom:12}}
                    }
                });
                WidgetRef::script_from_value(vm, v)
            });
            let inner = d_scroll.widget(cx, ids!(mreg_detail_body));
            Self::append(cx, &d, "mreg_detail_scroll", d_scroll);
            Self::append(cx, &root_host, "mreg_detail", d.clone());
            (d, inner)
        } else {
            let d = crate::style::make_web_surface_card(cx, false, light);
            Self::append(cx, &card, "mreg_detail", d.clone());
            (d.clone(), d)
        };
        let insp_hdr_host = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down spacing:4}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &detail, "mreg_insp_hdr_host", insp_hdr_host.clone());
        self.model_registry_ui.insp_header_host = Some(insp_hdr_host);

        let d_title = m_label(cx, self.tr("未选择模型", "No model selected"), false, 2);
        let d_eval = m_label(cx, "", true, 2);
        let insp_kv_host = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{width:Fill height:Fit flow:Down spacing:4}
            });
            WidgetRef::script_from_value(vm, v)
        });
        let d_lineage = m_label(cx, "", true, 6);
        let d_metrics = m_label(cx, "", true, 4);
        let d_pins = m_label(cx, "", true, 6);
        Self::append(cx, &detail, "mreg_detail_title", d_title.clone());
        Self::append(cx, &detail, "mreg_detail_eval", d_eval.clone());
        Self::append(cx, &detail, "mreg_insp_kv_host", insp_kv_host.clone());
        self.model_registry_ui.insp_kv_host = Some(insp_kv_host);

        let cta_row = m_wrap_row(cx, 4.0);
        let btn_test = m_btn(
            cx,
            self.tr("▶ 在仿真中加载测试", "▶ Load & Test in Sim"),
            true,
        );
        let btn_bind = m_btn(
            cx,
            self.tr("一键注册为装配技能", "Register as Assembly Skill"),
            false,
        );
        let btn_copy_rel = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Ghost{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        btn_copy_rel.set_text(cx, self.tr("复制 Release SHA", "Copy Release SHA"));
        let btn_copy_ckpt = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                mod.widgets.robotics.Ghost{width:Fit height:26 min_height:26 padding:Inset{left:8 right:8 top:0 bottom:0}}
            });
            WidgetRef::script_from_value(vm, v)
        });
        btn_copy_ckpt.set_text(cx, self.tr("复制 Ckpt SHA", "Copy Ckpt SHA"));
        Self::append(cx, &cta_row, "mreg_btn_load_test", btn_test.clone());
        Self::append(cx, &cta_row, "mreg_btn_bind_assembly", btn_bind.clone());
        Self::append(cx, &cta_row, "mreg_btn_copy_rel", btn_copy_rel.clone());
        Self::append(cx, &cta_row, "mreg_btn_copy_ckpt", btn_copy_ckpt.clone());
        Self::append(cx, &detail, "mreg_detail_ctas", cta_row);

        Self::append(cx, &detail, "mreg_detail_lineage", d_lineage.clone());
        Self::append(cx, &detail, "mreg_detail_metrics", d_metrics.clone());
        Self::append(cx, &detail, "mreg_detail_pins", d_pins.clone());

        self.model_registry_ui.detail_card = Some(detail_outer);
        self.model_registry_ui.detail_title_lbl = Some(d_title);
        self.model_registry_ui.detail_eval_lbl = Some(d_eval);
        self.model_registry_ui.detail_lineage_lbl = Some(d_lineage);
        self.model_registry_ui.detail_metrics_lbl = Some(d_metrics);
        self.model_registry_ui.detail_pins_lbl = Some(d_pins);
        self.model_registry_ui.btn_load_test = Some(btn_test);
        self.model_registry_ui.btn_bind_assembly = Some(btn_bind);
        self.model_registry_ui.btn_copy_rel_sha = Some(btn_copy_rel);
        self.model_registry_ui.btn_copy_ckpt_sha = Some(btn_copy_ckpt);

        // Comparison card
        let cmp_card = m_card(cx);
        cmp_card.set_visible(cx, self.model_registry_ui.compare_mode);
        Self::append(cx, &card, "mreg_compare", cmp_card.clone());
        let cmp_top = m_wrap_row(cx, 6.0);
        let back_btn = m_btn(cx, self.tr("返回详情", "Back to Detail"), false);
        Self::append(cx, &cmp_top, "mreg_cmp_back", back_btn.clone());
        Self::append(cx, &cmp_card, "mreg_cmp_top", cmp_top);
        let cmp_lbl = m_label(cx, "", true, 0);
        Self::append(cx, &cmp_card, "mreg_cmp_table", cmp_lbl.clone());
        let curve_img = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                Image{width:Fill height:112 fit:ImageFit.Smallest}
            });
            WidgetRef::script_from_value(vm, v)
        });
        Self::append(cx, &cmp_card, "mreg_cmp_curve", curve_img.clone());

        self.model_registry_ui.btn_back_detail = Some(back_btn);
        self.model_registry_ui.compare_card = Some(cmp_card);
        self.model_registry_ui.compare_text_lbl = Some(cmp_lbl);
        self.model_registry_ui.compare_curve_img = Some(curve_img);
    }

    pub(crate) fn sync_model_registry_ui(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.section != Section::Models {
            return;
        }
        let entries = self.all_model_entries(s);
        let query = ModelFilterQuery {
            search: self
                .model_registry_ui
                .search_input
                .as_ref()
                .map(|w| w.text())
                .unwrap_or_default(),
            task_filter: None,
            profile_filter: None,
            provider_filter: None,
            c3_only: self.model_registry_ui.c3_only,
        };
        let filtered = filter_model_entries(&entries, &query);

        // Drop compare keys pointing at deleted models.
        let valid_keys: BTreeSet<String> = entries.iter().map(|e| e.reference.key()).collect();
        self.model_registry_ui
            .compare_keys
            .retain(|k| valid_keys.contains(k));
        let cmp_n = self.model_registry_ui.compare_keys.len();
        if cmp_n < 2 && self.model_registry_ui.compare_mode {
            self.model_registry_ui.compare_mode = false;
        }

        if let Some(btn) = &self.model_registry_ui.btn_c3_filter {
            btn.set_text(
                cx,
                if self.model_registry_ui.c3_only {
                    self.tr("仅 C3 已签核 ✓", "C3 Signed ✓")
                } else {
                    self.tr("仅 C3 已签核", "C3 Signed")
                },
            );
        }
        if let Some(btn) = &self.model_registry_ui.btn_compare {
            btn.set_text(
                cx,
                &format!("{} ({cmp_n})", self.tr("对比", "Compare")),
            );
            btn.as_button().set_enabled(cx, (2..=3).contains(&cmp_n));
        }

        let light = crate::style::theme_key(cx, &self.root).0;
        let use_master = self.lab == crate::workspace::Lab::Training
            && self.model_registry_ui.master_root.is_some();
        let sel_key = self.selected(Kind::Model).map(|r| r.key());
        let insp_key = self
            .model_registry_ui
            .inspected_model
            .as_ref()
            .map(|r| r.key());
        let list_sig = format!(
            "{}|{}|{}|{light}|{use_master}|{:?}|{:?}|{:?}",
            self.en,
            self.model_registry_ui.c3_only,
            query.search,
            sel_key,
            insp_key,
            filtered
                .iter()
                .map(|e| format!(
                    "{}:{}:{}:{}",
                    e.reference.key(),
                    self.model_registry_ui.compare_keys.contains(&e.reference.key()),
                    e.eval_status.badge_label(self.en),
                    e.c3_signed_tiers.len()
                ))
                .collect::<Vec<_>>()
        );
        if list_sig != self.model_registry_ui.list_sig {
            self.model_registry_ui.list_sig = list_sig;
            self.model_registry_ui.row_select_btns.clear();
            self.model_registry_ui.row_check_btns.clear();
            if let Some(host) = self.model_registry_ui.list_host.clone() {
                crate::style::clear_web_children(cx, &host);
                if filtered.is_empty() {
                    let empty = m_label(
                        cx,
                        self.tr("无匹配模型记录", "No matching model records"),
                        true,
                        1,
                    );
                    Self::append(cx, &host, "mreg_empty", empty);
                } else {
                    let mut master_cards: Vec<WidgetRef> = Vec::new();
                    for (idx, entry) in filtered.iter().enumerate() {
                        let key = entry.reference.key();
                        let checked = self.model_registry_ui.compare_keys.contains(&key);
                        let active = sel_key.as_deref() == Some(key.as_str());
                        let is_inspected =
                            self.model_registry_ui.inspected_model.as_ref() == Some(&entry.reference);
                        let row_highlighted = if use_master { is_inspected } else { active };
                        let row = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                View{width:Fill height:Fit flow:Right spacing:8 padding:Inset{top:2 bottom:2} align:Align{y:0.5}}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        let chk = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                mod.widgets.robotics.CheckBox{width:Fit height:28 text:""}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        chk.as_check_box().set_active(cx, checked, Animate::No);
                        if !use_master {
                            Self::append(cx, &row, &format!("mreg_chk_{idx}"), chk.clone());
                        }
                        self.model_registry_ui
                            .row_check_btns
                            .push((chk.clone(), entry.reference.clone()));

                        let loss_s = entry
                            .metrics
                            .final_loss
                            .map(|f| format!("{f:.4}"))
                            .unwrap_or_else(|| "—".into());
                        let c3_tag = if entry.c3_signed_tiers.is_empty() {
                            if entry.tier_pins.is_empty() {
                                self.tr("未Pin", "Unpinned")
                            } else {
                                self.tr("待C3", "No C3")
                            }
                        } else {
                            self.tr("C3✓", "C3✓")
                        };
                        let title_src = if !entry.name.trim().is_empty() {
                            entry.name.as_str()
                        } else {
                            key.as_str()
                        };
                        let title_label = crate::style::truncate_display_units(
                            &format!("{}{title_src}", if row_highlighted { "▶ " } else { "" }),
                            34,
                        );
                        let row_eval = match (&entry.eval_status, self.en) {
                            (ModelEvalStatus::Unassessed, false) => "质量待测".to_string(),
                            _ => entry.eval_status.badge_label(self.en),
                        };
                        let meta_label = format!(
                            "{} · Loss {} · {} · [{}]",
                            entry.provider,
                            loss_s,
                            row_eval,
                            c3_tag,
                        );
                        let sel_btn = cx.with_vm(|vm| {
                            let v = if use_master {
                                script_eval!(vm, {
                                    use mod.prelude.widgets.* use mod.widgets.*
                                    mod.widgets.robotics.Ghost{width:Fill height:28 min_height:28 padding:Inset{left:6 right:6 top:0 bottom:0} align:Align{x:0.0 y:0.5}}
                                })
                            } else if row_highlighted {
                                script_eval!(vm, {
                                    use mod.prelude.widgets.* use mod.widgets.*
                                    mod.widgets.robotics.Primary{width:Fill height:28 min_height:28 padding:Inset{left:8 right:8 top:0 bottom:0} align:Align{x:0.0 y:0.5}}
                                })
                            } else {
                                script_eval!(vm, {
                                    use mod.prelude.widgets.* use mod.widgets.*
                                    mod.widgets.robotics.Action{width:Fill height:28 min_height:28 padding:Inset{left:8 right:8 top:0 bottom:0} align:Align{x:0.0 y:0.5}}
                                })
                            };
                            WidgetRef::script_from_value(vm, v)
                        });
                        sel_btn.set_text(cx, &title_label);
                        self.model_registry_ui
                            .row_select_btns
                            .push((sel_btn.clone(), entry.reference.clone()));
                        let meta_lbl = cx.with_vm(|vm| {
                            let v = script_eval!(vm, {
                                use mod.prelude.widgets.* use mod.widgets.*
                                mod.widgets.robotics.Caption{width:Fill max_lines:2}
                            });
                            WidgetRef::script_from_value(vm, v)
                        });
                        meta_lbl.set_text(cx, &meta_label);
                        if use_master {
                            let card = crate::style::make_web_surface_card(cx, is_inspected, light);
                            let hdr = m_wrap_row(cx, 6.0);
                            Self::append(cx, &hdr, &format!("mreg_chk_{idx}"), chk.clone());
                            Self::append(cx, &hdr, &format!("mreg_sel_{idx}"), sel_btn);
                            let st_chip = cx.with_vm(|vm| {
                                let v = script_eval!(vm, {
                                    use mod.prelude.widgets.* use mod.widgets.*
                                    mod.widgets.robotics.StatusChip{}
                                });
                                WidgetRef::script_from_value(vm, v)
                            });
                            crate::style::set_chip_tone(
                                cx,
                                &st_chip,
                                c3_tag,
                                light,
                                if entry.c3_signed_tiers.is_empty() { 2 } else { 1 },
                            );
                            Self::append(cx, &hdr, &format!("mreg_c3_{idx}"), st_chip);
                            Self::append(cx, &card, &format!("mreg_top_{idx}"), hdr);
                            let tags = m_wrap_row(cx, 6.0);
                            let mc = crate::web_kit::make_mono_chip(cx, &key, light);
                            let ot_p = crate::web_kit::make_outline_tag(cx, &entry.provider, light);
                            let ot_l = crate::web_kit::make_outline_tag(cx, &format!("Loss {loss_s}"), light);
                            Self::append(cx, &tags, &format!("mreg_id_{idx}"), mc);
                            Self::append(cx, &tags, &format!("mreg_prov_{idx}"), ot_p);
                            Self::append(cx, &tags, &format!("mreg_loss_{idx}"), ot_l);
                            Self::append(cx, &card, &format!("mreg_tags_{idx}"), tags);
                            Self::append(cx, &card, &format!("mreg_meta_{idx}"), meta_lbl);
                            let hl = crate::web_kit::make_web_hairline(cx, light);
                            Self::append(cx, &card, &format!("mreg_hl_{idx}"), hl);
                            let acts = m_wrap_row(cx, 6.0);
                            let insp_btn = m_btn(cx, self.tr("查看详情", "Inspect"), false);
                            crate::style::set_toggle_active(cx, &insp_btn, is_inspected);
                            Self::append(cx, &acts, &format!("mreg_insp_{idx}"), insp_btn.clone());
                            self.model_registry_ui
                                .row_select_btns
                                .push((insp_btn, entry.reference.clone()));
                            Self::append(cx, &card, &format!("mreg_acts_{idx}"), acts);
                            master_cards.push(card);
                        } else {
                            let text_col = cx.with_vm(|vm| {
                                let v = script_eval!(vm, {
                                    use mod.prelude.widgets.* use mod.widgets.*
                                    View{width:Fill height:Fit flow:Down spacing:2}
                                });
                                WidgetRef::script_from_value(vm, v)
                            });
                            Self::append(cx, &text_col, &format!("mreg_sel_{idx}"), sel_btn);
                            Self::append(cx, &text_col, &format!("mreg_meta_{idx}"), meta_lbl);
                            Self::append(cx, &row, &format!("mreg_col_{idx}"), text_col);
                            Self::append(cx, &host, &format!("mreg_row_{idx}"), row);
                        }
                    }
                    if use_master && !master_cards.is_empty() {
                        crate::web_kit::rebuild_web_grid(cx, &host, master_cards, 2, 14.0);
                    }
                }
                crate::style::apply_theme(cx, &host, light);
                cx.widget_tree_mark_dirty(host.widget_uid());
                host.redraw(cx);
            }
        }

        let show_compare = self.model_registry_ui.compare_mode && (2..=3).contains(&cmp_n);
        let show_detail = if use_master {
            self.model_registry_ui.inspected_model.is_some() && !show_compare
        } else {
            !show_compare
        };
        if let Some(d) = &self.model_registry_ui.detail_card {
            d.set_visible(cx, show_detail);
        }
        if let Some(c) = &self.model_registry_ui.compare_card {
            c.set_visible(cx, show_compare);
        }

        if show_compare {
            let cmp_entries: Vec<&ModelRegistryEntry> = entries
                .iter()
                .filter(|e| self.model_registry_ui.compare_keys.contains(&e.reference.key()))
                .take(3)
                .collect();
            if let Ok(table) = compare_model_entries(&cmp_entries) {
                let mut lines = Vec::new();
                lines.push(format!(
                    "{}: {}",
                    self.tr("并排对比", "Comparing"),
                    table.model_keys.join("  |  ")
                ));
                for row in &table.rows {
                    let prefix = if row.differs { "[Δ] " } else { "    " };
                    let label = if self.en { row.label_en } else { row.label_zh };
                    lines.push(format!("{prefix}{label}: {}", row.values.join("  |  ")));
                }
                if let Some(lbl) = &self.model_registry_ui.compare_text_lbl {
                    lbl.set_text(cx, &lines.join("\n"));
                }
                let curve_sig = format!(
                    "{:?}:{:?}",
                    table.model_keys,
                    cmp_entries
                        .iter()
                        .map(|e| e.metrics.loss_sparkline.len())
                        .collect::<Vec<_>>()
                );
                if curve_sig != self.model_registry_ui.curve_sig {
                    self.model_registry_ui.curve_sig = curve_sig;
                    if let Some(img) = &self.model_registry_ui.compare_curve_img {
                        let w = 480usize;
                        let h = 112usize;
                        let rgb = render_loss_comparison_rgb8(&cmp_entries, w, h);
                        let bgra = rgb8_to_bgra_u32(&rgb);
                        let tex = Texture::new_with_format(
                            cx,
                            TextureFormat::VecBGRAu8_32 {
                                data: Some(bgra),
                                width: w,
                                height: h,
                                updated: TextureUpdated::Full,
                            },
                        );
                        img.as_image().set_texture(cx, Some(tex));
                    }
                }
            }
            return;
        }

        // Detail panel sync (keep labels populated even when drawer is hidden so tests & quick switch work)
        let light = crate::style::theme_key(cx, &self.root).0;
        let selected_entry = self
            .model_registry_ui
            .inspected_model
            .as_ref()
            .and_then(|r| entries.iter().find(|e| e.reference == *r))
            .or_else(|| {
                sel_key
                    .as_deref()
                    .and_then(|k| entries.iter().find(|e| e.reference.key() == k))
            })
            .or_else(|| filtered.first().copied());
        if let Some(entry) = selected_entry {
            let insp_sig = format!(
                "{}|{}|{}|{}",
                entry.reference.key(),
                self.en,
                light,
                self.model_registry_ui.inspected_model.is_some()
            );
            if insp_sig != self.model_registry_ui.insp_sig {
                self.model_registry_ui.insp_sig = insp_sig;
                if let Some(hh) = self.model_registry_ui.insp_header_host.clone() {
                    crate::style::clear_web_children(cx, &hh);
                    if use_master && self.model_registry_ui.inspected_model.is_some() {
                        let (hdr, close_btn) = crate::style::make_web_inspector_header(
                            cx,
                            entry.provider.as_str(),
                            0,
                            &entry.name,
                            light,
                        );
                        Self::append(cx, &hh, "mreg_insp_hdr", hdr);
                        self.model_registry_ui.insp_close_btn = Some(close_btn);
                    } else {
                        self.model_registry_ui.insp_close_btn = None;
                    }
                    crate::style::apply_theme(cx, &hh, light);
                }
                if let Some(kh) = self.model_registry_ui.insp_kv_host.clone() {
                    crate::style::clear_web_children(cx, &kh);
                    if use_master && self.model_registry_ui.inspected_model.is_some() {
                        let sub = crate::style::make_web_subcard(cx, light);
                        for (i, (k, v)) in [
                            (self.tr("唯一 ID / 版本", "ID / Version"), entry.reference.key()),
                            (self.tr("来源任务", "Task"), if entry.task_ref.is_empty() { "—".into() } else { entry.task_ref.clone() }),
                            ("Profile", entry.profile_id.clone()),
                            (self.tr("环境来源", "Provenance"), entry.environment_provenance.label().to_string()),
                            (self.tr("权重 SHA", "Ckpt SHA"), short_sha_display(&entry.checkpoint_sha256)),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let kv = crate::style::make_web_kv_row(cx, k, &v);
                            Self::append(cx, &sub, &format!("mreg_kv_{i}"), kv);
                        }
                        Self::append(cx, &kh, "mreg_kv_sub", sub);
                        crate::style::apply_theme(cx, &kh, light);
                    }
                }
                if show_detail {
                    if let Some(d) = &self.model_registry_ui.detail_card {
                        crate::style::apply_theme(cx, d, light);
                        d.redraw(cx);
                    }
                }
            }
            if let Some(lbl) = &self.model_registry_ui.detail_title_lbl {
                lbl.set_text(
                    cx,
                    &format!(
                        "{} ({}) · {} · {}",
                        entry.name,
                        entry.reference.key(),
                        entry.provider,
                        entry.environment_provenance.label()
                    ),
                );
            }
            if let Some(lbl) = &self.model_registry_ui.detail_eval_lbl {
                let prefix = match entry.eval_status {
                    ModelEvalStatus::Unassessed => "○ ",
                    ModelEvalStatus::MeasuredPass { .. } => "✓ ",
                    ModelEvalStatus::MeasuredFail { .. } => "✕ ",
                };
                lbl.set_text(cx, &format!("{prefix}{}", entry.eval_status.badge_label(self.en)));
            }
            if let Some(lbl) = &self.model_registry_ui.detail_lineage_lbl {
                lbl.set_text(
                    cx,
                    &format!(
                        "{}: {} ({})\n{}: {} ({} ep / {} f)\nRelease SHA: {}\nOverlay SHA: {}\n{}: {} / {} ({:.1}s)\nCkpt SHA: {}",
                        self.tr("来源任务", "Task"),
                        if entry.task_ref.is_empty() { "—" } else { &entry.task_ref },
                        entry.profile_id,
                        self.tr("训练发布集", "Release"),
                        if entry.dataset_lineage.release_id.is_empty() { "—" } else { &entry.dataset_lineage.release_id },
                        entry.dataset_lineage.enabled_episodes,
                        entry.dataset_lineage.effective_frames,
                        short_sha_display(&entry.dataset_lineage.dataset_release_sha256),
                        short_sha_display(&entry.dataset_lineage.curation_overlay_sha256),
                        self.tr("算力节点", "Compute"),
                        if entry.compute_lineage.node_display.is_empty() { &entry.compute_lineage.node_id } else { &entry.compute_lineage.node_display },
                        entry.compute_lineage.gpu_name,
                        entry.compute_lineage.duration_s,
                        short_sha_display(&entry.checkpoint_sha256),
                    ),
                );
            }
            if let Some(lbl) = &self.model_registry_ui.detail_metrics_lbl {
                let cs = crate::style::fmt_opt_u64(entry.execution.chunk_size.map(|n| n as u64));
                let nas = crate::style::fmt_opt_u64(entry.execution.source_n_action_steps.map(|n| n as u64));
                let ep = crate::style::fmt_opt_u64(entry.execution.epochs.map(|n| n as u64));
                let bs = crate::style::fmt_opt_u64(entry.execution.batch_size.map(|n| n as u64));
                let sd = crate::style::fmt_opt_u64(entry.execution.seed);
                let l_init = crate::style::fmt_opt_f64(entry.metrics.initial_loss);
                let l_fin = crate::style::fmt_opt_f64(entry.metrics.final_loss);
                let l_min = crate::style::fmt_opt_f64(entry.metrics.min_loss);
                let text = if self.en {
                    format!(
                        "chunk_size={cs} · n_action_steps={nas} · epochs={ep} · batch={bs} · seed={sd}\nLoss: init={l_init} -> final={l_fin} (min={l_min}) {}",
                        sparkline_ascii(&entry.metrics.loss_sparkline),
                    )
                } else {
                    format!(
                        "块长={cs} · 执行步数={nas} · 轮次={ep} · 批大小={bs} · 种子={sd}\n损失: 初始={l_init} → 最终={l_fin}（最低={l_min}）{}",
                        sparkline_ascii(&entry.metrics.loss_sparkline),
                    )
                };
                lbl.set_text(cx, &text);
            }
            if let Some(lbl) = &self.model_registry_ui.detail_pins_lbl {
                if entry.tier_pins.is_empty() {
                    lbl.set_text(
                        cx,
                        self.tr("Tier Pin: 未登记", "Tier Pin: none registered"),
                    );
                } else {
                    let lines: Vec<String> = entry
                        .tier_pins
                        .iter()
                        .map(|pin| {
                            let signed = entry.c3_signed_tiers.contains(&pin.tier);
                            format!(
                                "• {} ({}): kind={} · art={} · {}",
                                pin.tier.id(),
                                pin.target_soc,
                                pin.artifact_kind,
                                short_sha_display(&pin.artifact_sha256),
                                if signed {
                                    self.tr("C3 已签核 ✓", "C3 Signed ✓")
                                } else {
                                    self.tr("未签核实机", "Unsigned for Real")
                                }
                            )
                        })
                        .collect();
                    lbl.set_text(cx, &lines.join("\n"));
                }
            }
            for (slot, enabled) in [
                (&self.model_registry_ui.btn_load_test, true),
                (&self.model_registry_ui.btn_bind_assembly, true),
                (
                    &self.model_registry_ui.btn_copy_rel_sha,
                    !entry.dataset_lineage.dataset_release_sha256.is_empty(),
                ),
                (
                    &self.model_registry_ui.btn_copy_ckpt_sha,
                    !entry.checkpoint_sha256.is_empty(),
                ),
            ] {
                if let Some(b) = slot {
                    b.as_button().set_enabled(cx, enabled);
                }
            }
        }
    }

    pub(crate) fn handle_model_registry_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        backend: &mut dyn Backend,
        s: &RoboticsSnapshot,
    ) -> bool {
        if self.section != Section::Models {
            return false;
        }
        if m_clicked(&self.model_registry_ui.btn_back_to_list, actions) {
            self.model_registry_ui.eval_stage_open = false;
            self.apply_master_list_visibility(cx);
            self.root.redraw(cx);
            return true;
        }
        if m_clicked(&self.model_registry_ui.insp_close_btn, actions) {
            self.model_registry_ui.inspected_model = None;
            self.model_registry_ui.insp_sig.clear();
            self.sync_model_registry_ui(cx, s);
            self.root.redraw(cx);
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_c3_filter, actions) {
            self.model_registry_ui.c3_only = !self.model_registry_ui.c3_only;
            self.sync_model_registry_ui(cx, s);
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_compare, actions) {
            if (2..=3).contains(&self.model_registry_ui.compare_keys.len()) {
                self.model_registry_ui.compare_mode = true;
                self.model_registry_ui.curve_sig.clear();
                self.sync_model_registry_ui(cx, s);
            }
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_clear_compare, actions) {
            self.model_registry_ui.compare_keys.clear();
            self.model_registry_ui.compare_mode = false;
            self.model_registry_ui.curve_sig.clear();
            self.sync_model_registry_ui(cx, s);
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_back_detail, actions) {
            self.model_registry_ui.compare_mode = false;
            self.sync_model_registry_ui(cx, s);
            return true;
        }
        for (btn, r) in self.model_registry_ui.row_check_btns.clone() {
            if let Some(next_checked) = btn.as_check_box().changed(actions) {
                let key = r.key();
                if next_checked {
                    if !self.model_registry_ui.compare_keys.contains(&key) {
                        if self.model_registry_ui.compare_keys.len() >= 3 {
                            btn.as_check_box().set_active(cx, false, Animate::No);
                            self.notice = self
                                .tr(
                                    "最多同时并排对比 3 个模型",
                                    "At most 3 models can be compared side-by-side",
                                )
                                .into();
                            self.notice_error = true;
                        } else {
                            self.model_registry_ui.compare_keys.insert(key);
                        }
                    }
                } else {
                    self.model_registry_ui.compare_keys.remove(&key);
                }
                self.sync_model_registry_ui(cx, s);
                return true;
            }
        }
        for (btn, r) in self.model_registry_ui.row_select_btns.clone() {
            if btn.as_button().clicked(actions) {
                self.model_registry_ui.inspected_model = Some(r.clone());
                self.model_registry_ui.insp_sig.clear();
                self.selections.insert(Kind::Model, r);
                self.inspect(cx, s);
                self.sync_model_registry_ui(cx, s);
                self.root.redraw(cx);
                return true;
            }
        }

        let entries = self.all_model_entries(s);
        let active_entry = self
            .selected(Kind::Model)
            .and_then(|r| entries.iter().find(|e| e.reference == r))
            .or_else(|| entries.first());
        let Some(entry) = active_entry else {
            return false;
        };

        if m_clicked(&self.model_registry_ui.btn_copy_rel_sha, actions) {
            cx.copy_to_clipboard(&entry.dataset_lineage.dataset_release_sha256);
            self.notice = self
                .tr("已复制完整 64 位 Release SHA-256", "Copied full 64-char Release SHA-256")
                .into();
            self.notice_error = false;
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_copy_ckpt_sha, actions) {
            cx.copy_to_clipboard(&entry.checkpoint_sha256);
            self.notice = self
                .tr("已复制完整 64 位权重 SHA-256", "Copied full 64-char Checkpoint SHA-256")
                .into();
            self.notice_error = false;
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_load_test, actions) {
            self.selections.insert(Kind::Model, entry.reference.clone());
            self.model_registry_ui.eval_stage_open = true;
            self.apply_master_list_visibility(cx);
            if let Some(task_ref) = extract_task_ref_from_entry(entry) {
                if let Some(task) = s.resources.tasks.get(&task_ref.key()) {
                    self.selections.insert(Kind::Task, task_ref);
                    self.selections.insert(Kind::Scene, task.scene.clone());
                    if let Some(sc) = s.resources.scenes.get(&task.scene.key()) {
                        self.selections
                            .insert(Kind::Device, sc.principal_device.clone());
                    }
                }
            }
            if let Some(steps) = entry.execution.source_n_action_steps {
                self.set_field(cx, "n_action_steps", steps);
            }
            self.notice = self
                .tr(
                    "已对齐模型、任务与场景，可点击下方加载/测试模型。",
                    "Aligned model, task, and scene. Use Load/Test model below.",
                )
                .into();
            self.notice_error = false;
            return true;
        }
        if m_clicked(&self.model_registry_ui.btn_bind_assembly, actions) {
            let task_hint = extract_task_ref_from_entry(entry);
            match self.register_model_as_assembly_skill(backend, s, &entry.reference, task_hint) {
                Ok(_) => {}
                Err(err) => {
                    self.notice = err;
                    self.notice_error = true;
                }
            }
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::{contract, ExampleProfile};
    use crate::workspace::{tests_support_check_transfer, Lab};
    use dorobot_studio_core::api::mock::MockBackend;
    use dorobot_studio_core::api::robotics::{
        DeviceDefinition, ModelRecord, ResourceMeta, SceneDefinition, SuccessConditions,
        TaskDefinition,
    };
    use serde_json::json;

    #[test]
    fn p2_1_models_section_builds_cn_en_light_dark_and_routes_to_assembly_skill() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Training)
        });
        let mut s = RoboticsSnapshot::default();
        let c = contract(ExampleProfile::Woodblock);
        let dev_ref = ResourceRef { id: "g1-dev".into(), version: 1 };
        let sc_ref = ResourceRef { id: "g1-scene".into(), version: 1 };
        let task_ref = ResourceRef { id: "g1-pick".into(), version: 1 };
        let model_ref = ResourceRef { id: "act-g1".into(), version: 2 };
        s.resources.devices.insert(
            dev_ref.key(),
            DeviceDefinition {
                meta: ResourceMeta { reference: dev_ref.clone(), name: "G1".into(), description: String::new() },
                contract: c.clone(),
                configuration: json!({}),
                readiness: "ready".into(),
            },
        );
        s.resources.scenes.insert(
            sc_ref.key(),
            SceneDefinition {
                meta: ResourceMeta { reference: sc_ref.clone(), name: "Scene".into(), description: String::new() },
                principal_device: dev_ref.clone(),
                contract: c.clone(),
                simulator: dorobot_studio_core::api::robotics::SimulatorBackend::Mujoco,
                layout: json!({}),
                props: json!({}),
                robot_initial_pose: dorobot_studio_core::api::robotics::RobotInitialPose::default(),
                builtin_sample: false,
            },
        );
        s.resources.tasks.insert(
            task_ref.key(),
            TaskDefinition {
                meta: ResourceMeta { reference: task_ref.clone(), name: "Pick".into(), description: String::new() },
                scene: sc_ref.clone(),
                contract: c.clone(),
                call_schema: json!({"type":"object"}),
                conditions: SuccessConditions::default(),
                configuration: json!({}),
            },
        );
        let sd_ref = ResourceRef { id: "task.g1-pick".into(), version: 1 };
        s.resources.skill_definitions.insert(
            sd_ref.key(),
            dorobot_studio_core::api::robotics::SkillDefinition {
                meta: ResourceMeta { reference: sd_ref, name: "Pick Skill Def".into(), description: String::new() },
                task: task_ref.clone(),
                call_schema: json!({"type":"object"}),
                contract: c.clone(),
            },
        );
        s.resources.models.insert(
            model_ref.key(),
            ModelRecord {
                meta: ResourceMeta { reference: model_ref.clone(), name: "ACT G1".into(), description: String::new() },
                contract: c,
                path: std::path::PathBuf::from("/tmp/act-g1"),
                source_job: None,
                training_step: Some(200),
                provenance: json!({
                    "schema_version": crate::model_metadata::MODEL_REGISTRY_SCHEMA_V1,
                    "provider": "act",
                    "task_ref": task_ref.key(),
                    "profile_id": "unitree_g1_23dof_dex1",
                    "environment_provenance": "sim",
                    "checkpoint_sha256": "a".repeat(64),
                    "metrics": {"final_loss": 0.02, "loss_sparkline": [0.5, 0.1, 0.02]}
                }),
            },
        );

        panel.set_section_for_test(Section::Models);
        for en in [false, true] {
            for light in [true, false] {
                panel.set_lang_for_test(en);
                crate::apply_page_theme(&mut cx, panel.root_ref(), light);
                panel.build_for_test(&mut cx, &s);
                panel.sync_model_registry_ui(&mut cx, &s);
            }
        }
        cx.with_vm(|vm| {
            let errs = vm.take_errors();
            assert!(errs.is_empty(), "Makepad VM errors: {errs:?}");
        });

        let btn = panel.model_registry_ui.btn_bind_assembly.clone().unwrap();
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                btn.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            );
        });
        struct RecordingBackend {
            inner: MockBackend,
            intents: Vec<dorobot_studio_core::api::Intent>,
        }
        impl Backend for RecordingBackend {
            fn screen(&self) -> dorobot_studio_core::api::Screen { self.inner.screen() }
            fn library(&self) -> &dorobot_studio_core::api::LibraryState { self.inner.library() }
            fn hardware(&self) -> &dorobot_studio_core::api::HardwareState { self.inner.hardware() }
            fn record(&self) -> &dorobot_studio_core::api::RecordState { self.inner.record() }
            fn playback(&self) -> &dorobot_studio_core::api::PlaybackState { self.inner.playback() }
            fn eval(&self) -> &dorobot_studio_core::api::EvalState { self.inner.eval() }
            fn dispatch(&mut self, intent: dorobot_studio_core::api::Intent) {
                self.intents.push(intent);
            }
        }
        let mut backend = RecordingBackend { inner: MockBackend::new(), intents: Vec::new() };
        assert!(panel.handle_model_registry_actions(&mut cx, &actions, &mut backend, &s));
        assert!(
            backend.intents.iter().any(|i| matches!(
                i,
                dorobot_studio_core::api::Intent::Robotics(
                    dorobot_studio_core::api::robotics::RoboticsIntent::SaveSkill(sk)
                ) if sk.model.as_ref() == Some(&model_ref)
            )),
            "Expected SaveSkill intent for registered model"
        );
        let (lab, section, transferred_model) = tests_support_check_transfer().unwrap();
        assert_eq!(lab, Lab::Assembly);
        assert_eq!(section, Section::Skill);
        assert_eq!(transferred_model, Some(model_ref));
    }

    #[test]
    fn red_green_r10_model_row_uses_inline_checkbox_no_wrap() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Training)
        });
        let mut s = RoboticsSnapshot::default();
        let c = contract(ExampleProfile::Woodblock);
        let model_ref = ResourceRef { id: "m-r10-long-model-name-with-many-chars".into(), version: 1 };
        s.resources.models.insert(
            model_ref.key(),
            ModelRecord {
                meta: ResourceMeta { reference: model_ref.clone(), name: "Long Model".into(), description: String::new() },
                contract: c,
                path: std::path::PathBuf::from("/tmp/m-r10"),
                source_job: None,
                training_step: Some(100),
                provenance: json!({
                    "schema_version": crate::model_metadata::MODEL_REGISTRY_SCHEMA_V1,
                    "provider": "act",
                    "metrics": {"final_loss": 0.1234}
                }),
            },
        );
        panel.set_section_for_test(Section::Models);
        panel.build_for_test(&mut cx, &s);
        panel.sync_model_registry_ui(&mut cx, &s);

        assert_eq!(panel.model_registry_ui.row_check_btns.len(), 1);
        let (chk, _) = panel.model_registry_ui.row_check_btns[0].clone();
        assert!(
            chk.borrow::<CheckBox>().is_some(),
            "compare toggle must be a real CheckBox, not fake '[ ]' button"
        );
        let (sel_btn, _) = panel.model_registry_ui.row_select_btns[0].clone();
        assert!(!sel_btn.text().contains("[ ]") && !sel_btn.text().contains("[✓]"));
        assert!(
            sel_btn.text().chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() <= 35,
            "model row label must be truncated to <=35 display units: {}",
            sel_btn.text()
        );
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(chk.widget_uid(), CheckBoxAction::Change(true));
        });
        let mut backend = MockBackend::new();
        assert!(panel.handle_model_registry_actions(&mut cx, &actions, &mut backend, &s));
        assert!(panel.model_registry_ui.compare_keys.contains(&model_ref.key()));
    }
}
