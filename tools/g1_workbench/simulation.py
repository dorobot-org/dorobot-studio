"""Single-owner G1 simulation over Nexus with a replaceable rendering adapter."""
from dataclasses import replace
import copy
import io
import json
import math
import time
import numpy as np
from PIL import Image

from assets import ASSETS
from nexus_physics import NexusPhysics
from ur3_hand_e_core import HandERuntimeModel
from physics_contract import physics_contract
from rendering import SceneDescription, SceneSnapshot, create_renderer
from scene_profiles import default_view, observation_contract,DEFAULT_SENSOR_PROFILE,SENSOR_PROFILES,is_rgbd_sensor_profile
from spatial import wxyz_from_rotation

CAMERAS = ('head', 'left_wrist', 'right_wrist')
ARM_PARTS = ('shoulder_pitch', 'shoulder_roll', 'shoulder_yaw', 'elbow',
             'wrist_roll', 'wrist_pitch', 'wrist_yaw')
ACTION_NAMES = [f'{side}_{part}_joint' for side in ('left','right') for part in ARM_PARTS]+['left_gripper','right_gripper']
DEFAULT_OBSERVATION_PROFILE = DEFAULT_SENSOR_PROFILE


def png(rgb):
    stream = io.BytesIO()
    Image.fromarray(rgb).save(stream, format='PNG', compress_level=1)
    return stream.getvalue()


