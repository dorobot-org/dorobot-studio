//! Native physics owner. Stdio is a bounded, versioned transport, not a service.
//! Python owns training/orchestration only; no Python interpreter or PyO3 is
//! linked into this binary. One request advances a complete control interval.
mod engine;
mod compiled_physics;
mod contact_profile;
mod geometry;
mod measurement;
mod scene;
mod sensors;
mod solver;
mod shader_attestation;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

pub const PROTOCOL: &str = "dorobot.nexus-sim.v1";
const MAX_REQUEST: usize = 16 * 1024 * 1024;
pub const MAX_RESPONSE: usize = 64 * 1024 * 1024;

fn trace_exit_stage(stage: &str) {
    if std::env::var_os("DOROBOT_ROBOTICS_NATIVE_TRACE_ROOT").is_some() {
        eprintln!("DOROBOT_NATIVE_EXIT pid={} stage={stage} context_initialized={} window_count={}",
            std::process::id(), kiss3d::context::Context::is_initialized(), kiss3d::context::Context::window_count());
    }
}

struct SensorExitTrace<'a> {
    active: &'a std::cell::Cell<bool>,
    stage: &'static str,
}

impl Drop for SensorExitTrace<'_> {
    fn drop(&mut self) {
        if self.active.get() {
            trace_exit_stage(self.stage);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: String,
    id: u64,
    op: String,
    args: Value,
}

fn dispatch(
    engine: &mut Option<engine::Engine>,
    sensors: &mut Option<sensors::Sensors>,
    request: Request,
    runtime_started: &mut bool,
) -> Result<Value> {
    ensure!(
        request.protocol == PROTOCOL,
        "Unsupported simulation protocol"
    );
    ensure!(request.id > 0, "Request id must be positive");
    if request.op == "physics_build" {
        ensure!(request.args.as_object().is_some_and(|args| args.is_empty()), "Unexpected physics_build arguments");
        return Ok(json!({"physics_build": contact_profile::compiled_build()}));
    }
    if request.op == "solver_observation_capability" {
        ensure!(request.args.as_object().is_some_and(|args| args.is_empty()), "Unexpected observation capability arguments");
        return engine::observation_capability();
    }
    if request.op == "init_sensor" {
        ensure!(
            engine.is_none() && sensors.is_none(),
            "Session is already initialized"
        );
        let value = sensors::Sensors::new(request.args, runtime_started)?;
        let result = value.describe();
        *sensors = Some(value);
        return Ok(result);
    }
    if request.op == "init" {
        ensure!(
            engine.is_none() && sensors.is_none(),
            "Simulation is already initialized"
        );
        let mut value =
            engine::Engine::new(serde_json::from_value(request.args)?, runtime_started)?;
        let result = value.describe()?;
        *engine = Some(value);
        return Ok(result);
    }
    if request.op == "close" {
        return Ok(json!({"closed": true}));
    }
    if let Some(sensor) = sensors.as_mut() {
        return sensor.dispatch(&request.op, request.args, runtime_started);
    }
    let engine = engine.as_mut().context("Initialize the simulation first")?;
    engine.dispatch(&request.op, request.args, runtime_started)
}

fn read_frame(input: &mut impl BufRead, limit: usize) -> Result<Option<Vec<u8>>> {
    // Bound allocation even when a sender never supplies its newline.
    let mut line = Vec::new();
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let count = chunk
            .iter()
            .position(|v| *v == b'\n')
            .map_or(chunk.len(), |v| v + 1);
        ensure!(
            line.len() + count <= limit,
            "Simulation request exceeds its size limit"
        );
        line.extend_from_slice(&chunk[..count]);
        input.consume(count);
        if line.last() == Some(&b'\n') {
            break;
        }
    }
    Ok((!line.is_empty()).then_some(line))
}

