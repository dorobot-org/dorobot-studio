"""Load and validate the custom 23-axis model for finite qualification and replay."""
from dataclasses import dataclass
from functools import cached_property
import hashlib
import json
from pathlib import Path
import re

import numpy as np

from nexus_model import BASE_HEIGHT, controller_recipe, home_position, mesh_path, scene_document, write_scene
from robot_profiles import G1_23_ACTION_NAMES, G1_23_ID

ROOT = Path(__file__).resolve().parents[2]
CACHE = ROOT / '.cache/robot-profiles/g1-23dof-custom'
SOURCE = ROOT / 'data/robot_profiles/g1-23dof'


@dataclass(frozen=True)
class CustomDex1Model:
    profile: str
    path: Path
    document: object
    contract: dict
    digest: str
    controller: tuple
    asset_root: Path
    portable_urdf: Path
    assembly: dict
    action_names: tuple = G1_23_ACTION_NAMES
    base_height: float = BASE_HEIGHT
    base_mode: str = 'fixed'

    def arm(self, side):
        return [n for n in self.action_names[:-2] if n.startswith(side + '_')], side + '_grasp_tcp', [0., 0., 0.]

    def width(self, q1, q2):
        return self.assembly['aperture']['zero_slide_gap_m'] + float(q1) + float(q2)

    def slide(self, width):
        aperture = self.assembly['aperture']
        lo, hi = aperture['width_bounds_m']
        if not np.isfinite(width) or not lo <= width <= hi:
            raise ValueError(f'Gripper aperture outside [{lo}, {hi}] m')
        return (float(width) - aperture['zero_slide_gap_m']) / 2

    def action_bounds(self):
        bounds = {c['name']: (c['lower'], c['upper']) for c in self.controller}
        return tuple(bounds[n] for n in self.action_names[:-2]) + (tuple(self.assembly['aperture']['width_bounds_m']),) * 2

    @cached_property
    def sensor_sampling(self):
        """Portable calibration and the precise pixel sampling used by the renderer."""
        from render_nexus import CameraProjection

        projections = {}
        for name, spec in self.assembly['cameras'].items():
            projection = CameraProjection.calibrated(spec['width'], spec['height'], spec['intrinsics'])
            projections[name] = projection.info()
        contract = dict(
            schema='dorobot.custom-23-sensor-sampling.v1',
            cameras=projections,
            pixel_convention='Top-left origin; integer indices have centers at (u+0.5,v+0.5).',
            depth_ray='Optical Z at the nearest native pixel center; RGB is bilinearly remapped.',
            near_far_m={name: [spec['near'], spec['far']] for name, spec in self.assembly['cameras'].items()},
        )
        payload = json.dumps(contract, sort_keys=True, separators=(',', ':')).encode()
        contract['sha256'] = hashlib.sha256(payload).hexdigest()
        return contract


def custom_model():
    """No CAD, download, rendering or service start. Source and derived bytes are checked."""
    identifier = json.loads((CACHE / 'current.json').read_text(encoding='utf-8'))['assembly_sha256']
    if not isinstance(identifier, str) or not re.fullmatch('[0-9a-f]{64}', identifier):
        raise ValueError('Invalid prepared custom assembly identity')
    directory = (CACHE / identifier).resolve()
    if not directory.is_relative_to(CACHE.resolve()):
        raise ValueError('Custom model directory escapes cache')
    record_bytes = mesh_path('assembly.json', directory).read_bytes()
    if hashlib.sha256(record_bytes).hexdigest() != identifier:
        raise ValueError('Prepared custom assembly manifest changed')
    record = json.loads(record_bytes)
    design_bytes = (SOURCE / 'custom-dex1.json').read_bytes().replace(b'\r\n', b'\n')
    design = json.loads(design_bytes)
    body = json.loads((SOURCE / 'sources.json').read_bytes())
    if (record['body_sha256'] != body['body_sha256'] or record['identity'] != design['identity'] or
            record['design_sha256'] != hashlib.sha256(design_bytes).hexdigest()):
        raise ValueError('Prepared custom assembly differs from the declared sources')
    for name, expected in record['files'].items():
        if hashlib.sha256(mesh_path(name, directory).read_bytes()).hexdigest() != expected:
            raise ValueError(f'Changed custom simulation asset: {name}')
    portable = mesh_path(record['urdf'], directory)
    document = scene_document(urdf_path=portable)
    required = {m.get('filename') for m in document.iter('mesh')} | {record['urdf']}
    if not required <= record['files'].keys():
        raise ValueError('Custom robot references an undeclared mesh or URDF')
    controller = []
    ready = {}
    for side, sign in [('left', 1), ('right', -1)]:
        arm_names = [n for n in G1_23_ACTION_NAMES[:-2] if n.startswith(side + '_')]
        ready.update(zip(arm_names, np.array(design['ready_left_arm_rad']) * [1, sign, sign, 1, sign], strict=True))
        for i in (1, 2):
            ready[f'{side}_dex1_finger_joint_{i}'] = (design['ready_aperture_m'] - record['aperture']['zero_slide_gap_m']) / 2
    for j in document.findall('joint'):
        if j.get('type') == 'fixed':
            continue
        name = j.get('name')
        lim = j.find('limit')
        settings = controller_recipe(name)
        speed = min(settings['speed'], float(lim.get('velocity')))
        effort = min(settings['effort'], float(lim.get('effort')))
        controller.append(dict(settings, name=name, home=float(ready.get(name, home_position(name))), speed=speed, effort=effort,
            lower=float(lim.get('lower')), upper=float(lim.get('upper'))))
    expected = body['body_joint_names'] + [f'{s}_dex1_finger_joint_{i}' for s in ('left','right') for i in (1,2)]
    if [c['name'] for c in controller] != expected:
        raise ValueError('The prepared model differs from the 27-scalar joint layout')
    contract = dict(schema='dorobot.g1-23-custom-physics.v1', profile=G1_23_ID,
        assembly_identity=record['identity'], assembly_sha256=identifier,
        action_names=list(G1_23_ACTION_NAMES), action_units=['rad']*10+['m']*2,
        action_dimension=12, state_dimension=12, aperture=record['aperture'],
        base_mode='fixed', base_height=BASE_HEIGHT, controller=controller, cameras=record['cameras'],
        tcp={s:s+'_grasp_tcp' for s in ('left','right')},
        qualifications=record['qualifications'],
        self_contacts='Native multibody self-contacts disabled; nonadjacent separation must be qualified separately')
    digest = hashlib.sha256(json.dumps(contract, sort_keys=True, separators=(',', ':')).encode()).hexdigest()
    path = write_scene(ROOT/'tmp/g1-workbench/nexus-scenes'/digest, urdf_path=portable, asset_root=directory)
    return CustomDex1Model(G1_23_ID, path, document, contract, digest, tuple(controller), directory, portable, record)
