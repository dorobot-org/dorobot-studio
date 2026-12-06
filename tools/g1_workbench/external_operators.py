"""Registered HTTP task operators; no imported code and no implicit robot control.

The simulation owner calls command/poll. HTTP runs on one bounded worker.
Schema dialect: a deliberately enforced subset of JSON Schema, rejected rather
than silently ignored when unsupported constraints are supplied.
"""
import copy
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import queue
import re
import socket
import threading
import time
import uuid
from urllib.parse import urlsplit, quote
from local_paths import io_path

PROTOCOL = 'dorobot.external-operator.v1'
MAX_RESULT = 1024 * 1024
MAX_REQUEST = 20 * 1024 * 1024
MAX_RUN_INPUT_BYTES = 1024 * 1024 * 1024
TERMINAL = {'completed', 'failed', 'cancelled'}


def _json(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(',', ':')).encode('utf-8')


def _read(path):
    return json.loads(Path(path).read_text(encoding='utf-8'), parse_constant=lambda value: (_ for _ in ()).throw(ValueError('Non-finite JSON value')))


def _write(path, value):
    path = io_path(path); path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + '.tmp-' + uuid.uuid4().hex)
    try:
        with temporary.open('wb') as stream:
            stream.write(_json(value));stream.flush();os.fsync(stream.fileno())
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def _schema(schema, depth=0):
    if depth > 12 or not isinstance(schema, dict):
        raise ValueError('Schema must be an object with at most 12 nesting levels')
    supported = {'type','properties','required','additionalProperties','items','enum','minimum','maximum','minLength','maxLength','minItems','maxItems','description','title','$schema'}
    if set(schema) - supported:
        raise ValueError('Unsupported schema keywords: ' + ', '.join(sorted(set(schema) - supported)))
    kind = schema.get('type')
    if kind not in ('object','array','string','number','integer','boolean','null'):
        raise ValueError('Every schema node must declare one supported type')
    if kind == 'object':
        properties = schema.get('properties', {})
        required = schema.get('required', [])
        if not isinstance(properties, dict) or len(properties) > 128 or not all(isinstance(k, str) for k in properties):
            raise ValueError('Object properties must be a bounded string-keyed object')
        if not isinstance(required, list) or not all(isinstance(k, str) and k in properties for k in required) or len(set(required)) != len(required):
            raise ValueError('Required fields must name declared properties without duplicates')
        if not isinstance(schema.get('additionalProperties', False), bool):
            raise ValueError('additionalProperties must be boolean in this dialect')
        for child in properties.values(): _schema(child, depth + 1)
    if kind == 'array':
        if 'items' not in schema: raise ValueError('Array schemas require items')
        _schema(schema['items'], depth + 1)
    for key in ('minimum','maximum','minLength','maxLength','minItems','maxItems'):
        if key in schema:
            value = schema[key]
            if isinstance(value, bool) or not isinstance(value, (int,float)) or not math.isfinite(value):
                raise ValueError(key + ' must be finite')
            if key not in ('minimum','maximum') and (not isinstance(value, int) or value < 0):
                raise ValueError(key + ' must be a nonnegative integer')
    if 'enum' in schema and (not isinstance(schema['enum'], list) or not schema['enum'] or len(schema['enum']) > 128):
        raise ValueError('enum must contain 1 to 128 JSON values')
    _json(schema)


