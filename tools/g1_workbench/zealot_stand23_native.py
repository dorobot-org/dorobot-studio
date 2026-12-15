"""Native static-task transport and ten-second measured standing evaluation."""
import json
import math
from pathlib import Path
import subprocess
import time
import numpy as np
from native_simulation import NativeSimulation
from zealot_walk23_native import BINDINGS,validate_state as validate_body_state
from zealot_straight23_native import NativeStraight23
from zealot_walk23_quality import records
from zealot_walk23_scene import render_frame
from locomotion import measured_quality
import zealot_stand23_contract as contract
import zealot_stand23_stack as stack


def validate_state(frame,previous,op,command):
    validate_body_state(frame,previous,op,command)
    if list(command)!=list(contract.COMMAND):raise ValueError('Stand23 requires command zero')
    actor=np.asarray(frame['observation']);critic=np.asarray(frame['critic_observation'])
    if (np.any(actor[12:16]!=0.) or not np.array_equal(actor[43:45],[0.,1.])
        or np.any(actor[65:77]!=0.) or not np.array_equal(actor[77:79],[1.,1.])
        or not np.array_equal(actor[43:45],critic[43:45]) or not np.array_equal(actor[53:79],critic[53:79])):
        raise ValueError('Stand23 requires static phase, zero reference rates and double support')


class NativeStand23(NativeSimulation):
    # The same bounded JSON IPC framing; the expected handshake is task-specific.
    _exchange=NativeStraight23._exchange

    def __init__(self,checkpoint,*,command=contract.COMMAND,seed=42,startup_timeout=60):
        if list(command)!=list(contract.COMMAND):raise ValueError('Stand23 requires the fixed zero command')
        checkpoint=Path(checkpoint).resolve(strict=True);contract.load_metadata(checkpoint)
        if not stack.current():raise RuntimeError('Prepare the independent stand23 native build')
        self.command=list(command);self._previous=None
        self.profile=dict(stack.specification(),seed=seed)
        self._hello=dict(protocol=contract.WORKER_PROTOCOL,observation_dim=79,critic_observation_dim=90,
            action_dim=12,body_count=24,physical_joints=23,dt=.02,checkpoint_tag=stack.identities()['task_identity'])
        super().__init__(_command=[str(stack.executable('worker')),str(checkpoint)],
            _environment=stack.runtime_environment(seed),_cwd=stack.ROOT)
        try:self.initial_state=self.request('state',timeout=startup_timeout)
        except BaseException:self._abort();raise

    def request(self,op,args=None,*,timeout=60):
        state=super().request(op,args,timeout=timeout)
        if op!='close':
            try:validate_state(state,self._previous,op,self.command)
            except (ValueError,TypeError,KeyError) as error:self._abort();raise RuntimeError(str(error)) from error
            self._previous=state
        return state


def evaluate(checkpoint,seed,output,cancel_file=None,timeout=90):
    checkpoint=Path(checkpoint).resolve(strict=True);meta=contract.load_metadata(checkpoint)
    if not stack.current():raise RuntimeError('Prepare the independent stand23 native build')
    if type(seed) is not int or not 0<=seed<2**32:raise ValueError('Stand23 requires a uint32 scenario seed')
    if not math.isfinite(timeout) or timeout<=0:raise ValueError('Stand23 evaluation requires a positive timeout')
    output=Path(output);output.mkdir(parents=True,exist_ok=True);raw=output/f'native-{seed}.jsonl'
    env=stack.runtime_environment(seed);env['DOROBOT_23_EFFORT_TRACE']='1'
    deadline=time.monotonic()+timeout
    with raw.open('xb') as out:
        process=subprocess.Popen([str(stack.executable('eval')),str(checkpoint),str(seed)],cwd=stack.ROOT,
            env=env,stdin=subprocess.DEVNULL,stdout=out,stderr=subprocess.STDOUT)
        try:
            while process.poll() is None:
                if cancel_file is not None and Path(cancel_file).exists():raise InterruptedError('Stand23 evaluation cancelled')
                if time.monotonic()>=deadline:raise TimeoutError('Stand23 evaluation exceeded its time budget')
                time.sleep(.05)
            if process.returncode:raise RuntimeError(f'Stand23 evaluator exited {process.returncode}. See {raw}')
        finally:
            if process.poll() is None:process.kill()
            process.wait(timeout=5)
    report,frames=score_trace(raw,seed,meta)
    report.update(native_process_pid=process.pid,native_exit_code=process.returncode)
    return report,frames


