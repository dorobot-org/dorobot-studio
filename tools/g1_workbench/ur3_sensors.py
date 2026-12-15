"""Explicit candidate camera calibration, bound to measured UR3 link poses.

The channel named head is an external fixed camera for compatibility with the
three-camera transport. Camera origins and axes never depend on viewer orbit.
"""
import hashlib
import json
import numpy as np

from assets import ROOT
from spatial import transform

ASSEMBLY = ROOT/'data/robot_profiles/dual-ur3/assembly.json'


def candidate_contract():
    payload = ASSEMBLY.read_bytes()
    assembly = json.loads(payload)
    cameras = assembly['cameras']
    if set(cameras) != {'head','left_wrist','right_wrist'} or assembly['qualified'] is not False:
        raise ValueError('UR3 candidate sensor contract must retain all three unqualified cameras')
    for name,camera in cameras.items():
        rotation = np.asarray(camera['rotation'],dtype=float)
        intrinsic = np.asarray(camera['intrinsics'],dtype=float)
        position = np.asarray(camera['position'],dtype=float)
        if (rotation.shape != (3,3) or intrinsic.shape != (3,3) or position.shape != (3,)
                or not np.isfinite(rotation).all() or not np.isfinite(intrinsic).all()
                or not np.isfinite(position).all()
                or not np.allclose(rotation.T@rotation,np.eye(3),atol=1e-9,rtol=0)
                or not np.isclose(np.linalg.det(rotation),1.,atol=1e-9,rtol=0)
                or not np.array_equal(intrinsic[2],[0,0,1])
                or intrinsic[0,0] <= 0 or intrinsic[1,1] <= 0
                or not 0 < camera['near'] < camera['far']):
            raise ValueError(f'Invalid UR3 camera calibration: {name}')
    return dict(schema='dorobot.ur3-sensor-candidate.v1', assembly_sha256=hashlib.sha256(payload.replace(b'\r\n',b'\n')).hexdigest(),
        model=assembly['camera_model'],optical_axes=assembly['optical_axes'],depth=assembly['depth'],
        cameras=cameras,qualified=False)


def measured_optical_poses(world_from_links, contract=None):
    """Compose poses from one immutable measured snapshot; never advances physics."""
    cameras = (candidate_contract() if contract is None else contract)['cameras']
    result = {}
    for name,camera in cameras.items():
        parent = np.asarray(world_from_links[camera['parent']],dtype=float)
        if (parent.shape != (4,4) or not np.isfinite(parent).all()
                or not np.allclose(parent[3],[0,0,0,1],atol=1e-8,rtol=0)
                or not np.allclose(parent[:3,:3].T@parent[:3,:3],np.eye(3),atol=1e-5,rtol=0)
                or not np.isclose(np.linalg.det(parent[:3,:3]),1.,atol=1e-5,rtol=0)):
            raise ValueError('UR3 sensors require measured rigid parent poses')
        result[name] = parent @ transform(camera['position'],camera['rotation'])
    return result