def validate_arguments(schema, value):
    """Validate both the registered dialect and a JSON value; return unchanged."""
    _schema(schema)
    if len(_json(value)) > MAX_RESULT: raise ValueError('Arguments/result exceed 1 MiB')
    def visit(node, item, path):
        kind = node['type']
        valid = {'object': isinstance(item, dict), 'array': isinstance(item, list), 'string': isinstance(item, str),
                 'number': not isinstance(item, bool) and isinstance(item, (int,float)),
                 'integer': not isinstance(item, bool) and isinstance(item, int),
                 'boolean': isinstance(item, bool), 'null': item is None}[kind]
        if not valid: raise ValueError(f'{path}: expected {kind}')
        if 'enum' in node and not any(type(item) is type(candidate) and item == candidate for candidate in node['enum']):
            raise ValueError(f'{path}: value is outside enum')
        if kind == 'object':
            properties = node.get('properties', {})
            for key in node.get('required', []):
                if key not in item: raise ValueError(f'{path}: missing {key}')
            for key, child in item.items():
                if key not in properties:
                    if not node.get('additionalProperties', False): raise ValueError(f'{path}: unexpected field {key}')
                else: visit(properties[key], child, f'{path}.{key}')
        if kind == 'array':
            for index, child in enumerate(item): visit(node['items'], child, f'{path}[{index}]')
        if kind in ('number','integer'):
            if not math.isfinite(item): raise ValueError(f'{path}: number must be finite')
            if 'minimum' in node and item < node['minimum']: raise ValueError(f'{path}: below minimum')
            if 'maximum' in node and item > node['maximum']: raise ValueError(f'{path}: above maximum')
        if kind in ('string','array'):
            low, high = ('minLength','maxLength') if kind == 'string' else ('minItems','maxItems')
            if low in node and len(item) < node[low]: raise ValueError(f'{path}: too short')
            if high in node and len(item) > node[high]: raise ValueError(f'{path}: too long')
    visit(schema, value, '$'); return value


def _metadata(value):
    if not isinstance(value, dict): raise ValueError('Operator registration must be an object')
    allowed = {'id','title','description','version','endpoint','input_schema','output_schema','timeout_seconds','input_sources','native_capabilities'}
    if set(value) - allowed: raise ValueError('Unknown operator registration fields')
    identifier = value.get('id', '')
    if not isinstance(identifier, str) or not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]{0,63}', identifier): raise ValueError('Invalid operator id')
    for name in ('title','description','version'):
        if not isinstance(value.get(name), str) or not value[name].strip() or len(value[name]) > (4096 if name == 'description' else 200):
            raise ValueError('Missing or oversized operator ' + name)
    endpoint = value.get('endpoint', '')
    try: parsed = urlsplit(endpoint); parsed.port
    except (ValueError, TypeError): raise ValueError('Invalid operator endpoint')
    if parsed.scheme not in ('http','https') or not parsed.hostname or parsed.username or parsed.password or parsed.query or parsed.fragment or any(c.isspace() for c in endpoint):
        raise ValueError('Endpoint must be an explicit HTTP(S) base URL without credentials, query or fragment')
    timeout = value.get('timeout_seconds', 60)
    if isinstance(timeout, bool) or not isinstance(timeout, (int,float)) or not math.isfinite(timeout) or not 1 <= timeout <= 600:
        raise ValueError('timeout_seconds must be between 1 and 600')
    for name in ('input_schema','output_schema'):
        schema = value.get(name); _schema(schema)
        if schema['type'] != 'object': raise ValueError(name + ' root must have type object')
    sources = value.get('input_sources', [])
    if not isinstance(sources, list) or len(sources) > 5: raise ValueError('input_sources must be a list of at most five sources')
    seen = set()
    for source in sources:
        if not isinstance(source, dict): raise ValueError('Input source must be an object')
        if source.get('kind') == 'robot_state':
            if set(source) != {'kind'}: raise ValueError('robot_state has no arbitrary fields')
        elif source.get('kind') == 'camera_rgb':
            if set(source) != {'kind','camera'} or source['camera'] not in ('overview','head','left_wrist','right_wrist'): raise ValueError('Unknown camera source')
        else: raise ValueError('Only registered robot_state/camera_rgb snapshots are supported; live streams are not implicit')
        key = _json(source)
        if key in seen: raise ValueError('Duplicate input source')
        seen.add(key)
    capabilities=value.get('native_capabilities',[])
    if not isinstance(capabilities,list) or any(not isinstance(c,str) or c not in ('home','pause','move_end_effector') for c in capabilities) or len(set(capabilities))!=len(capabilities):raise ValueError('native_capabilities must list unique home/pause/move_end_effector permissions')
    result = copy.deepcopy(value);result.update(endpoint=endpoint.rstrip('/'),timeout_seconds=float(timeout),input_sources=sources,native_capabilities=capabilities)
    if len(_json(result)) > 256 * 1024: raise ValueError('Operator metadata too large')
    return result


