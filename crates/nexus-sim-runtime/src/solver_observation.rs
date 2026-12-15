//! Optional readback after each complete Nexus physics step on a fixed-base multibody.
use super::*;
use khal::backend::{Buffer, DeviceValue, GpuBuffer};
use nexus3d::rbd::shaders::dynamics::{
    LS_QUADS, MultibodyJointConstraint, WS_QUADS, ls_soa_to_structs,
};

const SCHEMA: &str = "dorobot.nexus-solver-observation.v3";
const MAX_STEPS: u64 = 8;
const MAX_DOFS: usize = 32;
const MAX_ROWS: usize = 512;
const MAX_BANK_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn capability() -> Result<Value> {
    let build = contact_profile::compiled_build()
        .context("Solver observations require the contact build")?;
    Ok(
        json!({"schema":SCHEMA,"physics_build":build,"backend":"webgpu","max_steps":MAX_STEPS,
        "maximum_actuated_dofs":MAX_DOFS,"maximum_rows_per_bank_range":MAX_ROWS,"maximum_tensor_bytes":MAX_BANK_BYTES,
        "normal_impulse_units":"N.s","linear_motor_impulse_units":"N.s","angular_motor_impulse_units":"N.m.s",
        "raw_motor_lambda":"solver row sign; applied generalized impulse on this DOF is -lambda",
        "inertia_com_frame":"body axes about local center of mass; world inertia is R I R^T",
        "terminal_evidence":"executed-and-observed-counts-retain-complete-rows",
        "bank_identity":"nine-stable-wgpu-handles-and-proven-first-step-color-uniform-allocation",
        "window":"one physics timestep, one solver time subdivision; PGS iterations update the same impulse"}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    schema: String,
    links: Vec<String>,
    object_id: String,
    support_id: String,
    minimum_signed_distance_m: f64,
}

impl Request {
    pub(super) fn validate(&self, engine: &Engine) -> Result<()> {
        capability()?;
        ensure!(
            self.schema == SCHEMA && engine.backend_name == "webgpu" && engine.fixed,
            "Unsupported solver observation schema, backend or base"
        );
        ensure!(
            engine
                .state
                .rbd_sim_params(0)
                .context("Missing solver params")?
                .num_solver_iterations
                == 1,
            "A final constraint bank represents only one time subdivision"
        );
        ensure!(
            !self.links.is_empty()
                && self.links.len() <= 4
                && self.links.iter().collect::<HashSet<_>>().len() == self.links.len(),
            "An observation requires one to four distinct collision links"
        );
        ensure!(
            !engine.dofs.is_empty()
                && engine.dofs.len() == engine.controllers.len()
                && engine.dofs.len() <= MAX_DOFS,
            "Unsupported observed DOF layout"
        );
        ensure!(
            self.minimum_signed_distance_m.is_finite()
                && (-1.0..=0.0).contains(&self.minimum_signed_distance_m),
            "Expected a finite nonpositive signed-separation guard in metres"
        );
        let world = engine.state.rbd_world(0);
        for name in &self.links {
            let i = engine
                .links
                .iter()
                .position(|n| n == name)
                .context("Unknown observation link")?;
            ensure!(
                !world.bodies[engine.link_bodies[i]].colliders().is_empty(),
                "Observed link has no collision geometry"
            );
        }
        for (name, dynamic) in [(&self.object_id, true), (&self.support_id, false)] {
            let obj = engine.objects.get(name).context("Unknown observed body")?;
            let body = &world.bodies[obj.handle.context("Observed body has no physics handle")?];
            ensure!(
                obj.dynamic == dynamic
                    && (if dynamic {
                        body.is_dynamic()
                    } else {
                        body.is_fixed()
                    })
                    && !body.colliders().is_empty(),
                "Expected a free load and fixed support with collision geometry"
            );
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq)]
struct BankState<H = wgpu::Buffer> {
    generation: u64,
    buffers: Value,
    stable_handles: BTreeMap<&'static str, H>,
    deterministic: bool,
    color_uniforms: usize,
    needed_uniforms: usize,
    solver_layout: Value,
}

impl<H: PartialEq> BankState<H> {
    fn record(&self, tick: u64, phase: &str) -> Value {
        json!({"tick":tick,"phase":phase,"generation":self.generation,"buffers":self.buffers,
            "deterministic":self.deterministic,"num_color_uniforms":self.color_uniforms,
            "needed_color_uniforms":self.needed_uniforms,"solver_layout":self.solver_layout,
            "stable_wgpu_handle_banks":self.stable_handles.keys().collect::<Vec<_>>()})
    }

    fn cold_uniform_allocation(&self, tick: u64, next: &Self) -> bool {
        // Pinned RbdPipeline::step calls ensure_color_uniforms once before solving.
        // Its 0 -> needed allocation consumes exactly one monotonically increasing
        // generation. Replacing solved contact slabs consumes another generation.
        tick == 1
            && self.deterministic
            && next.deterministic
            && self.color_uniforms == 0
            && self.needed_uniforms >= 3
            && self.needed_uniforms == next.needed_uniforms
            && next.color_uniforms == self.needed_uniforms
            && self.generation.checked_add(1) == Some(next.generation)
            && self.solver_layout == next.solver_layout
            && self.buffers == next.buffers
            && self.stable_handles.len() == 9
            && self.stable_handles == next.stable_handles
    }
}

#[derive(Debug)]
pub(crate) struct TerminalObservation(pub Value);
impl std::fmt::Display for TerminalObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Solver observation stopped: {}", self.0["stopped"])
    }
}
impl std::error::Error for TerminalObservation {}

struct IntervalEvidence {
    start: u64,
    requested: u64,
    executed: u64,
    rows: Vec<Value>,
    descriptors: Vec<Value>,
    stopped: Option<Value>,
}
impl IntervalEvidence {
    fn new(start: u64, requested: u64) -> Self {
        Self {
            start,
            requested,
            executed: 0,
            rows: Vec::with_capacity(requested as usize),
            descriptors: Vec::new(),
            stopped: None,
        }
    }
    fn stop(&mut self, tick: u64, phase: &str, message: String) {
        self.stopped = Some(json!({"tick":tick,"phase":phase,"reason":message}));
    }
    fn after_step<H: PartialEq>(
        &mut self,
        tick: u64,
        previous: &mut BankState<H>,
        current: Result<BankState<H>>,
        minimum: f64,
        sample: impl FnOnce() -> Result<(Value, f64)>,
    ) -> bool {
        self.executed = tick - self.start;
        let current = match current {
            Ok(state) => state,
            Err(e) => {
                self.stop(tick, "post_step_descriptor", format!("{e:#}"));
                return false;
            }
        };
        if &current != previous {
            let accepted = previous.cold_uniform_allocation(tick, &current);
            let mut audit = current.record(tick, "post_simulate_before_read");
            audit["accepted_cold_uniform_allocation"] = json!(accepted);
            audit["replaced_stable_handles"] = json!(
                previous
                    .stable_handles
                    .iter()
                    .filter(|(name, old)| current.stable_handles.get(**name) != Some(*old))
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>()
            );
            self.descriptors.push(audit);
            if !accepted {
                self.stop(tick,"post_step_bank_changed","Solver allocation identity or observed buffer layout changed without a certified cold-uniform transition".into());
                return false;
            }
            *previous = current;
        }
        let (row, distance) = match sample() {
            Ok(value) => value,
            Err(e) => {
                self.stop(tick, "read_solver_rows", format!("{e:#}"));
                return false;
            }
        };
        self.rows.push(row);
        if distance < minimum {
            self.stopped = Some(
                json!({"phase":"post_state_guard","reason":"signed_distance","tick":tick,
                "actual_m":distance,"minimum_m":minimum}),
            );
            return false;
        }
        true
    }
    fn finish(self, snapshot: Option<Value>) -> Result<Value> {
        let complete = self.stopped.is_none();
        ensure!(
            !complete
                || (self.rows.len() as u64 == self.requested
                    && self.executed == self.requested
                    && snapshot.is_some()),
            "Incomplete observation at normal return"
        );
        let result = json!({"schema":SCHEMA,"complete":complete,"owner_invalidated":!complete,
            "start_tick":self.start,"last_completed_physics_tick":self.start+self.executed,"stopped":self.stopped,
            "requested_substeps":self.requested,"executed_substeps":self.executed,"observed_substeps":self.rows.len(),
            "substeps":self.rows,"buffer_descriptors":self.descriptors,"snapshot":snapshot});
        if complete {
            Ok(result)
        } else {
            Err(TerminalObservation(result).into())
        }
    }
}

fn descriptor<T: DeviceValue>(buf: &GpuBuffer<T>, logical: u64, required: u64) -> Result<Value> {
    let flags = buf.usage();
    let actual = match buf {
        GpuBuffer::WebGpu(b) => b.size(),
        _ => bail!("Observed backend has no WebGPU buffer descriptor"),
    };
    let width = std::mem::size_of::<T>() as u64;
    let bytes = (buf.len() as u64)
        .checked_mul(width)
        .context("Readback byte range overflow")?;
    ensure!(
        required > 0
            && required <= logical
            && logical == buf.len() as u64
            && bytes == actual
            && bytes % 4 == 0
            && bytes <= MAX_BANK_BYTES,
        "Invalid observation buffer extent or byte budget"
    );
    ensure!(
        flags.contains(khal::BufferUsages::COPY_SRC | khal::BufferUsages::STORAGE)
            && !flags.contains(khal::BufferUsages::MAP_READ),
        "Observation source must be a copyable storage buffer"
    );
    Ok(
        json!({"usage_bits":flags.bits(),"element_bytes":width,"elements":logical,"required_elements":required,"bytes":bytes}),
    )
}

fn check_motor(
    row: &MultibodyJointConstraint,
    id: usize,
    link: u32,
    axis: u8,
    effort: f32,
    dt: f32,
) -> Result<()> {
    ensure!(
        row.kind == 2
            && row.dof_id as usize == id
            && row._kind_extra == (link | ((axis as u32) << 16)),
        "Motor row/DOF mapping mismatch"
    );
    let cap = effort * dt;
    let tolerance = 8. * f32::EPSILON * cap.max(1e-6);
    ensure!(
        [
            cap,
            row.impulse,
            row.inv_lhs,
            row.rhs,
            row.rhs_wo_bias,
            row.impulse_lo,
            row.impulse_hi,
            row.cfm_coeff,
            row.cfm_gain
        ]
        .iter()
        .all(|v| v.is_finite())
            && cap > 0.,
        "Nonfinite motor row or impulse cap"
    );
    ensure!(
        (row.impulse_hi - cap).abs() <= tolerance
            && (row.impulse_lo + cap).abs() <= tolerance
            && row.impulse.abs() <= cap + tolerance,
        "Motor impulse does not respect its actual effort limit times the physics timestep"
    );
    Ok(())
}

fn check_rigid_bound(bound: usize, links: u64, indices: u64) -> Result<()> {
    ensure!(
        (bound as u64) < links.min(indices) && bound <= MAX_ROWS,
        "Ambiguous or oversized active rigid contact bound"
    );
    Ok(())
}

impl Engine {
    fn observation_bank_state(&self) -> Result<BankState> {
        let r = self.state.rbd.as_ref().context("Missing observation RBD")?;
        let m = r.multibodies();
        ensure!(
            m.num_batches() == 1 && m.multibodies_per_batch() == 1,
            "Observation requires a single fixed multibody"
        );
        let links = m.links_per_batch() as u64;
        let dofs = m.dofs_per_batch() as u64;
        let contacts = m.contact_constraints_capacity() as u64;
        let body_count = self
            .state
            .rbd_world(0)
            .bodies
            .iter()
            .map(|(h, _)| {
                self.state
                    .rigid_body_gpu_index(0, h)
                    .context("Missing native body index")
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .max()
            .context("No observation bodies")? as u64
            + 1;
        let mut result = BTreeMap::new();
        let mut handles = BTreeMap::new();
        macro_rules! bank {
            ($name:literal,$tensor:expr,$min:expr) => {{
                let tensor = $tensor;
                // Old/new rigid constraints alternate every step. Their three
                // current read banks have validated extents and allocator guards.
                // The other nine are stable resources; hold strong wgpu references.
                if !matches!(
                    $name,
                    "rigid_contact_links" | "rigid_contact_indices" | "rigid_contact_tiles"
                ) {
                    let GpuBuffer::WebGpu(handle) = tensor.buffer() else {
                        bail!("Stable observation handles require WebGPU")
                    };
                    handles.insert($name, handle.clone());
                }
                result.insert(
                    $name,
                    descriptor(tensor.buffer(), tensor.len(), $min)
                        .with_context(|| format!("Invalid readback descriptor: {}", $name))?,
                );
            }};
        }
        bank!("multibody_info", m.multibody_info(), 1);
        bank!("links_static", m.links_static(), links * LS_QUADS as u64);
        bank!(
            "links_workspace",
            m.links_workspace(),
            links * WS_QUADS as u64
        );
        bank!("dof_state", m.dof_state(), 7 * dofs);
        bank!("body_poses", r.body_poses(), body_count);
        bank!(
            "joint_constraints",
            m.joint_constraints(),
            m.joint_constraints_per_batch() as u64
        );
        bank!("contact_constraints", m.contact_constraints(), contacts);
        bank!(
            "contact_jac_cols",
            m.contact_jac_cols(),
            2 * contacts * dofs
        );
        bank!("free_body_vels", r.vels(), body_count);
        let rigid = r.rigid_contact_constraints();
        bank!("rigid_contact_links", &rigid.links, 1);
        bank!("rigid_contact_indices", &rigid.constraint_indices, 1);
        match &rigid.tiles {
            nexus3d::rbd::dynamics::ContactTiles::Coulomb(t) => bank!("rigid_contact_tiles", t, 1),
            nexus3d::rbd::dynamics::ContactTiles::Simplified(t) => {
                bank!("rigid_contact_tiles", t, 1)
            }
        }
        ensure!(
            handles.len() == 9 && result.len() == 12,
            "Incomplete observed WebGPU bank inventory"
        );
        let key = r.graph_key(1);
        let pgs = m.num_internal_pgs_iterations();
        // Exact dim3 rbd_step.rs 'needed' expression. Abort on arithmetic
        // overflow instead of qualifying an unrepresentable solver topology.
        let mut needed = key
            .max_colors
            .checked_add(2)
            .context("Color count overflow")?
            .max(3);
        for count in [
            key.joints_num_colors,
            key.mb_imp_joint_num_colors,
            pgs.min(32),
        ] {
            needed = needed.max(count.checked_add(1).context("Color count overflow")?);
        }
        Ok(BankState {
            generation: key.generation,
            buffers: json!(result),
            stable_handles: handles,
            deterministic: r.deterministic(),
            color_uniforms: key.num_color_uniforms,
            needed_uniforms: needed as usize,
            solver_layout: json!({"steps_per_frame":key.steps_per_frame,"num_batches":key.num_batches,
                "active_colliders":key.num_active_colliders,"colliders_per_batch":key.num_colliders_per_batch,
                "max_colors":key.max_colors,"contacts_capacity":key.contacts_capacity,"pairs_capacity":key.collision_pairs_capacity,
                "solver_iterations":key.num_solver_iterations,"internal_pgs":pgs,"rigid_inert":key.rb_contacts_inert,
                "joints_num_colors":key.joints_num_colors,"joints_empty":key.joints_empty,"mb_empty":key.multibodies_empty,
                "mb_constraint_capacity":key.mb_contact_constraints_capacity,"mb_joint_colors":key.mb_imp_joint_num_colors,
                "fused_color_dispatches":key.fused_color_dispatches}),
        })
    }

    pub(super) fn observation_info(&self, request: &Request) -> Result<Value> {
        let state = self.observation_bank_state()?;
        let (load, _) = self.observed_load(request, false)?;
        Ok(
            json!({"capability":capability()?,"generation":state.generation,"buffers":state.buffers,
                "bank_state":state.record(self.ticks,"describe"),"load":load,"tick":self.ticks,"sequence":self.sequence}),
        )
    }

    pub(super) fn observed_interval(
        &mut self,
        request: &Request,
        count: u64,
        slew: (&[f32], &[f32], &[f32]),
        runtime_started: &mut bool,
    ) -> Result<Value> {
        ensure!(
            (1..=MAX_STEPS).contains(&count),
            "An observed interval must have one to eight physics steps"
        );
        let mut evidence = IntervalEvidence::new(self.ticks, count);
        let mut phase = "before_interval_descriptor";
        *runtime_started = true;
        let attempt =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Option<Value>> {
                let mut previous = self.observation_bank_state()?;
                evidence
                    .descriptors
                    .push(previous.record(self.ticks, "before_interval"));
                phase = "advance_physics";
                self.advance(count, Some(slew), runtime_started, |engine, substep| {
                    evidence.executed = substep;
                    phase = "post_step_descriptor";
                    let current = engine.observation_bank_state();
                    let keep_going = evidence.after_step(
                        engine.ticks,
                        &mut previous,
                        current,
                        request.minimum_signed_distance_m,
                        || {
                            phase = "read_solver_rows";
                            engine.measurement_cache.get_mut().take();
                            engine.observed_substep(request, substep)
                        },
                    );
                    phase = "advance_physics";
                    Ok(keep_going)
                })?;
                if evidence.stopped.is_some() {
                    return Ok(None);
                }
                phase = "final_snapshot";
                Ok(Some(self.snapshot()?))
            }));
        let error = match attempt {
            Ok(Ok(snapshot)) => return evidence.finish(snapshot),
            Ok(Err(e)) => format!("{e:#}"),
            Err(_) => "Native observation panicked; see the owned process log".into(),
        };
        let dispatch_uncertain = phase == "advance_physics";
        let failed_tick = self.ticks.saturating_add(u64::from(dispatch_uncertain));
        evidence.stop(failed_tick, phase, error);
        if dispatch_uncertain {
            evidence.stopped.as_mut().unwrap()["failed_step_completion_unconfirmed"] = json!(true);
        }
        evidence.finish(None)
    }

    fn observed_substep(&self, request: &Request, index: u64) -> Result<(Value, f64)> {
        let r = self.state.rbd.as_ref().context("Missing RBD state")?;
        let mb = r.multibodies();
        let infos = pollster::block_on(self.backend.slow_read_vec(mb.multibody_info().buffer()))?;
        let n = self.controllers.len();
        ensure!(
            infos.len() == 1 && infos[0].first_dof == 0 && infos[0].ndofs as usize == n,
            "Unexpected coordinate owner"
        );
        let info = &infos[0];
        let layout = self.measurement_layout()?;
        let statics = ls_soa_to_structs(&layout.statics, layout.batches.num_batches);
        let (owner, _, slots) = self
            .state
            .multibody_link_slots(0, self.root)
            .context("Missing multibody link slots")?;
        let by_body: HashMap<_, _> = slots.into_iter().collect();
        let by_slot: HashMap<_, _> = self
            .links
            .iter()
            .zip(&self.link_bodies)
            .map(|(name, b)| {
                Ok((
                    *by_body.get(b).context("Unmapped multibody link")?,
                    name.as_str(),
                ))
            })
            .collect::<Result<_>>()?;
        ensure!(
            by_slot.len() == self.links.len(),
            "Duplicate observed link slots"
        );
        let object_ids: HashMap<_, _> = self
            .objects
            .iter()
            .filter_map(|(name, obj)| obj.handle.map(|handle| (name, handle)))
            .map(|(name, handle)| {
                let id = self
                    .state
                    .rigid_body_gpu_index(0, handle)
                    .context("Unmapped environment body")?;
                Ok((id, name.as_str()))
            })
            .collect::<Result<_>>()?;
        ensure!(
            object_ids.len() == self.objects.values().filter(|o| o.handle.is_some()).count(),
            "Duplicate environment body mapping"
        );
        let joints =
            pollster::block_on(self.backend.slow_read_vec(mb.joint_constraints().buffer()))?;
        let mut motors = BTreeMap::new();
        let mut other_joints = Vec::new();
        let mut names = vec![""; n];
        let start = info.first_constraint as usize;
        let length = info.max_constraints as usize;
        ensure!(
            length <= MAX_ROWS,
            "Joint constraint slab exceeds observation budget"
        );
        let end = start.checked_add(length).context("Joint range overflow")?;
        for (i, row) in joints
            .get(start..end)
            .context("Joint slab outside readback")?
            .iter()
            .enumerate()
        {
            if row.kind == 0 {
                continue;
            }
            let id = row.dof_id as usize;
            if row.kind != 2 {
                ensure!(
                    matches!(row.kind, 1 | 3 | 4 | 5)
                        && id < n
                        && [row.impulse, row.rhs, row.inv_lhs]
                            .iter()
                            .all(|v| v.is_finite()),
                    "Invalid active joint constraint"
                );
                other_joints.push(json!({"slot":start+i,"kind":row.kind,"active":row.kind!=3,
                    "dof":id,"impulse":row.impulse,"rhs":row.rhs,"inv_lhs":row.inv_lhs}));
                continue;
            }
            let a = self
                .actuated
                .iter()
                .position(|&d| d == id)
                .context("Motor DOF outside declared actuators")?;
            let dof = self.dofs.get(id).context("Missing observed DOF")?;
            let slot = *by_body
                .get(&self.link_bodies[dof.link])
                .context("Missing motor link")?;
            let link = statics
                .get((info.first_link + slot) as usize)
                .context("Missing static motor link")?;
            ensure!(
                link.ndofs == 1
                    && link.assembly_id as usize == id
                    && link.data.locked_axes & (1u32 << dof.axis) == 0,
                "Motor axis differs from its native static assembly"
            );
            let controller = &self.controllers[a];
            check_motor(
                row,
                id,
                slot,
                dof.axis,
                controller.effort,
                self.timestep as f32,
            )?;
            names[id] = &controller.name;
            let entry = json!({"slot":start+i,"dof":id,"axis":dof.axis,"link":self.links[dof.link],"link_slot":slot,
                "impulse_units":if dof.axis<3 {"N.s"} else {"N.m.s"},"effort_limit":controller.effort,
                "raw_solver_lambda":row.impulse,"applied_generalized_impulse":-row.impulse,
                "impulse_lo":row.impulse_lo,"impulse_hi":row.impulse_hi,"rhs":row.rhs,
                "rhs_wo_bias":row.rhs_wo_bias,"inv_lhs":row.inv_lhs,"cfm_coeff":row.cfm_coeff,"cfm_gain":row.cfm_gain});
            ensure!(
                motors.insert(&controller.name, entry).is_none(),
                "Duplicate motor row"
            );
        }
        ensure!(
            motors.len() == n && names.iter().all(|s| !s.is_empty()),
            "Missing active observed motor rows"
        );
        let start = info.contact_constraint_start as usize;
        let count = info.contact_constraint_count as usize;
        ensure!(
            count <= MAX_ROWS,
            "Active contact range exceeds observation budget"
        );
        let end = start.checked_add(count).context("Contact range overflow")?;
        let mut contacts = Vec::new();
        if count > 0 {
            let bank = pollster::block_on(
                self.backend
                    .slow_read_vec(mb.contact_constraints().buffer()),
            )?;
            let columns =
                pollster::block_on(self.backend.slow_read_vec(mb.contact_jac_cols().buffer()))?;
            let stride = mb.dofs_per_batch() as usize;
            ensure!(
                stride >= n && end <= bank.len() && end <= columns.len() / (2 * stride),
                "Invalid contact/Jacobian extent"
            );
            for (i, c) in bank[start..end].iter().enumerate() {
                if c.kind == 0 {
                    continue;
                }
                ensure!(
                    c.multibody_id == owner && matches!(c.kind, 1 | 2),
                    "Unexpected active contact owner or kind"
                );
                let normal = bank[start..end]
                    .get(c.normal_constraint_slot as usize)
                    .context("Contact normal reference outside active range")?;
                ensure!(
                    normal.kind == 1
                        && normal.multibody_id == owner
                        && normal.link_id == c.link_id
                        && normal.link_id_b == c.link_id_b
                        && normal.free_body_id == c.free_body_id,
                    "Contact references a different manifold partner"
                );
                let slot = start + i;
                let col = slot * 2 * stride;
                let j = &columns[col..col + n];
                let minv_j = &columns[col + stride..col + stride + n];
                let link = by_slot
                    .get(&c.link_id)
                    .context("Primary contact link missing")?;
                let (other_link, object) = if c.free_body_id == u32::MAX {
                    (
                        Some(
                            *by_slot
                                .get(&c.link_id_b)
                                .context("Self-contact partner missing")?,
                        ),
                        None,
                    )
                } else {
                    (
                        None,
                        Some(
                            *object_ids
                                .get(&c.free_body_id)
                                .context("Free contact partner missing")?,
                        ),
                    )
                };
                let scalars = [
                    c.impulse,
                    c.rhs,
                    c.rhs_wo_bias,
                    c.inv_lhs,
                    c.base_dist,
                    c.free_body_im,
                    c.friction_coeff,
                    c.cfm_factor,
                ];
                ensure!(
                    scalars.iter().chain(j).chain(minv_j).all(|x| x.is_finite())
                        && [c.lin_jac, c.ang_jac, c.ii_ang_jac, c.local_p1, c.local_p2]
                            .iter()
                            .all(|v| v.is_finite()),
                    "Nonfinite contact evidence"
                );
                contacts.push(json!({"slot":slot,"normal_relative_slot":c.normal_constraint_slot,"kind":c.kind,"link":link,
                    "link_slot":c.link_id,"other_link":other_link,"object":object,"object_gpu_id":c.free_body_id,
                    "other_inverse_mass":c.free_body_im,"impulse":c.impulse,"base_dist":c.base_dist,"inv_lhs":c.inv_lhs,
                    "rhs":c.rhs,"rhs_wo_bias":c.rhs_wo_bias,"friction":c.friction_coeff,"cfm_factor":c.cfm_factor,
                    "lin_jac":c.lin_jac.to_array(),"ang_jac":c.ang_jac.to_array(),"free_inverse_inertia_times_ang_jac":c.ii_ang_jac.to_array(),
                    "local_p1":c.local_p1.to_array(),"local_p2":c.local_p2.to_array(),"J":j,"MinvJ":minv_j}));
            }
        }
        let snap = self.snapshot()?;
        let (load, mut gap) = self.observed_load(request, true)?;
        let mut pairs = Vec::new();
        for object in [&request.object_id, &request.support_id] {
            let geo = self.geometry(json!({"links":request.links,"object_id":object}))?;
            let values = geo["pairs"].as_array().context("Missing link geometry")?;
            ensure!(
                values.len() == request.links.len(),
                "Incomplete post-state geometry"
            );
            for v in values {
                let distance = v["signed_distance_m"]
                    .as_f64()
                    .context("Unavailable signed distance")?;
                ensure!(distance.is_finite(), "Nonfinite signed distance");
                gap = gap.min(distance);
                pairs.push(v.clone());
            }
        }
        Ok((
            json!({"tick":self.ticks,"control_sequence":self.sequence,"control_substep":index,"end_time":self.ticks as f64*self.timestep,
            "dt":self.timestep,"positions":snap["positions"],"velocities":snap["velocities"],
            "actuator_names":self.controllers.iter().map(|c|&c.name).collect::<Vec<_>>(),"applied_coordinates":self.targets,
            "pd_feedforward_coordinates":self.motor_targets,"jacobian_dof_order":names,"motors":motors,"other_joint_rows":other_joints,
            "contact_start":start,"contact_count_including_inactive":count,"contact_rows":contacts,"post_state_sat":pairs,"load":load}),
            gap,
        ))
    }

    fn observed_load(&self, request: &Request, include_contacts: bool) -> Result<(Value, f64)> {
        let object = self.objects[&request.object_id]
            .handle
            .context("Missing observed load handle")?;
        let support = self.objects[&request.support_id]
            .handle
            .context("Missing observed support handle")?;
        let oid = self
            .state
            .rigid_body_gpu_index(0, object)
            .context("Load has no GPU index")?;
        let sid = self
            .state
            .rigid_body_gpu_index(0, support)
            .context("Support has no GPU index")?;
        let world = self.state.rbd_world(0);
        let b = &world.bodies[object];
        let s = &world.bodies[support];
        let mass = &b.mass_properties().local_mprops;
        let inertia = mass.reconstruct_inertia_matrix().to_cols_array();
        let principal = mass.principal_inertia();
        ensure!(
            mass.mass().is_finite()
                && mass.mass() > 0.
                && mass.local_com.is_finite()
                && principal.is_finite()
                && principal.min_element() > 0.
                && inertia.iter().all(|v| v.is_finite()),
            "Invalid imported load mass properties"
        );
        let measured = self.post_measurement()?;
        let pose = measured
            .poses
            .get(oid as usize)
            .context("Missing measured load pose")?;
        let table = measured
            .poses
            .get(sid as usize)
            .context("Missing measured support pose")?;
        let r = self
            .state
            .rbd
            .as_ref()
            .context("Missing rigid-body state")?;
        let vels = pollster::block_on(self.backend.slow_read_vec(r.vels().buffer()))?;
        let velocity = vels
            .get(oid as usize)
            .context("Missing measured load velocity")?;
        let com = pose.transform_point(mass.local_com);
        let origin_velocity = velocity.linear + velocity.angular.cross(pose.translation - com);
        ensure!(
            com.is_finite()
                && origin_velocity.is_finite()
                && velocity.linear.is_finite()
                && velocity.angular.is_finite(),
            "Nonfinite rigid-body pose or velocity"
        );
        let mut signed = f64::INFINITY;
        for a in b.colliders() {
            let a = &world.colliders[*a];
            let pa = *pose * a.position_wrt_parent().copied().unwrap_or_default();
            for z in s.colliders() {
                let z = &world.colliders[*z];
                let pz = *table * z.position_wrt_parent().copied().unwrap_or_default();
                let d = crate::geometry::signed_separation(&pa, a.shape(), &pz, z.shape())?;
                ensure!(d.is_finite(), "Nonfinite load/support distance");
                signed = signed.min(d);
            }
        }
        ensure!(
            signed.is_finite(),
            "Missing load/support collision geometry"
        );
        let rigid = if include_contacts {
            self.observed_rigid_contacts(oid, sid)?
        } else {
            Value::Null
        };
        Ok((
            json!({"id":request.object_id,"support_id":request.support_id,"object_gpu_id":oid,"support_gpu_id":sid,
            "dynamic":b.is_dynamic(),"support_fixed":s.is_fixed(),"mass_kg":mass.mass(),"inertia_com_body_kg_m2_cols":inertia,
            "inertia_frame":"body_local_axes_about_center_of_mass",
            "local_com":mass.local_com.to_array(),"world_com":com.to_array(),"world_from_origin":scene::matrix(pose),
            "world_from_support":scene::matrix(table),"linear_at_com_m_s":velocity.linear.to_array(),
            "angular_world_rad_s":velocity.angular.to_array(),"derived_origin_velocity_m_s":origin_velocity.to_array(),
            "load_support_signed_m":signed,"rigid_contacts":rigid}),
            signed,
        ))
    }

    fn observed_rigid_contacts(&self, object: u32, support: u32) -> Result<Value> {
        let r = self.state.rbd.as_ref().context("Missing rigid contacts")?;
        let bank = r.rigid_contact_constraints();
        // Upstream reads its private ContactPlan scalar first. A returned range shorter
        // than both input buffers proves zip(...).take(bound) did not truncate it.
        let rows = pollster::block_on(r.read_rigid_contact_impulses(&self.backend))?;
        let bound = rows.len();
        check_rigid_bound(bound, bank.links.len(), bank.constraint_indices.len())?;
        let valid_ids = self
            .state
            .rbd_world(0)
            .bodies
            .iter()
            .map(|(h, _)| {
                self.state
                    .rigid_body_gpu_index(0, h)
                    .context("Unmapped rigid solver body")
            })
            .collect::<Result<HashSet<_>>>()?;
        let mut active = 0;
        let mut pairs = Vec::new();
        for (i, row) in rows.into_iter().enumerate() {
            let n = row.len as usize;
            ensure!(
                n <= 4
                    && n == row.normal_impulse.len()
                    && n == row.tangent_impulse.len()
                    && row
                        .normal_impulse
                        .iter()
                        .chain(row.tangent_impulse.iter().flatten())
                        .all(|v| v.is_finite())
                    && row.dir_a.is_finite()
                    && row.inv_mass_a.is_finite()
                    && row.inv_mass_b.is_finite()
                    && row.twist_impulse.is_finite()
                    && row.friction.is_finite(),
                "Invalid rigid constraint or point count"
            );
            if n == 0 {
                continue;
            }
            ensure!(
                row.body_a != row.body_b
                    && valid_ids.contains(&row.body_a)
                    && valid_ids.contains(&row.body_b),
                "Unmapped active rigid constraint"
            );
            active += 1;
            if (row.body_a == object && row.body_b == support)
                || (row.body_b == object && row.body_a == support)
            {
                pairs.push(json!({"slot":i,"body_a":row.body_a,"body_b":row.body_b,"active_points":n,
                    "normal_on_a":row.dir_a.to_array(),"inverse_mass_a":row.inv_mass_a.to_array(),"inverse_mass_b":row.inv_mass_b.to_array(),
                    "normal_impulses_Ns":row.normal_impulse,"tangent_impulses_Ns":row.tangent_impulse,
                    "twist_impulse":row.twist_impulse,"friction":row.friction}));
            }
        }
        Ok(
            json!({"source":"nexus.public.read_rigid_contact_impulses/contact_plan.bound","bound":bound,
            "active_slots":active,"inactive_slots":bound-active,"requested_pair_rows":pairs}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_banks() -> BankState<usize> {
        BankState {
            generation: 17,
            buffers: json!({"contact_constraints":32,"rigid_contact_links":16}),
            deterministic: true,
            color_uniforms: 0,
            needed_uniforms: 9,
            solver_layout: json!({"pairs_capacity":32}),
            stable_handles: [
                "multibody_info",
                "links_static",
                "links_workspace",
                "dof_state",
                "body_poses",
                "joint_constraints",
                "contact_constraints",
                "contact_jac_cols",
                "free_body_vels",
            ]
            .into_iter()
            .enumerate()
            .map(|(id, name)| (name, id))
            .collect(),
        }
    }

    #[test]
    fn first_step_proves_the_uniform_allocation_then_uses_the_new_baseline() {
        let mut before = fixture_banks();
        let mut after = before.clone();
        after.generation += 1;
        after.color_uniforms = after.needed_uniforms;
        let mut evidence = IntervalEvidence::new(0, 8);
        for tick in 1..=8 {
            assert!(
                evidence.after_step(tick, &mut before, Ok(after.clone()), -0.002, || Ok((
                    json!({"tick":tick}),
                    0.
                )))
            );
        }
        let result = evidence.finish(Some(json!({}))).unwrap();
        assert_eq!(result["observed_substeps"], 8);
        assert_eq!(result["buffer_descriptors"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["buffer_descriptors"][0]["accepted_cold_uniform_allocation"],
            true
        );
    }

    #[test]
    fn cold_exception_requires_allocation_proof_and_the_nine_original_handles() {
        for fault in [
            "late",
            "uncounted",
            "second_increment",
            "wrong_count",
            "warm",
            "nondeterministic",
            "changed_topology",
            "changed_descriptor",
            "same_size_new_handle",
            "handles_missing",
            "different_needed",
        ] {
            let mut before = fixture_banks();
            if fault == "warm" {
                before.color_uniforms = 1
            }
            if fault == "nondeterministic" {
                before.deterministic = false
            }
            if fault == "handles_missing" {
                before.stable_handles.remove("dof_state");
            }
            let mut after = before.clone();
            after.color_uniforms = after.needed_uniforms;
            after.generation += 1;
            match fault {
                "uncounted" => after.generation -= 1,
                "second_increment" => after.generation += 1,
                "wrong_count" => after.color_uniforms += 1,
                "different_needed" => after.needed_uniforms += 1,
                "changed_topology" => after.solver_layout["pairs_capacity"] = json!(31),
                "changed_descriptor" => after.buffers["rigid_contact_links"] = json!(17),
                "same_size_new_handle" => {
                    after.stable_handles.insert("dof_state", 99);
                }
                _ => (),
            }
            let tick = if fault == "late" { 2 } else { 1 };
            let mut evidence = IntervalEvidence::new(tick - 1, 8);
            assert!(
                !evidence.after_step(tick, &mut before, Ok(after), -0.002, || panic!(
                    "read after unproven transition: {fault}"
                ))
            );
            let result = evidence
                .finish(None)
                .unwrap_err()
                .downcast::<TerminalObservation>()
                .unwrap()
                .0;
            assert_eq!(result["observed_substeps"], 0);
            assert_eq!(result["stopped"]["phase"], "post_step_bank_changed");
            if fault == "same_size_new_handle" {
                assert_eq!(
                    result["buffer_descriptors"][0]["replaced_stable_handles"],
                    json!(["dof_state"])
                );
            }
        }
    }

    #[test]
    fn replacing_either_slab_stops_before_any_read_of_the_replacement() {
        for failed in [1, 4] {
            for bank in [
                "contact_constraints",
                "rigid_contact_links",
                "generation_only",
            ] {
                let mut initial = fixture_banks();
                let mut evidence = IntervalEvidence::new(40, 8);
                evidence.descriptors.push(
                    json!({"tick":40,"generation":initial.generation,"buffers":initial.buffers}),
                );
                let mut read = 0;
                let mut simulated = 0;
                for step in 1..=8 {
                    simulated += 1;
                    let mut actual = initial.clone();
                    if step == failed {
                        if bank == "generation_only" {
                            actual.generation += 1
                        } else {
                            actual.buffers[bank] = json!(64)
                        }
                    }
                    if !evidence.after_step(40 + step, &mut initial, Ok(actual), -0.002, || {
                        read += 1;
                        Ok((json!({"tick":40+step}), 0.))
                    }) {
                        break;
                    }
                }
                let error = evidence
                    .finish(None)
                    .unwrap_err()
                    .downcast::<TerminalObservation>()
                    .unwrap()
                    .0;
                assert_eq!((simulated, read), (failed, failed - 1));
                assert_eq!(error["observed_substeps"], failed - 1);
                assert_eq!(error["executed_substeps"], failed);
                assert_eq!(error["last_completed_physics_tick"], 40 + failed);
                assert_eq!(error["stopped"]["tick"], 40 + failed);
                assert_eq!(error["stopped"]["phase"], "post_step_bank_changed");
                assert_eq!(error["buffer_descriptors"].as_array().unwrap().len(), 2);
                assert!(error["snapshot"].is_null());
            }
        }
    }

    #[test]
    fn capture_faults_preserve_prior_rows_and_physics_tick_without_another_step() {
        for fault in [
            "descriptor",
            "nonfinite motor",
            "wrong DOF mapping",
            "unproven rigid bound",
        ] {
            let mut initial = fixture_banks();
            let mut evidence = IntervalEvidence::new(70, 8);
            let mut reads = 0;
            for i in 1..=8 {
                let state = if i == 3 && fault == "descriptor" {
                    Err(anyhow::anyhow!(fault))
                } else {
                    Ok(initial.clone())
                };
                if !evidence.after_step(70 + i, &mut initial, state, -0.002, || {
                    reads += 1;
                    if i == 3 {
                        bail!(fault)
                    }
                    Ok((json!({"tick":70+i}), 0.))
                }) {
                    break;
                }
            }
            let record = evidence
                .finish(None)
                .unwrap_err()
                .downcast::<TerminalObservation>()
                .unwrap()
                .0;
            assert_eq!(record["stopped"]["reason"], fault);
            assert_eq!(record["executed_substeps"], 3);
            assert_eq!(record["substeps"], json!([{"tick":71},{"tick":72}]));
            assert_eq!(record["last_completed_physics_tick"], 73);
            assert_eq!(record["observed_substeps"], 2);
            assert_eq!(reads, if fault == "descriptor" { 2 } else { 3 });
        }
    }

    #[test]
    fn distance_guard_preserves_its_own_completed_sample() {
        let mut initial = fixture_banks();
        let actual = initial.clone();
        let mut evidence = IntervalEvidence::new(7, 8);
        assert!(
            !evidence.after_step(8, &mut initial, Ok(actual), -0.002, || Ok((
                json!({"tick":8}),
                -0.0021
            )))
        );
        let record = evidence
            .finish(None)
            .unwrap_err()
            .downcast::<TerminalObservation>()
            .unwrap()
            .0;
        assert_eq!(record["observed_substeps"], 1);
        assert_eq!(record["stopped"]["phase"], "post_state_guard");
        assert_eq!(record["stopped"]["actual_m"], -0.0021);
        assert!(record["snapshot"].is_null());
    }

    #[test]
    fn only_a_strictly_bounded_complete_public_rigid_range_is_accepted() {
        assert!(check_rigid_bound(0, 64, 64).is_ok());
        assert!(check_rigid_bound(127, 256, 128).is_ok());
        assert!(check_rigid_bound(128, 256, 128).is_err());
        assert!(check_rigid_bound(128, 128, 256).is_err());
        assert!(check_rigid_bound(MAX_ROWS + 1, 8192, 8192).is_err());
    }

    #[test]
    fn effort_is_bound_to_the_actual_motor_link_axis_dof_and_substep() {
        let row = MultibodyJointConstraint {
            kind: 2,
            dof_id: 4,
            _kind_extra: 31 | (1 << 16),
            impulse_lo: -0.02,
            impulse_hi: 0.02,
            impulse: 0.013,
            ..Default::default()
        };
        assert!(check_motor(&row, 4, 31, 1, 8.0, 0.0025).is_ok());
        for (id, link, axis, dt) in [
            (3, 31, 1, 0.0025),
            (4, 30, 1, 0.0025),
            (4, 31, 2, 0.0025),
            (4, 31, 1, 0.02),
        ] {
            assert!(check_motor(&row, id, link, axis, 8.0, dt).is_err());
        }
        let bad = MultibodyJointConstraint {
            impulse: f32::NAN,
            ..row
        };
        assert!(check_motor(&bad, 4, 31, 1, 8.0, 0.0025).is_err());
    }
}
