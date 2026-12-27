//! Zero-alloc pure-Rust `1344x480` RGB8 triple-view compositor, cockpit HUD, and JPEG encoder.
//!
//! Operates strictly in RGB8 matching `NexusPreview.rgb` and `jpeg_encoder::ColorType::Rgb`.

use crate::unified_orchestration::{CaptureStage, StartGateStatus, UnifiedOrchSnapshot};
use dorobot_studio_core::{
    api::nexus::NexusPreview,
    arp_backend::ArpState,
    guided_session::GuidedState,
};
use jpeg_encoder::{ColorType, Encoder};

pub const CANVAS_W: usize = 1344;
pub const CANVAS_H: usize = 480;

pub const PANE_HEAD: (usize, usize, usize, usize) = (352, 0, 640, 480);
pub const PANE_LEFT_WRIST: (usize, usize, usize, usize) = (0, 240, 320, 240);
pub const PANE_RIGHT_WRIST: (usize, usize, usize, usize) = (1024, 240, 320, 240);

// RGB8 palette (converted from OpenCV BGR constants in legacy pico4_webxr_server.py).
pub const WHITE: [u8; 3] = [238, 238, 238];
pub const GREEN: [u8; 3] = [120, 225, 95];
pub const AMBER: [u8; 3] = [255, 190, 70];
pub const RED: [u8; 3] = [255, 85, 85];
pub const OUTER_RING: [u8; 3] = [155, 130, 110];
pub const CROSSHAIR: [u8; 3] = [140, 210, 140];
pub const LAMP_BG: [u8; 3] = [12, 16, 22];

const LINE_HEIGHT: usize = 38;
const MARGIN: usize = 10;

/// Compact 5x7 uppercase/ASCII bitmap glyphs encoded as 7 row bytes (MSB of low 5 bits = left col).
/// Covers ASCII 0x20..=0x7E (lowercase falls back to uppercase or clean 5x7 shapes).
const FONT_5X7: [[u8; 7]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // ' '
    [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04], // '!'
    [0x0A, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00], // '"'
    [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A], // '#'
    [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04], // '$'
    [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03], // '%'
    [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D], // '&'
    [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00], // '\''
    [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02], // '('
    [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08], // ')'
    [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00], // '*'
    [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00], // '+'
    [0x00, 0x00, 0x00, 0x00, 0x0C, 0x04, 0x08], // ','
    [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00], // '-'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C], // '.'
    [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x00], // '/'
    [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E], // '0'
    [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E], // '1'
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F], // '2'
    [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E], // '3'
    [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02], // '4'
    [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E], // '5'
    [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E], // '6'
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08], // '7'
    [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E], // '8'
    [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C], // '9'
    [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00], // ':'
    [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08], // ';'
    [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02], // '<'
    [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00], // '='
    [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08], // '>'
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04], // '?'
    [0x0E, 0x11, 0x01, 0x0D, 0x15, 0x15, 0x0E], // '@'
    [0x0E, 0x11, 0x11, 0x11, 0x1F, 0x11, 0x11], // 'A'
    [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E], // 'B'
    [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E], // 'C'
    [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C], // 'D'
    [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F], // 'E'
    [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10], // 'F'
    [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F], // 'G'
    [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11], // 'H'
    [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E], // 'I'
    [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C], // 'J'
    [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11], // 'K'
    [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F], // 'L'
    [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11], // 'M'
    [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11], // 'N'
    [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E], // 'O'
    [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10], // 'P'
    [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D], // 'Q'
    [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11], // 'R'
    [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E], // 'S'
    [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04], // 'T'
    [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E], // 'U'
    [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04], // 'V'
    [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11], // 'W'
    [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11], // 'X'
    [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04], // 'Y'
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F], // 'Z'
    [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E], // '['
    [0x00, 0x10, 0x08, 0x04, 0x02, 0x01, 0x00], // '\\'
    [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E], // ']'
    [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00], // '^'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F], // '_'
    [0x08, 0x04, 0x02, 0x00, 0x00, 0x00, 0x00], // '`'
    [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F], // 'a'
    [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x1E], // 'b'
    [0x00, 0x00, 0x0E, 0x10, 0x10, 0x11, 0x0E], // 'c'
    [0x01, 0x01, 0x0D, 0x13, 0x11, 0x11, 0x0F], // 'd'
    [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E], // 'e'
    [0x06, 0x09, 0x08, 0x1C, 0x08, 0x08, 0x08], // 'f'
    [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x0E], // 'g'
    [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x11], // 'h'
    [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E], // 'i'
    [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C], // 'j'
    [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12], // 'k'
    [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E], // 'l'
    [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11], // 'm'
    [0x00, 0x00, 0x16, 0x19, 0x11, 0x11, 0x11], // 'n'
    [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E], // 'o'
    [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10], // 'p'
    [0x00, 0x00, 0x0D, 0x13, 0x0F, 0x01, 0x01], // 'q'
    [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10], // 'r'
    [0x00, 0x00, 0x0E, 0x10, 0x0E, 0x01, 0x1E], // 's'
    [0x08, 0x08, 0x1C, 0x08, 0x08, 0x09, 0x06], // 't'
    [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D], // 'u'
    [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04], // 'v'
    [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A], // 'w'
    [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11], // 'x'
    [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E], // 'y'
    [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F], // 'z'
    [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02], // '{'
    [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04], // '|'
    [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08], // '}'
    [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00], // '~'
];

