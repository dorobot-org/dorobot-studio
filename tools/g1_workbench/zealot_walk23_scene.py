"""Bind every displayed link to a measured 23-hinge body in its normalized basis."""
import copy
import json
import xml.etree.ElementTree as ET

import numpy as np
from environment_catalog import environment_contract, load_environment
from local_paths import same_real_path
from nexus_model import forward_kinematics, visual_descriptions, xyz
from prepare_g1_23_assets import OUTPUT, checked_file
from rendering import SceneDescription, create_renderer
from scene_profiles import DEFAULT_SENSOR_PROFILE, default_view, observation_contract
from spatial import rotation_from_wxyz, transform
import zealot_walk23_contract as contract
import zealot_walk23_stack as stack
from zealot_scene import LiveReferenceView


def bindings():
    path = stack.DATA/'g1-23-zealot.xml'
    root = ET.parse(path).getroot()
    native = {}
    hinges = {}
    def visit(body, parent):
        q = [float(v) for v in body.get('quat','1 0 0 0').split()]
        pose = parent @ transform(xyz(body.get('pos')), rotation_from_wxyz(q))
        name = body.attrib['name']
        native[name] = pose
        for joint in body.findall('joint'):
            hinges[joint.attrib['name']] = (name,pose[:3,:3]@xyz(joint.get('axis')))
        for child in body.findall('body'):
            visit(child,pose)
    visit(root.find('worldbody/body'),np.eye(4))
    urdf = ET.parse(contract.URDF).getroot()
    original = forward_kinematics({},'floating',native['pelvis'],urdf_path=contract.URDF)
    joints = {j.find('child').attrib['link']:j for j in urdf.findall('joint')}
    owners = {}
    for name,pose in original.items():
        owner = name
        while owner not in native:
            joint = joints[owner]
            if joint.get('type') != 'fixed':
                raise ValueError(f'Unmeasured moving visual link {owner}')
            owner = joint.find('parent').attrib['link']
        owners[name] = (owner,np.linalg.inv(native[owner])@pose)
    if len(native)!=24 or len(hinges)!=23:
        raise ValueError('23-axis visual topology changed')
    for name,(body,axis) in hinges.items():
        joint = joints[body]
        if (joint.get('name') != name or np.linalg.norm(native[body][:3,3]-original[body][:3,3])>1e-6
                or np.linalg.norm(axis-original[body][:3,:3]@xyz(joint.find('axis').get('xyz')))>1e-6):
            raise ValueError(f'Normalized pivot or hinge axis differs for {name}')
    return owners


def walk23_visuals(scene):
    if (not same_real_path(scene.assets.get('zealot_walk23'),stack.DATA/'g1-23-zealot.xml')
            or not same_real_path(scene.assets.get('robot_urdf'),contract.URDF)):
        raise ValueError('Unknown walk23 scene assets')
    owners = bindings()
    declared = json.loads((contract.URDF.parent/'sources.json').read_bytes())
    approved = {f['path']:f['sha256'] for f in declared['files']}
    result = []
    for visual in visual_descriptions(urdf_path=contract.URDF):
        owner,correction = owners[visual['link']]
        if visual['kind']=='mesh':
            path = visual['parameters']['filename']
            checked_file(OUTPUT/path, approved[path])
        result.append(dict(visual, link=owner,pose=correction@visual['pose']))
    return result


def render_frame(state,identity):
    poses = {name:transform(p,rotation_from_wxyz([q[3],*q[:3]])).tolist()
             for name,p,q in zip(state['body_names'],state['body_positions'],state['body_rotations_xyzw'])}
    return dict(state,world_from_links=poses,model_sha256=contract.scene_digest(identity),
                reference=identity,base_mode='floating',cameras=[],world_from_optical={},
                terminal_reason=('fall' if state['fell'] else 'native termination' if state['terminal'] else None),
                source='native Zealot walk23 measured state, 23 hinges and 24 body transforms')


