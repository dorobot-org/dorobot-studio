//! Direct Rust API integration. Robot assembly conventions follow upstream
//! Nexus v0.7's MIT/Apache-2.0 Python loader, but this runtime links no bindings.
use crate::measurement::{self, Layout};
use crate::contact_profile::{self, ContactProfile, PhysicsBuild};
use crate::scene::{self, Environment, Objects};
use anyhow::{Context, Result, bail, ensure};
use glamx::Vec3;
use khal::backend::{Backend, GpuBackend, WebGpu};
use nexus3d::prelude::{NexusPipeline, NexusState};
use nexus3d::rbd::shaders::{Pose as MeasuredPose, dynamics::MultibodyLinkWorkspace};
use rapier3d::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
};
#[path = "solver_observation.rs"]
mod solver_observation;
pub(crate) use solver_observation::{capability as observation_capability, TerminalObservation};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Controller {
    name: String,
    kp: f32,
    kd: f32,
    effort: f32,
    armature: f32,
    damping: f32,
    home: f32,
    lower: f32,
    upper: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Init {
    urdf_path: PathBuf,
    base_mode: String,
    base_height: f32,
    timestep: f64,
    backend: String,
    #[serde(default)]
    deterministic: bool,
    solver_params: Option<crate::solver::Overrides>,
    environment: Option<Environment>,
    controller: Vec<Controller>,
    // Omitted by legacy G1 clients; an explicit layout prevents a new robot
    // from inheriting the G1 joint-count assumption.
    robot_contract: Option<RobotContract>,
    physics_build: Option<PhysicsBuild>,
    contact_profile: Option<ContactProfile>,
}

#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RobotContract {
    profile: String,
    joint_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contact_profile_id: Option<String>,
}

struct Dof {
    link: usize,
    axis: u8,
}

struct PostMeasurement {
    links: Vec<MultibodyLinkWorkspace>,
    velocities: Vec<f32>,
    poses: Vec<MeasuredPose>,
}

struct RawMeasurement {
    workspace: Vec<glamx::Vec4>,
    velocities: Vec<f32>,
    poses: Vec<MeasuredPose>,
}

pub struct Engine {
    // Drop the world and pipelines before releasing the backend's device.
    state: NexusState,
    pipeline: NexusPipeline,
    backend: GpuBackend,
    backend_name: String,
    deterministic: bool,
    root: RigidBodyHandle,
    links: Vec<String>,
    link_bodies: Vec<RigidBodyHandle>,
    dofs: Vec<Dof>,
    actuated: Vec<usize>,
    free: BTreeMap<u8, usize>,
    controllers: Vec<Controller>,
    robot_contract: Option<RobotContract>,
    contact_profile: Option<ContactProfile>,
    targets: Vec<f32>,
    motor_targets: Vec<f32>,
    objects: Objects,
    fixed: bool,
    base_height: f32,
    timestep: f64,
    ticks: u64,
    sequence: u64,
    measurement_layout: RefCell<Option<Layout>>,
    measurement_cache: RefCell<Option<(u64, Rc<PostMeasurement>)>>,
}

enum Initialization {
    Checked(Value),
    Running(Engine),
}

fn backend(name: &str) -> Result<GpuBackend> {
    match name {
        "webgpu" => {
            let limits = wgpu::Limits {
                max_buffer_size: 1 << 30,
                max_storage_buffer_binding_size: 1 << 30,
                max_compute_workgroup_storage_size: 19904,
                ..Default::default()
            };
            Ok(GpuBackend::WebGpu(pollster::block_on(WebGpu::new(
                Default::default(),
                limits,
            ))?))
        }
        #[cfg(all(feature = "metal", target_os = "macos"))]
        "metal" => Ok(GpuBackend::Metal(khal::backend::Metal::new()?)),
        _ => bail!(
            "Backend {name:?} is not compiled into this native runtime; no fallback was selected"
        ),
    }
}

fn axis(value: u8) -> JointAxis {
    match value {
        0 => JointAxis::LinX,
        1 => JointAxis::LinY,
        2 => JointAxis::LinZ,
        3 => JointAxis::AngX,
        4 => JointAxis::AngY,
        _ => JointAxis::AngZ,
    }
}

fn finite(values: &[f32], len: usize, name: &str) -> Result<()> {
    ensure!(
        values.len() == len && values.iter().all(|v| v.is_finite()),
        "{name} must contain {len} finite values"
    );
    Ok(())
}

fn contact_evidence(
    constraints: &[&nexus3d::rbd::shaders::dynamics::MultibodyContactConstraint],
    multibody: u32,
    links: &HashMap<u32, &str>,
    objects: &HashMap<u32, &str>,
    timestep: f64,
) -> Vec<Value> {
    use nexus3d::rbd::shaders::dynamics::MB_CONTACT_KIND_NORMAL;
    constraints.iter().filter_map(|contact| {
        if contact.multibody_id != multibody || contact.kind != MB_CONTACT_KIND_NORMAL || contact.impulse <= 1e-8 {
            return None;
        }
        let link = links.get(&contact.link_id)?;
        Some(json!({"link":link,"link_slot":contact.link_id,"other_body_gpu_index":contact.free_body_id,
            "other_object_id":objects.get(&contact.free_body_id),"other_inverse_mass":contact.free_body_im,
            "normal_impulse":contact.impulse,"normal_force_estimate_n":contact.impulse as f64/timestep,
            "normal_jacobian_on_other":contact.lin_jac.to_array(),"friction_coefficient":contact.friction_coeff,
            "separation_at_build_m":contact.base_dist}))
    }).collect()
}

fn validate_timestep(timestep: f64) -> Result<()> {
    ensure!(
        timestep.is_finite() && timestep > 0. && timestep <= 0.02 && (timestep as f32) > 0.,
        "Invalid timestep"
    );
    Ok(())
}

