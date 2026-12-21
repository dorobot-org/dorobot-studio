// SPDX-License-Identifier: Apache-2.0
//! Cross-platform `DSIM` 16-byte little-endian binary framing, FNV-1a 32-bit tags,
//! and zero-dependency FlatBuffers readers matching `dora-isaac-sim-ucx/wire_codec.py`.

use std::fmt;
use std::io::{self, Read, Write};

/// Fixed 4-byte ASCII magic header `"DSIM"` (`0x44, 0x53, 0x49, 0x4D`).
pub const DSIM_MAGIC: [u8; 4] = *b"DSIM";

/// Fixed 16-byte little-endian header size (`<4sIII`).
pub const DSIM_HEADER_SIZE: usize = 16;

/// Fail-closed ceiling on FlatBuffers metadata length (16 MiB).
pub const MAX_META_LEN: usize = 16 * 1024 * 1024;

/// Fail-closed ceiling on raw tensor/image blob length (64 MiB).
pub const MAX_BLOB_LEN: usize = 64 * 1024 * 1024;

/// FNV-1a 32-bit hash matching Isaac Sim's `isaacsim.ucx.core` UCX tag convention.
pub const fn fnv1a_32(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0x811C_9DC5;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u32;
        h = h.wrapping_mul(0x0100_0193);
        i += 1;
    }
    h
}

/// Canonical UCX/DSIM tag for `isaac.JointState` (`0xE2E1A077`).
pub const TAG_JOINT_STATE: u32 = 0xE2E1_A077;

/// Canonical UCX/DSIM tag for `isaac.JointCommand` (`0x3AD708D3`).
pub const TAG_JOINT_COMMAND: u32 = 0x3AD7_08D3;

/// Canonical UCX/DSIM tag for `isaac.Time` (`0xB1EBCEDF`).
pub const TAG_TIME: u32 = 0xB1EB_CEDF;

/// Canonical UCX/DSIM tag for `isaac.Image` (`0x1018C86B`).
pub const TAG_IMAGE: u32 = 0x1018_C86B;

/// Canonical UCX/DSIM tag for `isaac.Imu` (`0x59EFB15F`, schema `holoscan.schema.Imu`).
pub const TAG_IMU: u32 = 0x59EF_B15F;

/// Canonical UCX/DSIM tag for `isaac.Image.wrist`.
pub const TAG_IMAGE_WRIST: u32 = fnv1a_32("isaac.Image.wrist");

/// Canonical UCX/DSIM tag for `isaac.Odometry`.
pub const TAG_ODOMETRY: u32 = fnv1a_32("isaac.Odometry");

// Compile-time assertions guaranteeing FNV-1a parity with dora-isaac-sim-ucx.
const _: () = {
    assert!(fnv1a_32("isaac.JointState") == TAG_JOINT_STATE);
    assert!(fnv1a_32("isaac.JointCommand") == TAG_JOINT_COMMAND);
    assert!(fnv1a_32("isaac.Time") == TAG_TIME);
    assert!(fnv1a_32("isaac.Image") == TAG_IMAGE);
    assert!(fnv1a_32("isaac.Imu") == TAG_IMU);
};

/// One decoded or ready-to-encode DSIM wire frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsimFrame {
    pub tag: u32,
    pub meta: Vec<u8>,
    pub blob: Vec<u8>,
}

impl DsimFrame {
    pub fn new(tag: u32, meta: Vec<u8>, blob: Vec<u8>) -> Self {
        Self { tag, meta, blob }
    }
}

/// Errors returned by DSIM framing or FlatBuffers payload validation.
#[derive(Debug)]
pub enum DsimError {
    BadMagic([u8; 4]),
    MetaTooLarge { len: usize, max: usize },
    BlobTooLarge { len: usize, max: usize },
    TruncatedHeader { got: usize },
    TruncatedPayload { expected: usize, got: usize },
    UnexpectedEof,
    Io(io::Error),
    WireDecode(String),
}

