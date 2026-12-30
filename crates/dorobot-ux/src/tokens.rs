//! iOS semantic surfaces, blue actions and rounded shared components.
//! `light` = 0 dark, 1 light on every custom shader.

use makepad_widgets::*;

/// Rust-side palette mirror for values pushed via script_apply_eval.
pub mod pal {
    use makepad_widgets::*;
    pub fn mixv(a: Vec4f, b: Vec4f, t: f32) -> Vec4f {
        a + (b - a) * t
    }
    pub const fn rgb(r: u8, g: u8, b: u8) -> Vec4f {
        Vec4f {
            x: r as f32 / 255.0,
            y: g as f32 / 255.0,
            z: b as f32 / 255.0,
            w: 1.0,
        }
    }
    // dark, light pairs
    pub const VOID_D: Vec4f = rgb(0x00, 0x00, 0x00);
    pub const VOID_L: Vec4f = rgb(0xF2, 0xF2, 0xF7);
    pub const DEEP_D: Vec4f = rgb(0x1C, 0x1C, 0x1E);
    pub const DEEP_L: Vec4f = rgb(0xFF, 0xFF, 0xFF);
    pub const LIFT_D: Vec4f = rgb(0x2C, 0x2C, 0x2E);
    pub const LIFT_L: Vec4f = rgb(0xFF, 0xFF, 0xFF);
    pub const SINK_D: Vec4f = rgb(0x00, 0x00, 0x00);
    pub const SINK_L: Vec4f = rgb(0xE5, 0xE5, 0xEA);
    pub const EDGE_D: Vec4f = rgb(0x38, 0x38, 0x3A);
    pub const EDGE_L: Vec4f = rgb(0xD1, 0xD1, 0xD6);
    pub const INK_D: Vec4f = rgb(0xF5, 0xF5, 0xF7);
    pub const INK_L: Vec4f = rgb(0x1C, 0x1C, 0x1E);
    pub const INK2_D: Vec4f = rgb(0xD1, 0xD1, 0xD6);
    pub const INK2_L: Vec4f = rgb(0x3A, 0x3A, 0x3C);
    pub const DIM_D: Vec4f = rgb(0xAE, 0xAE, 0xB2);
    pub const DIM_L: Vec4f = rgb(0x63, 0x63, 0x66);
    pub const FAINT_D: Vec4f = rgb(0x8E, 0x8E, 0x93);
    pub const FAINT_L: Vec4f = rgb(0x8E, 0x8E, 0x93);
    pub const VIO_D: Vec4f = rgb(0x0A, 0x84, 0xFF);
    pub const VIO_L: Vec4f = rgb(0x00, 0x7A, 0xFF);
    pub const VIOG_D: Vec4f = rgb(0x19, 0x33, 0x4D);
    pub const VIOG_L: Vec4f = rgb(0xE5, 0xF0, 0xFF);
    pub const CY_D: Vec4f = rgb(0x64, 0xD2, 0xFF);
    pub const CY_L: Vec4f = rgb(0x00, 0x7E, 0xAD);
    pub const OK_D: Vec4f = rgb(0x30, 0xD1, 0x58);
    pub const OK_L: Vec4f = rgb(0x24, 0x8A, 0x3D);
    pub const HOT_D: Vec4f = rgb(0xFF, 0x45, 0x3A);
    pub const HOT_L: Vec4f = rgb(0xD7, 0x00, 0x15);
    pub const AMB_D: Vec4f = rgb(0xFF, 0x9F, 0x0A);
    pub const AMB_L: Vec4f = rgb(0x99, 0x63, 0x00);

    // ----------------------------------------------------------- data series --
    // Categorical colours for plot series. Deliberately NOT the UI accents
    // above, which is a computed result rather than a preference: measured in
    // OKLCH, CY's chroma is 0.064 — below the 0.10 floor at which a mark stops
    // reading as a colour and reads as grey — and VIO, AMB and OK all sit above
    // the dark lightness band (0.686–0.773 against a 0.67 ceiling). A UI accent
    // is judged against a surface it sits on; a series colour is judged against
    // the other series. These share the accents' hue angles and are stepped per
    // mode so they pass.
    //
    // FIVE SLOTS IS THE CEILING, and that is measured too. Checking every pair
    // (not just adjacent ones — a time-series plot shows all series at once, so
    // any two may be compared) under protan and deutan simulation: six hues
    // pass on dark but fail the normal-vision floor on light by 0.1 (14.9 vs
    // 15.0), and seven fail both (13.9). A sixth series therefore gets a dash
    // pattern or its own facet — never a sixth hue. Cycling hues past this
    // point produces a chart that cannot be read, only decorated.
    //
    // Validated all-pairs in both modes: worst CVD separation 8.6, worst
    // normal-vision 19.2, contrast >= 3.0 against #141312 and #FBFAF8.
    pub const S1_D: Vec4f = rgb(0x01, 0xA2, 0xC5); // cyan   217°
    pub const S1_L: Vec4f = rgb(0x00, 0x98, 0xB9);
    pub const S2_D: Vec4f = rgb(0xAB, 0x3D, 0x09); // orange  44°
    pub const S2_L: Vec4f = rgb(0x9A, 0x34, 0x04);
    pub const S3_D: Vec4f = rgb(0xDF, 0x67, 0x91); // rose     0°
    pub const S3_L: Vec4f = rgb(0xE1, 0x5E, 0x8E);
    pub const S4_D: Vec4f = rgb(0xB5, 0x90, 0x0A); // gold    90°
    pub const S4_L: Vec4f = rgb(0xB2, 0x8D, 0x00);
    pub const S5_D: Vec4f = rgb(0x75, 0x4C, 0xB0); // violet 300°
    pub const S5_L: Vec4f = rgb(0x60, 0x30, 0x9B);

