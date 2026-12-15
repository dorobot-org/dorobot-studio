"""Timed observation of recorded states, independent of live physics and policy control."""
from bisect import bisect_right
import hashlib
import math
from pathlib import Path
import numpy as np
from assets import ASSETS
from nexus_model import model_contract
from physics_contract import physics_contract, require_physics_contract
from rendering import SceneDescription, SceneSnapshot, OrbitView, create_renderer
from simulation import CAMERAS
from scene_profiles import default_view


def create_playback(frames,camera_calibration,*,job_id,episode):
    if frames and (frames[0].get('reference') or {}).get('backend')=='zealot-nexus':
        from native_ppo_profiles import PPO_RUNNERS,binding
        reference=frames[0]['reference']
        for runner in PPO_RUNNERS:
            spec=binding(runner)
            if reference.get('runner')==runner or reference.get('contract')==spec.contract_name:
                return getattr(spec.core('scene'),spec.replay_name)(frames,job_id=job_id,episode=episode)
        if (frames[0]['reference'].get('robot') or {}).get('id')=='zealot-g1-walk23':
            from zealot_walk23_scene import RecordedWalk23Playback
            return RecordedWalk23Playback(frames,job_id=job_id,episode=episode)
        from zealot_scene import RecordedReferencePlayback
        return RecordedReferencePlayback(frames,job_id=job_id,episode=episode)
    return RecordedPlayback(frames,camera_calibration,job_id=job_id,episode=episode)


class RecordedPlayback:
    playback_speed = 1.0

    def __init__(self, frames, camera_calibration, *, job_id, episode, renderer_factory=create_renderer):
        if not isinstance(frames,list) or not frames:
            raise ValueError('Observation requires a non-empty recorded trajectory')
        self.path=ASSETS/'g1_workbench.urdf'
        self.model_contract,self.digest=model_contract('floating')
        from environment_catalog import load_environment,normalize_environment_contract,environment_contract
        self.environment_contract=normalize_environment_contract(frames[0].get('environment_contract'))
        environment=load_environment(self.environment_contract['id'])
        if environment_contract(environment)!=self.environment_contract:raise ValueError('Observation environment revision differs from the installed scene')
        self.environment=environment
        self.frames=frames; self.times=[]; previous=None
        for frame in frames:
            if normalize_environment_contract(frame.get('environment_contract'))!=self.environment_contract:raise ValueError('Observation trajectory mixes environment revisions')
            require_physics_contract(frame.get('physics_contract'),physics_contract('floating'),'floating')
            if frame.get('model_sha256')!=self.digest or frame.get('base_mode')!='floating':
                raise ValueError('Observation scene revision/base mode mismatch')
            stamp=frame.get('sim_time')
            if isinstance(stamp,bool) or not isinstance(stamp,(int,float)) or not math.isfinite(stamp):
                raise ValueError('Invalid observation timestamp')
            if previous is not None and stamp<=previous:raise ValueError('Observation timestamps must increase')
            previous=stamp; self.times.append(float(stamp))
            names=frame.get('joint_names',[]); positions=frame.get('joint_positions',[])
            if not names or len(set(names))!=len(names) or len(names)!=len(positions) or not np.isfinite(positions).all():
                raise ValueError('Invalid recorded joint state')
            pose=np.asarray(frame.get('world_from_links',{}).get('pelvis'),dtype=float)
            if pose.shape!=(4,4) or not np.isfinite(pose).all():raise ValueError('Missing floating pelvis pose')
        self.scene=SceneDescription(self.digest,{'urdf':self.path},camera_calibration,
                                    base_mode='floating',observation_profile='nexus-balanced-v1',
                                    environment=environment if environment['id']!='flat' else None)
        self.scene_description=self.scene
        self.renderer=renderer_factory(self.scene); self.camera=default_view(base_mode='floating')
        if environment['id']!='flat':
            view=environment['overview'];self.camera.lookat=np.asarray(view['lookat'],dtype=float)
            for key in ('distance','azimuth','elevation'):setattr(self.camera,key,float(view[key]))
        self.index=0; self.play_time=self.times[0]; self.playback_speed=1.0; self.job_id=job_id; self.episode=episode

    def advance(self,dt):
        speed=float(getattr(self,'playback_speed',1.0))
        self.play_time=min(self.times[-1],self.play_time+max(0.,float(dt))*speed)
        self.index=max(0,bisect_right(self.times,self.play_time)-1)
        return self.index==len(self.frames)-1

    def seek(self,sim_time):
        if isinstance(sim_time,bool) or not isinstance(sim_time,(int,float)) or not math.isfinite(sim_time):
            raise ValueError('Seek time must be a finite number')
        clamped=min(self.times[-1],max(self.times[0],float(sim_time)))
        self.play_time=clamped
        self.index=max(0,bisect_right(self.times,clamped)-1)
        return self.info()

    def seek_index(self,index):
        if isinstance(index,bool) or not isinstance(index,int):
            raise ValueError('Seek index must be an integer')
        self.index=min(len(self.frames)-1,max(0,index))
        self.play_time=self.times[self.index]
        return self.info()

    def step(self,delta=1):
        if isinstance(delta,bool) or not isinstance(delta,int):
            raise ValueError('Step delta must be an integer')
        return self.seek_index(self.index+delta)

    def set_speed(self,speed):
        if isinstance(speed,bool) or not isinstance(speed,(int,float)) or not math.isfinite(speed):
            raise ValueError('Playback speed must be a finite number')
        value=float(speed)
        if not 0.1<=value<=8.0:
            raise ValueError('Playback speed must be within [0.1, 8.0]')
        self.playback_speed=value
        return self.info()

    def state(self):
        value=dict(self.frames[self.index])
        value.update(cameras=list(CAMERAS),camera_calibration=self.scene.cameras,
                     renderer=self.renderer.info(),mode='recorded-observation')
        return value

    def info(self):
        return dict(mode='recorded-state',job_id=self.job_id,episode=self.episode,
                    index=self.index,total=len(self.frames),play_time=self.play_time,
                    start_time=self.times[0],end_time=self.times[-1],
                    duration=self.times[-1]-self.times[0],
                    playback_speed=float(getattr(self,'playback_speed',1.0)))

    def visual_revision(self):
        frame=self.frames[self.index]
        return self.index,frame['sim_time'],frame.get('sequence'),repr(frame.get('target'))

    def render_snapshot(self):
        import copy
        frame=self.frames[self.index]
        return SceneSnapshot(self.digest,int(frame.get('sequence',self.index)),frame['sim_time'],
            dict(zip(frame['joint_names'],frame['joint_positions'])),copy.deepcopy(frame['world_from_links']),
            copy.deepcopy(frame.get('world_from_optical',{})),copy.deepcopy(frame.get('target')),
            environment=dict(contract=dict(self.environment_contract),world_from_objects=copy.deepcopy(frame.get('world_from_objects',{}))))

    def render(self,name='overview'):
        snapshot=self.render_snapshot()
        image=self.renderer.render(snapshot,name,self.camera,depth=False)
        image.validate(self.scene,snapshot,name,False,self.camera)
        return image.rgb

    def close(self):
        if self.renderer is not None:
            self.renderer.close();self.renderer=None