fn device_info(backend: &GpuBackend) -> Value {
    match backend {
        GpuBackend::WebGpu(gpu) => {
            let info = gpu.device().adapter_info();
            json!({"name":info.name,"device_type":format!("{:?}",info.device_type),
                "api":format!("{:?}",info.backend),"vendor_id":info.vendor,"device_id":info.device,
                "driver":info.driver,"driver_info":info.driver_info})
        }
        #[cfg(all(feature = "metal", target_os = "macos"))]
        GpuBackend::Metal(gpu) => json!({"name":gpu.device().name(),"api":"Metal"}),
        #[allow(unreachable_patterns)]
        _ => json!({"api":"unknown"}),
    }
}

fn motor_targets(
    controllers: &[Controller],
    targets: &[f32],
    torque: Option<&[f32]>,
) -> Result<Vec<f32>> {
    finite(targets, controllers.len(), "Joint targets")?;
    if let Some(torque) = torque {
        finite(torque, controllers.len(), "Feedforward torque")?;
    }
    let values = targets
        .iter()
        .enumerate()
        .map(|(i, q)| {
            q + if controllers[i].kp > 0. {
                torque.map_or(0., |t| t[i]) / controllers[i].kp
            } else {
                0.
            }
        })
        .collect::<Vec<_>>();
    ensure!(
        values.iter().all(|v| v.is_finite()),
        "PD motor target overflow"
    );
    Ok(values)
}

fn measurement_profile() -> Value {
    json!({"schema":"dorobot.post-state-measurement.v1","source":measurement::SOURCE,
        "phase":"post-integrate-and-final-velocity-solve","velocity_frame":"world",
        "linear_velocity_point":"center-of-mass; upstream solver convention","physics_mutated":false})
}

impl Engine {
    pub fn new(config: Init, runtime_started: &mut bool) -> Result<Self> {
        match Self::initialize(config, runtime_started, false)? {
            Initialization::Running(engine) => Ok(engine),
            Initialization::Checked(_) => bail!("Expected an initialized simulation"),
        }
    }

    pub fn check_import(config: Init) -> Result<Value> {
        match Self::initialize(config, &mut false, true)? {
            Initialization::Checked(report) => Ok(report),
            Initialization::Running(_) => bail!("CPU inspection unexpectedly started a device"),
        }
    }

