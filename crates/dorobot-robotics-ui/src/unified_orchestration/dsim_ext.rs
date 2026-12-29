//! Plugin-local extensions to `dorobot-sim-protocol` so `crates/dorobot-sim-protocol/`
//! remains at zero diff against `origin/main`.
//!
//! Includes:
//! - `TAG_VR_POSE` (reusing `dorobot_sim_protocol::fnv1a_32`)
//! - Canonical `isaac.JointCommand` (`file_identifier = "IJCM"`) encoder & decoder
//! - `send_verified_dsim_frame` wrapper calling `StudioSimClient::send_dsim_frame`
//! - Bounded-timeout `GET/POST /camera` and `GET /health` `publish_hz` HTTP/1.1 helpers

use dorobot_sim_protocol::{
    fnv1a_32, ClientError, DsimError, DsimFrame, SimControlError, StudioSimClient,
    TAG_JOINT_COMMAND,
};
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    time::Duration,
};

/// Studio-private DSIM tag carrying optional JSON `vr_pose` alongside canonical `IJCM` commands.
pub const TAG_VR_POSE: u32 = fnv1a_32("dorobot.sim.VrPose");

/// Required FlatBuffers `file_identifier` for `isaac.JointCommand`.
pub const JOINT_COMMAND_FILE_ID: [u8; 4] = *b"IJCM";

const MAX_HTTP_BODY_BYTES: usize = 256 * 1024;

/// Canonical `isaac.JointCommand` FlatBuffers payload (`file_identifier = "IJCM"`).
#[derive(Clone, Debug, PartialEq)]
pub struct WireJointCommand {
    pub timestamp_ns: i64,
    pub frame_id: String,
    pub names: Vec<String>,
    pub position: Vec<f32>,
    pub velocity: Vec<f32>,
    pub effort: Vec<f32>,
    pub kp: Option<Vec<f32>>,
    pub kd: Option<Vec<f32>>,
}

/// Camera orbit info returned by `GET /camera`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DsimCameraInfo {
    pub default_orbit: DsimCameraOrbit,
    pub active_orbit: DsimCameraOrbit,
    pub publish_hz: Option<f64>,
}

/// Free-camera orbit parameters for `GET /camera` and `POST /camera`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DsimCameraOrbit {
    pub azimuth: f64,
    pub elevation: f64,
    pub distance: f64,
    pub lookat: [f64; 3],
}

impl DsimCameraOrbit {
    pub fn validate(&self) -> Result<(), SimControlError> {
        if ![self.azimuth, self.elevation, self.distance]
            .iter()
            .chain(self.lookat.iter())
            .all(|v| v.is_finite())
        {
            return Err(SimControlError::InvalidArgument(
                "camera orbit values must be finite".into(),
            ));
        }
        if !(-89.0..=89.0).contains(&self.elevation) {
            return Err(SimControlError::InvalidArgument(format!(
                "camera orbit elevation {} out of [-89, 89]",
                self.elevation
            )));
        }
        if !(0.15..=50.0).contains(&self.distance) {
            return Err(SimControlError::InvalidArgument(format!(
                "camera orbit distance {} out of [0.15, 50]",
                self.distance
            )));
        }
        if self.lookat.iter().map(|v| v * v).sum::<f64>() > 10_000.0_f64.powi(2) {
            return Err(SimControlError::InvalidArgument(
                "camera orbit lookat magnitude exceeds limit".into(),
            ));
        }
        Ok(())
    }
}

/// Validate `TAG_JOINT_COMMAND` frames as canonical `IJCM` FlatBuffers before delegating to `StudioSimClient`.
pub fn send_verified_dsim_frame(
    client: &mut StudioSimClient,
    frame: &DsimFrame,
) -> Result<(), ClientError> {
    if frame.tag == TAG_JOINT_COMMAND {
        decode_wire_joint_command(&frame.meta).map_err(ClientError::Dsim)?;
    }
    client.send_dsim_frame(frame)
}

// ------------------------------------------------------------------ FlatBuffers IJCM codec

