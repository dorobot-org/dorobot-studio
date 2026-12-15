pub fn verify_cpu_sphere_scene(xml:&str,seed:u64)->serde_json::Value{
    let mjcf=parse_mjcf(xml);let spec=walk23_spec(&mjcf);
    let mut sample=Lcg::new(seed);let mut dr=DrParams::default();
    dr.spawn_yaw=sample.range(-0.025,0.025);dr.spawn_roll=sample.range(-0.012,0.012);dr.friction=sample.range(0.94,1.06);
    let (scene,ids)=build_env_scene(&mjcf,&spec,&dr,0.005,None);
    let mut feet=[0usize;2];let mut minimum=f32::INFINITY;
    for (i,co) in scene.colliders.iter(){
        if let Some(ball)=co.shape().as_ball(){
            let h=co.parent().unwrap();let owner=h.into_raw_parts().0 as usize;
            let side=ids.foot_links.iter().position(|&l|l as usize==owner).unwrap();
            let p=walk23_sole_spheres(&mjcf[owner].name)[feet[side]];
            let local=co.position_wrt_parent().unwrap().translation;
            assert!((local-Vec3::new(p[0],p[1],p[2])).length()<1e-7&&(ball.radius-p[3]).abs()<1e-7);
            let c=scene.bodies[h].position()*local;
            minimum=minimum.min(c.z-ball.radius);feet[side]+=1;
            assert!(i.into_raw_parts().0<30);
        }
    }
    assert_eq!((feet,scene.bodies.len(),scene.colliders.len(),ids.dofs_per_batch),([4,4],25,31,29));
    assert!((minimum-0.002).abs()<2e-6);
    serde_json::json!({"seed":seed,"foot_body_link_ids":ids.foot_links,"collider_stride":31,"real_bodies":25,
        "spheres_per_foot":feet,"minimum_sphere_clearance_m":minimum,"native_gpu_created":false})
}
impl BipedNexusBatchEnv {
    pub async fn sphere_contact_readback(&mut self)->serde_json::Value{
        let (counts,manifolds)=self.dbg_contacts().await;
        let (_,slots)=self.dbg_mb_contacts().await;
        let buf=self.state.multibodies().contact_sensor_out().buffer();
        let mut sensed=vec![0.;buf.len()];self.gpu.slow_read_buffer(buf,&mut sensed).await.unwrap();
        let mut ids=Vec::new();
        let mut summed=[0.0f32;2];let mut n=0;
        for m in manifolds.iter().take(counts[0] as usize).filter(|m|m.contact.len>0) {
            let (co,owner)=if m.colliders.x==self.ground_collider(0){(m.colliders.y,m.bodies.y)}
                else{assert_eq!(m.colliders.y,self.ground_collider(0));(m.colliders.x,m.bodies.x)};
            let link=self.state.multibodies().link_of_body(0,owner)[1];
            let side=self.idx.foot_links.iter().position(|v|*v==link).unwrap();
            // A sphere against a plane supplies at most one geometric contact.
            assert_eq!(m.contact.len,1);
            let c=&slots[n];assert_eq!((c.kind,c.link_id),(1,link));
            summed[side]+=c.impulse;
            ids.push(serde_json::json!([co,owner,link,side,c.impulse]));
            n+=3;
        }
        assert!((summed[0]-sensed[0]).abs()<1e-5 && (summed[1]-sensed[1]).abs()<1e-5);
        serde_json::json!({"last_time_substep_s":0.000625,"contacts_collider_owner_link_side_lambda":ids,
            "lambda_sum_by_foot":summed,"sensor_lambda":&sensed[..2]})
    }
    pub async fn verified_sphere_geometry(&mut self)->serde_json::Value{
        use nexus3d::rbd::shaders::shapes::Shape;
        let stride=self.idx.colliders_per_batch as usize;
        assert_eq!((self.n,stride,self.state.num_active_colliders()),(1,31,31));
        let buf=self.state.collider_parent().buffer();
        let mut parents=vec![0u32;buf.len()];self.gpu.slow_read_buffer(buf,&mut parents).await.unwrap();
        let buf=self.state.shapes().buffer();
        let mut shapes=vec![Shape::ball(0.);buf.len()];self.gpu.slow_read_buffer(buf,&mut shapes).await.unwrap();
        let buf=self.state.collider_world_poses().buffer();
        let mut world=vec![NexusPose::default();buf.len()];self.gpu.slow_read_buffer(buf,&mut world).await.unwrap();
        let initial_world=world.clone();
        let localbuf=self.state.audit_collider_locals().buffer();
        let mut local=vec![NexusPose::default();localbuf.len()];self.gpu.slow_read_buffer(localbuf,&mut local).await.unwrap();
        let before=self.state.audit_before_and_after_derived_sync(&self.gpu).await;
        self.pipeline.dbg_resync_collider_poses(&self.gpu,&mut self.state).unwrap();
        let after=self.state.audit_before_and_after_derived_sync(&self.gpu).await;
        assert_eq!(before.len(),after.len());
        for ((l,x),(r,y)) in before.iter().zip(&after){assert_eq!(l,r);assert!(x==y,"derived pose sync changed {l}");}
        let stable:Vec<_>=before.iter().map(|(name,data)|(*name,data.len())).collect();
        let buf=self.state.collider_world_poses().buffer();self.gpu.slow_read_buffer(buf,&mut world).await.unwrap();
        let bodies=self.snapshot().await;
        assert_eq!(bodies.len(),stride);
        let mut feet=Vec::new();
        for name in ["left_ankle_roll_link","right_ankle_roll_link"]{
            let owner=self.mjcf.iter().position(|b|b.name==name).unwrap();
            let ids:Vec<_>=(0..stride).filter(|&i|parents[i] as usize==owner).collect();
            let src=walk23_sole_spheres(name);
            assert_eq!(ids.len(),4);
            let link=self.state.multibodies().link_of_body(0,owner as u32)[1];
            assert!(self.idx.foot_links.contains(&link));
            let mut rows=vec![];
            for (&id,p) in ids.iter().zip(src) {
                assert_eq!(shapes[id].shape_type(),0);
                let radius=shapes[id].to_ball().radius;
                let lp=bodies[owner].inverse()*world[id].translation;
                let target=Vec3::new(p[0],p[1],p[2]);
                let error=(lp-target).length();
                let raw_local=local[id].translation;
                assert!((raw_local-target).length()<5e-6);
                let unsynced=bodies[owner].inverse()*initial_world[id].translation;
                assert!((radius-p[3]).abs()<1e-7 && error<5e-6,"sphere transform error {error}");
                rows.push(serde_json::json!({"collider":id,"radius":radius,"center_local":lp.to_array(),
                    "center_world":world[id].translation.to_array(),
                    "stored_local":raw_local.to_array(),"before_world":initial_world[id].translation.to_array(),
                    "before_local_error_m":(unsynced-target).length(),"center_error_m":error}));
            }
            feet.push(serde_json::json!({"body":owner,"owner_link":link,"name":name,"spheres":rows}));
        }
        serde_json::json!({"schema":"dorobot.zealot.foot-collider-readback.v1","feet":feet,
            "collider_stride":stride,"body_stride":bodies.len(),
            "same_time_resync_stable_ranges_bytes":stable,"real_body_count_including_ground":25,
            "ground_collider":self.ground_collider(0),"ground_parent_body":parents[30],"all_parents":parents})
    }
}
