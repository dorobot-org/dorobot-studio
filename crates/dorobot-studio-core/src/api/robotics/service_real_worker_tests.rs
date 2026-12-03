//! Explicit native integration only: never launches a worker in the default test suite.
use super::*;
use std::{
    fs,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

struct Observations {
    file: fs::File,
    revision: u64,
    locked_jobs: std::collections::BTreeSet<String>,
}
impl Observations {
    fn record(&mut self, state: &RoboticsSnapshot) {
        self.locked_jobs
            .extend(state.controller_owners.values().cloned());
        if state.revision == self.revision {
            return;
        }
        self.revision = state.revision;
        let jobs: Vec<_> = state
            .jobs
            .values()
            .map(|job| {
                serde_json::json!({
                    "id":job.id,"generation":job.generation,"operation":job.request.operation,
                    "phase":job.phase,"success":job.success,"message":job.message
                })
            })
            .collect();
        serde_json::to_writer(&mut self.file, &serde_json::json!({
            "revision":state.revision,"status":state.status,"jobs":jobs,
            "controller_owners":state.controller_owners,"loaded_scene":state.loaded_scene,
            "loaded_skills":state.loaded_skills,
            "frame":state.latest_frame.as_ref().map(|frame|serde_json::json!({
                "job_id":frame.job_id,"simulated_s":frame.simulated_s,
                "phase":frame.scene["snapshot"]["phase"],"native_pid":frame.scene["snapshot"]["pid"]
            }))
        })).unwrap();
        self.file.write_all(b"\n").unwrap();
        self.file.flush().unwrap();
    }
}

fn poll_until<F: Fn(&RoboticsSnapshot) -> bool>(
    service: &mut RoboticsService,
    deadline: Instant,
    observations: &mut Observations,
    stage: &str,
    condition: F,
) {
    loop {
        service.poll();
        observations.record(&service.state);
        if condition(&service.state) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{stage}: deadline; status={}; jobs={:?}",
            service.state.status,
            service.state.jobs
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_job(
    service: &mut RoboticsService,
    request: JobRequest,
    deadline: Instant,
    observations: &mut Observations,
) -> JobRecord {
    let prior = service
        .state
        .jobs
        .values()
        .map(|job| job.generation)
        .max()
        .unwrap_or(0);
    service.dispatch(RoboticsIntent::SubmitJob(request));
    poll_until(service, deadline, observations, "job terminal", |state| {
        state
            .jobs
            .values()
            .any(|job| job.generation > prior && job.phase.terminal())
    });
    let job = service
        .state
        .jobs
        .values()
        .max_by_key(|job| job.generation)
        .unwrap()
        .clone();
    assert!(job.generation > prior);
    assert_eq!(
        job.phase,
        JobPhase::Completed,
        "{}: {}",
        job.id,
        job.message
    );
    assert!(
        !service
            .state
            .controller_owners
            .values()
            .any(|owner| owner == &job.id),
        "Terminal job retained a controller lock"
    );
    job
}

struct TraceEnvironment(Option<std::ffi::OsString>);
impl Drop for TraceEnvironment {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            std::env::set_var("DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT", previous);
        } else {
            std::env::remove_var("DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT");
        }
    }
}

/// Explicit command (single GPU owner; no app or other native test concurrently):
/// mise exec -- cargo test --locked --offline -p dorobot-studio-core --lib
/// api::robotics::service::real_worker_tests::real_service_canonical_worker_home_sequence
/// -- --ignored --exact --test-threads=1 --nocapture
#[test]
#[ignore = "Explicit native/GPU Core -> real Supervisor -> canonical worker integration; run alone with --ignored --test-threads=1"]
fn real_service_canonical_worker_home_sequence() {
    let began = Instant::now();
    let deadline = began + Duration::from_secs(90);
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(project.is_absolute());
    let evidence_root =
        project.join("tmp/robotics/migration-verification-20261201/core-real-worker");
    fs::create_dir_all(&evidence_root).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(&evidence_root)
        .unwrap()
        .keep();
    let data_root = directory.join("data");
    let trace_root = directory.join("native-exits");
    fs::create_dir_all(&data_root).unwrap();
    fs::create_dir_all(&trace_root).unwrap();
    assert!(data_root.starts_with(&evidence_root));
    let _trace_environment =
        TraceEnvironment(std::env::var_os("DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT"));
    std::env::set_var("DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT", &trace_root);
    // Same project venv and absolute canonical worker used by RuntimeConfig/App.
    let config = RuntimeConfig {
        project_root: project.clone(),
        data_root: data_root.clone(),
        worker_root: project.clone(),
        worker_program: Some(project.join(if cfg!(windows) {
            ".venv-robotics/Scripts/python.exe"
        } else {
            ".venv-robotics/bin/python"
        })),
        worker_args: vec![project
            .join("tools/studio_robotics_worker.py")
            .to_string_lossy()
            .into_owned()],
        shutdown_grace_s: 20,
        ..RuntimeConfig::default()
    };
    assert!(worker_configured(&config));
    fs::write(
        directory.join("runtime-config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    let mut observations = Observations {
        file: fs::File::create(directory.join("observations.jsonl")).unwrap(),
        revision: u64::MAX,
        locked_jobs: Default::default(),
    };
    let mut service = RoboticsService::new(config.clone());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        poll_until(
            &mut service,
            deadline,
            &mut observations,
            "service ready",
            |s| s.worker_available,
        );
        let meta = |id: &str| ResourceMeta {
            reference: ResourceRef {
                id: id.into(),
                version: 1,
            },
            name: id.into(),
            description: "Explicit real Core bridge integration".into(),
        };
        let contract = RobotContract {
            robot_profile: "g1-23dof-rev-1-0-dex1-3cam-candidate-v1".into(),
            base_mode: BaseMode::Fixed,
            action_schema: "g1-23.custom-dex1.actions12.v1".into(),
            observation_schema: "g1-23.custom-dex1.state12-rgb3.v1".into(),
            physics_profile: "dimforge.nexus-0.7.0.position-slew.fixed.dt0025".into(),
            sensor_profile: "nexus-balanced-rgbd-v3".into(),
        };
        let device = meta("core-real-device");
        let scene = meta("core-real-scene");
        let task = meta("core-real-home");
        let skill = meta("core-real-home-skill");
        let sequence = meta("core-real-two-home");
        service.dispatch(RoboticsIntent::SaveDevice(DeviceDefinition {
            meta: device.clone(),
            contract: contract.clone(),
            configuration: serde_json::json!({}),
            readiness: "simulation".into(),
        }));
        service.dispatch(RoboticsIntent::SaveScene(SceneDefinition{meta:scene.clone(),principal_device:device.reference.clone(),contract:contract.clone(),
            layout:serde_json::json!({"environment_id":"g1-nearbench-blocks","observation_profile_id":"nexus-balanced-rgbd-v3"}),props:serde_json::json!([])}));
        service.dispatch(RoboticsIntent::SaveTask(TaskDefinition{meta:task.clone(),scene:scene.reference.clone(),contract:contract.clone(),
            call_schema:serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),conditions:SuccessConditions::default(),
            configuration:serde_json::json!({"instruction":"Return the simulated robot joints to their configured Home positions.","native_operation":"home"})}));
        service.dispatch(RoboticsIntent::SaveSkill(SkillInstance {
            meta: skill.clone(),
            definition: ResourceRef {
                id: format!("task.{}", task.reference.id),
                version: 1,
            },
            device: device.reference.clone(),
            model: None,
            enabled: true,
            arguments: serde_json::json!({}),
        }));
        let parameters =
            serde_json::json!({"timeout_sim_s":30,"retry_limit":0,"cancel_propagates":true});
        service.dispatch(RoboticsIntent::SaveOrchestration(OrchestrationDefinition {
            meta: sequence.clone(),
            steps: (0..2)
                .map(|_| OrchestrationStep {
                    skill: skill.reference.clone(),
                    arguments: serde_json::json!({}),
                    simulation_stub: false,
                })
                .collect(),
            parameters: parameters.clone(),
        }));
        poll_until(
            &mut service,
            deadline,
            &mut observations,
            "resources persisted",
            |s| {
                s.resources
                    .orchestrations
                    .contains_key(&sequence.reference.key())
            },
        );
        let persisted: RoboticsSnapshot =
            serde_json::from_slice(&fs::read(data_root.join("state.json")).unwrap()).unwrap();
        assert!(persisted
            .resources
            .devices
            .contains_key(&device.reference.key()));
        assert!(persisted
            .resources
            .tasks
            .contains_key(&task.reference.key()));
        assert!(persisted
            .resources
            .skill_instances
            .contains_key(&skill.reference.key()));
        assert!(persisted
            .resources
            .orchestrations
            .contains_key(&sequence.reference.key()));
        let base = JobRequest {
            operation: JobOperation::LoadScene,
            task: None,
            scene: Some(scene.reference.clone()),
            model: None,
            dataset: None,
            skill: None,
            orchestration: None,
            robot_id: None,
            parameters: serde_json::json!({}),
            agent: None,
        };
        let loaded = run_job(&mut service, base.clone(), deadline, &mut observations);
        assert!(
            loaded.success.is_none(),
            "Scene ACK cannot imply business success"
        );
        poll_until(
            &mut service,
            deadline,
            &mut observations,
            "live scene frame",
            |s| s.loaded_scene.as_ref() == Some(&scene.reference) && s.latest_frame.is_some(),
        );
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let resident: Value =
                serde_json::from_slice(&fs::read(data_root.join("worker-status.json")).unwrap())
                    .unwrap();
            let pid = resident["pid"].as_u64().unwrap();
            let query=format!("$runtime = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}'; $launcher = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $runtime.ParentProcessId); @($runtime,$launcher) | Select-Object ProcessId,ParentProcessId,ExecutablePath,CommandLine | ConvertTo-Json -Compress");
            let output = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &query])
                .creation_flags(0x08000000)
                .output()
                .unwrap();
            assert!(output.status.success());
            fs::write(directory.join("process-identities.json"), output.stdout).unwrap();
        }
        let mut load_skill = base.clone();
        load_skill.operation = JobOperation::LoadSkill;
        load_skill.skill = Some(skill.reference.clone());
        run_job(&mut service, load_skill, deadline, &mut observations);
        assert!(service
            .state
            .loaded_skills
            .contains_key(&skill.reference.key()));
        let mut validation = base.clone();
        validation.operation = JobOperation::ValidateOrchestration;
        validation.orchestration = Some(sequence.reference.clone());
        validation.parameters = parameters.clone();
        let validated = run_job(&mut service, validation, deadline, &mut observations);
        assert_eq!(validated.evidence["validation"]["valid"], true);
        let validation_id = validated.evidence["validation"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(service.state.validations.contains_key(&validation_id));
        let mut run = base;
        run.operation = JobOperation::RunOrchestration;
        run.orchestration = Some(sequence.reference.clone());
        run.parameters = parameters;
        run.parameters["validation_id"] = serde_json::json!(validation_id);
        let executed = run_job(&mut service, run, deadline, &mut observations);
        assert_eq!(executed.success, Some(true));
        assert!(
            observations.locked_jobs.contains(&executed.id),
            "Real execution never exposed controller ownership"
        );
        let steps = executed.evidence["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 2);
        assert!(steps.iter().all(
            |step| step["success"] == true && step["evidence"]["assessment"]["success"] == true
        ));
        let first = steps[0]["evidence"]["sim_time"].as_f64().unwrap();
        let second = steps[1]["evidence"]["sim_time"].as_f64().unwrap();
        assert!(
            second > first,
            "A later Home reused the prior completion snapshot"
        );
        assert!(service.state.controller_owners.is_empty());
        fs::write(
            directory.join("before-shutdown.json"),
            serde_json::to_vec_pretty(&service.state).unwrap(),
        )
        .unwrap();
    }));
    service.shutdown();
    observations.record(&service.state);
    let status: Value = fs::read(data_root.join("worker-status.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let native_exits: Vec<Value> = fs::read_dir(&trace_root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with("-exited.json"))
        .map(|e| serde_json::from_slice(&fs::read(e.path()).unwrap()).unwrap())
        .collect();
    let sensor_exit_failure = native_exits
        .iter()
        .any(|trace| trace["owner_thread"] == "MainThread" && trace["exit_code"] != 0);
    let sensor_started = fs::read_dir(&trace_root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with("-started.json"))
        .any(|e| {
            serde_json::from_slice::<Value>(&fs::read(e.path()).unwrap()).unwrap()["owner_thread"]
                == "MainThread"
        });
    let shutdown_confirmed = status["phase"] == "stopped"
        && service.state.controller_owners.is_empty()
        && !service.state.status.contains("unconfirmed");
    let receipt = serde_json::json!({"scope":"RoboticsService::new/dispatch/poll -> real Supervisor -> canonical worker -> real two-Home sequence; no UI/ACT/LLM",
        "passed":outcome.is_ok() && shutdown_confirmed && began.elapsed().as_secs_f64()<=120.,"service_flow_passed":outcome.is_ok(),
        "shutdown_confirmed":shutdown_confirmed,"worker_status":status,"runtime_config":config,
        "state":service.state,"observed_controller_job_ids":observations.locked_jobs,"elapsed_seconds":began.elapsed().as_secs_f64(),
        "native_exits":native_exits,"sensor_started":sensor_started,"sensor_normal_shutdown_passed":sensor_started.then_some(!sensor_exit_failure),
        "sensor_note":"No sensor-start trace means not exercised, not passed. The known sensor C0000005 remains a separately recorded failure."});
    fs::write(
        directory.join("receipt.json"),
        serde_json::to_vec_pretty(&receipt).unwrap(),
    )
    .unwrap();
    println!(
        "Core real-worker receipt: {}",
        directory.join("receipt.json").display()
    );
    assert!(
        receipt["passed"] == true,
        "Real Core bridge failed; inspect {}",
        directory.join("receipt.json").display()
    );
}
