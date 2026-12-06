"""Capability-scoped native control for a registered external operator run.

The remote peer returns explicit native_request messages. Results are delivered
only after measured completion. No model output is interpreted as executable code.
"""
import copy
import json
import secrets
import time
from orchestration_contract import SCHEMA,exact,text,validate_plan,digest

CAPABILITIES=frozenset(('home','pause','move_end_effector'))


class ControlLease:
    """All methods run on the simulation owner thread."""
    def __init__(self,runtime):self.runtime=runtime;self.lease=None

    def grant(self,entry,run_id):
        capabilities=entry.get('native_capabilities',[])
        if not isinstance(capabilities,list) or any(not isinstance(value,str) for value in capabilities) or set(capabilities)-CAPABILITIES:raise ValueError('Unsupported registered native capabilities')
        r=self.runtime
        if self.lease:raise ValueError('An external control lease already exists')
        if r.modules.active or r.modules.future or r.store.active or r.collection or r.agent or r.replay or r.observer or r.policy or r.native_motion or (r.lease and r.lease['until']>time.monotonic()):
            raise ValueError('Finish recording and release existing controllers/models before granting external native control')
        self.lease=dict(id=entry['id'],run_id=run_id,token=secrets.token_hex(32),capabilities=list(capabilities),
                        expires=time.monotonic()+entry['timeout_seconds'],requests={},motion_id=None,
                        sources=copy.deepcopy(entry.get('input_sources',[])),observation_ids=set(),observation=None,next_observation=0.)
        return dict(transport='poll-native-v1',run_id=run_id,token=self.lease['token'],capabilities=list(capabilities),
                    observation=dict(transport='poll-observation-v1',max_hz=2,max_bytes=20*1024*1024,sources=copy.deepcopy(self.lease['sources'])))

    def revoke(self,run_id):
        lease=self.lease
        if not lease or lease['run_id']!=run_id:return
        self.lease=None # Revoke first, before stopping the physical action.
        r=self.runtime
        if r.native_motion and r.native_result and r.native_result.get('id')==lease['motion_id']:
            r.native_motion.cancel();r.native_motion=None
            r.native_result.update(phase='cancelled',message='External native-control lease revoked')
        r.running=False;r.sim.hold()

    def poll(self):
        if not self.lease:return
        if time.monotonic()>=self.lease['expires']:
            self.revoke(self.lease['run_id']);return
        motion=self.runtime.native_result or {}
        for value in self.lease['requests'].values():
            if value['phase']=='running' and value.get('motion_id')==motion.get('id') and motion.get('phase') in ('completed','failed','cancelled'):
                value.update(phase=motion['phase'],result=copy.deepcopy(motion))
                if motion['phase']!='completed':value['error']=motion.get('message','Native action did not complete')

    def command(self,op,p):
        exact(p,('id','run_id','token','request_id','operation','arguments'),('id','run_id','token','request_id'))
        request_id=text(p['request_id'],'native request_id',128)
        lease=self.lease
        if not lease or lease['id']!=p['id'] or lease['run_id']!=p['run_id'] or not isinstance(p['token'],str) or not secrets.compare_digest(p['token'],lease['token']):
            raise ValueError('No matching external native-control lease')
        self.poll()
        if not self.lease:raise ValueError('External native-control lease expired')
        if op=='operator/native/revoke':
            self.revoke(p['run_id']);return dict(request_id=request_id,phase='cancelled',message='Lease revoked')
        if op=='operator/observe':
            if set(p)&{'operation','arguments'}:raise ValueError('Observation takes only its request ID and run credentials')
            if not lease['sources']:raise ValueError('No observation input sources are registered')
            if lease['observation'] and lease['observation']['request_id']==request_id:return copy.deepcopy(lease['observation'])
            if request_id in lease['observation_ids']:raise ValueError('Historical observation request_id cannot be reused; only the latest observation is cached')
            if len(lease['observation_ids'])>=2048:raise ValueError('External run exceeded 2048 observation requests')
            remaining=lease['next_observation']-time.monotonic()
            if remaining>0:return dict(request_id=request_id,phase='throttled',retry_after_seconds=remaining)
            inputs=self.runtime.capture_operator_inputs(lease['sources'])
            if len(json.dumps(inputs,allow_nan=False).encode())>20*1024*1024:raise ValueError('Observation group exceeds 20 MiB')
            result=dict(request_id=request_id,phase='completed',sequence=len(lease['observation_ids'])+1,
                        scene_sequence=int(self.runtime.sim.sequence),sim_time=float(self.runtime.sim.time),
                        captured_at=inputs[0]['captured_at'],inputs=inputs,
                        consistency='All registered sources captured on one simulation owner tick; physics does not advance between cameras')
            lease['observation_ids'].add(request_id);lease['observation']=result;lease['next_observation']=time.monotonic()+.5
            return copy.deepcopy(result)
        if op=='operator/native/status':
            if set(p)&{'operation','arguments'}:raise ValueError('Native status takes no operation arguments')
            if request_id not in lease['requests']:raise ValueError('Unknown native request_id')
            return self._public(lease['requests'][request_id])
        if op!='operator/native':raise ValueError('Unknown leased control operation')
        operation=p.get('operation');arguments=p.get('arguments',{})
        if operation not in lease['capabilities']:raise ValueError('Native operation is outside registered capabilities')
        step=dict(kind='native',operation=operation,arguments=arguments,timeout_seconds=15)
        validate_plan(dict(schema=SCHEMA,title='Leased native request',reason='',steps=[step]),{})
        signature=digest(step)
        if request_id in lease['requests']:
            previous=lease['requests'][request_id]
            if previous['signature']!=signature:raise ValueError('A native request_id cannot be reused for different arguments')
            return self._public(previous) # Never repeat the physical side effect.
        if len(lease['requests'])>=256:raise ValueError('External run exceeded 256 native requests')
        if any(v['phase']=='running' for v in lease['requests'].values()):raise ValueError('Wait for measured completion before the next native request')
        from native_actions import catalogue
        item=next((item for item in catalogue(self.runtime) if item['id']==operation),None)
        if not item or not item['available']:raise ValueError((item or {}).get('reason') or 'Native action unavailable')
        # This call bypasses generic orchestration ownership only after the lease,
        # capability, schema, idempotency and live native catalogue checks above.
        ack=self.runtime._command('native/execute',dict(operation=operation,arguments=arguments))
        self.runtime.control_revision+=1
        value=dict(request_id=request_id,signature=signature,phase='running',acknowledgement=copy.deepcopy(ack))
        if operation=='move_end_effector':
            value['motion_id']=ack['operation']['id'];lease['motion_id']=value['motion_id']
        else:
            value.update(phase='completed',result=dict(runtime_phase='running' if self.runtime.running else 'paused',sim_time=float(self.runtime.sim.time)))
        lease['requests'][request_id]=value
        return self._public(value)

    @staticmethod
    def _public(value):return copy.deepcopy({k:v for k,v in value.items() if k not in ('signature','motion_id')})


