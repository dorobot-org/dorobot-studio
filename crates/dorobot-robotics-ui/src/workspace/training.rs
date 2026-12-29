//! Training guidance is derived from saved resources and worker evidence only.
//! No simulation, dataset IO, model loading or background learner belongs here.
use super::*;

fn is_qualified_profile(profile: &str) -> bool {
    let exact = profile.trim();
    if exact.is_empty() || exact.starts_with("imported:") {
        return false;
    }
    if crate::unified_orchestration::dynamic_profile_spec(exact).is_some() {
        return true;
    }
    // Existing workbench adapter aliases remain available; worker readiness remains authoritative.
    matches!(
        exact,
        "g1u1-fixed-dex1-3cam"
            | "g1-23dof-rev-1-0-dex1-3cam-candidate-v1"
            | "dual-ur3-2f85-3cam"
            | "dual-ur3-hande-3cam-candidate-v1"
            | "zealot-g1-stand23"
            | "zealot-g1-walk23"
            | "zealot-g1-walk23-straight"
            | "so101_follower"
            | "so101"
            | "so100"
            | "adora_nano"
    )
}

fn known_adapter(profile: &str) -> bool {
    is_qualified_profile(profile)
}

fn latest_dataset_check<'a>(
    s: &'a RoboticsSnapshot,
    reference: &ResourceRef,
) -> Option<&'a JobRecord> {
    s.jobs
        .values()
        .filter(|job| {
            job.request.operation == JobOperation::ValidateDataset
                && job.request.dataset.as_ref() == Some(reference)
        })
        .max_by_key(|job| job.generation)
}