    /// How many series may be told apart by colour alone. Past this, encode
    /// with a dash pattern or facet into small multiples.
    pub const SERIES_MAX: usize = 5;

    pub struct Th {
        pub l: f32,
    }
    impl Th {
        pub fn void(&self) -> Vec4f {
            mixv(VOID_D, VOID_L, self.l)
        }
        pub fn deep(&self) -> Vec4f {
            mixv(DEEP_D, DEEP_L, self.l)
        }
        pub fn lift(&self) -> Vec4f {
            mixv(LIFT_D, LIFT_L, self.l)
        }
        pub fn sink(&self) -> Vec4f {
            mixv(SINK_D, SINK_L, self.l)
        }
        pub fn edge(&self) -> Vec4f {
            mixv(EDGE_D, EDGE_L, self.l)
        }
        pub fn ink(&self) -> Vec4f {
            mixv(INK_D, INK_L, self.l)
        }
        pub fn ink2(&self) -> Vec4f {
            mixv(INK2_D, INK2_L, self.l)
        }
        pub fn dim(&self) -> Vec4f {
            mixv(DIM_D, DIM_L, self.l)
        }
        pub fn faint(&self) -> Vec4f {
            mixv(FAINT_D, FAINT_L, self.l)
        }
        pub fn vio(&self) -> Vec4f {
            mixv(VIO_D, VIO_L, self.l)
        }
        pub fn viog(&self) -> Vec4f {
            mixv(VIOG_D, VIOG_L, self.l)
        }
        pub fn cy(&self) -> Vec4f {
            mixv(CY_D, CY_L, self.l)
        }
        pub fn ok(&self) -> Vec4f {
            mixv(OK_D, OK_L, self.l)
        }
        pub fn hot(&self) -> Vec4f {
            mixv(HOT_D, HOT_L, self.l)
        }
        pub fn amb(&self) -> Vec4f {
            mixv(AMB_D, AMB_L, self.l)
        }

        /// Categorical series colour by index, theme-stepped. Indices past
        /// [`SERIES_MAX`] wrap, which is a bug at the call site rather than
        /// here: two series would share a hue with nothing to separate them.
        /// Use [`Th::series_needs_dash`] to encode the overflow instead.
        pub fn series(&self, i: usize) -> Vec4f {
            let (d, l) = match i % SERIES_MAX {
                0 => (S1_D, S1_L),
                1 => (S2_D, S2_L),
                2 => (S3_D, S3_L),
                3 => (S4_D, S4_L),
                _ => (S5_D, S5_L),
            };
            mixv(d, l, self.l)
        }

        /// True when series `i` reuses an earlier hue and must carry a second
        /// channel of identity — a dash pattern — to stay readable.
        pub fn series_needs_dash(&self, i: usize) -> bool {
            i >= SERIES_MAX
        }
    }
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    use mod.text.*
    use mod.res.*

    mod.widgets.nx = {}

    // Primary REAL (amber), SIM (blue) & E-STOP (red) fill/edge/text/focus DSL colour constants
    // (secondary bar/done tints remain widget-local).
    mod.widgets.nx.REAL_ACTIVE_BG_D = #xA36200
    mod.widgets.nx.REAL_ACTIVE_BG_L = #x996300
    mod.widgets.nx.REAL_BG_D = #x3A2A14
    mod.widgets.nx.REAL_BG_L = #xFFF3DC
    mod.widgets.nx.REAL_EDGE_D = #xA8741F
    mod.widgets.nx.REAL_EDGE_L = #xE2B157
    mod.widgets.nx.REAL_FG_D = #xFFC66D
    mod.widgets.nx.REAL_FG_L = #x8A4E00
    mod.widgets.nx.REAL_FOCUS_D = #xFF9F0A
    mod.widgets.nx.REAL_FOCUS_L = #x8A4E00
    mod.widgets.nx.SIM_ACTIVE_BG_D = #x0066D6
    mod.widgets.nx.SIM_ACTIVE_BG_L = #x0066D6
    mod.widgets.nx.SIM_BG_D = #x19314B
    mod.widgets.nx.SIM_BG_L = #xDCEBFF
    mod.widgets.nx.SIM_EDGE_D = #x34689E
    mod.widgets.nx.SIM_EDGE_L = #x97C3F8
    mod.widgets.nx.SIM_FOCUS_D = #x64B5FF
    mod.widgets.nx.SIM_FOCUS_L = #x0066D6
    mod.widgets.nx.FOCUS_ACTIVE_D = #xFFFFFF
    mod.widgets.nx.FOCUS_ACTIVE_L = #x1C1C1E
    mod.widgets.nx.ESTOP_BG_D = #xD92D3A
    mod.widgets.nx.ESTOP_BG_L = #xC62828
    mod.widgets.nx.ESTOP_FG = #xFFFFFF

    // Makepad uses cap-height metrics, not the rendered glyph bounds. With
    // `ink_centered = true` already active, a gentle optical nudge keeps
    // PingFang button labels centered alongside `Label` pills on macOS.
    mod.widgets.Button.draw_text.temp_y_shift = #(if cfg!(target_os = "macos") { -0.04f64 } else { 0.0f64 })
    mod.widgets.Button.draw_text.ink_centered = true

    // ----------------------------------------------------------------- type --
    // Inherit the app's PingFang iOS sheet and the framework's fallbacks.
    mod.widgets.nx.FONT_R = mod.theme.font_regular{line_spacing: 1.4}
    mod.widgets.nx.FONT_M = mod.theme.font_bold{line_spacing: 1.4}
    mod.widgets.nx.FONT_B = mod.theme.font_bold{line_spacing: 1.4}
    mod.widgets.nx.FONT_MONO = TextStyle{
        font_family: FontFamily{
            latin := FontMember{res: crate_resource("self:resources/fonts/RobotoMono-Regular.ttf") asc: 0.0 desc: 0.0}
            chinese := FontMember{res: crate_resource("self:resources/fonts/NotoSansSC-Regular.ttf") asc: 0.0 desc: 0.0}
            symbols := FontMember{res: crate_resource("self:resources/fonts/DejaVuSans.ttf") asc: 0.0 desc: 0.0}
        }
        line_spacing: 1.35
    }