    fn initialize(config: Init, runtime_started: &mut bool, inspect_only: bool) -> Result<Initialization> {
        contact_profile::check_build(config.physics_build.as_ref(), config.contact_profile.is_some(),
            config.base_mode == "fixed", config.robot_contract.is_some())?;
        ensure!(config.robot_contract.as_ref().and_then(|robot| robot.contact_profile_id.as_deref())
            == config.contact_profile.as_ref().map(ContactProfile::id),
            "Contact profile differs from the declared robot contract");
        ensure!(
            matches!(config.base_mode.as_str(), "fixed" | "floating"),
            "Invalid base mode"
        );
        validate_timestep(config.timestep)?;
        if let Some(p) = &config.solver_params {
            p.apply(&mut nexus3d::rbd::dynamics::RbdSimParams::default())?;
        }
        ensure!(
            config.backend == "webgpu"
                || (config.backend == "metal" && cfg!(all(feature = "metal", target_os = "macos"))),
            "Backend is not compiled into this native runtime"
        );
        ensure!(
            config.base_height.is_finite() && config.base_height > 0. && config.base_height < 3.,
            "Invalid base height"
        );
        if let Some(contract) = &config.robot_contract {
            ensure!(!contract.profile.is_empty() && contract.profile.len() <= 128,
                "Invalid robot profile identity");
            ensure!((1..=128).contains(&contract.joint_names.len()) &&
                contract.joint_names.iter().collect::<HashSet<_>>().len() == contract.joint_names.len(),
                "Invalid explicit robot joint layout");
            ensure!(config.controller.iter().map(|c| &c.name).collect::<HashSet<_>>() ==
                contract.joint_names.iter().collect::<HashSet<_>>() &&
                config.controller.len() == contract.joint_names.len(),
                "Controller differs from explicit robot joint layout");
        } else {
            ensure!(config.controller.len() == 33, "Assembled G1 requires 33 actuated joints");
        }
        let mut unique = HashSet::new();
        for c in &config.controller {
            ensure!(unique.insert(&c.name), "Duplicate controller joint");
            ensure!(
                [
                    c.kp, c.kd, c.effort, c.armature, c.damping, c.home, c.lower, c.upper
                ]
                .iter()
                .all(|v| v.is_finite()),
                "Nonfinite controller"
            );
            ensure!(
                c.kp >= 0.
                    && c.kd >= 0.
                    && c.effort > 0.
                    && c.armature >= 0.
                    && c.damping >= 0.
                    && c.lower < c.upper
                    && (c.lower..=c.upper).contains(&c.home),
                "Invalid controller limits or gains"
            );
        }
        let fixed = config.base_mode == "fixed";
        let mut state = NexusState::default();
        state.set_rbd_timestep(config.timestep as f32, 1);
        state.set_rbd_steps_per_frame(1);
        let (robot, urdf, collision_options) =
            contact_profile::load_robot(&config.urdf_path, fixed, config.contact_profile.as_ref())?;
        let robot_colliders: usize = robot.links.iter().map(|link| link.colliders.len()).sum();
        let loaded_links = robot
            .links
            .iter()
            .map(|l| urdf.links[l.urdf_link_index].name.clone())
            .collect::<Vec<_>>();
        let world = state.rbd_world_mut(0);
        let handles = robot.insert_using_multibody_joints(
            &mut world.bodies,
            &mut world.colliders,
            &mut world.multibody_joints,
            collision_options,
        );
        let body_names: HashMap<_, _> = handles
            .links
            .iter()
            .zip(loaded_links)
            .map(|(l, name)| (l.body, name))
            .collect();
        // Resolve by the unique URDF child-link name. Loader joint handles
        // need not have the same insertion order as its source joint vector.
        let joint_names: HashMap<_, _> = urdf
            .joints
            .iter()
            .map(|j| (j.child.link.as_str(), j.name.as_str()))
            .collect();
        let root = handles.links.first().context("URDF has no links")?.body;
        let id = *world
            .multibody_joints
            .rigid_body_link(root)
            .context("Robot is not a multibody")?;
        let mb = world
            .multibody_joints
            .get_multibody(id.multibody)
            .context("Robot multibody missing")?;
        if config.contact_profile.is_some() {
            ensure!(mb.links().count() == handles.links.len(),
                "Selective collision import requires a single fixed-base multibody tree");
        }
        let mut links = Vec::new();
        let mut link_bodies = Vec::new();
        let mut dofs = Vec::new();
        let mut actuated = Vec::new();
        let mut free = BTreeMap::new();
        let mut controllers = Vec::new();
        for (index, link) in mb.links().enumerate() {
            let body = link.rigid_body_handle();
            links.push(body_names.get(&body).context("Unnamed robot link")?.clone());
            link_bodies.push(body);
            let axes: Vec<_> = if index == 0 && fixed {
                Vec::new()
            } else {
                (0..6u8)
                    .filter(|a| link.joint().data.locked_axes.bits() & (1 << a) == 0)
                    .collect()
            };
            if axes.is_empty() {
                continue;
            }
            if axes.len() == 1 {
                let child = body_names.get(&body).context("Unnamed actuated link")?;
                let name = joint_names
                    .get(child.as_str())
                    .context("Unnamed actuated joint")?;
                let c = config
                    .controller
                    .iter()
                    .find(|c| c.name == *name)
                    .with_context(|| {
                        format!("Missing controller recipe for imported joint {name:?}")
                    })?
                    .clone();
                let a = axes[0];
                let limits = link.joint().data.limits[a as usize];
                ensure!(
                    link.joint().data.limit_axes.bits() & (1 << a) == 0 ||
                    ((c.lower - limits.min).abs() < 1e-5 && (c.upper - limits.max).abs() < 1e-5),
                    "Native imported joint limits differ: {name}"
                );
                actuated.push(dofs.len());
                controllers.push(c);
            } else {
                ensure!(
                    !fixed && index == 0 && axes.len() == 6,
                    "Unsupported multibody joint layout"
                );
                for a in &axes {
                    free.insert(*a, dofs.len() + (*a as usize));
                }
            }
            for a in axes {
                dofs.push(Dof {
                    link: index,
                    axis: a,
                });
            }
        }
        ensure!(
            actuated.len() == config.controller.len() && (fixed || free.len() == 6),
            "Imported robot DoF layout differs from controller contract"
        );
        // Rapier retains six locked root coordinates in its CPU assembly. GPU
        // coordinates omit them; explicitly map instead of assuming equal sizes.
        let mb = world
            .multibody_joints
            .get_multibody_mut(id.multibody)
            .unwrap();
        let mut armature = vec![0.; mb.ndofs()];
        let mut damping = vec![0.; mb.ndofs()];
        let offset = if fixed { 6 } else { 0 };
        for (c, d) in controllers.iter().zip(&actuated) {
            armature[d + offset] = c.armature;
            damping[d + offset] = c.damping;
        }
        mb.armature_mut().as_mut_slice().copy_from_slice(&armature);
        mb.damping_mut().as_mut_slice().copy_from_slice(&damping);
        let objects = if config.contact_profile.is_some() {
            scene::insert_declared(&mut state, config.environment)?
        } else {
            scene::insert(&mut state, config.environment)?
        };
        if let Some(profile) = &config.contact_profile {
            profile.install_scene(&mut state, &objects)?;
        }
        if let Some(overrides) = &config.solver_params {
            let mut params = state
                .rbd_sim_params(0)
                .context("Solver environment missing")?;
            overrides.apply(&mut params)?;
            state.set_rbd_sim_params(0, params);
        }
        // Validate every GPU upload before finalization. Upstream bulk import uses
        // expect() on an unsupported shape, so report the offending body to the caller here.
        if config.physics_build.is_some() {
            let world = state.rbd_world_mut(0);
            let mut buffers = nexus3d::rbd::shapes::ShapeBuffers::default();
            let mut by_object = BTreeMap::new();
            let environment_names: HashMap<_,_> = objects.iter()
                .filter_map(|(name, object)| object.handle.map(|handle| (handle,name))).collect();
            for (handle, collider) in world.colliders.iter() {
                let name = collider.parent().and_then(|body| body_names.get(&body).or_else(|| environment_names.get(&body).copied()))
                    .map(String::as_str).unwrap_or("implicit-floor");
                nexus3d::rbd::shapes::shape_from_parry(collider.shape(), &mut buffers)
                    .with_context(|| format!("Unsupported collision upload on {name} ({handle:?})"))?;
                let groups = collider.collision_groups();
                if config.contact_profile.is_some() {
                    ensure!(groups.memberships.bits().count_ones() == 1 && !groups.filter.is_empty(),
                        "Unassigned physical collider on {name}");
                }
                if inspect_only {
                    by_object.entry(name).or_insert_with(Vec::new)
                        .push([groups.memberships.bits(),groups.filter.bits()]);
                }
            }
            if inspect_only {
                return Ok(Initialization::Checked(json!({
                    "mode":"cpu-import-and-upload", "physics_build":contact_profile::compiled_build(),
                    "robot_contract":config.robot_contract, "contact_profile":config.contact_profile,
                    "joint_names":controllers.iter().map(|c| &c.name).collect::<Vec<_>>(), "link_names":links,
                    "robot_colliders":robot_colliders, "total_colliders":world.colliders.len(),
                    "actual_membership_filter":by_object, "upload_vertices":buffers.vertices.len(),
                    "upload_index_words":buffers.indices.len()
                })));
            }
        }
        ensure!(!inspect_only, "CPU contact inspection requires an explicit numerical build");
        *runtime_started = true;
        let backend = backend(&config.backend)?;
        pollster::block_on(state.finalize(&backend))?;
        state.set_deterministic(&backend, config.deterministic);
        state.set_rbd_gravity(&backend, [0., 0., -9.81]);
        let targets = controllers.iter().map(|c| c.home).collect::<Vec<_>>();
        let mut value = Self {
            state,
            pipeline: NexusPipeline::default(),
            backend,
            backend_name: config.backend,
            deterministic: config.deterministic,
            root,
            links,
            link_bodies,
            dofs,
            actuated,
            free,
            controllers,
            robot_contract: config.robot_contract,
            contact_profile: config.contact_profile,
            motor_targets: targets.clone(),
            targets,
            objects,
            fixed,
            base_height: config.base_height,
            timestep: config.timestep,
            ticks: 0,
            sequence: 0,
            measurement_layout: RefCell::new(None),
            measurement_cache: RefCell::new(None),
        };
        value.reset(None, 0., None, runtime_started)?;
        Ok(Initialization::Running(value))
    }

