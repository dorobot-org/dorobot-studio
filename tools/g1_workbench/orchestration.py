"""Persistent local AI planning and explicitly approved Dora execution.

All network/process/file work is off the physics owner. The owner alone dispatches
approved actions. No package installs, shell snippets, or arbitrary model tools.
"""
import base64
from concurrent.futures import ThreadPoolExecutor
import copy
import importlib.util
import io
import json
import os
from pathlib import Path
import secrets
import shlex
import shutil
import subprocess
import sys
import threading
import time
import uuid
import wave
from urllib.error import HTTPError,URLError
from urllib.request import Request,build_opener,ProxyHandler
from dataset import atomic_json,identifier
from dora_task_node import NoRedirect,ROOT
from orchestration_contract import DEFAULT_CONFIG,config,digest,exact,text,fingerprint,validate_plan,UnknownOperation,planner_messages,dispatch_request
from orchestration_node import Cancelled

ACTIVE=('transcribing','planning','executing','cancelling')


def post_json(url,payload,timeout):
    data=json.dumps(payload,ensure_ascii=False,allow_nan=False).encode()
    request=Request(url,data=data,headers={'Content-Type':'application/json'})
    try:
        with build_opener(ProxyHandler({}),NoRedirect()).open(request,timeout=timeout) as response:
            raw=response.read(2*1024*1024+1)
        if len(raw)>2*1024*1024:raise ValueError('Provider response exceeds 2 MiB')
        value=json.loads(raw)
        if not isinstance(value,dict):raise ValueError('Provider returned a non-object response')
        return value
    except HTTPError as error:raise ValueError(f'Provider returned HTTP {error.code}; check provider address, model and service logs') from None
    except (URLError,TimeoutError) as error:raise ValueError('Provider connection failed or timed out: '+str(getattr(error,'reason',error))) from None


def dora_dependencies():
    missing=[name for name in ('dora','pyarrow','yaml') if importlib.util.find_spec(name) is None]
    if missing:return dict(dora=False,error='Missing optional orchestration dependencies: '+', '.join(missing)+'. Run the documented setup --orchestration first.')
    mise=shutil.which('mise')
    if not mise:return dict(dora=False,error='mise is unavailable; activate the installed development environment')
    try:
        result=subprocess.run([mise,'where','github:dora-rs/dora[matching=dora-cli-]@1.0.1'],capture_output=True,text=True,timeout=5,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0)
        path=Path(result.stdout.strip())/('dora.exe' if os.name=='nt' else 'dora')
        if result.returncode or not path.is_file():raise ValueError('Dora CLI 1.0.1 is not installed in mise')
        return dict(dora=True,cli=str(path))
    except (OSError,ValueError,subprocess.TimeoutExpired):return dict(dora=False,error='Dora CLI 1.0.1 is unavailable in mise; install it through the documented environment setup')