class LiveModuleView(RecordedPlayback):
    """Display measured states received from a live task worker, without replay."""
    def __init__(self,frame,camera_calibration,*,renderer_factory=create_renderer):
        super().__init__([frame],camera_calibration,job_id='live-module',episode=0,
                         renderer_factory=renderer_factory)
        # This is presentation state only. The three optical cameras and the
        # measured floating-base pose remain exactly as received from the worker.
        self.follow_robot=True;self.camera_motion_revision=0;self._follow_closed=False
        self.follow_anchor=self._camera_anchor(frame)
        self.follow_offset=np.array([0.,0.,float(self.camera.lookat[2])])
        self.camera.lookat=self.follow_anchor+self.follow_offset

    @staticmethod
    def _camera_anchor(frame):
        pose=np.asarray(frame.get('world_from_links',{}).get('pelvis'),dtype=float)
        if pose.shape!=(4,4) or not np.isfinite(pose).all():
            raise ValueError('Live camera requires a finite floating pelvis pose')
        return np.array([pose[0,3],pose[1,3],0.])

    def camera_follow_state(self):
        if self._follow_closed:
            return dict(follow_available=False,follow_robot=False,follow_anchor=None,follow_offset=None)
        return dict(follow_available=True,follow_robot=self.follow_robot,
                    follow_anchor=self.follow_anchor.tolist(),follow_offset=self.follow_offset.tolist())

    def set_camera_follow(self,enabled):
        self.follow_robot=enabled
        if enabled:self.camera.lookat=self.follow_anchor+self.follow_offset

    def set_camera_offset(self,offset):
        self.follow_offset=np.asarray(offset,dtype=float).copy()
        if self.follow_robot:self.camera.lookat=self.follow_anchor+self.follow_offset

    def set_camera_target(self,target):
        self.camera.lookat=np.asarray(target,dtype=float).copy()
        self.follow_offset=self.camera.lookat-self.follow_anchor

    def update(self,frame):
        from environment_catalog import normalize_environment_contract
        if normalize_environment_contract(frame.get('environment_contract'))!=self.environment_contract:raise ValueError('Live module environment changed')
        require_physics_contract(frame.get('physics_contract'),physics_contract('floating'),'floating')
        if frame.get('model_sha256')!=self.digest or frame.get('base_mode')!='floating':raise ValueError('Live module scene mismatch')
        if frame['sim_time']<self.frames[0]['sim_time']:raise ValueError('Live module time went backwards')
        anchor=self._camera_anchor(frame)
        moved=not np.array_equal(anchor,self.follow_anchor)
        self.follow_anchor=anchor
        if self.follow_robot:
            self.camera.lookat=anchor+self.follow_offset
            if moved:self.camera_motion_revision+=1
        self.frames=[frame]

    def state(self):
        value=super().state();value['mode']='live-module';return value

    def close(self):
        self.follow_robot=False;self._follow_closed=True
        super().close()