    pub fn describe(&mut self) -> Result<Value> {
        let mut result = json!({"engine":{"id":"dimforge.nexus","version":"0.7.0","implementation":"rust-native",
            "upstream_revision":"c94e14bd1a8a20408a1fb159364b57a5347c0198","backend":self.backend_name,"device":device_info(&self.backend),"deterministic":self.deterministic,
            "timestep":self.timestep,"self_contacts":"disabled; preserved migration contract",
            "solver_params":crate::solver::describe(&self.state.rbd_sim_params(0).context("Solver environment missing")?),
            "measurement":measurement_profile(),"control":"force-limited native position PD; no adapter slew filter"},
            "robot_contract":self.robot_contract,
            "names":self.controllers.iter().map(|c|&c.name).collect::<Vec<_>>(),"link_names":self.links,"snapshot":self.snapshot()?});
        if let Some(build) = contact_profile::compiled_build() {
            result["engine"]["physics_build"] = json!(build);
        }
        if let Some(profile) = &self.contact_profile {
            result["engine"]["self_contacts"] = json!("enabled with declared collider groups");
            result["contact_profile"] = json!(profile);
        }
        Ok(result)
    }

    fn support_links(&self) -> Vec<(&str, &str)> {
        match &self.contact_profile {
            Some(profile) => profile.support_links.iter().map(|(role, link)| (role.as_str(), link.as_str())).collect(),
            None => vec![("left","left_ankle_roll_link"), ("right","right_ankle_roll_link")],
        }
    }

    fn push_targets(&mut self, torque: Option<&[f32]>) -> Result<()> {
        self.measurement_cache.get_mut().take();
        self.motor_targets = motor_targets(&self.controllers, &self.targets, torque)?;
        let dofs = &self.dofs;
        let indices = &self.actuated;
        let controllers = &self.controllers;
        let targets = &self.motor_targets;
        let root = self.root;
        self.state
            .control_multibody_motors_env(&self.backend, 0, |world| {
                let id = *world
                    .multibody_joints
                    .rigid_body_link(root)
                    .expect("Validated robot root");
                let mb = world
                    .multibody_joints
                    .get_multibody_mut(id.multibody)
                    .unwrap();
                for (i, index) in indices.iter().enumerate() {
                    let dof = &dofs[*index];
                    let data = &mut mb.link_mut(dof.link).unwrap().joint.data;
                    let a = axis(dof.axis);
                    let c = &controllers[i];
                    data.set_motor_model(a, MotorModel::ForceBased);
                    data.set_motor_position(a, targets[i], c.kp, c.kd);
                    data.set_motor_max_force(a, c.effort);
                }
            })?;
        Ok(())
    }

    fn reset(
        &mut self,
        positions: Option<HashMap<String, f32>>,
        yaw: f32,
        object_poses: Option<BTreeMap<String, [[f32; 4]; 4]>>,
        runtime_started: &mut bool,
    ) -> Result<()> {
        ensure!(
            yaw.is_finite() && (!self.fixed || yaw == 0.),
            "Invalid base yaw"
        );
        let mut values = self.controllers.iter().map(|c| c.home).collect::<Vec<_>>();
        if let Some(positions) = positions {
            for (name, q) in positions {
                let index = self
                    .controllers
                    .iter()
                    .position(|c| c.name == name)
                    .context("Unknown reset joint")?;
                values[index] = q;
            }
        }
        self.check_targets(&values)?;
        motor_targets(&self.controllers, &values, None)?;
        let object_resets = scene::reset_poses(&self.objects, object_poses)?;
        let mut q = vec![0.; self.dofs.len()];
        for (i, d) in self.actuated.iter().enumerate() {
            q[*d] = values[i];
        }
        if !self.fixed {
            q[self.free[&2]] = self.base_height;
            q[self.free[&5]] = yaw;
        }
        self.measurement_cache.get_mut().take();
        self.measurement_layout.get_mut().take();
        *runtime_started = true;
        self.state
            .set_multibody_joint_positions(&self.backend, 0, self.root, &q)
            .map_err(|e| anyhow::anyhow!("Robot reset failed: {e:?}"))?;
        for (name, object) in self.objects.iter().filter(|(_, o)| o.dynamic) {
            if let Some(handle) = object.handle {
                self.state.set_rigid_body_pose(
                    &self.backend,
                    0,
                    handle,
                    object_resets.get(name).copied().unwrap_or(object.initial),
                )?;
                self.state.set_rigid_body_velocity(
                    &self.backend,
                    0,
                    handle,
                    Vec3::ZERO,
                    Vec3::ZERO,
                )?;
            }
        }
        self.targets = values;
        self.push_targets(None)?;
        self.ticks = 0;
        self.sequence = 0;
        Ok(())
    }

    fn check_targets(&self, values: &[f32]) -> Result<()> {
        finite(values, self.controllers.len(), "Joint targets")?;
        for (v, c) in values.iter().zip(&self.controllers) {
            ensure!(
                (c.lower..=c.upper).contains(v),
                "Joint target outside limits: {}",
                c.name
            );
        }
        Ok(())
    }

    fn step_count(&self, dt: f64) -> Result<u64> {
        ensure!(dt.is_finite(), "Nonfinite control period");
        let count = (dt / self.timestep).round();
        ensure!(
            (1. ..=400.).contains(&count) && (count * self.timestep - dt).abs() <= 1e-8,
            "Control period must be a bounded multiple of physics timestep"
        );
        Ok(count as u64)
    }

