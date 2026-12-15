"""Read-only measurement identity, kept separate from dynamics and controllers.

Only a raw frame's physics_engine.measurement can identify its readback phase.
Older recordings/models remain explicitly unreported; never infer a phase from
the installed reader, release date, current runtime or a model's physics engine.
"""
import copy
import json

SCHEMA = 'dorobot.measurement-provenance.v1'
FIELD = 'training_measurement_provenance'
# Counts describe selected dataset frames (all frozen splits), never optimizer
# sample draws or a claim that every selected frame entered the training split.


def native_measurement_profile(value):
    """Preserve only an explicitly reported native phase; absence stays unknown."""
    if value is None:
        return dict(schema='dorobot.native-measurement-unreported.v1', reported=False)
    expected = dict(schema='dorobot.post-state-measurement.v1',
        source='nexus-c94e14b-host-serial-kinematics-post-state-v1',
        phase='post-integrate-and-final-velocity-solve', velocity_frame='world',
        linear_velocity_point='center-of-mass; upstream solver convention', physics_mutated=False)
    if not isinstance(value, dict) or value != expected or value.get('physics_mutated') is not False:
        raise RuntimeError('Unknown or malformed native measurement profile')
    return copy.deepcopy(value)


def measurement_profile(value):
    """Strict serialized profile, including an explicit unreported identity."""
    unknown = native_measurement_profile(None)
    if isinstance(value, dict) and value == unknown and value.get('reported') is False:
        return copy.deepcopy(unknown)
    if value is None:
        raise ValueError('Malformed measurement provenance: explicit null profile')
    try:
        return native_measurement_profile(value)
    except RuntimeError as error:
        raise ValueError('Malformed measurement provenance: '+str(error)) from error


def frame_measurement_profile(frame):
    if 'physics_engine' not in frame:
        return native_measurement_profile(None)
    engine = frame['physics_engine']
    if not isinstance(engine, dict):
        raise ValueError('Malformed measurement provenance: physics_engine must be an object')
    if 'measurement' not in engine:
        return native_measurement_profile(None)
    return measurement_profile(engine['measurement'])


def validate_engine_provenance(engine):
    """Optional RL training-engine metadata; never a dataset/frame count."""
    if not isinstance(engine, dict):
        raise ValueError('Malformed measurement provenance: physics_engine must be an object')
    if 'measurement' in engine:
        measurement_profile(engine['measurement'])
    return copy.deepcopy(engine)


def unreported_provenance():
    # Missing model metadata supplies no observed frame/episode counts.
    return dict(schema=SCHEMA, status='unreported', frames=None, episodes=None, profiles=[])


def validate_provenance(value, *, allow_mixed=False):
    keys = {'schema', 'status', 'frames', 'episodes', 'profiles'}
    if not isinstance(value, dict) or set(value) != keys or value['schema'] != SCHEMA:
        raise ValueError('Malformed measurement provenance: unsupported schema or fields')
    if value == unreported_provenance():
        return copy.deepcopy(value)
    if (type(value['frames']) is not int or type(value['episodes']) is not int
            or not 0 <= value['episodes'] <= value['frames'] or not isinstance(value['profiles'], list)):
        raise ValueError('Malformed measurement provenance: invalid frame/episode counts')
    profiles = value['profiles']; seen = set(); frames = 0; episodes = 0
    for entry in profiles:
        if (not isinstance(entry, dict) or set(entry) != {'measurement', 'frames', 'episodes'}
                or type(entry['frames']) is not int or type(entry['episodes']) is not int
                or not 1 <= entry['episodes'] <= entry['frames']
                or entry['episodes'] > value['episodes']):
            raise ValueError('Malformed measurement provenance: invalid profile counts')
        profile = measurement_profile(entry['measurement'])
        key = json.dumps(profile, sort_keys=True)
        if key in seen:
            raise ValueError('Malformed measurement provenance: duplicate profile')
        seen.add(key); frames += entry['frames']; episodes += entry['episodes']
    status = ('mixed' if len(profiles) > 1 else 'reported'
              if profiles and profiles[0]['measurement'].get('reported') is not False else 'unreported')
    if (value['status'] != status or frames != value['frames']
            or episodes < value['episodes'] or (len(profiles) <= 1 and episodes != value['episodes'])):
        raise ValueError('Malformed measurement provenance: inconsistent summary')
    if status == 'mixed' and not allow_mixed:
        raise ValueError('Mixed measurement provenance cannot train or export a model')
    return copy.deepcopy(value)


def provenance_from(container, key=FIELD):
    return validate_provenance(container[key]) if key in container else unreported_provenance()


def require_provenance_match(declared, actual):
    declared = validate_provenance(declared); actual = validate_provenance(actual)
    # Legacy metadata without observed counts can only claim unreported data.
    if declared['frames'] is None and actual['status'] == 'unreported':
        return
    if declared != actual:
        raise ValueError('Training measurement provenance differs from the actual selected frames')


class MeasurementInventory:
    """Check all raw frames for drift; count only selected training frames."""
    def __init__(self):
        self._episode_profile = {}
        self._profiles = {}
        self._selected_episodes = set()

    def add(self, frame, episode_id, *, selected=True):
        profile = frame_measurement_profile(frame)
        key = json.dumps(profile, sort_keys=True)
        previous = self._episode_profile.setdefault(episode_id, key)
        if selected:
            entry = self._profiles.setdefault(key, dict(measurement=profile, frames=0, episodes=set()))
            entry['frames'] += 1
            entry['episodes'].add(episode_id)
            self._selected_episodes.add(episode_id)
        if previous != key:
            raise ValueError('Measurement provenance changed inside episode; raw recordings are preserved')

    def report(self):
        profiles = [dict(measurement=copy.deepcopy(entry['measurement']), frames=entry['frames'], episodes=len(entry['episodes']))
                    for _, entry in sorted(self._profiles.items())]
        status = ('mixed' if len(profiles) > 1 else 'reported'
                  if profiles and profiles[0]['measurement'].get('reported') is not False else 'unreported')
        return validate_provenance(dict(schema=SCHEMA, status=status, profiles=profiles,
                frames=sum(entry['frames'] for entry in profiles), episodes=len(self._selected_episodes)), allow_mixed=True)

    def require_homogeneous(self):
        if len(self._profiles) > 1:
            raise ValueError('Mixed measurement provenance: reported/unreported or different phases cannot enter one dataset release')