    mod.widgets.nx.T_TITLE = mod.widgets.nx.FONT_M{font_size: 13.0}
    mod.widgets.nx.T_BODY  = mod.widgets.nx.FONT_R{font_size: 11.5}
    mod.widgets.nx.T_META  = mod.widgets.nx.FONT_R{font_size: 10.0}
    mod.widgets.nx.T_CAP   = mod.widgets.nx.FONT_M{font_size: 9.0}
    mod.widgets.nx.T_MONO  = mod.widgets.nx.FONT_MONO{font_size: 10.0}
    mod.widgets.nx.T_MONO_S= mod.widgets.nx.FONT_MONO{font_size: 8.5}
    mod.widgets.nx.T_BIG   = mod.widgets.nx.FONT_M{font_size: 20.0}

    // ------------------------------------------------------- makepad fixes --
    // Two defects in makepad's own widgets, both verified still present on the
    // dev branch (d0fe5f2b, 2026-08-13) — so they are worked around here once,
    // for every app that draws with these tokens, rather than rediscovered.
    //
    // 1. `TextInput` declares no `visible` property, and `Widget::set_visible`
    //    has an empty default body — so hiding a bare input compiles, runs and
    //    does nothing at all. The wrapper is a View, which does honour it.
    // 2. Its `empty_text` defaults to the literal string "Your text here"
    //    (widgets/src/text_input.rs:43), which ships to users as UI copy unless
    //    every site overrides it. Blank here; give it a real hint per field.
    //
    // Toggle `nx.Field` itself, and read/write the `input` inside it.
    mod.widgets.nx.Field = View{
        width: Fill height: Fit
        visible: false
        input := TextInput{ width: Fill text: "" empty_text: "" }
    }

    // Series colours for DSL-side marks. Kept as explicit dark/light pairs
    // because a shader mixes them itself with `light`; see pal::Th::series for
    // the Rust mirror and the note there on why five is the ceiling.
    mod.widgets.nx.S1_D = #x01A2C5
    mod.widgets.nx.S1_L = #x0098B9
    mod.widgets.nx.S2_D = #xAB3D09
    mod.widgets.nx.S2_L = #x9A3404
    mod.widgets.nx.S3_D = #xDF6791
    mod.widgets.nx.S3_L = #xE15E8E
    mod.widgets.nx.S4_D = #xB5900A
    mod.widgets.nx.S4_L = #xB28D00
    mod.widgets.nx.S5_D = #x754CB0
    mod.widgets.nx.S5_L = #x60309B

    // -------------------------------------------------------------- surfaces --
    // Root ground.
    mod.widgets.nx.Ground = View{
        width: Fill height: Fill
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() { return mix(#x000000, #xF2F2F7, self.light) }
        }
    }

    // Grouped panel surface with a rounded hairline border.
    mod.widgets.nx.Panel = View{
        width: Fill height: Fill
        flow: Down
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let base = mix(#x1C1C1E, #xFFFFFF, self.light)
                let edge = mix(#x38383A, #xD1D1D6, self.light)
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 14.0)
                sdf.fill_keep(base)
                sdf.stroke(edge, 0.5)
                return sdf.result
            }
        }
    }

