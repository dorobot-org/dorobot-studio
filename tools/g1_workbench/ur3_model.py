"""Pinned dual-UR3 arm qualification model, deliberately not a task adapter.

This 12-axis probe cannot collect a 14-axis episode or drive an unqualified
Robotiq linkage. The complete profile stays unavailable until physical gripper
and calibrated sensor gates pass. No assets are downloaded at runtime.
"""
from dataclasses import dataclass
import hashlib
import json
import math
from pathlib import Path
import xml.etree.ElementTree as ET

from prepare_ur3_assets import OUTPUT, ROOT, checked_file
from robot_profiles import UR3_ACTION_NAMES, UR3_ID


@dataclass(frozen=True)
class ArmProbeModel:
    profile: str
    path: Path
    document: object
    contract: dict
    digest: str
    controller: tuple
    base_height: float = .78
    base_mode: str = 'fixed'

    def arm(self, side):
        names = [name for name in UR3_ACTION_NAMES[:-2] if name.startswith(side+'_')]
        return names, side+'_tool0', [0., 0., 0.]


def arm_probe_model():
    """Load checked official arms; keep the complete 14-action profile gated."""
    record = json.loads((OUTPUT/'prepared.json').read_text(encoding='utf-8'))
    declaration = json.loads((ROOT/'data/robot_profiles/dual-ur3/sources.json').read_text(encoding='utf-8'))
    if record.get('source_revision') != declaration['revision']:
        raise ValueError('Prepared UR3 source revision differs from the pinned declaration')
    root = ET.fromstring(checked_file(OUTPUT/'dual_ur3_arms.urdf', record['urdf_sha256']))
    joints = [j for j in root.findall('joint') if j.get('type') != 'fixed']
    if [j.get('name') for j in joints] != list(UR3_ACTION_NAMES[:-2]):
        raise ValueError('UR3 arm probe requires the exact two six-axis chains')
    if any(j.find('mimic') is not None for j in joints):
        raise ValueError('The arm probe cannot certify a mimic gripper mechanism')
    assets = {}
    expected_meshes = {'meshes/'+part['filename']: part['sha256']
        for parts in record['converted'].values() for part in parts}
    expected_meshes.update({'meshes/ur3-collision-'+Path(item['path']).name: item['sha256']
        for item in declaration['files'] if item['path'].startswith('meshes/ur3/collision/')})
    for mesh in root.iter('mesh'):
        relative = mesh.get('filename')
        path = (OUTPUT/relative).resolve()
        if not path.is_relative_to((OUTPUT/'meshes').resolve()):
            raise ValueError('UR3 mesh escapes the prepared asset directory')
        if relative not in expected_meshes:
            raise ValueError('UR3 mesh has no pinned preparation provenance')
        assets[relative] = hashlib.sha256(checked_file(path,expected_meshes[relative])).hexdigest()
        mesh.set('filename', str(path))
    # The immutable source keeps its continuous wrist. The command contract
    # explicitly bounds turns to +/-2pi without inventing a hard physical stop.
    controller = []
    for joint in joints:
        name = joint.get('name'); limit = joint.find('limit')
        continuous = joint.get('type') == 'continuous'
        lower, upper = (-2*math.pi, 2*math.pi) if continuous else (float(limit.get('lower')), float(limit.get('upper')))
        part = name.removeprefix('left_').removeprefix('right_')
        home = {'shoulder_lift_joint': -math.pi/2, 'elbow_joint': math.pi/2, 'wrist_1_joint': -math.pi/2}.get(part, 0.)
        controller.append(dict(name=name, kp=120., kd=12., effort=float(limit.get('effort')),
            armature=.005, damping=.5, home=home, lower=lower, upper=upper, speed=.5))
    contract = dict(schema='dorobot.nexus-ur3-arm-probe.v1', robot_profile=UR3_ID,
        scope='12-axis arm physics probe only; no gripper, collection or training qualification',
        base_mode='fixed', source_revision=declaration['revision'],
        source_urdf_sha256=record['urdf_sha256'], assets=assets, controller=controller,
        action_names=list(UR3_ACTION_NAMES[:-2]), action_dimension=12,
        complete_profile_action_dimension=14, continuous_command_envelope_rad=[-2*math.pi, 2*math.pi],
        self_contacts='disabled; inter-arm collision qualification pending')
    digest = hashlib.sha256(json.dumps(contract, sort_keys=True, separators=(',', ':')).encode()).hexdigest()
    directory = ROOT/'tmp/ur3-qualification'/digest
    directory.mkdir(parents=True, exist_ok=True)
    path = directory/'dual_ur3_arm_probe.urdf'
    payload = ET.tostring(root, encoding='utf-8', xml_declaration=True)
    if not path.exists() or path.read_bytes() != payload:
        pending = path.with_suffix('.pending'); pending.write_bytes(payload); pending.replace(path)
    return ArmProbeModel('dual-ur3-arms-probe-v1', path, root, contract, digest, tuple(controller))
