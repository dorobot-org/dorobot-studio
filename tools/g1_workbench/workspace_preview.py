"""Asset browsing before a policy is loaded; deliberately not measured physics."""
import copy
import xml.etree.ElementTree as ET
import numpy as np

from assets import ASSETS
from environment_catalog import environment_contract
from rendering import SceneDescription,SceneSnapshot,create_renderer
from scene_profiles import default_view,observation_contract
from spatial import transform,rotation_from_rpy,rotation_from_wxyz


class WorkspacePreview:
    asset_preview=True
    time=0.
    sequence=0
    target=None

    def __init__(self,role,environment,*,renderer_factory=create_renderer):
        self.environment=copy.deepcopy(environment);self.environment_contract=environment_contract(environment)
        self.role=role;self.assembly={'cameras':{}};self.names=[];self.joints={};self.optical={}
        if role=='rl':
            import zealot_contract as contract
            import zealot_stack as stack
            from nexus_model import xyz
            from zealot_scene import reference_head_binding
            path=stack.STACK/'zealot'/contract.ASSET
            self.digest=contract.scene_digest(contract.reference_identity());poses={}
            def walk(body,parent):
                world=parent@transform(xyz(body.get('pos')),rotation_from_wxyz([float(v) for v in body.get('quat','1 0 0 0').split()]))
                poses[body.get('name')]=world
                for joint in body.findall('joint'):self.names.append(joint.get('name'));self.joints[joint.get('name')]=0.
                for child in body.findall('body'):walk(child,world)
            walk(ET.parse(path).find('worldbody/body'),np.eye(4))
            owner,local,camera=reference_head_binding()
            self.assembly={'cameras':{'head':camera}};self.optical={'head':(poses[owner]@local).tolist()}
            self.path=path;assets={'urdf':ASSETS/'g1_workbench.urdf','zealot_reference':path};base='floating'
        else:
            from nexus_model import forward_kinematics,home_position,model_contract,scene_document
            self.path=ASSETS/'g1_workbench.urdf';_,self.digest=model_contract('fixed')
            for joint in scene_document('fixed').findall('joint'):
                if joint.get('type') in ('revolute','prismatic','continuous'):
                    name=joint.get('name');self.names.append(name);self.joints[name]=home_position(name)
            poses=forward_kinematics(self.joints,'fixed')
            assets={'urdf':self.path,'assembly':ASSETS/'assembly.json'};base='fixed'
        self.base_mode=base;self.transforms={n:p.tolist() for n,p in poses.items()}
        self.objects={item['id']:transform(item['position'],rotation_from_rpy(item['rpy'])).tolist() for item in environment['objects']}
        self.scene_description=SceneDescription(self.digest,assets,self.assembly['cameras'],base_mode=base,
            observation_profile='nexus-balanced-v1',environment=environment if environment['id']!='flat' else None)
        self.camera=default_view(base_mode=base)
        view=environment['overview'];self.camera.lookat=np.asarray(view['lookat'],dtype=float)
        for key in ('distance','azimuth','elevation'):setattr(self.camera,key,float(view[key]))
        self.renderer=renderer_factory(self.scene_description)

    def prepare(self):return dict(phase='ready',seconds=0.,kind='asset-preview',physics_started=False)
    def hold(self):pass
    def reset(self):pass
    def step(self,*args):raise ValueError('Load a compatible model before advancing physics')
    def visual_revision(self):return ('asset-preview',self.digest,self.environment_contract['sha256'])
    def state(self):
        return dict(schema='dorobot.asset-preview.v1',mode='asset-preview',state_origin='asset-preview',
            physics_started=False,model_sha256=self.digest,base_mode=self.base_mode,sim_time=0.,sequence=0,
            joint_names=list(self.names),joint_positions=list(self.joints.values()),
            world_from_links=copy.deepcopy(self.transforms),world_from_optical=copy.deepcopy(self.optical),
            end_effectors={},cameras=list(self.assembly['cameras']),camera_calibration=copy.deepcopy(self.assembly['cameras']),
            environment_contract=dict(self.environment_contract),world_from_objects=copy.deepcopy(self.objects),
            observation_profile=observation_contract('nexus-balanced-v1'),renderer=self.renderer.info())
    def render_snapshot(self):
        return SceneSnapshot(self.digest,0,0.,dict(self.joints),copy.deepcopy(self.transforms),copy.deepcopy(self.optical),None,
            environment=dict(contract=dict(self.environment_contract),world_from_objects=copy.deepcopy(self.objects)))
    def render(self,name='overview'):
        snapshot=self.render_snapshot();frame=self.renderer.render(snapshot,name,self.camera,depth=False)
        frame.validate(self.scene_description,snapshot,name,False,self.camera);return frame.rgb
    def close(self):
        if self.renderer is not None:self.renderer.close();self.renderer=None
