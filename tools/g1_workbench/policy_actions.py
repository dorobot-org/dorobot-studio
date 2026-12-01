"""Versioned policy-only projection of joint-position requests, without an engine.

V1 accepts finite SI targets within one additional joint span beyond either
URDF bound, then projects onto the bounds. That envelope is an engineering
sanity setting, not a physical constant or an indication of policy quality.
Manual Simulation.command remains strict. Projection follows denormalization.
"""
from functools import lru_cache
import numpy as np

SCHEMA='dorobot.policy-action-projection.v1'
SANITY_ENVELOPE_JOINT_SPANS=1.


@lru_cache(maxsize=1)
def _limit_contract():
    # Lazy: simulation imports this adapter in some callers. Its classes are
    # never instantiated here, and the cached contract contains only tuples.
    from simulation import ACTION_NAMES
    from nexus_model import joint_limits
    canonical=joint_limits();lower=[];upper=[]
    for name in ACTION_NAMES:
        joints=([f'{name.split("_")[0]}_dex1_finger_joint_{i}' for i in (1,2)]
                if name in ('left_gripper','right_gripper') else [name])
        lo=max(float(canonical[j][0]) for j in joints);hi=min(float(canonical[j][1]) for j in joints)
        if not np.isfinite([lo,hi]).all() or lo>=hi:raise ValueError('Invalid canonical policy joint limits: '+name)
        lower.append(lo);upper.append(hi)
    if len(lower)!=16:raise ValueError('Policy action contract requires sixteen canonical joints')
    return tuple(lower),tuple(upper)


def project_policy_action(action, *, robot_model=None):
    """Project the selected model's named actions and return detached evidence.

    No strings/bools, implicit scalar broadcast, nonfinite values or extreme
    finite values are accepted. The input and cached canonical limits remain
    immutable; callers execute result['action'] and retain the raw evidence.
    """
    if robot_model is None:
        bounds = _limit_contract()
    else:
        from g1_23_model import CustomDex1Model
        from ur3_hand_e_core import HandERuntimeModel
        if not isinstance(robot_model, (CustomDex1Model, HandERuntimeModel)):
            raise ValueError('Unsupported explicit policy action contract')
        bounds = tuple(zip(*robot_model.action_bounds()))
    dimension = len(bounds[0])
    try:values=np.asarray(action,dtype=object)
    except (TypeError,ValueError) as error:raise ValueError('Policy action must contain numeric SI targets') from error
    if values.shape!=(dimension,):raise ValueError(f'Policy action must have shape ({dimension},)')
    if any(isinstance(v,(bool,np.bool_)) or not isinstance(v,(int,float,np.integer,np.floating)) for v in values):
        raise ValueError('Policy action values must be numbers; bools and strings are not targets')
    try:raw=np.asarray(values,dtype=np.float64)
    except (TypeError,ValueError,OverflowError) as error:raise ValueError('Policy action values must be finite') from error
    if not np.isfinite(raw).all():raise ValueError('Policy action values must be finite')
    lower=np.asarray(bounds[0]);upper=np.asarray(bounds[1]);span=upper-lower
    extreme=(raw<lower-SANITY_ENVELOPE_JOINT_SPANS*span)|(raw>upper+SANITY_ENVELOPE_JOINT_SPANS*span)
    if extreme.any():raise ValueError('Policy action exceeds v1 sanity envelope (one joint span): '+str(np.flatnonzero(extreme).tolist()))
    bounded=np.clip(raw,lower,upper);delta=np.abs(bounded-raw);indices=np.flatnonzero(delta>0.)
    projection=dict(schema=SCHEMA,raw_action=raw.tolist(),bounded_action=bounded.tolist(),
        clipped_indices=indices.tolist(),max_abs_delta=float(delta.max()),max_range_fraction=float((delta/span).max()),clipped=bool(indices.size))
    if robot_model is not None:
        projection.update(robot_profile=robot_model.profile, model_sha256=robot_model.digest,
            action_names=list(robot_model.action_names))
    return dict(action=bounded.tolist(), projection=projection)
