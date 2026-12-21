
use crate::gfx::{Contour, Point};

use super::art::{BLACK, Face, TextFonts, WHITE, polygon, set_text};

/// The title's pictures that have a Sony counterpart, by number (its table +0x619d170: the face
/// buttons Y B A X are 0x3004..0x3007, then L1 L2 L3 R1 R2 R3, Start and Back).
pub(crate) const PICTURES: [u32; 12] = [30, 31, 32, 33, 34, 35, 16, 36, 37, 25, 39, 38];

type Layers = Vec<([u8; 4], Vec<Contour>)>;

const MID: f64 = 640.0;

fn point(x: f64, y: f64) -> Point {
    Point {
        x: x.round() as i32,
        y: y.round() as i32,
    }
}

fn contour(points: &[Point]) -> Option<Contour> {
    polygon(points)
}

fn circle(cx: f64, cy: f64, r: f64) -> Option<Contour> {
    let points: Vec<Point> = (0..64)
        .map(|i| {
            let a = f64::from(i) * std::f64::consts::TAU / 64.0;
            point(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    contour(&points)
}

fn rounded(x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> Option<Contour> {
    let corners = [
        (x1 - r, y0 + r, -90.0),
        (x1 - r, y1 - r, 0.0),
        (x0 + r, y1 - r, 90.0),
        (x0 + r, y0 + r, 180.0),
    ];
    let mut points = Vec::new();
    for (cx, cy, from) in corners {
        for step in 0..=8 {
            let a = (from + f64::from(step) * 90.0 / 8.0_f64).to_radians();
            points.push(point(cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    contour(&points)
}

/// The convex polygon `corners` (clockwise on screen) with each corner rounded to radius `r`, then grown by
/// `grow` all round: the polygon shrunk by `r`, grown back by an arc of `r + grow` at each of its corners.
fn rounded_polygon(corners: &[(f64, f64)], r: f64, grow: f64) -> Option<Contour> {
    let n = corners.len();
    let edges: Vec<((f64, f64), (f64, f64), (f64, f64))> = (0..n)
        .map(|i| {
            let ((x0, y0), (x1, y1)) = (corners[i], corners[(i + 1) % n]);
            let (dx, dy) = (x1 - x0, y1 - y0);
            let length = dx.hypot(dy);
            let inward = (-dy / length, dx / length);
            ((x0 + inward.0 * r, y0 + inward.1 * r), (dx, dy), inward)
        })
        .collect();
    let mut points = Vec::new();
    for i in 0..n {
        let ((p, d, before), (q, e, after)) = (edges[(i + n - 1) % n], edges[i]);
        let t = ((q.0 - p.0) * e.1 - (q.1 - p.1) * e.0) / (d.0 * e.1 - d.1 * e.0);
        let (cx, cy) = (p.0 + d.0 * t, p.1 + d.1 * t);
        let from = (-before.1).atan2(-before.0);
        let mut to = (-after.1).atan2(-after.0);
        while to < from {
            to += std::f64::consts::TAU;
        }
        for step in 0..=8 {
            let a = from + (to - from) * f64::from(step) / 8.0;
            points.push(point(cx + (r + grow) * a.cos(), cy + (r + grow) * a.sin()));
        }
    }
    contour(&points)
}

fn plus(half: f64, width: f64, degrees: f64) -> Option<Contour> {
    let (s, c) = degrees.to_radians().sin_cos();
    let w = width / 2.0;
    let at = |x: f64, y: f64| point(MID + x * c - y * s, MID + x * s + y * c);
    contour(&[
        at(-w, -half),
        at(w, -half),
        at(w, -w),
        at(half, -w),
        at(half, w),
        at(w, w),
        at(w, half),
        at(-w, half),
        at(-w, w),
        at(-half, w),
        at(-half, -w),
        at(-w, -w),
    ])
}

fn triangle(cy: f64, r: f64) -> Option<Contour> {
    let points: Vec<Point> = [-90.0_f64, 30.0, 150.0]
        .iter()
        .map(|a| {
            let a = a.to_radians();
            point(MID + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    contour(&points)
}

fn label(
    text: &str,
    cap: f64,
    centre: (i16, i16),
    fonts: &dyn TextFonts,
) -> Option<([u8; 4], Vec<Contour>)> {
    let contours = set_text(text, Face::Bold, cap, centre, 1.0, fonts)?;
    Some((BLACK, super::art::orient(contours)))
}

fn face(symbol: Vec<Contour>) -> Option<Layers> {
    Some(vec![
        (WHITE, vec![circle(MID, MID, 600.0)?]),
        (BLACK, super::art::orient(symbol)),
    ])
}

pub(crate) fn art(number: u32, fonts: &dyn TextFonts) -> Option<Layers> {
    const STROKE: f64 = 105.0;
    let shoulder = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![rounded(60.0, 300.0, 1220.0, 980.0, 230.0)?]),
            label(text, 430.0, (640, 640), fonts)?,
        ])
    };
    let trigger = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![rounded(170.0, 80.0, 1110.0, 1200.0, 330.0)?]),
            label(text, 430.0, (640, 660), fonts)?,
        ])
    };
    let stick = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![circle(MID, MID, 600.0)?]),
            (
                BLACK,
                super::art::orient(vec![circle(MID, MID, 530.0)?, circle(MID, MID, 470.0)?]),
            ),
            label(text, 380.0, (640, 640), fonts)?,
        ])
    };
    match number {
        30 => face(vec![plus(300.0, STROKE, 45.0)?]),
        31 => face(vec![circle(MID, MID, 290.0)?, circle(MID, MID, 290.0 - STROKE)?]),
        32 => {
            let (o, i) = (265.0, 265.0 - STROKE);
            face(vec![
                rounded(MID - o, MID - o, MID + o, MID + o, 20.0)?,
                rounded(MID - i, MID - i, MID + i, MID + i, 8.0)?,
            ])
        }
        33 => face(vec![
            triangle(700.0, 370.0)?,
            triangle(700.0, 370.0 - 2.0 * STROKE)?,
        ]),
        34 => shoulder("L1"),
        36 => shoulder("R1"),
        35 => trigger("L2"),
        37 => trigger("R2"),
        16 => stick("L3"),
        25 => stick("R3"),
        // The PS5's Options glyph: the button standing up, a tilted capsule under a cap of three bars, each
        // part white inside a black outline. Overlapping parts are layers of their own.
        38 => {
            let capsule = |r: f64| -> Option<Contour> {
                let (s, c) = 15.0_f64.to_radians().sin_cos();
                let (cx, cy, half) = (630.0, 850.0, 200.0);
                let ends = [(std::f64::consts::PI, -half), (0.0, half)];
                let points: Vec<Point> = ends
                    .iter()
                    .flat_map(|&(from, y)| {
                        (0..=16).map(move |i| {
                            let a = from + f64::from(i) * std::f64::consts::PI / 16.0;
                            (r * a.cos(), y + r * a.sin())
                        })
                    })
                    .map(|(x, y)| point(cx + x * c - y * s, cy + x * s + y * c))
                    .collect();
                contour(&points)
            };
            let mut bars = Vec::new();
            for (top, bottom) in [(75.0, 165.0), (205.0, 295.0), (335.0, 420.0)] {
                bars.push(rounded(480.0, top, 800.0, bottom, 10.0)?);
            }
            Some(vec![
                (BLACK, vec![rounded(440.0, 30.0, 840.0, 450.0, 40.0)?]),
                (BLACK, vec![capsule(238.0)?]),
                (WHITE, bars),
                (WHITE, vec![capsule(190.0)?]),
            ])
        }
        // The PS5's touchpad glyph: the pad seen from the front, wider at its top edge, white inside a black
        // outline.
        39 => {
            let pad = [(100.0, 360.0), (1180.0, 360.0), (1050.0, 920.0), (230.0, 920.0)];
            Some(vec![
                (BLACK, vec![rounded_polygon(&pad, 110.0, 48.0)?]),
                (WHITE, vec![rounded_polygon(&pad, 110.0, 0.0)?]),
            ])
        }
        _ => None,
    }
}

