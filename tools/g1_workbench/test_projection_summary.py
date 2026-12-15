import copy
import unittest
from workflow_resources import compact_action_projections


def report(actions,projected,delta=.001,fraction=.01):
    return dict(action_projection_summary=dict(actions=actions,projected_actions=projected,
        projected_fraction=projected/actions if actions else 0.,max_abs_delta=delta,max_range_fraction=fraction))


class ProjectionSummary(unittest.TestCase):
    def test_weighted_aggregation_preserves_source_and_reports_partial_coverage(self):
        data=[report(100,1),report(1,1,.002,.02),dict(success=False)];before=copy.deepcopy(data)
        result=compact_action_projections(data)
        self.assertEqual(result['actions'],101);self.assertEqual(result['projected_actions'],2)
        self.assertAlmostEqual(result['projected_fraction'],2/101)
        self.assertEqual(result['max_range_fraction'],.02)
        self.assertEqual((result['reported_episodes'],result['total_episodes']),(2,3))
        self.assertEqual(data,before)

    def test_missing_legacy_evidence_is_not_reported_as_zero(self):
        for value in (None,[],[dict(success=True)]):self.assertIsNone(compact_action_projections(value))

    def test_malformed_counts_fractions_and_nonfinite_values_are_rejected(self):
        for key,value in (('actions',True),('projected_actions',2),('projected_fraction',.5),('max_range_fraction',float('nan')),('max_abs_delta',-1.)):
            data=[report(1,1)];data[0]['action_projection_summary'][key]=value
            with self.subTest(key=key),self.assertRaises(ValueError):compact_action_projections(data)


if __name__=='__main__':unittest.main()
