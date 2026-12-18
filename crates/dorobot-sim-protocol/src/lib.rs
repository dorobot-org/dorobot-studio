// SPDX-License-Identifier: Apache-2.0
//! Cross-platform, pure-Rust `DSIM` + `SimControlV1` protocol implementation for
//! `dorobot-studio` ⇄ `dora-nexus` / `dora-isaac-sim-ucx`.
//!
//! Designed with zero C++ dependencies and zero external crates so it can be added
//! directly as a workspace member in `dorobot-studio` without impacting macOS,
//! Linux, or Windows builds.

pub mod client;
pub mod dsim;
pub mod projection;
pub mod sim_control;

pub use client::{ClientError, ClientState, StudioSimClient};
pub use dsim::{
    decode_frame, decode_wire_image_meta, decode_wire_joint_state, decode_wire_time, encode_frame,
    fnv1a_32, read_frame, write_frame, DsimError, DsimFrame, WireImageMeta, WireJointState,
    WireTime, DSIM_HEADER_SIZE, DSIM_MAGIC, MAX_BLOB_LEN, MAX_META_LEN, TAG_IMAGE,
    TAG_IMAGE_WRIST, TAG_IMU, TAG_JOINT_COMMAND, TAG_JOINT_STATE, TAG_ODOMETRY, TAG_TIME,
};
pub use projection::{
    project_image_to_nexus_preview, JointUnit, JointValue, NexusPreview, PoseFrame,
    ProjectionError, MAX_TELEMETRY_PAYLOAD, NEXUS_PREVIEW_HEADER_SIZE, TELEMETRY_PREFIX,
};
pub use sim_control::{
    BackendCapabilities, BackendDescriptor, CameraDescriptor, ControlAction, ControlResponse,
    ControlSnapshot, SimControlClient, SimControlError, CONTROL_PROTOCOL_VERSION,
};