impl fmt::Display for DsimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic(m) => write!(f, "invalid DSIM magic: {:02X?}", m),
            Self::MetaTooLarge { len, max } => {
                write!(f, "DSIM meta_len {len} exceeds safety ceiling {max}")
            }
            Self::BlobTooLarge { len, max } => {
                write!(f, "DSIM blob_len {len} exceeds safety ceiling {max}")
            }
            Self::TruncatedHeader { got } => {
                write!(f, "truncated DSIM header: need {DSIM_HEADER_SIZE} bytes, got {got}")
            }
            Self::TruncatedPayload { expected, got } => {
                write!(f, "truncated DSIM payload: need {expected} bytes, got {got}")
            }
            Self::UnexpectedEof => write!(f, "peer closed DSIM stream (EOF)"),
            Self::Io(err) => write!(f, "DSIM I/O error: {err}"),
            Self::WireDecode(msg) => write!(f, "FlatBuffers wire decode error: {msg}"),
        }
    }
}

impl std::error::Error for DsimError {}

impl From<io::Error> for DsimError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            Self::UnexpectedEof
        } else {
            Self::Io(err)
        }
    }
}

fn validate_lengths(meta_len: usize, blob_len: usize) -> Result<(), DsimError> {
    if meta_len > MAX_META_LEN {
        return Err(DsimError::MetaTooLarge {
            len: meta_len,
            max: MAX_META_LEN,
        });
    }
    if blob_len > MAX_BLOB_LEN {
        return Err(DsimError::BlobTooLarge {
            len: blob_len,
            max: MAX_BLOB_LEN,
        });
    }
    Ok(())
}

/// Encode one [`DsimFrame`] into `<4sIII` header + `meta` + `blob`.
pub fn encode_frame(frame: &DsimFrame) -> Result<Vec<u8>, DsimError> {
    validate_lengths(frame.meta.len(), frame.blob.len())?;
    let meta_len = u32::try_from(frame.meta.len()).map_err(|_| DsimError::MetaTooLarge {
        len: frame.meta.len(),
        max: MAX_META_LEN,
    })?;
    let blob_len = u32::try_from(frame.blob.len()).map_err(|_| DsimError::BlobTooLarge {
        len: frame.blob.len(),
        max: MAX_BLOB_LEN,
    })?;

    let mut out = Vec::with_capacity(DSIM_HEADER_SIZE + frame.meta.len() + frame.blob.len());
    out.extend_from_slice(&DSIM_MAGIC);
    out.extend_from_slice(&frame.tag.to_le_bytes());
    out.extend_from_slice(&meta_len.to_le_bytes());
    out.extend_from_slice(&blob_len.to_le_bytes());
    out.extend_from_slice(&frame.meta);
    out.extend_from_slice(&frame.blob);
    Ok(out)
}

/// Parse header fields `(tag, meta_len, blob_len)` from a 16-byte slice with fail-closed checks.
fn parse_header(hdr: &[u8; DSIM_HEADER_SIZE]) -> Result<(u32, usize, usize), DsimError> {
    let magic = [hdr[0], hdr[1], hdr[2], hdr[3]];
    if magic != DSIM_MAGIC {
        return Err(DsimError::BadMagic(magic));
    }
    let tag = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let meta_len = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
    let blob_len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    validate_lengths(meta_len, blob_len)?;
    Ok((tag, meta_len, blob_len))
}

/// Decode one [`DsimFrame`] from a contiguous buffer, returning `(frame, bytes_consumed)`.
pub fn decode_frame(buf: &[u8]) -> Result<(DsimFrame, usize), DsimError> {
    if buf.len() < DSIM_HEADER_SIZE {
        return Err(DsimError::TruncatedHeader { got: buf.len() });
    }
    let hdr: [u8; DSIM_HEADER_SIZE] = buf[..DSIM_HEADER_SIZE].try_into().unwrap();
    let (tag, meta_len, blob_len) = parse_header(&hdr)?;

    let total = DSIM_HEADER_SIZE
        .checked_add(meta_len)
        .and_then(|n| n.checked_add(blob_len))
        .ok_or(DsimError::BlobTooLarge {
            len: usize::MAX,
            max: MAX_BLOB_LEN,
        })?;
    if buf.len() < total {
        return Err(DsimError::TruncatedPayload {
            expected: total,
            got: buf.len(),
        });
    }

    let meta_end = DSIM_HEADER_SIZE + meta_len;
    let meta = buf[DSIM_HEADER_SIZE..meta_end].to_vec();
    let blob = buf[meta_end..total].to_vec();
    Ok((DsimFrame { tag, meta, blob }, total))
}

/// Read one complete [`DsimFrame`] from any blocking stream (e.g. `std::net::TcpStream`).
pub fn read_frame<R: Read>(reader: &mut R) -> Result<DsimFrame, DsimError> {
    let mut first = [0u8; 1];
    reader.read_exact(&mut first)?;
    read_frame_with_first_byte(reader, first[0])
}

