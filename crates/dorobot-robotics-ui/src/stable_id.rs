//! Global auto-generated immutable stable IDs across all 6 core resources:
//! `robot`, `scene`, `task`, `dataset`, `model`, `skill`.
//!
//! Format: `<prefix>-<slug>-<4hex>` where `<slug>` is lowercase ASCII `[a-z0-9-]`
//! (max 32 chars, fallback `"item"`) and `<4hex>` is 16 random bits from `Uuid::new_v4()`.

use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceIdPrefix {
    Robot,
    Scene,
    Task,
    Dataset,
    Model,
    Skill,
}

impl ResourceIdPrefix {
    pub const ALL: [Self; 6] = [
        Self::Robot,
        Self::Scene,
        Self::Task,
        Self::Dataset,
        Self::Model,
        Self::Skill,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Robot => "robot",
            Self::Scene => "scene",
            Self::Task => "task",
            Self::Dataset => "dataset",
            Self::Model => "model",
            Self::Skill => "skill",
        }
    }
}

/// Convert an arbitrary display name into a bounded ASCII lowercase slug (`[a-z0-9-]`).
pub fn slugify_ascii(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in name.chars() {
        if out.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

/// Mint a new immutable stable ID `<prefix>-<slug>-<4hex>`.
pub fn generate_stable_id(prefix: ResourceIdPrefix, name: &str) -> String {
    let slug = slugify_ascii(name);
    let bytes = Uuid::new_v4().into_bytes();
    let suffix = format!("{:02x}{:02x}", bytes[0], bytes[1]);
    format!("{}-{slug}-{suffix}", prefix.as_str())
}

/// Check whether `id` strictly conforms to `<prefix>-<slug>-<4hex>`.
pub fn is_valid_stable_id(id: &str) -> bool {
    let Some(rest_after_prefix) = ResourceIdPrefix::ALL
        .iter()
        .find_map(|p| id.strip_prefix(p.as_str()).and_then(|s| s.strip_prefix('-')))
    else {
        return false;
    };
    let Some((slug, hex4)) = rest_after_prefix.rsplit_once('-') else {
        return false;
    };
    if hex4.len() != 4 || !hex4.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return false;
    }
    !slug.is_empty()
        && slug.len() <= 32
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Unified substring matcher across immutable `id`, `id@version`, and display `name`.
pub fn matches_id_query(id: &str, version: u64, name: &str, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    let key = format!("{id}@{version}").to_ascii_lowercase();
    id.to_ascii_lowercase().contains(&q)
        || key.contains(&q)
        || name.to_ascii_lowercase().contains(&q)
}

/// Enforce immutability when revising an existing saved resource.
pub fn enforce_immutable_id(existing_id: &str, candidate_id: &str) -> Result<(), String> {
    if existing_id != candidate_id {
        return Err(format!(
            "Immutable stable ID cannot be modified ({existing_id} -> {candidate_id})"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ids_auto_generate_prefix_slug_4hex_and_stay_immutable() {
        for prefix in ResourceIdPrefix::ALL {
            let id = generate_stable_id(prefix, "G1 Red Block Demo!");
            assert!(id.starts_with(&format!("{}-", prefix.as_str())), "{id}");
            assert!(is_valid_stable_id(&id), "invalid stable id: {id}");
            assert!(matches_id_query(&id, 2, "木块抓放", &format!("{id}@2")));
            assert!(matches_id_query(&id, 2, "木块抓放", &id[..prefix.as_str().len() + 4]));
            assert!(enforce_immutable_id(&id, &id).is_ok());
            assert!(enforce_immutable_id(&id, "other-id-0000").is_err());

            // Non-ASCII names fall back gracefully to `item`.
            let zh_id = generate_stable_id(prefix, "抓取红木块");
            assert!(zh_id.starts_with(&format!("{}-item-", prefix.as_str())));
            assert!(is_valid_stable_id(&zh_id));
        }
        assert!(!is_valid_stable_id("unknown-foo-1234"));
        assert!(!is_valid_stable_id("task-foo-123"));
        assert!(!is_valid_stable_id("task-Foo-abcd"));
        assert!(!is_valid_stable_id("task--abcd"));
    }
}
