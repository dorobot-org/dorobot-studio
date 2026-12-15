"""Measured-state integral IK teacher; no change to the robot controller.

An inverse-kinematics joint solution alone does not cancel the real plant's
steady tracking error. Reconcile a bounded correction with the existing slew
goal only once the preceding joint command has reached its setpoint.
"""
import numpy as np


def correct_reach(sim,side,target):
    solution=sim.ik(side,target)
    indices=np.asarray([sim.names.index(name) for name in solution],dtype=int)
    goal=np.asarray(sim.goal)[indices]
    if np.max(np.abs(goal-np.asarray(sim.physics.commanded)[indices]))>.012:
        return False
    measured=np.asarray(sim.physics.positions)[indices]
    residual=np.asarray(list(solution.values()))-measured
    corrected=np.clip(goal+np.clip(.5*residual,-.04,.04),sim.ranges[indices,0],sim.ranges[indices,1])
    sim.command(dict(zip(solution,corrected.tolist())))
    return True