/// Complete reading a [`DsimFrame`] after the first header byte has already been read.
///
/// This allows callers (such as [`crate::StudioSimClient::try_read_next_frame`]) to use a short
/// poll timeout while waiting for frame arrival without risking a mid-frame timeout that would
/// discard partial payload bytes and break stream alignment.
pub fn read_frame_with_first_byte<R: Read>(
    reader: &mut R,
    first_byte: u8,
) -> Result<DsimFrame, DsimError> {
    let mut hdr = [0u8; DSIM_HEADER_SIZE];
    hdr[0] = first_byte;
    reader.read_exact(&mut hdr[1..])?;
    let (tag, meta_len, blob_len) = parse_header(&hdr)?;

    let mut meta = vec![0u8; meta_len];
    if meta_len > 0 {
        reader.read_exact(&mut meta)?;
    }
    let mut blob = vec![0u8; blob_len];
    if blob_len > 0 {
        reader.read_exact(&mut blob)?;
    }
    Ok(DsimFrame { tag, meta, blob })
}

/// Write one [`DsimFrame`] to any stream.
pub fn write_frame<W: Write>(writer: &mut W, frame: &DsimFrame) -> Result<(), DsimError> {
    let bytes = encode_frame(frame)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

// ------------------------------------------------------------------ Zero-dep FlatBuffers decoders

/// Decoded `isaac.Time` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireTime {
    pub time_ns: i64,
    pub acqtime_ns: i64,
}

/// Decoded `isaac.JointState` payload.
#[derive(Clone, Debug, PartialEq)]
pub struct WireJointState {
    pub timestamp_ns: i64,
    pub frame_id: String,
    pub names: Vec<String>,
    pub position: Vec<f32>,
    pub velocity: Vec<f32>,
    pub effort: Vec<f32>,
}

/// Decoded `isaac.Image` metadata payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireImageMeta {
    pub timestamp_ns: i64,
    pub frame_id: String,
    pub width: u32,
    pub height: u32,
    pub encoding_id: u8,
    pub encoding: String,
}

impl WireImageMeta {
    pub fn expected_rgb_bytes(&self) -> Option<usize> {
        let bpp = match self.encoding_id {
            1 | 3 | 5 | 6 => 3usize,
            2 | 4 => 4usize,
            7 => 1usize,
            8 => 2usize,
            9 | 10 => 4usize,
            _ => return None,
        };
        (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(bpp)
    }
}

struct FbTable<'a> {
    buf: &'a [u8],
    pos: usize,
    vtable_pos: usize,
    vtable_len: usize,
}

impl<'a> FbTable<'a> {
    fn root(buf: &'a [u8], expected_file_id: Option<&[u8; 4]>) -> Result<Self, DsimError> {
        if buf.len() < 8 {
            return Err(DsimError::WireDecode(format!(
                "FlatBuffer too short ({} bytes)",
                buf.len()
            )));
        }
        if let Some(fid) = expected_file_id {
            if &buf[4..8] != fid {
                return Err(DsimError::WireDecode(format!(
                    "expected file_identifier {:?}, got {:?}",
                    fid,
                    &buf[4..8]
                )));
            }
        }
        let root_pos = read_u32(buf, 0)? as usize;
        Self::at(buf, root_pos)
    }

