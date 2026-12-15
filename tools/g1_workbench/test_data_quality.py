"""Recorded geometry contract checks; no engine, GPU, files or service."""
import copy
import math
from types import MappingProxyType
import unittest

from data_quality import validate_grasp_geometry


def fixture():
    pose = [[1., 0., 0., .3], [0., 1., 0., .2], [0., 0., 1., .74], [0., 0., 0., 1.]]
    pairs = [dict(link=f'left_dex1_finger_link_{index}', object_id='block',
                  signed_distance_m=distance, world_from_link=copy.deepcopy(pose),
                  world_from_object=copy.deepcopy(pose))
             for index, distance in ((1, -.001), (2, .003))]
    native = dict(available=True, source='parry-current-native-collision-proxy-sat-f64',
                  signed_metric='negative_convex_mtd_positive_separating_axis_gap',
                  sim_time=.4, sequence=20, pairs=pairs)
    quality = dict(schema='dorobot.g1-grasp-geometry.v1', native=native, penetration_m=.001,
                   max_observed_penetration_m=.0015, max_allowed_penetration_m=.002,
                   violation_latched=False, quality_valid=True)
    state = dict(sim_time=.4, sequence=20, task_diagnostics=dict(kind='pick-place', geometry_quality=quality))
    task = dict(workflow=dict(success=dict(kind='pick-place', object_id='block', max_penetration_m=.002)))
    return state, task