fn released_input(s: &RoboticsSnapshot, dataset: &DatasetRecord) -> bool {
    let check = latest_dataset_check(s, &dataset.meta.reference);
    if check.is_some_and(|job| {
        matches!(job.phase, JobPhase::Failed | JobPhase::Unavailable)
            || job.evidence["valid"] == false
    }) {
        return false;
    }
    if dataset.validation == "validated" {
        return true; // PublishDataset's immutable record marker; files are reverified by the worker.
    }
    // Imported training bundles keep their import marker. Raw Store.validate
    // reports have no release hash and must never promote raw captures here.
    check.is_some_and(|job| {
        job.phase == JobPhase::Completed
            && job.evidence["valid"] == true
            && job.evidence["release_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            && job.evidence["dataset_release_sha256"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
    })
}

impl RoboticsPanel {
    pub(super) fn build_training_workflow(&self, cx: &mut Cx, parent: &WidgetRef) {
        if self.section == Section::Models {
            let row = cx.with_vm(|vm| {
                let value = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    View{width:Fill height:Fit flow:Down spacing:6}
                });
                WidgetRef::script_from_value(vm, value)
            });
            let items = [
                ("exec_target_btn_local", "本地仿真", "Local Sim"),
                ("exec_target_btn_remote_sim", "外部 DSIM·Isaac", "Remote DSIM/Isaac"),
                ("exec_target_btn_real_vla", "实机 ARP+VLA", "Real ARP+VLA"),
                ("exec_target_btn_nexus", "Nexus 仿真推理", "Nexus Sim Rollout"),
            ];
            for (r_idx, chunk) in items.chunks(2).enumerate() {
                let sub = cx.with_vm(|vm| {
                    let value = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
                    });
                    WidgetRef::script_from_value(vm, value)
                });
                for (id, zh, en) in chunk {
                    let btn = cx.with_vm(|vm| {
                        let value = script_eval!(vm, {
                            use mod.prelude.widgets.* use mod.widgets.*
                            mod.widgets.robotics.Action{width:Fill height:30 min_height:30 padding:Inset{left:8 right:8 top:0 bottom:0}}
                        });
                        WidgetRef::script_from_value(vm, value)
                    });
                    btn.set_text(cx, self.tr(zh, en));
                    Self::append(cx, &sub, id, btn);
                }
                Self::append(cx, &row, &format!("exec_target_r{r_idx}"), sub);
            }
            Self::append(cx, parent, "exec_target_row", row);
            self.sync_exec_target_buttons(cx);
        }
        if self.lab != Lab::Training {
            return;
        }
        let widget = cx.with_vm(|vm| {
            let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Caption{width:Fill max_lines:3}});
            WidgetRef::script_from_value(vm, value)
        });
        Self::append(cx, parent, "robotics_training_workflow", widget);
    }

    pub(super) fn sync_exec_target_buttons(&self, cx: &mut Cx) {
        if self.section != Section::Models {
            return;
        }
        let active = self.exec_target_index.min(3);
        for (idx, path) in [
            ids!(exec_target_btn_local) as &[LiveId],
            ids!(exec_target_btn_remote_sim),
            ids!(exec_target_btn_real_vla),
            ids!(exec_target_btn_nexus),
        ]
        .into_iter()
        .enumerate()
        {
            let btn = self.root.widget(cx, path);
            if !btn.is_empty() {
                style::set_toggle_active(cx, &btn, idx == active);
            }
        }
    }

    pub(super) fn current_execution_target(&self) -> PolicyExecutionTarget {
        match crate::policy_rollout::target_from_picker_index(self.exec_target_index) {
            "remote_sim_protocol" => PolicyExecutionTarget::RemoteSimProtocol {
                protocol: RemoteSimProtocolKind::DsimTcp,
                control_endpoint: self.last_dsim_endpoint.clone(),
                data_endpoint: None,
            },
            "arp_live_robot" => PolicyExecutionTarget::ArpLiveRobot {
                robot_id: self.selected(Kind::Device).map(|r| r.id).unwrap_or_default(),
                arp_ws_url: String::new(),
                zenoh_endpoint: String::new(),
                vla_server_url: String::new(),
                c3_signoff_sha256: String::new(),
            },
            "nexus_rollout" => {
                let ckpt = self
                    .sim_vr_ui
                    .nexus_rollout_ckpt_input
                    .as_ref()
                    .map(|w| w.text().trim().to_string())
                    .unwrap_or_default();
                let steps = self
                    .sim_vr_ui
                    .nexus_rollout_steps_input
                    .as_ref()
                    .and_then(|w| w.text().trim().parse::<u64>().ok())
                    .unwrap_or(300);
                PolicyExecutionTarget::NexusRollout {
                    checkpoint: PathBuf::from(ckpt),
                    rollout_steps: steps,
                }
            }
            _ => PolicyExecutionTarget::LocalWorkbenchSim,
        }
    }

    pub(super) fn training_workflow_reason(
        &self,
        s: &RoboticsSnapshot,
        operation: JobOperation,
    ) -> Option<String> {
        use JobOperation::*;
        if self.lab != Lab::Training
            || !matches!(
                operation,
                LoadScene | Collect | TrainAct | TrainRl | LoadModel | TestModel | RunModel
            )
        {
            return None;
        }

        let task = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()));
        let scene = if operation == LoadScene {
            self.selected(Kind::Scene)
                .and_then(|r| s.resources.scenes.get(&r.key()))
        } else {
            let Some(task) = task else {
                return Some(
                    self.tr("请选择已保存的任务版本。", "Select a saved task version.")
                        .into(),
                );
            };
            if self.selected(Kind::Scene).as_ref() != Some(&task.scene) {
                return Some(self.tr("所选场景与任务绑定版本不一致；重新选择任务可恢复绑定。", "Selected scene differs from the task's saved scene. Reselect the task to restore its binding.").into());
            }
            s.resources.scenes.get(&task.scene.key())
        };
        let Some(scene) = scene else {
            return Some(
                self.tr(
                    "任务场景版本不可用，请先选择或保存场景。",
                    "Scene version is unavailable. Select or save a scene first.",
                )
                .into(),
            );
        };
        if !known_adapter(&scene.contract.robot_profile) {
            return Some(self.tr("所选本体尚未适配仿真、采集和训练；可在机器人管理中预览，不会自动改用 G1。", "This robot has no qualified simulation, capture or training adapter. Preview it in Robots; it will not fall back to G1.").into());
        }
        let Some(device) = s.resources.devices.get(&scene.principal_device.key()) else {
            return Some(
                self.tr(
                    "场景绑定的主机器人版本不可用，请在机器人管理中检查。",
                    "The scene's principal robot version is unavailable. Check it in Robots.",
                )
                .into(),
            );
        };
        if operation != LoadScene
            && self.selected(Kind::Device).as_ref() != Some(&scene.principal_device)
        {
            return Some(self.tr("每个任务只使用场景绑定的一个主机器人；当前机器人选择不一致。", "Each task uses its scene's single principal robot. The selected robot differs.").into());
        }
        let mut differences = scene.contract.incompatibilities(&device.contract);
        if operation != LoadScene {
            differences.extend(task.unwrap().contract.incompatibilities(&scene.contract));
        }
        if !differences.is_empty() {
            return Some(format!(
                "{}: {}",
                self.tr(
                    "任务 / 场景 / 机器人合同不兼容",
                    "Task / scene / robot contracts differ"
                ),
                differences.join(", ")
            ));
        }
        if operation == Collect {
            if let Some(t) = task {
                let eff = self.effective_task_state(s, t);
                if let Err(err) = crate::task_lifecycle::can_start_capture(eff) {
                    return Some(err);
                }
            }
            if !self
                .parse::<u64>("episodes")
                .ok()
                .is_some_and(|n| (1..=100000).contains(&n))
            {
                return Some(
                    self.tr(
                        "采集片段目标须为 1–100000 的整数。",
                        "Capture episode target must be an integer in 1–100000.",
                    )
                    .into(),
                );
            }
        }
        if operation == TrainAct {
            let Some(dataset) = self
                .selected(Kind::Dataset)
                .and_then(|r| s.resources.datasets.get(&r.key()))
            else {
                return Some(self.tr("请选择已发布的数据版本，或先校验导入的训练包。", "Select a published dataset version, or validate an imported training bundle first.").into());
            };
            if Some(&dataset.task) != self.selections.get(&Kind::Task) {
                return Some(
                    self.tr(
                        "数据绑定的任务版本与当前选择不一致。",
                        "Dataset task version differs from the selected task.",
                    )
                    .into(),
                );
            }
            if !dataset
                .contract
                .incompatibilities(&task.unwrap().contract)
                .is_empty()
            {
                return Some(
                    self.tr(
                        "数据与任务的机器人、动作、观测或物理合同不兼容。",
                        "Dataset and task robot, action, observation or physics contracts differ.",
                    )
                    .into(),
                );
            }
            if !released_input(s, dataset) {
                return Some(self.tr("原始采集不能直接训练。请在“数据”页校验、审阅并发布，再选择新发布版本；导入训练包须先校验通过。", "Raw captures cannot train directly. Validate, review and publish in Data, then select the new release. Imported training bundles must pass validation first.").into());
            }
            if !self
                .parse::<u64>("steps")
                .ok()
                .is_some_and(|n| (1..=1000000).contains(&n))
            {
                return Some(
                    self.tr(
                        "新增优化器更新数须为 1–1000000 的整数。",
                        "Additional optimizer updates must be an integer in 1–1000000.",
                    )
                    .into(),
                );
            }
            if !self
                .parse::<u64>("seed")
                .ok()
                .is_some_and(|n| n <= u32::MAX as u64)
            {
                return Some(
                    self.tr(
                        "种子须为 0–4294967295 的整数。",
                        "Seed must be an integer in 0–4294967295.",
                    )
                    .into(),
                );
            }
            if !matches!(
                self.input("device").as_str(),
                "auto" | "cpu" | "cuda" | "mps"
            ) {
                return Some(self.tr("ACT 设备须为 auto / cpu / cuda / mps；实际可用性由运行端检查。", "ACT device must be auto / cpu / cuda / mps. The worker checks availability.").into());
            }
        }
        if operation == TrainRl {
            let task = task.unwrap();
            if !matches!(
                task.contract.robot_profile.as_str(),
                "zealot-g1-stand23" | "zealot-g1-walk23" | "zealot-g1-walk23-straight"
            ) {
                return Some(self.tr("RL 需选择已接入的浮动基座站立 / 行走任务，不能把其他本体自动当作 G1。", "RL requires an adapted floating-base standing / walking task; another robot cannot be treated as G1.").into());
            }
            if task.configuration["profile"].as_str() != Some(task.contract.robot_profile.as_str())
            {
                return Some(self.tr("RL 任务配方 profile 与机器人合同不一致；请保存明确匹配的任务版本。", "RL recipe profile differs from the robot contract. Save an explicitly matching task version.").into());
            }
        }
        None
    }

    fn training_job_line(&self, job: Option<&JobRecord>, outcome: bool) -> String {
        let Some(job) = job else {
            return self
                .tr("尚无当前版本作业", "No job for current versions")
                .into();
        };
        let phase = match job.phase {
            JobPhase::Queued => self.tr("排队", "Queued"),
            JobPhase::Starting => self.tr("启动中", "Starting"),
            JobPhase::Running => self.tr("运行中", "Running"),
            JobPhase::Cancelling => self.tr("取消中", "Cancelling"),
            JobPhase::Completed => self.tr("作业完成", "Job completed"),
            JobPhase::Failed => self.tr("失败", "Failed"),
            JobPhase::Cancelled => self.tr("已取消", "Cancelled"),
            JobPhase::Unavailable => self.tr("运行端不可用", "Runtime unavailable"),
        };
        let result = if outcome {
            match job.success {
                Some(true) => self.tr("观测通过", "Observed pass"),
                Some(false) => self.tr("观测未通过", "Observed failure"),
                None => self.tr("任务结果未评估", "Task outcome unassessed"),
            }
        } else {
            self.tr("质量待测试", "Quality requires testing")
        };
        let progress = job
            .progress
            .filter(|v| v.is_finite())
            .map(|v| format!(" {:.0}%", v.clamp(0., 1.) * 100.))
            .unwrap_or_default();
        let failure = if matches!(
            job.phase,
            JobPhase::Failed | JobPhase::Unavailable | JobPhase::Cancelled
        ) && !job.message.is_empty()
        {
            format!(" · {}", job.message)
        } else {
            String::new()
        };
        format!("{phase}{progress} · {result} · {}{failure}", job.id)
    }

    pub(super) fn training_workflow_text(&self, s: &RoboticsSnapshot) -> String {
        let task_ref = self.selected(Kind::Task);
        let task = task_ref
            .as_ref()
            .and_then(|r| s.resources.tasks.get(&r.key()));
        let Some(task) = task else {
            return self.tr("训练流程：先创建或选择任务版本。\n木块：任务 → 加载场景 / 采集 → 数据检查 / 发布 → ACT → 模型加载 → 测试 / 运行。\nRL：站立 / 行走任务 → 训练 → 固定模型 → 测试 / 运行。", "Training flow: create or select a saved task first.\nWoodblock: task → scene / capture → check / publish data → ACT → load model → test / run.\nRL: standing / walking task → train → fixed model → test / run.").into();
        };
        let scene_ref = self.selected(Kind::Scene);
        let dataset_ref = self.selected(Kind::Dataset);
        let model_ref = self.selected(Kind::Model);
        let dataset = dataset_ref
            .as_ref()
            .and_then(|r| s.resources.datasets.get(&r.key()));
        let latest = |operation| {
            s.jobs
                .values()
                .filter(|job| {
                    job.request.operation == operation
                        && job.request.task == task_ref
                        && (operation != JobOperation::TrainAct
                            || job.request.dataset == dataset_ref)
                        && (!matches!(operation, JobOperation::RunModel | JobOperation::TestModel)
                            || (job.request.model == model_ref && job.request.scene == scene_ref))
                })
                .max_by_key(|job| job.generation)
        };
        let rl = task.contract.base_mode == BaseMode::Floating;
        let mut lines = vec![format!(
            "{}: {} · {}",
            self.tr("当前任务", "Current task"),
            task.meta.reference.key(),
            task.contract.robot_profile
        )];
        lines.push(format!(
            "{}: {}",
            self.tr("场景", "Scene"),
            if scene_ref.as_ref() == s.loaded_scene.as_ref() && scene_ref.is_some() {
                self.tr("所选版本已加载", "Selected version loaded")
            } else {
                self.tr("所选版本未加载", "Selected version not loaded")
            }
        ));
        if !rl {
            lines.push(format!(
                "{}: {}",
                self.tr("采集", "Capture"),
                self.training_job_line(latest(JobOperation::Collect), true)
            ));
            lines.push(format!("{}: {}", self.tr("数据", "Data"), dataset.map(|d| {
                format!("{} · {} {} · {}", d.meta.reference.key(), d.episodes, self.tr("片段", "episodes"),
                    if released_input(s, d) { self.tr("发布标记 / 校验已确认；训练时仍核验文件", "Release marker / validation confirmed; files reverified before training") }
                    else { self.tr("尚未确认发布版本；先检查 / 审阅 / 发布", "No confirmed release; check / review / publish first") })
            }).unwrap_or_else(|| self.tr("请选择采集数据或导入训练包", "Select capture data or an imported training bundle").into())));
            if let Some(check) = dataset_ref
                .as_ref()
                .and_then(|r| latest_dataset_check(s, r))
            {
                let result = match check.evidence["valid"].as_bool() {
                    Some(true) if check.phase == JobPhase::Completed => {
                        self.tr("校验通过", "Validation passed")
                    }
                    Some(false) => self.tr("校验未通过", "Validation failed"),
                    _ => self.tr("尚无通过证据", "No passing evidence yet"),
                };
                lines.push(format!(
                    "{}: {result} · {}",
                    self.tr("最近数据检查", "Latest data check"),
                    self.training_job_line(Some(check), true)
                ));
            }
        }
        lines.push(format!(
            "{}: {}",
            if rl { "RL" } else { "ACT" },
            self.training_job_line(
                latest(if rl {
                    JobOperation::TrainRl
                } else {
                    JobOperation::TrainAct
                }),
                false
            )
        ));
        lines.push(format!(
            "{}: {}",
            self.tr("模型", "Model"),
            model_ref
                .as_ref()
                .filter(|r| s.resources.models.contains_key(&r.key()))
                .map(|r| format!(
                    "{} · {}",
                    r.key(),
                    if s.loaded_models.contains(r) {
                        self.tr("已加载", "Loaded")
                    } else {
                        self.tr("未加载", "Not loaded")
                    }
                ))
                .unwrap_or_else(|| self
                    .tr(
                        "请选择实际产出或导入的固定模型版本",
                        "Select a produced or imported fixed model version"
                    )
                    .into())
        ));
        lines.push(format!(
            "{}: {}",
            self.tr("测试", "Test"),
            self.training_job_line(latest(JobOperation::TestModel), true)
        ));
        lines.push(format!(
            "{}: {}",
            self.tr("运行", "Run"),
            self.training_job_line(latest(JobOperation::RunModel), true)
        ));
        let operation = match self.section {
            Section::Capture => Some(JobOperation::Collect),
            Section::Train => Some(JobOperation::TrainAct),
            Section::Rl => Some(JobOperation::TrainRl),
            Section::Models => Some(JobOperation::TestModel),
            _ => None,
        };
        if let Some(reason) = operation.and_then(|op| self.job_reason(s, op)) {
            lines.push(format!(
                "{}: {reason}",
                self.tr("当前前置条件", "Current prerequisite")
            ));
        }
        if self.section == Section::Models {
            let target = self.current_execution_target();
            let proto_label =
                crate::policy_rollout::describe_remote_sim_protocol(RemoteSimProtocolKind::DsimTcp);
            let target_line = if let Some(model) = model_ref
                .as_ref()
                .and_then(|r| s.resources.models.get(&r.key()))
            {
                match crate::policy_rollout::validate_model_for_target(model, &target) {
                    Ok(plan) => format!(
                        "{} ({proto_label}): {}",
                        self.tr("执行目标", "Execution target"),
                        plan.evidence_grade.as_str()
                    ),
                    Err(err) => {
                        let gate = if self.exec_target_index == 2 {
                            " [WAIT_DEVICE]"
                        } else {
                            ""
                        };
                        format!(
                            "{} ({proto_label}){gate}: {err}",
                            self.tr("执行目标受阻", "Execution target blocked")
                        )
                    }
                }
            } else {
                let gate = if self.exec_target_index == 2 {
                    " · WAIT_DEVICE"
                } else {
                    ""
                };
                format!(
                    "{}: {} ({proto_label}){gate}",
                    self.tr("执行目标", "Execution target"),
                    crate::policy_rollout::target_from_picker_index(self.exec_target_index)
                )
            };
            lines.push(target_line);
        }
        lines.join("\n")
    }

    pub(super) fn sync_training_workflow(&self, cx: &mut Cx, s: &RoboticsSnapshot) {
        self.sync_exec_target_buttons(cx);
        if self.lab != Lab::Training {
            return;
        }
        let task = self
            .selected(Kind::Task)
            .and_then(|r| s.resources.tasks.get(&r.key()));
        let summary = if let Some(task) = task {
            let operation = match self.section {
                Section::Capture => Some(JobOperation::Collect),
                Section::Train => Some(JobOperation::TrainAct),
                Section::Rl => Some(JobOperation::TrainRl),
                _ => None,
            };
            let status = operation
                .and_then(|op| self.job_reason(s, op))
                .unwrap_or_else(|| {
                    self.tr(
                        "按当前步骤显式操作；后台作业切页后继续。",
                        "Use the current step; background jobs continue across pages.",
                    )
                    .into()
                });
            format!(
                "{} · {}\n{}",
                self.section.title(self.en),
                task.meta.name,
                status
            )
        } else {
            self.tr(
                "请选择适配当前流程的任务版本。",
                "Select a task version adapted to this workflow.",
            )
            .into()
        };
        let hide_empty_legacy = matches!(
            self.section,
            Section::Capture | Section::Train | Section::Orchestration
        ) && task.is_none();
        let wf = self.root.widget(cx, ids!(robotics_training_workflow));
        wf.set_visible(cx, !hide_empty_legacy);
        if !hide_empty_legacy {
            self.root
                .label(cx, ids!(robotics_training_workflow))
                .set_text(cx, &summary);
        }
        self.root
            .label(cx, ids!(robotics_training_workflow_details))
            .set_text(cx, &self.training_workflow_text(s));
        self.sync_exec_target_buttons(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(profile: ExampleProfile, section: Section) -> (Cx, RoboticsPanel, RoboticsSnapshot) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Training)
        });
        let mut s = RoboticsSnapshot {
            worker_available: true,
            ..Default::default()
        };
        let (device, scene, task) = crate::presets::example(&s.resources, profile);
        s.resources
            .devices
            .insert(device.meta.reference.key(), device);
        s.resources.scenes.insert(scene.meta.reference.key(), scene);
        panel.select(Kind::Task, task.meta.reference.clone(), &s);
        s.resources.tasks.insert(task.meta.reference.key(), task);
        // Select after insertion so task selection follows its pinned scene/device.
        panel.select(
            Kind::Task,
            s.resources
                .tasks
                .values()
                .next()
                .unwrap()
                .meta
                .reference
                .clone(),
            &s,
        );
        panel.section = section;
        panel.build(&mut cx, &s);
        (cx, panel, s)
    }

    fn dataset(
        panel: &mut RoboticsPanel,
        s: &mut RoboticsSnapshot,
        validation: &str,
    ) -> ResourceRef {
        let task = &s.resources.tasks[&panel.selected(Kind::Task).unwrap().key()];
        let reference = ResourceRef {
            id: "fixture-release".into(),
            version: 1,
        };
        s.resources.datasets.insert(
            reference.key(),
            DatasetRecord {
                meta: ResourceMeta {
                    reference: reference.clone(),
                    ..Default::default()
                },
                task: task.meta.reference.clone(),
                contract: task.contract.clone(),
                path: PathBuf::from("C:/fixture/no-io"),
                episodes: 5,
                validation: validation.into(),
            },
        );
        panel.select(Kind::Dataset, reference.clone(), s);
        reference
    }

    fn job(panel: &RoboticsPanel, operation: JobOperation, generation: u64) -> JobRecord {
        JobRecord {
            id: format!("fixture-{generation}"),
            generation,
            request: panel.request(operation),
            phase: JobPhase::Completed,
            progress: Some(1.),
            message: "Fixture report".into(),
            log_path: None,
            success: None,
            evidence: json!({}),
        }
    }

    #[test]
    fn raw_validation_is_not_a_release_and_latest_import_check_must_pass() {
        let (_cx, mut panel, mut s) = setup(ExampleProfile::Woodblock, Section::Train);
        let reference = dataset(&mut panel, &mut s, "not_validated");
        let record = &s.resources.datasets[&reference.key()];
        assert!(!released_input(&s, record));
        let mut check = job(&panel, JobOperation::ValidateDataset, 1);
        check.evidence = json!({"valid":true,"episodes":[],"release_id":null});
        s.jobs.insert(check.id.clone(), check.clone());
        assert!(!released_input(&s, &s.resources.datasets[&reference.key()]));
        check.evidence =
            json!({"valid":true,"release_id":"release","dataset_release_sha256":"hash"});
        s.jobs.insert(check.id.clone(), check);
        assert!(released_input(&s, &s.resources.datasets[&reference.key()]));
        let mut failed = job(&panel, JobOperation::ValidateDataset, 2);
        failed.phase = JobPhase::Failed;
        failed.evidence = json!({"valid":false});
        s.jobs.insert(failed.id.clone(), failed);
        assert!(!released_input(&s, &s.resources.datasets[&reference.key()]));
    }

    #[test]
    fn published_marker_allows_worker_verification_without_simulation_load() {
        let (_cx, mut panel, mut s) = setup(ExampleProfile::Woodblock, Section::Train);
        dataset(&mut panel, &mut s, "validated");
        assert!(s.loaded_scene.is_none());
        assert!(panel.job_reason(&s, JobOperation::TrainAct).is_none());
        s.resources.datasets.values_mut().next().unwrap().validation = "unvalidated".into();
        assert!(panel
            .job_reason(&s, JobOperation::TrainAct)
            .unwrap()
            .contains("发布"));
    }

    #[test]
    fn act_parameter_feedback_uses_existing_worker_limits() {
        let (mut cx, mut panel, mut s) = setup(ExampleProfile::Woodblock, Section::Train);
        dataset(&mut panel, &mut s, "validated");
        for (key, bad, good) in [
            ("steps", "0", "1000"),
            ("seed", "4294967296", "1"),
            ("device", "vulkan", "cpu"),
        ] {
            panel.set_field(&mut cx, key, bad);
            assert!(
                panel
                    .training_workflow_reason(&s, JobOperation::TrainAct)
                    .is_some(),
                "{key}"
            );
            panel.set_field(&mut cx, key, good);
            assert!(
                panel
                    .training_workflow_reason(&s, JobOperation::TrainAct)
                    .is_none(),
                "{key}"
            );
        }
    }

    #[test]
    fn task_pins_one_scene_and_robot_and_unknown_robot_never_falls_back() {
        let (_cx, mut panel, mut s) = setup(ExampleProfile::Woodblock, Section::Capture);
        s.loaded_scene = panel.selected(Kind::Scene);
        assert!(panel.job_reason(&s, JobOperation::Collect).is_none());
        let original = panel.selected(Kind::Device).unwrap();
        panel.selections.insert(
            Kind::Device,
            ResourceRef {
                id: "other".into(),
                version: 1,
            },
        );
        assert!(panel
            .job_reason(&s, JobOperation::Collect)
            .unwrap()
            .contains("主机器人"));
        panel.selections.insert(Kind::Device, original);
        for profile in ["imported:fixture", "g1", "unknown-manipulator"] {
            s.resources
                .scenes
                .values_mut()
                .next()
                .unwrap()
                .contract
                .robot_profile = profile.into();
            assert!(panel
                .job_reason(&s, JobOperation::Collect)
                .unwrap()
                .contains("尚未适配"));
        }
    }

    #[test]
    fn preserved_adapters_and_rl_recipe_do_not_choose_a_fallback() {
        for name in [
            "g1u1-fixed-dex1-3cam",
            "dual-ur3-hande-3cam-candidate-v1",
            "zealot-g1-walk23-straight",
        ] {
            assert!(known_adapter(name));
        }
        for profile in [ExampleProfile::Stand, ExampleProfile::Walk] {
            let (_cx, panel, mut s) = setup(profile, Section::Rl);
            assert!(panel.job_reason(&s, JobOperation::TrainRl).is_none());
            s.resources
                .tasks
                .values_mut()
                .next()
                .unwrap()
                .configuration
                .as_object_mut()
                .unwrap()
                .remove("profile");
            assert!(panel
                .job_reason(&s, JobOperation::TrainRl)
                .unwrap()
                .contains("profile"));
        }
    }

    #[test]
    fn workflow_never_calls_completed_training_a_pass_and_shows_failure() {
        let (_cx, mut panel, mut s) = setup(ExampleProfile::Woodblock, Section::Train);
        dataset(&mut panel, &mut s, "validated");
        let train = job(&panel, JobOperation::TrainAct, 1);
        s.jobs.insert(train.id.clone(), train);
        let text = panel.training_workflow_text(&s);
        assert!(text.contains("质量待测试"));
        assert!(!text.contains("观测通过"));
        let mut failure = job(&panel, JobOperation::TrainAct, 2);
        failure.phase = JobPhase::Failed;
        failure.message = "Requested ACT device is unavailable: cuda".into();
        s.jobs.insert(failure.id.clone(), failure);
        assert!(panel
            .training_workflow_text(&s)
            .contains("Requested ACT device is unavailable"));
        panel.en = true;
        assert!(panel
            .training_workflow_text(&s)
            .contains("Quality requires testing"));
    }

    #[test]
    fn model_tests_use_actual_outcome_and_exact_selected_model_versions() {
        let (_cx, panel, mut s) = setup(ExampleProfile::Woodblock, Section::Models);
        let mut test = job(&panel, JobOperation::TestModel, 1);
        test.success = None;
        s.jobs.insert(test.id.clone(), test.clone());
        assert!(panel.training_workflow_text(&s).contains("任务结果未评估"));
        test.success = Some(false);
        s.jobs.insert(test.id.clone(), test.clone());
        assert!(panel.training_workflow_text(&s).contains("观测未通过"));
        test.success = Some(true);
        test.request.model = Some(ResourceRef {
            id: "other-model".into(),
            version: 1,
        });
        s.jobs.insert(test.id.clone(), test);
        assert!(!panel.training_workflow_text(&s).contains("观测通过"));
    }

    #[test]
    fn guidance_builds_in_both_languages_and_themes_without_script_errors() {
        let (mut cx, mut panel, s) = setup(ExampleProfile::Woodblock, Section::Capture);
        for en in [false, true] {
            for dark in [false, true] {
                panel.en = en;
                for section in [
                    Section::Task,
                    Section::Capture,
                    Section::Data,
                    Section::Train,
                    Section::Models,
                    Section::Rl,
                ] {
                    panel.section = section;
                    panel.build(&mut cx, &s);
                    panel.sync_training_workflow(&mut cx, &s);
                    style::apply_theme(&mut cx, &panel.root, !dark);
                    assert!(!panel
                        .root
                        .label(&mut cx, ids!(robotics_training_workflow))
                        .text()
                        .is_empty());
                    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
                }
            }
        }
    }
}
