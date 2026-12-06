"""Generate smooth, jointly feasible periodic feedforward torques and a genuinely static equilibrium."""
import json,sys,shutil,hashlib
from pathlib import Path
import numpy as np
import mujoco
import scipy.sparse as sparse
import osqp
def coefficients(SOURCE,points,static=False):
    r=np.load(SOURCE/'walk23-reference.npz');m=mujoco.MjModel.from_xml_path(str(SOURCE/'g1-23-zealot.xml'))
    d=mujoco.MjData(m)
    m.dof_armature[6:18]=.02;m.dof_armature[18:]=.01
    vel=np.c_[r['base_linvel'],np.zeros((160,3)),r['qdot']]
    acc=(np.roll(vel,-1,axis=0)-np.roll(vel,1,axis=0))*100
    if static:vel[:]=0;acc[:]=0
    g=[];bias=[];active=[]
    for i in range(1 if static else 160):
        d.qpos[:3]=r['base'][i];d.qpos[7:]=r['q'][i];d.qvel[:]=vel[i]
        mujoco.mj_forward(m,d);M=np.empty((29,29));mujoco.mj_fullM(m,M,d.qM)
        h=M@acc[i]+d.qfrc_bias;h[6:]+=.1*vel[i,6:];h[6:18]+=.1*np.sign(vel[i,6:18])
        cols=[];flags=[]
        for s,foot in enumerate(['left_ankle_roll_link','right_ankle_roll_link']):
            for p in points[i,s]:
                J=np.zeros((3,29));mujoco.mj_jac(m,d,J,None,p-[0,0,.005],m.body(foot).id)
                cols.append(J.T);flags.append(bool(r['support'][i,s]))
        g.append(np.hstack(cols));bias.append(h);active.append(flags)
    return np.array(g),np.array(bias),np.array(active)

def solve(output,points,limits,static=False):
    G,h,active=coefficients(output,points,static);n=len(h);w=47
    # Variables are normalized forces (100 N) and motor torque fractions of source limits.
    # Each sample contributes an independent Newton-Euler equation. The quadratic
    # objective ties consecutive samples, including the periodic boundary.
    eq=sparse.block_diag([np.c_[gg*100,np.r_[np.zeros((6,23)),np.diag(limits)]] for gg in G],format='csc')
    l=np.full((n,w),-np.inf);u=-l.copy()
    l[:,24:]=-.97;u[:,24:]=.97
    cone=[]
    for i in range(n):
        for k in range(8):
            l[i,3*k+2]=0.
            if not active[i,k]:l[i,3*k:3*k+3]=0.;u[i,3*k:3*k+3]=0.
    for k in range(8):
        for a in np.arange(8)*np.pi/4:
            row=np.zeros(w);row[3*k:3*k+3]=[np.cos(a),np.sin(a),-.9*np.cos(np.pi/8)]
            cone.append(row)
    C=sparse.kron(sparse.eye(n),sparse.csc_matrix(cone),format='csc')
    A=sparse.vstack([eq,sparse.eye(n*w),C],format='csc')
    lb=np.r_[h.ravel(),l.ravel(),np.full(C.shape[0],-np.inf)];ub=np.r_[h.ravel(),u.ravel(),np.zeros(C.shape[0])]
    D=sparse.eye(n)-sparse.csc_matrix((np.ones(n),(np.arange(n),(np.arange(n)-1)%n)),shape=(n,n))
    cost=sparse.kron(sparse.eye(n),sparse.diags([.07]*24+[1.]*23))+sparse.kron(D.T@D,sparse.diags([.3]*24+[18.]*23))
    q=osqp.OSQP();q.setup(P=sparse.triu(cost,format='csc'),q=np.zeros(n*w),A=A,l=lb,u=ub,
        eps_abs=1e-7,eps_rel=1e-7,max_iter=40000,polishing=True,verbose=False)
    res=q.solve();assert res.info.status in ('solved','solved inaccurate'),res.info.status
    solution=res.x.reshape(n,w);F=solution[:,:24]*100;tau=solution[:,24:]*limits
    residual=(G@F[:,:,None])[:,:,0]+np.c_[np.zeros((n,6)),tau]-h
    f=F.reshape(n,8,3);loaded=f[:,:,2]>1e-4
    metrics=dict(frames=n,max_generalized_residual=float(abs(residual).max()),min_force_z_n=float(f[:,:,2].min()),
        max_mu=float((np.linalg.norm(f[:,:,:2],axis=2)[loaded]/f[:,:,2][loaded]).max()),
        max_effort_fraction=float(np.max(abs(tau)/limits)),max_periodic_torque_difference_nm=float(abs(tau-np.roll(tau,1,axis=0)).max()))
    assert metrics['max_generalized_residual']<1e-4 and metrics['min_force_z_n']> -1e-4 and metrics['max_mu']<.901 and metrics['max_effort_fraction']<.971,metrics
    return tau,f,metrics
def generate(DEST,points):
    lock=json.loads((DEST/'g1-23-import.json').read_text());names=lock['joint_order']
    source=np.load(DEST/'walk23-reference.npz')
    lim=np.array([lock['source_effort_nm'][n] for n in names])
    # Original native G1 drive settings, in 23-hinge XML order.
    # The leg drive adds 0.001 damping in the native single-precision motor.
    kp=np.array([100.,100.,100.,200.,40.,40.]*2+[300.]+[90.,60.,20.,60.,4.]*2,dtype=np.float32)
    kd=np.array([2.501,2.501,2.501,5.001,2.001,2.001]*2+[5.]+[2.,1.,.4,1.,.2]*2,dtype=np.float32)
    m=mujoco.MjModel.from_xml_path(str(DEST/'g1-23-zealot.xml'))
    walk,fw,mw=solve(DEST,points,lim);static,fs,ms=solve(DEST,points,lim,True)
    contract=dict(schema='dorobot.zealot-hinge-torque-feedforward.v1',joint_names=names,kp=kp.tolist(),kd=kd.tolist(),
        effort=lim.tolist(),position_limits=m.jnt_range[1:].tolist(),tau_walk=walk.tolist(),tau_static=static[0].tolist(),
        nominal_walk=mw,nominal_static=ms,reference_sha256=hashlib.sha256((DEST/'walk23-reference.json').read_bytes()).hexdigest(),
        foot_collision_sha256=hashlib.sha256((DEST/'source-foot-spheres.json').read_bytes()).hexdigest(),controller_hz=200,
        residual_hz=50,leg_action_clip=3.,leg_action_scale_rad=.30,passive_joint_damping=.1,leg_coulomb_nm=.1)
    (DEST/'torque-contract.json').write_text(json.dumps(contract,separators=(',',':'))+'\n')
    return contract
