"""One bounded background worker at a time; logs and artifacts stay with the job."""
import json
import os
import subprocess
import sys
import time
import uuid
from pathlib import Path
from dataset import Store, atomic_json, identifier
from processes import terminate_owned


def read_job_history(root, *, strict=False,scan=None,role=None):
    """Read persisted history only; never poll a worker or modify its files.

    The owner-facing list retains its optional-report race tolerance. Background
    inventories use strict=True so malformed reports remain visible as errors.
    """
    def read_one(path):
        value=json.loads(path.read_text(encoding='utf-8'))
        if scan is not None:
            if value['id']!=path.parent.name:raise ValueError('Job identity differs from its directory')
            kind=value.get('kind','')
            if role=='rl' and not kind.startswith('locomotion_') or role=='manipulation' and kind.startswith('locomotion_'):return []
        for name in ('progress','evaluation','validation','export','execution','checkpoint','training-summary','model-evaluation','dataset-release'):
            report=path.with_name(name+'.json')
            try:
                value[name.replace('-','_')]=json.loads(report.read_text(encoding='utf-8'))
            except FileNotFoundError:pass # An atomic replacement/removal may race a reader.
            except json.JSONDecodeError:
                if strict:raise
        return [value]
    if scan is not None:
        def collection(directory):
            rows=[]
            for folder in reversed(scan.children(directory,folders=True)):
                path=folder/'job.json'
                rows+=scan.rows('jobs',path,lambda:read_one(path),identifier=folder.name,optional=True,fallback={'id':folder.name})
            return rows
        return scan.collection('jobs',Path(root),collection,optional=True)
    return [row for path in sorted(Path(root).glob('*/job.json'),reverse=True) for row in read_one(path)]