    fn at(buf: &'a [u8], pos: usize) -> Result<Self, DsimError> {
        if pos < 4 || pos + 4 > buf.len() {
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
        Ok(String::from_utf8_lossy(&self.buf[start..end]).into_owned())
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

    // Validate DLDataType (code=2 float, bits=32, lanes=1) and DLDevice (CPU=1)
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
        out.push(f32::from_le_bytes(bytes));
    }
    Ok(out)
}

/// Decode an `isaac.Time` FlatBuffers payload.
pub fn decode_wire_time(buf: &[u8]) -> Result<WireTime, DsimError> {
    let tbl = FbTable::root(buf, None)?;
    let time_ns = match tbl.field_offset(4)? {
        Some(pos) => read_i64(tbl.buf, pos)?,
        None => 0,
    };
    let acqtime_ns = match tbl.field_offset(6)? {
        Some(pos) => read_i64(tbl.buf, pos)?,
        None => 0,
    };
    Ok(WireTime {
        time_ns,
        acqtime_ns,
    })
}

/// Decode an `isaac.JointState` FlatBuffers payload.
pub fn decode_wire_joint_state(buf: &[u8]) -> Result<WireJointState, DsimError> {
    let tbl = FbTable::root(buf, None)?;
    let (timestamp_ns, frame_id) = read_header(&tbl, 4)?;
    let mut names = Vec::new();
    if let Some((start, len)) = tbl.vector(6)? {
        for i in 0..len {
            names.push(tbl.read_string_at_ref(start + i * 4)?);
        }
    }
    let position = read_f32_tensor(&tbl, 8, true)?;
    let velocity = read_f32_tensor(&tbl, 10, true)?;
    let effort = read_f32_tensor(&tbl, 14, false)?;
    if position.len() != velocity.len() || (!effort.is_empty() && effort.len() != position.len()) {
        return Err(DsimError::WireDecode(format!(
            "JointState length mismatch: pos={}, vel={}, eff={}",
            position.len(),
            velocity.len(),
            effort.len()
        )));
    }
    if !names.is_empty() && names.len() != position.len() {
        return Err(DsimError::WireDecode(format!(
            "JointState name count {} != position count {}",
            names.len(),
            position.len()
        )));
    }
    Ok(WireJointState {
        timestamp_ns,
        frame_id,
        names,
        position,
        velocity,
        effort,
    })
}

/// Decode an `isaac.Image` metadata FlatBuffers payload.
pub fn decode_wire_image_meta(buf: &[u8]) -> Result<WireImageMeta, DsimError> {
    let tbl = FbTable::root(buf, None)?;
    let (timestamp_ns, frame_id) = read_header(&tbl, 4)?;
    let height = match tbl.field_offset(6)? {
        Some(pos) => read_i32(tbl.buf, pos)?,
        None => 0,
    };
    let width = match tbl.field_offset(8)? {
        Some(pos) => read_i32(tbl.buf, pos)?,
        None => 0,
    };
    let encoding_id = match tbl.field_offset(10)? {
        Some(pos) => *tbl
            .buf
            .get(pos)
            .ok_or_else(|| DsimError::WireDecode("image encoding OOB".into()))?,
        None => 0,
    };
    if width <= 0 || height <= 0 {
        return Err(DsimError::WireDecode(format!(
            "invalid image dimensions {width}x{height}"
        )));
    }
    let encoding = match encoding_id {
        0 => "custom",
        1 => "rgb8",
        2 => "rgba8",
        3 => "bgr8",
        4 => "bgra8",
        5 => "r8_g8_b8",
        6 => "b8_g8_r8",
        7 => "mono8",
        8 => "mono16",
        9 => "mono32",
        10 => "mono32f",
        _ => "unknown",
    }
    .to_string();
    Ok(WireImageMeta {
        timestamp_ns,
        frame_id,
        width: width as u32,
        height: height as u32,
        encoding_id,
        encoding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn fnv1a_tags_match_dora_isaac_sim_ucx_exactly() {
        assert_eq!(fnv1a_32("isaac.JointState"), 0xE2E1_A077);
        assert_eq!(fnv1a_32("isaac.JointCommand"), 0x3AD7_08D3);
        assert_eq!(fnv1a_32("isaac.Time"), 0xB1EB_CEDF);
        assert_eq!(fnv1a_32("isaac.Image"), 0x1018_C86B);
        assert_eq!(fnv1a_32("isaac.Imu"), 0x59EF_B15F);
        assert_eq!(TAG_JOINT_STATE, 0xE2E1_A077);
        assert_eq!(TAG_JOINT_COMMAND, 0x3AD7_08D3);
        assert_eq!(TAG_TIME, 0xB1EB_CEDF);
        assert_eq!(TAG_IMAGE, 0x1018_C86B);
        assert_eq!(TAG_IMU, 0x59EF_B15F);
    }

    #[test]
    fn dsim_concatenated_multi_frame_stream_decode() {
        let f1 = DsimFrame::new(TAG_JOINT_STATE, vec![1, 2, 3], vec![]);
        let f2 = DsimFrame::new(TAG_TIME, vec![4, 5, 6, 7], vec![]);
        let f3 = DsimFrame::new(TAG_IMAGE, vec![8, 9], vec![0x10, 0x20, 0x30]);

        let mut stream = Vec::new();
        stream.extend_from_slice(&encode_frame(&f1).unwrap());
        stream.extend_from_slice(&encode_frame(&f2).unwrap());
        stream.extend_from_slice(&encode_frame(&f3).unwrap());

        let (d1, n1) = decode_frame(&stream).unwrap();
        let (d2, n2) = decode_frame(&stream[n1..]).unwrap();
        let (d3, n3) = decode_frame(&stream[n1 + n2..]).unwrap();
        assert_eq!(n1 + n2 + n3, stream.len());
        assert_eq!((d1, d2, d3), (f1.clone(), f2.clone(), f3.clone()));

        let mut cursor = Cursor::new(&stream);
        assert_eq!(read_frame(&mut cursor).unwrap(), f1);
        assert_eq!(read_frame(&mut cursor).unwrap(), f2);
        assert_eq!(read_frame(&mut cursor).unwrap(), f3);
        assert!(matches!(read_frame(&mut cursor), Err(DsimError::UnexpectedEof)));
    }

    #[test]
    fn dsim_frame_roundtrip_and_wire_header_layout() {
        let frame = DsimFrame::new(TAG_IMAGE, vec![1, 2, 3, 4, 5], vec![0xAA, 0xBB, 0xCC]);
        let wire = encode_frame(&frame).expect("encode should succeed");
        assert_eq!(&wire[0..4], b"DSIM");
        assert_eq!(u32::from_le_bytes(wire[4..8].try_into().unwrap()), TAG_IMAGE);
        assert_eq!(u32::from_le_bytes(wire[8..12].try_into().unwrap()), 5);
        assert_eq!(u32::from_le_bytes(wire[12..16].try_into().unwrap()), 3);
        assert_eq!(wire.len(), 16 + 5 + 3);

        let (decoded, consumed) = decode_frame(&wire).expect("decode should succeed");
        assert_eq!(consumed, wire.len());
        assert_eq!(decoded, frame);

        let mut cursor = Cursor::new(&wire);
        let streamed = read_frame(&mut cursor).expect("read_frame should succeed");
        assert_eq!(streamed, frame);
    }

    #[test]
    fn dsim_rejects_bad_magic_oversized_and_truncated() {
        let mut wire = encode_frame(&DsimFrame::new(TAG_TIME, vec![9, 8], vec![])).unwrap();
        // 1) Bad magic
        wire[0] = b'X';
        assert!(matches!(decode_frame(&wire), Err(DsimError::BadMagic(_))));
        let mut cur = Cursor::new(&wire);
        assert!(matches!(read_frame(&mut cur), Err(DsimError::BadMagic(_))));

        // 2) Oversized meta_len (> 16 MiB)
        let mut bad_meta = [0u8; DSIM_HEADER_SIZE];
        bad_meta[0..4].copy_from_slice(&DSIM_MAGIC);
        bad_meta[4..8].copy_from_slice(&TAG_TIME.to_le_bytes());
        bad_meta[8..12].copy_from_slice(&((MAX_META_LEN as u32) + 1).to_le_bytes());
        assert!(matches!(
            decode_frame(&bad_meta),
            Err(DsimError::MetaTooLarge { .. })
        ));
        let mut cur = Cursor::new(&bad_meta);
        assert!(matches!(
            read_frame(&mut cur),
            Err(DsimError::MetaTooLarge { .. })
        ));

        // 3) Oversized blob_len (> 64 MiB)
        let mut bad_blob = [0u8; DSIM_HEADER_SIZE];
        bad_blob[0..4].copy_from_slice(&DSIM_MAGIC);
        bad_blob[4..8].copy_from_slice(&TAG_IMAGE.to_le_bytes());
        bad_blob[12..16].copy_from_slice(&((MAX_BLOB_LEN as u32) + 1).to_le_bytes());
        assert!(matches!(
            decode_frame(&bad_blob),
            Err(DsimError::BlobTooLarge { .. })
        ));

        // 4) Truncated header
        assert!(matches!(
            decode_frame(&[b'D', b'S', b'I']),
            Err(DsimError::TruncatedHeader { got: 3 })
        ));

        // 5) Truncated payload / EOF
        let good = encode_frame(&DsimFrame::new(TAG_JOINT_STATE, vec![1, 2, 3, 4], vec![5, 6])).unwrap();
        let truncated = &good[..good.len() - 2];
        assert!(matches!(
            decode_frame(truncated),
            Err(DsimError::TruncatedPayload { .. })
        ));
        let mut cur = Cursor::new(truncated);
        assert!(matches!(read_frame(&mut cur), Err(DsimError::UnexpectedEof)));
    }
}
