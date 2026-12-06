"""CPU configuration/mapping for the independently identified Hand-E candidate.

No session, factory, physics step, camera capture or readiness transition occurs
here. The contact-profile extension needs a separately selected/qualified core.
"""
from copy import deepcopy
from dataclasses import dataclass
import json
import math
from numbers import Real
from typing import Any,Mapping,Sequence,TypedDict,NotRequired
import xml.etree.ElementTree as ET

import numpy as np

from environment_catalog import validate_environment_document,environment_contract,normalize_solver_params
from kinematics import URDFKinematics
from spatial import transform,rotation_from_wxyz
from ur3_hand_e_model import (PROFILE_ID,ACTION_NAMES,PHYSICAL_NAMES,SLIDERS,
                             CAMERAS,READINESS,canonical,sha,validate_prepared)

MODEL_SHA256='9bfd9965b82cf7ac8d12a6ff21dbac4a916c78dc7315265c6af66619b6cc422a'
ASSEMBLY_SHA256='6654a0400cf91d867af97fd83e861b7a01cf136d8b3cd2197c77314bb61eea94'
URDF_SHA256='edbec5c0e60ab745bcdb38fb45cdd7ecd5df8bc344892b10dcaeb2e0cec28cfe'
CONTACT_ID='dual-ur3-hande-9bfd-fixed-bench-contact.candidate.v1'
ARM_LINKS=('base_link_inertia','shoulder_link','upper_arm_link','forearm_link','wrist_1_link','wrist_2_link','wrist_3_link')
HOUSING_LINKS=('coupler','hand_e_base','camera_body','camera_bracket','camera_standoff')
FINGER_ROLES=('left_rack','left_upright','right_rack','right_upright')
ROLES=tuple((side,part) for side in ('left','right') for part in (*ARM_LINKS,'housing',*FINGER_ROLES,'mount'))+(
    ('cell','environment'),('cell','camera'),('cell','camera_support'))
BITS={role:1<<index for index,role in enumerate(ROLES)}
ENVIRONMENT_ROLES={'environment':('cell','environment'),'left_mount':('left','mount'),
                   'right_mount':('right','mount'),'camera_support':('cell','camera_support')}


class ContactGroup(TypedDict):
    membership:int
    filter:int


class ColliderGroup(ContactGroup):
    collision_name:str|None


class ContactProfile(TypedDict):
    id:str
    groups_by_link:dict[str,list[ColliderGroup]]
    groups_by_object:dict[str,ColliderGroup]
    support_links:dict[str,Any]


class NativeInit(TypedDict):
    urdf_path:str
    base_mode:str
    base_height:float
    timestep:float
    backend:str
    deterministic:bool
    solver_params:dict[str,Any]|None
    environment:dict[str,Any]
    controller:list[dict[str,Any]]
    robot_contract:dict[str,Any]
    contact_profile:ContactProfile
    physics_build:NotRequired[dict[str,str]]


def selected_physics_build(identity):
    """No default selection: full numerical identity and narrow build agree."""
    if identity is None:return None
    from physics_contract import physics_contract,CONTACT_VARIANT
    from native_collision_build import required_physics_build
    expected=physics_contract('fixed',variant=CONTACT_VARIANT)
    if identity!=expected:raise ValueError('Hand-E requires the explicit selected contact physics contract')
    build=required_physics_build()
    if (build.get('variant')!=CONTACT_VARIANT
            or build.get('collision_patch_sha256')!=expected['engine']['collision_patch_sha256']):
        raise ValueError('Numerical contract and compiled-build requirement disagree')
    return build


@dataclass(frozen=True)
class CandidateNativeConfig:
    """Detached JSON bytes prevent later mutation of a frozen configuration."""
    payload:bytes

    def to_dict(self):
        value=json.loads(self.payload)
        if (not isinstance(value,dict) or value.get('schema')!='dorobot.ur3-hand-e-native-config.candidate.v1'
                or not {'identity','native_init','readiness','qualified','environment_contact_roles','physics_identity','scene_contract'}<=value.keys()
                or not isinstance(value['identity'],dict) or not isinstance(value['native_init'],dict)):
            raise ValueError('Unknown Hand-E candidate configuration')
        return value

    @property
    def native_init(self)->NativeInit:return self.to_dict()['native_init']

    @property
    def digest(self):
        value=self.to_dict();value['native_init'].pop('urdf_path')
        return sha(canonical(value))


