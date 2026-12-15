//! CPU compiler/validator coverage; these tests never create a GPU device.
fn validate(source: &str) {
    let module = naga::front::wgsl::parse_str(source).expect("WGSL parse");
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    ).validate(&module).expect("WGSL validation");
}

const COMMON: &str = include_str!("../../../vendor/kiss3d/src/builtin/common.wgsl");
fn compile(root: &str, modules: &[(&str, &str)], features: &[(&str, bool)]) -> String {
    let mut resolver = wesl::VirtualResolver::new();
    resolver.add_module("package::common".parse().unwrap(), COMMON.into());
    for (name, source) in modules {
        resolver.add_module(name.parse().unwrap(), (*source).into());
    }
    let mut compiler = wesl::Wesl::new("").set_custom_resolver(resolver);
    compiler.set_options(wesl::CompileOptions { validate: false, ..Default::default() });
    for (name, enabled) in features { compiler.set_feature(name, *enabled); }
    compiler.compile(&root.parse().unwrap()).expect("WESL compilation").to_string()
}

#[test]
fn analytic_grid_is_valid_wgsl() { validate(include_str!("../src/grid.wgsl")); }

#[test]
fn both_ssao_recipes_and_blur_validate_without_gpu() {
    for source in [
        include_str!("../../../vendor/kiss3d/src/builtin/ssao.wgsl"),
        include_str!("../../../vendor/kiss3d/src/builtin/ssao_geometry.wgsl"),
    ] { validate(&compile("package::ssao", &[("package::ssao", source)], &[])); }
    validate(include_str!("../../../vendor/kiss3d/src/builtin/ssao_blur.wgsl"));
}

#[test]
fn sensor_and_presentation_shadow_variants_validate_without_gpu() {
    let names = ["deform", "clustered", "shadows", "ibl", "probes", "fog", "ssao",
        "normal_map", "mr_map", "ao_map", "emissive_map", "parallax", "clearcoat",
        "anisotropy", "transmission", "reflector"];
    for presentation in [false, true] {
        let mut features: Vec<_> = names.iter().map(|name| (*name, *name == "shadows")).collect();
        features.push(("presentation_soft_shadows", presentation));
        let compiled = compile("package::default", &[
            ("package::default", include_str!("../../../vendor/kiss3d/src/builtin/default.wgsl")),
            ("package::pbr_env", include_str!("../../../vendor/kiss3d/src/builtin/pbr_env.wgsl")),
        ], &features);
        validate(&compiled);
    }
}
