//! shared PengVIn projected-size thresholds, relative to the title's own
//! threshold. keep small-object culling independent of texture residency.
pub fn small_object_scale(profile: &str) -> f32 {
    match profile {
        "fewer" => 2.,
        "fewest" => 4.,
        _ => 1.,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size_only_changes_on_explicit_profiles() {
        for (name, multiplier) in [
            ("default", 1.),
            ("unknown", 1.),
            ("fewer", 2.),
            ("fewest", 4.),
        ] {
            assert_eq!(small_object_scale(name), multiplier);
        }
    }
}