@dataclass(frozen=True)
class NativeBinding:
    model_sha256:str
    assembly_sha256:str
    config_sha256:str
    names:tuple[str,...]
    link_names:tuple[str,...]
    object_names:tuple[str,...]
    timestep:float


def finite(value,label='coordinate'):
    if isinstance(value,bool) or not isinstance(value,Real):
        raise ValueError('Expected finite numeric '+label)
    try:number=float(value)
    except (ValueError,OverflowError):raise ValueError('Expected finite numeric '+label) from None
    if not math.isfinite(number):raise ValueError('Expected finite numeric '+label)
    return number


def vector(values,count,label):
    try:values=tuple(values)
    except TypeError:raise ValueError(f'{label} requires {count} finite values') from None
    if len(values)!=count:raise ValueError(f'{label} requires exactly {count} values')
    return tuple(finite(value,label) for value in values)


def roles_may_collide(a,b):
    """Fixed-bench engineering truth table; physical qualification is separate."""
    if a not in BITS or b not in BITS:raise ValueError('Unknown Hand-E contact role')
    side,part=a;other,opart=b
    if side!=other:return True
    if side=='cell':
        if {part,opart}<={'camera','camera_support'}:return False
        return True
    if part==opart:return False
    if 'mount' in (part,opart):return 'base_link_inertia' not in (part,opart)
    chain=(*ARM_LINKS,'housing')
    if part in chain and opart in chain:return abs(chain.index(part)-chain.index(opart))>1
    if 'housing' in (part,opart):return False
    if part in ARM_LINKS or opart in ARM_LINKS:return True
    return {part,opart}=={'left_upright','right_upright'}


def contact_group(role):
    return dict(membership=BITS[role],filter=sum(BITS[other] for other in ROLES if roles_may_collide(role,other)))


