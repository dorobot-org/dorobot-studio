// Publish the clock of completed physical control ticks in nominal SI seconds.
// The frozen native substep period is stored as f32, so use its exact reciprocal
// rather than widening its binary approximation before accumulating time.
fn stand_completed_time_s(ticks: u32, decimation: u32, sim_dt: f32) -> f64 {
    assert_eq!(decimation, 4);
    assert_eq!(sim_dt, 1.0 / 200.0);
    f64::from(ticks) * f64::from(decimation) / f64::from(sim_dt.recip())
}

#[cfg(test)]
mod stand_clock_tests {
    use super::*;
    #[test]
    fn every_completed_tick_meets_the_existing_wire_clock_precision() {
        for ticks in 0..=500 {
            let stamp = stand_completed_time_s(ticks, 4, 1.0 / 200.0);
            assert!((stamp - f64::from(ticks) * 0.02).abs() < 1e-8);
        }
        assert_eq!(stand_completed_time_s(10, 4, 1.0 / 200.0), 0.2);
        assert_eq!(stand_completed_time_s(500, 4, 1.0 / 200.0), 10.0);
        let legacy = f64::from(10_f32 * 0.02);
        assert!((legacy - 0.2).abs() > 1e-8, "reproduce the observed f32 framing defect");
    }
    #[test]
    #[should_panic]
    fn an_unreviewed_native_period_cannot_be_reported_as_the_frozen_clock() {
        stand_completed_time_s(10, 4, 1.0 / 100.0);
    }
}
