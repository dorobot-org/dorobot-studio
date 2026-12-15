"""Privileged nearbench placement controller for the explicit G1-23 v3 experiment."""
from itertools import product

import numpy as np

from environment_runtime import object_matrix


MODE = 'g1-23.measured-tabletop-placement.v1'


class MeasuredPlacement:
    """Return only Cartesian task-center and jaw-width commands."""

    def __init__(self, scene, destination):
        objects = {o['id']: o for o in scene['objects']}
        block = objects['block']['colliders']
        table = objects['table']['colliders']
        if len(block) != 1 or block[0]['kind'] != 'box' or any(c['kind'] != 'box' for c in table):
            raise ValueError('Measured placement requires the nearbench box and tabletop')
        top = max(table, key=lambda c: c['position'][2] + c['size'][2]/2)
        self.table_from_top = object_matrix(top)
        self.half_table = np.asarray(top['size'], dtype=float)/2
        raw = np.array(list(product((-1., 1.), repeat=3))) * (np.asarray(block[0]['size'])/2)
        collider = object_matrix(block[0])
        self.corners = raw @ collider[:3, :3].T + collider[:3, 3]
        self.destination = np.asarray(destination, dtype=float)
        self.phase = 'align-over-marker'
        self.point = None
        self.previous_time = None
        self.previous_block = None
        self.started_phase = None
        self.support_since = None
        self.touchdown_point = None
        self.last = {}

    def tabletop_gap(self, world_from_block, world_from_table):
        top = world_from_table @ self.table_from_top
        if not np.allclose(top[:3, 2], [0., 0., 1.], atol=1e-5):
            raise ValueError('Measured placement requires a horizontal tabletop')
        world = self.corners @ world_from_block[:3, :3].T + world_from_block[:3, 3]
        local = (world-top[:3, 3]) @ top[:3, :3]
        if (np.abs(local[:, :2]) > self.half_table[:2]).any():
            raise ValueError('Block footprint extends beyond the measured tabletop')
        return float(local[:, 2].min() - self.half_table[2])

    def command(self, now, measured_center, world_from_block, world_from_table):
        block = np.asarray(world_from_block, dtype=float)
        table = np.asarray(world_from_table, dtype=float)
        center = np.asarray(measured_center, dtype=float)
        if (block.shape != (4,4) or table.shape != (4,4) or center.shape != (3,)
                or not all(np.isfinite(a).all() for a in (block,table,center)) or not np.isfinite(now)):
            raise ValueError('Placement input contains an invalid or nonfinite pose')
        if self.previous_time is None:
            self.point = center.copy()
            self.previous_time = self.started_phase = now
            self.previous_block = block[:3,3].copy()
        dt = now-self.previous_time
        if not 0. <= dt <= .1000001:
            raise ValueError('Placement needs ordered control samples at least every 100 ms')
        speed = float(np.linalg.norm(block[:3,3]-self.previous_block)/dt) if dt else 0.
        gap = self.tabletop_gap(block, table)
        xy_error = self.destination[:2]-block[:2,3]
        distance = float(np.linalg.norm(xy_error))
        if self.phase == 'align-over-marker' and gap <= 0. and distance > .003:
            raise ValueError('Block touched the tabletop before elevated alignment completed')
        if self.phase == 'align-over-marker' or (self.phase == 'lower-to-table' and gap > .003):
            # Estimate the pad target from the block's measured lateral offset.
            delta = center[:2]+xy_error-self.point[:2]
            norm = float(np.linalg.norm(delta))
            if norm:
                self.point[:2] += delta * min(1., .030*dt/norm)
        if self.phase == 'align-over-marker' and distance <= .003:
            self.phase = 'lower-to-table'
        if self.phase == 'lower-to-table':
            if gap <= 0.:
                if distance > .008:
                    raise ValueError('The block reached the tabletop outside the release window')
                # Use the measured corner touching the tabletop. This is a
                # geometric observation, independent of the final task score.
                self.phase = 'settle-on-table'
                self.point = center.copy()
                self.support_since = now
            else:
                # Seek the surface using the measured block orientation and
                # pad-to-block offset. Slow down through the final 10 mm.
                descent_rate = float(np.clip(2.*gap, .002, .040))
                target_z = center[2] - gap - .0002
                self.point[2] += float(np.clip(target_z-self.point[2], -descent_rate*dt, .020*dt))
        if self.phase == 'settle-on-table':
            if gap > .0003:
                self.phase = 'lower-to-table'
                self.support_since = None
            elif now-self.support_since >= .06-1e-9 and speed < .02 and distance <= .008:
                self.phase = 'release'
                self.started_phase = now
                self.touchdown_point = self.point.copy()
        if self.phase == 'release' and now-self.started_phase >= 1.4-1e-9:
            self.phase = 'retreat'
            self.started_phase = now
        if self.phase == 'retreat':
            fraction = min(1., (now-self.started_phase)/1.1)
            self.point = self.touchdown_point + fraction*np.array([-.025,0.,.055])
            if fraction >= 1.:
                self.phase = 'settle'
        self.previous_time = now
        self.previous_block = block[:3,3].copy()
        width = .075 if self.phase in ('release','retreat','settle') else 0.
        self.last = dict(mode=MODE, phase=self.phase, measured_lowest_corner_gap_m=gap,
                         block_xy_error_m=distance, block_translation_speed_mps=speed,
                         measured_center_minus_block_m=(center-block[:3,3]).tolist(),
                         measured_support_since_s=self.support_since, commanded_task_center_m=self.point.tolist())
        return self.phase, self.point.copy(), width
