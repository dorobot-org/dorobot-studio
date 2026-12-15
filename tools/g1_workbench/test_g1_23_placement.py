import unittest

import numpy as np

from environment_catalog import load_environment
from environment_runtime import object_matrix
from g1_23_placement import MeasuredPlacement
from spatial import rotation_from_rpy


class MeasuredPlacementTests(unittest.TestCase):
    def setUp(self):
        self.scene = load_environment('g1-nearbench-blocks')
        self.destination = np.array([.30,.16,.74])
        self.control = MeasuredPlacement(self.scene, self.destination)
        self.table = object_matrix(next(o for o in self.scene['objects'] if o['id']=='table'))
        self.block = np.eye(4)
        self.block[:3,3] = self.destination

    def test_tilted_block_corner_reaches_table_above_flat_placement_height(self):
        angle = np.deg2rad(12.5)
        self.block[:3,:3] = rotation_from_rpy([0., angle, 0.])
        self.block[2,3] = .715+.025*(np.sin(angle)+np.cos(angle))
        self.assertAlmostEqual(self.control.tabletop_gap(self.block, self.table), 0., places=12)
        self.assertGreater(self.block[2,3]-.74, .004)

    def test_descent_and_release_require_observed_surface_and_sustained_stability(self):
        self.block[2,3] += .005
        pad = self.block[:3,3]+[.003,.001,.002]
        name, first, width = self.control.command(0., pad, self.block, self.table)
        self.assertEqual((name,width),('lower-to-table',0.))
        _, next_point, width = self.control.command(.02,pad,self.block,self.table)
        self.assertAlmostEqual(first[2]-next_point[2],.0002)
        self.assertEqual(width,0.)
        # Near the table, including the final tenth of a millimetre, remains
        # an approach. Elapsed phase time alone can never request release.
        self.block[2,3] = .7401
        for tick in range(2,18):
            name, _, width = self.control.command(tick*.02,pad,self.block,self.table)
            self.assertEqual((name,width),('lower-to-table',0.))
        self.block[2,3] = .73999
        for tick in range(18,21):
            name, _, width = self.control.command(tick*.02,pad,self.block,self.table)
            self.assertEqual((name,width),('settle-on-table',0.))
        name, _, width = self.control.command(.42,pad,self.block,self.table)
        self.assertEqual((name,width),('release',.075))

    def test_contact_loss_rearms_and_alignment_cannot_push_a_supported_block(self):
        self.block[2,3] = .73999
        pad = self.block[:3,3].copy()
        self.assertEqual(self.control.command(0.,pad,self.block,self.table)[0], 'settle-on-table')
        self.block[2,3] += .001
        self.assertEqual(self.control.command(.02,pad,self.block,self.table)[0], 'lower-to-table')
        self.block[0,3] -= .01
        self.block[2,3] = .73990
        with self.assertRaisesRegex(ValueError,'outside the release window'):
            self.control.command(.04,pad,self.block,self.table)
        fresh = MeasuredPlacement(self.scene, self.destination)
        with self.assertRaisesRegex(ValueError,'before elevated alignment'):
            fresh.command(0.,pad,self.block,self.table)

    def test_rejects_off_table_and_stale_samples(self):
        self.block[2,3] = .78
        pad = self.block[:3,3].copy()
        self.control.command(1.,pad,self.block,self.table)
        with self.assertRaisesRegex(ValueError,'ordered'):
            self.control.command(.98,pad,self.block,self.table)
        self.block[0,3] = .50
        with self.assertRaisesRegex(ValueError,'footprint'):
            self.control.command(1.02,pad,self.block,self.table)


if __name__=='__main__':
    unittest.main()
