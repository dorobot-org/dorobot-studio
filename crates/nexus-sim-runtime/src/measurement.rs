//! Derived telemetry only. The pinned upstream serial kinematics function runs
//! on owned CPU buffers; no GPU write or simulation operation occurs here.
use anyhow::{Result, ensure};
use glamx::{UVec3, UVec4, Vec4};
use nexus3d::rbd::shaders::{
    Pose,
    dynamics::{
        LS_QUADS, MultibodyInfo, MultibodyLinkWorkspace, WS_QUADS, gpu_mb_kinematics_serial,
        ls_soa_to_structs, ws_soa_to_structs,
    },
    utils::BatchIndices,
};

pub const SOURCE: &str = "nexus-c94e14b-host-serial-kinematics-post-state-v1";

#[derive(Clone)]
pub struct Layout {
    pub batches: BatchIndices,
    pub infos: Vec<MultibodyInfo>,
    pub statics: Vec<UVec4>,
    pub links_cap: u32,
}

pub struct Derived {
    pub links: Vec<MultibodyLinkWorkspace>,
    pub poses: Vec<Pose>,
}

// This is the existing measured-quaternion validity envelope, not an SE(3)
// matrix tolerance. Unit-length roundoff is removed only after validation;
// arbitrary, zero or nonfinite quaternions must never become valid telemetry.
pub fn unit_pose(pose: &mut Pose) -> Result<()> {
    ensure!(
        pose.translation.is_finite()
            && pose.rotation.is_finite()
            && (pose.rotation.length() - 1.).abs() <= 0.001,
        "Invalid post-state measured pose"
    );
    pose.rotation = pose.rotation.normalize();
    Ok(())
}

pub fn refresh_cpu(
    layout: &Layout,
    mut workspace: Vec<Vec4>,
    mut poses: Vec<Pose>,
    dofs: &[f32],
) -> Result<Derived> {
    let b = &layout.batches;
    // This owner supports one environment and its one assembled G1. Reject a
    // changed topology before entering the upstream unchecked shader indexers.
    ensure!(
        b.num_batches == 1 && b.multibodies_len == 1,
        "Unsupported measurement batch layout"
    );
    ensure!(
        layout.links_cap == b.links_batch_capacity,
        "Measurement link capacity changed"
    );
    ensure!(
        workspace.len() == layout.links_cap as usize * WS_QUADS as usize,
        "Measurement workspace layout changed"
    );
    ensure!(
        layout.statics.len() == layout.links_cap as usize * LS_QUADS as usize,
        "Measurement static layout changed"
    );
    ensure!(
        !layout.infos.is_empty(),
        "Measurement multibody descriptor missing"
    );
    let mb = &layout.infos[0];
    ensure!(
        mb.num_links > 0 && mb.first_link + mb.num_links <= layout.links_cap,
        "Measurement link range invalid"
    );
    ensure!(
        mb.first_dof as usize + mb.ndofs as usize <= dofs.len(),
        "Measurement velocity range invalid"
    );
    let statics = ls_soa_to_structs(&layout.statics, b.num_batches);
    for k in 0..mb.num_links {
        let s = &statics[(mb.first_link + k) as usize];
        ensure!(
            (s.rb_id as usize) < poses.len(),
            "Measurement body index invalid"
        );
        ensure!(
            k == 0 || s.parent_link_id < k,
            "Measurement parent ordering invalid"
        );
        ensure!(
            s.assembly_id + s.ndofs <= mb.ndofs,
            "Measurement joint range invalid"
        );
        ensure!(
            s.data.locked_axes & !0x3f == 0,
            "Measurement joint mask invalid"
        );
        ensure!(
            s.ndofs == 6 - s.data.locked_axes.count_ones(),
            "Measurement joint mask disagrees with DoFs"
        );
    }
    // The original Rust shader function is exported on the host. This invokes
    // no backend, command encoder, dynamics assembly, constraint solve or step.
    gpu_mb_kinematics_serial(
        UVec3::ZERO,
        &layout.infos,
        &layout.statics,
        &mut workspace,
        &mut poses,
        dofs,
        b,
    );
    let mut links = ws_soa_to_structs(&workspace, layout.links_cap, b.num_batches);
    // Host FK composes f32 quaternions without renormalizing them. A finite
    // near-unit quaternion represents an orientation, but Mat3::from_quat and
    // SAT rotation both require a unit quaternion. Correct the owned telemetry
    // once, before either consumer sees it; never write it to GPU state. Keep
    // both native measurement views identical, including camera carriers.
    // Body buffers may contain unused capacity: validate active poses only.
    for (ws, stat) in links[mb.first_link as usize..(mb.first_link + mb.num_links) as usize]
        .iter_mut()
        .zip(&statics[mb.first_link as usize..(mb.first_link + mb.num_links) as usize])
    {
        ensure!(
            ws.rb_vels.linear.is_finite()
                && ws.rb_vels.angular.is_finite(),
            "Nonfinite post-state derived measurement"
        );
        unit_pose(&mut ws.local_to_world)?;
        poses[stat.rb_id as usize] = ws.local_to_world;
    }
    Ok(Derived { links, poses })
}

