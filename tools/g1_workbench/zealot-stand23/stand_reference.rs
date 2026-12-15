// This task keeps the existing 79/90 layout, with static cues matching the
// zero-velocity motor target and the two planted feet at reference frame zero.
fn stand_reference_cues(actor: &mut [f32], critic: &mut [f32]) {
    assert_eq!((actor.len(), critic.len()), (79, 90));
    actor[43..45].copy_from_slice(&[0.0, 1.0]);
    actor[65..77].fill(0.0);
    actor[77..79].fill(1.0);
    critic[43..45].copy_from_slice(&actor[43..45]);
    critic[65..79].copy_from_slice(&actor[65..79]);
}

#[cfg(test)]
mod stand_tests {
    use super::*;
    #[test]
    fn static_cues_preserve_measured_state_and_reference_positions() {
        let mut actor = [3.0; 79];
        let mut critic = [4.0; 90];
        stand_reference_cues(&mut actor, &mut critic);
        assert_eq!(&actor[43..45], &[0.0, 1.0]);
        assert_eq!(&actor[65..77], &[0.0; 12]);
        assert_eq!(&actor[77..79], &[1.0, 1.0]);
        assert_eq!(&actor[53..65], &[3.0; 12]);
        assert_eq!(&actor[..43], &[3.0; 43]);
        assert_eq!(&critic[79..90], &[4.0; 11]);
        assert_eq!(&critic[65..79], &actor[65..79]);
    }
}
