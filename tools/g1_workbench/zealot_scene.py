"""Reference visuals bind only measured bodies; no assembly-state completion."""
import xml.etree.ElementTree as ET
import numpy as np
from local_paths import same_real_path

from spatial import rotation_from_wxyz,transform
import zealot_contract as contract
import zealot_stack as stack


def reference_visuals(scene):
    """Convert visual-local bases, never infer live held-joint positions.

    The source converter reorients all hinge axes to +Z. Verify rest pivots
    and global axes against the URDF before applying its constant basis map.
    """
    from nexus_model import visual_descriptions,scene_document,forward_kinematics,xyz
    path=scene.assets['zealot_reference']
    if not same_real_path(path,stack.STACK/'zealot'/contract.ASSET):
        raise ValueError('Unknown Zealot reference visual source')
    root=ET.parse(path).getroot();poses={};joints={}
    def walk(body,parent):
        q=np.asarray([float(v) for v in body.get('quat','1 0 0 0').split()])
        world=parent@transform(xyz(body.get('pos')),rotation_from_wxyz(q))
        name=body.get('name')
        if name in poses:raise ValueError('Duplicate reference body binding')
        poses[name]=world
        for joint in body.findall('joint'):
            joints[joint.get('name')]=(name,world[:3,:3]@xyz(joint.get('axis')))
        for child in body.findall('body'):walk(child,world)
    walk(root.find('worldbody/body'),np.eye(4))
    if len(poses)!=26 or len(joints)!=25:raise ValueError('Reference physical body count changed')
    urdf=scene_document('floating');lookup={j.get('name'):j for j in urdf.findall('joint')}
    owners=contract.visual_owners(urdf,set(poses))
    rest=forward_kinematics({},'floating',poses['pelvis'])
    for name,(body,axis) in joints.items():
        joint=lookup[name]
        original_axis=rest[body][:3,:3]@xyz(joint.find('axis').get('xyz'))
        if (np.linalg.norm(poses[body][:3,3]-rest[body][:3,3])>1e-5
                or np.linalg.norm(axis-original_axis)>1e-5):
            raise ValueError(f'Reference visual pivot/axis differs: {name}')
    result=[]
    for visual in visual_descriptions():
        name=visual['link']
        if name not in owners:continue  # Unmodeled grippers/cameras are not drawn.
        owner=owners[name]
        value=dict(visual)
        value['link']=owner
        value['pose']=np.linalg.inv(poses[owner])@rest[name]@visual['pose']
        result.append(value)
    return result


def render_frame(state,identity):
    """Serialize measured source transforms without filling missing links."""
    result=dict(state)
    result['world_from_links']={name:transform(p,rotation_from_wxyz([q[3],*q[:3]])).tolist()
        for name,p,q in zip(state['body_names'],state['body_positions'],state['body_rotations_xyzw'])}
    result.update(model_sha256=contract.scene_digest(identity),base_mode='floating',
        world_from_optical={},cameras=[],reference=identity,
        terminal_reason='fall' if state['fell'] else 'source termination' if state['terminal'] else None,
        source='live native Zealot reference physics; 12 measured leg joints and 26 measured rigid-body transforms')
    return result


from observation import LiveModuleView
from rendering import SceneDescription,create_renderer


def reference_head_binding():
    """Bind the existing head pinhole model to a measured source body.

    The source converter changes link bases. Convert the mount once at scene
    creation, then derive the optical pose from the measured parent each frame.
    This observer neither adds robot mass nor changes the actor's input contract.
    """
    import copy,json
    from assets import ASSETS
    from nexus_model import scene_document,forward_kinematics,xyz
    root=ET.parse(stack.STACK/'zealot'/contract.ASSET).getroot();poses={}
    def walk(body,parent):
        quat=[float(v) for v in body.get('quat','1 0 0 0').split()]
        world=parent@transform(xyz(body.get('pos')),rotation_from_wxyz(quat))
        poses[body.get('name')]=world
        for child in body.findall('body'):walk(child,world)
    walk(root.find('worldbody/body'),np.eye(4))
    urdf=scene_document('floating')
    owners=contract.visual_owners(urdf,set(poses))
    camera=copy.deepcopy(json.loads((ASSETS/'assembly.json').read_text(encoding='utf-8'))['cameras']['head'])
    parent=camera['parent'];owner=owners.get(parent)
    if owner is None:raise ValueError('Head camera has no qualified reference-body attachment')
    rest=forward_kinematics({},'floating',poses['pelvis'])
    optical=np.linalg.inv(poses[owner])@rest[parent]@transform(camera['position'],np.asarray(camera['rotation']))
    camera.update(parent=owner,position=optical[:3,3].tolist(),rotation=optical[:3,:3].tolist(),
                  original_parent=parent,observer_only=True)
    return owner,optical,camera