fn fb_align(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn fb_align_vec_elem(buf: &mut Vec<u8>, elem_align: usize) {
    let rem = (buf.len() + 4) % elem_align;
    if rem != 0 {
        buf.resize(buf.len() + (elem_align - rem), 0);
    }
}

fn fb_patch_u32(buf: &mut [u8], pos: usize, val: u32) {
    buf[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
}

fn fb_write_string(buf: &mut Vec<u8>, text: &str) -> usize {
    fb_align(buf, 4);
    let pos = buf.len();
    let raw = text.as_bytes();
    buf.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    buf.extend_from_slice(raw);
    buf.push(0);
    pos
}

fn fb_write_header(buf: &mut Vec<u8>, ts_ns: i64, frame_id: &str) -> usize {
    fb_align(buf, 4);
    let vtable = buf.len();
    buf.extend_from_slice(&10u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&8u16.to_le_bytes());
    fb_align(buf, 8);
    let tbl = buf.len();
    let soff = (tbl - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    let frame_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&ts_ns.to_le_bytes());
    let frame_pos = fb_write_string(buf, frame_id);
    fb_patch_u32(buf, frame_ref, (frame_pos - frame_ref) as u32);
    tbl
}

fn fb_write_f32_tensor(buf: &mut Vec<u8>, values: &[f32]) -> usize {
    fb_align(buf, 4);
    let vtable = buf.len();
    buf.extend_from_slice(&14u16.to_le_bytes());
    buf.extend_from_slice(&28u16.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&8u16.to_le_bytes());
    buf.extend_from_slice(&12u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(&24u16.to_le_bytes());
    fb_align(buf, 4);
    let tbl = buf.len();
    let soff = (tbl - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    let data_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let shape_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&[2u8, 32u8]); // kDLFloat, 32 bits
    buf.extend_from_slice(&1u16.to_le_bytes()); // lanes = 1
    buf.extend_from_slice(&1i32.to_le_bytes()); // kDLCPU
    buf.extend_from_slice(&0i32.to_le_bytes()); // device_id = 0
    buf.extend_from_slice(&1u32.to_le_bytes()); // ndim = 1

    fb_align(buf, 4);
    let data_pos = buf.len();
    buf.extend_from_slice(&((values.len() * 4) as u32).to_le_bytes());
    for &v in values {
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fb_align_vec_elem(buf, 8);
    let shape_pos = buf.len();
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&(values.len() as i64).to_le_bytes());

    fb_patch_u32(buf, data_ref, (data_pos - data_ref) as u32);
    fb_patch_u32(buf, shape_ref, (shape_pos - shape_ref) as u32);
    tbl
}

fn validate_f32_slice(label: &str, values: &[f32], expected_len: usize) -> Result<(), DsimError> {
    if values.len() != expected_len {
        return Err(DsimError::WireDecode(format!(
            "JointCommand {label} length {} != position length {expected_len}",
            values.len()
        )));
    }
    if values.iter().any(|v| !v.is_finite()) {
        return Err(DsimError::WireDecode(format!(
            "JointCommand {label} contains non-finite value"
        )));
    }
    Ok(())
}

/// Encode an `isaac.JointCommand` FlatBuffers payload with `file_identifier = "IJCM"`.
/// Absent optional fields (`names`, `kp`, `kd`) use zero vtable voffsets for Nexus verifier parity.
pub fn encode_wire_joint_command(cmd: &WireJointCommand) -> Result<Vec<u8>, DsimError> {
    let n = cmd.position.len();
    if n == 0 {
        return Err(DsimError::WireDecode(
            "JointCommand position must be non-empty".into(),
        ));
    }
    validate_f32_slice("position", &cmd.position, n)?;
    let vel_storage;
    let velocity = if cmd.velocity.is_empty() {
        vel_storage = vec![0.0f32; n];
        &vel_storage[..]
    } else {
        validate_f32_slice("velocity", &cmd.velocity, n)?;
        &cmd.velocity[..]
    };
    let eff_storage;
    let effort = if cmd.effort.is_empty() {
        eff_storage = vec![0.0f32; n];
        &eff_storage[..]
    } else {
        validate_f32_slice("effort", &cmd.effort, n)?;
        &cmd.effort[..]
    };
    if !cmd.names.is_empty() && cmd.names.len() != n {
        return Err(DsimError::WireDecode(format!(
            "JointCommand names length {} != position length {n}",
            cmd.names.len()
        )));
    }
    if let Some(ref kp) = cmd.kp {
        validate_f32_slice("kp", kp, n)?;
    }
    if let Some(ref kd) = cmd.kd {
        validate_f32_slice("kd", kd, n)?;
    }

    let mut buf = Vec::with_capacity(256 + n * 28);
    buf.extend_from_slice(&[0u8; 4]);
    buf.extend_from_slice(&JOINT_COMMAND_FILE_ID);

    let vtable = buf.len();
    let names_voff: u16 = if cmd.names.is_empty() { 0 } else { 8 };
    let kp_voff: u16 = if cmd.kp.is_some() { 24 } else { 0 };
    let kd_voff: u16 = if cmd.kd.is_some() { 28 } else { 0 };
    buf.extend_from_slice(&18u16.to_le_bytes());
    buf.extend_from_slice(&32u16.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&names_voff.to_le_bytes());
    buf.extend_from_slice(&12u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes());
    buf.extend_from_slice(&kp_voff.to_le_bytes());
    buf.extend_from_slice(&kd_voff.to_le_bytes());

    fb_align(&mut buf, 4);
    let root = buf.len();
    let soff = (root - vtable) as i32;
    buf.extend_from_slice(&soff.to_le_bytes());
    let hdr_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let names_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let pos_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let vel_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let eff_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let kp_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    let kd_ref = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());

    let hdr_pos = fb_write_header(&mut buf, cmd.timestamp_ns, &cmd.frame_id);
    fb_patch_u32(&mut buf, hdr_ref, (hdr_pos - hdr_ref) as u32);

    if !cmd.names.is_empty() {
        fb_align(&mut buf, 4);
        let names_vec = buf.len();
        buf.extend_from_slice(&(cmd.names.len() as u32).to_le_bytes());
        let mut refs = Vec::with_capacity(cmd.names.len());
        for _ in &cmd.names {
            refs.push(buf.len());
            buf.extend_from_slice(&0u32.to_le_bytes());
        }
        for (r, s) in refs.into_iter().zip(&cmd.names) {
            let s_pos = fb_write_string(&mut buf, s);
            fb_patch_u32(&mut buf, r, (s_pos - r) as u32);
        }
        fb_patch_u32(&mut buf, names_ref, (names_vec - names_ref) as u32);
    }

    let pos_tbl = fb_write_f32_tensor(&mut buf, &cmd.position);
    let vel_tbl = fb_write_f32_tensor(&mut buf, velocity);
    let eff_tbl = fb_write_f32_tensor(&mut buf, effort);
    fb_patch_u32(&mut buf, pos_ref, (pos_tbl - pos_ref) as u32);
    fb_patch_u32(&mut buf, vel_ref, (vel_tbl - vel_ref) as u32);
    fb_patch_u32(&mut buf, eff_ref, (eff_tbl - eff_ref) as u32);

    if let Some(ref kp) = cmd.kp {
        let kp_tbl = fb_write_f32_tensor(&mut buf, kp);
        fb_patch_u32(&mut buf, kp_ref, (kp_tbl - kp_ref) as u32);
    }
    if let Some(ref kd) = cmd.kd {
        let kd_tbl = fb_write_f32_tensor(&mut buf, kd);
        fb_patch_u32(&mut buf, kd_ref, (kd_tbl - kd_ref) as u32);
    }

    fb_patch_u32(&mut buf, 0, root as u32);
    Ok(buf)
}

fn read_u16(buf: &[u8], pos: usize) -> Result<u16, DsimError> {
    let bytes: [u8; 2] = buf
        .get(pos..pos + 2)
        .ok_or_else(|| DsimError::WireDecode(format!("u16 OOB at {pos}")))?
        .try_into()
        .unwrap();
    Ok(u16::from_le_bytes(bytes))
}

fn read_i32(buf: &[u8], pos: usize) -> Result<i32, DsimError> {
    let bytes: [u8; 4] = buf
        .get(pos..pos + 4)
        .ok_or_else(|| DsimError::WireDecode(format!("i32 OOB at {pos}")))?
        .try_into()
        .unwrap();
    Ok(i32::from_le_bytes(bytes))
}

fn read_u32(buf: &[u8], pos: usize) -> Result<u32, DsimError> {
    let bytes: [u8; 4] = buf
        .get(pos..pos + 4)
        .ok_or_else(|| DsimError::WireDecode(format!("u32 OOB at {pos}")))?
        .try_into()
        .unwrap();
    Ok(u32::from_le_bytes(bytes))
}

fn read_i64(buf: &[u8], pos: usize) -> Result<i64, DsimError> {
    let bytes: [u8; 8] = buf
        .get(pos..pos + 8)
        .ok_or_else(|| DsimError::WireDecode(format!("i64 OOB at {pos}")))?
        .try_into()
        .unwrap();
    Ok(i64::from_le_bytes(bytes))
}

struct FbTable<'a> {
    buf: &'a [u8],
    pos: usize,
    vtable_pos: usize,
    vtable_len: usize,
}

impl<'a> FbTable<'a> {
    fn root(buf: &'a [u8], expected_fid: Option<&[u8; 4]>) -> Result<Self, DsimError> {
        if buf.len() < 8 {
            return Err(DsimError::WireDecode("FlatBuffers buffer too short".into()));
        }
        if let Some(fid) = expected_fid {
            if &buf[4..8] != fid {
                return Err(DsimError::WireDecode(format!(
                    "bad FlatBuffers file_identifier: got {:?}, expected {:?}",
                    &buf[4..8],
                    fid
                )));
            }
        }
        let root_off = read_u32(buf, 0)? as usize;
        Self::at(buf, root_off)
    }

    fn at(buf: &'a [u8], pos: usize) -> Result<Self, DsimError> {
        if pos + 4 > buf.len() {
            return Err(DsimError::WireDecode(format!(
                "table offset {pos} out of bounds for length {}",
                buf.len()
            )));
        }
        let vtable_rel = read_i32(buf, pos)? as isize;
        let vtable_pos_signed = (pos as isize) - vtable_rel;
        if vtable_pos_signed < 0 || (vtable_pos_signed as usize) + 4 > buf.len() {
            return Err(DsimError::WireDecode(format!(
                "vtable position {vtable_pos_signed} out of bounds"
            )));
        }
        let vtable_pos = vtable_pos_signed as usize;
        let vtable_len = read_u16(buf, vtable_pos)? as usize;
        if vtable_len < 4 || vtable_pos + vtable_len > buf.len() {
            return Err(DsimError::WireDecode(format!(
                "vtable length {vtable_len} out of bounds"
            )));
        }
        Ok(Self {
            buf,
            pos,
            vtable_pos,
            vtable_len,
        })
    }

    fn field_offset(&self, vslot: usize) -> Result<Option<usize>, DsimError> {
        if vslot + 2 > self.vtable_len {
            return Ok(None);
        }
        let rel = read_u16(self.buf, self.vtable_pos + vslot)? as usize;
        if rel == 0 {
            return Ok(None);
        }
        let abs = self
            .pos
            .checked_add(rel)
            .ok_or_else(|| DsimError::WireDecode("field offset overflow".into()))?;
        if abs >= self.buf.len() {
            return Err(DsimError::WireDecode(format!(
                "field offset {abs} out of bounds"
            )));
        }
        Ok(Some(abs))
    }

    fn indirect(&self, pos: usize) -> Result<usize, DsimError> {
        let rel = read_u32(self.buf, pos)? as usize;
        let target = pos
            .checked_add(rel)
            .ok_or_else(|| DsimError::WireDecode("indirect offset overflow".into()))?;
        if target >= self.buf.len() {
            return Err(DsimError::WireDecode(format!(
                "indirect target {target} out of bounds"
            )));
        }
        Ok(target)
    }

    fn subtable(&self, vslot: usize) -> Result<Option<Self>, DsimError> {
        let Some(fpos) = self.field_offset(vslot)? else {
            return Ok(None);
        };
        let target = self.indirect(fpos)?;
        Ok(Some(Self::at(self.buf, target)?))
    }

    fn read_string_at_ref(&self, ref_pos: usize) -> Result<String, DsimError> {
        let str_pos = self.indirect(ref_pos)?;
        let len = read_u32(self.buf, str_pos)? as usize;
        let start = str_pos + 4;
        let end = start
            .checked_add(len)
            .ok_or_else(|| DsimError::WireDecode("string length overflow".into()))?;
        if end > self.buf.len() {
            return Err(DsimError::WireDecode("string extends past buffer".into()));
        }
        std::str::from_utf8(&self.buf[start..end])
            .map(str::to_owned)
            .map_err(|_| DsimError::WireDecode("invalid UTF-8 in FlatBuffers string".into()))
    }

    fn string(&self, vslot: usize) -> Result<String, DsimError> {
        let Some(fpos) = self.field_offset(vslot)? else {
            return Ok(String::new());
        };
        self.read_string_at_ref(fpos)
    }

    fn vector(&self, vslot: usize) -> Result<Option<(usize, usize)>, DsimError> {
        let Some(fpos) = self.field_offset(vslot)? else {
            return Ok(None);
        };
        let vec_pos = self.indirect(fpos)?;
        let len = read_u32(self.buf, vec_pos)? as usize;
        let start = vec_pos + 4;
        if start > self.buf.len() {
            return Err(DsimError::WireDecode("vector header out of bounds".into()));
        }
        Ok(Some((start, len)))
    }
}

fn read_header(tbl: &FbTable<'_>, vslot: usize) -> Result<(i64, String), DsimError> {
    let hdr = tbl
        .subtable(vslot)?
        .ok_or_else(|| DsimError::WireDecode("message missing required header".into()))?;
    let frame_id = hdr.string(6)?;
    let mut ts_ns = match hdr.field_offset(8)? {
        Some(pos) => read_i64(hdr.buf, pos)?,
        None => 0,
    };
    if ts_ns == 0 {
        if let Some(stamp) = hdr.subtable(4)? {
            if let Some(spos) = stamp.field_offset(4)? {
                ts_ns = read_i64(stamp.buf, spos)?;
            }
        }
    }
    Ok((ts_ns, frame_id))
}

fn read_f32_tensor(tbl: &FbTable<'_>, vslot: usize, required: bool) -> Result<Vec<f32>, DsimError> {
    let Some(t) = tbl.subtable(vslot)? else {
        if required {
            return Err(DsimError::WireDecode(format!(
                "missing required f32 tensor at vslot {vslot}"
            )));
        }
        return Ok(Vec::new());
    };
    let dtype_pos = t
        .field_offset(8)?
        .ok_or_else(|| DsimError::WireDecode("tensor missing DLDataType".into()))?;
    let dtype_code = *t
        .buf
        .get(dtype_pos)
        .ok_or_else(|| DsimError::WireDecode("DLDataType code OOB".into()))?;
    let dtype_bits = *t
        .buf
        .get(dtype_pos + 1)
        .ok_or_else(|| DsimError::WireDecode("DLDataType bits OOB".into()))?;
    let dtype_lanes = read_u16(t.buf, dtype_pos + 2)?;
    let dev_pos = t
        .field_offset(10)?
        .ok_or_else(|| DsimError::WireDecode("tensor missing DLDevice".into()))?;
    let dev_type = read_i32(t.buf, dev_pos)?;
    if dtype_code != 2 || dtype_bits != 32 || dtype_lanes != 1 || dev_type != 1 {
        return Err(DsimError::WireDecode(format!(
            "tensor must be CPU f32x1; got code={dtype_code} bits={dtype_bits} lanes={dtype_lanes} dev={dev_type}"
        )));
    }
    let (shape_start, shape_len) = t
        .vector(6)?
        .ok_or_else(|| DsimError::WireDecode("tensor missing shape vector".into()))?;
    if shape_len != 1 {
        return Err(DsimError::WireDecode(format!(
            "expected 1D tensor, got {shape_len}D"
        )));
    }
    let count = read_i64(t.buf, shape_start)?;
    if count < 0 {
        return Err(DsimError::WireDecode(format!("negative tensor dim {count}")));
    }
    let count = count as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let (data_start, data_len) = t
        .vector(4)?
        .ok_or_else(|| DsimError::WireDecode("tensor missing data vector".into()))?;
    let expected_bytes = count
        .checked_mul(4)
        .ok_or_else(|| DsimError::WireDecode("tensor size overflow".into()))?;
    if data_len != expected_bytes || data_start + data_len > t.buf.len() {
        return Err(DsimError::WireDecode(format!(
            "tensor byte length {data_len} != expected {expected_bytes}"
        )));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = data_start + i * 4;
        let bytes: [u8; 4] = t.buf[off..off + 4].try_into().unwrap();
        let val = f32::from_le_bytes(bytes);
        if !val.is_finite() {
            return Err(DsimError::WireDecode(format!(
                "non-finite float {val} in tensor at index {i}"
            )));
        }
        out.push(val);
    }
    Ok(out)
}

/// Decode an `isaac.JointCommand` FlatBuffers payload, enforcing `file_identifier = "IJCM"`.
pub fn decode_wire_joint_command(buf: &[u8]) -> Result<WireJointCommand, DsimError> {
    let tbl = FbTable::root(buf, Some(&JOINT_COMMAND_FILE_ID))?;
    let (timestamp_ns, frame_id) = read_header(&tbl, 4)?;
    let mut names = Vec::new();
    if let Some(fpos) = tbl.field_offset(6)? {
        if read_u32(tbl.buf, fpos)? != 0 {
            let (start, len) = tbl
                .vector(6)?
                .ok_or_else(|| DsimError::WireDecode("names vector missing".into()))?;
            for i in 0..len {
                names.push(tbl.read_string_at_ref(start + i * 4)?);
            }
        }
    }
    let position = read_f32_tensor(&tbl, 8, true)?;
    let velocity = read_f32_tensor(&tbl, 10, true)?;
    let effort = read_f32_tensor(&tbl, 12, true)?;
    let kp_raw = match tbl.field_offset(14)? {
        Some(fpos) if read_u32(tbl.buf, fpos)? != 0 => read_f32_tensor(&tbl, 14, false)?,
        _ => Vec::new(),
    };
    let kd_raw = match tbl.field_offset(16)? {
        Some(fpos) if read_u32(tbl.buf, fpos)? != 0 => read_f32_tensor(&tbl, 16, false)?,
        _ => Vec::new(),
    };
    if position.is_empty()
        || velocity.len() != position.len()
        || effort.len() != position.len()
    {
        return Err(DsimError::WireDecode(
            "JointCommand position/velocity/effort must be non-empty and equal length".into(),
        ));
    }
    if !names.is_empty() && names.len() != position.len() {
        return Err(DsimError::WireDecode(format!(
            "JointCommand name count {} != position count {}",
            names.len(),
            position.len()
        )));
    }
    if !kp_raw.is_empty() && kp_raw.len() != position.len() {
        return Err(DsimError::WireDecode("JointCommand kp length mismatch".into()));
    }
    if !kd_raw.is_empty() && kd_raw.len() != position.len() {
        return Err(DsimError::WireDecode("JointCommand kd length mismatch".into()));
    }
    Ok(WireJointCommand {
        timestamp_ns,
        frame_id,
        names,
        position,
        velocity,
        effort,
        kp: (!kp_raw.is_empty()).then_some(kp_raw),
        kd: (!kd_raw.is_empty()).then_some(kd_raw),
    })
}

// ------------------------------------------------------------------ Bounded HTTP camera/health helpers

fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, SimControlError> {
    (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| SimControlError::InvalidArgument(format!("cannot resolve {host}:{port}")))
}

fn http_request_with_timeout(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String), SimControlError> {
    let addr = resolve_addr(host, port)?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let body_bytes = body.map(str::as_bytes).unwrap_or(&[]);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("\r\n");

    let mut wire = req.into_bytes();
    if !body_bytes.is_empty() {
        wire.extend_from_slice(body_bytes);
    }
    stream.write_all(&wire)?;
    stream.flush()?;

    let mut raw = Vec::new();
    let mut limited = stream.take((MAX_HTTP_BODY_BYTES + 16 * 1024) as u64);
    limited.read_to_end(&mut raw)?;

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String), SimControlError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| SimControlError::InvalidHttp("missing CRLFCRLF header terminator".into()))?;
    let header_str = std::str::from_utf8(&raw[..header_end])
        .map_err(|e| SimControlError::InvalidHttp(format!("non-UTF8 HTTP headers: {e}")))?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| SimControlError::InvalidHttp("empty HTTP status line".into()))?;
    let mut parts = status_line.split_whitespace();
    let _http_ver = parts
        .next()
        .ok_or_else(|| SimControlError::InvalidHttp("missing HTTP version".into()))?;
    let status: u16 = parts
        .next()
        .ok_or_else(|| SimControlError::InvalidHttp("missing HTTP status code".into()))?
        .parse()
        .map_err(|_| SimControlError::InvalidHttp(format!("bad status line: {status_line}")))?;

    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse::<usize>().ok();
            }
        }
    }
    let body_slice = &raw[header_end + 4..];
    let body_bytes = if let Some(len) = content_length {
        if body_slice.len() < len {
            return Err(SimControlError::InvalidHttp(format!(
                "truncated HTTP body: need {len} bytes, got {}",
                body_slice.len()
            )));
        }
        &body_slice[..len]
    } else {
        body_slice
    };
    let body_str = String::from_utf8(body_bytes.to_vec())
        .map_err(|e| SimControlError::InvalidHttp(format!("non-UTF8 HTTP body: {e}")))?;
    Ok((status, body_str))
}