class LiveWalk23View(LiveReferenceView):
    def __init__(self,frame,*,renderer_factory=create_renderer,head_observer=True):
        self.model_contract = frame['reference']
        if self.model_contract != contract.reference_identity():
            raise ValueError('Walk23 scene does not match the installed robot or native model contract')
        self.digest = contract.scene_digest(self.model_contract)
        self.path = stack.DATA/'g1-23-zealot.xml'
        self.environment = load_environment('flat')
        self.environment_contract = environment_contract(self.environment)
        camera = copy.deepcopy(self.model_contract['robot']['observer']['calibration'])
        parent = camera['parent']
        owner,corr = bindings()[parent]
        if owner not in frame['world_from_links']:
            raise ValueError('23-axis head camera requires a measured torso')
        local = corr@transform(camera['position'], np.array(camera['rotation']))
        camera.update(parent=owner,original_parent=parent,position=local[:3,3].tolist(),
                      rotation=local[:3,:3].tolist(),observer_only=True)
        self.head_binding = (owner,local) if head_observer else None
        self.scene = SceneDescription(self.digest,{'zealot_walk23':self.path,'robot_urdf':contract.URDF,
                        'robot_mesh_root':OUTPUT},{'head':camera} if head_observer else {},
                        base_mode='floating',observation_profile=DEFAULT_SENSOR_PROFILE,environment=self.environment)
        self.scene_description = self.scene
        self.renderer = renderer_factory(self.scene)
        self.camera = default_view(base_mode='floating')
        self.frames = [frame]
        self.times = [frame['sim_time']]
        self.index = 0
        self.play_time = frame['sim_time']
        self.job_id = 'live-zealot-walk23'
        self.episode = 0
        self.follow_robot = True
        self.camera_motion_revision = 0
        self._follow_closed = False
        self.follow_anchor = self._camera_anchor(frame)
        self.follow_offset = np.array([0.,0.,float(self.camera.lookat[2])])
        self.camera.lookat = self.follow_anchor + self.follow_offset

    def state(self):
        result=super().state()
        result['observer_profile']=observation_contract(self.scene.observation_profile)
        return result


class RecordedWalk23Playback(LiveWalk23View):
    """Replay measured states. No camera images were saved by the native evaluator."""
    def __init__(self,frames,*,job_id,episode,renderer_factory=create_renderer):
        from zealot_walk23_native import validate_state
        if not isinstance(frames,list) or not frames:
            raise ValueError('Walk23 playback requires measured frames')
        identity = contract.reference_identity()
        digest = contract.scene_digest(identity)
        previous = None
        for frame in frames:
            validate_state(frame,frame,'state',list(contract.COMMAND))
            if frame.get('reference')!=identity or frame.get('model_sha256')!=digest:
                raise ValueError('Walk23 replay scene differs from its model')
            if previous and (frame['epoch']!=previous['epoch'] or frame['sequence']<=previous['sequence'] or previous['terminal']):
                raise ValueError('Walk23 replay has a reset, stale frame or post-terminal state')
            measured = render_frame(frame,identity)['world_from_links']
            if frame.get('world_from_links')!=measured:
                raise ValueError('Walk23 recorded transforms disagree with measured body poses')
            previous = frame
        super().__init__(frames[0],renderer_factory=renderer_factory,head_observer=False)
        self.frames = frames
        self.times = [f['sim_time'] for f in frames]
        self.job_id,self.episode = job_id,episode

    def advance(self,dt):
        from zealot_scene import RecordedReferencePlayback
        return RecordedReferencePlayback.advance(self,dt)

    def state(self):
        return dict(self.frames[self.index],cameras=[],camera_calibration={},renderer=self.renderer.info(),
                    mode='recorded-observation')

    def info(self):
        return dict(mode='recorded-state',robot_profile=contract.RUNNER,job_id=self.job_id,
                    episode=self.episode,index=self.index,total=len(self.frames),
                    duration=self.times[-1]-self.times[0],live_policy=False)
