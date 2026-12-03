"""Measured straight-walk playback and the shared bare G1 mesh and head sensor."""
import copy
import numpy as np
from environment_catalog import environment_contract,load_environment
from prepare_g1_23_assets import OUTPUT
from rendering import SceneDescription,create_renderer
from scene_profiles import DEFAULT_SENSOR_PROFILE,default_view,observation_contract
from spatial import transform
from zealot_scene import LiveReferenceView
from zealot_walk23_scene import bindings,render_frame
import zealot_straight23_contract as contract
import zealot_straight23_stack as stack


class LiveStraight23View(LiveReferenceView):
    def __init__(self,frame,*,renderer_factory=create_renderer,head_observer=True):
        self.model_contract = frame['reference']
        if self.model_contract != contract.reference_identity():
            raise ValueError('Walk23 scene does not match the installed robot or native model contract')
        self.digest = contract.scene_digest(self.model_contract)
        self.path = stack.parent.DATA/'g1-23-zealot.xml'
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
        self.job_id = 'live-zealot-straight23'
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


class RecordedStraight23Playback(LiveStraight23View):
    """Replay measured states. No camera images were saved by the native evaluator."""
    def __init__(self,frames,*,job_id,episode,renderer_factory=create_renderer):
        from zealot_straight23_native import validate_state
        if not isinstance(frames,list) or not frames:
            raise ValueError('Walk23 playback requires measured frames')
        identity = contract.reference_identity()
        digest = contract.scene_digest(identity)
        previous = None
        for frame in frames:
            validate_state(frame,previous if previous and frame['sequence']==previous['sequence']+1 else frame,
                           'step' if previous and frame['sequence']==previous['sequence']+1 else 'state',list(contract.COMMAND))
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