pub struct TripleViewCompositor {
    canvas: Vec<u8>,
    jpeg_buf: Vec<u8>,
    jpeg_quality: u8,
}

impl TripleViewCompositor {
    pub fn new(jpeg_quality: u8) -> Self {
        Self {
            canvas: vec![0u8; CANVAS_W * CANVAS_H * 3],
            jpeg_buf: Vec::with_capacity(128 * 1024),
            jpeg_quality: jpeg_quality.clamp(40, 95),
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn canvas_rgb(&self) -> &[u8] {
        &self.canvas
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compose_rgb(
        &mut self,
        head: Option<&NexusPreview>,
        left_wrist: Option<&NexusPreview>,
        right_wrist: Option<&NexusPreview>,
        snap: &UnifiedOrchSnapshot,
        live_gate: Option<&StartGateStatus>,
        stale_cams: &[&str],
        missing_cams: &[&str],
    ) -> &[u8] {
        self.canvas.fill(0);
        if let Some(p) = head {
            fit_rgb_into_pane(&mut self.canvas, p, PANE_HEAD);
        }
        if let Some(p) = left_wrist {
            fit_rgb_into_pane(&mut self.canvas, p, PANE_LEFT_WRIST);
        }
        if let Some(p) = right_wrist {
            fit_rgb_into_pane(&mut self.canvas, p, PANE_RIGHT_WRIST);
        }

        let eff_gate = live_gate.unwrap_or(&snap.start_gate);
        let (rec, gate, phase, robot) = normalize_hud_state(snap, eff_gate);
        let rec_color = if rec == "READY_START" {
            if eff_gate.ready { GREEN } else { AMBER }
        } else {
            state_color(&rec)
        };
        draw_lines(
            &mut self.canvas,
            (0, 0, 320, 240),
            &[
                (format!("REC {rec}"), rec_color),
                (format!("GATE {gate}"), state_color(&gate)),
                (format!("PHASE {phase}"), WHITE),
                (format!("ROBOT {robot}"), WHITE),
            ],
        );
        draw_lines(
            &mut self.canvas,
            (1024, 0, 320, 240),
            &[
                ("A: REC START/STOP".into(), WHITE),
                ("HOLD B: DISCARD".into(), WHITE),
                ("X: E-STOP".into(), WHITE),
                ("Y: MARK / RE-CENTER".into(), WHITE),
            ],
        );

        let is_ready_stage = snap.capture_stage == CaptureStage::ReadyToStart;
        for cam in stale_cams {
            if let Some(pane) = pane_for_name(cam) {
                mark_pane(&mut self.canvas, pane, "STALE", *cam == "head" && is_ready_stage);
            }
        }
        for cam in missing_cams {
            if let Some(pane) = pane_for_name(cam) {
                mark_pane(&mut self.canvas, pane, "NO IMAGE", *cam == "head" && is_ready_stage);
            }
        }

        let mut msgs: Vec<(String, [u8; 3])> = Vec::new();
        if let Some(err) = snap.last_error.as_deref().filter(|s| !s.is_empty()) {
            let short: String = err.chars().take(56).collect();
            msgs.push((short, RED));
        } else if snap.arp_state == ArpState::Estopped {
            msgs.push(("E-STOP ACTIVE: PRESS RESET TO REARM".into(), RED));
        } else if !snap.vr_pose.calibrated {
            msgs.push(("NOT CALIBRATED: PRESS CALIBRATE XR IN STUDIO".into(), AMBER));
        } else if rec == "REVIEW_READY" {
            msgs.push(("REVIEW READY: A = SAVE | HOLD B (1S) = DISCARD".into(), AMBER));
        } else if rec == "RECORDING" {
            let (hx, _, hw, _) = PANE_HEAD;
            scale_rect(&mut self.canvas, hx, 0, hx + hw, 32, 25);
            fill_circle(&mut self.canvas, (hx + 18) as i32, 16, 6, RED);
            let bar_txt = format!(
                "REC EP:{}  STEP:{}  [Y:MARK | A:STOP]",
                snap.completed_episodes, snap.active_step_index
            );
            let (shown, scale) = fit_text(&bar_txt, hw - 44);
            draw_text(&mut self.canvas, &shown, (hx + 34) as i32, 9, scale, WHITE);
        } else if is_ready_stage {
            draw_cockpit_alignment_hud(&mut self.canvas, eff_gate);
        } else if snap.sim_workspace.task_success {
            msgs.push(("TASK SUCCESS".into(), GREEN));
        }

        if !msgs.is_empty() {
            let (x, _, w, _) = PANE_HEAD;
            let bh = LINE_HEIGHT * msgs.len().min(2) + 4;
            scale_rect(&mut self.canvas, x, 0, x + w, bh, 25);
            draw_lines(&mut self.canvas, (x, 0, w, bh), &msgs[..msgs.len().min(2)]);
        }

        &self.canvas
    }

    pub fn encode_jpeg(&mut self) -> Result<&[u8], String> {
        self.jpeg_buf.clear();
        let encoder = Encoder::new(&mut self.jpeg_buf, self.jpeg_quality);
        encoder
            .encode(&self.canvas, CANVAS_W as u16, CANVAS_H as u16, ColorType::Rgb)
            .map_err(|e| format!("jpeg encode failed: {e}"))?;
        Ok(&self.jpeg_buf)
    }
}

pub fn select_profile_camera<'a>(
    snap: &'a UnifiedOrchSnapshot,
    slot: &str,
) -> Option<&'a std::sync::Arc<NexusPreview>> {
    let keys: &[&str] = match slot {
        "head" => &["head", "head_rgb", "camera_front_rgb"],
        "left_wrist" => &["left_wrist", "left_wrist_rgb"],
        "right_wrist" => &["right_wrist", "right_wrist_rgb", "camera_wrist_rgb"],
        _ => return None,
    };
    for k in keys {
        if let Some(p) = snap.dsim_cameras.get(*k) {
            return Some(p);
        }
    }
    None
}

fn pane_for_name(name: &str) -> Option<(usize, usize, usize, usize)> {
    match name {
        "head" => Some(PANE_HEAD),
        "left_wrist" => Some(PANE_LEFT_WRIST),
        "right_wrist" => Some(PANE_RIGHT_WRIST),
        _ => None,
    }
}

fn state_color(state: &str) -> [u8; 3] {
    match state {
        "RECORDING" | "ERROR" | "ESTOPPED" => RED,
        "REVIEW_READY" => AMBER,
        "TELEOP" => GREEN,
        _ => WHITE,
    }
}

pub fn normalize_hud_state(
    snap: &UnifiedOrchSnapshot,
    eff_gate: &StartGateStatus,
) -> (String, String, String, String) {
    let rec_raw = snap
        .recorder_status
        .as_ref()
        .map(|r| format!("{:?}", r.state).to_ascii_uppercase())
        .unwrap_or_default();
    let mut rec = if rec_raw == "RECORDING" || snap.guided_state == GuidedState::Recording {
        "RECORDING".to_string()
    } else if rec_raw == "REVIEWREADY" || rec_raw == "REVIEW_READY" || snap.guided_state == GuidedState::ReviewReady {
        "REVIEW_READY".to_string()
    } else if rec_raw == "UPLOADED" || snap.guided_state == GuidedState::Uploaded {
        "UPLOADED".to_string()
    } else if rec_raw == "ERROR" || snap.guided_state == GuidedState::Error {
        "ERROR".to_string()
    } else if !rec_raw.is_empty() {
        rec_raw
    } else {
        "IDLE".to_string()
    };

    let gate = match snap.arp_state {
        ArpState::TeleopEnabled => "TELEOP",
        ArpState::Estopped => "ESTOPPED",
        ArpState::ReleasePending => "RELEASING",
        ArpState::LeaseHeld => "LEASE",
        ArpState::Connected => "READY",
        ArpState::Disconnected => "IDLE",
    }
    .to_string();

    let phase = if snap.arp_state == ArpState::Estopped {
        "STOPPED"
    } else if rec == "REVIEW_READY" {
        "REVIEW"
    } else if snap.capture_stage == CaptureStage::ReadyToStart
        && snap.arp_state == ArpState::TeleopEnabled
        && !matches!(rec.as_str(), "RECORDING" | "REVIEW_READY" | "ERROR")
    {
        rec = "READY_START".to_string();
        if eff_gate.ready {
            "READY_OK"
        } else {
            "ALIGN_10CM"
        }
    } else if snap.arp_state == ArpState::TeleopEnabled && snap.vr_pose.calibrated {
        "FOLLOW"
    } else if snap.arp_state == ArpState::TeleopEnabled {
        "WAIT_CAL"
    } else {
        "IDLE"
    }
    .to_string();

    let prof = if snap.profile_id.is_empty() {
        "G1"
    } else {
        snap.profile_id.as_str()
    };
    let short = if prof.to_ascii_lowercase().contains("g1") {
        "G1-23".to_string()
    } else {
        prof.chars().take(8).collect::<String>().to_ascii_uppercase()
    };
    (rec, gate, phase, format!("{short} EP:{}", snap.completed_episodes))
}

fn fit_rgb_into_pane(canvas: &mut [u8], preview: &NexusPreview, pane: (usize, usize, usize, usize)) {
    let sw = preview.width as usize;
    let sh = preview.height as usize;
    let (px, py, pw, ph) = pane;
    if sw == 0 || sh == 0 || preview.rgb.len() < sw * sh * 3 {
        return;
    }
    // Fast path: exact dimensions row memcpy.
    if sw == pw && sh == ph {
        for r in 0..sh {
            let src_off = r * sw * 3;
            let dst_off = ((py + r) * CANVAS_W + px) * 3;
            canvas[dst_off..dst_off + sw * 3].copy_from_slice(&preview.rgb[src_off..src_off + sw * 3]);
        }
        return;
    }
    // Fast path: exact 2x2 box-filter downsample (640x480 -> 320x240).
    if sw == pw * 2 && sh == ph * 2 {
        for r in 0..ph {
            let s0 = (r * 2) * sw * 3;
            let s1 = (r * 2 + 1) * sw * 3;
            let dst_row = ((py + r) * CANVAS_W + px) * 3;
            for c in 0..pw {
                let c0 = c * 6;
                let c1 = c0 + 3;
                for ch in 0..3 {
                    let sum = u16::from(preview.rgb[s0 + c0 + ch])
                        + u16::from(preview.rgb[s0 + c1 + ch])
                        + u16::from(preview.rgb[s1 + c0 + ch])
                        + u16::from(preview.rgb[s1 + c1 + ch]);
                    canvas[dst_row + c * 3 + ch] = (sum >> 2) as u8;
                }
            }
        }
        return;
    }
    // General aspect-fit bilinear letterbox (16.16 fixed point).
    let scale = (pw as f64 / sw as f64).min(ph as f64 / sh as f64);
    let nw = ((sw as f64 * scale).round() as usize).clamp(1, pw);
    let nh = ((sh as f64 * scale).round() as usize).clamp(1, ph);
    let x0 = px + (pw - nw) / 2;
    let y0 = py + (ph - nh) / 2;
    let step_x = if nw > 1 { ((sw - 1) << 16) / (nw - 1) } else { 0 };
    let step_y = if nh > 1 { ((sh - 1) << 16) / (nh - 1) } else { 0 };
    for r in 0..nh {
        let sy_fp = r * step_y;
        let sy0 = (sy_fp >> 16).min(sh - 1);
        let sy1 = (sy0 + 1).min(sh - 1);
        let fy = (sy_fp & 0xFFFF) as u32;
        let ify = 65536 - fy;
        let dst_row = ((y0 + r) * CANVAS_W + x0) * 3;
        for c in 0..nw {
            let sx_fp = c * step_x;
            let sx0 = (sx_fp >> 16).min(sw - 1);
            let sx1 = (sx0 + 1).min(sw - 1);
            let fx = (sx_fp & 0xFFFF) as u32;
            let ifx = 65536 - fx;
            let i00 = (sy0 * sw + sx0) * 3;
            let i10 = (sy0 * sw + sx1) * 3;
            let i01 = (sy1 * sw + sx0) * 3;
            let i11 = (sy1 * sw + sx1) * 3;
            for ch in 0..3 {
                let top = u32::from(preview.rgb[i00 + ch]) * ifx + u32::from(preview.rgb[i10 + ch]) * fx;
                let bot = u32::from(preview.rgb[i01 + ch]) * ifx + u32::from(preview.rgb[i11 + ch]) * fx;
                canvas[dst_row + c * 3 + ch] = (((top >> 16) * ify + (bot >> 16) * fy) >> 16) as u8;
            }
        }
    }
}

#[inline]
fn put_px(canvas: &mut [u8], x: i32, y: i32, color: [u8; 3]) {
    if x >= 0 && y >= 0 && (x as usize) < CANVAS_W && (y as usize) < CANVAS_H {
        let off = (y as usize * CANVAS_W + x as usize) * 3;
        canvas[off] = color[0];
        canvas[off + 1] = color[1];
        canvas[off + 2] = color[2];
    }
}

fn fill_rect(canvas: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, color: [u8; 3]) {
    let x0 = x0.min(CANVAS_W);
    let x1 = x1.min(CANVAS_W);
    let y0 = y0.min(CANVAS_H);
    let y1 = y1.min(CANVAS_H);
    for y in y0..y1 {
        let row = y * CANVAS_W * 3;
        for x in x0..x1 {
            let off = row + x * 3;
            canvas[off] = color[0];
            canvas[off + 1] = color[1];
            canvas[off + 2] = color[2];
        }
    }
}

fn scale_rect(canvas: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, pct: u16) {
    let x0 = x0.min(CANVAS_W);
    let x1 = x1.min(CANVAS_W);
    let y0 = y0.min(CANVAS_H);
    let y1 = y1.min(CANVAS_H);
    for y in y0..y1 {
        let row = y * CANVAS_W * 3;
        for x in x0..x1 {
            let off = row + x * 3;
            canvas[off] = (u16::from(canvas[off]) * pct / 100) as u8;
            canvas[off + 1] = (u16::from(canvas[off + 1]) * pct / 100) as u8;
            canvas[off + 2] = (u16::from(canvas[off + 2]) * pct / 100) as u8;
        }
    }
}

fn scale_disc(canvas: &mut [u8], cx: i32, cy: i32, r: i32, pct: u16) {
    let r2 = r * r;
    let x0 = (cx - r).max(0);
    let x1 = (cx + r).min(CANVAS_W as i32 - 1);
    let y0 = (cy - r).max(0);
    let y1 = (cy + r).min(CANVAS_H as i32 - 1);
    for y in y0..=y1 {
        let dy = y - cy;
        for x in x0..=x1 {
            let dx = x - cx;
            if dx * dx + dy * dy <= r2 {
                let off = (y as usize * CANVAS_W + x as usize) * 3;
                canvas[off] = (u16::from(canvas[off]) * pct / 100) as u8;
                canvas[off + 1] = (u16::from(canvas[off + 1]) * pct / 100) as u8;
                canvas[off + 2] = (u16::from(canvas[off + 2]) * pct / 100) as u8;
            }
        }
    }
}

fn draw_rect_border(
    canvas: &mut [u8],
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    thick: usize,
    color: [u8; 3],
) {
    let t = thick.max(1);
    fill_rect(canvas, x0, y0, x1 + 1, y0 + t, color);
    fill_rect(canvas, x0, y1.saturating_sub(t - 1), x1 + 1, y1 + 1, color);
    fill_rect(canvas, x0, y0, x0 + t, y1 + 1, color);
    fill_rect(canvas, x1.saturating_sub(t - 1), y0, x1 + 1, y1 + 1, color);
}

fn fill_circle(canvas: &mut [u8], cx: i32, cy: i32, r: i32, color: [u8; 3]) {
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                put_px(canvas, cx + dx, cy + dy, color);
            }
        }
    }
}

