"""Best-effort, job-scoped machine observations; no training or sensor drivers.

Missing readings are null with reasons. CPU percent is an interval measurement;
process CPU may exceed 100% when several cores are busy. NVIDIA fan is percent,
never RPM. Files are append-only per session and fsynced after each record.
"""
import csv
from datetime import datetime, timezone
import hashlib
from importlib.metadata import PackageNotFoundError, version
import io
import json
import math
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import threading
import time
import uuid


def unavailable(reason):
    return dict(value=None, reason=reason)


def reading(value, unit, provider):
    return dict(value=value, unit=unit, provider=provider)


def report_error(message):
    try:print('Machine telemetry unavailable: '+message,file=sys.stderr,flush=True)
    except Exception:pass


class NativeMetrics:
    """Cross-platform counters through the declared, optional psutil provider."""
    def __init__(self, pid):
        self.pid=pid; self.previous={}

    def delta(self, name, counters):
        old=self.previous.get(name); self.previous[name]=counters
        if old is None:return unavailable('Interval baseline; next sample supplies CPU usage')
        elapsed=counters[0]-old[0]
        if elapsed<=0:return unavailable('CPU counter interval is not positive')
        return reading(max(0.,100*(counters[1]-old[1])/elapsed),'percent','psutil interval counters')

    def sample(self):
        try:import psutil
        except ImportError:
            return {key:unavailable('Declared psutil dependency is not installed') for key in ('cpu','memory','swap','process_tree','temperature','fans')}
        # psutil applies each OS's counter accounting. Its first nonblocking
        # reading is only a baseline and must not appear as measured zero.
        cpu=psutil.cpu_percent(interval=None)
        system_cpu=reading(cpu,'percent','psutil.cpu_percent') if self.previous.get('system_cpu') else unavailable('Interval baseline; next sample supplies CPU usage')
        self.previous['system_cpu']=True
        result=dict(cpu=system_cpu,provider='psutil '+psutil.__version__)
        memory=psutil.virtual_memory()
        result['memory']=dict(total_bytes=memory.total,available_bytes=memory.available,used_bytes=memory.total-memory.available,provider='psutil.virtual_memory')
        swap=psutil.swap_memory()
        result['swap']=dict(total_bytes=swap.total,available_bytes=swap.free,used_bytes=swap.used,provider='psutil.swap_memory')
        processes=[];errors=[];now=time.monotonic()
        try:
            root=psutil.Process(self.pid)
            members=[root,*root.children(recursive=True)]
        except psutil.Error as error:
            members=[];errors.append(dict(pid=self.pid,reason=type(error).__name__+': '+str(error)))
        for process in members:
            try:
                with process.oneshot():
                    created=process.create_time();cpu=process.cpu_times()
                    processes.append(dict(pid=process.pid,parent_pid=process.ppid(),
                        cpu=self.delta(('pid',process.pid,created),(now,cpu.user+cpu.system)),
                        rss=reading(process.memory_info().rss,'bytes','psutil.Process.memory_info')))
            except psutil.Error as error:
                errors.append(dict(pid=process.pid,reason=type(error).__name__+': '+str(error)))
        cpu=[p['cpu']['value'] for p in processes];rss=[p['rss']['value'] for p in processes]
        result['process_tree']=dict(root_pid=self.pid,processes=processes,errors=errors,
            cpu=reading(sum(cpu),'percent','Sum of process intervals') if cpu and all(v is not None for v in cpu) and not errors else unavailable('Incomplete process tree or CPU interval baseline'),
            rss=reading(sum(rss),'bytes','Sum of resident sets; shared pages may repeat') if rss and not errors else unavailable('Incomplete process tree'))
        for key,function in (('temperature','sensors_temperatures'),('fans','sensors_fans')):
            provider=getattr(psutil,function,None)
            if provider is None:
                result[key]=unavailable('psutil has no '+function+' provider on '+sys.platform)
                continue
            try:
                sensors=[]
                for group,items in provider().items():
                    # Do not relabel ACPI zones or arbitrary board sensors as CPU.
                    if key=='temperature' and group.lower() not in ('coretemp','k10temp','zenpower','cpu_thermal'):continue
                    for item in items:
                        sensors.append(dict(sensor=group,label=item.label or group,value=item.current,unit='celsius' if key=='temperature' else 'rpm',provider='psutil.'+function))
                result[key]=dict(sensors=sensors) if sensors else unavailable('No readable identified '+('CPU temperature' if key=='temperature' else 'fan RPM')+' sensors')
            except Exception as error:
                result[key]=unavailable(type(error).__name__+': '+str(error))
        return result