class LiveReferenceView(LiveModuleView):
    """Same orbit/follow controls, with an explicit reference-only scene."""
    def __init__(self,frame,*,renderer_factory=create_renderer,head_observer=True):
        from environment_catalog import load_environment,environment_contract
        from scene_profiles import default_view
        self.model_contract=frame['reference']
        if self.model_contract!=contract.reference_identity():
            raise ValueError('Reference live scene differs from the installed assets')
        self.digest=contract.scene_digest(self.model_contract)
        self.path=stack.STACK/'zealot'/contract.ASSET
        self.environment=load_environment('flat')
        self.environment_contract=environment_contract(self.environment)
        self.head_binding=None
        cameras={}
        if head_observer:
            owner,local,calibration=reference_head_binding()
            if owner not in frame['world_from_links']:
                raise ValueError('Head observer requires its measured physical parent')
            self.head_binding=(owner,local)
            cameras={'head':calibration}
        self.scene=SceneDescription(self.digest,{'zealot_reference':self.path},cameras,base_mode='floating',
                                    environment=self.environment)
        self.scene_description=self.scene
        self.renderer=renderer_factory(self.scene)
        self.camera=default_view(base_mode='floating')
        self.frames=[frame];self.times=[frame['sim_time']];self.index=0;self.play_time=frame['sim_time']
        self.job_id='live-zealot-reference';self.episode=0
        self.follow_robot=True;self.camera_motion_revision=0;self._follow_closed=False
        self.follow_anchor=self._camera_anchor(frame)
        self.follow_offset=np.array([0.,0.,float(self.camera.lookat[2])])
        self.camera.lookat=self.follow_anchor+self.follow_offset

    def update(self,frame):
        if (frame.get('reference')!=self.model_contract or frame.get('model_sha256')!=self.digest
                or set(frame.get('world_from_links',{}))!=set(self.frames[0]['body_names'])):
            raise ValueError('Reference live scene bindings changed')
        if frame['sim_time']<self.frames[0]['sim_time']:raise ValueError('Reference live time went backwards')
        anchor=self._camera_anchor(frame);moved=not np.array_equal(anchor,self.follow_anchor)
        self.follow_anchor=anchor
        if self.follow_robot:
            self.camera.lookat=anchor+self.follow_offset
            if moved:self.camera_motion_revision+=1
        self.frames=[frame]

    def state(self):
        value=dict(self.frames[0]);value.update(cameras=list(self.scene.cameras),camera_calibration=self.scene.cameras,
            renderer=self.renderer.info(),mode='live-module',world_from_optical=self.render_snapshot().world_from_optical,
            sensor_scope='Head observer only; not an input to the proprioceptive actor')
        return value

    def render_snapshot(self):
        from dataclasses import replace
        snapshot=super().render_snapshot()
        if not self.head_binding:return snapshot
        owner,local=self.head_binding
        physical=np.asarray(snapshot.world_from_links[owner],dtype=float)
        return replace(snapshot,world_from_optical={'head':(physical@local).tolist()})


class RecordedReferencePlayback(LiveReferenceView):
    """Replay source measurements with their own clock and reference bindings."""
    def __init__(self,frames,*,job_id,episode,renderer_factory=create_renderer):
        from zealot_native import validate_state
        if not isinstance(frames,list) or not frames:raise ValueError('Reference replay requires measured frames')
        identity=frames[0].get('reference');command=frames[0].get('command');previous=None
        bindings=(frames[0].get('body_names'),frames[0].get('joint_names'))
        for frame in frames:
            validate_state(frame,frame,'state',command)
            if (frame.get('reference')!=identity or frame.get('model_sha256')!=contract.scene_digest(identity)
                    or (frame['body_names'],frame['joint_names'])!=bindings
                    or set(frame.get('world_from_links',{}))!=set(bindings[0])):
                raise ValueError('Recorded reference scene or bindings changed')
            if previous and (frame['epoch']!=previous['epoch'] or frame['sim_time']<=previous['sim_time'] or previous['terminal']):
                raise ValueError('Recorded reference time/reset/terminal history is invalid')
            for matrix in frame['world_from_links'].values():
                value=np.asarray(matrix,dtype=float)
                if value.shape!=(4,4) or not np.isfinite(value).all() or not np.allclose(value[3],[0,0,0,1]):
                    raise ValueError('Invalid recorded reference transform')
            previous=frame
        # Historical rollouts did not record head images; keep their observation
        # channels empty rather than presenting new images as recorded inputs.
        super().__init__(frames[0],renderer_factory=renderer_factory,head_observer=False)
        self.frames=frames;self.times=[f['sim_time'] for f in frames]
        self.job_id=job_id;self.episode=episode

    def advance(self,dt):
        from observation import RecordedPlayback
        done=RecordedPlayback.advance(self,dt)
        anchor=self._camera_anchor(self.frames[self.index]);moved=not np.array_equal(anchor,self.follow_anchor)
        self.follow_anchor=anchor
        if self.follow_robot:
            self.camera.lookat=anchor+self.follow_offset
            if moved:self.camera_motion_revision+=1
        return done

    def state(self):
        value=dict(self.frames[self.index]);value.update(cameras=[],camera_calibration={},renderer=self.renderer.info(),mode='recorded-observation')
        return value

    def info(self):
        return dict(mode='recorded-state',robot_profile='zealot-g1-reference25',job_id=self.job_id,episode=self.episode,index=self.index,
                    total=len(self.frames),duration=self.times[-1]-self.times[0],live_policy=False)
