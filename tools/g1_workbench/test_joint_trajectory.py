import math
import unittest
from joint_trajectory import JointPhase


class JointTrajectory(unittest.TestCase):
    def test_shared_phase_preserves_different_signed_displacements(self):
        motion = JointPhase.begin(11., [0., 2., 3.], [1., 1.75, 3.], .5)
        self.assertEqual(motion.duration, 2.)
        self.assertEqual(motion.slew_rates, (.5, .125, .5))
        self.assertEqual(motion.sample(11.5), (.25, [.25, 1.9375, 3.]))
        self.assertEqual(motion.sample(14.), (1., [1., 1.75, 3.]))

    def test_idle_segment_and_native_f32_start(self):
        motion = JointPhase.begin(0., [.1], [.1], .9)
        self.assertEqual(motion.start, (0.10000000149011612,))
        self.assertEqual(motion.sample(1.), (1., list(motion.start)))
        self.assertEqual(motion.slew_rates, (.9,))

    def test_unequal_coordinates_and_invalid_clock(self):
        for args in [(0., [], [], .9), (0., [0.], [], .9), (0., [0.], [1.], 0.),
                     (0., [0.], [math.inf], .9), (0., [0.], [1e50], .9)]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                JointPhase.begin(*args)
        phase = JointPhase.begin(2., [0.], [1.], .9)
        for clock in (1.9, math.nan):
            with self.assertRaises(ValueError):
                phase.sample(clock)


if __name__ == '__main__':
    unittest.main()
