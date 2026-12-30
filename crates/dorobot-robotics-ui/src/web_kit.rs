//! Modern Web-SaaS design system primitives for DoRobot Studio (v2.0).
//!
//! Aligns visual polish with the studio design specification using native Makepad 2.0
//! widgets (`Svg`/`DrawSvg`, `Slider`, `RobotoMono` from `dorobot-ux`, `Card`, `Table`,
//! multi-column `Fill` grid rows) without modifying `Cargo.lock` or `dorobot-ux/tokens.rs`.

use makepad_widgets::*;

use crate::style::{append_web_child, clear_web_children};

// MIT-licensed Lucide 24×24 outline vector icon strings.
// `DrawSvg::color` overrides the painted color dynamically at draw time.
pub const ICON_BOT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 8V4H8"/><rect width="16" height="12" x="4" y="8" rx="2"/><path d="M2 14h2"/><path d="M20 14h2"/><path d="M15 13v2"/><path d="M9 13v2"/></svg>"##;
pub const ICON_CPU: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="16" height="16" x="4" y="4" rx="2"/><rect width="6" height="6" x="9" y="9" rx="1"/><path d="M15 2v2"/><path d="M15 20v2"/><path d="M2 15h2"/><path d="M2 9h2"/><path d="M20 15h2"/><path d="M20 9h2"/><path d="M9 2v2"/><path d="M9 20v2"/></svg>"##;
pub const ICON_HARD_DRIVE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="22" x2="2" y1="12" y2="12"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/><line x1="6" x2="6.01" y1="16" y2="16"/><line x1="10" x2="10.01" y1="16" y2="16"/></svg>"##;
pub const ICON_GAMEPAD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="6" x2="10" y1="11" y2="11"/><line x1="8" x2="8" y1="9" y2="13"/><line x1="15" x2="15.01" y1="12" y2="12"/><line x1="18" x2="18.01" y1="10" y2="10"/><path d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"/></svg>"##;
pub const ICON_BOX_3D: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5"/><path d="M12 22V12"/></svg>"##;
pub const ICON_WIFI: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h.01"/><path d="M2 8.82a15 15 0 0 1 20 0"/><path d="M5 12.859a10 10 0 0 1 14 0"/><path d="M8.5 16.429a5 5 0 0 1 7 0"/></svg>"##;
pub const ICON_SHIELD_CHECK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/><path d="m9 12 2 2 4-4"/></svg>"##;
pub const ICON_LAYERS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z"/><path d="m22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65"/><path d="m22 12.65-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65"/></svg>"##;
pub const ICON_ACTIVITY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"/></svg>"##;
pub const ICON_RADIO: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4.9 19.1C1 15.2 1 8.8 4.9 4.9"/><path d="M7.8 16.2c-2.3-2.3-2.3-6.1 0-8.5"/><circle cx="12" cy="12" r="2"/><path d="M16.2 7.8c2.3 2.3 2.3 6.1 0 8.5"/><path d="M19.1 4.9C23 8.8 23 15.1 19.1 19"/></svg>"##;
pub const ICON_ROTATE_CW: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/></svg>"##;

pub fn hex_vec4f(rgb: u32) -> Vec4f {
    vec4(
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
        1.0,
    )
}

/// Soft KPI icon-box palette `(bg_hex, icon_hex)` for tones:
/// 0 = sky, 1 = indigo, 2 = amber, 3 = emerald, 4 = rose, 5 = slate.
pub fn kpi_tone_colors(tone: u8, light: bool) -> (u32, u32) {
    match (tone, light) {
        (0, true) => (0xE0F2FE, 0x0284C7),
        (0, false) => (0x0C2D48, 0x38BDF8),
        (1, true) => (0xE0E7FF, 0x4F46E5),
        (1, false) => (0x1E1B4B, 0x818CF8),
        (2, true) => (0xFEF3C7, 0xB45309),
        (2, false) => (0x3D2E14, 0xFBBF24),
        (3, true) => (0xDCFCE7, 0x15803D),
        (3, false) => (0x143326, 0x4ADE80),
        (4, true) => (0xFFE4E6, 0xBE123C),
        (4, false) => (0x4C1D24, 0xFB7185),
        (_, true) => (0xF1F5F9, 0x475569),
        (_, false) => (0x212733, 0x9CA7B5),
    }
}