class GraspGeometryQuality(unittest.TestCase):
    def test_valid_recorded_evidence_is_read_only(self):
        state, task = fixture(); before = copy.deepcopy((state, task))
        self.assertIsNone(validate_grasp_geometry(state, task))
        self.assertEqual((state, task), before)
        state['task_diagnostics']['geometry_quality']['native']['pairs'].reverse()
        state['task_diagnostics']['geometry_quality']['native']['pairs'][0]['world_from_link'] = (
            (0., -1., 0., .3), (1., 0., 0., .2), (0., 0., 1., .74), (0., 0., 0., 1.))
        self.assertIsNone(validate_grasp_geometry(MappingProxyType(state), MappingProxyType(task)))

    def test_separation_has_zero_penetration_and_current_limit_is_allowed(self):
        for distance, depth in ((.1, 0.), (0., 0.), (-.002, .002), (-.00200005, .00200005)):
            state, task = fixture(); quality = state['task_diagnostics']['geometry_quality']
            for pair in quality['native']['pairs']: pair['signed_distance_m'] = distance
            quality.update(penetration_m=depth, max_observed_penetration_m=depth)
            with self.subTest(distance=distance): validate_grasp_geometry(state, task)

    def test_non_grasp_tasks_do_not_require_or_interpret_geometry(self):
        for task in ({}, {'workflow': {}}, {'workflow': {'success': {'kind': 'reach'}}},
                     {'workflow': {'success': {'kind': 'manual'}}}):
            with self.subTest(task=task): self.assertIsNone(validate_grasp_geometry(None, task))

    def test_missing_old_evidence_cannot_be_overridden_by_review(self):
        for path in (('task_diagnostics',), ('task_diagnostics', 'geometry_quality'),
                     ('task_diagnostics', 'geometry_quality', 'native')):
            state, task = fixture(); parent = state
            for key in path[:-1]: parent = parent[key]
            parent.pop(path[-1]); state.update(review={'decision': 'accepted'}, success=True)
            with self.subTest(path=path), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_native_identity_schema_and_metric_are_mandatory(self):
        for key, values in (('schema', (None, 'old-schema')),
                            ('available', (None, False, 1, 'true')),
                            ('source', (None, 'cached-contacts')),
                            ('signed_metric', (None, 'euclidean-distance'))):
            for value in values:
                state, task = fixture(); quality = state['task_diagnostics']['geometry_quality']
                (quality if key == 'schema' else quality['native'])[key] = value
                with self.subTest(key=key, value=value), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_stale_nonfinite_and_invalid_native_tick_fail(self):
        for owner, key, value in (('native', 'sim_time', .38), ('native', 'sequence', 19),
                                  ('state', 'sim_time', math.nan), ('native', 'sim_time', math.inf),
                                  ('state', 'sim_time', -.1), ('native', 'sim_time', True),
                                  ('state', 'sequence', True), ('native', 'sequence', 20.),
                                  ('native', 'sequence', -1), ('native', 'sequence', None)):
            state, task = fixture(); native = state['task_diagnostics']['geometry_quality']['native']
            (state if owner == 'state' else native)[key] = value
            with self.subTest(owner=owner, key=key, value=value), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_each_finger_once_and_frozen_object_are_required(self):
        for change in ('missing', 'extra', 'duplicate', 'wrong-link', 'wrong-object', 'pair-not-object'):
            state, task = fixture(); pairs = state['task_diagnostics']['geometry_quality']['native']['pairs']
            if change == 'missing': pairs.pop()
            elif change == 'extra': pairs.append(copy.deepcopy(pairs[0]))
            elif change == 'duplicate': pairs[1]['link'] = pairs[0]['link']
            elif change == 'wrong-link': pairs[0]['link'] = 'right_dex1_finger_link_1'
            elif change == 'wrong-object': pairs[0]['object_id'] = 'another-block'
            else: pairs[0] = None
            with self.subTest(change=change), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_signed_distance_requires_finite_numeric_values(self):
        for value in (None, math.nan, math.inf, -math.inf, True, '0.001', 10**1000):
            state, task = fixture(); state['task_diagnostics']['geometry_quality']['native']['pairs'][0]['signed_distance_m'] = value
            with self.subTest(value=str(value)[:40]), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_both_pose_fields_must_be_finite_proper_rigid_transforms(self):
        for field in ('world_from_link', 'world_from_object'):
            for change in ('missing', 'shape', 'nan', 'boolean', 'homogeneous', 'scale', 'shear', 'reflection'):
                state, task = fixture(); pair = state['task_diagnostics']['geometry_quality']['native']['pairs'][0]
                if change == 'missing': pair.pop(field)
                elif change == 'shape': pair[field] = [[1.] * 4] * 3
                elif change == 'nan': pair[field][0][3] = math.nan
                elif change == 'boolean': pair[field][0][0] = True
                elif change == 'homogeneous': pair[field][3][0] = .1
                elif change == 'scale': pair[field][0][0] = 2.
                elif change == 'shear': pair[field][0][1] = .01
                else: pair[field][0][0] = -1.
                with self.subTest(field=field, change=change), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_allowed_limit_is_explicit_finite_pinned_and_at_most_two_mm(self):
        for location, value in (('task', None), ('task', 0.), ('task', .003), ('task', math.nan),
                                ('quality', None), ('quality', .001), ('quality', .003), ('quality', True)):
            state, task = fixture(); quality = state['task_diagnostics']['geometry_quality']
            if location == 'task': task['workflow']['success']['max_penetration_m'] = value
            else: quality['max_allowed_penetration_m'] = value
            with self.subTest(location=location, value=value), self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_penetration_and_history_cannot_hide_a_bad_tick(self):
        for field, value in (('penetration_m', 0.), ('penetration_m', -.001), ('penetration_m', math.nan),
                              ('max_observed_penetration_m', .0005), ('max_observed_penetration_m', .00201),
                              ('max_observed_penetration_m', math.nan)):
            state, task = fixture(); state['task_diagnostics']['geometry_quality'][field] = value
            with self.subTest(field=field, value=value), self.assertRaises(ValueError): validate_grasp_geometry(state, task)
        state, task = fixture(); quality = state['task_diagnostics']['geometry_quality']
        quality['native']['pairs'][0]['signed_distance_m'] = -.0155
        quality.update(penetration_m=.0155, max_observed_penetration_m=.0155, violation_latched=False, quality_valid=True)
        with self.assertRaises(ValueError): validate_grasp_geometry(state, task)
        state, task = fixture(); quality = state['task_diagnostics']['geometry_quality']
        quality.update(penetration_m=.0010000005, max_observed_penetration_m=.001)
        with self.assertRaises(ValueError): validate_grasp_geometry(state, task)

    def test_latched_or_non_boolean_quality_cannot_be_accepted(self):
        for field, values in (('violation_latched', (True, 0, 'false', None)),
                              ('quality_valid', (False, 1, 'true', None))):
            for value in values:
                state, task = fixture(); state['task_diagnostics']['geometry_quality'][field] = value
                with self.subTest(field=field, value=value), self.assertRaises(ValueError): validate_grasp_geometry(state, task)


if __name__ == '__main__': unittest.main()
