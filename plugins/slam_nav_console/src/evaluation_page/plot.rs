use std::sync::Arc;

use dorobot_studio_plugin::*;

use super::service::HistoricalRun;

pub(super) type Samples = Arc<[[f32; 2]]>;

#[derive(Clone)]
pub(super) struct Plot {
    pub name: &'static str,
    pub axes: &'static str,
    pub primary: &'static str,
    pub secondary: Option<&'static str>,
    pub points: Samples,
    pub comparison: Samples,
    pub equal_scale: bool,
}

impl Plot {
    fn bounds(&self) -> Option<([f64; 2], [f64; 2])> {
        let mut points = self.points.iter().chain(self.comparison.iter());
        let first = points.next()?.map(f64::from);
        Some(points.fold((first, first), |(min, max), [x, y]| {
            (
                [min[0].min(f64::from(*x)), min[1].min(f64::from(*y))],
                [max[0].max(f64::from(*x)), max[1].max(f64::from(*y))],
            )
        }))
    }

    pub fn caption(&self) -> String {
        let bounds = self.bounds().map_or_else(String::new, |(min, max)| {
            format!(
                " · X {:.2}–{:.2} · Y {:.2}–{:.2}",
                min[0], max[0], min[1], max[1]
            )
        });
        match self.secondary {
            Some(other) => format!(
                "{} · Blue {} · Amber {other}{bounds}",
                self.axes, self.primary
            ),
            None => format!("{}{bounds}", self.axes),
        }
    }
}

fn series(x: &[f32], y: &[f32]) -> Samples {
    x.iter()
        .zip(y)
        .filter_map(|(&x, &y)| (x.is_finite() && y.is_finite()).then_some([x, y]))
        .collect()
}

fn as_samples(points: &[[f32; 2]]) -> Samples {
    points
        .iter()
        .copied()
        .filter(|[x, y]| x.is_finite() && y.is_finite())
        .collect()
}

pub(super) fn run_plots(run: &HistoricalRun) -> Vec<Plot> {
    let mut plots = Vec::new();
    if let Some(evaluation) = run
        .detail
        .evaluation
        .as_ref()
        .or(run.detail.reference.as_ref())
    {
        let evaluated = &evaluation.series;
        let points = as_samples(&evaluated.traj_est);
        if !points.is_empty() {
            let comparison = as_samples(&evaluated.traj_gt);
            let secondary = if comparison.is_empty() {
                None
            } else if run.detail.evaluation.is_some() {
                Some("ground truth")
            } else {
                Some("reference odometry")
            };
            plots.push(Plot {
                name: "Aligned trajectory",
                axes: "Map X (m) · Map Y (m)",
                primary: "estimate",
                secondary,
                points,
                comparison,
                equal_scale: true,
            });
        }
    }
    if let Some(trajectory) = &run.trajectory {
        let points: Samples = trajectory
            .points()
            .iter()
            .map(|&[x, y, _]| [x, y])
            .collect();
        if !points.is_empty() {
            plots.push(Plot {
                name: "Estimated trajectory",
                axes: "Map X (m) · Map Y (m)",
                primary: "estimate",
                secondary: None,
                points,
                comparison: Arc::default(),
                equal_scale: true,
            });
        }
        add_time_series(
            &mut plots,
            "Height change",
            "Elapsed (s) · Height change (m)",
            &trajectory.t,
            &trajectory.z,
        );
        if let Some(lag) = &trajectory.lag {
            add_time_series(
                &mut plots,
                "SLAM lag",
                "Elapsed (s) · Lag (s)",
                &lag.t,
                &lag.seconds,
            );
        }
    }
    if let Some(evaluation) = &run.detail.evaluation {
        if let Some((t, error)) = &evaluation.series.ape {
            add_time_series(
                &mut plots,
                "Absolute pose error",
                "Elapsed (s) · Absolute pose error (m)",
                t,
                error,
            );
        }
        if let Some((t, error)) = &evaluation.series.rpe {
            add_time_series(
                &mut plots,
                "Relative pose error",
                "Elapsed (s) · Relative pose error (m)",
                t,
                error,
            );
        }
    }
    if let Some(reference) = &run.detail.reference {
        if let Some((t, error)) = &reference.series.ape {
            add_time_series(
                &mut plots,
                "Reference deviation",
                "Elapsed (s) · Deviation from reference (m)",
                t,
                error,
            );
        }
    }
    if let Some(amcl) = &run.detail.amcl {
        add_time_series(
            &mut plots,
            "AMCL position error",
            "Elapsed (s) · AMCL position error (m)",
            &amcl.t,
            &amcl.error,
        );
    }
    plots
}