    fn advance(
        &mut self,
        count: u64,
        slew: Option<(&[f32], &[f32], &[f32])>,
        runtime_started: &mut bool,
        mut on_substep: impl FnMut(&mut Self, u64) -> Result<bool>,
    ) -> Result<()> {
        // Check the entire interval before a GPU step can mutate the world.
        let ticks = self
            .ticks
            .checked_add(count)
            .context("Simulation clock overflow")?;
        let sequence = self
            .sequence
            .checked_add(1)
            .context("Simulation sequence overflow")?;
        self.measurement_cache.get_mut().take();
        *runtime_started = true;
        let start = self.ticks;
        for index in 1..=count {
            if let Some((targets, rates, torque)) = slew {
                for i in 0..self.targets.len() {
                    let max = (rates[i] as f64 * self.timestep) as f32;
                    self.targets[i] += (targets[i] - self.targets[i]).clamp(-max, max);
                }
                self.push_targets(Some(torque))?;
            }
            pollster::block_on(self.pipeline.simulate(&self.backend, &mut self.state, None))?;
            self.ticks = start + index;
            self.sequence = sequence;
            if !on_substep(self, index)? {
                return Ok(());
            }
        }
        self.ticks = ticks;
        self.sequence = sequence;
        Ok(())
    }

    fn measurement_layout(&self) -> Result<Layout> {
        if let Some(layout) = self.measurement_layout.borrow().as_ref() {
            return Ok(layout.clone());
        }
        let rbd = self.state.rbd.as_ref().context("Measurement RBD missing")?;
        let mbs = rbd.multibodies();
        ensure!(
            rbd.num_batches() == mbs.num_batches() && self.state.counts().multibodies == 1,
            "Measurement owner topology changed"
        );
        let layout = Layout {
            // The upstream uniform has no COPY_SRC usage. The serial function
            // uses only these public, CPU-known indexing fields (ib/ls/WsAddr).
            // Contact slab offsets and dynamics capacities are not used here.
            batches: nexus3d::rbd::shaders::utils::BatchIndices {
                num_batches: rbd.num_batches(),
                multibodies_len: mbs.multibodies_per_batch(),
                links_batch_capacity: mbs.links_per_batch(),
                dof_batch_capacity: mbs.dofs_per_batch(),
                ..Default::default()
            },
            infos: pollster::block_on(self.backend.slow_read_vec(mbs.multibody_info().buffer()))?,
            statics: pollster::block_on(self.backend.slow_read_vec(mbs.links_static().buffer()))?,
            links_cap: mbs.links_per_batch(),
        };
        ensure!(
            layout.batches.num_batches == 1 && layout.batches.multibodies_len == 1,
            "Measurement owner requires one G1 environment"
        );
        let (_, expected, _) = self
            .state
            .multibody_link_slots(0, self.root)
            .context("Measurement root mapping missing")?;
        ensure!(
            layout.infos.len() == 1
                && layout.infos[0].first_link == expected.first_link
                && layout.infos[0].num_links == self.link_bodies.len() as u32
                && layout.infos[0].num_links == expected.num_links
                && layout.infos[0].first_dof == expected.first_dof
                && layout.infos[0].ndofs == expected.ndofs
                && layout.infos[0].root_is_dynamic == expected.root_is_dynamic,
            "Measurement descriptor differs from the imported G1 topology"
        );
        *self.measurement_layout.borrow_mut() = Some(layout.clone());
        Ok(layout)
    }

    fn read_measurement_raw(&self) -> Result<RawMeasurement> {
        let rbd = self.state.rbd.as_ref().context("Measurement RBD missing")?;
        let mbs = rbd.multibodies();
        // The owner handles one request at a time. No step or command can occur
        // between these blocking readbacks of the same simulation sequence.
        Ok(RawMeasurement {
            workspace: pollster::block_on(
                self.backend.slow_read_vec(mbs.links_workspace().buffer()),
            )?,
            velocities: pollster::block_on(self.backend.slow_read_vec(mbs.dof_state().buffer()))?,
            poses: pollster::block_on(self.backend.slow_read_vec(rbd.body_poses().buffer()))?,
        })
    }

    fn post_measurement(&self) -> Result<Rc<PostMeasurement>> {
        if let Some((sequence, measured)) = self.measurement_cache.borrow().as_ref() {
            if *sequence == self.sequence {
                return Ok(Rc::clone(measured));
            }
        }
        let layout = self.measurement_layout()?;
        let raw = self.read_measurement_raw()?;
        ensure!(
            raw.velocities.len() == 7 * layout.batches.dof_batch_capacity as usize,
            "Measurement packed velocity sections changed"
        );
        let first = layout.infos[0].first_dof as usize;
        let count = layout.infos[0].ndofs as usize;
        let velocities = raw
            .velocities
            .get(first..first + count)
            .context("Measurement root velocity layout invalid")?
            .to_vec();
        let mut derived = measurement::refresh_cpu(&layout, raw.workspace, raw.poses, &raw.velocities)?;
        for object in self.objects.values() {
            if let Some(handle) = object.handle {
                let index = self
                    .state
                    .rigid_body_gpu_index(0, handle)
                    .context("Object GPU index missing")?;
                measurement::unit_pose(
                    derived.poses.get_mut(index as usize).context("Object GPU pose missing")?,
                )?;
            }
        }
        let measured = Rc::new(PostMeasurement {
            links: derived.links,
            velocities,
            poses: derived.poses,
        });
        *self.measurement_cache.borrow_mut() = Some((self.sequence, Rc::clone(&measured)));
        Ok(measured)
    }

