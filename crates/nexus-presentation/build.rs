fn main() {
    // `cargo build` is the canonical builder, including on macOS. PyO3's
    // extension-module feature alone cannot propagate these cdylib link args.
    pyo3_build_config::add_extension_module_link_args();
}