#[cfg(test)]
mod tests {
    use super::*;
    use glamx::{Quat, Vec3};
    use nexus3d::rbd::shaders::dynamics::{
        GenericJoint, JointLimits, JointMotor, LocalMassProperties, MULTIBODY_ROOT,
        MultibodyLinkStatic, ls_soa_from_structs, ws_soa_from_structs,
    };

    fn stat(rb: u32, parent: u32, assembly: u32, locked: u32, com: Vec3) -> MultibodyLinkStatic {
        MultibodyLinkStatic {
            rb_id: rb,
            parent_link_id: parent,
            multibody_id: 0,
            assembly_id: assembly,
            ndofs: 6 - locked.count_ones(),
            kinematic: 0,
            ancestor_dofs: [0, 0],
            data: GenericJoint {
                local_frame_a: Pose::IDENTITY,
                local_frame_b: Pose::IDENTITY,
                locked_axes: locked,
                limit_axes: 0,
                motor_axes: 0,
                coupled_axes: 0,
                limits: [JointLimits::default(); 6],
                motors: [JointMotor::default(); 6],
            },
            local_mprops: LocalMassProperties {
                com,
                ..Default::default()
            },
        }
    }

    fn workspace(count: u32) -> Vec<MultibodyLinkWorkspace> {
        let mut out = ws_soa_to_structs(
            &vec![Vec4::ZERO; count as usize * WS_QUADS as usize],
            count,
            1,
        );
        for w in &mut out {
            w.joint_rot = Quat::IDENTITY;
            w.local_to_world = Pose::IDENTITY;
            w.local_to_parent = Pose::IDENTITY;
        }
        out
    }

    fn layout(statics: &[MultibodyLinkStatic], floating: bool) -> Layout {
        let ndofs = statics.iter().map(|s| s.ndofs).sum();
        let links_cap = statics.len() as u32;
        Layout {
            batches: BatchIndices {
                num_batches: 1,
                multibodies_len: 1,
                links_batch_capacity: links_cap,
                dof_batch_capacity: ndofs,
                ..Default::default()
            },
            infos: vec![MultibodyInfo {
                num_links: links_cap,
                ndofs,
                root_is_dynamic: u32::from(floating),
                ..Default::default()
            }],
            statics: ls_soa_from_structs(statics, 1),
            links_cap,
        }
    }

    fn near(v: Vec3, expected: Vec3) {
        assert!(
            (v - expected).length() < 2e-6,
            "actual={v:?} expected={expected:?}"
        );
    }

