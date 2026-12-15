"""Bounded RGB-D capture and single-writer episode persistence, off the physics owner."""
import copy
import threading
import time
from collections import deque
from concurrent.futures import Future
from dataclasses import dataclass
import numpy as np
from dataset import Store
from rendering import renderer_provenance

CAMERAS=('head','left_wrist','right_wrist')

@dataclass(frozen=True)
class Sample:
    token:str
    state:dict
    snapshot:object
    renderer:object
    scene:object
    view:object
    epoch:int
    submitted:float
    captured_at:float


def freeze_sample(sim,token,epoch):
    """Call exclusively on the physics owner, before its next step."""
    state=copy.deepcopy(sim.state());snapshot=copy.deepcopy(sim.render_snapshot())
    if (state['sequence'],state['sim_time'],state['model_sha256'])!=(snapshot.sequence,snapshot.sim_time,snapshot.model_sha256):
        raise ValueError('Capture state and scene snapshot are not from the same physics tick')
    state['renderer']=renderer_provenance(state.get('renderer'))
    state['world_from_optical']=copy.deepcopy(snapshot.world_from_optical)
    return Sample(token,state,snapshot,sim.renderer,copy.deepcopy(sim.scene_description),copy.deepcopy(sim.camera),epoch,time.monotonic(),time.time())