def score_trace(raw,seed,meta):
    """Use the existing standing tracking thresholds and audit actual static efforts."""
    raw=Path(raw);rows=records(raw);trace=rows['TRACE'];n=len(trace)-1
    if (not 1<=n<=500 or len(rows['SPHERE'])!=1 or len(rows['EFFORT'])!=4*n or len(rows['CONTACT'])!=n
        or [r['sequence'] for r in trace]!=list(range(n+1))
        or not all(r['source']=='closed-loop-actor' and r['reset_count']==0 and r['seed']==seed for r in trace)):
        raise ValueError('Invalid stand23 measured record counts, source, seed or resets')
    previous=None;frames=[];samples=[]
    def yaw(q):
        x,y,z,w=q;return math.atan2(2*(w*z+x*y),1-2*(y*y+z*z))
    for row in trace:
        action=row['action'] or [0.]*12
        state=dict(row,epoch=1,command=list(contract.COMMAND),policy_action=action,
            applied_residual=np.clip(action,-3,3).tolist(),joint_names=BINDINGS['joint_names'],terminal_pose_retained=True)
        if previous and previous['terminal']:raise ValueError('Stand23 trace steps after termination')
        validate_state(state,previous,'step' if previous else 'state',list(contract.COMMAND))
        frames.append(render_frame(state,meta['reference']));previous=state
        if row['sequence']:
            x,y,z,w=row['base_rotation_xyzw']
            velocity=np.asarray(row['body_velocity'],dtype=float)
            if velocity.shape!=(6,) or not np.isfinite(velocity).all():raise ValueError('Invalid stand23 measured velocity')
            samples.append(dict(body_velocity=velocity,pelvis_position=row['base_position'],pelvis_height=row['base_position'][2],
                pelvis_yaw=yaw(row['base_rotation_xyzw']),tilt_degrees=math.degrees(math.acos(float(np.clip(1-2*(x*x+y*y),-1,1))))))
    reference=json.loads((stack.parent.DATA/'walk23-reference.json').read_bytes())
    cfg=json.loads((stack.parent.DATA/'torque-contract.json').read_bytes())
    if cfg['joint_names']!=reference['joint_names'] or cfg['joint_names']!=BINDINGS['joint_names']:raise ValueError('Stand23 torque joint binding changed')
    effort=rows['EFFORT']
    if any((r['step'],r['substep'])!=divmod(i,4) for i,r in enumerate(effort)):raise ValueError('Stand23 motor trace is discontinuous')
    applied=np.asarray([r['applied_generalized_effort_gpu'] for r in effort]);data=np.asarray([r['q_qd_target_q_target_qd_ff_raw_capped'] for r in effort])
    if applied.shape!=(4*n,29) or data.shape!=(4*n,23,7) or not np.isfinite(applied).all() or not np.isfinite(data).all() or applied[:,:6].any():
        raise ValueError('Invalid stand23 physical effort trace')
    policy=[side+'_'+joint+'_joint' for side in ('left','right') for joint in ('hip_pitch','hip_roll','hip_yaw','knee','ankle_pitch','ankle_roll')]
    leg_idx=[cfg['joint_names'].index(name) for name in policy]
    target=np.broadcast_to(reference['q'][0],(4*n,23)).copy()
    actions=np.clip([r['action'] for r in trace[1:]],-3,3)
    target[:,leg_idx]+=.3*np.repeat(actions,4,axis=0)
    limits=np.asarray(cfg['position_limits']);target=np.clip(target,limits[:,0],limits[:,1])
    target_error=float(np.max(np.abs(target-data[:,:,2])))
    if target_error>=2e-6 or np.any(data[:,:,3]!=0.) or np.max(np.abs(data[:,:,4]-cfg['tau_static']))>=2e-5:
        raise ValueError('Stand23 target, zero velocity or static feedforward differs')
    raw_torque=np.asarray(cfg['tau_static'])+np.asarray(cfg['kp'])*(target-data[:,:,0])-np.asarray(cfg['kd'])*data[:,:,1]
    torque_error=float(np.max(np.abs(raw_torque-data[:,:,5])));effort_limit=np.asarray(cfg['effort'])
    if torque_error>=.001 or not np.array_equal(np.clip(data[:,:,5],-effort_limit,effort_limit),data[:,:,6]) or not np.array_equal(data[:,:,6],applied[:,6:]):
        raise ValueError('Stand23 static motor law or measured capped effort differs')
    witnesses=[float(np.max(np.abs(np.asarray(r['reconstructed_from_dynamics'])-r['applied_generalized_effort_gpu']))) for r in effort if r['reconstructed_from_dynamics'] is not None]
    if not witnesses or max(witnesses)>=.002:raise ValueError('Stand23 lacks matching inverse-dynamics witnesses')
    last=trace[-1];duration=last['sim_time'];thresholds=dict(stack.specification()['evaluation']);thresholds.pop('seconds');thresholds.pop('automatic_reset')
    quality=measured_quality(samples,list(contract.COMMAND),not last['terminal'],duration,trace[0]['base_position'],yaw(trace[0]['base_rotation_xyzw']),thresholds)
    report=dict(seed=seed,strict_pass=bool(n==500 and not last['terminal'] and quality['motion_tracking_pass']),quality=quality,
        control_ticks=n,actual_seconds=duration,terminal=last['terminal'],fell=last['fell'],zero_resets=True,
        physical_hinges=23,pose_bodies=24,nominal_held_joints=11,leg_effort_samples=48*n,
        effort_command_target_max_error_rad=target_error,effort_law_max_error_nm=torque_error,
        applied_torque_max_fraction=float(np.max(np.abs(applied[:,6:])/effort_limit)),max_abs_root_applied=0,
        dynamics_witnesses=len(witnesses),inverse_dynamics_max_error_nm=max(witnesses),
        actor_width=79,critic_width=90,checkpoint_sha256=meta['checkpoint_sha256'],
        native_trace=str(raw),native_trace_sha256=stack.sha(raw),gait_certified=False)
    return report,frames