class Simulation:
    action_names = tuple(ACTION_NAMES)
    robot_model = None

    def __init__(self, render=True, *, renderer_factory=None,
                 observation_profile=DEFAULT_OBSERVATION_PROFILE, physics_factory=NexusPhysics,
                 environment=None, robot_model=None):
        self._profile(observation_profile)
        hand_e = isinstance(robot_model, HandERuntimeModel)
        if hand_e and (environment is None or not is_rgbd_sensor_profile(observation_profile)):
            raise ValueError('Hand-E requires an explicit scene and calibrated RGB-D v2 profile')
        from environment_catalog import load_environment,environment_contract
        self.environment=load_environment('flat') if environment is None else environment
        self.environment_contract=environment_contract(self.environment)
        self.robot_model = robot_model
        physics_args = dict(base_mode='fixed')
        if hand_e or self.environment['id'] != 'flat':
            physics_args['environment'] = self.environment
        if robot_model is None:
            self.action_names = list(ACTION_NAMES)
            self.assembly = json.loads((ASSETS/'assembly.json').read_text(encoding='utf-8'))
            assets = {'assembly': ASSETS/'assembly.json'}
        elif hand_e:
            physics_args.update(robot_model=robot_model, deterministic=True)
            self.action_names = list(robot_model.action_names)
            self.assembly = dict(cameras=robot_model.sensor_sampling)
            assets = dict(robot_model.prepared.robot_assets, assembly=robot_model.asset_root/'assembly.json')
        else:
            from g1_23_model import CustomDex1Model
            if not isinstance(robot_model, CustomDex1Model):
                raise ValueError('Expected a prepared manipulation robot model')
            physics_args['robot_model'] = robot_model
            self.action_names = list(robot_model.action_names)
            self.assembly = robot_model.assembly
            assets = dict(assembly=robot_model.asset_root/'assembly.json',
                robot_urdf=robot_model.portable_urdf, robot_mesh_root=robot_model.asset_root)
        self.physics = physics_factory(**physics_args)
        self.path, self.digest = self.physics.path, self.physics.digest
        self.names = list(self.physics.names)
        self.ranges = self.physics.ranges.copy()
        self.action_ids = [self.names.index(name) for name in self.action_names[:-2]]
        self.scene_description = SceneDescription(self.digest,
            dict(assets, urdf=self.path),
            self.assembly['cameras'], observation_profile=observation_profile,
            environment=self.environment if hand_e or self.environment['id']!='flat' else None)
        self.renderer_factory = renderer_factory or (lambda scene: create_renderer(scene, backend='nexus'))
        self.renderer = None
        try:
            self.renderer = self.renderer_factory(self.scene_description) if render else None
        except BaseException:
            self.physics.close()
            raise
        self.camera = default_view(base_mode='fixed')
        if self.environment['id']!='flat':
            view=self.environment['overview']
            self.camera.lookat=np.asarray(view['lookat'],dtype=float)
            for key in ('distance','azimuth','elevation'):setattr(self.camera,key,float(view[key]))
        self.goal = self._reset_targets()
        self._record_target_command('initialize')
        self.target = None

    @staticmethod
    def _profile(name):
        if name not in SENSOR_PROFILES:
            raise ValueError('Nexus execution requires its versioned sensor profile; legacy MuJoCo observations are not interchangeable')
        return observation_contract(name)

    @property
    def time(self):
        return self.physics.time

    @property
    def sequence(self):
        return self.physics.sequence

    def set_observation_profile(self, name):
        self._profile(name)
        if isinstance(self.robot_model, HandERuntimeModel) and not is_rgbd_sensor_profile(name):
            raise ValueError('Hand-E requires its calibrated RGB-D v2 profile')
        if name == self.scene_description.observation_profile:
            return
        updated = replace(self.scene_description, observation_profile=name)
        renderer = self.renderer_factory(updated) if self.renderer is not None else None
        old = self.renderer
        self.scene_description, self.renderer = updated, renderer
        if old is not None:
            old.close()

    def reset(self, *, joint_positions=None, object_poses=None):
        goal = self._reset_targets(joint_positions) if isinstance(self.robot_model, HandERuntimeModel) else None
        if joint_positions is None and object_poses is None:self.physics.reset()
        else:self.physics.reset(joint_positions=joint_positions,object_poses=object_poses)
        self.goal = self.physics.targets.copy() if goal is None else goal
        self._record_target_command('reset')
        self.target = None
        self.task_diagnostics=None
        self.fixed_task_targets={}

    def _reset_targets(self, joint_positions=None):
        if not isinstance(self.robot_model, HandERuntimeModel):
            return self.physics.targets.copy()
        named = self.robot_model.prepared.targets(self.robot_model.home_action)
        if joint_positions:
            named.update(joint_positions)
            self.robot_model.centered_targets(named)
        return np.array([named[n] for n in self.names], dtype=float)

    def prepare(self):
        """Compile native first-step kernels before accepting user commands.

        The preparation tick is discarded. It is never a recorded observation
        or user-visible simulation tick, and renderer/sensor configuration is
        left untouched.
        """
        before = self.state()
        started = time.monotonic()
        self.step(.02)
        self.reset()
        after = self.state()
        for key in ('sim_time', 'sequence', 'model_sha256', 'physics_contract',
                    'observation_profile', 'camera_calibration', 'renderer',
                    'joint_positions', 'joint_velocities', 'commanded_positions',
                    'target_positions', 'motor_targets', 'target', 'end_effectors',
                    'environment_contract','world_from_objects'):
            if before.get(key) != after.get(key):
                raise RuntimeError(f'Physics preparation did not restore Home: {key}')
        return dict(phase='ready', seconds=time.monotonic()-started,
                    discarded_steps=1, restored_home=True)

    def hold(self):
        self.goal = (self.robot_model.hold_targets(self.names, self.physics.positions)
                     if isinstance(self.robot_model, HandERuntimeModel) else self.physics.positions.copy())
        for name,value in getattr(self,'fixed_task_targets',{}).items():self.goal[self.names.index(name)]=value
        self._record_target_command('hold')

    def _record_target_command(self,kind):
        """Audit goal generation without advancing or changing the plant."""
        physics=getattr(self,'physics',None)
        self.target_command_provenance=dict(schema='dorobot.target-command-generation.v1',
            revision=getattr(self,'target_command_provenance',{}).get('revision',0)+1,
            kind=kind,sequence=getattr(physics,'sequence',None),sim_time=getattr(physics,'time',None),
            semantics='target_positions is the requested goal for the next physics step; action is the already executed slewed command')

    def _action_vector(self, values):
        if isinstance(self.robot_model, HandERuntimeModel):
            return np.array(self.robot_model.logical(self.names, values), dtype=np.float32)
        grippers = []
        for side in ('left', 'right'):
            first = values[self.names.index(f'{side}_dex1_finger_joint_1')]
            if self.robot_model is None:
                grippers.append(first)
            else:
                second = values[self.names.index(f'{side}_dex1_finger_joint_2')]
                grippers.append(self.robot_model.width(first, second))
        return np.array([*values[self.action_ids], *grippers], dtype=np.float32)

    def action(self):
        return self._action_vector(self.physics.commanded)

    def observation(self):
        return self._action_vector(self.physics.positions)

    def command(self, joints):
        if not isinstance(joints, dict) or not joints:
            raise ValueError('Joints must be a nonempty name-to-SI-target map')
        if isinstance(self.robot_model, HandERuntimeModel):
            self.goal = self.robot_model.command_targets(self.names, self.goal, joints)
            self._record_target_command('command')
            return
        updates = self.goal.copy()
        for name, value in joints.items():
            if isinstance(value, bool) or not isinstance(value, (int,float)) or not math.isfinite(value):
                raise ValueError(f'Nonfinite or nonnumeric joint target: {name}')
            if name in ('left_gripper','right_gripper'):
                names = [f'{name.split("_")[0]}_dex1_finger_joint_{i}' for i in (1,2)]
                if self.robot_model is not None:
                    value = self.robot_model.slide(value)
            else:
                names = [name]
            for joint in names:
                if joint not in self.names:
                    raise ValueError(f'Unknown actuator: {joint}')
                i = self.names.index(joint)
                if not self.ranges[i,0] <= value <= self.ranges[i,1]:
                    raise ValueError(f'{joint} out of range {self.ranges[i].tolist()}')
                updates[i] = value
        self.goal = updates
        self._record_target_command('command')

    def apply_action(self, action):
        if isinstance(self.robot_model, HandERuntimeModel):
            from ur3_hand_e_adapter import vector
            values = vector(action, len(self.action_names), 'Hand-E policy action')
            self.command(dict(zip(self.action_names, values, strict=True)))
            return
        values = np.asarray(action, dtype=float)
        if values.shape != (len(self.action_names),) or not np.isfinite(values).all():
            raise ValueError(f'Policy action must be {len(self.action_names)} finite joint-position values')
        self.command(dict(zip(self.action_names, values.tolist())))

    def step(self, dt=.02, *, action_rates=None):
        rates = self.physics.speeds
        if action_rates is not None:
            if not isinstance(self.robot_model, HandERuntimeModel):
                raise ValueError('Explicit logical slew rates require the Hand-E model')
            named = self.robot_model.rates_by_name(action_rates)
            rates = [named[n] for n in self.names]
        self.physics.step_position_slew(self.goal, rates, dt)

    def pose(self, side):
        if side not in ('left','right'):
            raise ValueError('Choose the left or right arm')
        if self.robot_model is None:
            matrix = self.physics.transforms[f'{side}_dex1_base_link']
            position = (matrix @ np.array([.12,0.,0.,1.]))[:3]
        elif isinstance(self.robot_model, HandERuntimeModel):
            matrix = self.physics.transforms[self.robot_model.arm(side)[1]]
            position = matrix[:3,3]
        else:
            matrix = self.physics.transforms[f'{side}_grasp_tcp']
            position = matrix[:3,3]
        q = wxyz_from_rotation(matrix[:3,:3])
        return dict(position=position.tolist(), quaternion_xyzw=[*q[1:].tolist(), float(q[0])])

    def state(self):
        from robot_contracts import simulation_contract
        robot=simulation_contract(self)
        value=dict(schema='dorobot.g1-runtime.v1', model_sha256=self.digest, base_mode='fixed',
            robot_profile_id=robot['profile_id'],robot_contract=robot,
            physics_contract=copy.deepcopy(self.robot_model.physics_contract) if isinstance(self.robot_model, HandERuntimeModel) else physics_contract('fixed'), physics_engine=dict(self.physics.identity),
            observation_profile=observation_contract(self.scene_description.observation_profile),
            sim_time=self.time, sequence=self.sequence, joint_names=list(self.names),
            joint_positions=self.physics.positions.tolist(), joint_velocities=self.physics.velocities.tolist(),
            commanded_positions=self.physics.commanded.tolist(), target_positions=self.goal.tolist(),
            motor_targets=self.physics.motor_targets.tolist(),
            feedforward_torque_estimate=self.physics.feedforward_torque_estimate.tolist(),
            feedforward_semantics='URDF static gravity estimate, not measured motor torque',
            action_names=list(self.action_names), observation=self.observation().tolist(), action=self.action().tolist(),
            target_command_provenance=copy.deepcopy(getattr(self,'target_command_provenance',None)),
            end_effectors={side:self.pose(side) for side in ('left','right')}, target=self.target,
            cameras=list(CAMERAS), camera_calibration=self.assembly['cameras'],
            environment_contract=dict(self.environment_contract),
            world_from_objects={key:value.tolist() for key,value in getattr(self.physics,'world_from_objects',{}).items()},
            renderer=self.renderer.info() if self.renderer else None)
        if isinstance(self.robot_model, HandERuntimeModel):
            value.update(robot_profile=self.robot_model.profile, assembly_sha256=self.robot_model.assembly_sha256,
                         sensor_sampling_contract=copy.deepcopy(self.robot_model.sensor_sampling),
                         hand_e_measured=copy.deepcopy(self.physics.hand_e_measured),
                         hand_e_control=self.robot_model.control_provenance())
            value['hand_e_control']['last_applied_request'] = copy.deepcopy(self.physics.hand_e_last_control)
        elif self.robot_model is not None:
            value['robot_profile']=self.robot_model.profile
            value['assembly_identity']=self.robot_model.assembly['identity']
            value['assembly_sha256']=self.robot_model.contract['assembly_sha256']
            value['sensor_sampling_contract']=copy.deepcopy(self.robot_model.sensor_sampling)
        if getattr(self,'task_diagnostics',None) is not None:value['task_diagnostics']=copy.deepcopy(self.task_diagnostics)
        return value

    def visual_revision(self):
        return self.sequence, self.time, repr(self.target), self.scene_description.observation_profile

    def render_snapshot(self):
        transforms = {name: matrix.tolist() for name,matrix in self.physics.transforms.items()}
        optical_links = (self.robot_model.optical_links() if isinstance(self.robot_model, HandERuntimeModel)
                         else {name: f'{name}_camera_optical' for name in CAMERAS})
        return SceneSnapshot(self.digest, self.sequence, self.time,
            dict(zip(self.names,self.physics.positions.tolist())), transforms,
            {name:transforms[link] for name, link in optical_links.items()},
            None if self.target is None else dict(side=self.target['side'], position=list(self.target['position'])),
            environment=dict(contract=dict(self.environment_contract),
                world_from_objects={key:value.tolist() for key,value in getattr(self.physics,'world_from_objects',{}).items()}))

    def render_frame(self, snapshot, name, depth=False):
        if self.renderer is None:
            raise RuntimeError('Renderer disabled')
        frame = self.renderer.render(snapshot, name, self.camera, depth=depth)
        frame.validate(self.scene_description, snapshot, name, depth,self.camera)
        return frame

    def render(self, name='overview', depth=False):
        frame = self.render_frame(self.render_snapshot(), name, depth)
        return frame.depth if depth else frame.rgb

    def capture(self):
        state, snapshot = self.state(), self.render_snapshot()
        from rendering import renderer_provenance
        state['renderer'] = renderer_provenance(state.get('renderer'))
        images, depths = {}, {}
        for name in CAMERAS:
            frame = self.render_frame(snapshot, name, True)
            images[name] = frame.rgb
            spec = self.assembly['cameras'][name]
            depths[name] = np.where((frame.depth >= spec['near']) & (frame.depth <= spec['far']),
                                    frame.depth, 0.).astype(np.float32)
        state['world_from_optical'] = snapshot.world_from_optical
        return state, images, depths

    def ik(self, side, position):
        return self.physics.solve_ik(side, position)

    def ik_grasp_axis(self, side, position, jaw_axis, *, initial=None, local_point=None):
        """Solve for a point in the device TCP frame and the tool's closing axis."""
        from pose_ik import solve_grasp_axis
        if self.robot_model is None or side not in ('left','right'):
            raise ValueError('Grasp-axis motion requires the custom 23-axis model and a named arm')
        names,link,point=self.robot_model.arm(side)
        if local_point is not None:
            point=local_point
        values=dict(zip(self.names,self.physics.positions.tolist()))
        if initial is not None:
            if not isinstance(initial,dict) or set(initial)-set(names):
                raise ValueError('Grasp-axis IK initial values must name the selected arm')
            values.update(initial)
        result=solve_grasp_axis(self.physics._kinematics,values,link,names,
            self.ranges[[self.names.index(n) for n in names]],position,jaw_axis,local_point=point)
        if result.position_error>.002 or result.rotation_error>.035:
            raise ValueError(f'Grasp-axis waypoint outside tolerance ({result.position_error:.4f} m, {result.rotation_error:.4f} rad)')
        return result.joints

    def ik_pose(self,side,position,rotation,initial=None,*,local_point=None):
        if side not in ('left','right'):raise ValueError('Choose the left or right arm')
        if self.physics.base_mode!='fixed':raise ValueError('This pose motion profile requires a fixed robot base')
        from pose_ik import solve_pose
        if self.robot_model is None:
            names=[f'{side}_{part}_joint' for part in ARM_PARTS]
            link=f'{side}_dex1_base_link'
            if local_point is None:local_point=(.12,0.,0.)
        else:
            names,link,point=self.robot_model.arm(side)
            if local_point is None:local_point=point
        values=dict(zip(self.names,self.physics.positions.tolist()))
        if initial is not None:
            if not isinstance(initial,dict) or set(initial)-set(names):raise ValueError('Pose IK initial values must name the selected arm')
            values.update(initial)
        result=solve_pose(self.physics._kinematics,values,link,names,
            self.ranges[[self.names.index(n) for n in names]],position,rotation,local_point=local_point)
        if result.position_error>.005 or result.rotation_error>.04:raise ValueError(f'Pose motion cannot reach its waypoint ({result.position_error:.4f} m, {result.rotation_error:.4f} rad)')
        return result.joints

    def close(self):
        try:
            if self.renderer is not None:
                self.renderer.close()
                self.renderer = None
        finally:
            self.physics.close()
