//! Collision objects from the same engine-neutral document used by rendering.
use anyhow::{Context, Result, bail, ensure};
use glamx::{EulerRot, Pose3, Quat, Vec3};
use nexus3d::prelude::{NexusState, RbdCoupling};
use rapier3d::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct Environment {
    pub objects: Vec<Object>,
}

#[derive(Deserialize)]
pub struct Object {
    pub id: String,
    pub motion: String,
    #[serde(default)]
    pub semantic: String,
    #[serde(default)]
    pub position: [f32; 3],
    #[serde(default)]
    pub rpy: [f32; 3],
    pub mass_kg: Option<f32>,
    #[serde(default)]
    pub colliders: Vec<Shape>,
}

#[derive(Deserialize)]
pub struct Shape {
    pub kind: String,
    pub size: Option<[f32; 3]>,
    pub radius: Option<f32>,
    pub length: Option<f32>,
    pub vertices: Option<Vec<[f32; 3]>>,
    pub triangles: Option<Vec<[u32; 3]>>,
    #[serde(default)]
    pub position: [f32; 3],
    #[serde(default)]
    pub rpy: [f32; 3],
    #[serde(default = "friction")]
    pub friction: f32,
    #[serde(default)]
    pub restitution: f32,
}
fn friction() -> f32 {
    0.8
}

pub fn pose(position: [f32; 3], rpy: [f32; 3]) -> Result<Pose3> {
    ensure!(
        position.iter().chain(&rpy).all(|v| v.is_finite()),
        "Nonfinite object pose"
    );
    Ok(Pose3::from_parts(
        Vec3::from(position),
        Quat::from_euler(EulerRot::ZYX, rpy[2], rpy[1], rpy[0]),
    ))
}

pub fn matrix(p: &Pose3) -> [[f32; 4]; 4] {
    let rotation = glamx::Mat3::from_quat(p.rotation);
    let cols = rotation.to_cols_array_2d();
    [
        [cols[0][0], cols[1][0], cols[2][0], p.translation.x],
        [cols[0][1], cols[1][1], cols[2][1], p.translation.y],
        [cols[0][2], cols[1][2], cols[2][2], p.translation.z],
        [0., 0., 0., 1.],
    ]
}

pub struct ObjectBody {
    pub initial: Pose3,
    pub handle: Option<RigidBodyHandle>,
    pub dynamic: bool,
}
pub type Objects = BTreeMap<String, ObjectBody>;

pub fn reset_poses(
    objects: &Objects,
    overrides: Option<BTreeMap<String, [[f32; 4]; 4]>>,
) -> Result<BTreeMap<String, Pose3>> {
    let mut result = BTreeMap::new();
    for (name, matrix) in overrides.unwrap_or_default() {
        let object = objects.get(&name).context("Unknown reset object")?;
        ensure!(
            object.dynamic,
            "Only dynamic objects may change pose during episode reset"
        );
        ensure!(
            matrix.iter().flatten().all(|v| v.is_finite()) && matrix[3] == [0., 0., 0., 1.],
            "Invalid reset object pose"
        );
        let rotation = glamx::Mat3::from_cols(
            Vec3::new(matrix[0][0], matrix[1][0], matrix[2][0]),
            Vec3::new(matrix[0][1], matrix[1][1], matrix[2][1]),
            Vec3::new(matrix[0][2], matrix[1][2], matrix[2][2]),
        );
        ensure!(
            (rotation.transpose() * rotation - glamx::Mat3::IDENTITY)
                .to_cols_array()
                .iter()
                .all(|v| v.abs() < 1e-4)
                && (rotation.determinant() - 1.).abs() < 1e-4,
            "Reset object rotation must be orthonormal"
        );
        result.insert(
            name,
            Pose3::from_parts(
                Vec3::new(matrix[0][3], matrix[1][3], matrix[2][3]),
                Quat::from_mat3(&rotation).normalize(),
            ),
        );
    }
    Ok(result)
}

impl Shape {
    fn size(&self) -> Result<[f32; 3]> {
        let s = self.size.context("Box size is required")?;
        ensure!(
            s.iter().all(|v| v.is_finite() && *v > 0.),
            "Box size must be positive"
        );
        Ok(s)
    }
    fn radius(&self) -> Result<f32> {
        let r = self.radius.context("Radius is required")?;
        ensure!(r.is_finite() && r > 0., "Radius must be positive");
        Ok(r)
    }
    fn length(&self) -> Result<f32> {
        let l = self.length.context("Cylinder length is required")?;
        ensure!(l.is_finite() && l > 0., "Length must be positive");
        Ok(l)
    }
    fn volume(&self) -> Result<f32> {
        let v = match self.kind.as_str() {
            "box" => self.size()?.iter().product(),
            "sphere" => 4. / 3. * std::f32::consts::PI * self.radius()?.powi(3),
            "cylinder" => std::f32::consts::PI * self.radius()?.powi(2) * self.length()?,
            _ => bail!("Dynamic objects require primitive collision shapes"),
        };
        ensure!(v.is_finite() && v > 0., "Invalid collider volume");
        Ok(v)
    }
    fn builder(&self) -> Result<ColliderBuilder> {
        let mut local = pose(self.position, self.rpy)?;
        let builder = match self.kind.as_str() {
            "box" => {
                let s = self.size()?;
                ColliderBuilder::cuboid(s[0] / 2., s[1] / 2., s[2] / 2.)
            }
            "sphere" => ColliderBuilder::ball(self.radius()?),
            "cylinder" => {
                local.rotation *= Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
                ColliderBuilder::cylinder(self.length()? / 2., self.radius()?)
            }
            "mesh" => {
                let verts = self.vertices.as_ref().context("Mesh vertices missing")?;
                let tris = self.triangles.as_ref().context("Mesh triangles missing")?;
                ensure!(
                    !verts.is_empty()
                        && !tris.is_empty()
                        && verts.len() <= 1_000_000
                        && tris.len() <= 1_000_000,
                    "Invalid mesh size"
                );
                ensure!(
                    verts.iter().flatten().all(|v| v.is_finite())
                        && tris.iter().flatten().all(|i| (*i as usize) < verts.len()),
                    "Invalid mesh geometry"
                );
                ColliderBuilder::trimesh(
                    verts.iter().copied().map(Vec3::from).collect(),
                    tris.clone(),
                )?
            }
            _ => bail!("Unsupported environment collider: {}", self.kind),
        };
        ensure!(
            self.friction.is_finite()
                && self.friction >= 0.
                && self.restitution.is_finite()
                && (0. ..=1.).contains(&self.restitution),
            "Invalid collider material"
        );
        Ok(builder
            .position(local)
            .friction(self.friction)
            .restitution(self.restitution))
    }
}