fn parse_camera_orbit(val: &Value) -> Result<DsimCameraOrbit, SimControlError> {
    let obj = val
        .as_object()
        .ok_or_else(|| SimControlError::InvalidJson("orbit must be object".into()))?;
    let num = |k: &str| -> Result<f64, SimControlError> {
        obj.get(k)
            .and_then(Value::as_f64)
            .ok_or_else(|| SimControlError::InvalidJson(format!("missing orbit.{k}")))
    };
    let lookat_arr = obj
        .get("lookat")
        .and_then(Value::as_array)
        .ok_or_else(|| SimControlError::InvalidJson("missing orbit.lookat".into()))?;
    if lookat_arr.len() != 3 {
        return Err(SimControlError::InvalidJson(
            "orbit.lookat must have 3 elements".into(),
        ));
    }
    let la = |i: usize| -> Result<f64, SimControlError> {
        lookat_arr[i]
            .as_f64()
            .ok_or_else(|| SimControlError::InvalidJson("orbit.lookat item must be number".into()))
    };
    let orbit = DsimCameraOrbit {
        azimuth: num("azimuth")?,
        elevation: num("elevation")?,
        distance: num("distance")?,
        lookat: [la(0)?, la(1)?, la(2)?],
    };
    orbit.validate()?;
    Ok(orbit)
}