    fn snapshot(&self) -> Result<Value> {
        let measured = self.post_measurement()?;
        let links = &measured.links;
        let (_, _, slots) = self
            .state
            .multibody_link_slots(0, self.root)
            .context("Robot GPU mapping missing")?;
        let lookup: HashMap<_, _> = slots.into_iter().collect();
        let slots: Vec<_> = self
            .link_bodies
            .iter()
            .map(|b| lookup.get(b).copied().context("Robot link slot missing"))
            .collect::<Result<_>>()?;
        let mut q = Vec::new();
        let mut p = Vec::new();
        let mut r = Vec::new();
        let mut l = Vec::new();
        let mut a = Vec::new();
        for (index, slot) in slots.iter().enumerate() {
            let ws = links
                .get(*slot as usize)
                .context("Robot GPU readback too short")?;
            for dof in self.dofs.iter().filter(|d| d.link == index) {
                q.push(ws.coords[dof.axis as usize]);
            }
            p.push(ws.local_to_world.translation.to_array());
            let rot = ws.local_to_world.rotation;
            ensure!(
                (rot.length() - 1.).abs() <= 0.001,
                "Invalid measured link quaternion"
            );
            r.push([rot.w, rot.x, rot.y, rot.z]);
            l.push(ws.rb_vels.linear.to_array());
            a.push(ws.rb_vels.angular.to_array());
        }
        let v = &measured.velocities;
        ensure!(
            q.len() == self.dofs.len() && v.len() == q.len(),
            "Robot coordinate layout changed"
        );
        ensure!(
            q.iter()
                .chain(v)
                .chain(p.iter().flatten())
                .chain(r.iter().flatten())
                .chain(l.iter().flatten())
                .chain(a.iter().flatten())
                .all(|v| v.is_finite()),
            "Nonfinite measured simulation state"
        );
        let mut objects = BTreeMap::new();
        let poses = &measured.poses;
        for (name, object) in &self.objects {
            let pose = if let Some(handle) = object.handle {
                let index = self
                    .state
                    .rigid_body_gpu_index(0, handle)
                    .context("Object GPU index missing")?;
                poses
                    .get(index as usize)
                    .context("Object GPU pose missing")?
            } else {
                &object.initial
            };
            let matrix = scene::matrix(pose);
            ensure!(
                matrix.iter().flatten().all(|v| v.is_finite()),
                "Nonfinite object state"
            );
            objects.insert(name, matrix);
        }
        Ok(
            json!({"positions":self.actuated.iter().map(|i|q[*i]).collect::<Vec<_>>(),
            "velocities":self.actuated.iter().map(|i|v[*i]).collect::<Vec<_>>(),
            "link_positions":p,"link_quaternions":r,"link_linear_velocities":l,"link_angular_velocities":a,
            "objects":objects,"commanded":self.targets,"motor_targets":self.motor_targets,
            "measurement":measurement_profile(),
            "time":self.ticks as f64*self.timestep,"sequence":self.sequence}),
        )
    }

    fn geometry(&self, args: Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Query {
            links: Vec<String>,
            object_id: String,
        }
        let query: Query = serde_json::from_value(args)?;
        ensure!(
            !query.links.is_empty() && query.links.len() <= 8,
            "Geometry query requires 1..8 links"
        );
        let indices = query
            .links
            .iter()
            .map(|name| {
                self.links
                    .iter()
                    .position(|v| v == name)
                    .context("Unknown collision link")
            })
            .collect::<Result<Vec<_>>>()?;
        let object = self
            .objects
            .get(&query.object_id)
            .context("Unknown collision object")?;
        let object_handle = object.handle.context("Object has no collision body")?;
        let world = self.state.rbd_world(0);
        ensure!(
            !world.bodies[object_handle].colliders().is_empty(),
            "Object has no collision shapes"
        );
        let measured = self.post_measurement()?;
        let measured_links = &measured.links;
        let (_, _, slots) = self
            .state
            .multibody_link_slots(0, self.root)
            .context("Robot GPU mapping missing")?;
        let lookup: HashMap<_, _> = slots.into_iter().collect();
        let measured_objects = &measured.poses;
        let object_index = self
            .state
            .rigid_body_gpu_index(0, object_handle)
            .context("Object GPU index missing")?;
        let object_pose = measured_objects
            .get(object_index as usize)
            .context("Object GPU pose missing")?;
        let mut pairs = Vec::new();
        for index in indices {
            let body = self.link_bodies[index];
            let slot = lookup.get(&body).context("Robot link slot missing")?;
            let link_pose = &measured_links
                .get(*slot as usize)
                .context("Robot GPU pose missing")?
                .local_to_world;
            let mut distance = f64::INFINITY;
            let mut collider_pairs = 0;
            for a in world.bodies[body].colliders() {
                for b in world.bodies[object_handle].colliders() {
                    let a = &world.colliders[*a];
                    let b = &world.colliders[*b];
                    let pose_a = *link_pose * a.position_wrt_parent().copied().unwrap_or_default();
                    let pose_b =
                        *object_pose * b.position_wrt_parent().copied().unwrap_or_default();
                    distance = distance.min(crate::geometry::signed_separation(
                        &pose_a,
                        a.shape(),
                        &pose_b,
                        b.shape(),
                    )?);
                    collider_pairs += 1;
                }
            }
            ensure!(collider_pairs > 0, "Robot link has no collision shapes");
            pairs.push(json!({"link":self.links[index],"object_id":query.object_id,"signed_distance_m":if distance.is_finite(){Some(distance)}else{None},
                "beyond_query_distance":!distance.is_finite(),"collider_pairs":collider_pairs,"world_from_link":scene::matrix(link_pose),"world_from_object":scene::matrix(object_pose)}));
        }
        Ok(
            json!({"available":true,"source":"parry-current-native-collision-proxy-sat-f64","sim_time":self.ticks as f64*self.timestep,
            "sequence":self.sequence,"query_distance_m":100.,"blocking_gpu_readback":true,"pairs":pairs,
            "measurement_source":measurement::SOURCE,"measurement_phase":"post-integrate-and-final-velocity-solve",
            "signed_metric":"negative_convex_mtd_positive_separating_axis_gap",
            "semantics":"Negative is convex-polytope minimum translation penetration; positive is maximum SAT separation, not Euclidean distance. All face and edge-cross-edge axes of exact imported shapes, f64 projection, post-state host FK from native GPU coordinates/quaternions; independent of cached contacts"}),
        )
    }