class HandECandidateAdapter:
    def __init__(self,model):
        if (getattr(model,'profile',None)!=PROFILE_ID or getattr(model,'digest',None)!=MODEL_SHA256
                or getattr(model,'assembly_sha256',None)!=ASSEMBLY_SHA256
                or sha(canonical(model.contract))!=MODEL_SHA256):
            raise ValueError('Adapter requires the exact independently prepared Hand-E model/assembly')
        raw=model.portable_urdf.read_bytes()
        if sha(raw)!=URDF_SHA256:raise ValueError('Hand-E kinematic asset identity differs')
        self.model=deepcopy(model);self.document=ET.fromstring(raw);self.contract=deepcopy(model.contract)
        self.kinematics=URDFKinematics(self.document)
        self.links=tuple(link.get('name') for link in self.document.findall('link'))
        if self.kinematics.root!='simulation_world':raise ValueError('Hand-E requires its fixed world root')
        for side in ('left','right'):
            mount=self.kinematics.parents[side+'_base_link']
            if mount['parent']!='simulation_world' or mount['kind']!='fixed':raise ValueError('Expected two fixed robot branches on the common world')
        self.bounds={entry['name']:tuple(entry['bounds']) for entry in self.contract['controller']['coordinates']}
        self.camera_contract={name:dict(deepcopy(spec),logical_key=name,
            display_role='external/environment' if name=='head' else name.replace('_','-'),
            calibration_origin='synthetic ideal; acquisition unqualified') for name,spec in model.sensor_sampling.items()}
        self.collider_roles=self._robot_roles()

    def _assert_assets_current(self):
        record,digest=validate_prepared(self.model.asset_root)
        if digest!=ASSEMBLY_SHA256 or sha(canonical(record['contract']))!=MODEL_SHA256:
            raise ValueError('Hand-E asset source changed after configuration selection')

    def _robot_roles(self):
        roles={}
        for link in self.document.findall('link'):
            name=link.get('name');rows=[]
            for collision in link.findall('collision'):
                if name=='external_camera_body':role=('cell','camera')
                else:
                    side,part=name.split('_',1)
                    if side not in ('left','right'):raise ValueError('Unknown robot collider side')
                    if part in ARM_LINKS:role=(side,part)
                    elif part in HOUSING_LINKS:role=(side,'housing')
                    elif part in ('left_finger','right_finger'):
                        mesh=collision.find('geometry/mesh')
                        filename=mesh.get('filename') if mesh is not None else ''
                        candidates=[kind for kind in ('rack','upright') if filename.startswith(f'meshes/hande-{part}-{kind}-')]
                        if len(candidates)!=1 or collision.get('name')!=filename.removeprefix('meshes/'):
                            raise ValueError('Finger collider differs from its actual BSD mesh partition')
                        role=(side,part.split('_')[0]+'_'+candidates[0])
                    else:raise ValueError('Unclassified actual Hand-E collider: '+name)
                rows.append((collision.get('name'),role))
            if rows:roles[name]=tuple(rows)
        return roles

    def contact_profile(self,environment,environment_roles:Mapping[str,str])->ContactProfile:
        physical={item['id']:item for item in environment['objects'] if item['colliders']}
        if set(environment_roles)!=set(physical):raise ValueError('Contact roles must cover exactly the actual environment rigid bodies')
        objects={}
        for name,item in physical.items():
            label=environment_roles[name]
            if label not in ENVIRONMENT_ROLES:raise ValueError('Unknown environment contact role')
            if label!='environment' and item['motion']!='fixed':raise ValueError('Mount/camera-support contact roles require fixed bodies')
            objects[name]=dict(collision_name=None,**contact_group(ENVIRONMENT_ROLES[label]))
        result=dict(id=CONTACT_ID,groups_by_link={name:[dict(collision_name=collision,**contact_group(role)) for collision,role in rows]
                    for name,rows in self.collider_roles.items()},groups_by_object=objects,support_links={})
        groups=[g for rows in result['groups_by_link'].values() for g in rows]+list(objects.values())
        present=0
        for group in groups:present|=group['membership']
        for group in groups:group['filter']&=present
        return result

    def build_config(self,home_action:Sequence[float],environment:Mapping[str,Any],environment_roles:Mapping[str,str],*,
                     backend:str,timestep:float=.0025,solver_params:Mapping[str,Any]|None=None,
                     physics_identity:Mapping[str,Any]|None=None)->CandidateNativeConfig:
        self._assert_assets_current()
        if backend not in ('webgpu','metal'):raise ValueError('Expected an explicit native backend')
        timestep=finite(timestep,'physics timestep')
        if not .0001<=timestep<=.02:raise ValueError('Invalid candidate physics timestep')
        env=validate_environment_document(deepcopy(environment));home=self.model.targets(vector(home_action,14,'home action'))
        controllers=[]
        for entry in self.contract['controller']['coordinates']:
            p=entry['parameters'];lo,hi=entry['bounds']
            controllers.append(dict(name=entry['name'],kp=p['kp'],kd=p['kd'],effort=entry['effort'],armature=p['armature'],damping=p['damping'],
                                    home=home[entry['name']],lower=lo,upper=hi))
        contact=self.contact_profile(env,environment_roles)
        heights=[float(self.kinematics.parents[s+'_base_link']['origin'][2,3]) for s in ('left','right')]
        if heights[0]!=heights[1] or not 0<heights[0]<3:raise ValueError('Unexpected fixed mount heights')
        parameters=None if solver_params is None else normalize_solver_params(solver_params)
        scene_parameters=env.get('physics',{}).get('solver_params')
        if parameters is not None and scene_parameters is not None and parameters!=scene_parameters:raise ValueError('Explicit solver parameters differ from frozen environment')
        if parameters is None:parameters=scene_parameters
        build=selected_physics_build(physics_identity)
        if physics_identity is not None and timestep!=physics_identity['timestep']:
            raise ValueError('Selected numerical physics timestep differs from candidate init')
        payload:NativeInit=dict(urdf_path=str(self.model.portable_urdf),base_mode='fixed',base_height=heights[0],timestep=timestep,
            backend=backend,deterministic=True,solver_params=parameters,environment=env,
            controller=controllers,robot_contract=dict(profile=PROFILE_ID,joint_names=list(PHYSICAL_NAMES)),contact_profile=contact)
        if build is not None:
            payload['physics_build']=build
            payload['robot_contract']['contact_profile_id']=contact['id']
        identity=dict(profile_id=PROFILE_ID,model_sha256=MODEL_SHA256,assembly_sha256=ASSEMBLY_SHA256,urdf_sha256=URDF_SHA256,
            controller_sha256=self.contract['controller_sha256'],camera_calibration_sha256=self.contract['camera_calibration_sha256'],
            contact_profile_sha256=sha(canonical(contact)),environment_contract=environment_contract(env))
        return CandidateNativeConfig(canonical(dict(schema='dorobot.ur3-hand-e-native-config.candidate.v1',identity=identity,native_init=payload,environment_contact_roles=dict(environment_roles),
            physics_identity=None if physics_identity is None else dict(physics_identity),qualified=False,readiness=READINESS,
            scene_contract=dict(implicit_floor=False,physical_object_ids=sorted(environment_roles)),
            topology='Two fixed UR3 branches on simulation_world; no dynamic floating bases',
            required_core_extension='Explicit contact_profile; production variant binding and physical qualification pending')))

    def bind(self,info:Mapping[str,Any],config:CandidateNativeConfig)->NativeBinding:
        self._assert_assets_current()
        if (not isinstance(info,Mapping) or not {'names','link_names','robot_contract','engine'}<=info.keys()
                or not isinstance(info['engine'],Mapping)):raise ValueError('Missing native model/layout information')
        if info['engine'].get('id')!='dimforge.nexus' or info['engine'].get('implementation')!='rust-native':
            raise ValueError('Expected the explicit native Nexus producer')
        if info.get('model_sha256',MODEL_SHA256)!=MODEL_SHA256 or info.get('assembly_sha256',ASSEMBLY_SHA256)!=ASSEMBLY_SHA256:
            raise ValueError('Native model identity differs')
        data=config.to_dict();identity=data['identity']
        expected=dict(profile_id=PROFILE_ID,model_sha256=MODEL_SHA256,assembly_sha256=ASSEMBLY_SHA256,urdf_sha256=URDF_SHA256,
                      controller_sha256=self.contract['controller_sha256'],camera_calibration_sha256=self.contract['camera_calibration_sha256'])
        payload=data['native_init']
        build=selected_physics_build(data['physics_identity'])
        robot=dict(profile=PROFILE_ID,joint_names=list(PHYSICAL_NAMES))
        if build is not None:robot['contact_profile_id']=payload['contact_profile']['id']
        if (any(identity.get(key)!=value for key,value in expected.items()) or data.get('qualified') is not False or data.get('readiness')!=READINESS
                or payload.get('urdf_path')!=str(self.model.portable_urdf) or payload.get('base_mode')!='fixed'
                or payload.get('robot_contract')!=robot or payload.get('physics_build')!=build
                or payload.get('contact_profile')!=self.contact_profile(payload['environment'],data['environment_contact_roles'])
                or data.get('scene_contract')!=dict(implicit_floor=False,physical_object_ids=sorted(data['environment_contact_roles']))
                or identity.get('contact_profile_sha256')!=sha(canonical(payload['contact_profile']))
                or identity.get('environment_contract')!=environment_contract(payload['environment'])):
            raise ValueError('Native configuration belongs to another model/environment/contact contract')
        rows=payload['controller']
        if [row.get('name') for row in rows]!=list(PHYSICAL_NAMES):raise ValueError('Native controller joint order differs')
        for row,entry in zip(rows,self.contract['controller']['coordinates'],strict=True):
            p=entry['parameters'];lo,hi=entry['bounds']
            expected_row=dict(name=entry['name'],kp=p['kp'],kd=p['kd'],effort=entry['effort'],armature=p['armature'],damping=p['damping'],lower=lo,upper=hi)
            if set(row)!=set(expected_row)|{'home'} or any(row[k]!=v for k,v in expected_row.items()) or not lo<=finite(row['home'],'controller home')<=hi:
                raise ValueError('Native controller gains/limits differ from the frozen candidate')
        names=tuple(info['names']);links=tuple(info['link_names']);declared=info.get('robot_contract') or {}
        if info['engine'].get('physics_build')!=build:raise ValueError('Compiled native physics build echo differs')
        if build is not None:
            if declared.get('contact_profile_id')!=payload['contact_profile']['id']:raise ValueError('Native robot contact profile pin differs')
            if info.get('contact_profile')!=payload['contact_profile']:raise ValueError('Installed native collider mapping differs')
        if (len(names)!=16 or set(names)!=set(PHYSICAL_NAMES) or len(set(names))!=len(names)
                or declared.get('profile')!=PROFILE_ID or set(declared.get('joint_names',[]))!=set(PHYSICAL_NAMES)
                or declared.get('contact_profile_id')!=robot.get('contact_profile_id')
                or len(declared.get('joint_names',[]))!=16):raise ValueError('Native robot joint layout/profile differs')
        if len(links)!=len(self.links) or set(links)!=set(self.links):raise ValueError('Native link/camera layout differs')
        timestep=finite(info['engine']['timestep'],'native timestep')
        if not math.isclose(timestep,data['native_init']['timestep'],rel_tol=0,abs_tol=1e-12):raise ValueError('Native timestep differs from frozen configuration')
        return NativeBinding(MODEL_SHA256,ASSEMBLY_SHA256,config.digest,names,links,
                             tuple(item['id'] for item in data['native_init']['environment']['objects']),timestep)

    def _check_binding(self,binding):
        if binding.model_sha256!=MODEL_SHA256 or binding.assembly_sha256!=ASSEMBLY_SHA256:
            raise ValueError('Snapshot/action binding belongs to another model')
        if len(binding.names)!=16 or set(binding.names)!=set(PHYSICAL_NAMES):raise ValueError('Invalid native joint binding')
        if len(binding.link_names)!=len(self.links) or set(binding.link_names)!=set(self.links):raise ValueError('Invalid native link binding')

    def motor_targets(self,action,binding:NativeBinding,*,source_model_sha256:str):
        self._check_binding(binding)
        if source_model_sha256!=MODEL_SHA256:raise ValueError('Policy action model differs from Hand-E candidate')
        named=self.model.targets(vector(action,14,'policy action'))
        return tuple(named[name] for name in binding.names)

    def slew_args(self,action,policy_rates,binding:NativeBinding,*,source_model_sha256:str,dt:float,
                  physical_torque:Mapping[str,float]|None=None):
        targets=self.motor_targets(action,binding,source_model_sha256=source_model_sha256)
        rates=vector(policy_rates,14,'policy rates')
        if min(rates)<=0:raise ValueError('Native slew rates must be positive')
        named_rates=dict(zip(ACTION_NAMES[:12],rates[:12],strict=True))
        for side,rate in zip(('left','right'),rates[12:],strict=True):named_rates.update(dict.fromkeys(SLIDERS[side],rate/2))
        torque=dict.fromkeys(PHYSICAL_NAMES,0.) if physical_torque is None else dict(physical_torque)
        if set(torque)!=set(PHYSICAL_NAMES):raise ValueError('Feedforward requires sixteen explicit physical-joint torques/forces')
        dt=finite(dt,'control period');steps=round(dt/binding.timestep)
        if not 1<=steps<=400 or abs(steps*binding.timestep-dt)>1e-8:raise ValueError('Control period must be a bounded multiple of the physics timestep')
        return dict(targets=list(targets),rates=[named_rates[n] for n in binding.names],torque=[finite(torque[n],'physical torque/force') for n in binding.names],dt=dt)

    def kinematic_frames(self,measured:Mapping[str,float]):
        if set(measured)!=set(PHYSICAL_NAMES):raise ValueError('FK requires all sixteen measured coordinates')
        values={name:finite(measured[name]) for name in PHYSICAL_NAMES}
        frames={name:self.kinematics.forward(values,name)[0].tolist() for name in
                (*CAMERAS.values(),*(side+suffix for side in ('left','right') for suffix in ('_device_tcp','_task_contact')))}
        return dict(origin='synthetic URDF FK from supplied measured scalars; not camera acquisition',
            world_from_optical={key:frames[link] for key,link in CAMERAS.items()},
            end_effectors={side:dict(device_tcp=frames[side+'_device_tcp'],task_contact=frames[side+'_task_contact']) for side in ('left','right')})

    def decode_snapshot(self,raw:Mapping[str,Any],binding:NativeBinding):
        self._check_binding(binding)
        required={'sequence','time','positions','velocities','commanded','motor_targets','link_positions','link_quaternions','objects'}
        if not isinstance(raw,Mapping) or not required<=raw.keys():raise ValueError('Missing native snapshot fields')
        if raw.get('model_sha256',MODEL_SHA256)!=MODEL_SHA256:raise ValueError('Snapshot model identity differs')
        if type(raw['sequence']) is not int or raw['sequence']<0:raise ValueError('Invalid native sequence')
        time=finite(raw['time'],'native time')
        if time<0:raise ValueError('Invalid native time')
        q=vector(raw['positions'],16,'native measured positions');v=vector(raw['velocities'],16,'native measured velocities')
        position=dict(zip(binding.names,q,strict=True));velocity=dict(zip(binding.names,v,strict=True))
        commanded=vector(raw['commanded'],16,'native commanded positions');motors=vector(raw['motor_targets'],16,'native motor targets')
        fingers={}
        for side in ('left','right'):
            names=SLIDERS[side];left,right=(position[n] for n in names);lv,rv=(velocity[n] for n in names)
            fingers[side]=dict(joint_names=list(names),positions_m=[left,right],velocities_m_s=[lv,rv],opening_m=.05-left-right,
                opening_velocity_m_s=-lv-rv,midpoint_offset_x_m=(left-right)/2,midpoint_velocity_x_m_s=(lv-rv)/2)
        try:translations=tuple(raw['link_positions']);rotations=tuple(raw['link_quaternions'])
        except TypeError:raise ValueError('Native measured link pose layout differs') from None
        if len(translations)!=len(binding.link_names) or len(rotations)!=len(binding.link_names):raise ValueError('Native measured link pose layout differs')
        poses={}
        for name,p,r in zip(binding.link_names,translations,rotations,strict=True):
            p=vector(p,3,'native link translation');r=vector(r,4,'native wxyz quaternion')
            if abs(math.sqrt(sum(x*x for x in r))-1)>1e-3:raise ValueError('Invalid measured link quaternion')
            poses[name]=transform(p,rotation_from_wxyz(r)).tolist()
        excursions={name:dict(below_lower=max(lo-position[name],0.),above_upper=max(position[name]-hi,0.)) for name,(lo,hi) in self.bounds.items()}
        if not isinstance(raw['objects'],Mapping) or set(raw['objects'])!=set(binding.object_names):raise ValueError('Native environment object layout differs')
        objects={}
        for name,pose in raw['objects'].items():
            rows=tuple(pose)
            if len(rows)!=4:raise ValueError('Invalid native environment rigid pose')
            matrix=np.array([vector(row,4,'native object pose') for row in rows])
            if (matrix.shape!=(4,4) or not np.isfinite(matrix).all() or not np.allclose(matrix[3],[0,0,0,1],atol=1e-8,rtol=0)
                    or not np.allclose(matrix[:3,:3].T@matrix[:3,:3],np.eye(3),atol=1e-5,rtol=0)
                    or not np.isclose(np.linalg.det(matrix[:3,:3]),1.,atol=1e-5,rtol=0)):
                raise ValueError('Invalid native environment rigid pose')
            objects[name]=matrix.tolist()
        return dict(model_sha256=MODEL_SHA256,assembly_sha256=ASSEMBLY_SHA256,native_config_sha256=binding.config_sha256,
            identity_origin='Verified CPU asset/config binding; optional native digest echo checked when supplied',sequence=raw['sequence'],sim_time=time,
            action_names=list(ACTION_NAMES),proprioception=[position[n] for n in ACTION_NAMES[:12]]+[fingers[s]['opening_m'] for s in ('left','right')],
            proprioceptive_velocity=[velocity[n] for n in ACTION_NAMES[:12]]+[fingers[s]['opening_velocity_m_s'] for s in ('left','right')],
            joint_names=list(binding.names),joint_positions=list(q),joint_velocities=list(v),commanded_positions=list(commanded),motor_targets=list(motors),
            raw_fingers=fingers,joint_limit_excursions=excursions,link_names=list(binding.link_names),
            link_positions=deepcopy(raw['link_positions']),link_quaternions=deepcopy(raw['link_quaternions']),world_from_links=poses,world_from_objects=objects,
            world_from_optical={key:poses[link] for key,link in CAMERAS.items()},camera_contract=deepcopy(self.camera_contract),
            end_effectors={side:dict(device_tcp=poses[side+'_device_tcp'],task_contact=poses[side+'_task_contact']) for side in ('left','right')},
            pose_origin='native same-snapshot link readback; RGB-D acquisition remains unqualified',qualified=False,readiness=deepcopy(READINESS))
