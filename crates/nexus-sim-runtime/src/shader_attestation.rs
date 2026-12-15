//! Device-independent validation of the RBD programs actually linked into this executable.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeSet, ffi::OsStr, fs, path::Path};
use wgpu::naga::{front::spv, valid::{Capabilities, ValidationFlags, Validator}};

pub fn verify(directory: &Path, lock: &Path) -> Result<()> {
    ensure!(fs::read(lock)? == include_bytes!("../Cargo.lock").as_slice(),
        "Linked Cargo.lock differs from the declared build lock");
    let embedded = &nexus3d::rbd::SPIRV_DIR;
    let disk = fs::read_dir(directory)?
        .map(|f| f.map(|entry| entry.file_name()))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    let mut names = BTreeSet::new();
    let mut count = 0;
    for file in embedded.files() {
        let path = file.path();
        ensure!(path.components().count() == 1, "Unexpected RBD module path");
        names.insert(path.as_os_str().to_owned());
        ensure!(fs::read(directory.join(path))? == file.contents(),
            "Embedded RBD file differs: {}", path.display());
        if path.extension() == Some(OsStr::new("spv")) {
            let module = spv::parse_u8_slice(file.contents(), &Default::default())
                .with_context(|| format!("SPIR-V parse failed for {}", path.display()))?;
            Validator::new(ValidationFlags::all(), Capabilities::all())
                .validate(&module)
                .with_context(|| format!("Naga validation failed for {}", path.display()))?;
            count += 1;
        } else {
            ensure!(path == Path::new("manifest.json"), "Unexpected embedded file {}", path.display());
        }
    }
    ensure!(disk == names && names.len() == 149 && count == 148,
        "Expected one RBD manifest and 148 matching embedded SPIR-V modules");
    println!("{}", serde_json::json!({
        "accepted": count, "embedded_byte_equal": true, "cargo_lock_byte_equal": true,
        "physics_build": crate::contact_profile::compiled_build()
    }));
    Ok(())
}
