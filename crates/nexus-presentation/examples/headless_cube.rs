use nexus_presentation::PresentationRenderer;

fn main() {
    let mut renderer = PresentationRenderer::headless_cube(320, 240);
    let _warmup = renderer.render_bytes();
    let rgb = renderer.render_bytes();
    assert_eq!(rgb.len(), 320 * 240 * 3);
    let colors: std::collections::HashSet<_> =
        rgb.chunks_exact(3).map(|v| [v[0], v[1], v[2]]).collect();
    println!(
        "headless_cube_ok rgb_bytes={} unique_colors={}",
        rgb.len(),
        colors.len()
    );
    if let Some(path) = std::env::args().nth(1) {
        std::fs::write(path, &rgb).unwrap();
    }
    assert!(colors.len() > 8, "Cube rendering should have shaded pixels");
}
