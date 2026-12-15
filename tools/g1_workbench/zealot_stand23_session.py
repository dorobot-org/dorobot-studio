"""Asynchronous native reference control behind the shared policy lifecycle."""
import json
from pathlib import Path

from policy_session import PolicySession
import zealot_stand23_contract as contract


def stand23_worker(pipe,checkpoint,digest,device,expected_task):
    native=None
    try:
        pipe.send(dict(kind='progress',phase='loading native Zealot reference'))
        from zealot_stand23_native import NativeStand23
        from zealot_walk23_scene import render_frame
        from environment_catalog import normalize_environment_contract
        manifest=contract.load_metadata(checkpoint)
        if normalize_environment_contract((expected_task or {}).get('environment_contract'))['id']!='flat':
            raise ValueError('Native reference requires its flat collision plane')
        command=(expected_task or {}).get('command') or [0.,0.,0.]
        native=NativeStand23(checkpoint,command=command)
        pipe.send(dict(kind='ready',policy_kind=contract.RUNNER,execution=dict(
            backend=contract.BACKEND,actor_device='cpu',physics_backend='webgpu',
            reference=manifest['reference'],profile=native.profile,preparation=dict(discarded_steps=0,initial_sequence=0))))
        resync=False
        while True:
            message=pipe.recv()
            if message is None:break
            if message['kind']=='reset':
                # A policy generation reset invalidates late replies; it does
                # not reset physical time or silently restart a terminated task.
                resync=True
                pipe.send(dict(kind='reset',generation=message['generation']));continue
            request=message['value']
            state=native.request('state' if request.get('initial') or resync else 'step')
            resync=False
            frame=render_frame(state,manifest['reference'])
            pipe.send(dict(kind='action',action=frame,sequence=request['sequence'],generation=message['generation']))
    except (EOFError,BrokenPipeError):pass
    except Exception as error:
        try:pipe.send(dict(kind='error',error=str(error)))
        except (EOFError,BrokenPipeError,OSError):pass
    finally:
        if native:native.close()
        pipe.close()


class ZealotStand23Session(PolicySession):
    def __init__(self,checkpoint,device,environment_contract=None,command=None):
        self.reference=contract.load_metadata(checkpoint)['reference']
        self.last_clock=None
        super().__init__(checkpoint,'',device,expected_task=dict(environment_contract=environment_contract,command=command),
                         _worker_target=stand23_worker)

    def decode_action(self,message):
        frame=message['action']
        json.dumps(frame,allow_nan=False)
        if (frame.get('reference')!=self.reference or frame.get('model_sha256')!=contract.scene_digest(self.reference)
                or len(frame.get('joint_positions',[]))!=23 or len(frame.get('world_from_links',{}))!=24
                or set(frame['world_from_links'])!=set(frame.get('body_names',[]))):
            raise ValueError('Native reference frame differs from its declared physical scene')
        clock=(frame['epoch'],frame['sequence'])
        if self.last_clock and (clock[0]!=self.last_clock[0] or clock[1]<self.last_clock[1]):
            raise ValueError('Native reference clock went backwards or reset implicitly')
        self.last_clock=clock
        return frame