class Orchestrator:
    def __init__(self,runtime,*,provider=post_json,dependencies=None,flow_runner=None):
        self.runtime=runtime;self.root=runtime.root/'orchestration';self.runs=self.root/'runs';self.runs.mkdir(parents=True,exist_ok=True)
        self.lock=threading.RLock();self.file_lock=threading.Lock();self.executor=ThreadPoolExecutor(max_workers=2,thread_name_prefix='g1-orchestration')
        self.provider=provider;self.flow_runner=flow_runner or self.run_flow;self.active=None;self.future=None;self.process=None
        self.cancel_event=threading.Event();self.token=None;self.dispatched=set();self.closed=False
        self.config=dict(DEFAULT_CONFIG);self.config_error=None
        try:
            if (self.root/'providers.json').exists():self.config=config(json.loads((self.root/'providers.json').read_text(encoding='utf-8')))
        except (OSError,ValueError) as error:self.config_error='Saved provider configuration is invalid; save valid settings before planning: '+str(error)
        self.dependencies=dict(dependencies) if dependencies is not None else dict(dora=False,error='Checking installed Dora dependencies')
        if dependencies is None:self.executor.submit(self._dependencies)
        # A restart never silently replays an approved/unfinished command.
        for directory in self.runs.iterdir():
            if directory.is_dir() and (directory/'report.json').exists():
                try:
                    report=json.loads((directory/'report.json').read_text(encoding='utf-8'))
                    if report.get('phase') in ACTIVE:
                        report.update(phase='cancelled' if (directory/'cancel.json').exists() else 'failed',error='Runtime restarted; execution was not resumed',message='Re-plan from current state',updated=time.time())
                        atomic_json(directory/'report.json',report)
                except (OSError,ValueError):pass
        self.executor.submit(self.save)

    def _dependencies(self):
        available=dora_dependencies()
        with self.lock:self.dependencies=available

    def state(self):
        with self.lock:
            available={k:v for k,v in self.dependencies.items() if k!='cli'}
            active=copy.deepcopy(self.active)
            # Reports are cached; the physics publish path must not scan files.
            return dict(config=dict(self.config),configuration_error=self.config_error,available=available,active=active,history=copy.deepcopy(getattr(self,'history',[])))

    def snapshot(self):
        with self.runtime.lock:state=copy.deepcopy(self.runtime.snapshot)
        state['control_revision']=getattr(self.runtime,'control_revision',state.get('control_revision',0))
        state.pop('orchestration',None)
        return state

    def busy(self):
        with self.lock:return bool(self.active and self.active['phase'] in ACTIVE)

    def executing(self):
        with self.lock:return bool(self.active and self.active['phase'] in ('executing','cancelling'))

    def save(self):
        """Called in background tasks, never as part of state publication."""
        with self.file_lock:
            with self.lock:report=copy.deepcopy(self.active)
            if report:
                Path(report['directory']).mkdir(parents=True,exist_ok=True)
                atomic_json(Path(report['directory'])/'report.json',report)
            summaries=[]
            for path in sorted(self.runs.glob('*/report.json'),reverse=True)[:50]:
                try:
                    item=json.loads(path.read_text(encoding='utf-8'))
                    summaries.append({key:item.get(key) for key in ('id','kind','phase','title','message','created','updated','directory')})
                except (ValueError,OSError):pass
            with self.lock:self.history=summaries

    def update(self,run_id,**changes):
        with self.lock:
            if not self.active or self.active['id']!=run_id:return
            if self.active['phase']=='cancelled' and changes.get('phase') not in (None,'cancelled'):return
            self.active.update(changes,updated=time.time())
        self.save()

    def require_idle(self):
        if self.closed:raise ValueError('Orchestration is shutting down')
        if self.busy():raise ValueError('Cancel or finish the current request first')

    def command(self,op,p):
        """Fast entry point called from HTTP, not from the physics command queue."""
        action=op.removeprefix('orchestration/')
        with self.lock:
            if action=='cancel':
                exact(p,('id',),('id',))
                if not self.active or self.active['id']!=p['id']:raise ValueError('Current request ID differs')
                if not self.busy():return dict(id=p['id'],phase=self.active['phase'],message='Request is already stopped')
                if self.cancel_event.is_set():return dict(id=p['id'],phase='cancelling',message='Cancellation is already pending')
                executing=self.executing();self.cancel_event.set()
                phase='cancelling' if executing else 'cancelled'
                self.active.update(phase=phase,message='Stopping; no later actions will be dispatched' if executing else 'Cancelled; any pending provider response will be discarded',updated=time.time())
                if not executing:
                    # Persist cancellation intent before allowing a new request.
                    directory=Path(self.active['directory']);directory.mkdir(parents=True,exist_ok=True)
                    # A dedicated filename avoids racing the report writer's atomic temporary file.
                    atomic_json(directory/'cancel.json',dict(time=time.time()))
                self.executor.submit(self._cancel,p['id'],executing,None if executing else copy.deepcopy(self.active))
                return dict(id=p['id'],phase=phase,message='Cancellation requested')
            self.require_idle()
            if action=='configure':
                value=config(p)
                atomic_json(self.root/'providers.json',value)
                self.config=value;self.config_error=None
                return dict(message='Provider configuration saved',config=value)
            if self.config_error and action in ('plan','transcribe'):raise ValueError(self.config_error)
            if action=='inspect':
                exact(p,('id',),('id',));run_id=identifier(p['id'])
                # Small bounded report; no model, dataset or provider requests here.
                path=self.runs/run_id/'report.json'
                if not path.is_file() or path.stat().st_size>2*1024*1024:raise ValueError('Report unavailable')
                self.active=json.loads(path.read_text(encoding='utf-8'));return copy.deepcopy(self.active)
            if action=='execute':
                exact(p,('id','plan_sha256'),('id','plan_sha256'))
                if not self.active or self.active['id']!=p['id'] or self.active['phase']!='review':raise ValueError('Select a reviewed plan before executing')
                if not self.dependencies.get('dora'):raise ValueError(self.dependencies.get('error','Dora unavailable'))
                if p['plan_sha256']!=self.active.get('plan_sha256'):raise ValueError('Plan approval hash differs; review the current plan')
                state=self.snapshot()
                self.check_source(state)
                if fingerprint(state)!=self.active['state_fingerprint']:raise ValueError('Plan is stale: control state or installed modules changed. Generate and review a new plan.')
                validate_plan(self.active['plan'],state)
                dispatch_request(self.active['plan']['steps'][0],state)
                self.token=secrets.token_hex(24);self.dispatched=set();self.cancel_event=threading.Event()
                self.active.update(phase='executing',steps=[],message='Starting approved Dora dataflow',updated=time.time())
                run_id=self.active['id'];self.future=self.executor.submit(self._execute,run_id)
                return dict(id=run_id,phase='executing',message='Approved plan started; await measured results')
            if action not in ('transcribe','plan'):raise ValueError('Unknown orchestration operation')
            if action=='transcribe':exact(p,('wav_path',),('wav_path',));text(p['wav_path'],'wav_path',4096)
            else:
                exact(p,('text','transcript_id'),('text',));text(p['text'],'text')
                if 'transcript_id' in p:identifier(p['transcript_id'])
            run_id=time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:8];directory=self.runs/run_id
            self.cancel_event=threading.Event();now=time.time()
            self.active=dict(id=run_id,kind=action,phase='transcribing' if action=='transcribe' else 'planning',text=p.get('text',''),transcript='',plan=None,
                plan_sha256=None,steps=[],message='Transcribing WAV' if action=='transcribe' else 'Requesting a typed plan; no action will execute',error=None,
                directory=str(directory),created=now,updated=now,title='语音转录' if action=='transcribe' else '文本规划')
            self.future=self.executor.submit(self._prepare,run_id,action,dict(p),dict(self.config),self.snapshot(),self.cancel_event)
            return dict(id=run_id,phase=self.active['phase'],message=self.active['message'])

    def _check(self,event=None):
        if (event or self.cancel_event).is_set() or self.closed:raise Cancelled('Request cancelled; no action was executed')

    def _prepare(self,run_id,action,p,settings,state,cancel_event):
        try:
            directory=self.runs/run_id;directory.mkdir(parents=True,exist_ok=True)
            atomic_json(directory/'input.json',dict(schema='dorobot.instruction-input.v1',kind=action,input=p,providers=settings,created=time.time(),
                runtime_identity={k:state.get(k) for k in ('pid','source_revision','model_sha256','project_root','control_revision')}))
            self.save();self._check(cancel_event)
            if action=='transcribe':
                source=Path(p['wav_path']).expanduser().resolve()
                if source.suffix.lower()!='.wav' or not source.is_file() or not 44<=source.stat().st_size<=20*1024*1024:
                    raise ValueError('Choose a WAV file between 44 bytes and 20 MiB')
                raw=source.read_bytes()
                with wave.open(io.BytesIO(raw),'rb') as wav:
                    seconds=wav.getnframes()/wav.getframerate()
                    if not 0<seconds<=120 or wav.getnchannels() not in (1,2):raise ValueError('WAV must be mono/stereo PCM and no longer than 120 seconds')
                (directory/'input.wav').write_bytes(raw)
                response=self.provider(settings['asr_url'],dict(audio=base64.b64encode(raw).decode('ascii'),format='wav',language='Chinese',stream=False),settings['request_timeout_seconds'])
                self._check(cancel_event);transcript=text(response.get('text'),'ASR transcript')
                atomic_json(directory/'asr-response.json',response)
                self.update(run_id,phase='completed',transcript=transcript,text=transcript,message='Transcription finished; edit the text, then request a plan')
            else:
                if p.get('transcript_id'):
                    source=self.runs/p['transcript_id']/'report.json'
                    report=json.loads(source.read_text(encoding='utf-8'))
                    if report.get('kind')!='transcribe' or report.get('phase')!='completed':raise ValueError('Referenced transcription is not complete')
                    atomic_json(directory/'transcription-source.json',dict(id=report['id'],transcript=report['transcript'],directory=report['directory']))
                messages=planner_messages(p['text'],state);atomic_json(directory/'planning-context.json',dict(state_fingerprint=fingerprint(state),messages=messages))
                response=self.provider(settings['llm_url'],dict(model=settings['llm_model'],messages=messages,temperature=0,max_tokens=4096,stream=False,response_format={'type':'json_object'}),settings['request_timeout_seconds'])
                self._check(cancel_event);atomic_json(directory/'llm-response.json',response)
                choices=response.get('choices')
                if not isinstance(choices,list) or not choices or not isinstance(choices[0],dict):raise ValueError('LLM response is missing choices[0].message.content')
                if choices[0].get('finish_reason')=='length':raise ValueError('LLM plan was truncated; simplify the instruction before requesting a new plan')
                message=choices[0].get('message')
                content=message.get('content') if isinstance(message,dict) else None
                content=text(content,'LLM JSON response',64000)
                if content.startswith('```') and content.endswith('```'):content=content.split('\n',1)[-1].rsplit('```',1)[0].strip()
                value=json.loads(content,parse_constant=lambda v:(_ for _ in ()).throw(ValueError('Nonfinite plan number')))
                try:plan=validate_plan(value,state)
                except UnknownOperation as error:
                    self.update(run_id,phase='idle',message=str(error),title='无法匹配可执行任务');return
                atomic_json(directory/'plan.json',plan)
                self.update(run_id,phase='review' if plan['steps'] else 'idle',plan=plan,plan_sha256=digest(plan),state_fingerprint=fingerprint(state),
                    title=plan['title'],source=dict(provider=settings['llm_url'],model=settings['llm_model'],transcript_id=p.get('transcript_id')),
                    message='Review this plan and explicitly execute it' if plan['steps'] else plan['reason'] or 'No supported action matched; nothing was executed')
        except Cancelled as error:self.update(run_id,phase='cancelled',message=str(error))
        except Exception as error:self.update(run_id,phase='failed',error=str(error),message='Request failed; no plan action was executed')

    def _cancel(self,run_id,executing,cancel_report=None):
        directory=self.runs/run_id;directory.mkdir(parents=True,exist_ok=True)
        if executing:atomic_json(directory/'cancel.json',dict(time=time.time()))
        if cancel_report:
            with self.file_lock:atomic_json(directory/'report.json',cancel_report)
        if executing:
            try:self.runtime.request('orchestration/halt',{'id':run_id})
            except Exception as error:self.update(run_id,error='Cancellation requested but runtime pause failed: '+str(error))
        self.save()

    def dispatch(self,p,command):
        exact(p,('id','token','index'),('id','token','index'))
        with self.lock:
            self._check()
            if not self.active or self.active['phase']!='executing' or p['id']!=self.active['id'] or not secrets.compare_digest(str(p['token']),self.token or ''):
                raise ValueError('No matching approved execution owns control')
            index=p['index']
            if isinstance(index,bool) or not isinstance(index,int) or index!=len(self.dispatched) or index>=len(self.active['plan']['steps']):raise ValueError('Duplicate, stale, or out-of-order plan step')
            step=self.active['plan']['steps'][index]
            # Re-read authoritative current state on the physics thread, never trust the LLM catalogue.
            self.runtime.publish();state=self.snapshot();operation,arguments=dispatch_request(step,state)
            self._check();result=command(operation,arguments)
            self.dispatched.add(index)
            return result

    def _execute(self,run_id):
        directory=self.runs/run_id
        result=None
        try:
            self._check();self.save()
            with self.lock:approved=dict(id=run_id,token=self.token,plan=copy.deepcopy(self.active['plan']))
            atomic_json(directory/'approved.json',approved)
            result=self.flow_runner(directory,approved)
            if self.cancel_event.is_set():result.update(phase='cancelled',message='Execution cancelled; no later actions were dispatched')
        except Cancelled as error:result=dict(phase='cancelled',message=str(error))
        except Exception as error:result=dict(phase='failed',error=str(error),message='Dora execution failed; inspect the saved report and logs')
        finally:
            # Stop any accepted active action on uncertain/error completion. Never claim an ACK succeeded.
            if not result or result.get('phase')!='completed':
                try:
                    halted=self.runtime.request('orchestration/halt',{'id':run_id})
                    if halted.get('remote_control_owned'):
                        until=time.monotonic()+15
                        while time.monotonic()<until and (self.snapshot().get('operator_session') or {}).get('control_owned'):time.sleep(.1)
                        if (self.snapshot().get('operator_session') or {}).get('control_owned'):
                            result=dict(result or {},phase='failed',error='Remote cancellation is unconfirmed; external operator still owns execution. Retry operator cancellation before another task.',message='Local sequence stopped; remote stop was not confirmed')
                except Exception as error:
                    if result is None:result={}
                    result.update(error='Execution stopped, but runtime pause could not be confirmed: '+str(error))
            with self.lock:self.token=None
            self.update(run_id,**{k:v for k,v in (result or {}).items() if k in ('phase','steps','message','error')})

    def run_flow(self,directory,approved):
        import yaml
        from processes import terminate_owned
        self.check_source(self.snapshot())
        with self.lock:cli=self.dependencies['cli']
        script=str(Path(__file__).with_name('orchestration_node.py').resolve());url=self.runtime.orchestration_url
        def node(role):return dict(id=role,path=sys.executable,args=shlex.join([script,'--role',role,'--directory',str(directory),'--runtime-url',url]))
        source=node('source');source['outputs']=['plan']
        executor=node('executor');executor.update(inputs={'plan':'source/plan'},outputs=['result'])
        reporter=node('reporter');reporter['inputs']={'result':{'source':'executor/result','queue_size':64}}
        graph=directory/'dataflow.yml';graph.write_text(yaml.safe_dump({'nodes':[source,executor,reporter]},sort_keys=False),encoding='utf-8')
        budget=int(sum(s['timeout_seconds'] for s in approved['plan']['steps']))+45
        env=os.environ.copy();temporary=ROOT/'tmp/g1-workbench/orchestration'/approved['id']/'temp';temporary.mkdir(parents=True,exist_ok=True)
        env.update(TEMP=str(temporary),TMP=str(temporary),TMPDIR=str(temporary));env['PATH']=str(Path(sys.executable).parent)+os.pathsep+env.get('PATH','')
        with (directory/'dora.log').open('wb') as log:
            process=subprocess.Popen([cli,'run',str(graph),'--stop-after',f'{budget}s'],cwd=directory,env=env,stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.STDOUT,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0,start_new_session=os.name!='nt')
            with self.lock:self.process=process
            deadline=time.monotonic()+budget+10;cancelled_at=None
            try:
                while process.poll() is None:
                    if self.cancel_event.is_set() and cancelled_at is None:cancelled_at=time.monotonic()
                    if time.monotonic()>deadline or (cancelled_at and time.monotonic()-cancelled_at>3):
                        terminate_owned(process)
                        if cancelled_at:raise Cancelled('Cancelled Dora execution')
                        raise TimeoutError('Dora dataflow exceeded its execution deadline')
                    progress=directory/'progress.json'
                    if progress.exists():
                        try:
                            value=json.loads(progress.read_text(encoding='utf-8'))
                            self.update(approved['id'],steps=value.get('steps',[]),message=value.get('message','Waiting for measured completion'))
                        except (ValueError,OSError):pass
                    time.sleep(.1)
                report=directory/'execution.json'
                if not report.exists():raise ValueError(f'Dora exited {process.returncode} without a complete execution report')
                result=json.loads(report.read_text(encoding='utf-8'))
                if process.returncode!=0 and result['phase']=='completed':raise ValueError('Dora failed after the report; inspect dora.log')
                return result
            finally:
                if process.poll() is None:terminate_owned(process)
                with self.lock:self.process=None

    def check_source(self,state):
        if state.get('source_revision'):
            from identity import source_revision
            if source_revision()!=state['source_revision']:raise ValueError('Runtime source changed after startup. Restart the runtime through the canonical launcher before executing Dora nodes.')

    def close(self):
        self.closed=True;self.cancel_event.set()
        with self.lock:active=copy.deepcopy(self.active)
        if active and active['phase'] in ACTIVE:
            directory=Path(active['directory']);directory.mkdir(parents=True,exist_ok=True)
            atomic_json(directory/'cancel.json',dict(time=time.time()))
        self.executor.shutdown(wait=False,cancel_futures=True)
