"""Real native session and deterministic evaluation of the frozen-clock straight-walk policy."""
import json
import math
from pathlib import Path
import subprocess
import time
import numpy as np

from native_simulation import NativeSimulation, PROTOCOL
from zealot_walk23_native import BINDINGS,PREFIX,validate_state as validate_walk_state
from zealot_walk23_quality import records,score as score_walk
import zealot_straight23_contract as contract
import zealot_straight23_stack as stack


def _yaw(q):
    x,y,z,w=q
    return math.atan2(2*(w*z+x*y),1-2*(y*y+z*z))


def validate_state(frame,previous,op,command):
    a=np.asarray(frame.get('observation'),dtype=float)
    c=np.asarray(frame.get('critic_observation'),dtype=float)
    if a.shape!=(82,) or c.shape!=(92,) or not np.isfinite(a).all() or not np.isfinite(c).all() or not np.array_equal(a[79:81],c[90:]):
        raise ValueError('Straight23 requires complete finite 82/92 observations with matching path channels')
    # The inherited validator checks every physical field and its original observation prefix.
    # The full arrays above are retained for the actor and for publication.
    validate_walk_state(dict(frame,observation=a[:79],critic_observation=c[:90]),previous,op,command)
    valid=frame.get('path_rate_estimate_valid')
    if not frame['sequence']:
        if valid is not False or np.any(a[79:]!=0.):raise ValueError('Invalid straight23 reset history')
    elif valid is not True:
        raise ValueError('Straight23 lacks a completed physical interval')
    if previous is not None and op!='reset':
        pa=np.asarray(previous['observation'])
        if op=='state':
            if (frame['base_position']!=previous['base_position'] or frame['base_rotation_xyzw']!=previous['base_rotation_xyzw']
                    or not np.array_equal(a[79:],pa[79:])):
                raise ValueError('Straight23 pose or history changed without a physical step')
        else:
            heading0=_yaw(previous['base_rotation_xyzw'])-pa[79]
            heading=_yaw(frame['base_rotation_xyzw'])-heading0
            delta=np.subtract(frame['base_position'][:2],previous['base_position'][:2])
            dy=-math.sin(heading0)*delta[0]+math.cos(heading0)*delta[1]
            dt=frame['sim_time']-previous['sim_time']
            if (abs(a[79]-math.atan2(math.sin(heading),math.cos(heading)))>2e-6 or abs((a[80]-pa[80])-dy)>2e-6
                    or dt<=0 or abs(a[81]-dy/dt)>4e-5):
                raise ValueError('Straight23 path or rate differs from native motion and physical clock')


class NativeStraight23(NativeSimulation):
    def __init__(self,checkpoint,*,command=contract.COMMAND,seed=42,startup_timeout=60):
        if list(command)!=list(contract.COMMAND):raise ValueError('Straight23 requires the fixed 0.3 m/s command')
        checkpoint=Path(checkpoint).resolve(strict=True)
        contract.load_metadata(checkpoint)
        if not stack.current():raise RuntimeError('Prepare the matching straight23 native build')
        self._previous=None
        self.command=list(command)
        self.profile=dict(stack.specification(),seed=seed)
        self._hello=dict(protocol=contract.WORKER_PROTOCOL,observation_dim=82,critic_observation_dim=92,
                         action_dim=12,body_count=24,physical_joints=23,dt=.02,checkpoint_tag=stack.identities()['task_identity'])
        super().__init__(_command=[str(stack.executable('worker')),str(checkpoint)],_environment=stack.runtime_environment(seed),_cwd=stack.ROOT)
        try:self.initial_state=self.request('state',timeout=startup_timeout)
        except BaseException:
            self._abort()
            raise

    def request(self,op,args=None,*,timeout=60):
        state=super().request(op,args,timeout=timeout)
        if op!='close':
            try:validate_state(state,self._previous,op,self.command)
            except (ValueError,TypeError,KeyError) as e:
                self._abort()
                raise RuntimeError(str(e)) from e
            self._previous=state
        return state

    def _exchange(self,process,requests,responses):
        ready=False
        try:
            while True:
                payload=requests.get()
                if payload is None:return
                message=json.loads(payload)
                if message['op']=='close':message['op']='shutdown'
                process.stdin.write((json.dumps(message,allow_nan=False)+'\n').encode())
                process.stdin.flush()
                while True:
                    line=process.stdout.readline(1024*1024+1)
                    if not line or len(line)>1024*1024 or not line.endswith(b'\n'):raise RuntimeError('Invalid straight23 pipe frame')
                    if not line.startswith(PREFIX):continue
                    value=json.loads(line[len(PREFIX):])
                    if value.get('kind')=='ready':
                        if ready or value.get('pid')!=process.pid or any(value.get(k)!=v for k,v in self._hello.items()):
                            raise RuntimeError('Straight23 worker handshake differs')
                        ready=True
                        continue
                    if not ready or value.get('kind') not in ('state','error','closed'):raise RuntimeError('Unexpected straight23 response')
                    break
                result=dict(protocol=PROTOCOL,id=value.get('id'),ok=value['kind']!='error')
                if result['ok']:result['result']=value
                else:
                    text=value.get('error','Native straight23 worker failed')
                    result['error']=dict(kind='validation' if text=='terminal session requires explicit reset' else 'backend',message=text)
                responses.put((result,None))
        except BaseException as error:responses.put(error)


