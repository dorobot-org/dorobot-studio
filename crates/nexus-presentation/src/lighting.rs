//! Bounded, scene-authored raster lighting. All vectors use the caller's Y-up
//! presentation frame; this module contains no workshop positions or geometry.
use kiss3d::prelude::*;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;

/// Directional lights require four cascades; a spot requires one atlas layer.
pub(crate) const SHADOW_ATLAS_LAYERS: usize = 8;
pub(crate) const DEFAULT_SSAO_RADIUS_M: f32 = 0.18;

macro_rules! field {
    ($dict:expr, $name:expr, $ty:ty, $default:expr) => {
        match $dict.get_item($name)? {
            Some(value) => value.extract::<$ty>()?,
            None => $default,
        }
    };
}

#[derive(Clone, Debug)]
pub(crate) struct LightSpec {
    pub kind: String,
    pub position: Vec3,
    pub direction: Vec3,
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
    pub inner_angle: f32,
    pub outer_angle: f32,
    pub shadows: bool,
}

impl LightSpec {
    fn parse(dict: &Bound<'_, PyDict>) -> PyResult<Self> {
        keys(
            dict,
            &[
                "kind",
                "position",
                "direction",
                "color",
                "intensity",
                "range",
                "inner_angle",
                "outer_angle",
                "shadows",
            ],
        )?;
        let kind = field!(dict, "kind", String, "directional".to_owned());
        if !["directional", "point", "spot"].contains(&kind.as_str()) {
            return Err(PyValueError::new_err("Light kind must be directional, point, or spot; raster area lights are unsupported"));
        }
        let position = field!(dict, "position", [f32; 3], [0.; 3]);
        let direction = field!(dict, "direction", [f32; 3], [0., -1., 0.]);
        let color = field!(dict, "color", [f32; 3], [1.; 3]);
        let intensity = field!(dict, "intensity", f32, 1.);
        let range = field!(dict, "range", f32, 4.);
        let inner_angle = field!(dict, "inner_angle", f32, 0.35);
        let outer_angle = field!(dict, "outer_angle", f32, 0.7);
        let shadows = field!(dict, "shadows", bool, false);
        finite(&position, "Light position")?;
        finite(&direction, "Light direction")?;
        color_range(&color, "Light color")?;
        bound(intensity, 0., 128., "Light intensity")?;
        if kind != "directional" {
            bound(range, 0.05, 1000., "Light range")?;
        }
        let direction = Vec3::from_array(direction);
        if kind != "point" && direction.length_squared() < 1e-12 {
            return Err(PyValueError::new_err(
                "Directional and spot light directions must be nonzero",
            ));
        }
        if kind == "spot" {
            bound(inner_angle, 0., 1.55, "Spot inner angle (radians)")?;
            bound(outer_angle, 0.001, 1.56, "Spot outer angle (radians)")?;
            if inner_angle >= outer_angle {
                return Err(PyValueError::new_err(
                    "Spot inner angle must be smaller than outer angle",
                ));
            }
        }
        // A point light consumes six shadow-map faces. This real-time profile
        // deliberately uses points as fill; directional/spot lights share the
        // explicit layer budget rather than silently dropping excess casters.
        if kind == "point" && shadows {
            return Err(PyValueError::new_err("Use a spot or directional key for shadows; point fill lights must have shadows=false"));
        }
        Ok(Self {
            kind,
            position: Vec3::from_array(position),
            direction: direction.normalize_or(Vec3::NEG_Y),
            color,
            intensity,
            range,
            inner_angle,
            outer_angle,
            shadows,
        })
    }

    pub fn light(&self) -> Light {
        let light = match self.kind.as_str() {
            "point" => Light::point(self.range),
            "spot" => Light::spot(self.inner_angle, self.outer_angle, self.range),
            _ => Light::directional(self.direction),
        };
        light
            .with_color(Color::new(self.color[0], self.color[1], self.color[2], 1.))
            .with_intensity(self.intensity)
            .with_enabled(self.intensity > 0.)
            .with_casts_shadows(self.shadows)
    }

    pub fn rotation(&self) -> Quat {
        if self.kind == "spot" {
            Quat::from_rotation_arc(Vec3::NEG_Z, self.direction)
        } else {
            Quat::IDENTITY
        }
    }