fn draw_circle(canvas: &mut [u8], cx: i32, cy: i32, r: i32, thick: i32, color: [u8; 3]) {
    let steps = (r * 8).max(32);
    let half = (thick / 2).max(0);
    for i in 0..steps {
        let ang = (i as f64 / steps as f64) * std::f64::consts::TAU;
        let px = cx + (r as f64 * ang.cos()).round() as i32;
        let py = cy + (r as f64 * ang.sin()).round() as i32;
        if half == 0 {
            put_px(canvas, px, py, color);
        } else {
            fill_circle(canvas, px, py, half, color);
        }
    }
}

fn draw_dashed_circle(canvas: &mut [u8], cx: i32, cy: i32, r: i32, color: [u8; 3]) {
    for start_deg in (0..360).step_by(15) {
        for sub in 0..20 {
            let deg = start_deg as f64 + (sub as f64) * 0.5;
            let rad = deg.to_radians();
            let px = cx + (r as f64 * rad.cos()).round() as i32;
            let py = cy + (r as f64 * rad.sin()).round() as i32;
            fill_circle(canvas, px, py, 1, color);
        }
    }
}

fn draw_line(canvas: &mut [u8], x0: i32, y0: i32, x1: i32, y1: i32, thick: i32, color: [u8; 3]) {
    let dx = (x1 - x0) as f64;
    let dy = (y1 - y0) as f64;
    let steps = dx.abs().max(dy.abs()).ceil() as i32;
    let half = (thick / 2).max(0);
    if steps == 0 {
        put_px(canvas, x0, y0, color);
        return;
    }
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let x = (x0 as f64 + dx * t).round() as i32;
        let y = (y0 as f64 + dy * t).round() as i32;
        if half == 0 {
            put_px(canvas, x, y, color);
        } else {
            fill_circle(canvas, x, y, half, color);
        }
    }
}

