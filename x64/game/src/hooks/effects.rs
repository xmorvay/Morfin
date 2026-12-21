use super::{CallSite, Check, Checks};

#[derive(Debug, Clone, Copy)]
pub struct Vignette {
    pub build_call: CallSite,
    pub values: usize,
    pub intensity: usize,
    pub gradient_colours: [usize; 2],
    pub gradient_factors: [usize; 2],
    pub requested: [usize; 2],
}

impl Checks for Vignette {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        self.build_call.push(group, "build_call", out);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DepthOfField {
    pub mode_store: usize,
    pub mode_store_code: &'static [u8; 6],
}

impl Checks for DepthOfField {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        out.push(Check {
            group,
            entry: "mode_store".to_owned(),
            rva: self.mode_store,
            expect: self.mode_store_code,
        });
    }
}

/// In the title's set-up of a pass's shared resources (0x204CB0): the test of the pass type that
/// sends types 0xB and 0x2B to bind the title's black texture and far depth over the scene copy
/// and depth glass refracts, which the same function bound at 0x204FE0.
#[derive(Debug, Clone, Copy)]
pub struct GlassScene {
    pub default_test: usize,
    pub default_test_code: &'static [u8; 8],
}

impl Checks for GlassScene {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        out.push(Check {
            group,
            entry: "default_test".to_owned(),
            rva: self.default_test,
            expect: self.default_test_code,
        });
    }
}