    fn contacts(&self) -> Result<Value> {
        use nexus3d::rbd::shaders::dynamics::{
            MB_CONTACT_KIND_NORMAL, MultibodyContactConstraint, MultibodyInfo,
        };
        if self.ticks == 0 {
            let (multibody_id, _, slots) = self
                .state
                .multibody_link_slots(0, self.root)
                .context("Robot contact mapping missing")?;
            let by_body: HashMap<_, _> = slots.into_iter().collect();
            let mut feet = BTreeMap::new();
            for (side, name) in self.support_links() {
                let index = self
                    .links
                    .iter()
                    .position(|link| link == name)
                    .context("Foot link missing")?;
                feet.insert(side,json!({"link":name,"link_slot":by_body[&self.link_bodies[index]],
                    "in_contact":false,"static_support_contact":false,"normal_impulse":0.,"normal_constraints":0}));
            }
            return Ok(
                json!({"available":false,"sample_valid":false,"source":"nexus-debug-contact-impulses",
                "reason":"No solver contact sample exists after initialization/reset until a physics step completes",
                "blocking_gpu_readback":false,"sim_time":0.,"sample_substep_ending_time":null,
                "sample_substep_seconds":self.timestep,"impulse_units":"N.s","robot_multibody":multibody_id,
                "feet":feet,"normal_contacts":[]}),
            );
        }
        let rbd = self
            .state
            .rbd
            .as_ref()
            .context("Rigid-body state unavailable")?;
        let mb = rbd.multibodies();
        let cons: Vec<MultibodyContactConstraint> = pollster::block_on(
            self.backend
                .slow_read_vec(mb.contact_constraints().buffer()),
        )?;
        let infos: Vec<MultibodyInfo> =
            pollster::block_on(self.backend.slow_read_vec(mb.multibody_info().buffer()))?;
        ensure!(
            cons.iter().all(
                |c| c.impulse.is_finite() && c.lin_jac.to_array().iter().all(|v| v.is_finite())
            ),
            "Nonfinite measured contact state"
        );
        let (multibody_id, _, slots) = self
            .state
            .multibody_link_slots(0, self.root)
            .context("Robot contact mapping missing")?;
        let by_body: HashMap<_, _> = slots.into_iter().collect();
        let active = infos
            .iter()
            .filter(|i| i.ndofs > 0)
            .flat_map(|i| {
                let start = (i.contact_constraint_start as usize).min(cons.len());
                let end = (start + i.contact_constraint_count as usize).min(cons.len());
                cons[start..end].iter()
            })
            .collect::<Vec<_>>();
        let mut feet = BTreeMap::new();
        for (side, name) in self.support_links() {
            let index = self
                .links
                .iter()
                .position(|l| l == name)
                .context("Foot link missing")?;
            let slot = by_body[&self.link_bodies[index]];
            // There is exactly one multibody; use its actual native id.
            let normals = active
                .iter()
                .filter(|c| {
                    c.multibody_id == multibody_id
                        && c.link_id == slot
                        && c.kind == MB_CONTACT_KIND_NORMAL
                })
                .collect::<Vec<_>>();
            let impulse: f32 = normals.iter().map(|c| c.impulse.max(0.)).sum();
            ensure!(impulse.is_finite(), "Contact impulse overflow");
            let support = normals
                .iter()
                .any(|c| c.free_body_im == 0. && c.lin_jac.z.abs() > 0.5 && c.impulse > 1e-8);
            feet.insert(side,json!({"link":name,"link_slot":slot,"in_contact":impulse>1e-8,"static_support_contact":support,"normal_impulse":impulse,"normal_constraints":normals.len()}));
        }
        let link_names: HashMap<_, _> = self
            .links
            .iter()
            .zip(&self.link_bodies)
            .map(|(name, body)| (by_body[body], name.as_str()))
            .collect();
        let object_names: HashMap<_, _> = self
            .objects
            .iter()
            .filter_map(|(name, object)| {
                object
                    .handle
                    .and_then(|body| self.state.rigid_body_gpu_index(0, body))
                    .map(|index| (index, name.as_str()))
            })
            .collect();
        let contacts = contact_evidence(
            &active,
            multibody_id,
            &link_names,
            &object_names,
            self.timestep,
        );
        Ok(
            json!({"available":true,"sample_valid":true,"source":"nexus-debug-contact-impulses","blocking_gpu_readback":true,
            "sim_time":self.ticks as f64*self.timestep,"sample_substep_seconds":self.timestep,"impulse_units":"N.s","robot_multibody":multibody_id,"feet":feet,
            "sample_substep_ending_time":self.ticks as f64*self.timestep,
            "normal_contacts":contacts,"normal_force_semantics":"last substep normal impulse divided by substep duration; diagnostic estimate, not a force sensor"}),
        )
    }

