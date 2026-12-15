"""CPU-only description of the unqualified, independently prepared Hand-E pair.

This is deliberately not registered in the manipulation runtime factory. Reading
or preparing assets does not grant load, control, capture or training readiness.
"""
from copy import deepcopy
import hashlib
import json
import math
from numbers import Real
from pathlib import Path
import xml.etree.ElementTree as ET

ROOT=Path(__file__).resolve().parents[2]
PROFILE_ID='dual-ur3-hande-3cam-candidate-v1'
CACHE=ROOT/'.cache/robot-profiles/dual-ur3-hand-e'
SIDES=('left','right')
ROLES=('shoulder_pan','shoulder_lift','elbow','wrist_1','wrist_2','wrist_3')
ARMS={s:tuple(f'{s}_{role}_joint' for role in ROLES) for s in SIDES}
SLIDERS={s:tuple(f'{s}_{finger}_finger_joint' for finger in SIDES) for s in SIDES}
ACTION_NAMES=ARMS['left']+ARMS['right']+('left_opening_m','right_opening_m')
PHYSICAL_NAMES=ARMS['left']+ARMS['right']+SLIDERS['left']+SLIDERS['right']
CAMERAS={'head':'external_optical','left_wrist':'left_wrist_optical','right_wrist':'right_wrist_optical'}
READINESS={key:False for key in ('available','runtime','capture','training','automatic_teacher','hardware_fit')}


def canonical(value):return json.dumps(value,sort_keys=True,separators=(',',':'),allow_nan=False).encode()
def sha(data):return hashlib.sha256(data).hexdigest()


def safe_file(directory,name):
    directory=Path(directory).resolve(strict=True)
    relative=Path(name)
    if relative.is_absolute() or '..' in relative.parts or '\\' in name or ':' in name:raise ValueError('Candidate asset path escapes its directory')
    path=directory/relative
    if not path.resolve(strict=True).is_relative_to(directory):raise ValueError('Candidate asset path escapes its directory')
    for node in (path,*path.parents):
        if node==directory:break
        if node.is_symlink() or node.is_junction():raise ValueError('Candidate assets cannot use linked paths')
    return path


def validate_prepared(directory):
    directory=Path(directory).resolve(strict=True)
    raw=safe_file(directory,'assembly.json').read_bytes();record=json.loads(raw)
    if record.get('schema')!='dorobot.dual-ur3-hand-e-assets.v1' or record.get('profile_id')!=PROFILE_ID:
        raise ValueError('Unknown Hand-E candidate asset contract')
    if record.get('qualified') is not False or record.get('readiness')!=READINESS:
        raise ValueError('Asset preparation cannot grant Hand-E runtime readiness')
    contract=record['contract']
    if (contract.get('schema')!='dorobot.dual-ur3-hand-e-candidate.v1' or contract.get('profile_id')!=PROFILE_ID
            or contract.get('action_names')!=list(ACTION_NAMES) or contract.get('action_units')!=['rad']*12+['m']*2
            or contract.get('state_dimension')!=14 or contract.get('physical_state_dimension')!=16
            or contract.get('physical_state_names')!=list(PHYSICAL_NAMES) or contract.get('physical_state_units')!=['rad']*12+['m']*4
            or contract.get('qualified') is not False or contract.get('readiness')!=record['readiness']
            or contract.get('sensor_sampling')!=record['sensor_sampling']
            or set(record['sensor_sampling'])!=set(CAMERAS)
            or any(record['sensor_sampling'][n].get('link')!=link for n,link in CAMERAS.items())
            or contract.get('physics_identity',{}).get('status')!='unqualified'
            or contract.get('physics_identity',{}).get('production_recipe') is not None):
        raise ValueError('Hand-E candidate action/state/camera/readiness contract differs')
    for key,part in [('controller_sha256',contract['controller']),('camera_calibration_sha256',record['sensor_sampling'])]:
        if contract.get(key)!=sha(canonical(part)):raise ValueError('Hand-E candidate component identity differs')
    for name,digest in record['files'].items():
        if not isinstance(digest,str) or sha(safe_file(directory,name).read_bytes())!=digest:
            raise ValueError('Hand-E candidate file checksum differs: '+name)
    if record['urdf_sha256']!=record['files'].get('dual_ur3_hand_e.urdf'):
        raise ValueError('Hand-E candidate URDF identity differs')
    return record,sha(raw)