    #[test]
    fn fixed_root_revolute_and_fixed_child_use_post_fk_and_com_twist() {
        let root = stat(0, MULTIBODY_ROOT, 0, 0x3f, Vec3::new(0.1, 0., 0.));
        let mut arm = stat(1, 0, 0, 0x3f & !(1 << 5), Vec3::new(0.2, 0., 0.));
        arm.data.local_frame_a =
            Pose::from_parts(Vec3::new(0.3, 0.1, 0.), Quat::from_rotation_x(0.4));
        arm.data.local_frame_b = Pose::from_translation(Vec3::new(-0.1, 0., 0.));
        let mut fixed = stat(2, 1, 1, 0x3f, Vec3::new(0., 0.07, 0.));
        fixed.data.local_frame_a =
            Pose::from_parts(Vec3::new(0.15, 0., 0.1), Quat::from_rotation_y(0.2));
        let statics = [root, arm, fixed];
        let l = layout(&statics, false);
        let mut ws = workspace(3);
        ws[1].coords[5] = 0.7;
        ws[1].joint_rot = Quat::from_rotation_z(0.7);
        // Deliberately stale derived transforms, already-current coordinates.
        ws[1].local_to_world = Pose::from_translation(Vec3::splat(-9.));
        let fixed_pose = Pose::from_parts(Vec3::new(1., 2., 3.), Quat::from_rotation_z(0.3));
        let dofs = [1.2];
        let input = ws_soa_from_structs(&ws, 3, 1);
        let input_copy = input.clone();
        let poses = vec![
            fixed_pose,
            Pose::IDENTITY,
            Pose::IDENTITY,
            Pose::from_translation(Vec3::splat(7.)),
        ];
        let independent_object = poses[3];
        let d = refresh_cpu(&l, input.clone(), poses, &dofs).unwrap();
        assert_eq!(input, input_copy);
        assert_eq!(dofs, [1.2]);
        let expected_arm = fixed_pose * arm.body_to_parent(ws[1].joint_rot, &ws[1].coords);
        let expected_fixed = expected_arm * fixed.body_to_parent(ws[2].joint_rot, &ws[2].coords);
        near(
            d.links[0].local_to_world.translation,
            fixed_pose.translation,
        );
        near(
            d.links[1].local_to_world.translation,
            expected_arm.translation,
        );
        near(
            d.links[2].local_to_world.translation,
            expected_fixed.translation,
        );
        let axis = fixed_pose.rotation * arm.data.local_frame_a.rotation * Vec3::Z;
        let omega = axis * 1.2;
        let anchor = expected_arm * arm.data.local_frame_b.translation;
        near(d.links[1].rb_vels.angular, omega);
        near(
            d.links[1].rb_vels.linear,
            omega.cross(expected_arm * arm.local_mprops.com - anchor),
        );
        near(d.links[2].rb_vels.angular, omega);
        near(
            d.links[2].rb_vels.linear,
            omega.cross(expected_fixed * fixed.local_mprops.com - anchor),
        );
        near(d.poses[3].translation, independent_object.translation);
        assert_eq!(d.links[1].coords, ws[1].coords);
        assert_eq!(d.links[1].joint_rot, ws[1].joint_rot);
    }

