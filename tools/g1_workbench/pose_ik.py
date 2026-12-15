"""Bounded pose IK for new motion profiles; existing reach IK stays unchanged."""
import numpy as np
from kinematics import IKSolution
from spatial import rotation_vector


def solve_pose(kinematics,initial,link,names,bounds,position,rotation,*,local_point=(.12,0.,0.),iterations=120):
    """Backtrack a direction-preserving damped step until pose error decreases."""
    q=dict(initial);position=np.asarray(position,dtype=float);bounds=np.asarray(bounds,dtype=float)
    rotation=np.asarray(rotation,dtype=float);rotation_vector(rotation)
    if (position.shape!=(3,) or not np.isfinite(position).all() or bounds.shape!=(len(names),2)
            or not np.isfinite(bounds).all() or (bounds[:,0]>=bounds[:,1]).any()
            or type(iterations) is not int or not 1<=iterations<=1000):
        raise ValueError('Pose IK needs finite position, bounded joints and 1..1000 iterations')
    damping=.00005
    def residual(values,jacobian=False):
        pose,jac=kinematics.forward(values,link,local_point=local_point,dofs=names if jacobian else ())
        linear=position-pose[:3,3];angular=rotation_vector(rotation@pose[:3,:3].T)
        return np.r_[linear,.25*angular],jac,float(np.linalg.norm(linear)),float(np.linalg.norm(angular))
    for iteration in range(iterations+1):
        error,jac,ep,er=residual(q,True)
        if (ep<=.0003 and er<=.003) or iteration==iterations:break
        weighted=np.vstack((jac[:3],.25*jac[3:]))
        delta=weighted.T@np.linalg.solve(weighted@weighted.T+damping*np.eye(6),error)
        delta*=min(1.,.06/max(float(np.abs(delta).max()),1e-12))
        current=np.asarray([q[n] for n in names]);loss=float(error@error);accepted=False
        for scale in (1.,.5,.25,.125,.0625):
            candidate=dict(q);candidate.update(zip(names,np.clip(current+scale*delta,bounds[:,0],bounds[:,1]).tolist()))
            trial=residual(candidate)[0]
            if float(trial@trial)<loss:
                q=candidate;damping=max(1e-6,damping*.5);accepted=True;break
        if not accepted:damping=min(.1,damping*5)
    return IKSolution({n:float(q[n]) for n in names},ep,er,iteration)


def solve_grasp_axis(kinematics, initial, link, names, bounds, position, jaw_axis,
                     *, iterations=90, local_point=(0., 0., 0.)):
    """Constrain TCP XYZ and the world direction of the gripper's local +Y.

    Rotation about the jaw-closing axis remains free. This leaves five
    independent coordinates for the genuine five-axis arm. Convergence is
    local; the caller must check limits, residuals, approach and clearance.
    """
    target = np.asarray(position, dtype=float)
    axis = np.asarray(jaw_axis, dtype=float)
    local_point = np.asarray(local_point, dtype=float)
    limits = np.asarray(bounds, dtype=float)
    if (target.shape != (3,) or axis.shape != (3,) or local_point.shape != (3,)
            or not np.isfinite([target, axis, local_point]).all()
            or not np.isclose(np.linalg.norm(axis), 1., rtol=0., atol=1e-6)
            or limits.shape != (len(names), 2) or not np.isfinite(limits).all()
            or np.any(limits[:, 0] >= limits[:, 1]) or type(iterations) is not int or not 1 <= iterations <= 1000):
        raise ValueError('Grasp-axis IK requires a finite TCP, unit jaw axis and bounded joints')
    q = dict(initial)
    values = np.array([q[n] for n in names], dtype=float)
    if not np.isfinite(values).all() or np.any(values < limits[:, 0]) or np.any(values > limits[:, 1]):
        raise ValueError('Grasp-axis IK starts outside the joint limits')
    def evaluate(current, need_jac):
        pose, jac = kinematics.forward(current, link, local_point=local_point, dofs=names if need_jac else ())
        jaw = pose[:3, 1]
        error = np.r_[target-pose[:3, 3], .18 * (axis-jaw)]
        weighted = np.vstack([jac[:3], .18 * np.cross(jac[3:].T, jaw).T]) if need_jac else None
        return error, weighted, float(np.arccos(np.clip(jaw @ axis, -1., 1.)))
    damping = 5e-5
    for it in range(iterations + 1):
        error, jac, angle = evaluate(q, True)
        distance = float(np.linalg.norm(error[:3]))
        if (distance <= .00015 and angle <= .0015) or it == iterations:
            break
        delta = np.linalg.solve(jac.T @ jac + damping * np.eye(len(names)), jac.T @ error)
        delta *= min(1., .15 / max(1e-12, float(np.abs(delta).max())))
        old_loss = error @ error
        for factor in (1., .5, .25, .125, .0625):
            trial = np.clip(values + factor * delta, limits[:, 0], limits[:, 1])
            proposed = dict(q, **dict(zip(names, trial)))
            new_error = evaluate(proposed, False)[0]
            if new_error @ new_error < old_loss - 1e-15:
                q, values = proposed, trial
                damping = max(1e-7, .5 * damping)
                break
        else:
            damping *= 5
            if damping > .2:
                break
    return IKSolution({n: float(q[n]) for n in names}, distance, angle, it)