def execute_native_request(runtime,entry,run_id,request,cancel_event):
    """HTTP-worker helper. All simulator access goes through the owner queue."""
    request_id=request.get('request_id') if isinstance(request,dict) else None
    envelope=None
    try:
        exact(request,('request_id','operation','arguments','token'),('request_id','operation','arguments','token'))
        text(request_id,'native request_id',128)
        envelope=dict(id=entry['id'],run_id=run_id,**request)
        if cancel_event.is_set():raise ValueError('External run was cancelled before native dispatch')
        result=runtime.request('operator/native',envelope)
        deadline=time.monotonic()+min(20,entry['timeout_seconds'])
        while result['phase']=='running':
            if cancel_event.wait(.05):raise ValueError('External run cancelled while native action was active')
            if time.monotonic()>=deadline:raise TimeoutError('Native action completion deadline expired')
            result=runtime.request('operator/native/status',{k:envelope[k] for k in ('id','run_id','token','request_id')})
        return {key:result[key] for key in ('request_id','phase','result','error') if key in result}
    except Exception as error:
        if envelope:
            try:runtime.request('operator/native/revoke',{k:envelope[k] for k in ('id','run_id','token','request_id')})
            except Exception:pass # Revocation may already have happened on user cancel.
        return dict(request_id=request_id,phase='cancelled' if cancel_event.is_set() else 'failed',error=str(error))


def execute_observation_request(runtime,entry,run_id,request,cancel_event):
    """One pull at a time, cancellable rate-limit wait; never render on HTTP worker."""
    request_id=request.get('request_id') if isinstance(request,dict) else None
    try:
        exact(request,('request_id','token'),('request_id','token'))
        text(request_id,'observation request_id',128)
        envelope=dict(id=entry['id'],run_id=run_id,**request)
        deadline=time.monotonic()+min(20,entry['timeout_seconds'])
        while True:
            if cancel_event.is_set():raise ValueError('External run cancelled before observation')
            if time.monotonic()>=deadline:raise TimeoutError('Observation completion deadline expired')
            result=runtime.request('operator/observe',envelope)
            if result['phase']!='throttled':return result
            cancel_event.wait(min(.5,max(.01,result['retry_after_seconds'])))
    except Exception as error:
        return dict(request_id=request_id,phase='cancelled' if cancel_event.is_set() else 'failed',error=str(error))