def _http(endpoint, path, payload=None, timeout=5):
    data = _json(payload) if payload is not None else None
    if data is not None and len(data) > MAX_REQUEST: raise ValueError('Operator input request exceeds 20 MiB')
    url=urlsplit(endpoint+path)
    connection=(http.client.HTTPSConnection if url.scheme=='https' else http.client.HTTPConnection)(url.hostname,url.port,timeout=timeout)
    timer=None
    try:
        connection.connect()
        # Socket timeouts alone are inactivity limits. A total deadline also
        # interrupts a broken provider that slowly trickles headers/body.
        active_socket=connection.sock
        def expire():
            try:active_socket.shutdown(socket.SHUT_RDWR)
            except OSError:pass
        timer=threading.Timer(timeout,expire);timer.daemon=True;timer.start()
        connection.request('POST' if data is not None else 'GET',url.path+('?' + url.query if url.query else ''),body=data,headers={'Content-Type':'application/json','Accept':'application/json'})
        response=connection.getresponse();body=response.read(MAX_RESULT+1)
        if 300<=response.status<400:raise ValueError('Operator redirects are not permitted; register the final endpoint explicitly')
        if not 200<=response.status<300:raise ValueError('Operator HTTP '+str(response.status)+': '+body[:2048].decode('utf-8','replace'))
    finally:
        if timer:timer.cancel()
        connection.close()
    if len(body) > MAX_RESULT: raise ValueError('Operator response exceeds 1 MiB')
    value = json.loads(body, parse_constant=lambda text: (_ for _ in ()).throw(ValueError('Non-finite response')))
    if not isinstance(value, dict): raise ValueError('Operator response must be a JSON object')
    return value