class HandECandidateModel:
    profile=PROFILE_ID
    action_names=ACTION_NAMES
    physical_names=PHYSICAL_NAMES
    base_mode='fixed'
    qualified=False

    def __init__(self,directory=None):
        expected=None
        if directory is None:
            pointer=json.loads((CACHE/'current.json').read_text(encoding='utf-8'))
            identity=pointer['assembly_sha256']
            if not isinstance(identity,str) or len(identity)!=64 or any(c not in '0123456789abcdef' for c in identity):
                raise ValueError('Invalid Hand-E candidate assembly pointer')
            directory=CACHE/identity
            expected=identity
        self.asset_root=Path(directory).resolve(strict=True)
        self.assembly,self.assembly_sha256=validate_prepared(self.asset_root)
        if expected is not None and self.assembly_sha256!=expected:raise ValueError('Hand-E candidate pointer checksum differs')
        self.portable_urdf=safe_file(self.asset_root,'dual_ur3_hand_e.urdf')
        self.document=ET.parse(self.portable_urdf).getroot()
        movable=[j for j in self.document.findall('joint') if j.get('type')!='fixed']
        if tuple(j.get('name') for j in movable)!=PHYSICAL_NAMES or any(j.find('mimic') is not None for j in movable):
            raise ValueError('Expected twelve arm joints and four independent Hand-E slides')
        self._bounds={}
        for joint in movable:
            limit=joint.find('limit');name=joint.get('name')
            bound=(-2*math.pi,2*math.pi) if joint.get('type')=='continuous' else tuple(float(limit.get(k)) for k in ('lower','upper'))
            if len(bound)!=2 or not all(math.isfinite(v) for v in bound) or bound[0]>=bound[1]:raise ValueError('Invalid candidate joint limits')
            self._bounds[name]=bound
        self.sensor_sampling=deepcopy(self.assembly['sensor_sampling'])
        self.contract=deepcopy(self.assembly['contract'])
        self.digest=sha(canonical(self.contract))
        self.robot_assets={'robot_urdf':self.portable_urdf,'robot_mesh_root':self.asset_root}

    def action_bounds(self):return tuple(self._bounds[n] for n in ACTION_NAMES[:12])+((0.,.05),(0.,.05))

    def arm(self,side):
        self._side(side)
        return dict(joint_names=ARMS[side],device_tcp_link=side+'_device_tcp',contact_link=side+'_task_contact',
                    local_point=(0.,0.,0.),jaw_closing_axis_in_contact_frame=(0.,1.,0.))

    @staticmethod
    def _side(side):
        if side not in SIDES:raise ValueError('Unknown Hand-E arm')

    def gripper_joint_names(self,side):self._side(side);return SLIDERS[side]

    @staticmethod
    def _finite(value):
        if isinstance(value,bool) or not isinstance(value,Real) or not math.isfinite(value):
            raise ValueError('Expected a finite numeric candidate coordinate')
        return float(value)

    def joint_targets_from_width(self,side,width):
        self._side(side);width=self._finite(width)
        if not 0<=width<=.05:raise ValueError('Hand-E net opening must be within 0..0.050 metres')
        return dict.fromkeys(SLIDERS[side],(.05-width)/2)

    def width_from_joint_state(self,side,measured):
        self._side(side)
        try:left,right=(self._finite(measured[n]) for n in SLIDERS[side])
        except KeyError:raise ValueError('Both measured Hand-E slides are required') from None
        return .05-left-right

    def targets(self,action):
        try:action=list(action)
        except TypeError:raise ValueError('Expected exactly fourteen Hand-E absolute targets') from None
        if len(action)!=14:raise ValueError('Expected exactly fourteen Hand-E absolute targets')
        values=[self._finite(v) for v in action]
        if any(not lo<=v<=hi for v,(lo,hi) in zip(values,self.action_bounds(),strict=True)):
            raise ValueError('Hand-E candidate action is outside its bounds')
        result=dict(zip(ACTION_NAMES[:12],values[:12],strict=True))
        for side,width in zip(SIDES,values[12:],strict=True):result.update(self.joint_targets_from_width(side,width))
        return result

    def observe(self,measured):
        if set(measured)!=set(PHYSICAL_NAMES):raise ValueError('Require all sixteen named physical coordinates')
        positions={n:self._finite(measured[n]) for n in PHYSICAL_NAMES}
        fingers={}
        for side in SIDES:
            left,right=(positions[n] for n in SLIDERS[side])
            fingers[side]=dict(left_slider_m=left,right_slider_m=right,opening_m=.05-left-right,
                differential_m=left-right,opening_midpoint_x_m=(left-right)/2)
        return dict(state=[positions[n] for n in ACTION_NAMES[:12]]+[fingers[s]['opening_m'] for s in SIDES],
                    physical_positions=[positions[n] for n in PHYSICAL_NAMES],measured_sliders=fingers)
