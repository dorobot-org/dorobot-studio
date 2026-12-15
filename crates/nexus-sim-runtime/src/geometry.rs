//! Full convex-polytope SAT over Parry's actual imported shapes, in f64.
use anyhow::{Result, bail, ensure};
use glamx::{DVec3, Pose3, Vec3};
use rapier3d::parry::shape::Shape;

struct Polytope {
    points: Vec<DVec3>,
    normals: Vec<DVec3>,
    edges: Vec<DVec3>,
}
fn polytope(shape: &dyn Shape, pose: &Pose3) -> Result<Polytope> {
    let rotate = |p: Vec3| pose.rotation.as_dquat() * p.as_dvec3();
    let point = |p: Vec3| rotate(p) + pose.translation.as_dvec3();
    if let Some(hull) = shape.as_convex_polyhedron() {
        return Ok(Polytope {
            points: hull.points().iter().map(|p| point(*p)).collect(),
            normals: hull.faces().iter().map(|f| rotate(f.normal)).collect(),
            edges: hull.edges().iter().map(|e| rotate(e.dir)).collect(),
        });
    }
    if let Some(cube) = shape.as_cuboid() {
        let h = cube.half_extents;
        let mut points = Vec::new();
        for x in [-h.x, h.x] {
            for y in [-h.y, h.y] {
                for z in [-h.z, h.z] {
                    points.push(point(Vec3::new(x, y, z)));
                }
            }
        }
        let axes = vec![rotate(Vec3::X), rotate(Vec3::Y), rotate(Vec3::Z)];
        return Ok(Polytope {
            points,
            normals: axes.clone(),
            edges: axes,
        });
    }
    bail!("Exact SAT geometry currently supports imported convex polyhedra and cuboids")
}

fn separation(a: &Polytope, b: &Polytope) -> Result<f64> {
    let mut answer = f64::NEG_INFINITY;
    let mut axes = 0;
    let candidates = a
        .normals
        .iter()
        .copied()
        .chain(b.normals.iter().copied())
        .chain(
            a.edges
                .iter()
                .flat_map(|a| b.edges.iter().map(move |b| a.cross(*b))),
        );
    for axis in candidates {
        let norm = axis.length();
        if norm < 1e-10 {
            continue;
        }
        let axis = axis / norm;
        let interval = |p: &[DVec3]| {
            p.iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                    let d = p.dot(axis);
                    (lo.min(d), hi.max(d))
                })
        };
        let (a_min, a_max) = interval(&a.points);
        let (b_min, b_max) = interval(&b.points);
        // Correct exit translation under containment; intersection length is wrong.
        answer = answer.max((b_min - a_max).max(a_min - b_max));
        axes += 1;
    }
    ensure!(
        axes > 0 && answer.is_finite(),
        "Degenerate or nonfinite convex SAT geometry"
    );
    Ok(answer)
}

pub fn signed_separation(
    a_pose: &Pose3,
    a: &dyn Shape,
    b_pose: &Pose3,
    b: &dyn Shape,
) -> Result<f64> {
    separation(&polytope(a, a_pose)?, &polytope(b, b_pose)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glamx::Quat;
    use rapier3d::prelude::SharedShape;
    #[test]
    fn nested_intervals_use_exit_translation_not_intersection_length() {
        let a = SharedShape::cuboid(1., 1., 1.);
        let b = SharedShape::cuboid(10., 10., 10.);
        assert!(
            (signed_separation(&Pose3::IDENTITY, a.as_ref(), &Pose3::IDENTITY, b.as_ref())
                .unwrap()
                + 11.)
                .abs()
                < 1e-10
        );
    }
    #[test]
    fn thin_plate_crossing_and_touching_and_separation_are_distinct() {
        let plate = SharedShape::cuboid(0.001, 0.1, 0.1);
        let cube = SharedShape::cuboid(0.025, 0.025, 0.025);
        assert!(
            (signed_separation(
                &Pose3::IDENTITY,
                plate.as_ref(),
                &Pose3::IDENTITY,
                cube.as_ref()
            )
            .unwrap()
                + 0.026)
                .abs()
                < 1e-8
        );
        for (x, expected) in [(0.026, 0.), (0.03, 0.004), (0.025, -0.001)] {
            let pose = Pose3::from_translation(Vec3::new(x, 0., 0.));
            assert!(
                (signed_separation(&pose, plate.as_ref(), &Pose3::IDENTITY, cube.as_ref())
                    .unwrap()
                    - expected)
                    .abs()
                    < 1e-8
            );
        }
    }
    #[test]
    fn hull_and_box_queries_agree_for_rotated_edge_axes_and_are_symmetric() {
        let points: Vec<_> = [-0.08, 0.08]
            .into_iter()
            .flat_map(|x| {
                [-0.003, 0.003]
                    .into_iter()
                    .flat_map(move |y| [-0.004, 0.004].into_iter().map(move |z| Vec3::new(x, y, z)))
            })
            .collect();
        let hull = SharedShape::convex_hull(&points).unwrap();
        let cuboid = SharedShape::cuboid(0.08, 0.003, 0.004);
        let a = Pose3::from_parts(
            Vec3::ZERO,
            Quat::from_euler(glamx::EulerRot::XYZ, 0.3, 0.7, 0.2),
        );
        let b = Pose3::from_parts(
            Vec3::new(0.01, 0.02, 0.01),
            Quat::from_euler(glamx::EulerRot::XYZ, 0.8, 0.2, 1.1),
        );
        let p = signed_separation(&a, hull.as_ref(), &b, cuboid.as_ref()).unwrap();
        let q = signed_separation(&b, cuboid.as_ref(), &a, hull.as_ref()).unwrap();
        assert!((p - q).abs() < 1e-10);
        assert!(
            (p - signed_separation(&a, cuboid.as_ref(), &b, cuboid.as_ref()).unwrap()).abs() < 1e-7
        );
    }
}