class SamplingWriter:
    def __init__(self,root,capacity=4,store=None):
        self.store=store if store is not None else Store(root)
        self.capacity=capacity;self.condition=threading.Condition();self.queue=deque();self.events=deque()
        self.token=None;self.pending=0;self.active_job=None;self.error=None;self.finishing=False
        self.closed=False;self.abort=False;self.finish_future=None;self.finish_args=None;self.durable_active=None
        self.thread=threading.Thread(target=self._run,name='g1-sampling-writer',daemon=True);self.thread.start()

    def begin(self,sample,task_id,source,collection_context=None):
        collection_context=copy.deepcopy(collection_context)
        with self.condition:
            if self.closed or self.token:raise ValueError('Sampling writer already owns an episode or is closed')
            self.token=sample.token;self.error=None;self.finishing=False;self.finish_future=None;self.durable_active=None
            future=Future();self.pending=1
            self.queue.append(('begin',sample,(task_id,source,collection_context),future));self.condition.notify_all();return future

    def submit(self,sample):
        with self.condition:
            if self.closed or sample.token!=self.token or self.finishing:raise ValueError('Episode no longer accepts samples')
            if self.error:raise ValueError(self.error)
            if self.pending>=self.capacity:
                self.error=f'Capture queue exceeded {self.capacity} frames; recording paused. Discard this incomplete episode.'
                raise ValueError(self.error)
            self.pending+=1;self.queue.append(('sample',sample,None,None));self.condition.notify_all()

    def finish(self,token,keep=True,success=None,*,terminal_assessment=None):
        terminal_assessment=copy.deepcopy(terminal_assessment)
        with self.condition:
            if token!=self.token or self.closed:raise ValueError('No matching recording episode')
            if self.finishing:
                if self.finish_args!=(keep,success,terminal_assessment):raise ValueError('Episode finalization already requested with different keep/success values')
                return self.finish_future
            future=Future();self.finishing=True;self.finish_future=future;self.finish_args=(keep,success,terminal_assessment)
            self.queue.append(('finish',None,(token,keep,success,terminal_assessment),future));self.condition.notify_all();return future

    def poll(self):
        with self.condition:values=list(self.events);self.events.clear();return values

    def fail(self,reason):
        with self.condition:
            self.error=self.error or str(reason)

    def status(self):
        with self.condition:return dict(token=self.token,pending=self.pending,capacity=self.capacity,
            phase='draining' if self.finishing else 'failed' if self.error else 'recording' if self.token else 'idle',error=self.error,
            clock='simulation',period_seconds=.1,durable_frames=(self.durable_active or {}).get('frames',0))

    def _capture(self,sample):
        images={};depths={}
        for name in CAMERAS:
            frame=sample.renderer.render(sample.snapshot,name,sample.view,depth=True)
            frame.validate(sample.scene,sample.snapshot,name,True)
            images[name]=frame.rgb;spec=sample.scene.cameras[name]
            depths[name]=np.where((frame.depth>=spec['near'])&(frame.depth<=spec['far']),frame.depth,0).astype(np.float32)
        # No live owner/state access occurs on this thread.
        self.store.append(sample.state,images,depths)
        meta=copy.deepcopy(self.store.active);stem=f"{meta['frames']-1:06d}"
        with self.condition:self.durable_active=meta
        directory=self.store.root/'episodes'/meta['id']
        encoded={name:(directory/f'{stem}-{name}.png').read_bytes() for name in CAMERAS}
        frames={name:dict(sequence=sample.snapshot.sequence,sim_time=sample.snapshot.sim_time,
            model_sha256=sample.snapshot.model_sha256,epoch=sample.epoch,captured_at=sample.captured_at,
            submitted_monotonic=sample.submitted,completed_monotonic=time.monotonic(),source='persisted-episode') for name in CAMERAS}
        return dict(token=sample.token,active=meta,images=encoded,frames=frames,epoch=sample.epoch)

    def _run(self):
        while True:
            with self.condition:
                while not self.queue and not self.closed:self.condition.wait()
                if self.abort or (self.closed and not self.queue):return
                kind,sample,args,future=self.queue.popleft();self.active_job=sample
            event=None
            try:
                if kind=='begin':
                    context={} if args[2] is None else dict(collection_context=args[2])
                    self.store.begin(args[0],args[1],sample.snapshot.model_sha256,**context,
                        observation_profile=sample.state['observation_profile'],physics_contract=sample.state['physics_contract'],
                        environment_contract=sample.state.get('environment_contract'),robot_contract=sample.state.get('robot_contract'),
                        sensor_sampling_contract=sample.state.get('sensor_sampling_contract'))
                    with self.condition:self.durable_active=copy.deepcopy(self.store.active)
                if kind in ('begin','sample'):
                    if sample.token!=self.token:raise ValueError('Stale episode token')
                    event=self._capture(sample)
                    if kind=='begin':event['begun']=True
                    value=event['active']
                else:
                    if args[1] and self.error:raise ValueError(self.error)
                    options={} if args[3] is None else dict(terminal_assessment=args[3])
                    value=self.store.finish(args[1],args[2],**options) if self.store.active else dict(status='discarded',frames=0)
                    event=dict(token=args[0],active=None,finished=value)
                with self.condition:
                    if event:self.events.append(event)
                    if kind=='finish':self.token=None;self.finishing=False;self.finish_future=None
                if future and not future.done():future.set_result(value)
            except Exception as failure:
                with self.condition:
                    self.error=f'{type(failure).__name__}: {failure}'
                    self.events.append(dict(token=self.token,error=self.error,active=copy.deepcopy(self.durable_active),
                                            begun=kind=='begin' and self.durable_active is not None))
                    if kind=='finish':self.finishing=False;self.finish_future=None
                if future and not future.done():future.set_exception(ValueError(str(failure)))
            finally:
                with self.condition:
                    if kind in ('begin','sample'):self.pending-=1
                    self.active_job=None;self.condition.notify_all()

    def close(self,timeout=3.):
        # Drain accepted samples, but do not certify an interrupted recording as saved.
        started=time.monotonic()
        with self.condition:self.closed=True;self.condition.notify_all()
        self.thread.join(min(.25,timeout))
        if self.thread.is_alive():
            with self.condition:active=self.active_job
            if active is not None:
                abort=getattr(active.renderer,'abort_pending',None)
                if abort:abort()
            self.thread.join(max(0,timeout-(time.monotonic()-started)))
        if self.thread.is_alive():
            with self.condition:
                self.abort=True
                for _,_,_,future in self.queue:
                    if future and not future.done():future.set_exception(RuntimeError('Sampling shutdown interrupted'))
                self.queue.clear();self.condition.notify_all()
            raise RuntimeError('Sampling writer did not drain before shutdown deadline; episode remains interrupted')
