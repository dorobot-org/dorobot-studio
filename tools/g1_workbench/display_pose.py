"""Immutable scene/pose publication for the native free-view display worker."""
import json
import os
import struct
import threading
import time

import numpy as np


def encode(value):
    return json.dumps(value, allow_nan=False, separators=(',', ':')).encode()


def pack_pose(snapshot, identity, serial, follow_anchor):
    if (snapshot.model_sha256 != identity['model'] or
            snapshot.environment['contract']['sha256'] != identity['environment']):
        raise ValueError('Display snapshot model or environment changed')
    links = snapshot.world_from_links
    objects = snapshot.environment['world_from_objects']
    matrices = list(links.values()) + list(objects.values())
    affine = np.asarray(matrices, dtype='<f4').reshape(-1, 4, 4)
    if not np.isfinite(affine).all() or not np.allclose(affine[:, 3], [0, 0, 0, 1]):
        raise ValueError('Invalid display rigid pose')
    header = encode(dict(identity=identity, serial=serial, links=list(links), objects=list(objects),
                         sequence=snapshot.sequence, sim_time=snapshot.sim_time, marker=snapshot.marker,
                         joints=snapshot.joint_positions, follow_anchor=follow_anchor))
    return struct.pack('<I', len(header)) + header + affine[:, :3].tobytes()


def unpack_pose(data, identity, contract):
    from rendering import SceneSnapshot
    length, = struct.unpack_from('<I', data)
    header = json.loads(data[4:4 + length])
    if header['identity'] != identity:
        raise ValueError('Display pose belongs to a retired scene')
    links, objects = header['links'], header['objects']
    count = len(links) + len(objects)
    affine = np.frombuffer(data, '<f4', offset=4 + length).reshape(count, 3, 4)
    matrices = np.zeros((count, 4, 4), dtype=np.float32)
    matrices[:, :3] = affine
    matrices[:, 3, 3] = 1.
    poses = dict(zip(links, matrices[:len(links)]))
    environment = dict(contract=contract, world_from_objects=dict(zip(objects, matrices[len(links):])))
    snapshot = SceneSnapshot(identity['model'], header['sequence'], header['sim_time'],
                             header['joints'], poses, {}, header['marker'], environment)
    return header, snapshot


class DisplayPublication:
    def __init__(self, workspace):
        self.workspace = workspace
        self.condition = threading.Condition()
        self.identity = self.recipe = self.pose = self.stamp = None
        self.serial = 0
        self.reader_until = self.presenting_until = 0.
        self.failure = None

    def invalidate(self):
        with self.condition:
            self.identity = self.recipe = self.pose = self.stamp = None
            self.presenting_until = 0.
            self.failure = None
            self.condition.notify_all()

    def update(self, scene, snapshot, stamp, camera, epoch, now, environment=None):
        if self.failure or not snapshot.environment:
            return
        environment=scene.environment or environment
        if not environment:return
        contract = snapshot.environment['contract']
        identity = dict(workspace=self.workspace, pid=os.getpid(), owner=camera['camera_owner'],
                        epoch=epoch, model=scene.model_sha256, environment=contract['sha256'])
        if identity != self.identity:
            recipe = encode(dict(identity=identity, contract=contract, scene=dict(
                model_sha256=scene.model_sha256, assets={k:str(v) for k,v in scene.assets.items()},
                cameras={}, base_mode=scene.base_mode, overview_width=scene.overview_width,
                overview_height=scene.overview_height, environment=environment)))
            with self.condition:
                self.identity, self.recipe, self.stamp, self.pose = identity, recipe, None, None
                self.presenting_until = 0.
                self.condition.notify_all()

        if self.stamp != stamp and now < self.reader_until:
            serial = self.serial + 1
            packet = pack_pose(snapshot, identity, serial, camera.get('follow_anchor'))
            with self.condition:
                self.pose, self.stamp, self.serial = packet, stamp, serial
                self.condition.notify_all()

    def disable(self, error):
        with self.condition:
            self.identity = self.recipe = self.pose = None
            self.presenting_until = 0.
            self.failure = str(error)
            self.condition.notify_all()

    def read(self, resource, owner, epoch, since, presenting):
        with self.condition:
            def matches():
                return (self.identity is not None and self.identity['owner'] == owner
                        and str(self.identity['epoch']) == epoch)
            if not matches():
                return b'', 409
            if resource == 'scene':
                return self.recipe, 200
            now = time.perf_counter()
            self.reader_until = now + 2.
            if presenting:
                self.presenting_until = now + 1.
            self.condition.wait_for(lambda: not matches() or (self.pose is not None and self.serial != since), timeout=.2)
            if not matches():
                return b'', 409
            if self.pose is None or self.serial == since:
                return b'', 204
            return self.pose, 200
