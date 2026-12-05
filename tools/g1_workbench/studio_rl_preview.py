"""Pinned 23-axis RL assets before loading a native measured policy session."""
import copy
import hashlib
import json
import math
import xml.etree.ElementTree as ET
import numpy as np

from workspace_preview import WorkspacePreview
from environment_catalog import environment_contract
from rendering import SceneDescription,create_renderer
from scene_profiles import DEFAULT_SENSOR_PROFILE,default_view,observation_contract
from spatial import transform,rotation_from_rpy,rotation_from_wxyz
from nexus_model import xyz
from native_ppo_profiles import binding
from prepare_g1_23_assets import OUTPUT
from zealot_walk23_scene import bindings


def _preview_root(path,identity):
    """Place pelvis-local rest assets using their validated native import contract."""
    placement=json.loads(path.with_name('g1-23-import.json').read_bytes())
    robot=identity['robot']
    if (not isinstance(placement,dict)
            or placement.get('schema')!='dorobot.zealot-official23-import.v2'
            or placement.get('source_sha256')!=robot['urdf_sha256']
            or placement.get('asset_sha256')!=robot['sha256']
            or hashlib.sha256(path.read_bytes()).hexdigest()!=robot['sha256']):
        raise ValueError('RL preview placement differs from its pinned body import contract')
    height=placement.get('spawn_root_z')
    if type(height) not in (int,float) or not math.isfinite(height) or height<=0:
        raise ValueError('RL preview spawn_root_z must be a finite positive number')
    root=np.eye(4);root[2,3]=height
    return root


class StudioRLPreview(WorkspacePreview):
    def __init__(self,environment,profile,*,renderer_factory=create_renderer):
        spec=binding(profile);contract=spec.core('contract')
        self.environment=copy.deepcopy(environment);self.environment_contract=environment_contract(environment)
        self.role='rl';self.names=[];self.joints={};self.optical={};poses={}
        self.path=OUTPUT.parents[2]/'data/zealot_walk23/g1-23-zealot.xml'
        def walk(body,parent):
            pose=parent@transform(xyz(body.get('pos')),rotation_from_wxyz([float(v) for v in body.get('quat','1 0 0 0').split()]))
            poses[body.get('name')]=pose
            for joint in body.findall('joint'):
                name=joint.get('name');self.names.append(name);self.joints[name]=0.
            for child in body.findall('body'):walk(child,pose)
        identity=contract.reference_identity();self.digest=contract.scene_digest(identity)
        # The MJCF stores pelvis-local rest poses, not a world spawn pose.
        # Only the static asset preview uses this placement; live views retain
        # the native worker's measured world transforms without an extra shift.
        walk(ET.parse(self.path).find('worldbody/body'),_preview_root(self.path,identity))
        camera=copy.deepcopy(identity['robot']['observer']['calibration'])
        owner,correction=bindings()[camera['parent']]
        local=correction@transform(camera['position'],np.asarray(camera['rotation']))
        camera.update(parent=owner,position=local[:3,3].tolist(),rotation=local[:3,:3].tolist(),observer_only=True)
        self.optical={'head':(poses[owner]@local).tolist()};self.assembly={'cameras':{'head':camera}}
        self.base_mode='floating';self.transforms={name:pose.tolist() for name,pose in poses.items()}
        self.objects={item['id']:transform(item['position'],rotation_from_rpy(item['rpy'])).tolist() for item in environment['objects']}
        self.scene_description=SceneDescription(self.digest,dict(zealot_walk23=self.path,robot_urdf=contract.URDF,robot_mesh_root=OUTPUT),
            self.assembly['cameras'],base_mode='floating',observation_profile=DEFAULT_SENSOR_PROFILE,environment=environment)
        self.camera=default_view(base_mode='floating');self.renderer=renderer_factory(self.scene_description)

    def state(self):
        state=super().state();state['observation_profile']=observation_contract(DEFAULT_SENSOR_PROFILE)
        return state