    // Small uppercase section caption (uppercase applied in Rust).
    mod.widgets.nx.Cap = Label{
        text: "CAP"
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.nx.T_CAP{}
            get_color: fn() { return mix(#xAEAEB2, #x636366, self.light) }
        }
    }

    mod.widgets.nx.BodyLbl = Label{
        width: Fill
        text: ""
        draw_text +: {
            light: instance(0.0)
            wrap: Words
            text_style: mod.widgets.nx.T_META{}
            get_color: fn() { return mix(#xAEAEB2, #x636366, self.light) }
        }
    }

    mod.widgets.nx.InkLbl = Label{
        text: ""
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.nx.T_BODY{}
            get_color: fn() { return mix(#xF5F5F7, #x1C1C1E, self.light) }
        }
    }

    mod.widgets.nx.MonoLbl = Label{
        text: ""
        draw_text +: {
            light: instance(0.0)
            text_style: mod.widgets.nx.T_MONO_S{}
            get_color: fn() { return mix(#xAEAEB2, #x636366, self.light) }
        }
    }

    // --------------------------------------------------------------- buttons --
    mod.widgets.nx.BUTTON_RADIUS = 6.0
    // Standard button: transparent fill, hairline edge; hover/active → orange.
    mod.widgets.nx.NxBtn = Button{
        width: Fit height: Fit
        padding: Inset{left: 11. right: 11. top: 4. bottom: 4.}
        draw_text +: {
            light: instance(0.0)
            on: instance(0.0)
            text_style: mod.widgets.nx.T_BODY{}
            get_color: fn() {
                let idle = mix(#xD1D1D6, #x3A3A3C, self.light)
                let vio = mix(#x0A84FF, #x007AFF, self.light)
                let c = mix(idle, vio, max(self.on, self.hover))
                return mix(c, mix(#x8E8E93, #x8E8E93, self.light), self.disabled)
            }
        }
        draw_bg +: {
            light: instance(0.0)
            on: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let fill = mix(#x2C2C2E, #xFFFFFF, self.light)
                let edge0 = mix(#x38383A, #xD1D1D6, self.light)
                let vio = mix(#x0A84FF, #x007AFF, self.light)
                let edge = mix(edge0, vio, max(self.on, self.hover))
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                sdf.fill_keep(mix(fill, mix(#x19334D, #xE5F0FF, self.light), self.on * 0.6))
                sdf.stroke(mix(edge, edge0, self.disabled), 1.0)
                return sdf.result
            }
        }
    }

    // One prominent action per task, with a distinct pressed state.
    mod.widgets.nx.Primary = mod.widgets.nx.NxBtn{
        height: 44
        padding: Inset{left: 16. right: 16. top: 8. bottom: 8.}
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                let base = mix(#x0060CC, #x0054B3, self.hover)
                sdf.fill(mix(base, #x004799, self.down))
                return sdf.result
            }
        }
        draw_text +: {get_color: fn() {return #xFFFFFF}}
    }

    // Small inline action button.
    mod.widgets.nx.Mini = mod.widgets.nx.NxBtn{
        padding: Inset{left: 7. right: 7. top: 2. bottom: 2.}
        draw_text +: { text_style: mod.widgets.nx.T_META{} }
    }

    // Destructive variant: red text/edge on hover.
    mod.widgets.nx.MiniHot = mod.widgets.nx.Mini{
        draw_text +: {
            get_color: fn() {
                let idle = mix(#xD1D1D6, #x3A3A3C, self.light)
                let hot = mix(#xFF453A, #xD70015, self.light)
                return mix(idle, hot, max(self.on, self.hover))
            }
        }
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let fill = mix(#x2C2C2E, #xFFFFFF, self.light)
                let edge0 = mix(#x38383A, #xD1D1D6, self.light)
                let hot = mix(#xFF453A, #xD70015, self.light)
                let edge = mix(edge0, hot, max(self.on, self.hover))
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                sdf.fill_keep(fill)
                sdf.stroke(edge, 1.0)
                return sdf.result
            }
        }
    }

    // Big destructive button (E-STOP).
    mod.widgets.nx.HotBtn = mod.widgets.nx.NxBtn{
        draw_text +: {
            text_style: mod.widgets.nx.FONT_B{font_size: 10.5}
            get_color: fn() {
                return mod.widgets.nx.ESTOP_FG
            }
        }
        draw_bg +: {
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let base_fill = mix(mod.widgets.nx.ESTOP_BG_D, mod.widgets.nx.ESTOP_BG_L, self.light)
                let latch_fill = mix(#xC81E1E, #xB42318, self.light)
                let fill = mix(base_fill, latch_fill, step(0.5, self.on))
                let hot = mix(#xFF453A, #xD70015, self.light)
                let latch_edge = mix(#xFFB020, #xD97706, self.light)
                let edge = mix(hot, latch_edge, step(0.5, self.on))
                let bw = mix(1.0, 2.0, step(0.5, self.on))
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, mod.widgets.nx.BUTTON_RADIUS)
                sdf.fill_keep(mix(fill, #xA51D2A, self.down * 0.6))
                sdf.stroke(edge, bw)
                return sdf.result
            }
        }
    }

    // ----------------------------------------------------------------- pills --
    // tone: 0 run(cyan) 1 ok 2 warn 3 bad 4 arch(grey)
    mod.widgets.nx.Pill = View{
        width: Fit height: Fit
        padding: Inset{left: 6. right: 6. top: 1. bottom: 1.}
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            tone: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let c_ok = mix(#x64D2FF, #x30D158, step(0.5, self.tone))
                let c_warn = mix(c_ok, #xFF9F0A, step(1.5, self.tone))
                let c_bad = mix(c_warn, #xFF453A, step(2.5, self.tone))
                let cd = mix(c_bad, #x8E8E93, step(3.5, self.tone))
                let l_ok = mix(#x007EAD, #x248A3D, step(0.5, self.tone))
                let l_warn = mix(l_ok, #x996300, step(1.5, self.tone))
                let l_bad = mix(l_warn, #xD70015, step(2.5, self.tone))
                let cl = mix(l_bad, #x8E8E93, step(3.5, self.tone))
                let c = mix(cd, cl, self.light)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 10.0)
                sdf.fill_keep(mix(c, mix(#x1C1C1E, #xFFFFFF, self.light), 0.82))
                sdf.stroke(c, 1.0)
                return sdf.result
            }
        }
        lbl := Label{
            text: "pill"
            draw_text +: {
                light: instance(0.0)
                tone: instance(0.0)
                text_style: mod.widgets.nx.T_CAP{}
                get_color: fn() {
                    let c_ok = mix(#x64D2FF, #x30D158, step(0.5, self.tone))
                    let c_warn = mix(c_ok, #xFF9F0A, step(1.5, self.tone))
                    let c_bad = mix(c_warn, #xFF453A, step(2.5, self.tone))
                    let cd = mix(c_bad, #xAEAEB2, step(3.5, self.tone))
                    let l_ok = mix(#x007EAD, #x248A3D, step(0.5, self.tone))
                    let l_warn = mix(l_ok, #x996300, step(1.5, self.tone))
                    let l_bad = mix(l_warn, #xD70015, step(2.5, self.tone))
                    let cl = mix(l_bad, #x636366, step(3.5, self.tone))
                    return mix(cd, cl, self.light)
                }
            }
        }
    }

    // Chrome chip: bordered, optional pulse dot (dot: 1 shows it).
    mod.widgets.nx.ChipV = View{
        width: Fit height: Fit
        flow: Right
        align: Align{y: 0.5}
        spacing: 5.0
        padding: Inset{left: 8. right: 8. top: 3. bottom: 3.}
        cursor: MouseCursor.Hand
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let fill = mix(#x2C2C2E, #xFFFFFF, self.light)
                let edge = mix(#x38383A, #xD1D1D6, self.light)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 10.0)
                sdf.fill_keep(fill)
                sdf.stroke(edge, 1.0)
                return sdf.result
            }
        }
        dot := View{
            width: 7 height: 7
            visible: false
            show_bg: true
            draw_bg +: {
                tone: instance(0.0)
                time_on: instance(0.0)
                pixel: fn() {
                    let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                    let c_run = #x64D2FF
                    let c_warn = mix(c_run, #xFF9F0A, step(0.5, self.tone))
                    let c = mix(c_warn, #xFF453A, step(1.5, self.tone))
                    sdf.circle(3.5, 3.5, 2.6)
                    sdf.fill(c)
                    return sdf.result
                }
            }
        }
        lbl := Label{
            text: ""
            draw_text +: {
                light: instance(0.0)
                text_style: mod.widgets.nx.T_META{}
                get_color: fn() { return mix(#xD1D1D6, #x3A3A3C, self.light) }
            }
        }
    }

    // ------------------------------------------------------------------ rows --
    // Selectable list row: name + right-aligned tag; active = orange left edge.
    mod.widgets.nx.NxRow = View{
        width: Fill height: Fit
        flow: Right
        align: Align{y: 0.5}
        padding: Inset{left: 9. right: 7. top: 5. bottom: 5.}
        spacing: 6.0
        cursor: MouseCursor.Hand
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            on: instance(0.0)
            hover: instance(0.0)
            dimmed: instance(0.0)
            frac: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let base = mix(#x1C1C1E, #xFFFFFF, self.light)
                let liftc = mix(#x2C2C2E, #xFFFFFF, self.light)
                let fill = mix(base, liftc, max(self.on, self.hover * 0.6))
                sdf.rect(0.0, 0.0, self.rect_size.x, self.rect_size.y)
                sdf.fill(mix(fill, base, self.dimmed * 0.5))
                let viog = mix(#x19334D, #xE5F0FF, self.light)
                sdf.rect(0.0, 0.0, self.rect_size.x * self.frac, self.rect_size.y)
                sdf.fill(mix(vec4(0.0,0.0,0.0,0.0), viog, step(0.001, self.frac)))
                let vio = mix(#x0A84FF, #x007AFF, self.light)
                sdf.rect(0.0, 0.0, 2.0, self.rect_size.y)
                sdf.fill(mix(vec4(0.0,0.0,0.0,0.0), vio, self.on))
                return sdf.result
            }
        }
        nm := Label{
            text: ""
            draw_text +: {
                light: instance(0.0)
                dimmed: instance(0.0)
                text_style: mod.widgets.nx.T_BODY{}
                get_color: fn() {
                    let c = mix(#xF5F5F7, #x1C1C1E, self.light)
                    let d = mix(#x8E8E93, #x8E8E93, self.light)
                    return mix(c, d, self.dimmed)
                }
            }
        }
        pill := mod.widgets.nx.Pill{ visible: false }
        Filler{}
        tg := Label{
            text: ""
            draw_text +: {
                light: instance(0.0)
                text_style: mod.widgets.nx.T_MONO_S{}
                get_color: fn() { return mix(#xAEAEB2, #x636366, self.light) }
            }
        }
    }

    // Group header ("SET · crouch ladder").
    mod.widgets.nx.Grp = View{
        width: Fill height: Fit
        padding: Inset{left: 9. right: 7. top: 8. bottom: 3.}
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let base = mix(#x1C1C1E, #xFFFFFF, self.light)
                let hair = mix(#x1F1D1C, #xE2DED9, self.light)
                let t = step(self.rect_size.y - 1.0, self.pos.y * self.rect_size.y)
                return mix(base, hair, t)
            }
        }
        lbl := mod.widgets.nx.Cap{}
    }

    // ----------------------------------------------------------------- tiles --
    mod.widgets.nx.Tile = View{
        width: Fit height: Fit
        flow: Down
        padding: Inset{left: 8. right: 8. top: 4. bottom: 4.}
        spacing: 1.0
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let fill = mix(#x2C2C2E, #xFFFFFF, self.light)
                let edge = mix(#x38383A, #xD1D1D6, self.light)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 10.0)
                sdf.fill_keep(fill)
                sdf.stroke(edge, 1.0)
                return sdf.result
            }
        }
        k := mod.widgets.nx.Cap{ text: "K" }
        v := Label{
            text: "—"
            draw_text +: {
                light: instance(0.0)
                accent: instance(0.0) // 0 ink, 1 cyan, 2 orange
                text_style: mod.widgets.nx.T_MONO{}
                get_color: fn() {
                    let ink = mix(#xF5F5F7, #x1C1C1E, self.light)
                    let cy = mix(#x64D2FF, #x007EAD, self.light)
                    let vio = mix(#x0A84FF, #x007AFF, self.light)
                    let a = mix(ink, cy, step(0.5, self.accent))
                    return mix(a, vio, step(1.5, self.accent))
                }
            }
        }
    }

    // -------------------------------------------------------------- verdicts --
    // tone: 0 neutral 1 warn 2 bad
    mod.widgets.nx.Verdict = View{
        width: Fill height: Fit
        padding: Inset{left: 10. right: 10. top: 7. bottom: 7.}
        show_bg: true
        draw_bg +: {
            light: instance(0.0)
            tone: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                let fill = mix(#x2C2C2E, #xFFFFFF, self.light)
                let n = mix(#x64D2FF, #x007EAD, self.light)
                let w = mix(#xFF9F0A, #x996300, self.light)
                let b = mix(#xFF453A, #xD70015, self.light)
                let edge = mix(mix(n, w, step(0.5, self.tone)), b, step(1.5, self.tone))
                sdf.rect(0.0, 0.0, self.rect_size.x, self.rect_size.y)
                sdf.fill(fill)
                sdf.rect(0.0, 0.0, 2.0, self.rect_size.y)
                sdf.fill(edge)
                return sdf.result
            }
        }
        lbl := Label{
            width: Fill
            text: ""
            draw_text +: {
                light: instance(0.0)
                wrap: Words
                text_style: mod.widgets.nx.T_META{}
                get_color: fn() { return mix(#xD1D1D6, #x3A3A3C, self.light) }
            }
        }
    }

    // Check row: state icon + name + detail. st: 0 pass 1 warn/run 2 fail 3 idle
    mod.widgets.nx.ChkRow = View{
        width: Fill height: Fit
        flow: Right
        spacing: 7.0
        padding: Inset{left: 2. top: 4. bottom: 4. right: 2.}
        ico := Label{
            text: "✓"
            draw_text +: {
                light: instance(0.0)
                st: instance(0.0)
                text_style: mod.widgets.nx.T_BODY{}
                get_color: fn() {
                    let p = mix(#x30D158, #x248A3D, self.light)
                    let w = mix(#xFF9F0A, #x996300, self.light)
                    let f = mix(#xFF453A, #xD70015, self.light)
                    let idle = mix(#x8E8E93, #x8E8E93, self.light)
                    let c = mix(mix(p, w, step(0.5, self.st)), f, step(1.5, self.st))
                    return mix(c, idle, step(2.5, self.st))
                }
            }
        }
        body := View{
            width: Fill height: Fit
            flow: Down
            spacing: 1.0
            nm := mod.widgets.nx.InkLbl{}
            ds := mod.widgets.nx.BodyLbl{}
        }
        act := mod.widgets.nx.Mini{ visible: false text: "run" }
        act2 := mod.widgets.nx.Mini{ visible: false text: "cancel" }
    }
}

pub fn script_mod_tokens(vm: &mut ScriptVm) -> ScriptValue {
    script_mod(vm)
}

#[cfg(test)]
mod tests {
    use super::pal::*;
    use makepad_widgets::Vec4f;

    /// The ceiling is a measured property of the palette, not a preference, so
    /// it gets a test: raising SERIES_MAX without re-running the validator
    /// would silently ship a sixth hue that fails the normal-vision floor on
    /// light (14.9 against a floor of 15.0, measured all-pairs).
    #[test]
    fn five_series_slots_and_no_more() {
        assert_eq!(SERIES_MAX, 5);
    }

    #[test]
    fn series_steps_are_distinct_in_both_themes() {
        for l in [0.0, 1.0] {
            let th = Th { l };
            let cols: Vec<[f32; 3]> = (0..SERIES_MAX)
                .map(|i| {
                    let c = th.series(i);
                    [c.x, c.y, c.z]
                })
                .collect();
            for i in 0..cols.len() {
                for j in i + 1..cols.len() {
                    assert_ne!(cols[i], cols[j], "series {i} and {j} collide at light={l}");
                }
            }
        }
    }

    /// Past the ceiling a hue repeats, and the caller must be told so it can
    /// add the dash — a silent wrap is two unreadable series.
    #[test]
    fn overflow_wraps_and_is_flagged() {
        let th = Th { l: 0.0 };
        assert_eq!(th.series(SERIES_MAX).x, th.series(0).x);
        assert!(!th.series_needs_dash(SERIES_MAX - 1));
        assert!(th.series_needs_dash(SERIES_MAX));
    }

    #[test]
    fn theme_float_picks_the_ends() {
        assert_eq!(Th { l: 0.0 }.void().x, VOID_D.x);
        assert_eq!(Th { l: 1.0 }.void().x, VOID_L.x);
        // and interpolates between them rather than snapping
        let mid = Th { l: 0.5 }.void().x;
        assert!(mid > VOID_D.x && mid < VOID_L.x);
    }

    fn srgb_linear(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(c: Vec4f) -> f32 {
        0.2126 * srgb_linear(c.x) + 0.7152 * srgb_linear(c.y) + 0.0722 * srgb_linear(c.z)
    }

    fn wcag_contrast(a: Vec4f, b: Vec4f) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn rgb_hue_deg(c: Vec4f) -> f32 {
        let max_c = c.x.max(c.y).max(c.z);
        let min_c = c.x.min(c.y).min(c.z);
        let delta = max_c - min_c;
        if delta <= 1e-6 {
            return 0.0;
        }
        let raw = if (max_c - c.x).abs() <= 1e-6 {
            60.0 * (((c.y - c.z) / delta) % 6.0)
        } else if (max_c - c.y).abs() <= 1e-6 {
            60.0 * (((c.z - c.x) / delta) + 2.0)
        } else {
            60.0 * (((c.x - c.y) / delta) + 4.0)
        };
        if raw < 0.0 {
            raw + 360.0
        } else {
            raw
        }
    }

    fn is_amber_hue(c: Vec4f) -> bool {
        let h = rgb_hue_deg(c);
        (25.0..=52.0).contains(&h) && c.x > c.y && c.y > c.z
    }

    fn is_blue_hue(c: Vec4f) -> bool {
        let h = rgb_hue_deg(c);
        (195.0..=230.0).contains(&h) && c.z > c.y && c.y > c.x
    }

    fn is_estop_red(c: Vec4f) -> bool {
        let h = rgb_hue_deg(c);
        (h <= 12.0 || h >= 348.0) && c.x > 0.6 && (c.y / c.x) < 0.30
    }

    fn dsl_rgb(prod_src: &str, name: &str) -> Vec4f {
        let prefix = format!("mod.widgets.nx.{name} = #x");
        let line = prod_src
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with(&prefix))
            .unwrap_or_else(|| panic!("missing production DSL token {prefix}"));
        let hex = line[prefix.len()..].split_whitespace().next().unwrap_or("");
        assert_eq!(hex.len(), 6, "expected 6-digit hex for {name}, got {hex:?}");
        let v = u32::from_str_radix(hex, 16).expect("valid hex RGB");
        rgb(
            ((v >> 16) & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            (v & 0xFF) as u8,
        )
    }

    #[test]
    fn real_environment_tokens_are_strictly_amber_never_green_or_red() {
        let src = include_str!("tokens.rs");
        let (prod_src, _) = src.split_once("#[cfg(test)]").expect("test module marker");
        let white = rgb(0xFF, 0xFF, 0xFF);
        for (tag, active, fg, bg, edge, ok_col) in [
            (
                "dark",
                dsl_rgb(prod_src, "REAL_ACTIVE_BG_D"),
                dsl_rgb(prod_src, "REAL_FG_D"),
                dsl_rgb(prod_src, "REAL_BG_D"),
                dsl_rgb(prod_src, "REAL_EDGE_D"),
                OK_D,
            ),
            (
                "light",
                dsl_rgb(prod_src, "REAL_ACTIVE_BG_L"),
                dsl_rgb(prod_src, "REAL_FG_L"),
                dsl_rgb(prod_src, "REAL_BG_L"),
                dsl_rgb(prod_src, "REAL_EDGE_L"),
                OK_L,
            ),
        ] {
            for c in [active, fg, bg, edge] {
                assert!(
                    is_amber_hue(c),
                    "REAL DSL token must stay in amber hue [25..52] ({tag}): {c:?} hue={}",
                    rgb_hue_deg(c)
                );
                assert!(
                    !is_estop_red(c),
                    "REAL amber DSL token must never match E-STOP red check ({tag}): {c:?}"
                );
            }
            assert_ne!(fg, ok_col);
            assert_ne!(active, ok_col);

            let active_contrast = wcag_contrast(white, active);
            assert!(
                active_contrast >= 4.5,
                "REAL active button contrast {active_contrast:.2}:1 < 4.5:1 ({tag})"
            );
            let badge_contrast = wcag_contrast(fg, bg);
            assert!(
                badge_contrast >= 4.5,
                "REAL badge contrast {badge_contrast:.2}:1 < 4.5:1 ({tag})"
            );
        }
    }

    #[test]
    fn sim_and_real_and_estop_tokens_stay_distinct_accessible_and_wired_in_dsl() {
        let src = include_str!("tokens.rs");
        let (prod_src, _) = src.split_once("#[cfg(test)]").expect("test module marker");
        let white = rgb(0xFF, 0xFF, 0xFF);
        let estop_fg = dsl_rgb(prod_src, "ESTOP_FG");

        for (tag, sim_active, sim_bg, sim_edge, real_bg, real_edge, estop_bg) in [
            (
                "dark",
                dsl_rgb(prod_src, "SIM_ACTIVE_BG_D"),
                dsl_rgb(prod_src, "SIM_BG_D"),
                dsl_rgb(prod_src, "SIM_EDGE_D"),
                dsl_rgb(prod_src, "REAL_BG_D"),
                dsl_rgb(prod_src, "REAL_EDGE_D"),
                dsl_rgb(prod_src, "ESTOP_BG_D"),
            ),
            (
                "light",
                dsl_rgb(prod_src, "SIM_ACTIVE_BG_L"),
                dsl_rgb(prod_src, "SIM_BG_L"),
                dsl_rgb(prod_src, "SIM_EDGE_L"),
                dsl_rgb(prod_src, "REAL_BG_L"),
                dsl_rgb(prod_src, "REAL_EDGE_L"),
                dsl_rgb(prod_src, "ESTOP_BG_L"),
            ),
        ] {
            let sim_active_contrast = wcag_contrast(white, sim_active);
            assert!(
                sim_active_contrast >= 4.5,
                "SIM active button contrast {sim_active_contrast:.2}:1 < 4.5:1 ({tag})"
            );
            assert_ne!(sim_bg, real_bg);
            assert_ne!(sim_edge, real_edge);
            assert!(
                is_estop_red(estop_bg),
                "E-STOP background must remain distinct red ({tag}): {estop_bg:?} hue={}",
                rgb_hue_deg(estop_bg)
            );
            let estop_contrast = wcag_contrast(estop_fg, estop_bg);
            assert!(
                estop_contrast >= 4.5,
                "E-STOP button contrast {estop_contrast:.2}:1 < 4.5:1 ({tag})"
            );
            let pressed_bg = mixv(estop_bg, rgb(0xA5, 0x1D, 0x2A), 0.6);
            let pressed_contrast = wcag_contrast(estop_fg, pressed_bg);
            assert!(
                pressed_contrast >= 4.5,
                "E-STOP pressed button contrast {pressed_contrast:.2}:1 < 4.5:1 ({tag})"
            );
        }

        // Verify the shared E-STOP widget (`HotBtn`) consumes ESTOP_* tokens in production DSL.
        let hot_idx = prod_src
            .find("mod.widgets.nx.HotBtn =")
            .expect("HotBtn definition");
        let hot_block: String = prod_src[hot_idx..].chars().take(900).collect();
        assert!(hot_block.contains("mod.widgets.nx.ESTOP_BG_D"));
        assert!(hot_block.contains("mod.widgets.nx.ESTOP_BG_L"));
        assert!(hot_block.contains("mod.widgets.nx.ESTOP_FG"));
        // G34: latched state (`self.on > 0.5`) uses high-contrast red fill + amber border.
        assert!(hot_block.contains("step(0.5, self.on)"));
        for (tag, latch_bg) in [
            ("dark_latched", rgb(0xC8, 0x1E, 0x1E)),
            ("light_latched", rgb(0xB4, 0x23, 0x18)),
        ] {
            let c = wcag_contrast(estop_fg, latch_bg);
            assert!(c >= 4.5, "E-STOP {tag} contrast {c:.2}:1 < 4.5:1");
        }
    }

    #[test]
    fn focus_ring_tokens_meet_wcag_1411_across_active_and_idle_states() {
        let src = include_str!("tokens.rs");
        let (prod_src, _) = src.split_once("#[cfg(test)]").expect("test module marker");

        let white = rgb(0xFF, 0xFF, 0xFF);
        let dark_idle = rgb(0x23, 0x27, 0x30);
        let dark_bar = rgb(0x1C, 0x1C, 0x1E);
        let light_bar = rgb(0xF5, 0xF5, 0xF7);
        let dark_edge_idle = rgb(0x3D, 0x43, 0x50);
        let light_edge_idle = rgb(0xCE, 0xD6, 0xE0);

        let real_focus_d = dsl_rgb(prod_src, "REAL_FOCUS_D");
        let real_focus_l = dsl_rgb(prod_src, "REAL_FOCUS_L");
        let sim_focus_d = dsl_rgb(prod_src, "SIM_FOCUS_D");
        let sim_focus_l = dsl_rgb(prod_src, "SIM_FOCUS_L");
        let focus_active_d = dsl_rgb(prod_src, "FOCUS_ACTIVE_D");
        let focus_active_l = dsl_rgb(prod_src, "FOCUS_ACTIVE_L");

        let real_active_d = dsl_rgb(prod_src, "REAL_ACTIVE_BG_D");
        let real_active_l = dsl_rgb(prod_src, "REAL_ACTIVE_BG_L");
        let sim_active_d = dsl_rgb(prod_src, "SIM_ACTIVE_BG_D");
        let sim_active_l = dsl_rgb(prod_src, "SIM_ACTIVE_BG_L");

        let real_bg_d = dsl_rgb(prod_src, "REAL_BG_D");
        let real_bg_l = dsl_rgb(prod_src, "REAL_BG_L");
        let sim_bg_d = dsl_rgb(prod_src, "SIM_BG_D");
        let sim_bg_l = dsl_rgb(prod_src, "SIM_BG_L");
        let real_edge_d = dsl_rgb(prod_src, "REAL_EDGE_D");
        let real_edge_l = dsl_rgb(prod_src, "REAL_EDGE_L");
        let sim_edge_d = dsl_rgb(prod_src, "SIM_EDGE_D");
        let sim_edge_l = dsl_rgb(prod_src, "SIM_EDGE_L");

        for (name, c) in [
            ("REAL_FOCUS_D", real_focus_d),
            ("REAL_FOCUS_L", real_focus_l),
        ] {
            assert!(
                is_amber_hue(c),
                "{name} must stay in amber hue [25..52]: {c:?} hue={}",
                rgb_hue_deg(c)
            );
            assert!(!is_estop_red(c), "{name} must never match E-STOP red");
        }
        for (name, c) in [("SIM_FOCUS_D", sim_focus_d), ("SIM_FOCUS_L", sim_focus_l)] {
            assert!(
                is_blue_hue(c),
                "{name} must stay in blue hue [195..230]: {c:?} hue={}",
                rgb_hue_deg(c)
            );
        }

        // Idle focus ring must pass WCAG 1.4.11 (>= 3.0:1) against button fill, bar surface, and unfocused edge.
        for (name, fg, fill, bar, edge) in [
            (
                "REAL_FOCUS_D idle",
                real_focus_d,
                dark_idle,
                dark_bar,
                dark_edge_idle,
            ),
            (
                "REAL_FOCUS_L idle",
                real_focus_l,
                white,
                light_bar,
                light_edge_idle,
            ),
            (
                "SIM_FOCUS_D idle",
                sim_focus_d,
                dark_idle,
                dark_bar,
                dark_edge_idle,
            ),
            (
                "SIM_FOCUS_L idle",
                sim_focus_l,
                white,
                light_bar,
                light_edge_idle,
            ),
        ] {
            let cf = wcag_contrast(fg, fill);
            let cb = wcag_contrast(fg, bar);
            let ce = wcag_contrast(fg, edge);
            assert!(
                cf >= 3.0 && cb >= 3.0 && ce >= 3.0,
                "{name} WCAG 1.4.11 failed: fill={cf:.2}:1 bar={cb:.2}:1 edge={ce:.2}:1 (< 3.0:1)"
            );
        }

        // Active (on=1) focus ring must pass WCAG 1.4.11 against active fill, bar surface, and active edge.
        for (name, fg, fill, bar, edge) in [
            (
                "REAL active dark",
                focus_active_d,
                real_active_d,
                dark_bar,
                real_active_d,
            ),
            (
                "REAL active light",
                focus_active_l,
                real_active_l,
                light_bar,
                real_active_l,
            ),
            (
                "SIM active dark",
                focus_active_d,
                sim_active_d,
                dark_bar,
                sim_active_d,
            ),
            (
                "SIM active light",
                focus_active_l,
                sim_active_l,
                light_bar,
                sim_active_l,
            ),
            (
                "REAL step active dark",
                focus_active_d,
                real_bg_d,
                dark_bar,
                real_edge_d,
            ),
            (
                "REAL step active light",
                focus_active_l,
                real_bg_l,
                light_bar,
                real_edge_l,
            ),
            (
                "SIM step active dark",
                focus_active_d,
                sim_bg_d,
                dark_bar,
                sim_edge_d,
            ),
            (
                "SIM step active light",
                focus_active_l,
                sim_bg_l,
                light_bar,
                sim_edge_l,
            ),
        ] {
            let cf = wcag_contrast(fg, fill);
            let cb = wcag_contrast(fg, bar);
            let ce = wcag_contrast(fg, edge);
            assert!(
                cf >= 3.0 && cb >= 3.0 && ce >= 3.0,
                "{name} WCAG 1.4.11 failed: fill={cf:.2}:1 bar={cb:.2}:1 edge={ce:.2}:1 (< 3.0:1)"
            );
        }
    }
}
