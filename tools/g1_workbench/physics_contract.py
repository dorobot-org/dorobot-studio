"""Portable engine/controller compatibility, independent of device and UI libraries.

Absence means the original MuJoCo experiment, never the installed engine. GPU
backend selection is execution provenance and deliberately not model identity.
"""
from copy import deepcopy

NEXUS_ENGINE = {'id': 'dimforge.nexus', 'version': '0.7.0'}
LEGACY_ENGINE = {'id': 'mujoco', 'version': '3.3.7'}
CONTACT_VARIANT = 'contact-c94-v1'
CONTACT_PATCH = '6b7a4ec42777087d398e2a1ae8372c1774872a7f517d6b1fd72bc0b8941f8e39'


def physics_contract(base_mode='fixed', *, legacy=False, variant=None):
    if base_mode not in ('fixed', 'floating'):
        raise ValueError('Physics base_mode must be fixed or floating')
    controllers = ({'fixed': 'mujoco.position-actuator-slew.v1', 'floating': 'mujoco.explicit-torque-pd.v1'}
                   if legacy else {'fixed': 'nexus.position-slew.v1', 'floating': 'nexus.native-pd.v1'})
    engine = dict(LEGACY_ENGINE if legacy else NEXUS_ENGINE)
    if variant is not None:
        if variant != CONTACT_VARIANT or legacy or base_mode != 'fixed':
            raise ValueError('Unknown physics variant for this engine or base mode')
        engine.update(variant=CONTACT_VARIANT, collision_patch_sha256=CONTACT_PATCH)
    return dict(engine=engine,
                controller=controllers[base_mode], timestep=.0025, base_mode=base_mode)


def normalize_physics_contract(value, base_mode='fixed'):
    """Validate known immutable contracts; old missing fields stay explicitly old."""
    if value is None:
        return physics_contract(base_mode, legacy=True)
    if not isinstance(value, dict) or set(value) != {'engine', 'controller', 'timestep', 'base_mode'}:
        raise ValueError('Physics contract requires engine, controller, timestep and base_mode')
    # Metadata snapshots deliberately preserve their immutable type on deepcopy.
    # Normalize into fresh plain mappings without mutating the published input.
    value=dict(value)
    if isinstance(value.get('engine'),dict):value['engine']=dict(value['engine'])
    # The old adapter recorded the Python distribution version. Both names
    # identify the same upstream c94e14bd release, not a cross-engine import.
    # Normalize in memory only: recorded datasets/manifests stay immutable.
    if value.get('engine') == {'id':'dimforge.nexus','version':'0.3.0'}:
        value['engine']=dict(NEXUS_ENGINE)
    known = [physics_contract(base_mode), physics_contract(base_mode, legacy=True)]
    if base_mode == 'fixed':
        known.append(physics_contract('fixed', variant=CONTACT_VARIANT))
    if isinstance(value.get('timestep'), bool) or value not in known:
        raise ValueError('Unknown or incompatible physics engine/controller contract')
    return deepcopy(value)


def require_physics_contract(actual, expected, base_mode='fixed'):
    """Cross-simulator actor experiments need a separate explicit import path."""
    actual = normalize_physics_contract(actual, base_mode)
    expected = normalize_physics_contract(expected, base_mode)
    if actual != expected:
        raise ValueError('Physics engine/controller mismatch: select the numerical physics recorded by the task or checkpoint')
    return actual