    pub fn dispatch(&mut self, op: &str, args: Value, runtime_started: &mut bool) -> Result<Value> {
        match op {
            "read" => {
                *runtime_started = true;
                self.snapshot()
            }
            "contacts" => {
                *runtime_started = true;
                self.contacts()
            }
            "solver_observation_info" => {
                let request: solver_observation::Request = serde_json::from_value(args)?;
                request.validate(self)?;
                *runtime_started = true;
                self.observation_info(&request)
            }
            "geometry" => {
                *runtime_started = true;
                self.geometry(args)
            }
            "reset" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Reset {
                    joint_positions: Option<HashMap<String, f32>>,
                    object_poses: Option<BTreeMap<String, [[f32; 4]; 4]>>,
                    #[serde(default)]
                    base_yaw: f32,
                }
                let a: Reset = serde_json::from_value(args)?;
                self.reset(
                    a.joint_positions,
                    a.base_yaw,
                    a.object_poses,
                    runtime_started,
                )?;
                self.snapshot()
            }
            "command" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Command {
                    joints: HashMap<String, f32>,
                }
                let a: Command = serde_json::from_value(args)?;
                ensure!(!a.joints.is_empty(), "Joint targets cannot be empty");
                let mut values = self.targets.clone();
                for (name, q) in a.joints {
                    let i = self
                        .controllers
                        .iter()
                        .position(|c| c.name == name)
                        .context("Unknown command joint")?;
                    values[i] = q;
                }
                self.check_targets(&values)?;
                motor_targets(&self.controllers, &values, None)?;
                *runtime_started = true;
                self.targets = values;
                self.push_targets(None)?;
                Ok(json!({"commanded":self.targets,"motor_targets":self.motor_targets}))
            }
            "gains" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Gains {
                    kp: Vec<f32>,
                    kd: Vec<f32>,
                    effort: Vec<f32>,
                }
                let a: Gains = serde_json::from_value(args)?;
                let n = self.targets.len();
                for (name, v) in [("kp", &a.kp), ("kd", &a.kd), ("effort", &a.effort)] {
                    finite(v, n, name)?;
                }
                ensure!(
                    a.kp.iter().chain(&a.kd).all(|v| *v >= 0.) && a.effort.iter().all(|v| *v > 0.),
                    "Invalid PD gains"
                );
                let mut controllers = self.controllers.clone();
                for i in 0..n {
                    controllers[i].kp = a.kp[i];
                    controllers[i].kd = a.kd[i];
                    controllers[i].effort = a.effort[i];
                }
                motor_targets(&controllers, &self.targets, None)?;
                *runtime_started = true;
                self.controllers = controllers;
                self.push_targets(None)?;
                Ok(json!({"commanded":self.targets,"motor_targets":self.motor_targets}))
            }
            "step" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Step {
                    dt: f64,
                }
                let a: Step = serde_json::from_value(args)?;
                let count = self.step_count(a.dt)?;
                self.advance(count, None, runtime_started, |_, _| Ok(true))?;
                self.snapshot()
            }
            "slew" | "slew_observed" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Slew {
                    targets: Vec<f32>,
                    rates: Vec<f32>,
                    torque: Vec<f32>,
                    dt: f64,
                    observation: Option<solver_observation::Request>,
                }
                let a: Slew = serde_json::from_value(args)?;
                ensure!(self.fixed, "Position slew requires a fixed base");
                self.check_targets(&a.targets)?;
                finite(&a.rates, self.targets.len(), "Slew rates")?;
                finite(&a.torque, self.targets.len(), "Feedforward torque")?;
                ensure!(
                    a.rates.iter().all(|v| *v > 0.),
                    "Slew rates must be positive"
                );
                motor_targets(&self.controllers, &self.targets, Some(&a.torque))?;
                motor_targets(&self.controllers, &a.targets, Some(&a.torque))?;
                let count = self.step_count(a.dt)?;
                ensure!((op == "slew_observed") == a.observation.is_some(), "An explicit observer is required only for slew_observed");
                if let Some(observation) = &a.observation {
                    observation.validate(self)?;
                    return self.observed_interval(observation, count, (&a.targets, &a.rates, &a.torque), runtime_started);
                }
                self.advance(
                    count,
                    Some((&a.targets, &a.rates, &a.torque)),
                    runtime_started,
                    |_, _| Ok(true),
                )?;
                self.snapshot()
            }
            _ => bail!("Unknown simulation operation: {op}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controller(kp: f32) -> Controller {
        Controller {
            name: "joint".into(),
            kp,
            kd: 1.,
            effort: 10.,
            armature: 0.,
            damping: 0.,
            home: 0.,
            lower: -1.,
            upper: 1.,
        }
    }

    #[test]
    fn timestep_must_survive_shader_precision() {
        assert!(validate_timestep(0.0025).is_ok());
        for value in [
            0.,
            -0.0025,
            f64::NAN,
            f64::INFINITY,
            f64::MIN_POSITIVE,
            0.03,
        ] {
            assert!(validate_timestep(value).is_err(), "Accepted {value}");
        }
    }

    #[test]
    fn exact_collision_proxy_query_distinguishes_separation_one_mm_and_large_penetration() {
        use glamx::Pose3;
        let shape = SharedShape::cuboid(0.025, 0.025, 0.025);
        for (translation, expected) in [(0.06, 0.01), (0.049, -0.001), (0.035, -0.015)] {
            let contact = rapier3d::parry::query::contact(
                &Pose3::IDENTITY,
                shape.as_ref(),
                &Pose3::from_translation(Vec3::new(translation, 0., 0.)),
                shape.as_ref(),
                1.,
            )
            .unwrap()
            .unwrap();
            assert!((contact.dist - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn contact_evidence_identifies_robot_finger_and_dynamic_object_without_inactive_slots() {
        use nexus3d::rbd::shaders::dynamics::{MB_CONTACT_KIND_NORMAL, MultibodyContactConstraint};
        let contact = MultibodyContactConstraint {
            multibody_id: 3,
            link_id: 12,
            kind: MB_CONTACT_KIND_NORMAL,
            free_body_id: 42,
            free_body_im: 10.,
            impulse: 0.005,
            friction_coeff: 0.8,
            ..Default::default()
        };
        let wrong_robot = MultibodyContactConstraint {
            multibody_id: 4,
            ..contact
        };
        let inactive = MultibodyContactConstraint {
            impulse: 0.,
            ..contact
        };
        let tangent = MultibodyContactConstraint { kind: 2, ..contact };
        let evidence = contact_evidence(
            &[&contact, &wrong_robot, &inactive, &tangent],
            3,
            &HashMap::from([(12, "left_dex1_finger_link_1")]),
            &HashMap::from([(42, "block")]),
            0.0025,
        );
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0]["link"], "left_dex1_finger_link_1");
        assert_eq!(evidence[0]["other_object_id"], "block");
        assert_eq!(evidence[0]["other_inverse_mass"], 10.);
        assert!((evidence[0]["normal_force_estimate_n"].as_f64().unwrap() - 2.).abs() < 1e-6);
    }

    #[test]
    fn feedforward_overflow_is_rejected_before_a_control_interval() {
        assert!(motor_targets(&[controller(1e-30)], &[0.], Some(&[1e30])).is_err());
        assert!(motor_targets(&[controller(1.)], &[0.], Some(&[])).is_err());
        assert_eq!(
            motor_targets(&[controller(2.)], &[0.5], Some(&[4.])).unwrap(),
            vec![2.5]
        );
        // Zero proportional gain preserves the previous controller contract.
        assert_eq!(
            motor_targets(&[controller(0.)], &[0.5], Some(&[4.])).unwrap(),
            vec![0.5]
        );
    }
}
