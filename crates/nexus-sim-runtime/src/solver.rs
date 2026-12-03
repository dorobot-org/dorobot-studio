//! Init-only, attested Nexus solver overrides. Absence preserves upstream defaults.
use anyhow::{Result, ensure};
use nexus3d::rbd::dynamics::RbdSimParams;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    contact_natural_frequency: Option<f32>,
    contact_damping_ratio: Option<f32>,
    static_contact_natural_frequency: Option<f32>,
    static_contact_damping_ratio: Option<f32>,
    allowed_linear_error: Option<f32>,
    max_corrective_velocity: Option<f32>,
    prediction_distance: Option<f32>,
    contact_recycle_distance: Option<f32>,
    internal_pgs_iterations: Option<u32>,
    friction_in_bias_pass: Option<bool>,
}

impl Overrides {
    pub fn apply(&self, p: &mut RbdSimParams) -> Result<()> {
        macro_rules! field {
            ($source:ident,$target:ident,$lo:expr,$hi:expr) => {
                if let Some(v) = self.$source {
                    ensure!(
                        v.is_finite() && ($lo..=$hi).contains(&v),
                        "Invalid solver parameter: {}",
                        stringify!($source)
                    );
                    p.$target = v;
                }
            };
        }
        field!(
            contact_natural_frequency,
            contact_natural_frequency,
            0.1,
            10000.
        );
        field!(contact_damping_ratio, contact_damping_ratio, 0., 1000.);
        field!(
            static_contact_natural_frequency,
            static_contact_natural_frequency,
            0.1,
            10000.
        );
        field!(
            static_contact_damping_ratio,
            static_contact_damping_ratio,
            0.,
            1000.
        );
        field!(
            allowed_linear_error,
            normalized_allowed_linear_error,
            0.,
            0.1
        );
        field!(
            max_corrective_velocity,
            normalized_max_corrective_velocity,
            0.001,
            100.
        );
        field!(prediction_distance, normalized_prediction_distance, 0., 1.);
        field!(
            contact_recycle_distance,
            normalized_contact_recycle_distance,
            0.,
            1.
        );
        if let Some(n) = self.internal_pgs_iterations {
            ensure!(
                (1..=64).contains(&n),
                "Solver iterations must be within 1..64"
            );
            p.num_internal_pgs_iterations = n;
        }
        if let Some(v) = self.friction_in_bias_pass {
            p.friction_in_bias_pass = u32::from(v);
        }
        Ok(())
    }
}

pub fn describe(p: &RbdSimParams) -> Value {
    json!({"contact_natural_frequency":p.contact_natural_frequency,"contact_damping_ratio":p.contact_damping_ratio,
        "static_contact_natural_frequency":p.static_contact_natural_frequency,"static_contact_damping_ratio":p.static_contact_damping_ratio,
        "allowed_linear_error":p.normalized_allowed_linear_error,"max_corrective_velocity":p.normalized_max_corrective_velocity,
        "prediction_distance":p.normalized_prediction_distance,"contact_recycle_distance":p.normalized_contact_recycle_distance,
        "internal_pgs_iterations":p.num_internal_pgs_iterations,"friction_in_bias_pass":p.friction_in_bias_pass!=0,
        "length_unit_m":p.length_unit,"num_solver_iterations":p.num_solver_iterations,"friction_model":"coulomb"})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_overrides_preserve_every_attested_default_and_specific_override_is_isolated() {
        let mut p = RbdSimParams::default();
        let baseline = describe(&p);
        Overrides::default().apply(&mut p).unwrap();
        assert_eq!(describe(&p), baseline);
        let v: Overrides =
            serde_json::from_value(json!({"contact_recycle_distance":0.0005})).unwrap();
        v.apply(&mut p).unwrap();
        assert_eq!(p.normalized_contact_recycle_distance, 0.0005);
        assert_eq!(p.contact_natural_frequency, 30.);
    }
    #[test]
    fn malformed_or_unsafe_overrides_are_rejected() {
        for value in [
            json!({"internal_pgs_iterations":0}),
            json!({"contact_natural_frequency":-1}),
            json!({"contact_recycle_distance":2}),
        ] {
            let v: Overrides = serde_json::from_value(value).unwrap();
            assert!(v.apply(&mut RbdSimParams::default()).is_err());
        }
        for value in [
            json!({"unknown":1}),
            json!({"contact_natural_frequency":true}),
            json!({"friction_in_bias_pass":1}),
        ] {
            assert!(serde_json::from_value::<Overrides>(value).is_err());
        }
    }
}
