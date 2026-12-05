"""Finite API workflow verification against an already running local G1 runtime.

Run in the project environment through mise exec. --suite data needs only the
runtime dependencies; reach/locomotion/vla additionally need training packages.
No service starts here. All created tasks/jobs/modules carry a verification ID;
existing data/model files are neither edited nor removed. Reports distinguish
pipeline correctness from measured model quality (a tiny training run can fail
its robot task while correctly exercising the training/deployment pipeline).
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import platform
import sys
import time
import uuid
from urllib.error import HTTPError
from urllib.parse import urlparse
from urllib.request import Request,urlopen
import zipfile
from identity import ROOT,SCHEMA,source_revision


def digest(path):
    with Path(path).open('rb') as stream:return hashlib.file_digest(stream,'sha256').hexdigest()


class Verification:
    def __init__(self,args):
        self.args=args;self.base=args.url.rstrip('/')
        url=urlparse(self.base)
        if url.scheme!='http' or url.hostname not in ('127.0.0.1','localhost','::1') or url.path not in ('','/'):
            raise ValueError('Verification only connects to a local runtime, using http://127.0.0.1:4781')
        self.id='verification-'+time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:6]
        self.output=(Path(args.output) if args.output else ROOT/'tmp/g1-workbench/workflow-verification'/self.id).resolve()
        if not self.output.is_relative_to((ROOT/'tmp').resolve()):raise ValueError('Verification evidence must stay under this project tmp directory')
        self.output.mkdir(parents=True,exist_ok=False)
        self.report=dict(schema='dorobot.workflow-verification.v1',id=self.id,suite=args.suite,platform=sys.platform,
            machine=platform.machine(),python=sys.version,source_revision=source_revision(),started=time.time(),
            pipeline_success=False,steps=[],model_quality=[],limitations=['Finite workflow verification is not a model quality acceptance test.'])
        self.job_ids=set();self.module_ids=set();self.module_operations=set();self.task_ids=set();self.original_files={};self.data_root=None;self.observing=False
        self.save()

    def save(self):
        pending=self.output/'report.json.pending'
        pending.write_text(json.dumps(self.report,ensure_ascii=False,indent=2,allow_nan=False),encoding='utf-8')
        pending.replace(self.output/'report.json')

    def record(self,name,result,inputs=None):
        self.report['steps'].append(dict(name=name,time=time.time(),inputs=inputs or {},result=result));self.save()

    def api(self,operation,payload=None,record=True):
        request=Request(self.base+'/api/'+operation,data=None if payload is None else json.dumps(payload).encode('utf-8'),headers={'Content-Type':'application/json'})
        try:
            with urlopen(request,timeout=25) as response:result=json.load(response)
        except HTTPError as error:
            message=error.read().decode('utf-8',errors='replace')
            raise RuntimeError(f'{operation}: HTTP {error.code}: {message}') from error
        if record:self.record(operation,result,payload)
        return result

    def state(self):return self.api('state',record=False)

    def wait(self,name,predicate,timeout=None):
        deadline=time.monotonic()+(timeout or self.args.timeout)
        while time.monotonic()<deadline:
            state=self.state()
            if state.get('phase') in ('failed','disconnected') or state.get('error'):
                raise RuntimeError(f'{name}: runtime error: {state.get("error",state.get("phase"))}')
            result=predicate(state)
            if result:self.record(name,result);return result
            time.sleep(.2)
        raise TimeoutError(f'{name} did not reach the expected business state within the time budget')

    def job(self,kind,config,expected='completed'):
        value=self.api('job/start',dict(kind=kind,config=dict(config,verification_id=self.id)))
        jid=value['id'];self.job_ids.add(jid)
        def finished(state):
            job=next((j for j in state['jobs'] if j['id']==jid),None)
            return job if job and job['status']!='running' else None
        result=self.wait('job-finished',finished)
        if result['status']!=expected:raise RuntimeError(f'{kind} {jid}: {result["status"]}: {result.get("error","")}')
        return result

    def preflight(self):
        state=self.state()
        if state.get('schema')!=SCHEMA or Path(state.get('project_root','')).resolve()!=ROOT or state.get('platform')!=sys.platform:
            raise ValueError('Runtime is not this checkout/platform')
        if state.get('source_revision')!=self.report['source_revision']:raise ValueError('Runtime source is stale; restart through the canonical entry before verification')
        busy=state.get('phase')!='paused' or any(state.get(key) for key in ('episode','agent','policy','replay','module_session','controller','collection'))
        busy=busy or any(j['status']=='running' for j in state.get('jobs',[])) or (state.get('module_operation') or {}).get('phase')=='running'
        busy=busy or (state.get('native_operation') or {}).get('phase') in ('running','paused')
        busy=busy or ((state.get('orchestration') or {}).get('active') or {}).get('phase') in ('transcribing','planning','review','executing','cancelling')
        if busy:raise ValueError('Runtime has user work in progress; verification requires an idle paused scene')
        self.data_root=Path(state['data_root']).resolve()
        for pattern in ('tasks/*.json','episodes/*/episode.json','jobs/*/job.json','modules/*/module.json'):
            for path in self.data_root.glob(pattern):self.original_files[str(path)]=digest(path)
        self.report.update(runtime_identity={k:state.get(k) for k in ('pid','schema','source_revision','data_root','project_root','model_sha256','renderer')},
                           original_metadata_files=len(self.original_files))
        self.record('preflight',dict(idle=True,model_sha256=state.get('model_sha256'),renderer=state.get('renderer')))

    def dataset(self):
        task=self.id+'-left';self.task_ids.add(task)
        self.api('task/save',dict(id=task,title='Verification: left reach',instruction='Move the left gripper to the target.'))
        self.api('collection/start',dict(task_id=task))
        manual=self.api('episode/begin',dict(source=self.id))
        self.wait('manual-recording-has-frames',lambda s:s['episode'] if s.get('episode') and s['episode']['frames']>=3 else None,30)
        discarded=self.api('episode/end',dict(keep=False,success=False))
        if discarded['id']!=manual['id'] or discarded['status']!='discarded':raise AssertionError('Manual discard did not discard its own episode')
        self.api('collection/stop',{})
        self.api('home',{})
        self.api('collection/start',dict(task_id=task))
        self.api('agent/start',dict(side='left',episodes=self.args.episodes,seed=1729))
        def collected(state):
            saved=[e for e in state['episodes'] if e['task']['id']==task and e['status']=='saved']
            return dict(episodes=[e['id'] for e in saved],frames=sum(e['frames'] for e in saved)) if len(saved)==self.args.episodes and not state.get('agent') and not state.get('episode') else None
        self.wait('agent-collection-complete',collected,180)
        self.api('collection/stop',{});self.api('home',{})
        validated=self.job('validate',dict(task_id=task))
        report=validated.get('validation',{})
        if not report.get('valid') or report.get('episodes')!=self.args.episodes or report.get('samples',0)<2*self.args.episodes:
            raise AssertionError('Dataset validation did not confirm all new episodes/frames')
        exported=self.job('export',dict(task_id=task))
        archive=Path(exported['config']['output'])/exported['export']['bundle']
        if digest(archive)!=exported['export']['sha256']:raise AssertionError('Training package hash mismatch')
        unpacked=self.output/'training-bundle';unpacked.mkdir()
        with zipfile.ZipFile(archive) as stream:
            if stream.testzip() is not None:raise AssertionError('Training ZIP failed CRC validation')
            for member in stream.infolist():
                target=(unpacked/member.filename).resolve()
                if not target.is_relative_to(unpacked) or '\\' in member.filename:raise ValueError('Unsafe exported ZIP path')
            stream.extractall(unpacked)
        from train_bundle import verify_bundle
        spec,warnings=verify_bundle(unpacked)
        if spec['validation']['dataset_sha256']!=report['dataset_sha256']:raise AssertionError('Export changed the validated dataset')
        self.record('training-bundle-integrity',dict(path=str(archive),sha256=digest(archive),unpacked=str(unpacked),warnings=warnings,
            episodes=report['episodes'],frames=report['samples'],dataset_sha256=report['dataset_sha256']))
        return task

    def checkpoint(self,job):
        pointer=job.get('checkpoint')
        if not pointer:raise AssertionError('Training did not publish a usable checkpoint pointer')
        path=Path(pointer['directory'])
        if pointer.get('artifact'):path/=pointer['artifact']
        elif job['kind']=='vla_train':
            for name in ('g1-contract.json','model.safetensors','dataset-stats.json','trainer.pt'):
                if not (path/name).is_file():raise AssertionError(f'Incomplete VLA checkpoint: {name}')
        if not path.exists():raise AssertionError('Checkpoint pointer is not readable')
        self.record('checkpoint-published',dict(path=str(path),training_step=pointer['training_step'],
            model_sha256=digest(path/'model.safetensors' if path.is_dir() else path)))
        return str(path),pointer['training_step']

    def train_test(self,family,task=None):
        kind=dict(reach='rl',locomotion='locomotion',vla='vla')[family]
        config=dict(device=self.args.device,seed=1729)
        if family=='vla':config.update(task_id=task,steps=self.args.vla_steps,batch_size=1)
        elif family=='locomotion':config.update(steps=128,num_envs=1,n_steps=32,batch_size=32,n_epochs=1,checkpoint_every=128,task={'episode_seconds':1.})
        else:config.update(steps=128)
        first=self.job(kind+'_train',config);checkpoint,step=self.checkpoint(first)
        resumed=self.job(kind+'_train',dict(config,checkpoint=checkpoint));checkpoint,resumed_step=self.checkpoint(resumed)
        if resumed_step<=step:raise AssertionError('Continuation did not advance the checkpoint training step')
        tested=self.job(kind+'_test',dict(config,checkpoint=checkpoint,episodes=1))
        evaluation=tested.get('evaluation',{})
        results=evaluation.get('results',[])
        rate=evaluation.get('success_rate')
        if len(results)!=1 or not isinstance(rate,(int,float)) or not math.isfinite(rate) or not 0<=rate<=1:
            raise AssertionError('Evaluation did not publish a complete, finite business result')
        self.report['model_quality'].append(dict(family=family,checkpoint=checkpoint,evaluation=evaluation,
            quality_accepted=None,note='One finite test episode reports measured quality; no quality acceptance threshold was claimed.'))
        self.api('replay',dict(job_id=tested['id'],episode=0))
        self.observing=True
        self.wait('observation-started',lambda s:s.get('replay'),30)
        self.api('pause',{})
        paused=self.wait('observation-paused',lambda s:dict(sim_time=s['sim_time'],replay=s['replay']) if s['phase']=='paused' and s.get('replay') else None,10)
        time.sleep(.25)
        if self.state()['sim_time']!=paused['sim_time']:raise AssertionError('Paused observation continued moving')
        self.api('home',{})
        self.observing=False
        self.wait('observation-returned-home',lambda s:dict(phase=s['phase'],mode=s.get('mode')) if s['phase']=='paused' and not s.get('replay') else None,10)
        if family!='reach':self.deploy(family,checkpoint)

    def module_operation(self,operation,payload):
        value=self.api(operation,payload);opid=value.get('operation_id')
        if opid:
            self.module_operations.add(opid)
            result=self.wait(operation+'-finished',lambda s:s.get('module_operation') if (s.get('module_operation') or {}).get('id')==opid and s['module_operation']['phase']!='running' else None)
            if result['phase']!='completed':raise RuntimeError(str(result))

    def cancellation(self):
        """Cancel a real owned PPO job, then prove its published checkpoint resumes."""
        config=dict(device='cpu',seed=1729,steps=100000,verification_id=self.id)
        job=self.api('job/start',dict(kind='rl_train',config=config))
        jid=job['id'];self.job_ids.add(jid)
        def progressed(state):
            current=next((j for j in state['jobs'] if j['id']==jid),None)
            if current and current['status']!='running':raise AssertionError('Cancellation probe finished before it could request cancellation')
            return current if current and current.get('progress',{}).get('step',0)>=128 else None
        self.wait('cancellation-training-made-progress',progressed)
        self.api('job/cancel',{})
        cancelled=self.wait('cancellation-worker-stopped',lambda s:next((j for j in s['jobs'] if j['id']==jid and j['status']!='running'),None),60)
        summary=cancelled.get('training_summary',{})
        if cancelled['status']!='cancelled' or not summary.get('cancelled'):
            raise AssertionError('Cancellation did not publish a cancelled job and training summary')
        checkpoint,step=self.checkpoint(cancelled)
        if not 0<step<config['steps']:raise AssertionError('Cancelled checkpoint does not represent a partial training run')
        resumed=self.job('rl_train',dict(device='cpu',seed=1729,steps=128,checkpoint=checkpoint))
        resumed_checkpoint,resumed_step=self.checkpoint(resumed)
        if resumed_step<=step:raise AssertionError('Cancelled checkpoint could not continue training')
        self.record('cancellation-and-continuation',dict(cancelled_job=jid,cancelled_step=step,
            checkpoint=checkpoint,resumed_checkpoint=resumed_checkpoint,resumed_step=resumed_step))

    def deploy(self,family,checkpoint):
        module_id=self.id+'-'+family;self.module_ids.add(module_id)
        exported=self.job('task_package',dict(checkpoint=checkpoint,id=module_id,title='Verification '+family,
            description='Finite training/deployment pipeline verification; model quality is reported separately.',version='1.0.0'))
        package=Path(exported['export']['package'])
        if digest(package)!=exported['export']['sha256']:raise AssertionError('Deployment package SHA mismatch')
        self.module_operation('module/import',dict(path=str(package)))
        entry=next(m for m in self.state()['modules'] if m['id']==module_id)
        if entry['enabled']:raise AssertionError('New module unexpectedly enabled itself')
        self.api('module/configure',dict(id=module_id,config=dict(device='cpu' if family=='locomotion' else self.args.device,timeout_seconds=30)))
        self.api('module/enable',dict(id=module_id,enabled=True))
        self.module_operation('module/load',dict(id=module_id))
        def loaded(state):
            session=state.get('module_session')
            if session and session.get('phase')=='failed':raise RuntimeError(str(session))
            return session if session and session.get('id')==module_id and session.get('phase')=='ready' else None
        session=self.wait('deployment-ready',loaded)
        initial=session['actions'];self.api('module/run',dict(id=module_id))
        def executed(state):
            current=state.get('module_session') or {}
            if current.get('phase')=='failed' and ((current.get('result') or {}).get('reason')!='fall' or current.get('actions',0)<=initial):raise RuntimeError(str(current))
            actual_step=family!='locomotion' or (current.get('result') or {}).get('sim_time',0)>0
            return current if current.get('id')==module_id and current.get('actions',0)>initial and actual_step else None
        result=self.wait('deployment-produced-action',executed)
        self.api('module/pause',dict(id=module_id))
        paused=self.wait('deployment-paused',lambda s:s['module_session'] if (s.get('module_session') or {}).get('phase') in ('paused','completed','failed') else None,10)
        self.record('deployment-business-result',dict(package=str(package),sha256=digest(package),execution=result,paused=paused,
            quality_note='Actual model action was produced. A fall or low task success is model quality, not a successful robot task.'))
        self.api('module/unload',dict(id=module_id));self.api('module/enable',dict(id=module_id,enabled=False))
        self.api('home',{})

    def cleanup(self):
        """Stop only this run's activity. Keep its data/artifacts for inspection."""
        errors=[]
        try:
            state=self.state()
            if any(j['id'] in self.job_ids and j['status']=='running' for j in state.get('jobs',[])):
                self.api('job/cancel',{})
                self.wait('own-worker-cancelled',lambda s:dict(stopped=True) if not any(j['id'] in self.job_ids and j['status']=='running' for j in s['jobs']) else None,60)
            if (state.get('module_operation') or {}).get('id') in self.module_operations and state['module_operation']['phase']=='running':
                self.wait('own-module-operation-settled',lambda s:dict(stopped=True) if (s.get('module_operation') or {}).get('phase')!='running' else None)
            state=self.state()
            if (state.get('module_session') or {}).get('id') in self.module_ids:
                self.api('module/unload',dict(id=state['module_session']['id']))
            for module in state.get('modules',[]):
                if module['id'] in self.module_ids and module['enabled']:self.api('module/enable',dict(id=module['id'],enabled=False))
            if self.observing and state.get('replay'):self.api('home',{});self.observing=False
            if state.get('task_id') in self.task_ids:
                if state.get('agent'):self.api('agent/stop',{})
                elif state.get('episode'):self.api('episode/end',dict(keep=False))
                self.api('collection/stop',{});self.api('home',{})
            for path,expected in self.original_files.items():
                if not Path(path).is_file() or digest(path)!=expected:errors.append('Pre-existing metadata changed: '+path)
        except Exception as error:errors.append(str(error))
        self.report['cleanup_errors']=errors
        self.report['original_metadata_unchanged']=not errors
        if errors:self.report['pipeline_success']=False
        self.save()

    def run(self):
        try:
            self.preflight()
            task=self.dataset() if self.args.suite in ('data','vla','all') else None
            families=('reach','locomotion','vla') if self.args.suite=='all' else (self.args.suite,)
            for family in families:
                if family not in ('data','cancel'):self.train_test(family,task)
            if self.args.suite in ('cancel','all'):self.cancellation()
            self.report['pipeline_success']=True
        except Exception as error:
            self.report['error']=f'{type(error).__name__}: {error}'
        finally:
            self.cleanup();self.report['finished']=time.time();self.save()
        print(json.dumps(dict(report=str(self.output/'report.json'),pipeline_success=self.report['pipeline_success'],
            error=self.report.get('error'),model_quality=self.report['model_quality']),ensure_ascii=False,indent=2))
        return 0 if self.report['pipeline_success'] else 1


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--suite',choices=('data','reach','locomotion','vla','cancel','all'),default='data')
    parser.add_argument('--url',default='http://127.0.0.1:4781')
    parser.add_argument('--output')
    parser.add_argument('--device',choices=('auto','cpu','cuda','mps'),default='auto')
    parser.add_argument('--episodes',type=int,default=2)
    parser.add_argument('--vla-steps',type=int,default=1)
    parser.add_argument('--timeout',type=float,default=600)
    args=parser.parse_args()
    if not 1<=args.episodes<=10 or not 1<=args.vla_steps<=20 or not 5<=args.timeout<=3600:parser.error('Finite verification requires episodes 1..10, VLA steps 1..20 and timeout 5..3600 seconds')
    return Verification(args).run()


if __name__=='__main__':raise SystemExit(main())