fn draw_arrow(canvas: &mut [u8], x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 3]) {
    draw_line(canvas, x0, y0, x1, y1, 2, color);
    let dx = (x1 - x0) as f64;
    let dy = (y1 - y0) as f64;
    let len = dx.hypot(dy);
    if len < 1.0 {
        return;
    }
    let tip = (len * 0.22).clamp(6.0, 14.0);
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let ax = (x1 as f64 - ux * tip + px * tip * 0.45).round() as i32;
    let ay = (y1 as f64 - uy * tip + py * tip * 0.45).round() as i32;
    let bx = (x1 as f64 - ux * tip - px * tip * 0.45).round() as i32;
    let by = (y1 as f64 - uy * tip - py * tip * 0.45).round() as i32;
    draw_line(canvas, x1, y1, ax, ay, 2, color);
    draw_line(canvas, x1, y1, bx, by, 2, color);
}

fn text_pixel_width(text: &str, scale: usize) -> usize {
    if text.is_empty() {
        0
    } else {
        text.len() * 6 * scale - scale
    }
}

fn fit_text(text: &str, max_width: usize) -> (String, usize) {
    let mut clean: String = text
        .chars()
        .take(80)
        .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
        .collect();
    let scale = if text_pixel_width(&clean, 2) <= max_width {
        2
    } else {
        1
    };
    while !clean.is_empty() && text_pixel_width(&clean, scale) > max_width {
        if clean.len() <= 4 {
            break;
        }
        clean.truncate(clean.len() - 4);
        clean.push_str("...");
    }
    (clean, scale)
}

