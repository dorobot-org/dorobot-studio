"""Teacher compensates measured plant bias without changing the controller."""
from types import SimpleNamespace
import unittest
import numpy as np
from reach_teacher import correct_reach

class ReachTeacher(unittest.TestCase):
    def sim(self):
        sim=SimpleNamespace(names=['arm','other'],goal=np.array([.5,.2]),ranges=np.array([[-1,1],[-1,1]]),
            physics=SimpleNamespace(commanded=np.array([.5,.2]),positions=np.array([.4,.2])))
        # One-dimensional end effector, fixed 0.1 rad static plant bias.
        sim.ik=lambda side,target:{'arm':sim.physics.positions[0]+target[0]-sim.physics.positions[0]}
        def command(values):
            for name,value in values.items():sim.goal[sim.names.index(name)]=value
        sim.command=command
        return sim

    def test_measured_bias_converges_and_other_joint_stays_unchanged(self):
        sim=self.sim()
        for _ in range(16):
            self.assertTrue(correct_reach(sim,'left',[.5,0,0]))
            sim.physics.commanded=sim.goal.copy()
            sim.physics.positions=sim.goal-np.array([.1,0])
        self.assertLess(abs(sim.physics.positions[0]-.5),.0001)
        self.assertEqual(sim.goal[1],.2)

    def test_pending_slew_cannot_wind_up_and_large_error_is_bounded(self):
        sim=self.sim();sim.physics.commanded[0]=0
        self.assertFalse(correct_reach(sim,'left',[5,0,0]));self.assertEqual(sim.goal[0],.5)
        sim.physics.commanded=sim.goal.copy()
        self.assertTrue(correct_reach(sim,'left',[5,0,0]));self.assertAlmostEqual(sim.goal[0],.54)
        sim.goal[0]=.99;sim.physics.commanded=sim.goal.copy()
        correct_reach(sim,'left',[5,0,0]);self.assertEqual(sim.goal[0],1)

if __name__=='__main__':unittest.main()
