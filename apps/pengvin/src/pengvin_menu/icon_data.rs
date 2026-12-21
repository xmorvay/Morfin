// Single-colour pause icon. The large mark is independent of this silhouette.
// Reverse the belly and eye contours, retracing the bridge at zero width.
pub const VIEWBOX_W: f32 = 64.;
pub const VIEWBOX_H: f32 = 64.;
pub const STROKE_MITER_LIMIT: f32 = 3.;
pub const SOLID_POLY: &[(f32, f32)] = &[
    // Left-facing beak, domed head, tapered flipper and feet.
    (6., 15.), (17., 10.), (20., 5.), (25., 2.), (31., 1.),
    (37., 2.), (42., 5.), (45., 10.), (46., 18.), (48., 25.),
    (55., 35.), (58., 43.), (57., 46.), (53., 45.), (47., 39.),
    (47., 47.), (44., 55.), (50., 59.), (50., 62.), (34., 62.),
    (31., 58.), (27., 62.), (10., 62.), (11., 59.), (18., 55.),
    (14., 49.), (12., 41.), (13., 33.), (17., 24.), (19., 19.),
    (6., 15.),
    // Broad white bib, open enough to survive reduction to 26 px.
    (23., 20.), (21., 27.), (17., 36.), (17., 43.), (20., 49.),
    (24., 52.), (30., 53.), (34., 49.), (35., 42.), (33., 33.),
    (29., 25.), (23., 20.), (6., 15.),
    // Eye.
    (23., 12.), (24., 15.), (27., 16.), (30., 15.), (31., 12.),
    (30., 9.), (27., 8.), (24., 9.), (23., 12.), (6., 15.),
];
pub const OUTLINE_POLY: &[(f32, f32)] = SOLID_POLY.split_at(31).0;
