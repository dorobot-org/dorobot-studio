"""Real workshop scene identity, navigation clearance and lighting contracts."""
import unittest
import numpy as np
from environment_catalog import load_environment,environment_contract
from environment_runtime import object_matrix,shape_matrix
from presentation_lighting import workshop_lighting
from presentation_scene import RENDER_FROM_WORLD
from presentation_materials import material_channels,surface_parameters
from scene_profiles import observation_contract,RGBD_V3_SENSOR_PROFILE


class WorkshopLighting(unittest.TestCase):
    def setUp(self):
        self.old=load_environment();self.room=load_environment('workshop-four-stations-realistic')

    def test_new_room_keeps_original_tasks_and_physical_manipulation_setup(self):
        self.assertNotEqual(environment_contract(self.room),environment_contract(self.old))
        self.assertEqual(self.room['stations'],self.old['stations'])
        old={o['id']:o for o in self.old['objects']};new={o['id']:o for o in self.room['objects']}
        for identifier,item in old.items():
            if item['motion']=='dynamic' or item['semantic']=='worktable':
                for key in ('position','rpy','colliders','mass_kg'):
                    self.assertEqual(item.get(key),new[identifier].get(key),(identifier,key))
        self.assertFalse(any(o['semantic'] in ('navigation-marking','light-fixture') for o in self.room['objects']))

    def test_architecture_has_window_openings_and_real_obstacle_colliders(self):
        objects={o['id']:o for o in self.room['objects']}
        for identifier in ('storage-cabinet-left','storage-cabinet-right','equipment-rack','rear-service-door','window-pane-left','window-pane-right'):
            self.assertTrue(objects[identifier]['colliders'],identifier)
        wall=objects['wall-back']
        for x in (-3.5,3.5):
            point=np.array([x,0,1.85])
            for shape in wall['colliders']:
                self.assertFalse(np.all(np.abs(point-np.asarray(shape['position']))<np.asarray(shape['size'])/2))

    def test_central_walkway_stays_clear_of_new_obstacles(self):
        old_ids={o['id'] for o in self.old['objects']}
        for item in self.room['objects']:
            if item['id'] in old_ids:continue
            for shape in item['colliders']:
                half=(np.asarray(shape['size'])/2 if shape['kind']=='box' else
                      np.array([shape['radius'],shape['radius'],shape['length']/2]))
                corners=np.array([[x,y,z,1] for x in [-half[0],half[0]] for y in [-half[1],half[1]] for z in [-half[2],half[2]]])
                local=np.eye(4);local[:3,3]=shape['position']
                world=(object_matrix(item)@local@corners.T).T[:,:3]
                low,high=world.min(axis=0),world.max(axis=0)
                overlap=np.all(high>[-1.,-5.,0.]) and np.all(low<[1.,5.,1.7])
                self.assertFalse(overlap,item['id'])

    def test_lights_follow_real_diffusers_and_fit_shadow_atlas(self):
        rotation=RENDER_FROM_WORLD[:3,:3];profiles=workshop_lighting(self.room,rotation)
        objects={o['id']:o for o in self.room['objects']}
        for profile in profiles.values():
            self.assertLessEqual(len(profile['lights']),8)
            cost=sum((4 if light['kind']=='directional' else 1) for light in profile['lights'] if light['shadows'])
            self.assertLessEqual(cost,8)
        for station,light in zip(self.room['stations'],profiles['day']['lights'][2:]):
            source=np.asarray(objects['task-diffuser-'+station['id']]['position'])-[0,0,.02]
            np.testing.assert_allclose(light['position'],rotation@source)
            self.assertTrue(light['shadows'])
            self.assertLess(light['direction'][1],0.)
        self.assertIsNone(workshop_lighting(self.old,rotation))

    def test_coated_surfaces_do_not_inherit_scanned_stains(self):
        for key in ('wall','concrete'):
            self.assertEqual(material_channels(key),('normal',))
            surface=surface_parameters(key)
            self.assertEqual(surface['metallic'],0.)
            self.assertLess(surface['normal_strength'],.1)

    def test_nearbench_has_soft_presentation_lighting_without_sensor_revision_change(self):
        environment=load_environment('g1-nearbench-blocks')
        profiles=workshop_lighting(environment,RENDER_FROM_WORLD[:3,:3])
        for profile in profiles.values():
            casters=[light for light in profile['lights'] if light['shadows']]
            self.assertEqual(len(casters),1)
            self.assertEqual(casters[0]['kind'],'directional')
            self.assertLess(casters[0]['direction'][1],0.)
            self.assertGreater(profile['shadow_softness'],1.)
            self.assertLessEqual(profile['shadow_softness'],2.)
            self.assertEqual(profile['ssao_radius_m'],.06)
        for profile in workshop_lighting(self.room,RENDER_FROM_WORLD[:3,:3]).values():
            self.assertNotIn('ssao_radius_m',profile) # Native default stays 0.18 m.
        self.assertGreater(profiles['day']['environment'],profiles['night']['environment'])
        self.assertNotEqual(profiles['day']['background'],profiles['night']['background'])
        self.assertEqual(profiles,workshop_lighting(
            load_environment('dual-ur3-hande-fixed-bench-25mm-v1'),RENDER_FROM_WORLD[:3,:3]))
        self.assertEqual(observation_contract(RGBD_V3_SENSOR_PROFILE)['visual_revision'],
                         '77bdcb8f40a1d47b5e5dbdf8e80e150f587de45c6824b1c227e93853dde51b79')


if __name__=='__main__':unittest.main()
