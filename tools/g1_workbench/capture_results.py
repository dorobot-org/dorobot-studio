"""Producer-owned correlation and durable results, separate from raw episodes."""
import copy
from pathlib import Path
import threading
import time
import uuid

from dataset import atomic_json, identifier

SCHEMA='dorobot.agent-capture-result.v1'


class CaptureResults:
    def __init__(self,root):
        self.root=Path(root)/'capture-results'
        self.lock=threading.RLock()
        self.operations={}

    def _persist(self,value):
        self.root.mkdir(parents=True,exist_ok=True)
        atomic_json(self.root/(value['operation_id']+'.json'),value)

    def start(self,task,count,seed):
        value=dict(schema=SCHEMA,operation_id=uuid.uuid4().hex,task_id=task['id'],
            task_revision=task.get('revision'),seed=seed,requested_episodes=count,
            created=time.time(),phase='accepted',captures=[])
        with self.lock:
            self._persist(value)
            self.operations[value['operation_id']]=value
        return value['operation_id']

    def begun(self,operation_id,token,header):
        with self.lock:
            value=self.operations[operation_id]
            if header.get('task',{}).get('id')!=value['task_id']:
                raise ValueError('Capture begin task differs from its operation')
            captures=value['captures']
            if any(item['capture_token']==token for item in captures):return
            updated=copy.deepcopy(value)
            updated['phase']='capturing'
            updated['captures'].append(dict(operation_id=operation_id,capture_token=token,
                episode_id=header['id'],task_id=value['task_id'],phase='recording'))
            self._persist(updated)
            self.operations[operation_id]=updated

    def finished(self,operation_id,token,header):
        with self.lock:
            value=self.operations[operation_id]
            updated=copy.deepcopy(value)
            capture=next((item for item in updated['captures'] if item['capture_token']==token),None)
            if (capture is None or capture['episode_id']!=header.get('id')
                    or header.get('task',{}).get('id')!=value['task_id']
                    or header.get('status') not in ('saved','discarded') or 'finished' not in header
                    or not isinstance(header.get('header_sha256'),str) or len(header['header_sha256'])!=64):
                raise ValueError('Finalized capture lacks its producer begin/hash identity')
            capture.update(phase='durable',status=header['status'],success=header.get('success'),
                recording_saved=header['status']=='saved',task_success=header.get('success'),
                frames=header['frames'],finished=header['finished'],header_sha256=header['header_sha256'])
            try:self._persist(updated)
            except Exception as error:
                # Never advertise a completion which failed to persist.
                value['phase']='completion_failed';value['error']=str(error)
                raise
            self.operations[operation_id]=updated

    def failed(self,operation_id,error):
        with self.lock:
            updated=copy.deepcopy(self.operations[operation_id]);updated['error']=str(error)
            if not updated['captures']:
                updated.update(phase='failed',closed=time.time())
            self._persist(updated);self.operations[operation_id]=updated

    def close_idle(self,active_operation,active_token):
        with self.lock:
            for operation_id,value in list(self.operations.items()):
                if operation_id==active_operation or active_token is not None:continue
                if value['phase'] not in ('accepted','capturing'):continue
                if any(item['phase']!='durable' for item in value['captures']):continue
                updated=copy.deepcopy(value);captures=value['captures']
                successes=sum(c['status']=='saved' and c['success'] is True for c in captures)
                updated['phase']=('failed' if value.get('error') else
                    'completed' if successes>=value['requested_episodes'] else
                    'failed' if any(c['status']=='saved' and c['success'] is False for c in captures) else 'stopped')
                updated['closed']=time.time()
                try:self._persist(updated)
                except Exception as error:
                    value['phase']='completion_failed';value['error']=str(error);raise
                self.operations[operation_id]=updated

    def query(self,request):
        if set(request)!={'operation_id','task_id'}:
            raise ValueError('Supply operation_id and task_id for the capture result')
        operation_id=identifier(request['operation_id']);task_id=identifier(request['task_id'])
        with self.lock:
            value=self.operations.get(operation_id)
            if value is None:
                import json
                path=self.root/(operation_id+'.json')
                try:value=json.loads(path.read_text(encoding='utf-8'))
                except FileNotFoundError:raise ValueError('Unknown agent operation') from None
                if value.get('phase') not in ('completed','failed','stopped'):
                    raise ValueError('Agent operation was not durably closed before restart')
            if value.get('schema')!=SCHEMA or value.get('operation_id')!=operation_id or value.get('task_id')!=task_id:
                raise ValueError('Agent operation/task identity mismatch')
            return copy.deepcopy(value)