/// `GET /camera` — returns default/active free-camera orbit and optional `publish_hz`,
/// or `Ok(None)` if unsupported (HTTP 404/501). Capped at 500 ms.
pub fn get_camera_info(
    host: &str,
    control_port: u16,
    timeout: Duration,
) -> Result<Option<DsimCameraInfo>, SimControlError> {
    let cap = timeout.min(Duration::from_millis(500));
    let (status, body) = http_request_with_timeout(host, control_port, "GET", "/camera", None, cap)?;
    if matches!(status, 404 | 501) {
        return Ok(None);
    }
    if status != 200 {
        return Err(SimControlError::HttpStatus { status, body });
    }
    let val: Value = serde_json::from_str(&body)
        .map_err(|e| SimControlError::InvalidJson(format!("invalid /camera JSON: {e}")))?;
    let Some(obj) = val.as_object() else {
        return Err(SimControlError::InvalidJson("/camera must be object".into()));
    };
    let Some(default_val) = obj.get("default_orbit").or_else(|| obj.get("orbit")) else {
        return Ok(None);
    };
    let default_orbit = parse_camera_orbit(default_val)?;
    let active_orbit = obj
        .get("orbit")
        .and_then(|v| parse_camera_orbit(v).ok())
        .unwrap_or(default_orbit);
    let publish_hz = obj
        .get("publish_hz")
        .and_then(Value::as_f64)
        .filter(|hz| hz.is_finite() && (1.0..=240.0).contains(hz));
    Ok(Some(DsimCameraInfo {
        default_orbit,
        active_orbit,
        publish_hz,
    }))
}

