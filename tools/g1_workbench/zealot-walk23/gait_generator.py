"""Original periodic straight-walk reference. Uses only the locked 23-body geometry."""
from pathlib import Path
import hashlib,json
import mujoco
import numpy as np

def generate(OUT,correction,waist_yaw):
    model=mujoco.MjModel.from_xml_path(str(OUT/"g1-23-zealot.xml"))
    data=mujoco.MjData(model)
    names=[model.joint(i).name for i in range(1,model.njnt)]
    period=.8;fps=200;count=round(fps*period);speed=.3;stance=.60
    def wave(t):
        return np.cos(2*np.pi*(t-.30))
    def smooth(t):
        return t**3*(10.-15.*t+6.*t*t)
    def swing(t):
        return np.sin(np.pi*t)**4
    mujoco.mj_kinematics(model,data)
    ids=[model.body(s+"_ankle_roll_link").id for s in ("left","right")]
    level=[data.xquat[i].copy() for i in ids]
    rest_foot_y=[data.xpos[i,1] for i in ids]
    sole_offset=.035
    gait=[];support=[];root=[];feet=[];frames=[]
    com=[];inertial_spin_error=[]
    for frame in range(count):
        p=frame/count
        base=np.array([speed*p*period,.044*wave(p),.738+.005*np.cos(4*np.pi*(p-.30))])
        if correction is not None:base[:2]+=correction[frame]
        data.qpos[:3]=base
        for j,name in enumerate(names, start=1):
            if frame==0:
                seed=.55 if "knee" in name else -.27 if ("hip_pitch" in name or "ankle_pitch" in name) else 0.
                data.qpos[model.jnt_qposadr[j]]=seed
            if "shoulder_pitch" in name:
                data.qpos[model.jnt_qposadr[j]]=.18 + (.1 if name.startswith("left") else -.1)*np.sin(2*np.pi*(p-.1))
            if "shoulder_roll" in name:
                data.qpos[model.jnt_qposadr[j]]=.15 if name.startswith("left") else -.15
            if "elbow" in name:data.qpos[model.jnt_qposadr[j]]=1.05
            if name=="waist_yaw_joint" and waist_yaw is not None:data.qpos[model.jnt_qposadr[j]]=waist_yaw[frame]
        targets=[];flags=[]
        for side,body_id in enumerate(ids):
            phase=(p+side*.5)%1
            u=np.clip((phase-stance)/(1.-stance),0,1)
            xrel=speed*period*(.5*stance-phase+smooth(u))
            target=np.array([speed*p*period+xrel,rest_foot_y[side],sole_offset+.052*swing(u)])
            targets.append(target);flags.append(bool(phase<=stance))
            qids=range(1+6*side,7+6*side)
            dofs=[model.jnt_dofadr[j] for j in qids];qs=[model.jnt_qposadr[j] for j in qids]
            for it in range(35):
                mujoco.mj_forward(model,data)
                inv=data.xquat[body_id].copy();inv[1:]*=-1
                dq=np.empty(4);mujoco.mju_mulQuat(dq,level[side],inv)
                angular=np.empty(3);mujoco.mju_quat2Vel(angular,dq,1.)
                error=np.r_[target-data.xpos[body_id],angular]
                if np.linalg.norm(error)<1e-9:break
                Jp=np.zeros((3,model.nv));Jr=np.zeros_like(Jp)
                mujoco.mj_jacBody(model,data,Jp,Jr,body_id)
                J=np.vstack([Jp[:,dofs],Jr[:,dofs]])
                step=np.linalg.lstsq(J,error,rcond=1e-7)[0]
                data.qpos[qs]=np.clip(data.qpos[qs]+np.clip(step,-.2,.2),model.jnt_range[list(qids),0],model.jnt_range[list(qids),1])
            assert np.linalg.norm(error)<1e-6,(frame,side,error)
        mujoco.mj_forward(model,data)
        gait.append(data.qpos[7:].copy());root.append(base);support.append(flags)
        feet.append(data.xpos[ids].copy());frames.append(data.xpos[1:].copy());com.append(data.subtree_com[1].copy())
    gait=np.asarray(gait);root=np.asarray(root);frames=np.asarray(frames);feet=np.asarray(feet);com=np.asarray(com)
    support=np.asarray(support);stride=np.array([period*speed,0,0])
    def cyclic_diff(x,increment):
        plus=np.roll(x,-1,axis=0);plus[-1]+=increment
        minus=np.roll(x,1,axis=0);minus[0]-=increment
        return .5*fps*(plus-minus)
    qdot=cyclic_diff(gait,0);vroot=cyclic_diff(root,stride);vfoot=cyclic_diff(feet,stride)
    limb_vel=cyclic_diff(frames,stride)
    foot_displacement=np.roll(feet,-1,axis=0)-feet;foot_displacement[-1]+=stride
    contact_both=support & np.roll(support,-1,axis=0)
    max_slide=float(np.linalg.norm(foot_displacement[contact_both],axis=-1).max())
    assert max_slide<1e-6 and support.any(axis=1).all()
    clearance=feet[:,:,2]-sole_offset
    contract=json.loads((OUT/"g1-23-import.json").read_text())
    vmax=np.array([contract["source_velocity_rads"][j] for j in names])
    assert (np.max(np.abs(qdot),axis=0)<vmax).all()
    filename=OUT/"walk23-reference.npz"
    np.savez_compressed(filename,names=names,body_names=[model.body(j).name for j in range(1,model.nbody)],
        q=gait,qdot=qdot,base=root,base_linvel=vroot,feet=feet,feet_vel=vfoot,support=support,
        body_positions=frames,body_linear_velocities=limb_vel,com=com,fps=fps,period=period)
    # JSON is also directly readable by the pinned native Zealot worker.
    payload=dict(schema="dorobot.reference.walk23.v1",fps=fps,period=period,joint_names=names,
        body_names=[model.body(k).name for k in range(1,model.nbody)],q=gait.tolist(),qd=qdot.tolist(),
        root=root.tolist(),root_v=vroot.tolist(),feet=feet.tolist(),support=support.tolist(),
        bodies=frames.tolist(),body_v=limb_vel.tolist())
    (OUT/"walk23-reference.json").write_text(json.dumps(payload,separators=(",",":")))
    return payload
