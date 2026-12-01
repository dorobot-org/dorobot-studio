"""Detached Python view of the pinned Rust Nexus simulation process.

Rust owns dynamics, measured state, target updates and all physics substeps.
Python retains the engine-neutral kinematics used by workbench workflows.
"""
import copy
import math
import os
import sys
import threading

import numpy as np

from assets import ROOT
from nexus_model import BASE_HEIGHT, controller_recipe, home_position, model_contract, write_scene, scene_document, joint_limits
from kinematics import URDFKinematics
from spatial import rotation_from_wxyz, transform
from native_simulation import NativeSimulation
from ur3_hand_e_core import HandERuntimeModel


from measurement_provenance import native_measurement_profile


class NexusPhysics:
    def __init__(self, base_mode='fixed', backend=None, timestep=.0025, environment=None, deterministic=False,solver_params=None,robot_model=None,native_factory=NativeSimulation):
        if base_mode not in ('fixed', 'floating'):
            raise ValueError('Expected fixed or floating base mode')
        if isinstance(timestep, bool) or not math.isfinite(timestep) or not 0 < timestep <= .02:
            raise ValueError('Nexus timestep must be within (0, 0.02] seconds')
        if type(deterministic) is not bool:
            raise ValueError('Nexus deterministic setting must be boolean')
        from environment_catalog import normalize_solver_params
        scene_solver=(environment or {}).get('physics',{}).get('solver_params')
        if solver_params is not None and scene_solver is not None and normalize_solver_params(solver_params)!=normalize_solver_params(scene_solver):
            raise ValueError('Explicit solver parameters differ from the frozen environment')
        solver_params=scene_solver if solver_params is None else solver_params
        if solver_params is not None:solver_params=normalize_solver_params(solver_params)
        backend = backend or os.environ.get('G1_NEXUS_BACKEND') or ('metal' if sys.platform == 'darwin' else 'webgpu')
        self.base_mode, self.timestep, self.backend = base_mode, float(timestep), backend
        self.environment_document=copy.deepcopy(environment or {'objects':[]})
        self.deterministic = deterministic
        self._owner = threading.current_thread()
        self._closed = False
        self._home_gravity_compensation = False
        self.robot_model = robot_model
        if robot_model is None:
            self.model_contract, self.digest = model_contract(base_mode)
            document = scene_document(base_mode)
            self.path = write_scene(ROOT/'tmp/g1-workbench/nexus-scenes'/base_mode, base_mode)
            canonical_limits = joint_limits()
            recipes_by_name = {name: dict(controller_recipe(name),home=home_position(name)) for name in canonical_limits}
        elif isinstance(robot_model, HandERuntimeModel):
            if base_mode != 'fixed' or not deterministic:
                raise ValueError('Hand-E requires deterministic, fixed-base contact physics')
            config = robot_model.native_config(environment, backend, self.timestep, solver_params)
            init = config.native_init
            self.model_contract, self.digest = copy.deepcopy(robot_model.contract), robot_model.digest
            self.path = robot_model.portable_urdf
            self._kinematics = robot_model.adapter.kinematics
            rates = robot_model.rates_by_name()
            recipes_by_name = {r['name']: dict(r, speed=rates[r['name']]) for r in init['controller']}
            canonical_limits = {name: (r['lower'], r['upper']) for name, r in recipes_by_name.items()}
        else:
            from ur3_model import ArmProbeModel
            from g1_23_model import CustomDex1Model
            if not isinstance(robot_model, (ArmProbeModel, CustomDex1Model)) or base_mode != robot_model.base_mode:
                raise ValueError('Explicit robot model/base mode is unsupported')
            self.model_contract, self.digest = copy.deepcopy(robot_model.contract), robot_model.digest
            document, self.path = robot_model.document, robot_model.path
            canonical_limits = {c['name']: (c['lower'],c['upper']) for c in robot_model.controller}
            recipes_by_name = {c['name']: c for c in robot_model.controller}
        hand_e = isinstance(robot_model, HandERuntimeModel)
        if not hand_e:
            self._kinematics = URDFKinematics(document)
            controller = [dict(name=name, **{key: recipe[key] for key in ('kp','kd','effort','armature','damping')},
                               home=recipe['home'], lower=limits[0], upper=limits[1])
                          for name, limits in canonical_limits.items() for recipe in [recipes_by_name[name]]]
            init=dict(urdf_path=str(self.path), base_mode=base_mode,
                base_height=BASE_HEIGHT if robot_model is None else robot_model.base_height, timestep=self.timestep, backend=backend,
                deterministic=deterministic, environment=environment, controller=controller)
            if robot_model is not None:
                init['robot_contract']=dict(profile=robot_model.profile,joint_names=list(canonical_limits))
            if solver_params is not None:
                if not isinstance(solver_params,dict):raise ValueError('solver_params must be an init-only parameter map')
                init['solver_params']=copy.deepcopy(solver_params)
        self._native = native_factory(variant=init['physics_build']['variant']) if hand_e else native_factory()
        self.joint_types = {joint['name']:joint['kind'] for joint in self._kinematics.parents.values()}
        try:
            result = self._native.request('init',init,timeout=180)
            if hand_e:
                self.hand_e_binding = robot_model.adapter.bind(result, config)
                self.hand_e_last_control = None
                from native_collision_build import source_lock
                engine = result['engine']
                if (engine.get('deterministic') is not True or engine.get('backend') != backend
                        or engine.get('upstream_revision') != source_lock()['revision']):
                    raise ValueError('Native Hand-E backend, deterministic setting or revision differs')
                if result['snapshot']['sequence'] != 0 or result['snapshot']['time'] != 0.:
                    raise ValueError('Native Hand-E initialization must start at Home tick zero')
            self.names, self.link_names = result['names'], result['link_names']
            if (not isinstance(self.names, list) or len(self.names) != len(canonical_limits) or len(set(self.names)) != len(canonical_limits)
                    or set(self.names) != set(canonical_limits)):
                raise RuntimeError('Native joints differ from the selected robot model layout')
            if robot_model is not None and result.get('robot_contract') != init['robot_contract']:
                raise RuntimeError('Native runtime did not confirm the explicit robot contract')
            if (not isinstance(self.link_names, list) or len(set(self.link_names)) != len(self.link_names)
                    or not all(isinstance(name, str) for name in self.link_names)):
                raise RuntimeError('Invalid native link layout')
            self.ranges = np.asarray([canonical_limits[name] for name in self.names], dtype=float)
            recipes = [recipes_by_name[name] for name in self.names]
            self.kp, self.kd, self.effort, self.speeds = [np.asarray([r[key] for r in recipes], dtype=float)
                                                       for key in ('kp', 'kd', 'effort', 'speed')]
            self.identity = dict(result['engine'], timestep=self.timestep,
                kinematics='engine-neutral URDF geometric Jacobian and damped least squares', model_sha256=self.digest)
            if (self.identity.get('id') != 'dimforge.nexus' or self.identity.get('version') != '0.7.0'
                    or self.identity.get('implementation') != 'rust-native'):
                raise RuntimeError('Unexpected native simulation engine identity')
            self._snapshot(result['snapshot'])
        except BaseException:
            self._native.close()
            self._closed = True
            raise

    def _check_owner(self):
        if threading.current_thread() is not self._owner:
            raise RuntimeError('Nexus physics must remain on its owning thread')
        if self._closed:
            raise RuntimeError('Nexus environment is closed')

    def _array(self, value, shape):
        array = np.asarray(value, dtype=float)
        if array.shape != shape or not np.isfinite(array).all():
            raise RuntimeError('Native simulation returned an invalid measured state')
        return array.copy()

    def _targets(self, value):
        self.commanded = self._array(value['commanded'], (len(self.names),))
        self.targets = self.commanded.copy()
        self.motor_targets = self._array(value['motor_targets'], (len(self.names),))
        self.feedforward_torque_estimate = (self.motor_targets-self.targets)*self.kp

    def _snapshot(self, value):
        profile = native_measurement_profile(value.get('measurement'))
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            if value.get('measurement') is None:
                raise ValueError('Hand-E requires native post-state link measurements')
            hand_e_measurement = self.robot_model.measurement(value, self.hand_e_binding)
        previous = getattr(self, 'measurement', None)
        if previous is not None and profile != previous:
            raise RuntimeError('Native measurement profile changed within the live session')
        identity = getattr(self, 'identity', None)
        if identity is not None and 'measurement' in identity and identity['measurement'] != profile:
            raise RuntimeError('Native engine and snapshot measurement profiles disagree')
        count = len(self.link_names)
        self.positions = self._array(value['positions'], (len(self.names),))
        self.velocities = self._array(value['velocities'], (len(self.names),))
        positions = self._array(value['link_positions'], (count, 3))
        quaternions = self._array(value['link_quaternions'], (count, 4))
        if not np.allclose(np.linalg.norm(quaternions, axis=1), 1., atol=.001, rtol=0):
            raise RuntimeError('Native simulation returned invalid link quaternions')
        linear = self._array(value['link_linear_velocities'], (count, 3))
        angular = self._array(value['link_angular_velocities'], (count, 3))
        self.transforms = {name: transform(positions[i], rotation_from_wxyz(quaternions[i]))
                           for i, name in enumerate(self.link_names)}
        self.linear_velocities = {name: linear[i].copy() for i, name in enumerate(self.link_names)}
        self.angular_velocities = {name: angular[i].copy() for i, name in enumerate(self.link_names)}
        self.world_from_objects = {name: self._array(matrix, (4,4)) for name, matrix in value['objects'].items()}
        self._targets(value)
        self.time, self.sequence = value['time'], value['sequence']
        if (isinstance(self.time, bool) or not math.isfinite(self.time) or self.time < 0
                or type(self.sequence) is not int or self.sequence < 0):
            raise RuntimeError('Native simulation returned invalid time/sequence')
        self.measurement = copy.deepcopy(profile)
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            self.hand_e_measured = hand_e_measurement
        # Simulation/LocomotionEnv serialize this identity as physics_engine in
        # runtime states and raw frames. Existing RL metadata also copies this
        # identity; the VLA model/package whitelist is a separate contract.
        # Never assign today's phase to missing historical fields or old files.
        if identity is not None:
            identity['measurement'] = copy.deepcopy(profile)


    def set_gains(self, kp, kd, effort):
        self._check_owner()
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            raise ValueError('Hand-E gains and effort limits are fixed by its controller contract')
        values = [np.asarray(x, dtype=float) for x in (kp, kd, effort)]
        if any(x.shape != (len(self.names),) or not np.isfinite(x).all() for x in values):
            raise ValueError('Gains and effort must match the actuated joint layout')
        if (values[0] < 0).any() or (values[1] < 0).any() or (values[2] <= 0).any():
            raise ValueError('Gains must be nonnegative and effort limits positive')
        result = self._native.request('gains', dict(zip(('kp','kd','effort'), [x.tolist() for x in values])))
        self.kp, self.kd, self.effort = [x.copy() for x in values]
        self._targets(result)

    def reset(self, joint_positions=None, base_yaw=0., object_poses=None):
        self._check_owner()
        if isinstance(base_yaw, bool) or not math.isfinite(base_yaw):
            raise ValueError('Expected finite base yaw')
        if self.base_mode == 'fixed' and base_yaw:
            raise ValueError('A mounted fixed base cannot change its yaw')
        if joint_positions is not None:
            self._validate_joints(joint_positions, allow_empty=True)
            if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
                home = self.robot_model.prepared.targets(self.robot_model.home_action)
                self.robot_model.centered_targets(dict(home, **joint_positions))
        args = dict(base_yaw=base_yaw)
        if joint_positions is not None:
            args['joint_positions'] = joint_positions
        if object_poses is not None:
            if not isinstance(object_poses,dict):raise ValueError('Reset object_poses must be an object-to-rigid-pose map')
            validated={}
            dynamic={item['id'] for item in self.environment_document.get('objects',[]) if item['motion']=='dynamic'}
            for name,value in object_poses.items():
                matrix=np.asarray(value,dtype=float)
                if (name not in dynamic or matrix.shape!=(4,4) or not np.isfinite(matrix).all()
                        or not np.allclose(matrix[3],[0,0,0,1],atol=1e-7,rtol=0)
                        or not np.allclose(matrix[:3,:3].T@matrix[:3,:3],np.eye(3),atol=1e-5,rtol=0)
                        or not np.isclose(np.linalg.det(matrix[:3,:3]),1.,atol=1e-5,rtol=0)):
                    raise ValueError('Only known dynamic objects may receive finite rigid poses at episode reset')
                validated[name]=matrix.tolist()
            args['object_poses']=validated
        self._update_snapshot('reset', args)
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            self.hand_e_last_control = None

    def _update_snapshot(self, operation, args):
        try:
            value = self._native.request(operation, args)
            if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
                expected_sequence = 0 if operation == 'reset' else self.sequence + 1
                expected_time = 0. if operation == 'reset' else self.time + args['dt']
                if value['sequence'] != expected_sequence or not math.isclose(value['time'], expected_time, rel_tol=0, abs_tol=1e-9):
                    raise ValueError('Native Hand-E update returned an unexpected sequence or clock')
            self._snapshot(value)
        except BaseException:
            if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
                self.close()
            raise

    def _read(self):
        self._check_owner()
        self._snapshot(self._native.request('read'))

    def _validate_joints(self, joints, allow_empty=False):
        if not isinstance(joints, dict) or (not joints and not allow_empty):
            raise ValueError('Expected a nonempty joint target map')
        for name, value in joints.items():
            if name not in self.names or isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
                raise ValueError(f'Invalid joint target: {name}')
            i = self.names.index(name)
            if not self.ranges[i, 0] <= value <= self.ranges[i, 1]:
                raise ValueError(f'Joint target out of range: {name}')

    def command(self, joints):
        self._check_owner()
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            raise ValueError('Hand-E commands use the bounded 20 ms slew protocol')
        self._validate_joints(joints)
        self._targets(self._native.request('command', dict(joints=joints)))

    def hold(self):
        self.command(dict(zip(self.names, self.positions.tolist())))

    def _step_count(self, dt):
        self._check_owner()
        if isinstance(dt, bool) or not math.isfinite(dt):
            raise ValueError('Expected a finite control period')
        count = round(dt/self.timestep)
        if count < 1 or count > 400 or abs(count*self.timestep-dt) > 1e-8:
            raise ValueError('Control period must be a bounded multiple of physics timestep')
        return count

    def step(self, dt=.02):
        self._step_count(dt)
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            raise ValueError('Hand-E physics advances through its 20 ms slew protocol')
        self._snapshot(self._native.request('step', dict(dt=dt)))

    def step_position_slew(self, targets, rates, dt=.02):
        if self.base_mode != 'fixed':
            raise ValueError('The position-slew controller is a fixed-base contract')
        self._step_count(dt)
        goal, rates = np.asarray(targets, dtype=float), np.asarray(rates, dtype=float)
        if (goal.shape != self.targets.shape or rates.shape != self.targets.shape
                or not np.isfinite(goal).all() or not np.isfinite(rates).all()
                or (rates <= 0).any() or (goal < self.ranges[:,0]).any()
                or (goal > self.ranges[:,1]).any()):
            raise ValueError('Invalid bounded position-slew command')
        if isinstance(getattr(self, 'robot_model', None), HandERuntimeModel):
            args = self.robot_model.slew(self.hand_e_binding, self.positions, goal, rates, dt)
            self._update_snapshot('slew', args)
            self.hand_e_last_control = dict(sequence=self.sequence, dt=args['dt'], joint_names=list(self.names),
                                            requested_rates=args['rates'], requested_feedforward=args['torque'])
            return
        finger_names = [name for name in self.names if 'finger' in name]
        holding = self._kinematics.gravity_torques(dict(zip(self.names,self.positions.tolist())), finger_names)
        torque = np.zeros_like(self.targets)
        for name in finger_names:
            i = self.names.index(name)
            torque[i] = np.clip(holding[name], -min(self.effort[i], .2*self.kp[i]), min(self.effort[i], .2*self.kp[i]))
        if getattr(self, '_home_gravity_compensation', False):
            try:
                for side in ('left','right'):
                    for name, value in self.gravity_torques(side).items():
                        if name not in self.names or name in finger_names or 'wrist' in name:continue
                        i = self.names.index(name)
                        if not math.isfinite(value) or abs(value)>self.effort[i]:
                            raise ValueError('Home gravity estimate exceeds the existing effort limit: '+name)
                        torque[i] = value
            except BaseException:
                self._home_gravity_compensation = False
                raise
        try:self._snapshot(self._native.request('slew', dict(targets=goal.tolist(), rates=rates.tolist(), dt=dt, torque=torque.tolist())))
        except BaseException:
            self._home_gravity_compensation = False
            raise

    def set_home_gravity_compensation(self, enabled):
        """Owner-thread Home scope only; normal G1 slew remains finger-only."""
        self._check_owner()
        if type(enabled) is not bool:raise ValueError('Home gravity scope must be boolean')
        previous = getattr(self, '_home_gravity_compensation', False)
        model = getattr(self, 'robot_model', None)
        self._home_gravity_compensation = enabled and (model is None or str(model.profile).startswith('g1'))
        return previous

    def solve_ik(self, side, position, rotation=None, initial=None, iterations=100):
        self._check_owner()
        if side not in ('left', 'right'):
            raise ValueError('Choose the left or right arm')
        target = np.asarray(position, dtype=float)
        if target.shape != (3,) or not np.isfinite(target).all():
            raise ValueError('Expected a finite target position')
        if isinstance(iterations, bool) or not isinstance(iterations, int) or not 1 <= iterations <= 1000:
            raise ValueError('IK iteration budget must be within 1..1000')
        names, tcp_link, tcp_point = self._arm(side)
        values = dict(zip(self.names, self.positions.tolist()))
        if initial is not None:
            if not isinstance(initial, dict) or set(initial)-set(names):
                raise ValueError('IK initial pose must name only the selected arm joints')
            for name, value in initial.items():
                if isinstance(value, bool) or not math.isfinite(value):
                    raise ValueError('Nonfinite IK initial position')
                values[name] = value
        solved = self._kinematics.solve(values, tcp_link, names,
            self.ranges[[self.names.index(n) for n in names]], target, rotation,
            local_point=tcp_point,
            base_pose=self.transforms['pelvis'] if self.base_mode == 'floating' else None,
            iterations=iterations)
        if solved.position_error > .03 or (rotation is not None and solved.rotation_error > .1):
            raise ValueError('Target pose cannot be reached within the selected arm limits')
        return solved.joints

    def tcp_forward(self, side, joint_positions=None):
        self._check_owner()
        if side not in ('left', 'right'):
            raise ValueError('Choose the left or right arm')
        values = dict(zip(self.names, self.positions.tolist()))
        if joint_positions:
            if set(joint_positions)-set(self.names):
                raise ValueError('Unknown kinematic joint position')
            values.update(joint_positions)
        _, tcp_link, tcp_point = self._arm(side)
        pose, _ = self._kinematics.forward(values, tcp_link,
            local_point=tcp_point,
            base_pose=self.transforms['pelvis'] if self.base_mode == 'floating' else None)
        return pose

    def diagnostic_contacts(self):
        """Blocking diagnostic readback from the last native physics substep."""
        self._check_owner()
        return self._native.request('contacts')

    def diagnostic_geometry(self,links,object_id):
        """Current imported collision proxies at measured GPU poses; no dynamics mutation."""
        self._check_owner()
        return self._native.request('geometry',dict(links=list(links),object_id=object_id))

    def close(self):
        self._home_gravity_compensation = False
        if self._closed:
            return
        self._check_owner()
        try:
            self._native.close()
        finally:
            self._closed = True

    def gravity_torques(self, side, joint_positions=None):
        self._check_owner()
        if side not in ('left','right'):
            raise ValueError('Choose the left or right arm')
        names, _, _ = self._arm(side)
        values = dict(zip(self.names,self.positions.tolist()))
        if joint_positions:
            values.update(joint_positions)
        return self._kinematics.gravity_torques(values,names,
            base_pose=self.transforms['pelvis'] if self.base_mode=='floating' else None)

    def _arm(self, side):
        model = getattr(self, 'robot_model', None)
        if model is not None:
            return model.arm(side)
        return ([f'{side}_{part}_joint' for part in ('shoulder_pitch','shoulder_roll',
            'shoulder_yaw','elbow','wrist_roll','wrist_pitch','wrist_yaw')], f'{side}_dex1_base_link', [.12,0.,0.])