pub fn insert(state: &mut NexusState, environment: Option<Environment>) -> Result<Objects> {
    insert_environment(state, environment, true)
}

pub fn insert_declared(state: &mut NexusState, environment: Option<Environment>) -> Result<Objects> {
    insert_environment(state, environment, false)
}

fn insert_environment(state: &mut NexusState, environment: Option<Environment>, fallback_floor: bool) -> Result<Objects> {
    let mut objects = Objects::new();
    let mut has_floor = false;
    for item in environment.map_or_else(Vec::new, |v| v.objects) {
        ensure!(
            !item.id.is_empty() && !objects.contains_key(&item.id),
            "Duplicate or empty scene object id"
        );
        ensure!(
            matches!(item.motion.as_str(), "fixed" | "dynamic"),
            "Unsupported object motion"
        );
        let initial = pose(item.position, item.rpy)?;
        let moving = item.motion == "dynamic";
        has_floor |= item.semantic == "floor" && !item.colliders.is_empty();
        let handle = if item.colliders.is_empty() {
            None
        } else {
            let mass = if moving {
                let m = item.mass_kg.context("Dynamic object mass missing")?;
                ensure!(m.is_finite() && m > 0., "Invalid object mass");
                m
            } else {
                0.
            };
            let total: f32 = if moving {
                item.colliders
                    .iter()
                    .map(Shape::volume)
                    .collect::<Result<Vec<_>>>()?
                    .iter()
                    .sum()
            } else {
                1.
            };
            let builder = if moving {
                RigidBodyBuilder::dynamic().ccd_enabled(true)
            } else {
                RigidBodyBuilder::fixed()
            };
            let handle = state.insert_body(builder.pose(initial).build(), RbdCoupling::None);
            for shape in item.colliders {
                let mut b = shape.builder()?;
                if moving {
                    b = b.mass(mass * shape.volume()? / total);
                }
                state.insert_collider_in(0, b.build(), Some(handle));
            }
            Some(handle)
        };
        objects.insert(
            item.id,
            ObjectBody {
                initial,
                handle,
                dynamic: moving,
            },
        );
    }
    if fallback_floor && !has_floor {
        state.insert_rigid_body(
            RigidBodyBuilder::fixed()
                .translation(Vec3::new(0., 0., -0.05))
                .build(),
            ColliderBuilder::cuboid(20., 20., 0.05)
                .friction(0.9)
                .build(),
            RbdCoupling::None,
        );
    }
    Ok(objects)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_overrides_validate_dynamic_identity_and_rigid_pose_before_mutation() {
        let mut objects = Objects::new();
        objects.insert(
            "block".into(),
            ObjectBody {
                initial: Pose3::IDENTITY,
                handle: None,
                dynamic: true,
            },
        );
        objects.insert(
            "table".into(),
            ObjectBody {
                initial: Pose3::IDENTITY,
                handle: None,
                dynamic: false,
            },
        );
        let valid = matrix(&pose([0.3, 0.2, 0.74], [0., 0., 0.1]).unwrap());
        let result =
            reset_poses(&objects, Some(BTreeMap::from([("block".into(), valid)]))).unwrap();
        assert!((result["block"].translation.z - 0.74).abs() < 1e-6);
        assert!(reset_poses(&objects, None).unwrap().is_empty());
        for name in ["missing", "table"] {
            assert!(reset_poses(&objects, Some(BTreeMap::from([(name.into(), valid)]))).is_err());
        }
        let mut bad = valid;
        bad[0][0] = 2.;
        assert!(reset_poses(&objects, Some(BTreeMap::from([("block".into(), bad)]))).is_err());
        let mut bad = valid;
        bad[2][3] = f32::NAN;
        assert!(reset_poses(&objects, Some(BTreeMap::from([("block".into(), bad)]))).is_err());
    }
    #[test]
    fn transform_is_world_from_object_row_major() {
        let p = pose([1., 2., 3.], [0., 0., std::f32::consts::FRAC_PI_2]).unwrap();
        let m = matrix(&p);
        assert!((m[1][0] - 1.).abs() < 1e-6);
        assert!((m[0][1] + 1.).abs() < 1e-6);
        assert_eq!(m[2][3], 3.);
    }
    #[test]
    fn bad_geometry_is_rejected() {
        let shape: Shape =
            serde_json::from_value(serde_json::json!({"kind":"box","size":[1.,-1.,1.]})).unwrap();
        assert!(shape.builder().is_err());
    }
}
