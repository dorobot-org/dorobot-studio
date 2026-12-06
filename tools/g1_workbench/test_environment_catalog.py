"""Finite document/geometry checks; these do not claim solver task validation."""
from copy import deepcopy
import json
import math
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from assets import ROOT
import environment_catalog as catalog

from environment_catalog import (environment_contract, list_environments,
    load_environment, normalize_environment_contract, validate_environment_document,
    retain_environment_definition,normalize_recorded_environment_contract,load_retained_environment_definition)


class EnvironmentCatalogTests(unittest.TestCase):
    def test_contract_cache_keeps_the_installed_catalog_warm_and_returns_copies(self):
        catalog._catalog_contract.cache_clear()
        self.addCleanup(catalog._catalog_contract.cache_clear)
        with patch.object(catalog,'load_environment',wraps=catalog.load_environment) as load:
            first={key:catalog.catalog_contract(key) for key in catalog.CATALOG_IDS}
            self.assertEqual(load.call_count,len(catalog.CATALOG_IDS))
            for key in catalog.CATALOG_IDS:
                self.assertEqual(catalog.catalog_contract(key),first[key])
            self.assertEqual(load.call_count,len(catalog.CATALOG_IDS))
        first['flat']['version']=999
        self.assertNotEqual(catalog.catalog_contract('flat')['version'],999)
        self.assertIsInstance(catalog._catalog_contract('flat','builtin',0,0),tuple)

    def test_contract_cache_revalidates_when_the_scene_file_signature_changes(self):
        scratch=ROOT/'tmp/tests/environment-cache';scratch.mkdir(parents=True,exist_ok=True)
        document=load_environment('g1-nearbench-blocks')
        catalog._catalog_contract.cache_clear()
        self.addCleanup(catalog._catalog_contract.cache_clear)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            directory=Path(temporary);path=directory/'g1-nearbench-blocks.json'
            path.write_text(json.dumps(document),encoding='utf-8')
            with patch.object(catalog,'SCENE_DIRECTORY',directory), \
                 patch.object(catalog,'load_environment',wraps=catalog.load_environment) as load:
                before=catalog.catalog_contract(document['id']);stamp=path.stat()
                document['version']+=1
                path.write_text(json.dumps(document),encoding='utf-8')
                os.utime(path,ns=(stamp.st_atime_ns,stamp.st_mtime_ns+1_000_000))
                after=catalog.catalog_contract(document['id'])
                self.assertEqual(after,environment_contract(document))
                self.assertNotEqual(before,after)
                self.assertEqual(catalog.catalog_contract(document['id']),after)
                self.assertEqual(load.call_count,2)

    def test_verified_historical_definition_lists_without_becoming_current_live_scene(self):
        scratch=ROOT/'tmp/vla-improvement/history-tests';scratch.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root=Path(temporary);old=load_environment('g1-nearbench-blocks');old['version']+=100
            contract=retain_environment_definition(old,root)
            with self.assertRaisesRegex(ValueError,'catalog definition'):
                normalize_environment_contract(contract)
            self.assertEqual(normalize_recorded_environment_contract(contract,root),contract)
            self.assertEqual(environment_contract(load_retained_environment_definition(contract,root)),contract)
            path=root/'environment-definitions'/(contract['sha256']+'.json')
            damaged=json.loads(path.read_text(encoding='utf-8'));damaged['version']+=1
            path.write_text(json.dumps(damaged),encoding='utf-8')
            with self.assertRaises(ValueError):normalize_recorded_environment_contract(contract,root)
            with self.assertRaisesRegex(ValueError,'changed'):retain_environment_definition(old,root)

    def setUp(self):
        self.room = load_environment()

    def test_catalog_and_defensive_copies(self):
        self.assertEqual([item['id'] for item in list_environments()], ['workshop-four-stations-realistic','workshop-four-stations','g1-nearbench-blocks',catalog.UR3_HAND_E_BLOCKS,'workcell-garment-safe-v2','workcell-screw-safe-v2','workcell-weighing-safe-v2','workcell-garment','workcell-screw','workcell-weighing','flat'])
        self.assertEqual(load_environment('flat')['objects'], [])
        self.assertEqual(self.room['title']['zh-CN'], '四工位室内实验室')
        self.assertTrue(all('?' not in item['title']['zh-CN'] for item in self.room['stations']))
        self.room['objects'][0]['position'][0] = 999
        self.assertEqual(load_environment()['objects'][0]['position'][0], 0)

    def test_contract_is_stable_across_key_order_and_json_round_trip(self):
        expected = environment_contract(self.room)
        reversed_keys = dict(reversed(list(self.room.items())))
        self.assertEqual(expected, environment_contract(reversed_keys))
        self.assertEqual(expected, environment_contract(json.loads(json.dumps(self.room))))
        self.room['objects'][-1]['visuals'][0]['color'] = '#010203'
        self.assertNotEqual(expected, environment_contract(self.room))

    def test_solver_overrides_are_scene_hashed_and_do_not_appear_on_legacy_scenes(self):
        scene=load_environment('g1-nearbench-blocks');self.assertEqual(scene['version'],2)
        self.assertEqual(scene['physics']['solver_params']['contact_natural_frequency'],120.)
        changed=deepcopy(scene);changed['physics']['solver_params']['contact_recycle_distance']=.001
        self.assertNotEqual(environment_contract(scene),environment_contract(changed))
        self.assertNotIn('physics',load_environment('flat'));self.assertNotIn('physics',self.room)
        for value in ({'internal_pgs_iterations':0},{'contact_natural_frequency':True},{'unknown':1}):
            changed=deepcopy(scene);changed['physics']['solver_params']=value
            with self.assertRaises(ValueError):validate_environment_document(changed)

    def test_contract_checks_catalog_hash_and_imported_definition(self):
        contract = environment_contract(self.room)
        self.assertEqual(normalize_environment_contract(contract), contract)
        contract['sha256'] = '0' * 64
        with self.assertRaises(ValueError): normalize_environment_contract(contract)
        self.assertEqual(normalize_environment_contract(None), environment_contract(load_environment('flat')))
        imported = deepcopy(self.room)
        imported['id'] = 'imported-room'
        contract = environment_contract(imported)
        self.assertEqual(normalize_environment_contract(contract, document=imported), contract)
        imported['title']['en'] = 'Changed definition'
        with self.assertRaises(ValueError): normalize_environment_contract(contract, document=imported)
        # An unknown-ID contract without a definition guarantees syntax only.
        self.assertEqual(normalize_environment_contract(contract), contract)
        # A supplied custom definition cannot shadow a shipped catalog identity.
        changed = deepcopy(self.room)
        changed['title']['en'] = 'Shadowed catalog entry'
        with self.assertRaises(ValueError):
            normalize_environment_contract(environment_contract(changed))
        with self.assertRaises(ValueError):
            normalize_environment_contract(environment_contract(changed), document=changed)

    def test_rejects_paths_and_malformed_contracts(self):
        for identifier in ('../flat', 'workshop-four-stations.json', '', 'Flat'):
            with self.subTest(identifier=identifier), self.assertRaises(ValueError): load_environment(identifier)
        contract = environment_contract(self.room)
        for patch in ({'version': True}, {'sha256': 'a' * 63}, {'extra': 1}, {'id': '../room'}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                normalize_environment_contract(dict(contract, **patch))

    def test_real_floor_and_four_table_clearance(self):
        objects = {item['id']: item for item in self.room['objects']}
        floor = objects['room-floor']
        self.assertEqual(floor['semantic'], 'floor')
        self.assertAlmostEqual(floor['position'][2] + floor['colliders'][0]['size'][2]/2, 0)
        self.assertEqual(len(self.room['stations']), 4)
        for station in self.room['stations']:
            table = objects[station['table_id']]
            self.assertEqual(table['semantic'], 'worktable')
            top = table['colliders'][0]
            self.assertEqual(top['size'][:2], [1.6, .8])
            self.assertAlmostEqual(table['position'][2] + top['position'][2] + top['size'][2]/2, .74)
            # The robot origin and a 0.25m-radius base at each goal clear all tables.
            for point in ([0, 0, 0], station['navigation_goal']['position']):
                for other in self.room['stations']:
                    center = objects[other['table_id']]['position']
                    dx = max(abs(point[0]-center[0])-.8, 0)
                    dy = max(abs(point[1]-center[1])-.4, 0)
                    self.assertGreater(math.hypot(dx, dy), .25)
            expected = math.pi/2 if table['position'][1] > 0 else -math.pi/2
            self.assertAlmostEqual(station['navigation_goal']['yaw'], expected)

    def test_dynamic_props_have_positive_mass_and_real_collision(self):
        moving = [item for item in self.room['objects'] if item['motion'] == 'dynamic']
        self.assertEqual(len(moving), 7)
        for item in moving:
            self.assertGreater(item['mass_kg'], 0)
            self.assertTrue(item['colliders'])
            self.assertTrue(all(shape['kind'] != 'mesh' for shape in item['colliders']))
        cylinder = next(item for item in moving if item['id'] == 'block-cylinder')
        shape = cylinder['colliders'][0]
        self.assertEqual(shape['rpy'], [0, 0, 0])
        self.assertAlmostEqual(cylinder['position'][2]-shape['length']/2, .74)

    def test_task_limitations_are_declared_and_shirt_is_static(self):
        stations = {item['id']: item for item in self.room['stations']}
        for identifier, feature in [('cloth', 'cloth-solver'), ('screw', 'thread-and-torque'), ('scale', 'powder-and-weighing')]:
            self.assertEqual(stations[identifier]['capabilities'][feature]['status'], 'not_integrated')
        self.assertTrue(all(item['capabilities']['task-controller']['status'] == 'not_integrated'
                            for item in stations.values()))
        shirt = next(item for item in self.room['objects'] if item['id'] == 'shirt-reference')
        self.assertEqual(shirt['motion'], 'fixed')
        self.assertEqual(shirt['colliders'], [])
        self.assertEqual(shirt['visuals'][0]['kind'], 'mesh')
        self.assertEqual(len(shirt['visuals'][0]['triangles']), len(shirt['visuals'][0]['vertices'])-2)

    def test_dynamic_props_start_over_their_supporting_table(self):
        def rotation(rpy):
            r, p, y = rpy
            cr, sr, cp, sp, cy, sy = math.cos(r), math.sin(r), math.cos(p), math.sin(p), math.cos(y), math.sin(y)
            return [[cy*cp, cy*sp*sr-sy*cr, cy*sp*cr+sy*sr],
                    [sy*cp, sy*sp*sr+cy*cr, sy*sp*cr-cy*sr], [-sp, cp*sr, cp*cr]]
        objects = {item['id']: item for item in self.room['objects']}
        for item in objects.values():
            if item['motion'] != 'dynamic': continue
            table = objects['table-' + ('blocks' if item['id'].startswith('block-') else
                                       'screw' if item['id'] == 'screwdriver' else 'scale')]
            body_rotation = rotation(item['rpy'])
            for shape in item['colliders']:
                half = ([v/2 for v in shape['size']] if shape['kind'] == 'box' else
                        [shape['radius']]*3 if shape['kind'] == 'sphere' else
                        [shape['radius'], shape['radius'], shape['length']/2])
                local_rotation = rotation(shape['rpy'])
                for x in [-half[0], half[0]]:
                    for y in [-half[1], half[1]]:
                        for z in [-half[2], half[2]]:
                            local = [sum(a*b for a,b in zip(row, [x,y,z])) + offset
                                     for row, offset in zip(local_rotation, shape['position'])]
                            world = [sum(a*b for a,b in zip(row, local)) + offset
                                     for row, offset in zip(body_rotation, item['position'])]
                            self.assertLessEqual(abs(world[0]-table['position'][0]), .8+1e-9, item['id'])
                            self.assertLessEqual(abs(world[1]-table['position'][1]), .4+1e-9, item['id'])
                            self.assertGreaterEqual(world[2], .74-1e-9, item['id'])

    def test_rejects_nonfinite_data_duplicate_ids_and_bad_geometry(self):
        for change in (
                lambda d: d['overview'].update(distance=float('nan')),
                lambda d: d['objects'][0]['position'].__setitem__(0, float('inf')),
                lambda d: d['objects'][1].update(id=d['objects'][0]['id']),
                lambda d: d['objects'][0]['colliders'][0]['size'].__setitem__(0, -1),
                lambda d: d['stations'][0].update(table_id='missing-table'),
                lambda d: d['stations'][0]['navigation_goal']['position'].__setitem__(2, 1),
                lambda d: d['objects'][0]['colliders'][0].update(color='#ffffff')):
            doc = deepcopy(self.room)
            change(doc)
            with self.assertRaises(ValueError): validate_environment_document(doc)

    def test_rejects_dynamic_mesh_and_invalid_triangles(self):
        for moving, triangle in [(True, [0,1,2]), (False, [0,0,1]), (False, [0,1,999])]:
            doc = deepcopy(self.room)
            shirt = next(item for item in doc['objects'] if item['id'] == 'shirt-reference')
            if moving:
                shirt.update(motion='dynamic', mass_kg=.1)
                shirt['colliders'] = [dict(shirt['visuals'][0])]
                shirt['colliders'][0].pop('color')
            shirt['visuals'][0]['triangles'][0] = triangle
            with self.assertRaises(ValueError): validate_environment_document(doc)


if __name__ == '__main__':
    unittest.main()
