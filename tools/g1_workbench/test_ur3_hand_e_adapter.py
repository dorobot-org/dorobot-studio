"""CPU mapper/config fixtures against prepared 9bfd assets; no native process."""
from copy import deepcopy
from dataclasses import replace
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

import numpy as np

from environment_catalog import load_environment
from environment_runtime import object_matrix
from spatial import wxyz_from_rotation
from ur3_hand_e_model import HandECandidateModel,PROFILE_ID,PHYSICAL_NAMES,ACTION_NAMES,SLIDERS,CAMERAS,READINESS,canonical
from ur3_hand_e_adapter import (HandECandidateAdapter,CandidateNativeConfig,MODEL_SHA256,ASSEMBLY_SHA256,
    ARM_LINKS,FINGER_ROLES,ROLES,BITS,contact_group)


def fixture_environment():
    value=load_environment('flat');value['id']='hande-adapter-cpu-fixture'
    def item(name,position,size,*,moving=False,collision=True):
        shape=dict(kind='box',position=[0.,0.,0.],rpy=[0.,0.,0.],size=size)
        return dict(id=name,semantic=name,motion='dynamic' if moving else 'fixed',position=position,rpy=[0.,0.,0.],
            visuals=[dict(shape,color='#707c88')],colliders=[dict(shape,friction=.8,restitution=0.)] if collision else [],
            **({'mass_kg':.015} if moving else {}))
    value['objects']=[item('bench-top',[.245,0,.7525],[.34,.42,.055]),item('block-under-test',[.245,0,.7925],[.025]*3,moving=True),
        item('left-base-stand',[0,.3,.39],[.1,.1,.78]),item('right-base-stand',[0,-.3,.39],[.1,.1,.78]),
        item('sensor-post',[.9,0,.54],[.025,.025,1.08]),item('sensor-boom',[.882,0,1.081],[.042,.018,.012]),
        item('visual-marker',[.2,0,.7801],[.035,.035,.0002],collision=False)]
    roles={n:'environment' for n in ('bench-top','block-under-test')}
    roles.update({'left-base-stand':'left_mount','right-base-stand':'right_mount','sensor-post':'camera_support','sensor-boom':'camera_support'})
    return value,roles


class HandEAdapterContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        location=os.environ.get('NEXUS_HAND_E_ASSET_DIR')
        try:cls.model=HandECandidateModel(location)
        except FileNotFoundError:raise unittest.SkipTest('Prepare the independent Hand-E assets, or set NEXUS_HAND_E_ASSET_DIR')
        cls.adapter=HandECandidateAdapter(cls.model)

    def setUp(self):
        self.environment,self.roles=fixture_environment();self.home=[0.]*12+[.05,.035]
        self.config=self.adapter.build_config(self.home,self.environment,self.roles,backend='webgpu')
        # A deliberate native import permutation, including finger interleaving.
        order=PHYSICAL_NAMES[8:]+PHYSICAL_NAMES[:8]
        self.info=dict(names=list(order),link_names=list(reversed(self.adapter.links)),engine=dict(timestep=.0025,id='dimforge.nexus',implementation='rust-native'),
            robot_contract=dict(profile=PROFILE_ID,joint_names=list(PHYSICAL_NAMES)))
        self.binding=self.adapter.bind(self.info,self.config)

    def raw(self):
        q=self.model.targets(self.home);v={n:index*.01 for index,n in enumerate(PHYSICAL_NAMES)}
        q[SLIDERS['left'][0]]=-9e-6;q[SLIDERS['left'][1]]=0.
        v[SLIDERS['left'][0]]=.002;v[SLIDERS['left'][1]]=-.003
        poses={name:self.adapter.kinematics.forward(q,name)[0] for name in self.binding.link_names}
        return dict(sequence=7,time=.14,positions=[q[n] for n in self.binding.names],velocities=[v[n] for n in self.binding.names],
            commanded=[self.model.targets(self.home)[n] for n in self.binding.names],motor_targets=[self.model.targets(self.home)[n] for n in self.binding.names],
            link_positions=[poses[n][:3,3].tolist() for n in self.binding.link_names],
            link_quaternions=[wxyz_from_rotation(poses[n][:3,:3]).tolist() for n in self.binding.link_names],
            objects={o['id']:object_matrix(o).tolist() for o in self.environment['objects']})

    def test_config_is_detached_fixed_world_and_unqualified_without_physics_binding(self):
        value=self.config.to_dict();init=value['native_init']
        self.assertEqual(value['readiness'],READINESS);self.assertFalse(value['qualified']);self.assertIsNone(value['physics_identity'])
        self.assertEqual(init['base_mode'],'fixed');self.assertEqual(init['base_height'],.78)
        self.assertEqual([row['name'] for row in init['controller']],list(PHYSICAL_NAMES))
        self.assertEqual(init['robot_contract']['profile'],PROFILE_ID)
        self.assertEqual(value['scene_contract'],dict(implicit_floor=False,physical_object_ids=sorted(self.roles)))
        value['native_init']['controller'][0]['kp']=0.
        self.assertNotEqual(self.config.native_init['controller'][0]['kp'],0.)
        self.assertEqual(self.adapter.camera_contract['head']['display_role'],'external/environment')
        self.assertEqual(self.adapter.camera_contract['head']['link'],'external_optical')

    def test_fourteen_commands_and_rates_map_to_actual_native_order(self):
        action=[.01*index for index in range(12)]+[.02,.04]
        expected=self.model.targets(action)
        result=self.adapter.motor_targets(action,self.binding,source_model_sha256=MODEL_SHA256)
        self.assertEqual(result,tuple(expected[n] for n in self.binding.names))
        torque={n:index*.01 for index,n in enumerate(PHYSICAL_NAMES)}
        slew=self.adapter.slew_args(action,[.5]*12+[.04,.06],self.binding,source_model_sha256=MODEL_SHA256,dt=.02,physical_torque=torque)
        self.assertEqual(slew['torque'],[torque[n] for n in self.binding.names])
        rates=dict(zip(self.binding.names,slew['rates']))
        self.assertEqual([rates[n] for n in SLIDERS['left']],[.02,.02]);self.assertEqual([rates[n] for n in SLIDERS['right']],[.03,.03])
        self.assertEqual(len(slew['targets']),16)

    def test_explicit_physics_hook_uses_core_requirement_and_checks_actual_echo(self):
        from physics_contract import physics_contract,CONTACT_VARIANT
        from native_collision_build import required_physics_build
        identity=physics_contract('fixed',variant=CONTACT_VARIANT)
        config=self.adapter.build_config(self.home,self.environment,self.roles,backend='webgpu',physics_identity=identity)
        payload=config.native_init
        self.assertEqual(payload['physics_build'],required_physics_build())
        self.assertEqual(payload['robot_contract']['contact_profile_id'],payload['contact_profile']['id'])
        info=deepcopy(self.info);info['engine']['physics_build']=required_physics_build()
        info['robot_contract']=deepcopy(payload['robot_contract']);info['contact_profile']=deepcopy(payload['contact_profile'])
        binding=self.adapter.bind(info,config);self.assertEqual(binding.names,self.binding.names)
        for change in ('physics','pin','mapping'):
            bad=deepcopy(info)
            if change=='physics':bad['engine'].pop('physics_build')
            elif change=='pin':bad['robot_contract']['contact_profile_id']='foreign-profile'
            else:bad['contact_profile']['groups_by_link']['left_hand_e_base'][0]['filter']=0
            with self.subTest(change=change),self.assertRaises(ValueError):self.adapter.bind(bad,config)
        self.assertFalse(any(config.to_dict()['readiness'].values()))

    def test_none_keeps_metadata_default_and_wrong_numerical_contract_is_rejected(self):
        from physics_contract import physics_contract,CONTACT_VARIANT
        self.assertNotIn('physics_build',self.config.native_init)
        self.assertNotIn('contact_profile_id',self.config.native_init['robot_contract'])
        for identity in (physics_contract(),physics_contract(legacy=True),{'variant':CONTACT_VARIANT}):
            with self.assertRaises(ValueError):self.adapter.build_config(self.home,self.environment,self.roles,backend='webgpu',physics_identity=identity)
        with self.assertRaises(ValueError):self.adapter.build_config(self.home,self.environment,self.roles,backend='webgpu',physics_identity=physics_contract(variant=CONTACT_VARIANT),timestep=.005)

    def test_sparse_environment_filters_reference_only_installed_memberships(self):
        environment=deepcopy(self.environment);absent={'left-base-stand','right-base-stand','sensor-post','sensor-boom'}
        environment['objects']=[item for item in environment['objects'] if item['id'] not in absent]
        profile=self.adapter.contact_profile(environment,{key:value for key,value in self.roles.items() if key not in absent})
        groups=[group for rows in profile['groups_by_link'].values() for group in rows]+list(profile['groups_by_object'].values())
        present=0
        for group in groups:present|=group['membership']
        for group in groups:self.assertEqual(group['filter']&~present,0)

    @unittest.skipUnless(os.environ.get('NEXUS_HAND_E_IMPORT_RECEIPT'),'Optional real CPU shared-importer receipt')
    def test_real_cpu_importer_null_object_names_and_actual_masks_roundtrip(self):
        from physics_contract import physics_contract,CONTACT_VARIANT
        actual=json.loads(Path(os.environ['NEXUS_HAND_E_IMPORT_RECEIPT']).read_text(encoding='utf-8'))
        config=self.adapter.build_config(self.home,self.environment,self.roles,backend='webgpu',physics_identity=physics_contract(variant=CONTACT_VARIANT))
        profile=config.native_init['contact_profile']
        self.assertEqual(actual['contact_profile'],profile)
        expected={name:[[group['membership'],group['filter']] for group in rows] for name,rows in profile['groups_by_link'].items()}
        expected.update({name:[[group['membership'],group['filter']]] for name,group in profile['groups_by_object'].items()})
        self.assertEqual(actual['actual_membership_filter'],expected)
        # Shared importer has real layout/build/group data, but no GPU init
        # engine/timing object. Keep those surrounding fields explicit fixtures.
        info=deepcopy(self.info);info.update(names=actual['joint_names'],link_names=actual['link_names'],
            robot_contract=actual['robot_contract'],contact_profile=actual['contact_profile'])
        info['engine']['physics_build']=actual['physics_build']
        self.adapter.bind(info,config)

    def test_measured_negative_slide_and_asymmetry_are_preserved_without_clipping(self):
        raw=self.raw();before=deepcopy(raw);state=self.adapter.decode_snapshot(raw,self.binding)
        left=state['raw_fingers']['left']
        self.assertEqual(left['positions_m'],[-9e-6,0.]);self.assertEqual(left['velocities_m_s'],[.002,-.003])
        self.assertAlmostEqual(left['opening_m'],.050009);self.assertAlmostEqual(left['midpoint_offset_x_m'],-4.5e-6)
        self.assertAlmostEqual(left['opening_velocity_m_s'],.001);self.assertAlmostEqual(left['midpoint_velocity_x_m_s'],.0025)
        self.assertEqual(state['joint_limit_excursions'][SLIDERS['left'][0]]['below_lower'],9e-6)
        self.assertGreater(state['proprioception'][-2],.05);self.assertEqual(len(state['proprioception']),14)
        self.assertEqual(len(state['joint_positions']),16);self.assertEqual(raw,before)
        with self.assertRaises(ValueError):self.adapter.motor_targets([0.]*12+[.050009,.05],self.binding,source_model_sha256=MODEL_SHA256)

    def test_closed_overshoot_stays_negative_in_measured_opening(self):
        raw=self.raw();named=dict(zip(self.binding.names,raw['positions']))
        named[SLIDERS['left'][0]]=.02501;named[SLIDERS['left'][1]]=.02502
        raw['positions']=[named[n] for n in self.binding.names]
        state=self.adapter.decode_snapshot(raw,self.binding)
        self.assertAlmostEqual(state['raw_fingers']['left']['opening_m'],-.00003)

    def test_same_tick_optical_and_ee_poses_use_actual_native_link_records(self):
        raw=self.raw();state=self.adapter.decode_snapshot(raw,self.binding)
        q=dict(zip(self.binding.names,raw['positions']));fk=self.adapter.kinematic_frames(q)
        for key in CAMERAS:np.testing.assert_allclose(state['world_from_optical'][key],fk['world_from_optical'][key],atol=1e-12,rtol=0)
        index=self.binding.link_names.index(CAMERAS['head']);raw['link_positions'][index][0]+=.1
        shifted=self.adapter.decode_snapshot(raw,self.binding)
        self.assertAlmostEqual(shifted['world_from_optical']['head'][0][3]-fk['world_from_optical']['head'][0][3],.1)
        self.assertEqual((shifted['sequence'],shifted['sim_time']),(7,.14))
        self.assertIn('same-snapshot',shifted['pose_origin']);self.assertIn('unqualified',shifted['pose_origin'])

    def test_contact_masks_match_independent_pairwise_engineering_truth_table(self):
        disabled=set()
        def exclude(a,b):disabled.add((a,b));disabled.add((b,a))
        for side in ('left','right'):
            local=[role for role in ROLES if role[0]==side]
            for role in local:exclude(role,role)
            chain=[(side,part) for part in (*ARM_LINKS,'housing')]
            for a,b in zip(chain,chain[1:]):exclude(a,b)
            exclude((side,'mount'),(side,'base_link_inertia'))
            fingers=[(side,part) for part in FINGER_ROLES]
            for role in fingers:exclude((side,'housing'),role)
            for a in fingers:
                for b in fingers:
                    if {a[1],b[1]}!={'left_upright','right_upright'}:exclude(a,b)
        for a in ('camera','camera_support'):
            for b in ('camera','camera_support'):exclude(('cell',a),('cell',b))
        for a in ROLES:
            ga=contact_group(a);self.assertEqual(ga['membership'].bit_count(),1);self.assertLess(ga['filter'],2**32)
            for b in ROLES:
                gb=contact_group(b);actual=bool(ga['membership']&gb['filter']) and bool(gb['membership']&ga['filter'])
                self.assertEqual(actual,(a,b) not in disabled,(a,b))

    def test_contact_rows_cover_real_colliders_and_only_environment_rigid_bodies(self):
        profile=self.config.native_init['contact_profile']
        links={link.get('name'):link for link in self.model.document.findall('link') if link.findall('collision')}
        self.assertEqual(set(profile['groups_by_link']),set(links))
        for name,link in links.items():
            self.assertEqual([row['collision_name'] for row in profile['groups_by_link'][name]],[c.get('name') for c in link.findall('collision')])
        self.assertEqual(set(profile['groups_by_object']),set(self.roles));self.assertNotIn('visual-marker',profile['groups_by_object'])
        self.assertTrue(all(group['collision_name'] is None for group in profile['groups_by_object'].values()))
        for bad in ({},dict(self.roles,**{'visual-marker':'environment'})):
            with self.assertRaises(ValueError):self.adapter.contact_profile(self.environment,bad)
        bad=dict(self.roles);bad['block-under-test']='left_mount'
        with self.assertRaisesRegex(ValueError,'fixed'):self.adapter.contact_profile(self.environment,bad)

    def test_wrong_model_controller_or_native_layout_is_rejected(self):
        other=deepcopy(self.model);other.digest='f'*64
        with self.assertRaisesRegex(ValueError,'exact'):HandECandidateAdapter(other)
        with self.assertRaisesRegex(ValueError,'model'):self.adapter.motor_targets(self.home,self.binding,source_model_sha256='f'*64)
        with self.assertRaisesRegex(ValueError,'model'):self.adapter.decode_snapshot(self.raw(),replace(self.binding,model_sha256='f'*64))
        for field,value in [('names',list(PHYSICAL_NAMES[:-1])),('link_names',list(self.adapter.links[:-1])),('model_sha256','f'*64),('engine',dict(id='another-engine',implementation='rust-native',timestep=.0025))]:
            info=deepcopy(self.info);info[field]=value
            with self.subTest(field=field),self.assertRaises(ValueError):self.adapter.bind(info,self.config)
        data=self.config.to_dict();data['native_init']['controller'][0]['kp']=1.
        with self.assertRaisesRegex(ValueError,'controller'):self.adapter.bind(self.info,CandidateNativeConfig(canonical(data)))

    def test_invalid_numeric_state_action_rate_period_or_pose_never_gets_filled(self):
        for action in ([0.]*12,[0.]*16,[True]+[0.]*13,[float('nan')]+[0.]*13):
            with self.subTest(action=action),self.assertRaises(ValueError):self.adapter.motor_targets(action,self.binding,source_model_sha256=MODEL_SHA256)
        for field,value in [('positions',[0.]*15),('positions',[10**1000]+[0.]*15),('velocities',[float('inf')]*16),('sequence',True),('time',float('nan')),('link_positions',None)]:
            raw=self.raw();raw[field]=value
            with self.subTest(field=field),self.assertRaises(ValueError):self.adapter.decode_snapshot(raw,self.binding)
        raw=self.raw();raw['link_quaternions'][0]=[2.,0,0,0]
        with self.assertRaisesRegex(ValueError,'quaternion'):self.adapter.decode_snapshot(raw,self.binding)
        raw=self.raw();raw['objects'].pop('bench-top')
        with self.assertRaisesRegex(ValueError,'environment'):self.adapter.decode_snapshot(raw,self.binding)
        for rate,dt in (([0.]*14,.02),([.1]*14,.0201)):
            with self.assertRaises(ValueError):self.adapter.slew_args(self.home,rate,self.binding,source_model_sha256=MODEL_SHA256,dt=dt)


class ColdImports(unittest.TestCase):
    def test_adapter_import_never_imports_physics_renderer_training_or_cad(self):
        code="import sys;sys.path.insert(0,sys.argv[1]);import ur3_hand_e_adapter;assert not {'native_simulation','native_sensor','render_nexus','torch','mujoco','lerobot','scipy','xacro','trimesh','collada'}&set(sys.modules)"
        result=subprocess.run([sys.executable,'-I','-c',code,str(Path(__file__).parent)],capture_output=True,text=True)
        self.assertEqual(result.returncode,0,result.stderr)


if __name__=='__main__':unittest.main()
