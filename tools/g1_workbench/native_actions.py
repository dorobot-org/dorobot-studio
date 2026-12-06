"""Small typed operation catalogue shared by native UI and external orchestration."""
import math
import time
import numpy as np


def vector(value,name,limit):
    if not isinstance(value,(list,tuple)) or len(value)!=3 or any(isinstance(v,bool) or not isinstance(v,(int,float)) or not math.isfinite(v) for v in value):
        raise ValueError(f'{name} must be three finite numbers')
    result=np.asarray(value,dtype=float)
    if np.linalg.norm(result)>limit:raise ValueError(f'{name} exceeds the per-command limit {limit}')
    return result


def catalogue(runtime):
    if getattr(runtime,'workspace','manipulation')!='manipulation':return []
    busy=bool(runtime.store.active or runtime.agent or runtime.replay or runtime.policy or runtime.observer)
    modules=getattr(runtime,'modules',None)
    native=bool(getattr(runtime,'native_motion',None))
    busy=busy or bool(modules and modules.active)
    busy=busy or native
    busy=busy or bool(runtime.lease and runtime.lease['until']>time.monotonic())
    loading=bool(modules and modules.future and modules.operation['kind']=='load')
    busy=busy or loading
    return [
        dict(id='home',title='复位',description='结束任务，返回固定骨盆场景的 Home。录制时先结束或丢弃片段。',available=not bool(runtime.store.active or loading),reason='先结束当前录制' if runtime.store.active else '等待当前模块加载完成' if loading else '',input_schema={'type':'object','properties':{},'additionalProperties':False}),
        dict(id='pause',title='暂停',description='暂停当前仿真或任务，保留已加载模型。',available=not bool(runtime.store.active),reason='先结束当前录制' if runtime.store.active else '',input_schema={'type':'object','properties':{},'additionalProperties':False}),
        dict(id='resume',title='继续基础动作',description='继续执行暂停的基础末端动作，保持原目标不变。',available=native and not getattr(runtime,'running',False),reason='' if native and not getattr(runtime,'running',False) else '没有暂停的基础动作',input_schema={'type':'object','properties':{},'additionalProperties':False}),
        dict(id='move_end_effector',title='移动／旋转末端',description='世界坐标系位姿增量；位置单位米，固定轴 XYZ 旋转单位弧度。单次平移≤0.10m、旋转≤0.35rad。',available=not busy,reason='当前基础动作正在执行或已暂停；先完成动作或复位' if native else '先卸载任务／策略并结束采集或回放' if busy else '',input_schema={'type':'object','required':['side','translation','rotation'],'properties':{'side':{'enum':['left','right']},'translation':{'type':'array','minItems':3,'maxItems':3,'items':{'type':'number'}},'rotation':{'type':'array','minItems':3,'maxItems':3,'items':{'type':'number'}}},'additionalProperties':False}),
    ]


def _goal(simulation,arguments):
    from spatial import rotation_from_wxyz, rotation_from_rpy
    if set(arguments)-{'side','translation','rotation'}:raise ValueError('Unknown end-effector argument')
    side=arguments.get('side')
    if side not in ('left','right'):raise ValueError('Choose left or right arm')
    translation=vector(arguments.get('translation',[0.,0.,0.]),'translation',.1)
    angles=vector(arguments.get('rotation',[0.,0.,0.]),'rotation',.35)
    current=simulation.pose(side)
    q=current['quaternion_xyzw']
    rotation=rotation_from_wxyz([q[3],*q[:3]])
    return side,np.asarray(current['position'])+translation,rotation_from_rpy(angles)@rotation


