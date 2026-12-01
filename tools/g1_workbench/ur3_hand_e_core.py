"""Explicit workbench view of the 9bfd fixed-base Hand-E model and controller."""
from copy import deepcopy

import numpy as np

from physics_contract import CONTACT_VARIANT, physics_contract
from ur3_hand_e_adapter import HandECandidateAdapter, finite, vector
from ur3_hand_e_model import ACTION_NAMES, CAMERAS, PHYSICAL_NAMES, SLIDERS, HandECandidateModel


class HandERuntimeModel:
    """Select a prepared robot, Home, slew limits and collision roles together."""

    def __init__(self, prepared, *, home_action, action_rates, environment_roles):
        if not isinstance(prepared, HandECandidateModel):
            raise ValueError('Select an explicitly prepared Hand-E model')
        self.adapter = HandECandidateAdapter(prepared)
        self.prepared = self.adapter.model
        self.home_action = tuple(vector(home_action, 14, 'home action'))
        self.prepared.targets(self.home_action)
        self.action_rates = tuple(vector(action_rates, 14, 'logical slew rates'))
        if min(self.action_rates) <= 0:
            raise ValueError('Hand-E slew rates must be positive')
        self.environment_roles = dict(environment_roles)
        self.profile = prepared.profile
        self.digest = prepared.digest
        self.contract = self.prepared.contract
        self.assembly_sha256 = prepared.assembly_sha256
        self.action_names = ACTION_NAMES
        self.base_mode = 'fixed'
        self.asset_root = prepared.asset_root
        self.portable_urdf = prepared.portable_urdf
        self.sensor_sampling = self.prepared.sensor_sampling
        self.physics_contract = physics_contract('fixed', variant=CONTACT_VARIANT)

    def arm(self, side):
        arm = self.prepared.arm(side)
        return arm['joint_names'], arm['contact_link'], arm['local_point']

    def action_bounds(self):
        return self.prepared.action_bounds()

    def native_config(self, environment, backend, timestep, solver_params):
        if environment is None or timestep != self.physics_contract['timestep']:
            raise ValueError('Hand-E needs its explicit environment and contact timestep')
        return self.adapter.build_config(self.home_action, environment, self.environment_roles,
            backend=backend, timestep=timestep, solver_params=solver_params,
            physics_identity=self.physics_contract)

    def rates_by_name(self, action_rates=None):
        selected = self.action_rates if action_rates is None else vector(action_rates, 14, 'logical slew rates')
        if any(not 0 < rate <= maximum for rate, maximum in zip(selected, self.action_rates, strict=True)):
            raise ValueError('Hand-E slew rates exceed the selected recipe')
        rates = dict(zip(ACTION_NAMES[:12], selected[:12], strict=True))
        for side, rate in zip(('left', 'right'), selected[12:], strict=True):
            rates.update(dict.fromkeys(SLIDERS[side], rate / 2))
        return rates

    def control_provenance(self):
        return dict(schema='dorobot.hand-e-contact-slew.v1', time_step_s=.0025, control_period_s=.02,
                    action_names=list(ACTION_NAMES), rate_limits=list(self.action_rates), home_action=list(self.home_action),
                    gravity_feedforward='URDF static gravity for all 16 coordinates evaluated at the measured start of each control period',
                    opening='Net width in metres. Both independently actuated slides receive half the closing displacement.')

    def centered_targets(self, named):
        if set(named) != set(PHYSICAL_NAMES):
            raise ValueError('Hand-E requires the exact physical joint names')
        for side in ('left', 'right'):
            left, right = SLIDERS[side]
            if named[left] != named[right]:
                raise ValueError('Hand-E targets require centered slider commands')

    def logical(self, names, values):
        named = dict(zip(names, values, strict=True))
        return self.prepared.observe(named)['state']

    def command_targets(self, native_names, goal, updates):
        """Accept only named logical controls. Leave untouched joint pairs alone."""
        result = dict(zip(native_names, goal, strict=True))
        for name, raw in updates.items():
            if name not in ACTION_NAMES:
                raise ValueError(f'Unknown Hand-E logical action: {name}')
            value = finite(raw, name)
            if name in ACTION_NAMES[:12]:
                lo, hi = self.adapter.bounds[name]
                if not lo <= value <= hi:
                    raise ValueError(f'Hand-E target out of range: {name}')
                result[name] = value
            else:
                side = name.split('_')[0]
                result.update(self.prepared.joint_targets_from_width(side, value))
        return np.asarray([result[name] for name in native_names], dtype=float)

    def hold_targets(self, native_names, positions):
        # Measured excursions remain observable. Only new hold targets are bounded.
        values = self.logical(native_names, positions)
        action = [min(max(value, lo), hi) for value, (lo, hi) in zip(values, self.action_bounds(), strict=True)]
        targets = self.prepared.targets(action)
        return np.asarray([targets[name] for name in native_names], dtype=float)

    def slew(self, binding, positions, goal, rates, dt):
        if dt != .02:
            raise ValueError('Hand-E control updates require 20 ms')
        rate_map = dict(zip(binding.names, rates, strict=True))
        self.centered_targets(rate_map)
        logical_rates = [rate_map[n] for n in ACTION_NAMES[:12]] + [
            rate_map[SLIDERS[s][0]] * 2 for s in ('left', 'right')]
        self.rates_by_name(logical_rates)
        self.centered_targets(dict(zip(binding.names, goal, strict=True)))
        requested = self.logical(binding.names, goal)
        measured = dict(zip(binding.names, positions, strict=True))
        torque = self.adapter.kinematics.gravity_torques(measured, binding.names)
        return self.adapter.slew_args(requested, logical_rates, binding,
            source_model_sha256=self.digest, dt=dt, physical_torque=torque)

    def measurement(self, raw, binding):
        data = self.adapter.decode_snapshot(raw, binding)
        for side, frames in data['end_effectors'].items():
            base = np.asarray(data['world_from_links'][side + '_hand_e_base'])
            contact = np.asarray(frames['task_contact'])
            offset = data['raw_fingers'][side]['midpoint_offset_x_m']
            frames['measured_opening_midpoint_world_m'] = (contact[:3, 3] + offset * base[:3, 0]).tolist()
        return {key: deepcopy(data[key]) for key in (
            'raw_fingers', 'end_effectors', 'world_from_optical', 'joint_limit_excursions',
            'proprioceptive_velocity', 'camera_contract', 'native_config_sha256')}

    def optical_links(self):
        return dict(CAMERAS)