class NvidiaMetrics:
    FIELDS=('index','name','driver_version','utilization.gpu','utilization.memory','memory.used','memory.total','memory.free','temperature.gpu','power.draw','fan.speed')
    def __init__(self):self.executable=shutil.which('nvidia-smi')
    def sample(self):
        if not self.executable:return unavailable('nvidia-smi is unavailable; no NVIDIA driver tool found')
        result=subprocess.run([self.executable,'--query-gpu='+','.join(self.FIELDS),'--format=csv,noheader,nounits'],capture_output=True,text=True,timeout=2,check=True,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
        gpus=[]
        for row in csv.reader(io.StringIO(result.stdout)):
            if len(row)!=len(self.FIELDS):raise ValueError('Unexpected nvidia-smi column count')
            row=[v.strip() for v in row]
            gpu=dict(index=row[0],name=row[1],driver_version=row[2],provider='nvidia-smi')
            for name,value,unit in zip(('utilization','memory_controller_utilization','memory_used','memory_total','memory_free','temperature','power','fan'),row[3:],('percent','percent','MiB','MiB','MiB','celsius','watts','percent')):
                try:
                    number=float(value)
                    if not math.isfinite(number):raise ValueError(value)
                    gpu[name]=reading(number,unit,'nvidia-smi')
                except ValueError:gpu[name]=unavailable('nvidia-smi reported '+value)
            gpus.append(gpu)
        return gpus if gpus else unavailable('nvidia-smi returned no GPUs')


class MachineTelemetry:
    """Lifecycle context for an existing worker; all sampler failures are isolated.

    A session stops at 64 MiB by default, retains its existing records, and never
    prunes another session. Config: machine_telemetry_interval_seconds (2..60),
    machine_telemetry_max_bytes (at least 4096), machine_telemetry_enabled.
    """
    def __init__(self, config, *, pid=None, native=None, gpu=None):
        self.config=config;self.output=Path(config['output']).resolve();self.pid=pid or os.getpid()
        self.session=uuid.uuid4().hex;self.path=self.output/'machine-telemetry'/f'{self.session}.jsonl'
        self.stop_event=threading.Event();self.thread=None;self.stream=None;self.started=time.monotonic();self.bytes=0;self.errors=[]
        self.native=native if native is not None else NativeMetrics(self.pid)
        self.gpu=gpu if gpu is not None else NvidiaMetrics()
        self.limit_reached=False
        self.interval=max(2.,min(60.,float(config.get('machine_telemetry_interval_seconds',5))))
        self.max_bytes=max(4096,int(config.get('machine_telemetry_max_bytes',64*1024*1024)))

    def common(self, event):
        return dict(schema='dorobot.machine-telemetry.v1',event=event,session_id=self.session,
            timestamp_utc=datetime.now(timezone.utc).isoformat(),epoch_seconds=time.time(),elapsed_seconds=time.monotonic()-self.started,
            job_id=self.config.get('id',self.output.name),job_kind=self.config.get('kind'),job_path=str(self.output),worker_pid=self.pid)

    def related(self, name, fields=None):
        path=self.output/name
        try:
            with path.open(encoding='utf-8') as stream:value=json.load(stream)
            if fields is not None:value={key:value.get(key) for key in fields}
            return dict(path=str(path),modified_epoch_seconds=path.stat().st_mtime,value=value)
        except FileNotFoundError:return unavailable(name+' has not been published')
        except Exception as error:return unavailable(name+': '+type(error).__name__+': '+str(error))

    def write(self, record):
        data=json.dumps(record,ensure_ascii=False,allow_nan=False)+'\n'
        size=len(data.encode('utf-8'))
        if self.bytes+size>self.max_bytes-1024:
            record=self.common('session_limit');record['reason']='Session byte limit reached; existing logs retained'
            data=json.dumps(record)+'\n';self.limit_reached=True;self.stop_event.set()
        self.stream.write(data);self.stream.flush();os.fsync(self.stream.fileno());self.bytes+=len(data.encode('utf-8'))

    def sample_once(self):
        record=self.common('sample')
        for name,provider in (('system',self.native),('gpus',self.gpu)):
            try:record[name]=provider.sample()
            except Exception as error:record[name]=unavailable(type(error).__name__+': '+str(error))
        record['progress']=self.related('progress.json');record['checkpoint']=self.related('checkpoint.json')
        record['policy_contract']=self.related('policy/g1-contract.json',fields=('training_step','completed_steps','source_training_step','cancelled'))
        self.write(record)
        return record

    def loop(self):
        try:
            self.path.parent.mkdir(parents=True,exist_ok=True)
            with self.path.open('x',encoding='utf-8') as stream:
                self.stream=stream
                metadata=self.common('session_start')
                try:psutil_version=version('psutil')
                except PackageNotFoundError:psutil_version=None
                try:source_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
                except OSError:source_sha256=None
                metadata.update(environment=dict(platform=platform.platform(),python=sys.version,executable=sys.executable,cpu_count=os.cpu_count()),
                    runtime_versions=dict(python=platform.python_version(),psutil=psutil_version),
                    source=dict(module=Path(__file__).name,sha256=source_sha256),
                    configuration_context={key:self.config[key] for key in ('task_id','steps','batch_size','microbatch_size','seed','learning_rate','resume_mode','checkpoint_count','release_id') if key in self.config},
                    capabilities=dict(system_provider='psutil (optional at runtime; declared dependency)',gpu_provider=getattr(self.gpu,'executable',None),gpu_query_timeout_seconds=2,
                        sensor_policy='Only identified sensors; missing values carry null and reason',fan_units='GPU percent; hwmon RPM'),
                    interval_seconds=self.interval,max_bytes=self.max_bytes,source_checkpoint=self.config.get('checkpoint'),requested_device=self.config.get('device'))
                self.write(metadata)
                while not self.stop_event.is_set():
                    self.sample_once()
                    self.stop_event.wait(self.interval)
                if not self.limit_reached:
                    final=self.common('session_end');final.update(progress=self.related('progress.json'),checkpoint=self.related('checkpoint.json'))
                    self.write(final)
        except Exception as error:
            self.errors.append(type(error).__name__+': '+str(error))
            report_error(self.errors[-1])
        finally:self.stream=None

    def __enter__(self):
        if self.config.get('machine_telemetry_enabled',True):
            try:
                self.thread=threading.Thread(target=self.loop,name='job-machine-telemetry',daemon=True);self.thread.start()
            except Exception as error:
                self.thread=None;self.errors.append(str(error))
                report_error(str(error))
        return self

    def __exit__(self, *exception):
        self.stop_event.set()
        if self.thread is not None:self.thread.join(timeout=3)
        return False


def machine_telemetry(config, **options):
    """Construction errors also must never turn an otherwise valid job into failure."""
    try:return MachineTelemetry(config,**options)
    except Exception as error:
        from contextlib import nullcontext
        report_error('Configuration: '+str(error))
        return nullcontext()