/// The Nintendo Switch picture of the title's pad picture `number`: the letter of the button at that place (the
/// Switch's A is on the right, B at the bottom, X at the top, Y on the left), L / R, ZL / ZR, the sticks, minus
/// (View's place) and plus (Menu's).
pub(crate) fn nintendo_art(number: u32, fonts: &dyn TextFonts) -> Option<Layers> {
    let letter = |text: &str| -> Option<Layers> {
        Some(vec![(WHITE, vec![circle(MID, MID, 600.0)?]), label(text, 620.0, (640, 640), fonts)?])
    };
    let shoulder = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![rounded(60.0, 300.0, 1220.0, 980.0, 230.0)?]),
            label(text, 430.0, (640, 640), fonts)?,
        ])
    };
    let stick = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![circle(MID, MID, 600.0)?]),
            (
                BLACK,
                super::art::orient(vec![circle(MID, MID, 530.0)?, circle(MID, MID, 470.0)?]),
            ),
            label(text, 380.0, (640, 640), fonts)?,
        ])
    };
    let round_sign = |sign: Vec<Contour>| -> Option<Layers> {
        Some(vec![(WHITE, vec![circle(MID, MID, 600.0)?]), (BLACK, super::art::orient(sign))])
    };
    match number {
        30 => letter("B"),
        31 => letter("A"),
        32 => letter("Y"),
        33 => letter("X"),
        34 => shoulder("L"),
        36 => shoulder("R"),
        35 => shoulder("ZL"),
        37 => shoulder("ZR"),
        16 => stick("L"),
        25 => stick("R"),
        39 => round_sign(vec![rounded(330.0, 585.0, 950.0, 695.0, 55.0)?]),
        38 => round_sign(vec![plus(310.0, 110.0, 0.0)?]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoFonts;

    impl TextFonts for NoFonts {
        fn outline(&self, _: Face, _: char) -> Option<crate::prompts::art::Outline> {
            None
        }
    }

    /// Menu (38) is the Options button, an outlined cap of three bars over an outlined capsule; View (39) is
    /// the touchpad, one outlined shape.
    #[test]
    fn menu_is_options_and_view_is_the_touchpad() {
        let shapes = |number| {
            art(number, &NoFonts).map(|layers| layers.iter().map(|(_, c)| c.len()).collect::<Vec<_>>())
        };
        assert_eq!(shapes(38), Some(vec![1, 1, 3, 1]));
        assert_eq!(shapes(39), Some(vec![1, 1]));
    }
}