fn parse_request(line: &[u8]) -> Result<Request> {
    ensure!(
        line.last() == Some(&b'\n'),
        "Incomplete simulation request at EOF (missing newline)"
    );
    serde_json::from_slice(line).context("Invalid simulation request")
}

fn runtime_error(error: &anyhow::Error, runtime_started: bool) -> bool {
    runtime_started
        || error
            .chain()
            .any(|e| e.is::<khal::backend::GpuBackendError>())
}

fn run() -> Result<()> {
    ensure!(std::env::args().skip(1).eq(["--stdio"]), "Expected --stdio");
    let mut input = io::stdin().lock();
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut engine = None;
    let sensor_active = std::cell::Cell::new(false);
    // Locals drop in reverse declaration order. These zero-resource guards
    // observe the existing Sensors destruction; its fields/order are untouched.
    let _sensor_exit_after = SensorExitTrace { active: &sensor_active, stage: "sensor_drop_end" };
    let mut sensors = None;
    let _sensor_exit_before = SensorExitTrace { active: &sensor_active, stage: "sensor_drop_begin" };
    loop {
        let Some(line) = read_frame(&mut input, MAX_REQUEST)? else {
            break;
        };
        let request = parse_request(&line);
        // A torn write at EOF is parsed once and rejected like any malformed
        // request, then the next iteration observes EOF and drops the owner.
        let id = request.as_ref().map_or(0, |r| r.id);
        let close = request
            .as_ref()
            .is_ok_and(|r| r.op == "close" && r.protocol == PROTOCOL && r.id > 0);
        let mut runtime_started = false;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dispatch(&mut engine, &mut sensors, request?, &mut runtime_started)
        }));
        sensor_active.set(sensors.is_some());
        let runtime_failure =
            matches!(&result,Ok(Err(error)) if runtime_error(error,runtime_started));
        let fatal = result.is_err() || runtime_failure;
        let mut response = match result {
            Ok(Ok(value)) => json!({"protocol":PROTOCOL,"id":id,"ok":true,"result":value}),
            Ok(Err(error)) => {
                // Nexus also reports failed GPU readbacks as empty Vec/None,
                // so their context errors cannot be classified by type alone.
                let kind = if runtime_failure {
                    "runtime"
                } else {
                    "validation"
                };
                let mut detail=json!({"kind":kind,"message":format!("{error:#}")});
                if let Ok(observation)=error.downcast::<engine::TerminalObservation>() {
                    detail["observation"]=observation.0;
                }
                json!({"protocol":PROTOCOL,"id":id,"ok":false,"error":detail})
            }
            Err(_) => {
                json!({"protocol":PROTOCOL,"id":id,"ok":false,"error":{"kind":"native_panic","message":"Native simulation failed; see its stderr log. Restart is required."}})
            }
        };
        let binary = if response["ok"]==true {sensors.as_mut().and_then(|s|s.take_binary_response())} else {None};
        if let Some(bytes)=&binary {
            ensure!(bytes.len()<=MAX_RESPONSE,"Binary response exceeds size limit");
            response["binary"]=json!({"schema":"dorobot.sensor-bytes.v1","length":bytes.len()});
        }
        serde_json::to_writer(&mut output, &response)?;
        output.write_all(b"\n")?;
        if let Some(bytes)=&binary {output.write_all(bytes)?;}
        output.flush()?;
        if fatal {
            bail!("Native simulation failed during runtime work; refusing to reuse its state");
        }
        if close {
            break;
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [op, shaders, lock] if op == "--attest-rbd" => {
            shader_attestation::verify(shaders.as_ref(), lock.as_ref())
        }
        [op, config] if op == "--check-contact-import" => (|| -> Result<()> {
            ensure!(contact_profile::compiled_build().is_some(), "CPU contact import requires the qualified build variant");
            let config = serde_json::from_reader(std::fs::File::open(config)?)?;
            println!("{}", engine::Engine::check_import(config)?);
            Ok(())
        })(),
        _ => run(),
    };
    trace_exit_stage("run_returned");
    if let Err(error) = result {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
    trace_exit_stage("main_return");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn sensor_material_reset_does_not_initialize_context() {
        // A fresh thread has no renderer. Shutdown must not allocate a default
        // GPU material (the upstream reset path did so and required Context).
        std::thread::spawn(|| {
            assert!(!kiss3d::context::Context::is_initialized());
            kiss3d::resource::MaterialManager2d::reset_global_manager();
            kiss3d::resource::MaterialManager2d::reset_global_manager();
            assert!(!kiss3d::context::Context::is_initialized());
            assert_eq!(kiss3d::context::Context::window_count(), 0);
        }).join().unwrap();
    }

    #[test]
    fn sensor_deform_reset_does_not_initialize_context() {
        std::thread::spawn(|| {
            assert!(!kiss3d::context::Context::is_initialized());
            kiss3d::builtin::deform::reset_global_resources();
            kiss3d::builtin::deform::reset_global_resources();
            assert!(!kiss3d::context::Context::is_initialized());
            assert_eq!(kiss3d::context::Context::window_count(), 0);
        }).join().unwrap();
    }

    #[test]
    #[ignore = "Explicit native GPU/multi-window deform-cache lifecycle; run alone"]
    fn sensor_deform_resources_follow_last_window() {
        std::thread::spawn(|| {
            use kiss3d::{context::Context, window::OffscreenSurface};
            assert!(!Context::is_initialized());
            let first = pollster::block_on(OffscreenSurface::new(32, 32));
            let second = pollster::block_on(OffscreenSurface::new(32, 32));
            assert_eq!(Context::window_count(), 2);
            drop(kiss3d::builtin::deform::deform_bind_group_layout());
            drop(first);
            assert!(Context::is_initialized());
            assert_eq!(Context::window_count(), 1);
            drop(kiss3d::builtin::deform::deform_bind_group_layout());
            drop(second);
            assert_eq!(Context::window_count(), 0);
            assert!(!Context::is_initialized());
            kiss3d::builtin::deform::reset_global_resources();
            kiss3d::builtin::deform::reset_global_resources();
            assert!(!Context::is_initialized());
        }).join().unwrap();
    }

    #[test]
    fn framing_bounds_unterminated_input_and_preserves_transactions() {
        let mut input = Cursor::new(b"first\nsecond\n");
        assert_eq!(read_frame(&mut input, 8).unwrap().unwrap(), b"first\n");
        assert_eq!(read_frame(&mut input, 8).unwrap().unwrap(), b"second\n");
        assert!(read_frame(&mut input, 8).unwrap().is_none());
        assert!(read_frame(&mut Cursor::new(b"123456789"), 8).is_err());
    }

    #[test]
    fn complete_json_without_newline_is_an_uncommitted_transaction() {
        let bytes = serde_json::to_vec(&json!({"protocol":PROTOCOL,"id":1,"op":"close","args":{}}))
            .unwrap();
        let partial = read_frame(&mut Cursor::new(&bytes), 1024).unwrap().unwrap();
        assert!(parse_request(&partial).is_err());
    }

    #[test]
    fn invalid_request_never_enters_runtime_work() {
        let mut engine = None;
        let mut sensors = None;
        let mut started = false;
        let request = Request {
            protocol: PROTOCOL.into(),
            id: 1,
            op: "init".into(),
            args: json!({"unexpected":true}),
        };
        assert!(dispatch(&mut engine, &mut sensors, request, &mut started).is_err());
        assert!(!started && engine.is_none() && sensors.is_none());
        // The same owner can still process the next valid protocol operation.
        let close = Request {
            protocol: PROTOCOL.into(),
            id: 2,
            op: "close".into(),
            args: json!({}),
        };
        assert_eq!(
            dispatch(&mut engine, &mut sensors, close, &mut started).unwrap(),
            json!({"closed":true})
        );
    }
}