/// Best-effort `GET /health` lookup for `publish_hz` (capped at 500 ms).
pub fn get_health_publish_hz(host: &str, control_port: u16, timeout: Duration) -> Option<f64> {
    let cap = timeout.min(Duration::from_millis(500));
    let (status, body) =
        http_request_with_timeout(host, control_port, "GET", "/health", None, cap).ok()?;
    if status != 200 {
        return None;
    }
    let val: Value = serde_json::from_str(&body).ok()?;
    val.get("publish_hz")
        .and_then(Value::as_f64)
        .filter(|hz| hz.is_finite() && (1.0..=240.0).contains(hz))
}

/// `POST /camera` — sets free-camera orbit or resets to preset camera (capped at 250 ms).
pub fn set_camera_orbit(
    host: &str,
    control_port: u16,
    timeout: Duration,
    orbit: Option<DsimCameraOrbit>,
    reset: bool,
) -> Result<(), SimControlError> {
    let payload = if reset {
        serde_json::json!({ "reset_orbit": true }).to_string()
    } else {
        let Some(o) = orbit else {
            return Err(SimControlError::InvalidArgument(
                "orbit is required when reset is false".into(),
            ));
        };
        o.validate()?;
        serde_json::json!({
            "orbit": {
                "azimuth": o.azimuth,
                "elevation": o.elevation,
                "distance": o.distance,
                "lookat": o.lookat,
            }
        })
        .to_string()
    };
    let cap = timeout.min(Duration::from_millis(250));
    let (status, body) =
        http_request_with_timeout(host, control_port, "POST", "/camera", Some(&payload), cap)?;
    if status != 200 {
        return Err(SimControlError::HttpStatus { status, body });
    }
    let val: Value = serde_json::from_str(&body)
        .map_err(|e| SimControlError::InvalidJson(format!("invalid POST /camera JSON: {e}")))?;
    let ok = val
        .get("ok")
        .and_then(Value::as_bool)
        .ok_or_else(|| SimControlError::InvalidJson("missing camera response ok".into()))?;
    if !ok {
        let code = val
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("camera_rejected")
            .to_string();
        let reason = val
            .get("error")
            .or_else(|| val.get("reason"))
            .and_then(Value::as_str)
            .map(str::to_string);
        return Err(SimControlError::CommandRejected {
            action: "camera",
            code,
            reason,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn spawn_one_shot_http(resp: String) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        port
    }

    #[test]
    fn ijcm_joint_command_roundtrip_and_rejects_json_or_bad_file_id() {
        let cmd = WireJointCommand {
            timestamp_ns: 123_456_789,
            frame_id: "dora_studio".into(),
            names: vec!["j1".into(), "j2".into(), "j3".into()],
            position: vec![0.1, -0.25, 0.5],
            velocity: vec![0.0, 0.0, 0.0],
            effort: vec![0.0, 0.0, 0.0],
            kp: Some(vec![80.0, 80.0, 40.0]),
            kd: Some(vec![5.0, 5.0, 2.0]),
        };
        let bytes = encode_wire_joint_command(&cmd).unwrap();
        assert_eq!(&bytes[4..8], b"IJCM");
        assert_eq!(decode_wire_joint_command(&bytes).unwrap(), cmd);

        let minimal = WireJointCommand {
            timestamp_ns: 42,
            frame_id: "sim".into(),
            names: vec![],
            position: vec![0.25, -0.5],
            velocity: vec![],
            effort: vec![],
            kp: None,
            kd: None,
        };
        let min_bytes = encode_wire_joint_command(&minimal).unwrap();
        assert_eq!(u16::from_le_bytes([min_bytes[14], min_bytes[15]]), 0);
        assert_eq!(u16::from_le_bytes([min_bytes[22], min_bytes[23]]), 0);
        assert_eq!(u16::from_le_bytes([min_bytes[24], min_bytes[25]]), 0);
        let min_dec = decode_wire_joint_command(&min_bytes).unwrap();
        assert_eq!(min_dec.position, vec![0.25, -0.5]);
        assert_eq!(min_dec.velocity, vec![0.0, 0.0]);
        assert_eq!(min_dec.effort, vec![0.0, 0.0]);
        assert!(min_dec.names.is_empty());
        assert!(min_dec.kp.is_none());
        assert!(min_dec.kd.is_none());

        assert!(decode_wire_joint_command(br#"{"joint_names":["j1"],"positions":[0.1]}"#).is_err());
        let mut bad_fid = min_bytes.clone();
        bad_fid[4..8].copy_from_slice(b"XXXX");
        assert!(decode_wire_joint_command(&bad_fid).is_err());
        assert!(encode_wire_joint_command(&WireJointCommand {
            position: vec![],
            ..minimal
        })
        .is_err());
    }

    #[test]
    fn get_camera_info_and_set_camera_orbit_handle_200_400_404_501_and_ok_false() {
        let spawn = |status: &str, body: &str| -> u16 {
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            spawn_one_shot_http(resp)
        };
        let to = Duration::from_secs(1);

        let p200 = spawn(
            "200 OK",
            r#"{"ok":true,"publish_hz":20.0,"default_orbit":{"azimuth":40.0,"elevation":-25.0,"distance":2.1,"lookat":[0.0,0.0,0.9]},"orbit":{"azimuth":88.0,"elevation":-10.0,"distance":3.0,"lookat":[0.1,0.2,0.8]}}"#,
        );
        let info = get_camera_info("127.0.0.1", p200, to)
            .unwrap()
            .expect("200 should return camera info");
        assert_eq!(info.publish_hz, Some(20.0));
        assert_eq!(info.default_orbit.azimuth, 40.0);
        assert_eq!(info.active_orbit.azimuth, 88.0);

        for st in ["404 Not Found", "501 Not Implemented"] {
            let p = spawn(st, r#"{"ok":false,"code":"not_supported"}"#);
            assert!(get_camera_info("127.0.0.1", p, to).unwrap().is_none());
        }

        let ps_ok = spawn("200 OK", r#"{"ok":true,"mode":"free"}"#);
        let orbit = DsimCameraOrbit {
            azimuth: 30.0,
            elevation: -20.0,
            distance: 2.0,
            lookat: [0.0, 0.0, 0.9],
        };
        assert!(set_camera_orbit("127.0.0.1", ps_ok, to, Some(orbit), false).is_ok());

        let ps_400 = spawn("400 Bad Request", r#"{"ok":false,"code":"bad_orbit"}"#);
        assert!(matches!(
            set_camera_orbit("127.0.0.1", ps_400, to, Some(orbit), false),
            Err(SimControlError::HttpStatus { status: 400, .. })
        ));
        let ps_501 = spawn("501 Not Implemented", r#"{"ok":false,"code":"not_supported"}"#);
        assert!(matches!(
            set_camera_orbit("127.0.0.1", ps_501, to, Some(orbit), false),
            Err(SimControlError::HttpStatus { status: 501, .. })
        ));

        let ps_false = spawn("200 OK", r#"{"ok":false,"code":"rejected","reason":"locked"}"#);
        assert!(set_camera_orbit("127.0.0.1", ps_false, to, Some(orbit), false).is_err());
    }
}