/// Load an inline SVG string into a `Svg` widget and tint it cleanly.
pub fn set_svg_icon(cx: &mut Cx, widget: &WidgetRef, svg_src: &str, color_rgb: u32) {
    if let Some(mut svg) = widget.borrow_mut::<Svg>() {
        svg.animating = false;
        svg.draw_svg.load_from_str(svg_src);
        svg.draw_svg.color = hex_vec4f(color_rgb);
        svg.draw_svg.redraw(cx);
    }
}

// Register the shared v2.0 Web-SaaS DSL component prototypes (`mod.widgets.web.*`).
script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*

    mod.widgets.web = {}

    // Crisp 1px horizontal divider inside cards / modals (RoboticsPage base so `paint_theme` updates `light`).
    mod.widgets.web.Hairline = mod.widgets.robotics.Page{
        width: Fill height: 1 show_bg: true
        draw_bg +: {
            pixel: fn() { return mix(#x2A313C, #xE2E6ED, self.light) }
        }
    }

    // Non-interactive 24×24 Lucide SVG icon widget (defaults to static / non-looping).
    mod.widgets.web.SvgIcon = Svg{
        width: 16 height: 16
        animating: false
    }

    // Soft tinted 36×36 rounded-xl icon badge container (used in KPI cards & modal headers).
    mod.widgets.web.IconTile = View{
        width: 36 height: 36
        align: Align{x: 0.5 y: 0.5}
        show_bg: true
        draw_bg +: {
            bg_color: instance(#xE0F2FE)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                sdf.fill(self.bg_color)
                return sdf.result
            }
        }
        icon := mod.widgets.web.SvgIcon{width: 18 height: 18}
    }

    // Bordered pill rail container matching Web-SaaS segmented tabs.
    mod.widgets.web.SegmentedRail = mod.widgets.robotics.Page{
        width: Fit height: Fit flow: Right{wrap: true}
        padding: 3.0 spacing: 3.0 show_bg: true
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 6.0)
                sdf.fill_keep(mix(#x161B22, #xFFFFFF, self.light))
                sdf.stroke(mix(#x2A313C, #xE2E6ED, self.light), 1.0)
                return sdf.result
            }
        }
    }

    // Monospace ID badge label (`RobotoMono-Regular.ttf` bundled in `dorobot-ux`).
    // Uses `robotics.Page` base so live Light/Dark toggles keep bg + text in sync (`P1-3`).
    mod.widgets.web.MonoChip = mod.widgets.robotics.Page{
        width: Fit max_width: 196.0 height: 22 flow: Right align: Align{x: 0.5 y: 0.5}
        padding: Inset{left: 8.0 right: 8.0 top: 0.0 bottom: 0.0}
        clip_x: true
        show_bg: true
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 3.0)
                sdf.fill_keep(mix(#x1C222B, #xF1F3F6, self.light))
                sdf.stroke(mix(#x2A313C, #xE2E6ED, self.light), 1.0)
                return sdf.result
            }
        }
        mono_text := Label{
            width: Fit max_width: 180.0 padding: 0.0 max_lines: 1 text_overflow: Ellipsis text: ""
            draw_text +: {
                light: instance(1.0)
                text_style: mod.widgets.nx.FONT_MONO{font_size: 8.5}
                get_color: fn() { return mix(#x8B949E, #x5D6878, self.light) }
            }
        }
    }

    // Compact outline tag chip (e.g. URDF / MJCF / 23 DoF / 浮动基座).
    mod.widgets.web.OutlineTag = mod.widgets.robotics.Page{
        width: Fit height: 22 flow: Right align: Align{x: 0.5 y: 0.5}
        padding: Inset{left: 8.0 right: 8.0 top: 0.0 bottom: 0.0}
        show_bg: true
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 12.0)
                sdf.fill_keep(mix(#x161B22, #xF8FAFC, self.light))
                sdf.stroke(mix(#x333C4A, #xE2E6ED, self.light), 1.0)
                return sdf.result
            }
        }
        tag_text := Label{
            width: Fit padding: 0.0 max_lines: 1 text: ""
            draw_text +: {
                light: instance(1.0)
                text_style: mod.widgets.robotics.Text{font_size: 8.5}
                get_color: fn() { return mix(#x8B949E, #x5D6878, self.light) }
            }
        }
    }

    // KPI metric card: left muted caption + bold 18pt (~24px) value; right soft-tinted SVG icon tile.
    mod.widgets.web.KpiCard = mod.widgets.robotics.Card{
        width: Fill height: Fit flow: Right spacing: 10.0
        padding: Inset{left: 14.0 right: 14.0 top: 12.0 bottom: 12.0}
        align: Align{y: 0.5}
        View{
            width: Fill height: Fit flow: Down spacing: 6.0
            kpi_label := mod.widgets.robotics.Caption{padding: 0.0 max_lines: 1 text: ""}
            kpi_value := Label{
                width: Fit padding: 0.0 max_lines: 1 text: "0"
                draw_text +: {
                    light: instance(1.0)
                    text_style: mod.widgets.robotics.Heading{font_size: 18.0}
                    get_color: fn() { return mix(#xE6EDF3, #x111827, self.light) }
                }
            }
        }
        kpi_icon := mod.widgets.web.IconTile{}
    }

    // Horizontal 12px-rounded card header for pages/panels.
    mod.widgets.web.PageTitle = Label{
        width: Fit padding: 0.0 max_lines: 1 text_overflow: Ellipsis text: ""
        draw_text +: {
            light: instance(1.0)
            text_style: mod.widgets.robotics.Heading{font_size: 15.0}
            get_color: fn() { return mix(#xE6EDF3, #x111827, self.light) }
        }
    }

    // Modern Web-SaaS pill range slider (6px rounded track, #2563EB fill, 14px circular thumb).
    mod.widgets.web.Slider = mod.widgets.SliderMinimal{
        width: Fill height: 22 margin: 0.0
        min: -90.0 max: 90.0 step: 1.0 precision: 0.0
        text: ""
        label_walk: Walk{width: 0 height: 0}
        text_input +: {
            width: 0 height: 0 visible: false
        }
        draw_bg +: {
            light: instance(1.0)
            offset_y: 0.0
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let pad = 8.0
                let cy = self.rect_size.y * 0.5
                let tw = max(1.0, self.rect_size.x - pad * 2.0)
                let th = 6.0
                let track = mix(#x2A313C, #xE2E8F0, self.light)
                let track_bd = mix(#x7B8798, #x64748B, self.light)
                let accent = mix(#x3B82F6, #x2563EB, self.light)
                let fill_w = clamp(self.slide_pos, 0.0, 1.0) * tw
                sdf.box(pad, cy - th * 0.5, tw, th, 3.0)
                sdf.fill_keep(track)
                sdf.stroke(track_bd, 1.0)
                if fill_w > 1.0 {
                    sdf.box(pad, cy - th * 0.5, fill_w, th, 3.0)
                    sdf.fill(accent)
                }
                let hx = pad + fill_w
                let hr = 6.5 + self.hover * 1.0 + self.drag * 0.5
                if self.focus > 0.01 {
                    sdf.circle(hx, cy, hr + 2.5)
                    sdf.stroke(mix(#x60A5FA, #x2557A7, self.light), 1.5 * self.focus)
                }
                sdf.circle(hx, cy, hr)
                sdf.fill_keep(mix(#x161B22, #xFFFFFF, self.light))
                sdf.stroke(accent, 2.0)
                return sdf.result
            }
        }
    }
}

/// Lay out `cards` inside `host` as balanced `cols`-column rows (`width: Fill, height: Fit`),
/// appending invisible `Fill` spacer views to keep the final partial row strictly aligned.
pub fn append_web_grid_rows(
    cx: &mut Cx,
    host: &WidgetRef,
    cards: Vec<WidgetRef>,
    cols: usize,
    gap: f64,
) {
    let cols = cols.max(1);
    let mut idx = 0usize;
    let total = cards.len();
    let mut row_idx = 0usize;
    let mut iter = cards.into_iter();
    while idx < total {
        let row = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{
                    width: Fill height: Fit flow: Right spacing: #(gap)
                    align: Align{y: 0.0}
                }
            });
            WidgetRef::script_from_value(vm, v)
        });
        for col in 0..cols {
            if let Some(card) = iter.next() {
                append_web_child(cx, &row, LiveId::from_str(&format!("gc_{row_idx}_{col}")), card);
                idx += 1;
            } else {
                let spacer = cx.with_vm(|vm| {
                    let v = script_eval!(vm, {
                        use mod.prelude.widgets.* use mod.widgets.*
                        View{ width: Fill height: 1 }
                    });
                    WidgetRef::script_from_value(vm, v)
                });
                append_web_child(cx, &row, LiveId::from_str(&format!("gs_{row_idx}_{col}")), spacer);
            }
        }
        append_web_child(cx, host, LiveId::from_str(&format!("gr_{row_idx}")), row);
        row_idx += 1;
    }
}

/// Replace `host`'s children with balanced `cols`-column grid rows.
pub fn rebuild_web_grid(
    cx: &mut Cx,
    host: &WidgetRef,
    cards: Vec<WidgetRef>,
    cols: usize,
    gap: f64,
) {
    clear_web_children(cx, host);
    append_web_grid_rows(cx, host, cards, cols, gap);
}

/// Build a horizontally centered responsive frame (`max_width` clamped, padded left/right).
/// Returns `(outer_wrapper, inner_container)`.
pub fn make_centered_frame(cx: &mut Cx, max_width: f64, pad_x: f64) -> (WidgetRef, WidgetRef) {
    let outer = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{
                width: Fill height: Fit flow: Down
                align: Align{x: 0.5 y: 0.0}
                padding: Inset{left: #(pad_x) right: #(pad_x) top: 0.0 bottom: 0.0}
            }
        });
        WidgetRef::script_from_value(vm, v)
    });
    let inner = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{
                width: Fill max_width: #(max_width) height: Fit flow: Down spacing: 14.0
            }
        });
        WidgetRef::script_from_value(vm, v)
    });
    append_web_child(cx, &outer, live_id!(centered_inner), inner.clone());
    (outer, inner)
}

/// Create a horizontal `1px` card hairline divider.
pub fn make_web_hairline(cx: &mut Cx, light: bool) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.web.Hairline{}
        });
        WidgetRef::script_from_value(vm, v)
    });
    let l = if light { 1.0_f64 } else { 0.0_f64 };
    let mut c = w.clone();
    script_apply_eval!(cx, c, { draw_bg +: { light: #(l) } });
    w
}

/// Create a `RobotoMono` ID chip pill.
pub fn make_mono_chip(cx: &mut Cx, text: &str, light: bool) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.web.MonoChip{}
        });
        WidgetRef::script_from_value(vm, v)
    });
    let l = if light { 1.0_f64 } else { 0.0_f64 };
    let mut c = w.clone();
    script_apply_eval!(cx, c, { draw_bg +: { light: #(l) } });
    let mut lbl = w.widget(cx, ids!(mono_text));
    lbl.set_text(cx, text);
    script_apply_eval!(cx, lbl, { draw_text +: { light: #(l) } });
    w
}

/// Create a compact outline attribute tag chip (e.g. `URDF`, `23 DoF`, `MuJoCo`).
pub fn make_outline_tag(cx: &mut Cx, text: &str, light: bool) -> WidgetRef {
    let w = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.web.OutlineTag{}
        });
        WidgetRef::script_from_value(vm, v)
    });
    let l = if light { 1.0_f64 } else { 0.0_f64 };
    let mut c = w.clone();
    script_apply_eval!(cx, c, { draw_bg +: { light: #(l) } });
    let mut lbl = w.widget(cx, ids!(tag_text));
    lbl.set_text(cx, text);
    script_apply_eval!(cx, lbl, { draw_text +: { light: #(l) } });
    w
}

/// Style an existing `IconTile` widget with a soft-tinted background + SVG icon.
pub fn style_icon_tile(cx: &mut Cx, tile: &WidgetRef, svg_src: &str, tone: u8, light: bool) {
    let (bg_rgb, fg_rgb) = kpi_tone_colors(tone, light);
    let bg_v = hex_vec4f(bg_rgb);
    let mut t = tile.clone();
    script_apply_eval!(cx, t, { draw_bg +: { bg_color: #(bg_v) } });
    let icon = tile.widget(cx, ids!(icon));
    set_svg_icon(cx, &icon, svg_src, fg_rgb);
}

/// Build a Web-SaaS KPI card (`label`, large bold `value`, soft-tinted right `Svg` icon tile).
pub fn make_kpi_card(
    cx: &mut Cx,
    label: &str,
    value: &str,
    svg_src: &str,
    tone: u8,
    light: bool,
) -> WidgetRef {
    let card = cx.with_vm(|vm| {
        let v = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            mod.widgets.web.KpiCard{}
        });
        WidgetRef::script_from_value(vm, v)
    });
    let l = if light { 1.0_f64 } else { 0.0_f64 };
    let mut c = card.clone();
    script_apply_eval!(cx, c, { draw_bg +: { light: #(l) selected: 0.0 } });
    let mut lbl = card.widget(cx, ids!(kpi_label));
    lbl.set_text(cx, label);
    script_apply_eval!(cx, lbl, { draw_text +: { light: #(l) } });
    let mut val = card.widget(cx, ids!(kpi_value));
    val.set_text(cx, value);
    script_apply_eval!(cx, val, { draw_text +: { light: #(l) } });
    let tile = card.widget(cx, ids!(kpi_icon));
    style_icon_tile(cx, &tile, svg_src, tone, light);
    card
}

// Cross-panel navigation bridge lives in `dorobot_studio_core::cloud_bridge` so the host shell
// (`dorobot-flex`) and all unified plugins share one process-wide queue without new crate edges.
pub use dorobot_studio_core::cloud_bridge::{
    current_host_sub_nav_for, publish_host_sub_nav, push_sidebar_sub_nav_command,
    take_sidebar_sub_nav_commands_for, HostSubNavSnapshot, SidebarSubNavCommand,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v20_svg_icons_parse_and_grid_rows_balance_columns() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
        });

        let host = cx.with_vm(|vm| {
            let v = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                View{ width: Fill height: Fit flow: Down }
            });
            WidgetRef::script_from_value(vm, v)
        });

        let cards: Vec<WidgetRef> = (0..3)
            .map(|i| make_kpi_card(&mut cx, &format!("K{i}"), &i.to_string(), ICON_BOT, i as u8, true))
            .collect();
        rebuild_web_grid(&mut cx, &host, cards, 2, 12.0);

        let mut row_count = 0usize;
        let mut child_counts = Vec::new();
        host.try_children(&mut |_, row| {
            row_count += 1;
            let mut cols = 0usize;
            row.try_children(&mut |_, _| cols += 1);
            child_counts.push(cols);
        });
        assert_eq!(row_count, 2, "3 cards in 2-col grid must create 2 rows");
        assert_eq!(child_counts, vec![2, 2], "partial row must include spacer to keep 2 equal cols");

        for svg in [
            ICON_BOT, ICON_CPU, ICON_HARD_DRIVE, ICON_GAMEPAD, ICON_BOX_3D,
            ICON_WIFI, ICON_SHIELD_CHECK, ICON_LAYERS, ICON_ACTIVITY, ICON_RADIO,
        ] {
            let w = cx.with_vm(|vm| {
                let v = script_eval!(vm, {
                    use mod.prelude.widgets.* use mod.widgets.*
                    mod.widgets.web.SvgIcon{}
                });
                WidgetRef::script_from_value(vm, v)
            });
            set_svg_icon(&mut cx, &w, svg, 0x2563EB);
            assert!(
                w.borrow::<Svg>().unwrap().draw_svg.svg_doc.is_some(),
                "SVG icon failed to parse"
            );
        }
        let (centered_outer, centered_inner) = make_centered_frame(&mut cx, 1280.0, 24.0);
        assert!(!centered_outer.is_empty() && !centered_inner.is_empty());
        assert!(centered_outer.borrow::<View>().is_some());
        assert!(centered_inner.borrow::<View>().is_some());

        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
}
