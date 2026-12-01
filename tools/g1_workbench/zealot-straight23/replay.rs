/// Replay deterministic inference against measured actions from a completed native recording.
pub fn verify_recording(model:&str,recording:&str)->serde_json::Value {
    use std::io::{BufRead,BufReader};
    let actor=crate::checkpoint_contract::load_walk_checkpoint(model).expect("invalid straight23 checkpoint");
    let file=std::fs::File::open(recording).expect("native recording");
    let mut previous:Option<Vec<f32>>=None;
    let mut frames=0u64;
    let mut max_error=0.0f32;
    for line in BufReader::new(file).lines().map(Result::unwrap) {
        let Some(payload)=line.strip_prefix("TRACE ") else {continue};
        let row:serde_json::Value=serde_json::from_str(payload).expect("native TRACE");
        assert_eq!(row["sequence"].as_u64(),Some(frames));
        let obs:Vec<f32>=serde_json::from_value(row["observation"].clone()).unwrap();
        let critic:Vec<f32>=serde_json::from_value(row["critic_observation"].clone()).unwrap();
        assert_eq!((obs.len(),critic.len()),(82,92));
        assert!(obs.iter().chain(&critic).all(|v|v.is_finite()));
        if let Some(expected)=previous.take() {
            let action:Vec<f32>=serde_json::from_value(row["action"].clone()).unwrap();
            assert_eq!(action.len(),12);
            assert!(action.iter().all(|v|v.is_finite()));
            for (a,b) in action.iter().zip(&expected){max_error=max_error.max((a-b).abs());}
        }
        let mean=actor.mean(&obs);
        assert!(mean.iter().all(|v|v.is_finite()) && actor.value(&critic).is_finite());
        previous=Some(mean);
        frames+=1;
    }
    assert!(frames>1 && max_error==0.0,"checkpoint actions differ from native recording");
    serde_json::json!({"frames":frames,"matched_actions":frames-1,"max_abs_action_difference":max_error,
                      "actor_input":82,"critic_input":92,"gpu_created":false})
}