fn add_time_series(
    plots: &mut Vec<Plot>,
    name: &'static str,
    axes: &'static str,
    x: &[f32],
    y: &[f32],
) {
    let points = series(x, y);
    if !points.is_empty() {
        plots.push(Plot {
            name,
            axes,
            primary: name,
            secondary: None,
            points,
            comparison: Arc::default(),
            equal_scale: false,
        });
    }
}

#[derive(Script, ScriptHook, Widget)]
pub struct EvaluationPlot {
    #[uid]
    uid: WidgetUid,
    #[source]
    source: ScriptObjectRef,
    #[walk]
    walk: Walk,
    #[redraw]
    #[live]
    draw_bg: DrawColor,
    #[live]
    draw_series: DrawVector,
    #[rust]
    plot: Option<Plot>,
}

impl EvaluationPlot {
    pub(super) fn show(&mut self, cx: &mut Cx, plot: Option<Plot>) {
        self.plot = plot;
        self.redraw(cx);
    }
}

impl Widget for EvaluationPlot {
    fn draw_walk(&mut self, cx: &mut Cx2d, _scope: &mut Scope, walk: Walk) -> DrawStep {
        let rect = cx.walk_turtle(walk);
        let light = dorobot_studio_core::ui::frame::light_mode() > 0.5;
        self.draw_bg.color = if light {
            vec4(0.95, 0.96, 0.98, 1.0)
        } else {
            vec4(0.06, 0.09, 0.14, 1.0)
        };
        self.draw_bg.draw_abs(cx, rect);
        let Some(plot) = self.plot.as_ref() else {
            return DrawStep::done();
        };
        let Some((min, max)) = plot.bounds() else {
            return DrawStep::done();
        };
        let margin = dvec2(12.0, 12.0);
        let size = rect.size - margin * 2.0;
        if size.x < 1.0 || size.y < 1.0 {
            return DrawStep::done();
        }

        let origin = rect.pos + margin;
        let span = dvec2((max[0] - min[0]).max(0.001), (max[1] - min[1]).max(0.001));
        let mut scale = dvec2(size.x / span.x, size.y / span.y);
        if plot.equal_scale {
            scale = dvec2(scale.x.min(scale.y), scale.x.min(scale.y));
        }
        let project = |[x, y]: [f32; 2]| {
            let x =
                origin.x + (size.x - scale.x * span.x) * 0.5 + (f64::from(x) - min[0]) * scale.x;
            let y =
                origin.y + (size.y + scale.y * span.y) * 0.5 - (f64::from(y) - min[1]) * scale.y;
            (x as f32, y as f32)
        };
        let draw = &mut self.draw_series;
        draw.begin();
        draw.set_color_hex(if light { 0xd3dbe7 } else { 0x25364c }, 1.0);
        for division in 0..=4 {
            let frac = f64::from(division) / 4.0;
            let x = (origin.x + size.x * frac) as f32;
            let y = (origin.y + size.y * frac) as f32;
            draw.move_to(x, origin.y as f32);
            draw.line_to(x, (origin.y + size.y) as f32);
            draw.stroke(1.0);
            draw.move_to(origin.x as f32, y);
            draw.line_to((origin.x + size.x) as f32, y);
            draw.stroke(1.0);
        }
        for (points, color) in [(&plot.comparison, 0xd6892d), (&plot.points, 0x398af2)] {
            let Some((first, rest)) = points.split_first() else {
                continue;
            };
            draw.set_color_hex(color, 1.0);
            let (x, y) = project(*first);
            if rest.is_empty() {
                draw.circle(x, y, 2.0);
                draw.fill();
            } else {
                draw.move_to(x, y);
                for point in rest {
                    let (x, y) = project(*point);
                    draw.line_to(x, y);
                }
                draw.stroke(2.0);
            }
        }
        draw.end(cx);
        DrawStep::done()
    }
}