fn draw_text(canvas: &mut [u8], text: &str, x: i32, y: i32, scale: usize, color: [u8; 3]) {
    let mut cur_x = x;
    let s = scale.max(1) as i32;
    for b in text.bytes() {
        let idx = if (0x20..=0x7E).contains(&b) {
            (b - 0x20) as usize
        } else {
            (b'?' - 0x20) as usize
        };
        let glyph = FONT_5X7[idx];
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for dy in 0..s {
                        for dx in 0..s {
                            put_px(canvas, cur_x + col * s + dx, y + row as i32 * s + dy, color);
                        }
                    }
                }
            }
        }
        cur_x += 6 * s;
    }
}

fn draw_lines(canvas: &mut [u8], box_rect: (usize, usize, usize, usize), lines: &[(String, [u8; 3])]) {
    let (x, y, w, h) = box_rect;
    let max_lines = (h / LINE_HEIGHT).max(1);
    for (idx, (text, color)) in lines.iter().take(max_lines).enumerate() {
        let (shown, scale) = fit_text(text, w.saturating_sub(2 * MARGIN));
        let top_y = (y + 14 + idx * LINE_HEIGHT) as i32;
        draw_text(canvas, &shown, (x + MARGIN) as i32, top_y, scale, *color);
    }
}

fn mark_pane(canvas: &mut [u8], pane: (usize, usize, usize, usize), label: &str, top_align: bool) {
    let (x, y, w, h) = pane;
    draw_rect_border(canvas, x + 2, y + 2, x + w - 3, y + h - 3, 4, RED);
    let tw = text_pixel_width(label, 2);
    let bx = x + 6;
    let bw = tw + 20;
    let bh = 36;
    let by = if top_align { y + 6 } else { y + h - 42 };
    scale_rect(canvas, bx, by, bx + bw, by + bh, 25);
    draw_text(canvas, label, (bx + 10) as i32, (by + 11) as i32, 2, RED);
}

