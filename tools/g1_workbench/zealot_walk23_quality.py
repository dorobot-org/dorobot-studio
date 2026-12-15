"""Read native checkpoint evaluation records and apply the frozen gates."""
import json
import math
from pathlib import Path
import numpy as np

from zealot_walk23_stack import DATA
from locomotion import measured_quality

def records(path):
    out={k:[] for k in ("TRACE","EFFORT","SPHERE","CONTACT")}
    with path.open(encoding="utf8") as log:
        for line in log:
            key,_,data=line.partition(" ")
            if key in out:out[key].append(json.loads(data))
    return out

def score(rows,seed):
    frames=rows["TRACE"]
    n=len(frames)-1
    if not (1<=n<=500 and len(rows["SPHERE"])==1 and len(rows["EFFORT"])==4*n and len(rows["CONTACT"])==n):
        raise ValueError('Invalid walk23 measured evaluation: 1<=n<=500 and len(rows["SPHERE"])==1 and len(rows["EFFORT"])==4*n and len(rows["CONTACT"])==n')
    if not ([f["sequence"] for f in frames]==list(range(n+1))):
        raise ValueError('Invalid walk23 measured evaluation: [f["sequence"] for f in frames]==list(range(n+1))')
    if not (all(f["source"]=="closed-loop-actor" and f["reset_count"]==0 and f["seed"]==seed for f in frames)):
        raise ValueError('Invalid walk23 measured evaluation: all(f["source"]=="closed-loop-actor" and f["reset_count"]==0 and f["seed"]==seed for f in frames)')
    names=frames[0]["body_names"]
    if not (len(names)==24):
        raise ValueError('Invalid walk23 measured evaluation: len(names)==24')
    def angles(q):
        x,y,z,w=q
        return (math.atan2(2*(w*z+x*y),1-2*(y*y+z*z)),
                math.degrees(math.asin(float(np.clip(2*(w*y-z*x),-1,1)))),
                math.degrees(math.acos(float(np.clip(1-2*(x*x+y*y),-1,1)))))
    feet=[names.index(s+"_ankle_roll_link") for s in ("left","right")]
    samples=[];events=[];swing=[0,0];lifted=[False,False];pitch5=None
    for f in frames[1:]:
        if not (np.isfinite(f["action"]).all() and np.isfinite(f["observation"]).all()):
            raise ValueError('Invalid walk23 measured evaluation: np.isfinite(f["action"]).all() and np.isfinite(f["observation"]).all()')
        if not (np.array_equal(np.clip(f["action"],-3,3),f["observation"][:12])):
            raise ValueError('Invalid walk23 measured evaluation: np.array_equal(np.clip(f["action"],-3,3),f["observation"][:12])')
        yaw,pitch,tilt=angles(f["base_rotation_xyzw"])
        if pitch5 is None and abs(pitch)>5:pitch5=f["sequence"]
        p=f["base_position"]
        samples.append(dict(body_velocity=f["body_velocity"],pelvis_position=p,pelvis_height=p[2],
                            pelvis_yaw=yaw,tilt_degrees=tilt))
        for side,foot in enumerate(feet):
            if f["foot_force_native_n"][side]<1:
                swing[side]+=1;lifted[side]|=f["body_positions"][foot][2]>.055
            else:
                if swing[side]>=2 and lifted[side]: events.append([f["sequence"],side])
                swing[side]=0;lifted[side]=False
    last=frames[-1]; duration=last["sim_time"]
    if not (np.isfinite(np.array([s["body_velocity"] for s in samples])).all()):
        raise ValueError('Invalid walk23 measured evaluation: np.isfinite(np.array([s["body_velocity"] for s in samples])).all()')
    quality=measured_quality(samples,[.3,0,0],not last["terminal"],duration,frames[0]["base_position"],angles(frames[0]["base_rotation_xyzw"])[0],{})
    alt=sum(a[1]!=b[1] for a,b in zip(events,events[1:]))
    # Independent from residual motor host staging: physics joint order from contract, named policy order from original RobotSpec.
    cfg=json.loads((DATA/"torque-contract.json").read_text())
    r=json.loads((DATA/"walk23-reference.json").read_text())
    if not (r["joint_names"]==cfg["joint_names"]):
        raise ValueError('Invalid walk23 measured evaluation: r["joint_names"]==cfg["joint_names"]')
    policy=[s+"_"+j+"_joint" for s in ("left","right") for j in ("hip_pitch","hip_roll","hip_yaw","knee","ankle_pitch","ankle_roll")]
    leg_idx=[cfg["joint_names"].index(j) for j in policy]
    eff=rows["EFFORT"]; phase=np.arange(4*n)%160
    if not (all((e["step"],e["substep"])==divmod(i,4) for i,e in enumerate(eff))):
        raise ValueError('Invalid walk23 measured evaluation: all((e["step"],e["substep"])==divmod(i,4) for i,e in enumerate(eff))')
    a=np.asarray([e["applied_generalized_effort_gpu"] for e in eff])
    sample=np.asarray([e["q_qd_target_q_target_qd_ff_raw_capped"] for e in eff])
    if not (a.shape==(4*n,29) and np.isfinite(sample).all() and np.isfinite(a).all() and not a[:,:6].any()):
        raise ValueError('Invalid walk23 measured evaluation: a.shape==(4*n,29) and np.isfinite(sample).all() and np.isfinite(a).all() and not a[:,:6].any()')
    lim=np.asarray(cfg["effort"]);poslim=np.asarray(cfg["position_limits"])
    target=np.array(r["q"])[phase].copy()
    act=np.clip([f["action"] for f in frames[1:]],-3,3)
    target[:,leg_idx]+=0.3*np.repeat(act,4,axis=0)
    target=np.clip(target,poslim[:,0],poslim[:,1])
    target_error=float(np.max(np.abs(target-sample[:,:,2])))
    if not (target_error<2e-6 and np.max(np.abs(np.array(r["qd"])[phase]-sample[:,:,3]))<2e-5):
        raise ValueError('Invalid walk23 measured evaluation: target_error<2e-6 and np.max(np.abs(np.array(r["qd"])[phase]-sample[:,:,3]))<2e-5')
    if not (np.max(np.abs(np.array(cfg["tau_walk"])[phase]-sample[:,:,4]))<2e-5):
        raise ValueError('Invalid walk23 measured evaluation: np.max(np.abs(np.array(cfg["tau_walk"])[phase]-sample[:,:,4]))<2e-5')
    raw=sample[:,:,4]+np.array(cfg["kp"])*(sample[:,:,2]-sample[:,:,0])+np.array(cfg["kd"])*(sample[:,:,3]-sample[:,:,1])
    torque_error=float(np.max(np.abs(raw-sample[:,:,5])))
    if not (torque_error<.001 and np.array_equal(np.clip(sample[:,:,5],-lim,lim),sample[:,:,6]) and np.array_equal(sample[:,:,6],a[:,6:])):
        raise ValueError('Invalid walk23 measured evaluation: torque_error<.001 and np.array_equal(np.clip(sample[:,:,5],-lim,lim),sample[:,:,6]) and np.array_equal(sample[:,:,6],a[:,6:])')
    witness=[float(np.max(np.abs(np.asarray(e["reconstructed_from_dynamics"])-e["applied_generalized_effort_gpu"]))) for e in eff if e["reconstructed_from_dynamics"] is not None]
    if not (witness and max(witness)<.002):
        raise ValueError('Invalid walk23 measured evaluation: witness and max(witness)<.002')
    clipped=int(np.count_nonzero(sample[:,leg_idx,5]!=sample[:,leg_idx,6]))
    strict=bool(n==500 and not last["terminal"] and quality["motion_tracking_pass"] and alt>=4)
    return dict(seed=seed,strict_pass=strict,control_ticks=n,actual_seconds=duration,terminal=last["terminal"],fell=last["fell"],
                pitch5_ticks=pitch5,pitch5_seconds=pitch5*.02 if pitch5 is not None else None,
                pitch5_evidenced_ticks=pitch5 if pitch5 is not None else n,zero_resets=True,quality=quality,
                touchdown_events=events,alternating_touchdowns=alt,leg_effort_samples=48*n,clipped_leg_samples=clipped,
                clipped_leg_fraction=clipped/(48*n),nominal_held_joints=11,physical_hinges=23,pose_bodies=24,
                effort_command_target_max_error_rad=target_error,effort_law_max_error_nm=torque_error,
                applied_torque_max_fraction=float(np.max(np.abs(a[:,6:])/lim)),dynamics_witnesses=len(witness),
                inverse_dynamics_max_error_nm=max(witness),max_abs_root_applied=0,
                actor_mean_absolute_output=float(np.mean(np.abs(act))))