    #[test]
    fn floating_noncommuting_rotation_uses_quaternion_and_world_solver_com_twist() {
        let root = stat(0, MULTIBODY_ROOT, 0, 0, Vec3::new(0.06, -0.04, 0.08));
        let mut child = stat(1, 0, 6, 0x3f & !(1 << 4), Vec3::new(0.13, 0., 0.));
        child.data.local_frame_a =
            Pose::from_parts(Vec3::new(0.2, 0.1, 0.3), Quat::from_rotation_z(0.4));
        let l = layout(&[root, child], true);
        let mut ws = workspace(2);
        ws[0].coords = [0.4, -0.5, 0.9, 4.2, -3.1, 8.6];
        ws[0].joint_rot = Quat::from_rotation_x(0.7) * Quat::from_rotation_z(-0.9);
        ws[1].coords[4] = 0.6;
        ws[1].joint_rot = Quat::from_rotation_y(0.6);
        let dofs = [0.3, -0.2, 0.1, -0.4, 0.5, 0.6, 0.7];
        let d = refresh_cpu(
            &l,
            ws_soa_from_structs(&ws, 2, 1),
            vec![Pose::IDENTITY; 2],
            &dofs,
        )
        .unwrap();
        let expected_root = Pose::from_parts(Vec3::new(0.4, -0.5, 0.9), ws[0].joint_rot);
        let expected_child = expected_root * child.body_to_parent(ws[1].joint_rot, &ws[1].coords);
        assert!(
            d.links[0]
                .local_to_world
                .rotation
                .dot(ws[0].joint_rot)
                .abs()
                > 0.999999
        );
        near(
            d.links[1].local_to_world.translation,
            expected_child.translation,
        );
        let root_v = Vec3::new(0.3, -0.2, 0.1);
        let root_w = Vec3::new(-0.4, 0.5, 0.6);
        near(d.links[0].rb_vels.linear, root_v);
        near(d.links[0].rb_vels.angular, root_w);
        let joint_w = expected_root.rotation * child.data.local_frame_a.rotation * Vec3::Y * 0.7;
        let com = expected_child * child.local_mprops.com;
        let root_com = expected_root * root.local_mprops.com;
        let anchor = expected_child * child.data.local_frame_b.translation;
        near(d.links[1].rb_vels.angular, root_w + joint_w);
        near(
            d.links[1].rb_vels.linear,
            root_v + root_w.cross(com - root_com) + joint_w.cross(com - anchor),
        );
        // The free angular coordinates are an accumulator, not orientation.
        let mut same_rotation_different_accumulator = ws.clone();
        same_rotation_different_accumulator[0].coords[3..].copy_from_slice(&[-7., 0.2, 3.]);
        let other = refresh_cpu(
            &l,
            ws_soa_from_structs(&same_rotation_different_accumulator, 2, 1),
            vec![Pose::IDENTITY; 2],
            &dofs,
        )
        .unwrap();
        assert_eq!(d.links[0].local_to_world, other.links[0].local_to_world);
    }

    #[test]
    fn malformed_layout_is_rejected_before_shader_indexing() {
        let root = stat(0, MULTIBODY_ROOT, 0, 0, Vec3::ZERO);
        let l = layout(&[root], true);
        assert!(refresh_cpu(&l, vec![], vec![Pose::IDENTITY], &[0.; 6]).is_err());
        assert!(
            refresh_cpu(
                &l,
                ws_soa_from_structs(&workspace(1), 1, 1),
                vec![],
                &[0.; 6]
            )
            .is_err()
        );
        assert!(
            refresh_cpu(
                &l,
                ws_soa_from_structs(&workspace(1), 1, 1),
                vec![Pose::IDENTITY],
                &[]
            )
            .is_err()
        );
    }

    fn gram_error(pose: &Pose) -> f64 {
        let matrix = crate::scene::matrix(pose);
        (0..3).flat_map(|i| (0..3).map(move |j| {
            ((0..3).map(|k| matrix[k][i] as f64 * matrix[k][j] as f64).sum::<f64>()
                - f64::from(i == j)).abs()
        })).fold(0., f64::max)
    }

