use crate::scene::Objects;
use anyhow::{Context, Result, ensure};
use nexus3d::prelude::NexusState;
use rapier3d::prelude::{Group, InteractionGroups, InteractionTestMode, MeshConverter};
use rapier3d_urdf::{UrdfLoaderOptions, UrdfMultibodyOptions, UrdfRobot, urdf_rs};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PhysicsBuild {
    variant: String,
    collision_patch_sha256: String,
}

pub fn compiled_build() -> Option<PhysicsBuild> {
    crate::compiled_physics::BUILD.map(|(variant, digest)| PhysicsBuild {
        variant: variant.into(), collision_patch_sha256: digest.into(),
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContactProfile {
    id: String,
    groups_by_link: BTreeMap<String, Vec<ColliderGroup>>,
    groups_by_object: BTreeMap<String, ColliderGroup>,
    pub support_links: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ColliderGroup {
    collision_name: Option<String>,
    membership: u32,
    filter: u32,
}

impl ColliderGroup {
    fn groups(&self) -> Result<InteractionGroups> {
        ensure!(self.membership.count_ones() == 1 && self.filter != 0, "Expected one collision membership bit and a nonzero filter");
        Ok(InteractionGroups::new(Group::from_bits_retain(self.membership),
            Group::from_bits_retain(self.filter), InteractionTestMode::And))
    }
}

pub fn check_build(requested: Option<&PhysicsBuild>, selective: bool, fixed: bool, explicit_robot: bool) -> Result<()> {
    ensure!(compiled_build().as_ref() == requested, "Requested numerical physics differs from this executable");
    if requested.is_some() {
        ensure!(fixed && explicit_robot, "The contact build requires a declared fixed-base robot");
    }
    ensure!(!selective || requested.is_some(), "Selective self contacts require the explicit contact physics build");
    Ok(())
}

/// Used by the real simulation and the device-free importer.
pub fn load_robot(path: &Path, fixed: bool, profile: Option<&ContactProfile>)
    -> Result<(UrdfRobot, urdf_rs::Robot, UrdfMultibodyOptions)> {
    let options = UrdfLoaderOptions {
        make_roots_fixed: fixed, create_colliders_from_collision_shapes: true,
        create_colliders_from_visual_shapes: false, apply_imported_mass_props: true,
        enable_joint_collisions: false, squeeze_empty_fixed_links: false,
        mesh_converter: Some(MeshConverter::ConvexHull), ..Default::default()
    };
    let (mut robot, urdf) = UrdfRobot::from_file(path, options, None)
        .map_err(|error| anyhow::anyhow!("URDF load failed: {error}"))?;
    ensure!(urdf.joints.iter().all(|j| j.mimic.is_none()),
        "URDF mimic linkage is not qualified for native contact dynamics");
    let options = match profile {
        None => UrdfMultibodyOptions::DISABLE_SELF_CONTACTS,
        Some(profile) => {
            profile.install_robot(&mut robot, &urdf)?;
            UrdfMultibodyOptions::empty()
        }
    };
    Ok((robot, urdf, options))
}

impl ContactProfile {
    pub fn id(&self) -> &str { &self.id }

    fn install_robot(&self, robot: &mut UrdfRobot, urdf: &urdf_rs::Robot) -> Result<()> {
        ensure!(!self.id.trim().is_empty() && self.id.len() <= 128, "Invalid contact profile name");
        let rules = self.groups_by_link.values().flatten().chain(self.groups_by_object.values());
        let active_bits = rules.clone().fold(0, |all, rule| all | rule.membership);
        ensure!(rules.into_iter().all(|rule| rule.filter & !active_bits == 0),
            "Collision filter references a group with no physical collider in this scene");
        let mut seen = HashSet::new();
        for link in &mut robot.links {
            let spec = &urdf.links[link.urdf_link_index];
            if link.colliders.is_empty() && spec.collision.is_empty() { continue; }
            let rules = self.groups_by_link.get(&spec.name)
                .with_context(|| format!("Missing collision rules for {}", spec.name))?;
            ensure!(seen.insert(spec.name.as_str()) && spec.collision.len() == rules.len()
                && link.colliders.len() == rules.len(), "Imported collider count differs on {}", spec.name);
            let mut names = HashSet::new();
            for ((collider, source), rule) in link.colliders.iter_mut().zip(&spec.collision).zip(rules) {
                ensure!(source.name == rule.collision_name, "Collider name/order differs on {}", spec.name);
                if rules.len() > 1 {
                    let name = source.name.as_deref().filter(|name| !name.is_empty())
                        .with_context(|| format!("Ambiguous unnamed collider on {}", spec.name))?;
                    ensure!(names.insert(name), "Duplicate collider {name} on {}", spec.name);
                }
                collider.collider.set_collision_groups(rule.groups()?);
            }
        }
        ensure!(seen.len() == self.groups_by_link.len(), "Unexpected robot link in collision rules");
        ensure!(self.support_links.iter().all(|(role, link)| !role.trim().is_empty() && seen.contains(link.as_str())),
            "Invalid support role or unknown support link");
        Ok(())
    }

    pub fn install_scene(&self, state: &mut NexusState, objects: &Objects) -> Result<()> {
        let world = state.rbd_world_mut(0);
        let mut seen = 0;
        for (name, object) in objects {
            let Some(handle) = object.handle else { continue };
            let rule = self.groups_by_object.get(name)
                .with_context(|| format!("Missing collision rule for environment body {name}"))?;
            ensure!(rule.collision_name.is_none(), "Environment rule must address the complete body {name}");
            let groups = rule.groups()?;
            for collider in world.bodies[handle].colliders() {
                world.colliders[*collider].set_collision_groups(groups);
            }
            seen += 1;
        }
        ensure!(seen == self.groups_by_object.len(), "Unexpected environment body in collision rules");
        Ok(())
    }
}