class NativeMotion:
    """Measured TCP pose servo over engine-neutral kinematics and bounded targets."""
    def __init__(self,simulation,arguments,*,timeout_seconds=5.):
        from simulation import ARM_PARTS
        if isinstance(timeout_seconds,bool) or not math.isfinite(timeout_seconds) or not .1<=timeout_seconds<=30:
            raise ValueError('Native motion timeout must be within 0.1..30 simulation seconds')
        self.sim=simulation
        if not self._finite():raise ValueError('Cannot plan from nonfinite measured state')
        self.side,self.target_position,self.target_rotation=_goal(simulation,arguments)
        model=getattr(simulation,'robot_model',None)
        self.names=list(model.arm(self.side)[0]) if model is not None else [f'{self.side}_{part}_joint' for part in ARM_PARTS]
        self.aids=np.array([simulation.names.index(n) for n in self.names])
        self.ctrl_ranges=simulation.ranges[self.aids].copy()
        self.planned=simulation.physics.positions[self.aids].copy()
        self.integral=np.zeros(len(self.names));self.feedforward=np.zeros(len(self.names))
        self.started=float(simulation.time);self.previous_time=self.started
        self.elapsed=0.;self.timeout=float(timeout_seconds);self.stable=0
        self.phase='running';self.message='Target accepted; waiting for measured TCP convergence'
        self.targets=dict(zip(self.names,simulation.goal[self.aids].tolist()))
        self._plan(200)
        self.planned_position_residual,self.planned_rotation_residual=self._planned_error()
        if self.planned_position_residual>.003 or self.planned_rotation_residual>.03:
            raise ValueError(f'Pose cannot be reached within limits (position {self.planned_position_residual:.4f} m; rotation {self.planned_rotation_residual:.4f} rad)')
        self._command(0.)

    def _finite(self):
        return bool(np.isfinite(self.sim.physics.positions).all() and np.isfinite(self.sim.physics.velocities).all())

    def _error(self):
        from spatial import rotation_from_wxyz,rotation_vector
        current=self.sim.pose(self.side);q=current['quaternion_xyzw']
        rotation=rotation_from_wxyz([q[3],*q[:3]])
        return self.target_position-np.asarray(current['position']),rotation_vector(self.target_rotation@rotation.T)

    def _planned_error(self):
        from spatial import rotation_vector
        pose=self.sim.physics.tcp_forward(self.side,dict(zip(self.names,self.planned.tolist())))
        return float(np.linalg.norm(self.target_position-pose[:3,3])),float(np.linalg.norm(rotation_vector(self.target_rotation@pose[:3,:3].T)))

    def _plan(self,iterations):
        solved=self.sim.physics.solve_ik(self.side,self.target_position,self.target_rotation,
            initial=dict(zip(self.names,self.planned.tolist())),iterations=iterations)
        self.planned=np.asarray([solved[n] for n in self.names])
        gravity=self.sim.physics.gravity_torques(self.side,solved)
        self.feedforward=np.clip(np.asarray([gravity[n] for n in self.names])/self.sim.physics.kp[self.aids],-.2,.2)

    def _command(self,dt):
        error=self.planned-self.sim.physics.positions[self.aids]
        slow=np.abs(self.sim.physics.velocities[self.aids])<.25
        candidate=np.clip(self.integral+.4*dt*np.where(slow,error,0.),-.1,.1)
        raw=self.planned+self.feedforward+candidate
        targets=np.clip(raw,self.ctrl_ranges[:,0],self.ctrl_ranges[:,1])
        self.integral=np.where(np.abs(raw-targets)<1e-10,candidate,self.integral)
        self.targets=dict(zip(self.names,targets.tolist()))
        self.sim.command(self.targets)

    def state(self):
        valid=self._finite()
        ep,er=self._error() if valid else (None,None)
        return dict(phase=self.phase,side=self.side,
            position_error_m=float(np.linalg.norm(ep)) if valid else None,
            orientation_error_rad=float(np.linalg.norm(er)) if valid else None,
            message=self.message,targets=dict(self.targets),
            target_position=self.target_position.tolist(),target_rotation=self.target_rotation.tolist(),
            elapsed=self.elapsed,timeout_seconds=self.timeout,stable_steps=self.stable,required_stable_steps=10,
            position_tolerance=.003,rotation_tolerance=.03,
            planned_position_residual=self.planned_position_residual,
            planned_rotation_residual=self.planned_rotation_residual)

    def update(self,dt=.02):
        if isinstance(dt,bool) or not isinstance(dt,(int,float)) or not math.isfinite(dt) or not 0<dt<=.1:
            raise ValueError('Native control period must be within (0, 0.1] seconds')
        if self.phase!='running':return self.state()
        now=float(self.sim.time);advanced=max(0.,now-self.previous_time)
        self.previous_time=now;self.elapsed=now-self.started
        if not self._finite():
            self.phase='failed';self.message='Nonfinite measured native-control state; reset required'
            if np.isfinite(self.sim.physics.positions).all():self.sim.hold()
            return self.state()
        ep,er=self._error()
        if advanced>0:
            settled=np.linalg.norm(ep)<.003 and np.linalg.norm(er)<.03 and np.max(np.abs(self.sim.physics.velocities[self.aids]))<.06
            self.stable=self.stable+1 if settled else 0
        if self.stable>=10:
            self.phase='completed';self.message='Measured TCP pose converged and remained stable';return self.state()
        if self.elapsed>=self.timeout:
            self.phase='failed';self.message=f'Measured pose did not converge within {self.timeout:g} simulation seconds'
            self.sim.hold();return self.state()
        self._plan(12)
        self._command(min(advanced,dt))
        return self.state()

    def cancel(self):
        if self.phase=='running':
            self.phase='failed';self.message='Motion cancelled; measured joint pose held'
        self.sim.hold();self.targets=dict(zip(self.names,self.sim.goal[self.aids].tolist()))
        return self.state()


def move_end_effector(simulation,arguments):
    """Submit a target; only subsequent measured settling establishes completion."""
    controller=NativeMotion(simulation,arguments);state=controller.state()
    return dict(joints=state['targets'],target_position=state['target_position'],
        position_residual=state['planned_position_residual'],rotation_residual=state['planned_rotation_residual'],
        phase='running',message=state['message'])