class Jobs:
    def __init__(self, root,*,recover=True):
        self.root=Path(root);self.process=None; self.current=None; self.log=None;self.parent_write=None
        from metadata_inventory import CatalogueReads
        self.startup_reads=CatalogueReads()
        def reconcile(directory):
            directory.mkdir(parents=True,exist_ok=True)
            if not recover:return []
            for folder in self.startup_reads.children(directory,folders=True):
                path=folder/'job.json'
                def recover_job():
                    value=json.loads(path.read_text(encoding='utf-8'))
                    if value['id']!=folder.name:raise ValueError('Job identity differs from its directory')
                    if value['status']=='running':
                        value.update(status='interrupted',error='Runtime restarted; inspect log before resuming')
                        atomic_json(path,value)
                    return []
                self.startup_reads.rows('jobs',path,recover_job,identifier=folder.name,optional=True)
            return []
        self.startup_reads.collection('jobs',self.root,reconcile)

    def poll(self):
        if self.process and self.process.poll() is not None:
            cancelled=(self.root/self.current['id']/'cancel').exists()
            self.current.update(status=('cancelled' if cancelled else 'completed') if self.process.returncode==0 else 'failed',exit_code=self.process.returncode,finished=time.time())
            if self.current['status']=='failed':
                directory=self.root/self.current['id']
                try:self.current['error']=json.loads((directory/'error.json').read_text(encoding='utf-8'))['message']
                except (OSError,ValueError,KeyError,TypeError):
                    try:
                        with (directory/'worker.log').open('rb') as log:
                            log.seek(max(0,log.seek(0,2)-8192));lines=log.read().decode('utf-8',errors='replace').splitlines()
                        self.current['error']=next((line.strip() for line in reversed(lines) if line.strip()),f'Worker exited with code {self.process.returncode}')
                    except OSError:self.current['error']=f'Worker exited with code {self.process.returncode}; inspect worker.log'
            atomic_json(self.root/self.current['id']/'job.json',self.current)
            self.log.close(); self.process=None; self.log=None
            if self.parent_write is not None:os.close(self.parent_write);self.parent_write=None

    def list(self):
        self.poll()
        return read_job_history(self.root)

    def busy(self):
        """Owner-thread liveness check, without scanning historical jobs."""
        self.poll()
        return self.process is not None

    def start(self, kind, config, data_root):
        self.poll()
        if getattr(self,'startup_reads',None) and self.startup_reads.issues:
            raise ValueError('Job history could not be reconciled: '+self.startup_reads.issues[0]['message'])
        if self.process: raise ValueError('A worker is already running; finish or cancel it first')
        if kind not in ('rl_train','rl_test','locomotion_train','locomotion_test','locomotion_import','vla_train','vla_test','export','validate','task_package','dataset_release'): raise ValueError('Unknown job kind')
        if not isinstance(config,dict):raise ValueError('Job configuration must be a JSON object')
        config=dict(config)
        if kind.startswith('locomotion_') and config.get('backend')=='zealot-nexus':
            from native_profiles import profile,PPO_RUNNERS
            if profile(config.get('profile')) in PPO_RUNNERS:
                from zealot_walk23_jobs import freeze_configuration
                config=freeze_configuration(config,kind)
        if kind in ('validate','export','vla_train','vla_test') and config.get('release_id'):
            from data_releases import resolve_training_snapshot
            frozen=resolve_training_snapshot(data_root,config['release_id'])
            if config.get('dataset_release_sha256') and config['dataset_release_sha256']!=frozen['dataset_release_sha256']:
                raise ValueError('Dataset version changed after this experiment was queued')
            if config.get('task_id') and config['task_id']!=frozen['task_snapshot']['id']:raise ValueError('Dataset version belongs to another task')
            config.update(frozen);config['task_id']=frozen['task_snapshot']['id']
        elif kind in ('validate','export','vla_train','vla_test'):
            store=Store(data_root); task=store.task(config.get('task_id',''))
            config['task_snapshot']=task
            config['episode_ids']=[episode['id'] for episode in store.episodes(task['id']) if episode['status']=='saved']
        jid=time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:6]
        directory=self.root/jid; directory.mkdir()
        config=dict(config); config.update(kind=kind,data_root=str(Path(data_root).resolve()),output=str(directory.resolve()))
        atomic_json(directory/'config.json',config)
        self.current=dict(id=jid,kind=kind,status='running',created=time.time(),config=config)
        atomic_json(directory/'job.json',self.current)
        self.log=(directory/'worker.log').open('wb')
        parent_read,self.parent_write=os.pipe()
        try:
            command=[sys.executable,'-u',str(Path(__file__).with_name('worker.py')),'--config',str(directory/'config.json')]
            options={}
            if os.name=='nt':
                import msvcrt
                handle=msvcrt.get_osfhandle(parent_read);os.set_handle_inheritable(handle,True)
                startup=subprocess.STARTUPINFO();startup.lpAttributeList={'handle_list':[handle]}
                options.update(startupinfo=startup,close_fds=True);command+=['--parent-handle',str(handle)]
            else:
                options['pass_fds']=(parent_read,);command+=['--parent-fd',str(parent_read)]
            self.process=subprocess.Popen(command,
                stdout=self.log,stderr=subprocess.STDOUT,stdin=subprocess.DEVNULL,
                creationflags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0,start_new_session=os.name!='nt',**options)
        except Exception as error:
            self.log.close(); self.log=None
            os.close(self.parent_write);self.parent_write=None
            self.current.update(status='failed',error=str(error)); atomic_json(directory/'job.json',self.current); raise
        finally:os.close(parent_read)
        return self.current.copy()

    def cancel(self):
        self.poll()
        if not self.process: raise ValueError('No active worker')
        # Worker checks this between optimizer/evaluation steps and persists its last checkpoint.
        (self.root/self.current['id']/'cancel').touch()
        return dict(message='Cancellation requested; worker will stop at the next safe step')

    def close(self):
        if self.process:
            (self.root/self.current['id']/'cancel').touch()
            try: self.process.wait(timeout=10)
            except subprocess.TimeoutExpired: terminate_owned(self.process)
            self.poll()
