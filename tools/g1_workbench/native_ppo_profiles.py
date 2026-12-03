"""Fixed bindings for the two maintained native PPO tasks, not plugin loading.

Runner/contract identity selects a task. Tensor width and the shared robot body
ID never select a policy, scene, optimizer archive or scorer.
"""
from dataclasses import dataclass
import importlib

WALK23='zealot-g1-walk23'
STRAIGHT23='zealot-g1-walk23-straight'
STAND23='zealot-g1-stand23'
PPO_RUNNERS=(WALK23,STRAIGHT23,STAND23)


@dataclass(frozen=True)
class Binding:
    runner:str
    contract_name:str
    modules:tuple[tuple[str,str],...]
    actor_width:int
    critic_width:int
    session_name:str
    live_view_name:str
    replay_name:str
    source_kind:str
    success_definition:str

    def core(self,kind):
        try:name=dict(self.modules)[kind]
        except KeyError:raise ValueError('Unknown fixed native PPO module binding') from None
        return importlib.import_module(name)

    def promotion(self):
        if self.runner==WALK23:return dict(status='existingScope',available=True,reason='',receipt_sha256=None)
        reader=getattr(self.core('contract'),'promotion_readiness',None)
        if reader is None:return dict(status='newSourcePendingMigration',available=False,reason='Prepare the reviewed straight-walk migration interface',receipt_sha256=None)
        try:return reader()
        except ModuleNotFoundError as error:
            if error.name!='numpy':raise
            return dict(status='dependencyUnavailable',available=False,
                reason='Install the canonical lightweight runtime dependencies before verifying native PPO availability',receipt_sha256=None)


_BINDINGS={
    STAND23:Binding(STAND23,'dorobot.zealot-g1-stand23.v1',(
        ('contract','zealot_stand23_contract'),('stack','zealot_stand23_stack'),('training','zealot_stand23_training'),
        ('native','zealot_stand23_native'),('session','zealot_stand23_session'),('scene','zealot_stand23_scene')),
        79,90,'ZealotStand23Session','LiveStand23View','RecordedStand23Playback','stand23_training',
        'Measured 10-second zero-command standing gate with velocity/yaw/tilt/stationary drift, no falls or resets and native capped static efforts; each checkpoint requires independent evaluation'),
    WALK23:Binding(WALK23,'dorobot.zealot-g1-walk23.v2',(
        ('contract','zealot_walk23_contract'),('stack','zealot_walk23_stack'),('training','zealot_walk23_training'),
        ('native','zealot_walk23_native'),('session','zealot_walk23_session'),('scene','zealot_walk23_scene')),
        79,90,'ZealotWalk23Session','LiveWalk23View','RecordedWalk23Playback','walk23_training',
        'Measured existing tracking gate and native torque checks; lateral/heading drift remains visible; no strict straight-walk, running or hardware certification'),
    STRAIGHT23:Binding(STRAIGHT23,'dorobot.zealot-g1-walk23-straight.v1',(
        ('contract','zealot_straight23_contract'),('stack','zealot_straight23_stack'),('training','zealot_straight23_training'),
        ('native','zealot_straight23_native'),('session','zealot_straight23_session'),('scene','zealot_straight23_scene')),
        82,92,'ZealotStraight23Session','LiveStraight23View','RecordedStraight23Playback','straight23_training',
        'Measured combined strict_pass includes the full fixed 0.3 m/s straight-path gate; retained source cases are finite flat-ground evidence, not running or hardware certification'),
}


def binding(runner=WALK23):
    try:return _BINDINGS[runner]
    except (KeyError,TypeError):raise ValueError('Unknown maintained native PPO task; no fallback is permitted') from None


def for_config(config):return binding(config.get('profile',WALK23))


def for_metadata(value):
    runner=value.get('runner')
    if runner is not None and value.get('contract') is not None and binding(runner).contract_name!=value['contract']:
        raise ValueError('Native PPO runner and model contract disagree')
    if runner is None and value.get('contract') is not None:
        runner=next((p.runner for p in _BINDINGS.values() if p.contract_name==value['contract']),None)
        if runner is None:raise ValueError('Unknown native PPO model contract')
    return binding(WALK23 if runner is None else runner)