class ExternalOperators:
    def __init__(self, runtime):
        self.runtime=runtime;self.root=Path(runtime.root)/'operators';self.root.mkdir(parents=True,exist_ok=True)
        self.registry_path=self.root/'registry.json';self.session_path=self.root/'session.json'
        self._registry={};self._session=None;self._operation=None;self.future=None;self.cancel_event=threading.Event();self.progress=queue.Queue(maxsize=1);self._tokens={};self._revoked=set()
        self.executor=ThreadPoolExecutor(max_workers=1,thread_name_prefix='g1-external-operator');self.closed=False
        self.configuration_error=None
        try:
            if self.registry_path.exists():
                document=_read(self.registry_path)
                if document.get('schema')!=PROTOCOL:raise ValueError('Unsupported external operator registry schema')
                for entry in document.get('operators',[]):
                    enabled=entry.get('enabled',False)
                    if not isinstance(enabled,bool):raise ValueError('Corrupt operator enabled flag')
                    metadata=_metadata({k:v for k,v in entry.items() if k not in ('enabled','schema')});metadata.update(enabled=enabled,schema=PROTOCOL)
                    if metadata['id'] in self._registry:raise ValueError('Duplicate registry id')
                    self._registry[metadata['id']]=metadata
            if self.session_path.exists():
                old=_read(self.session_path)
                if old and (old.get('loaded') or old.get('control_owned')):
                    old.update(phase='failed',reason='runtime_restarted',error='Runtime restarted; verify/cancel the external run and unload before loading again')
                    self._session=old
        except Exception as error:
            self.configuration_error=str(error)
            self._session=dict(id='configuration-error',phase='failed',loaded=self.session_path.exists(),control_owned=self.session_path.exists(),reason='configuration_error',error=str(error),message='External operator metadata needs repair; existing files were retained')

    def list(self):return copy.deepcopy(list(self._registry.values()))
    def state(self):return copy.deepcopy(self._session)
    def operation(self):return copy.deepcopy(self._operation)
    def _persist_registry(self):_write(self.registry_path,dict(schema=PROTOCOL,operators=self.list()))
    def _persist_session(self):_write(self.session_path,self._session)
    def _revoke(self,run_id):
        if run_id and run_id in self._tokens and run_id not in self._revoked:
            self.runtime.revoke_operator_control(run_id);self._revoked.add(run_id)
    def _entry(self, identifier):
        if identifier not in self._registry:raise ValueError('Unknown registered operator id')
        return self._registry[identifier]
    def _idle(self):
        if self.closed:raise ValueError('External operator manager is closed')
        if self.configuration_error:raise ValueError('External operator configuration needs repair: '+self.configuration_error)
        if self.future:raise ValueError('Wait for the current operator operation or cancel its run')
    def _loaded(self, identifier=None):
        return bool(self._session and self._session.get('loaded') and (identifier is None or self._session['id']==identifier))
    def _start(self,kind,entry,worker,*,run_id=None,session_values=None):
        self._idle();operation_id=uuid.uuid4().hex;now=time.time()
        self.cancel_event=threading.Event()
        previous_operation=self._operation;previous_session=self._session
        self._operation=dict(operation_id=operation_id,kind=kind,phase='running',id=entry['id'],started=now)
        previous=self._session or {}
        phase={'load':'loading','unload':'unloading','run':'running','cancel':'cancelling'}[kind]
        self._session=dict(id=entry['id'],phase=phase,loaded=kind!='load' or previous.get('loaded',False),control_owned=kind in ('run','cancel'),operation_id=operation_id,run_id=run_id,started=now,updated=now,result=None,error=None,reason=None,provenance=previous.get('provenance',[]))
        self._session.update(session_values or {})
        try:self._persist_session()
        except Exception:
            self._session=previous_session;self._operation=previous_operation;raise
        self.future=self.executor.submit(worker,operation_id,self.cancel_event)
        return dict(id=entry['id'],operation_id=operation_id,run_id=run_id,phase=phase,message='External operator operation accepted; wait for confirmed provider status')

    def command(self,op,payload):
        if not isinstance(payload,dict):raise ValueError('Operator command requires an object')
        p=payload;identifier=p.get('id');entry=self._registry.get(identifier)
        if op=='operator/cancel':
            if not self._session or not self._session.get('run_id'):raise ValueError('No external run to cancel')
            if identifier is not None and identifier!=self._session['id']:raise ValueError('Cancel targets a different operator')
            self._revoke(self._session['run_id'])
            if self.future:
                if self._operation['kind'] not in ('run','cancel'):raise ValueError('Load/unload cannot be interrupted; wait for their bounded HTTP result')
                self.cancel_event.set();self._session.update(phase='cancelling',control_owned=True);self._persist_session()
                return dict(id=self._session['id'],run_id=self._session['run_id'],operation_id=self._operation['operation_id'],phase='cancelling')
            if not self._session.get('control_owned'):raise ValueError('External run is already terminal')
            entry=self._entry(self._session['id']);run_id=self._session['run_id']
            return self._start('cancel',entry,lambda oid,event:self._cancel_remote(entry,run_id),run_id=run_id)
        self._idle()
        if op=='operator/register':
            entry=_metadata(p)
            if entry['id'] in self._registry:raise ValueError('Operator id already registered; use configure')
            entry.update(enabled=False,schema=PROTOCOL);self._registry[entry['id']]=entry;self._persist_registry();return copy.deepcopy(entry)
        entry=self._entry(identifier)
        if op=='operator/configure':
            if self._loaded(identifier) or (self._session and self._session.get('control_owned')):raise ValueError('Unload the operator before changing its endpoint or contract')
            config=p.get('config')
            if not isinstance(config,dict):raise ValueError('config must be an object')
            updated=_metadata(dict(config,id=identifier));updated.update(enabled=entry['enabled'],schema=PROTOCOL)
            self._registry[identifier]=updated;self._persist_registry();return copy.deepcopy(updated)
        if op=='operator/enable':
            if not isinstance(p.get('enabled'),bool):raise ValueError('enabled must be boolean')
            if not p['enabled'] and self._loaded(identifier):raise ValueError('Unload before disabling this external operator')
            entry['enabled']=p['enabled'];self._persist_registry();return copy.deepcopy(entry)
        if op=='operator/remove':
            if entry['enabled'] or self._loaded(identifier):raise ValueError('Disable and unload before removing a registered operator')
            del self._registry[identifier];self._persist_registry();return dict(id=identifier,message='Registration removed; external service and user data were not deleted')
        if op=='operator/load':
            if not entry['enabled']:raise ValueError('Enable this operator before loading')
            if self._loaded() or (self._session and self._session.get('control_owned')):raise ValueError('Unload/cancel the existing external session first')
            return self._start('load',entry,lambda oid,event:self._load(entry,oid))
        if op=='operator/unload':
            if not self._loaded(identifier):raise ValueError('This operator is not loaded')
            if self._session.get('control_owned'):raise ValueError('Cancel the running/unconfirmed external task before unloading')
            return self._start('unload',entry,lambda oid,event:self._unload(entry,oid))
        if op=='operator/run':
            if not entry['enabled'] or not self._loaded(identifier):raise ValueError('Enable and load this operator before running')
            if self._session.get('control_owned'):raise ValueError('Wait for confirmed completion or cancellation')
            arguments=copy.deepcopy(p.get('arguments',{}));validate_arguments(entry['input_schema'],arguments)
            inputs=self.runtime.capture_operator_inputs(copy.deepcopy(entry['input_sources'])) if entry['input_sources'] else []
            if not isinstance(inputs,list) or len(inputs)!=len(entry['input_sources']) or any(item.get('source')!=source for item,source in zip(inputs,entry['input_sources'])):
                raise ValueError('Runtime capture did not match registered input sources')
            run_id=uuid.uuid4().hex;request=dict(run_id=run_id,operator_id=identifier,arguments=arguments,inputs=inputs)
            if len(_json(request))>MAX_REQUEST:raise ValueError('Captured operator request exceeds 20 MiB')
            provenance=[dict(source=item['source'],captured_at=item.get('captured_at'),sim_time=item.get('sim_time'),bytes=len(_json(item.get('payload'))),sha256=hashlib.sha256(_json(item.get('payload'))).hexdigest()) for item in inputs]
            directory=self.root/'runs'/run_id
            control=self.runtime.grant_operator_control(entry,run_id)
            if not isinstance(control,dict) or not isinstance(control.get('token'),str) or not control['token']:raise ValueError('Runtime did not issue a run lease')
            self._tokens={run_id:control['token']};self._revoked.clear();request['control']=control
            self._observations=dict(count=0,last=None);self._audit_bytes=0;self._observation_archive={}
            try:ack=self._start('run',entry,lambda oid,event:self._run(entry,request,directory,event),run_id=run_id,session_values=dict(provenance=provenance,directory=str(directory)))
            except Exception:
                self._revoke(run_id);raise
            return ack
        raise ValueError('Unknown external operator command')

    def _load(self,entry,oid):
        attempted=False
        try:
            health=_http(entry['endpoint'],'/health',timeout=min(5,entry['timeout_seconds']))
            if health.get('schema')!=PROTOCOL or health.get('ready') is not True:raise ValueError('Provider health/schema is not ready')
            attempted=True;reply=_http(entry['endpoint'],'/load',dict(operation_id=oid,operator_id=entry['id']),timeout=min(5,entry['timeout_seconds']))
            if reply.get('operation_id')!=oid or reply.get('phase')!='ready':raise ValueError('Provider did not confirm this load operation')
            return dict(phase='ready',loaded=True,control_owned=False,reason='loaded',message='External resources loaded; task has not run')
        except Exception as error:return dict(phase='failed',loaded=attempted,control_owned=False,reason='load_failed',error=str(error))

    def _unload(self,entry,oid):
        try:
            reply=_http(entry['endpoint'],'/unload',dict(operation_id=oid,operator_id=entry['id']),timeout=min(5,entry['timeout_seconds']))
            if reply.get('operation_id')!=oid or reply.get('phase')!='unloaded':raise ValueError('Provider did not confirm this unload operation')
            return dict(phase='unloaded',loaded=False,control_owned=False,reason='unloaded',message='External resources unloaded')
        except Exception as error:return dict(phase='failed',loaded=True,control_owned=False,reason='unload_failed',error=str(error))

    def _reply(self,entry,run_id,reply):
        if reply.get('run_id')!=run_id:raise ValueError('Provider response belongs to a different run_id')
        phase=reply.get('phase')
        if phase not in TERMINAL|{'running'}:raise ValueError('Unsupported provider run phase')
        result=dict(phase=phase,loaded=True,control_owned=phase=='running',message=str(reply.get('message',''))[:4096],error=str(reply.get('error',''))[:4096] or None)
        if phase=='completed':
            validate_arguments(entry['output_schema'],reply.get('result'));result['result']=reply['result'];result['reason']='provider_completed'
        elif phase=='failed':result['reason']='provider_failed'
        elif phase=='cancelled':result['reason']='provider_cancelled'
        return result

    def _cancel_remote(self,entry,run_id):
        try:
            if run_id in self._tokens and run_id not in self._revoked:
                try:
                    self.runtime.request('operator/native/revoke',dict(id=entry['id'],run_id=run_id,token=self._tokens[run_id],request_id='cancel-'+run_id));self._revoked.add(run_id)
                except Exception:pass # Owner poll/close repeats revocation before releasing the session.
            reply=self._reply(entry,run_id,_http(entry['endpoint'],'/cancel',dict(run_id=run_id),timeout=3))
            deadline=time.monotonic()+3
            while reply['phase']=='running' and time.monotonic()<deadline:
                time.sleep(.1);reply=self._reply(entry,run_id,_http(entry['endpoint'],'/status?run_id='+quote(run_id,safe=''),timeout=2))
            if reply['phase']=='running':raise ValueError('Provider did not confirm cancellation')
            return reply
        except Exception as error:return dict(phase='failed',loaded=True,control_owned=True,reason='cancel_unconfirmed',error=str(error),message='Remote stop is unconfirmed; retry cancel before any new task')

    def _progress(self,value):
        try:self.progress.put_nowait(value)
        except queue.Full:
            try:self.progress.get_nowait()
            except queue.Empty:pass
            self.progress.put_nowait(value)

    def _run(self,entry,request,directory,event):
        run_id=request['run_id'];deadline=time.monotonic()+entry['timeout_seconds'];remote_started=False
        try:
            self._archive_input(directory,'request.json',request,run_id,event);_write(directory/'operator.json',entry)
            if event.is_set():raise ValueError('External run cancelled before delivery')
            remote_started=True
            result=self._run_reply(entry,run_id,_http(entry['endpoint'],'/run',request,timeout=min(5,entry['timeout_seconds'])),event)
            while result['phase']=='running':
                self._progress(self._redact(dict(message=result.get('message','Waiting for remote completion')),run_id))
                if event.wait(.1):
                    result=self._cancel_remote(entry,run_id);break
                if time.monotonic()>=deadline:
                    result=self._cancel_remote(entry,run_id)
                    if not result.get('control_owned'):result.update(phase='failed',reason='run_timeout',error='External task exceeded its configured timeout and was stopped')
                    break
                result=self._run_reply(entry,run_id,_http(entry['endpoint'],'/status?run_id='+quote(run_id,safe=''),timeout=min(5,max(.2,deadline-time.monotonic()))),event)
        except Exception as error:
            result=self._cancel_remote(entry,run_id) if remote_started else dict(loaded=True,control_owned=False)
            if not result.get('control_owned'):result.update(phase='cancelled' if event.is_set() else 'failed',reason='run_cancelled' if event.is_set() else 'run_failed',error=str(error))
            else:result['error']=str(error)+'; '+str(result.get('error',''))
        result=self._redact(result,run_id);result['observations']=self._observations
        result['input_archive_bytes']=self._audit_bytes
        try:_write(directory/'result.json',dict(run_id=run_id,**result))
        except OSError as error:result.update(phase='failed',reason='audit_write_failed',error=str(result.get('error') or '')+'; Result audit could not be saved: '+str(error))
        return result

    def _archive_input(self,directory,relative,value,run_id,event):
        if event.is_set():raise ValueError('Cancelled before input archive')
        value=self._redact(value,run_id);data=_json(value)
        if len(data)>MAX_REQUEST:raise ValueError('Input archive group exceeds 20 MiB')
        if self._audit_bytes+len(data)>MAX_RUN_INPUT_BYTES:raise ValueError('External run input archive exceeds its 1 GiB limit; task stopped before sending unsaved input')
        _write(directory/relative,value)
        self._audit_bytes+=len(data)
        return dict(path=str(relative).replace('\\','/'),bytes=len(data),sha256=hashlib.sha256(data).hexdigest())

    def _archive_observation(self,run_id,observation,event):
        directory=self.root/'runs'/run_id;value=self._redact(observation,run_id)
        request_id=value['request_id'];data=_json(value);digest=hashlib.sha256(data).hexdigest()
        previous=self._observation_archive.get(request_id)
        if previous:
            if previous['archive']['sha256']!=digest:raise ValueError('Repeated observation request_id changed its archived content')
            existing=(directory/previous['archive']['path']).read_bytes()
            if len(existing)!=previous['archive']['bytes'] or hashlib.sha256(existing).hexdigest()!=digest:raise ValueError('Archived observation was changed or truncated')
            return previous
        if len(self._observation_archive)>=2048:raise ValueError('External run exceeded 2048 archived observations')
        relative=Path('observations')/(hashlib.sha256(request_id.encode()).hexdigest()+'.json')
        archive=self._archive_input(directory,relative,value,run_id,event)
        summary={key:value.get(key) for key in ('request_id','sequence','scene_sequence','sim_time','captured_at','consistency')}
        summary.update(archive=archive,delivery='prepared',input_archive_bytes=self._audit_bytes)
        summary['provenance']=[dict(source=item['source'],captured_at=item.get('captured_at'),sim_time=item.get('sim_time'),bytes=len(_json(item.get('payload'))),sha256=hashlib.sha256(_json(item.get('payload'))).hexdigest()) for item in value['inputs']]
        with (directory/'observations.jsonl').open('ab') as log:
            log.write(_json(summary)+b'\n');log.flush();os.fsync(log.fileno())
        self._observation_archive[request_id]=summary
        self._observations=dict(count=len(self._observation_archive),last=summary)
        self._progress(dict(observations=self._observations,input_archive_bytes=self._audit_bytes))
        return summary

    def _redact(self,value,run_id):
        token=self._tokens.get(run_id)
        if isinstance(value,dict):return {key:self._redact(item,run_id) for key,item in value.items()}
        if isinstance(value,list):return [self._redact(item,run_id) for item in value]
        if isinstance(value,str) and token:return value.replace(token,'<redacted>')
        return value

    def _run_reply(self,entry,run_id,reply,event):
        if 'native_request' in reply and 'observation_request' in reply:raise ValueError('Wait for one request result before requesting another action or observation')
        if 'observation_request' in reply:
            if reply.get('run_id')!=run_id or reply.get('phase')!='running':raise ValueError('Observation request must belong to the current running task')
            from operator_control import execute_observation_request
            observation=execute_observation_request(self.runtime,entry,run_id,reply['observation_request'],event)
            if event.is_set():raise ValueError('Observation cancelled before delivery')
            if observation.get('phase')=='completed':
                inputs=observation.get('inputs')
                if not isinstance(inputs,list) or len(inputs)!=len(entry['input_sources']) or any(item.get('source')!=source for item,source in zip(inputs,entry['input_sources'])):raise ValueError('Observation sources do not match registration')
                self._archive_observation(run_id,observation,event)
            if event.is_set():raise ValueError('Observation cancelled after archiving, before delivery')
            acknowledgement=_http(entry['endpoint'],'/observation-result',dict(run_id=run_id,**observation),timeout=5)
            if acknowledgement.get('run_id')!=run_id:raise ValueError('Observation acknowledgement belongs to another run')
            if observation.get('phase')!='completed':raise ValueError('Observation did not complete: '+str(observation.get('error',observation.get('phase','unknown'))))
        if 'native_request' in reply:
            if reply.get('run_id')!=run_id or reply.get('phase')!='running':raise ValueError('Native request must belong to the current running task')
            if not entry['native_capabilities']:raise ValueError('This operator has no registered native capabilities')
            from operator_control import execute_native_request
            result=execute_native_request(self.runtime,entry,run_id,reply['native_request'],event)
            acknowledgement=_http(entry['endpoint'],'/native-result',dict(run_id=run_id,**result),timeout=5)
            if acknowledgement.get('run_id')!=run_id:raise ValueError('Native result acknowledgement belongs to another run')
            if result.get('phase')!='completed':
                raise ValueError('Native action did not complete: '+str(result.get('error',result.get('phase','unknown'))))
        return self._reply(entry,run_id,reply)

    def poll(self):
        while True:
            try:progress=self.progress.get_nowait()
            except queue.Empty:break
            if self._session:self._session.update(progress)
        if not self.future or not self.future.done():return
        future=self.future;self.future=None
        try:result=future.result()
        except Exception as error:result=dict(phase='failed',loaded=True,control_owned=True,reason='worker_failed',error=str(error))
        run_id=self._session.get('run_id');self._revoke(run_id);result=self._redact(result,run_id)
        self._session.update(result,updated=time.time())
        try:self._persist_session()
        except OSError as error:self._session.update(phase='failed',reason='audit_write_failed',error='Operator session could not be saved: '+str(error))
        self._operation.update(phase='failed' if self._session['phase']=='failed' else 'completed',finished=time.time(),reason=self._session.get('reason'),error=self._session.get('error'))

    def close(self):
        self.closed=True
        if self._session:self._revoke(self._session.get('run_id'))
        self.cancel_event.set();self.executor.shutdown(wait=False,cancel_futures=True)