def evaluate(checkpoint,seed,output,cancel_file=None,timeout=90):
    checkpoint=Path(checkpoint).resolve(strict=True)
    meta=contract.load_metadata(checkpoint)
    if not stack.current():raise RuntimeError('Prepare the matching straight23 native build')
    if not math.isfinite(timeout) or timeout<=0:raise ValueError('Straight23 evaluation needs a positive time budget')
    output=Path(output)
    output.mkdir(parents=True,exist_ok=True)
    raw=output/f'native-{seed}.jsonl'
    env=stack.runtime_environment(seed)
    env['DOROBOT_23_EFFORT_TRACE']='1'
    deadline=time.monotonic()+timeout
    with raw.open('xb') as out:
        proc=subprocess.Popen([str(stack.executable('eval')),str(checkpoint),str(seed)],cwd=stack.ROOT,env=env,
                              stdin=subprocess.DEVNULL,stdout=out,stderr=subprocess.STDOUT)
        try:
            while proc.poll() is None:
                if cancel_file is not None and Path(cancel_file).exists():raise InterruptedError('Straight23 evaluation cancelled')
                if time.monotonic()>=deadline:raise TimeoutError('Straight23 evaluation exceeded its time budget')
                time.sleep(.05)
            if proc.returncode:raise RuntimeError(f'Straight23 evaluator exited {proc.returncode}. See {raw}')
        finally:
            if proc.poll() is None:proc.kill()
            proc.wait(timeout=5)
    report,frames=score_trace(raw,seed,meta)
    report.update(native_process_pid=proc.pid,native_exit_code=proc.returncode)
    return report,frames


def score_trace(raw,seed,meta):
    """Check a recorded native trajectory with the same scoring path as a live evaluation."""
    from zealot_walk23_scene import render_frame
    raw=Path(raw)
    rows=records(raw)
    report=score_walk(rows,seed)
    previous=None
    frames=[]
    heading=[]
    lateral=[]
    times=[]
    rates=[]
    for row in rows['TRACE']:
        a=row['action'] or [0.]*12
        state=dict(row,epoch=1,command=list(contract.COMMAND),policy_action=a,applied_residual=np.clip(a,-3,3).tolist(),
                   joint_names=BINDINGS['joint_names'],terminal_pose_retained=True)
        validate_state(state,previous,'step' if previous else 'state',list(contract.COMMAND))
        if previous is None:
            start=np.asarray(row['base_position'][:2])
            yaw0=_yaw(row['base_rotation_xyzw'])
        d=_yaw(row['base_rotation_xyzw'])-yaw0
        heading.append(math.atan2(math.sin(d),math.cos(d)))
        xy=np.asarray(row['base_position'][:2])-start
        lateral.append(float(-math.sin(yaw0)*xy[0]+math.cos(yaw0)*xy[1]))
        times.append(row['sim_time'])
        rates.append(row['observation'][81])
        if max(abs(heading[-1]-row['observation'][79]),abs(lateral[-1]-row['observation'][80]))>2e-6:
            raise ValueError('Straight23 absolute path differs from measured reset-relative motion')
        frames.append(render_frame(state,meta['reference']))
        previous=state
    h=max(map(abs,heading))
    y=max(map(abs,lateral))
    limits=stack.specification()['promotion']
    legacy=report['strict_pass']
    reconstructed=np.r_[0.,np.diff(lateral)/np.diff(times)]
    peaks=np.array([h,y])/np.array([limits['max_abs_heading_rad'],limits['max_abs_cross_track_m']])
    report.update(legacy_strict_pass=legacy,strict_pass=bool(legacy and h<=limits['max_abs_heading_rad'] and y<=limits['max_abs_cross_track_m']),
                  max_abs_heading_rad=h,max_abs_cross_track_m=y,final_signed_heading_rad=heading[-1],final_signed_cross_track_m=lateral[-1],
                  normalized_path_peak=float(peaks.max()),rate_max_reconstruction_error_mps=float(np.max(np.abs(reconstructed-rates))),
                  reset_rate_valid=False,actor_width=82,critic_width=92,
                  checkpoint_sha256=meta['checkpoint_sha256'],source_lock=meta['reference']['source_lock'],
                  native_trace=str(raw),native_trace_sha256=stack.sha(raw))
    return report,frames

