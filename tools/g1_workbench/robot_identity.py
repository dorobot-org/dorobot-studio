"""Source identity for the existing G1 assembly, independent of its legacy key.

The commercial U1 SKU has not been established from primary evidence. Keep the
existing 29-axis body and data contract; a different morphology needs a new
asset/controller/data profile, never an in-place reinterpretation.
"""
from copy import deepcopy
import hashlib
from pathlib import Path

PIN = '157ff950351e5f535e03c5d85a16b7d594b3dbcc'
BASE = f'https://raw.githubusercontent.com/unitreerobotics/unitree_ros/{PIN}/robots/g1_description/'
BODY_SHA256 = 'c0ae739c640c3e2c00d1bdd8810b5d6e59601487bd1a3995859f9543269ee5c8'
DEX1_SHA256 = '1a0a4f493d6686cd93952d8e67d6144d4c337929151c745e0440b8a28f08ed1a'
_IDENTITY = dict(
    schema='dorobot.g1-source-identity.v1', source_revision=PIN,
    body_model='g1_29dof_rev_1_0', body_mode_machine=5,
    body_dofs=29, waist_dofs=3, arm_dofs=[7, 7], gripper_scalar_joints=4,
    assembled_scalar_joints=33, independent_manipulation_actions=16,
    commercial_model=None, commercial_model_verified=False,
    legacy_profile_key='g1u1-fixed-dex1-3cam',
    legacy_key_semantics='Historical opaque key; not proof of a commercial U1 configuration',
    body_source=BASE+'g1_29dof_rev_1_0.urdf', body_sha256=BODY_SHA256,
    gripper_source=BASE+'g1_29dof_mode_15_with_dex1_1.urdf', gripper_source_sha256=DEX1_SHA256,
    source_table=BASE+'README.md',
    assembly='rev_1_0 body plus mode_15 Dex1 attachments and approximated external wrist cameras; not a complete mode_15 robot',
    base_mount='Simulation fixed-pelvis constraint; not a manufacturer fixed-base SKU',
    arm_joint_order=['shoulder_pitch', 'shoulder_roll', 'shoulder_yaw', 'elbow',
                     'wrist_roll', 'wrist_pitch', 'wrist_yaw'],
    joint_axes_in_joint_frames=[[0, 1, 0], [1, 0, 0], [0, 0, 1], [0, 1, 0],
                               [1, 0, 0], [0, 1, 0], [0, 0, 1]])


def source_identity():
    return deepcopy(_IDENTITY)


def checked_source(data, expected, label):
    # Git's CRLF checkout is a transport difference, not a new robot revision.
    normalized = data.replace(b'\r\n', b'\n')
    digests = {hashlib.sha256(payload).hexdigest() for payload in
               (data, normalized, normalized.replace(b'\n', b'\r\n'))}
    digest = hashlib.sha256(data).hexdigest()
    if expected not in digests:
        raise ValueError(f'{label} differs from the pinned G1 assembly source; '
                         f'preserve existing assets and prepare a new version (SHA256={digest})')
    return data


def verify_assembly_sources(root):
    root = Path(root)
    checked_source((root/'data/g1/g1.urdf').read_bytes(), BODY_SHA256, 'G1 rev_1_0 body')
    checked_source((root/'data/g1_workbench/sources/g1-dex1.urdf').read_bytes(),
                   DEX1_SHA256, 'G1 mode_15 Dex1 attachment source')
    return source_identity()
