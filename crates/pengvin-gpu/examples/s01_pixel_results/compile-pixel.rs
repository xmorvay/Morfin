#[allow(dead_code, unused_macros)]
mod production_build {
    include!("../../build.rs");
    pub fn build_pixel(source: &str) {
        for (name, defines) in [
            ("vehicle_pixel_gfx11", vec!["-DPENGVIN_GFX11"]),
            ("vehicle_pixel_gfx11.quad", vec!["-DPENGVIN_GFX11", "-DPENGVIN_QUAD_MASK"]),
        ] {
            let bytes = compile(name, source, &[], &defines);
            let modes = float_modes("Pixel", Some(true));
            write(name, &bytes, &modes, false);
            write(&format!("{name}.validation"), &bytes, &modes, true);
        }
    }
}
fn main() { production_build::build_pixel(&std::env::args().nth(1).unwrap()); }
