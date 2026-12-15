"""Explicit scene-bound Hand-E entry; catalogue readiness remains separate.

An asset directory alone cannot select Home, rates, contact roles or a scene.
Callers supply the portable operation contract and an independently prepared
directory. No current pointer, alternate robot or implicit environment is used.
"""
from copy import deepcopy

from environment_catalog import environment_contract, validate_environment_document
from robot_contracts import freeze_robot_contract, validate_hand_e_operation
from scene_profiles import DEFAULT_SENSOR_PROFILE,is_rgbd_sensor_profile
from ur3_hand_e_core import HandERuntimeModel
from ur3_hand_e_model import HandECandidateModel, canonical


class BoundHandERuntimeModel(HandERuntimeModel):
    """Keep the selected portable operation attached through native init."""

    def __init__(self, prepared, operation):
        checked = validate_hand_e_operation(operation, freeze_robot_contract(prepared))
        super().__init__(prepared, home_action=checked['home_action'],
            action_rates=checked['action_rates'], environment_roles=checked['environment_roles'])
        self._operation_bytes = canonical(checked)

    @property
    def operation_contract(self):
        import json
        return json.loads(self._operation_bytes)

    def native_config(self, environment, backend, timestep, solver_params):
        operation = self.operation_contract
        document = validate_environment_document(deepcopy(environment))
        if (document != operation['environment']
                or environment_contract(document) != operation['environment_contract']):
            raise ValueError('Hand-E native scene differs from its selected operation')
        if (list(self.home_action) != operation['home_action']
                or list(self.action_rates) != operation['action_rates']
                or self.environment_roles != operation['environment_roles']
                or self.physics_contract != operation['physics_contract']):
            raise ValueError('Hand-E runtime configuration changed after operation selection')
        validate_hand_e_operation(operation, freeze_robot_contract(self))
        return super().native_config(document, backend, timestep, solver_params)


def model_for_operation(operation, *, prepared_directory, environment,
                        observation_profile=DEFAULT_SENSOR_PROFILE):
    """Validate a complete explicit selection before any native allocation.

    This entry does not publish profile availability, qualify an automatic
    teacher, start a process or discover assets through a current pointer.
    """
    if operation is None or prepared_directory is None or environment is None:
        raise ValueError('Hand-E requires an explicit operation, prepared directory and scene')
    if not is_rgbd_sensor_profile(observation_profile):
        raise ValueError('Hand-E requires a registered calibrated RGB-D observation profile')
    document = validate_environment_document(deepcopy(environment))
    prepared = HandECandidateModel(prepared_directory)
    checked = validate_hand_e_operation(operation, freeze_robot_contract(prepared))
    if document != checked['environment'] or environment_contract(document) != checked['environment_contract']:
        raise ValueError('Selected scene differs from the Hand-E operation environment')
    return BoundHandERuntimeModel(prepared, checked)