fn direction_hint_ascii(delta: [f64; 3]) -> &'static str {
    let mx = -delta[0];
    let my = -delta[1];
    let mz = -delta[2];
    let ax = mx.abs();
    let ay = my.abs();
    let az = mz.abs();
    if ax.max(ay).max(az) < 0.01 {
        return "";
    }
    if ax >= ay && ax >= az {
        if mx > 0.0 { "->" } else { "<-" }
    } else if ay >= ax && ay >= az {
        if my > 0.0 { "UP" } else { "DN" }
    } else if mz < 0.0 {
        "FWD"
    } else {
        "BACK"
    }
}

fn draw_cockpit_alignment_hud(canvas: &mut [u8], gate: &StartGateStatus) {
    let r_safe = 68i32;
    let r_outer = 112i32;
    let cy = 216i32;

    for (tag, cx, err_opt, delta_opt) in [
        ("L", 512i32, gate.left_err_m, gate.left_delta_local),
        ("R", 832i32, gate.right_err_m, gate.right_delta_local),
    ] {
        scale_disc(canvas, cx, cy, r_outer, 45);
        draw_dashed_circle(canvas, cx, cy, r_safe, GREEN);
        draw_circle(canvas, cx, cy, r_outer, 1, OUTER_RING);
        draw_line(canvas, cx - 10, cy, cx + 10, cy, 1, CROSSHAIR);
        draw_line(canvas, cx, cy - 10, cx, cy + 10, 1, CROSSHAIR);

        let (in_ok, readout, rcol) = if let (Some(err_m), Some(delta)) = (err_opt, delta_opt) {
            let dx = f64::from(delta[0]);
            let dy = f64::from(delta[1]);
            let dz = f64::from(delta[2]);
            let r_xy = dx.hypot(dy);
            let pix_r = ((f64::from(err_m) / 0.10) * r_safe as f64).min((r_outer - 10) as f64);
            let (ux, uy) = if r_xy > 1e-4 {
                (dx / r_xy, -dy / r_xy)
            } else if dz.abs() > 1e-4 {
                (0.0, if dz < 0.0 { -1.0 } else { 1.0 })
            } else {
                (0.0, 0.0)
            };
            let dot_x = cx + (ux * pix_r).round() as i32;
            let dot_y = cy + (uy * pix_r).round() as i32;
            let ok = f64::from(err_m) <= 0.10 + 1e-6 && gate.grip_released && gate.trigger_released;
            let dot_col = if ok {
                GREEN
            } else if f64::from(err_m) <= 0.25 && gate.grip_released && gate.trigger_released {
                AMBER
            } else {
                RED
            };
            if pix_r > 14.0 {
                draw_arrow(canvas, dot_x, dot_y, cx, cy, dot_col);
            }
            fill_circle(canvas, dot_x, dot_y, 9, dot_col);
            draw_circle(canvas, dot_x, dot_y, 11, 1, WHITE);
            let cm = (f64::from(err_m) * 100.0).round() as i32;
            if ok {
                (true, format!("{tag}: {cm}cm OK"), GREEN)
            } else {
                let arrow = direction_hint_ascii(delta);
                let txt = format!("{tag}: {cm}cm {arrow}").trim().to_string();
                (false, txt, dot_col)
            }
        } else {
            (false, format!("{tag}: NO REF"), AMBER)
        };

        let (shown, scale) = fit_text(&readout, 210);
        let tw = text_pixel_width(&shown, scale);
        let th = 7 * scale;
        let tx = cx - (tw as i32) / 2 - if in_ok { 10 } else { 0 };
        let ty = cy + r_outer + 14;
        let bx0 = (tx - 8).max(354) as usize;
        let by0 = (ty - 6).max(0) as usize;
        let bx1 = (tx + tw as i32 + if in_ok { 28 } else { 8 }).min(990) as usize;
        let by1 = (ty + th as i32 + 6).min(CANVAS_H as i32) as usize;
        scale_rect(canvas, bx0, by0, bx1, by1, 30);
        draw_text(canvas, &shown, tx, ty, scale, rcol);
        if in_ok {
            let kx = tx + tw as i32 + 6;
            let ky = ty + (th as i32) / 2;
            draw_line(canvas, kx, ky, kx + 5, ky + 6, 2, GREEN);
            draw_line(canvas, kx + 5, ky + 6, kx + 14, ky - 6, 2, GREEN);
        }
    }

    if !gate.grip_released {
        let txt = "RELEASE GRIP";
        let tw = text_pixel_width(txt, 2);
        draw_text(canvas, txt, 672 - (tw as i32) / 2, 392, 2, RED);
    } else if !gate.trigger_released {
        let txt = "RELEASE TRIGGER";
        let tw = text_pixel_width(txt, 2);
        draw_text(canvas, txt, 672 - (tw as i32) / 2, 392, 2, RED);
    }

    let (lx0, ly0, lx1, ly1) = (372usize, 418usize, 972usize, 468usize);
    fill_rect(canvas, lx0, ly0, lx1, ly1, LAMP_BG);
    let (lamp_col, lamp_txt) = if gate.ready {
        (GREEN, "READY - PRESS [A] TO START")
    } else {
        let c = if !gate.grip_released || !gate.trigger_released {
            RED
        } else {
            AMBER
        };
        (c, "ALIGN HANDS (<=10cm) . [Y: RE-CENTER]")
    };
    draw_rect_border(canvas, lx0, ly0, lx1, ly1, 2, lamp_col);
    let (shown_l, scale_l) = fit_text(lamp_txt, (lx1 - lx0) - 24);
    let tw_l = text_pixel_width(&shown_l, scale_l);
    let th_l = 7 * scale_l;
    draw_text(
        canvas,
        &shown_l,
        ((lx0 + lx1 - tw_l) / 2) as i32,
        ((ly0 + ly1 - th_l) / 2) as i32,
        scale_l,
        lamp_col,
    );
}