    #[test]
    fn near_unit_fk_chain_is_one_rigid_pose_for_sat_snapshot_and_camera() {
        use rapier3d::prelude::SharedShape;
        // Eight finite f32 joint accumulators, each only three eps below unit
        // length. Their combined half-turn reproduces the recorded order of
        // Gram error (>1e-5); this is not a JSON precision loss fixture.
        let count = 9;
        let mut statics = vec![stat(0, MULTIBODY_ROOT, 0, 0x3f, Vec3::ZERO)];
        let mut ws = workspace(count);
        let axis = Vec3::new(1., 1., 0.).normalize();
        for k in 1..count {
            let mut link = stat(k, k - 1, k - 1, 0x3f & !(1 << 5), Vec3::ZERO);
            link.data.local_frame_a.translation = Vec3::new(0.01, 0.02, 0.03);
            statics.push(link);
            let q = Quat::from_axis_angle(axis, std::f32::consts::PI / 8.);
            ws[k as usize].joint_rot = Quat::from_xyzw(
                q.x * (1. - 3. * f32::EPSILON), q.y * (1. - 3. * f32::EPSILON),
                q.z * (1. - 3. * f32::EPSILON), q.w * (1. - 3. * f32::EPSILON),
            );
        }
        let l = layout(&statics, false);
        let input = ws_soa_from_structs(&ws, count, 1);
        let mut raw = input.clone();
        let mut raw_poses = vec![Pose::IDENTITY; count as usize + 1];
        let dofs = vec![0.; count as usize - 1];
        gpu_mb_kinematics_serial(UVec3::ZERO, &l.infos, &l.statics, &mut raw,
            &mut raw_poses, &dofs, &l.batches);
        let uncorrected = raw_poses[count as usize - 1];
        assert!(gram_error(&uncorrected) > 1e-5);
        // Deliberately invalid unused GPU capacity must not be interpreted as
        // an active rigid body. The fixed root and mapped links are active.
        let mut poses = vec![Pose::IDENTITY; count as usize + 1];
        poses[count as usize].rotation = Quat::from_xyzw(0., 0., 0., 0.);
        let derived = refresh_cpu(&l, input.clone(), poses, &dofs).unwrap();
        assert_eq!(input, ws_soa_from_structs(&ws, count, 1));
        let shape = SharedShape::cuboid(0.025, 0.02, 0.01);
        for (i, measured) in derived.links.iter().take(count as usize).enumerate() {
            let pose = &measured.local_to_world;
            assert_eq!(*pose, derived.poses[i]);
            assert_eq!(measured.joint_rot, ws[i].joint_rot);
            assert_eq!(measured.coords, ws[i].coords);
            // Exact release-validator Gram and determinant conditions (f64
            // products of the persisted f32 matrix); retain its 1e-5 limit.
            assert!(gram_error(pose) <= 1e-5);
            let m = crate::scene::matrix(pose);
            let a = m[0]; let b = m[1]; let c = m[2];
            let det = a[0] as f64 * (b[1] as f64*c[2] as f64-b[2] as f64*c[1] as f64)
                - a[1] as f64*(b[0] as f64*c[2] as f64-b[2] as f64*c[0] as f64)
                + a[2] as f64*(b[0] as f64*c[1] as f64-b[1] as f64*c[0] as f64);
            assert!((det - 1.).abs() <= 1e-5);
            let local = Vec3::new(0.025, -0.02, 0.01);
            let matrix_point = Vec3::from_array(std::array::from_fn(|r|
                m[r][0]*local.x + m[r][1]*local.y + m[r][2]*local.z + m[r][3]));
            near(matrix_point, *pose * local);
            // SAT consumes the same canonical pose as native snapshot and
            // camera carrier matrices, rather than separately repairing it.
            let separation = crate::geometry::signed_separation(pose, shape.as_ref(),
                &Pose::IDENTITY, shape.as_ref()).unwrap();
            let from_pose_array = crate::geometry::signed_separation(&derived.poses[i],
                shape.as_ref(), &Pose::IDENTITY, shape.as_ref()).unwrap();
            assert_eq!(separation, from_pose_array);
        }
    }

    #[test]
    fn unit_pose_rejects_invalid_instead_of_normalizing_arbitrary_data() {
        for q in [Quat::from_xyzw(0.,0.,0.,0.), Quat::from_xyzw(0.,0.,0.,2.),
            Quat::from_xyzw(f32::NAN,0.,0.,1.), Quat::from_xyzw(f32::INFINITY,0.,0.,1.),
            Quat::from_xyzw(f32::MAX,0.,0.,1.), Quat::from_xyzw(0.,0.,0.,0.998)] {
            let mut pose = Pose::from_parts(Vec3::ZERO, q);
            assert!(unit_pose(&mut pose).is_err());
        }
        let mut pose = Pose::from_parts(Vec3::new(f32::NAN,0.,0.), Quat::IDENTITY);
        assert!(unit_pose(&mut pose).is_err());
        let mut pose = Pose::from_parts(Vec3::new(1.,2.,3.), Quat::from_xyzw(0.,0.,0.,0.9999));
        unit_pose(&mut pose).unwrap();
        assert_eq!(pose.translation, Vec3::new(1.,2.,3.));
        assert!(gram_error(&pose) <= 1e-5);
    }
}