    pub fn shadow_layers(&self) -> usize {
        if !self.shadows || self.intensity <= 0.0 {
            0
        } else if self.kind == "directional" {
            4
        } else if self.kind == "spot" {
            1
        } else {
            0
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LightingProfile {
    pub lights: Vec<LightSpec>,
    pub ambient: f32,
    pub environment: f32,
    pub environment_rotation: f32,
    pub exposure: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub shadow_softness: f32,
    pub ssao_radius_m: f32,
    pub background: [f32; 3],
}

impl LightingProfile {
    /// Preserve the original renderer behavior for callers that do not supply
    /// a scene rig. Real rooms configure their own window and workbench lights.
    pub fn fallback(night: bool) -> Self {
        Self {
            lights: vec![LightSpec {
                kind: "directional".into(),
                position: Vec3::ZERO,
                direction: Vec3::new(-0.6, -1., -0.4).normalize(),
                color: [1.; 3],
                intensity: 2.,
                range: 4.,
                inner_angle: 0.35,
                outer_angle: 0.7,
                shadows: true,
            }],
            ambient: if night { 0.035 } else { 0.08 },
            environment: if night { 0.22 } else { 0.65 },
            environment_rotation: 0.4,
            exposure: 1.,
            contrast: 1.,
            saturation: 1.,
            shadow_softness: 1.,
            ssao_radius_m: DEFAULT_SSAO_RADIUS_M,
            background: if night {
                [0.018, 0.025, 0.04]
            } else {
                [0.22, 0.26, 0.3]
            },
        }
    }

    pub fn parse(dict: &Bound<'_, PyDict>, night: bool) -> PyResult<Self> {
        keys(
            dict,
            &[
                "lights",
                "ambient",
                "environment",
                "environment_rotation",
                "exposure",
                "contrast",
                "saturation",
                "shadow_softness",
                "ssao_radius_m",
                "background",
            ],
        )?;
        let raw = dict
            .get_item("lights")?
            .ok_or_else(|| PyValueError::new_err("Lighting profile requires a lights list"))?
            .extract::<Vec<Py<PyDict>>>()?;
        if raw.len() > 8 {
            return Err(PyValueError::new_err(
                "Real-time lighting supports at most eight lights per profile",
            ));
        }
        let lights: Vec<_> = raw
            .iter()
            .map(|v| LightSpec::parse(v.bind(dict.py())))
            .collect::<PyResult<_>>()?;
        let requested_layers: usize = lights.iter().map(LightSpec::shadow_layers).sum();
        if requested_layers > SHADOW_ATLAS_LAYERS {
            return Err(PyValueError::new_err(format!(
                "Lighting requests {requested_layers} shadow atlas layers; the real-time budget is {SHADOW_ATLAS_LAYERS} (directional=4, spot=1)")));
        }
        let defaults = Self::fallback(night);
        let ambient = field!(dict, "ambient", f32, defaults.ambient);
        let environment = field!(dict, "environment", f32, defaults.environment);
        let environment_rotation = field!(
            dict,
            "environment_rotation",
            f32,
            defaults.environment_rotation
        );
        let exposure = field!(dict, "exposure", f32, defaults.exposure);
        let contrast = field!(dict, "contrast", f32, defaults.contrast);
        let saturation = field!(dict, "saturation", f32, defaults.saturation);
        let shadow_softness = field!(dict, "shadow_softness", f32, defaults.shadow_softness);
        let ssao_radius_m = field!(dict, "ssao_radius_m", f32, defaults.ssao_radius_m);
        let background = field!(dict, "background", [f32; 3], defaults.background);
        bound(ambient, 0., 1., "Ambient intensity")?;
        bound(environment, 0., 16., "Environment intensity")?;
        finite(&[environment_rotation], "Environment rotation")?;
        bound(exposure, 0.01, 16., "Exposure")?;
        bound(contrast, 0.5, 1.5, "Contrast")?;
        bound(saturation, 0., 1.5, "Saturation")?;
        bound(shadow_softness, 1., 2., "Shadow softness")?;
        bound(ssao_radius_m, 0.005, 1., "SSAO radius (metres)")?;
        color_range(&background, "Background color")?;
        Ok(Self {
            lights,
            ambient,
            environment,
            environment_rotation,
            exposure,
            contrast,
            saturation,
            shadow_softness,
            ssao_radius_m,
            background,
        })
    }

    pub fn shadow_layers(&self) -> usize {
        self.lights.iter().map(LightSpec::shadow_layers).sum()
    }
}

fn keys(dict: &Bound<'_, PyDict>, allowed: &[&str]) -> PyResult<()> {
    for (key, _) in dict.iter() {
        let key = key.extract::<String>()?;
        if !allowed.contains(&key.as_str()) {
            return Err(PyValueError::new_err(format!(
                "Unknown lighting field: {key}"
            )));
        }
    }
    Ok(())
}
fn finite(values: &[f32], name: &str) -> PyResult<()> {
    if values.iter().any(|v| !v.is_finite()) {
        return Err(PyValueError::new_err(format!("{name} must be finite")));
    }
    Ok(())
}
fn bound(value: f32, min: f32, max: f32, name: &str) -> PyResult<()> {
    if !value.is_finite() || value < min || value > max {
        return Err(PyValueError::new_err(format!(
            "{name} must be within [{min}, {max}]"
        )));
    }
    Ok(())
}
fn color_range(color: &[f32; 3], name: &str) -> PyResult<()> {
    finite(color, name)?;
    if color.iter().any(|v| !(0.0..=1.0).contains(v)) {
        return Err(PyValueError::new_err(format!(
            "{name} must use linear RGB values in [0,1]"
        )));
    }
    Ok(())
}
