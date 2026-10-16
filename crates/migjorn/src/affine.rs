//! The coordinate transform a `TRn` card, a `TRCL` or a `FILL` transform
//! defines, built the way MCNP builds it.
//!
//! Every rule here was checked against MCNP 6.2 and 6.3 by measuring where
//! MCNP actually places transformed surfaces (`docs/03-mcnp-reference.md`,
//! "Transforms").

use std::fmt;

/// A transform from an auxiliary frame (a `TRn` card's, a filled universe's,
/// a `TRCL` cell's) to the main frame:
///
/// `main = rotation · aux + translation`
///
/// Column `k` of `rotation` is auxiliary axis `k` (x', y', z') in main
/// coordinates. `rotation` is orthonormal; its determinant is `-1` for a
/// reflection, which MCNP accepts (and real models use).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    /// Row-major: `rotation[i][k]` is component `i` of auxiliary axis `k`.
    pub rotation: [[f64; 3]; 3],
    /// The auxiliary origin in main coordinates.
    pub translation: [f64; 3],
}

/// The component MCNP gives the second auxiliary axis when a transform names
/// only the first (a literal in the MCNP 6.2 and 6.3 executables).
const ONE_VECTOR_TWIST: f64 = 0.063_792_2;

impl Affine {
    pub const IDENTITY: Affine = Affine {
        rotation: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        translation: [0.0; 3],
    };

    /// The main-frame point of an auxiliary-frame point.
    pub fn apply(&self, aux: [f64; 3]) -> [f64; 3] {
        add(self.rotate(aux), self.translation)
    }

    /// The auxiliary-frame point of a main-frame point.
    pub fn apply_inverse(&self, main: [f64; 3]) -> [f64; 3] {
        self.rotate_inverse(sub(main, self.translation))
    }

    /// An auxiliary-frame direction in main coordinates (rotation only).
    pub fn rotate(&self, v: [f64; 3]) -> [f64; 3] {
        let r = &self.rotation;
        [dot(r[0], v), dot(r[1], v), dot(r[2], v)]
    }

    /// A main-frame direction in auxiliary coordinates.
    pub fn rotate_inverse(&self, v: [f64; 3]) -> [f64; 3] {
        let r = &self.rotation;
        [
            r[0][0] * v[0] + r[1][0] * v[1] + r[2][0] * v[2],
            r[0][1] * v[0] + r[1][1] * v[1] + r[2][1] * v[2],
            r[0][2] * v[0] + r[1][2] * v[1] + r[2][2] * v[2],
        ]
    }

    /// `self`, then `outer`: `outer.apply(self.apply(p))`. This is how
    /// nested placements compose: a universe's `FILL` transform, then the
    /// transform of the cell filling it, and so on outwards.
    pub fn then(&self, outer: &Affine) -> Affine {
        let mut rotation = [[0.0; 3]; 3];
        for (i, row) in rotation.iter_mut().enumerate() {
            for (k, v) in row.iter_mut().enumerate() {
                *v = (0..3)
                    .map(|n| outer.rotation[i][n] * self.rotation[n][k])
                    .sum();
            }
        }
        Affine {
            rotation,
            translation: outer.apply(self.translation),
        }
    }

    /// The transform from the main frame back to the auxiliary one.
    pub fn inverse(&self) -> Affine {
        let r = &self.rotation;
        let rotation = [
            [r[0][0], r[1][0], r[2][0]],
            [r[0][1], r[1][1], r[2][1]],
            [r[0][2], r[1][2], r[2][2]],
        ];
        let t = self.rotate_inverse(self.translation);
        Affine {
            rotation,
            translation: [-t[0], -t[1], -t[2]],
        }
    }

    /// Whether the rotation is a reflection (determinant `-1`).
    pub fn is_reflection(&self) -> bool {
        det(&self.rotation) < 0.0
    }

    /// The transform MCNP builds from the values of a `TRn` card or an inline
    /// transform, as written after the name:
    ///
    /// `o1 o2 o3  xx' yx' zx'  xy' yy' zy'  xz' yz' zz'  m`
    ///
    /// `degrees` is the `*` form: rotation entries are angles, of which MCNP
    /// takes the cosine. MCNP accepts 0–3, 6, 9, 12 or 13 values:
    ///
    /// - displacement entries left off are 0, and no rotation is the identity;
    /// - one vector (x') is completed into a frame the way MCNP does it;
    /// - two vectors give z' = x' × y';
    /// - a full matrix that is not quite orthonormal is renormalized as MCNP
    ///   does: each axis is normalized, then the rows are Gram–Schmidt
    ///   orthonormalized in x, y, z order. This reproduces MCNP to its printed
    ///   precision for any realistic input; MCNP's handling of a matrix far
    ///   from orthonormal (errors of 1e-3 and up) is irregular, and this
    ///   only approximates it;
    /// - `m = 1` (the default) makes `o` the auxiliary origin in main
    ///   coordinates; `m = -1` makes it the main origin in auxiliary ones.
    pub fn from_mcnp(values: &[f64], degrees: bool) -> Result<Affine, String> {
        let values: Vec<Option<f64>> = values.iter().copied().map(Some).collect();
        Affine::from_values(&values, degrees)
    }

    /// [`Affine::from_mcnp`] for an expanded value list, `None` for a value a
    /// `J` leaves at its default. Trailing jumps are values left off.
    pub(crate) fn from_values(values: &[Option<f64>], degrees: bool) -> Result<Affine, String> {
        let n = values
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |i| i + 1);
        let values = &values[..n];
        if !crate::param::transform_length_ok(n, false) {
            return Err(crate::param::transform_length_message(n));
        }
        for v in values.iter().flatten() {
            if !v.is_finite() {
                return Err(format!("transform value {v} is not finite"));
            }
        }
        let mut origin = [0.0; 3];
        for (o, v) in origin.iter_mut().zip(values) {
            *o = v.unwrap_or(0.0);
        }
        let rotation_values = &values[n.min(3)..n.min(12)];
        // Column k of the identity is the default of a jumped entry.
        let entry = |i: usize| -> f64 {
            let (axis, component) = (i / 3, i % 3);
            match rotation_values[i] {
                Some(v) if degrees => cos_degrees(v),
                Some(v) => v,
                None => f64::from(u8::from(axis == component)),
            }
        };
        let column = |k: usize| [entry(3 * k), entry(3 * k + 1), entry(3 * k + 2)];
        let rotation = match rotation_values.len() {
            0 => Affine::IDENTITY.rotation,
            3 => complete_one(column(0))?,
            6 => {
                let (x, y) = (column(0), column(1));
                orthonormalize([x, y, cross(x, y)])?
            }
            _ => orthonormalize([column(0), column(1), column(2)])?,
        };
        let m = if n == 13 {
            values[12].unwrap_or(1.0)
        } else {
            1.0
        };
        let translation = if m == 1.0 {
            origin
        } else if m == -1.0 {
            // `o` is the main origin in auxiliary coordinates: main = R (aux - o).
            let a = Affine {
                rotation,
                translation: [0.0; 3],
            }
            .rotate(origin);
            [-a[0], -a[1], -a[2]]
        } else {
            return Err(format!(
                "the last transform value is {m}; it must be 1 or -1"
            ));
        };
        Ok(Affine {
            rotation,
            translation,
        })
    }
}

/// Writes `rotation` and `translation` with full precision.
impl fmt::Display for Affine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = &self.rotation;
        write!(
            f,
            "Affine(rotation=[[{}, {}, {}], [{}, {}, {}], [{}, {}, {}]], translation=[{}, {}, {}])",
            r[0][0],
            r[0][1],
            r[0][2],
            r[1][0],
            r[1][1],
            r[1][2],
            r[2][0],
            r[2][1],
            r[2][2],
            self.translation[0],
            self.translation[1],
            self.translation[2]
        )
    }
}

/// The cosine of an angle in degrees, exact at multiples of 90° (where
/// `cos(90°)` would otherwise come out as `6e-17`, not 0).
fn cos_degrees(angle: f64) -> f64 {
    let quarter = angle / 90.0;
    if quarter.fract() == 0.0 && quarter.abs() < 1e15 {
        match (quarter as i64).rem_euclid(4) {
            0 => 1.0,
            2 => -1.0,
            _ => 0.0,
        }
    } else {
        angle.to_radians().cos()
    }
}

/// The frame MCNP builds from x' alone: y' is the unit vector normal to x'
/// whose component `k = (argmax |x'| + 2) mod 3` is [`ONE_VECTOR_TWIST`], on
/// the side where z' = x' × y' has a positive component `k`.
fn complete_one(x: [f64; 3]) -> Result<[[f64; 3]; 3], String> {
    let x = normalize(x).ok_or("the transform's x' axis is zero")?;
    let i = (0..3)
        .max_by(|&a, &b| x[a].abs().total_cmp(&x[b].abs()))
        .expect("three components");
    let k = (i + 2) % 3;
    let mut e = [0.0; 3];
    e[k] = 1.0;
    let u = cross(e, x);
    let length = dot(u, u).sqrt();
    let n = [u[0] / length, u[1] / length, u[2] / length];
    let m = cross(x, n);
    let s = ONE_VECTOR_TWIST / length;
    let c = (1.0 - s * s).sqrt();
    let y = [
        c * n[0] + s * m[0],
        c * n[1] + s * m[1],
        c * n[2] + s * m[2],
    ];
    Ok(columns_to_rows([x, y, cross(x, y)]))
}

/// MCNP's renormalization of three axes (given as columns): normalize each
/// axis, then Gram–Schmidt the rows in order.
fn orthonormalize(axes: [[f64; 3]; 3]) -> Result<[[f64; 3]; 3], String> {
    let degenerate = || "the transform's rotation is degenerate".to_owned();
    let mut cols = axes;
    for c in &mut cols {
        *c = normalize(*c).ok_or_else(degenerate)?;
    }
    let mut rows = columns_to_rows(cols);
    for r in 0..3 {
        let (done, rest) = rows.split_at_mut(r);
        let mut v = rest[0];
        for d in done.iter() {
            let p = dot(v, *d);
            for (vi, di) in v.iter_mut().zip(d) {
                *vi -= p * di;
            }
        }
        rest[0] = normalize(v).ok_or_else(degenerate)?;
    }
    Ok(rows)
}

fn columns_to_rows(c: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    [
        [c[0][0], c[1][0], c[2][0]],
        [c[0][1], c[1][1], c[2][1]],
        [c[0][2], c[1][2], c[2][2]],
    ]
}

fn normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let n = dot(v, v).sqrt();
    (n > 1e-12 && n.is_finite()).then(|| [v[0] / n, v[1] / n, v[2] / n])
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn det(r: &[[f64; 3]; 3]) -> f64 {
    r[0][0] * (r[1][1] * r[2][2] - r[1][2] * r[2][1])
        - r[0][1] * (r[1][0] * r[2][2] - r[1][2] * r[2][0])
        + r[0][2] * (r[1][0] * r[2][1] - r[1][1] * r[2][0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [[f64; 3]; 3], b: [[f64; 3]; 3], tol: f64) {
        for i in 0..3 {
            for k in 0..3 {
                assert!((a[i][k] - b[i][k]).abs() <= tol, "{a:?}\n vs {b:?}");
            }
        }
    }

    fn col(a: &Affine, k: usize) -> [f64; 3] {
        [a.rotation[0][k], a.rotation[1][k], a.rotation[2][k]]
    }

    /// The rotation used by the MCNP runs: axis (1, 2, 3), 0.7 rad.
    const R: [f64; 9] = [
        0.781639173907025,
        0.5501172307043584,
        -0.29395787843858057,
        -0.4829292842142122,
        0.8320301337746346,
        0.27295633888831433,
        0.3947397981737998,
        -0.07139249941787587,
        0.9160150668873173,
    ];

    fn tr(o: [f64; 3], rot: &[f64]) -> Vec<f64> {
        o.iter().chain(rot).copied().collect()
    }

    // Expected matrices below are MCNP's, recovered from the distances to
    // transformed planes along pencil beams (6 printed digits).

    #[test]
    fn columns_are_the_auxiliary_axes() {
        let a = Affine::from_mcnp(
            &tr([1.0, 2.0, 3.0], &[0., 1., 0., 0., 0., 1., 1., 0., 0.]),
            false,
        )
        .unwrap();
        assert_eq!(col(&a, 0), [0.0, 1.0, 0.0]);
        assert_eq!(a.translation, [1.0, 2.0, 3.0]);
        assert_eq!(a.apply([1.0, 0.0, 0.0]), [1.0, 3.0, 3.0]);
        for (x, y) in a
            .apply_inverse(a.apply([0.3, -2.0, 7.0]))
            .iter()
            .zip([0.3, -2.0, 7.0])
        {
            assert!((x - y).abs() < 1e-15);
        }
    }

    #[test]
    fn degrees_six_values_and_m() {
        let full = Affine::from_mcnp(&tr([1.5, -2.25, 3.125], &R), false).unwrap();
        let degrees: Vec<f64> = R.iter().map(|c| c.acos().to_degrees()).collect();
        let starred = Affine::from_mcnp(&tr([1.5, -2.25, 3.125], &degrees), true).unwrap();
        close(full.rotation, starred.rotation, 1e-12);
        let six = Affine::from_mcnp(&tr([1.5, -2.25, 3.125], &R[..6]), false).unwrap();
        close(full.rotation, six.rotation, 1e-11);
        // m = -1: `o` is the main origin in auxiliary coordinates
        let mut v = tr([1.5, -2.25, 3.125], &R);
        v.push(-1.0);
        let inv = Affine::from_mcnp(&v, false).unwrap();
        let want = full.rotate([-1.5, 2.25, -3.125]);
        assert_eq!(inv.translation, want);
        // what MCNP placed, to the probe's precision
        for (got, mcnp) in inv.translation.iter().zip([-3.492613, 1.269997, -1.807462]) {
            assert!((got - mcnp).abs() < 5e-6);
        }
    }

    #[test]
    fn displacement_only_and_jumps() {
        assert_eq!(Affine::from_mcnp(&[], false).unwrap(), Affine::IDENTITY);
        let a = Affine::from_mcnp(&[4.0], false).unwrap();
        assert_eq!(a.translation, [4.0, 0.0, 0.0]);
        // `tr1 o 3J 0 0 -1 0 1 0`: the jumped x' is (1, 0, 0)
        let mut v: Vec<Option<f64>> = [1.5, -2.25, 3.125].map(Some).to_vec();
        v.extend([None, None, None]);
        v.extend([0.0, 0.0, -1.0, 0.0, 1.0, 0.0].map(Some));
        let a = Affine::from_values(&v, false).unwrap();
        assert_eq!(col(&a, 0), [1.0, 0.0, 0.0]);
        assert_eq!(col(&a, 2), [0.0, 1.0, 0.0]);
        // `tr1 o 9J -1`
        let mut v: Vec<Option<f64>> = [1.5, -2.25, 3.125].map(Some).to_vec();
        v.extend([None; 9]);
        v.push(Some(-1.0));
        let a = Affine::from_values(&v, false).unwrap();
        assert_eq!(a.translation, [-1.5, 2.25, -3.125]);
        // trailing jumps are values left off: `tr1 1 2 3 3J` has no rotation
        let mut v: Vec<Option<f64>> = [1.0, 2.0, 3.0].map(Some).to_vec();
        v.extend([None; 3]);
        assert_eq!(
            Affine::from_values(&v, false).unwrap().rotation,
            Affine::IDENTITY.rotation
        );
    }

    #[test]
    fn one_vector_is_completed_like_mcnp() {
        let cases: [([f64; 3], [f64; 3]); 5] = [
            ([1.0, 0.0, 0.0], [0.0, 0.997963, 0.063792]),
            ([0.0, 1.0, 0.0], [0.063792, 0.0, 0.997963]),
            ([0.0, 0.0, -1.0], [-0.997963, 0.063792, 0.0]),
            (
                [0.781639173907, 0.550117230704, -0.293957878439],
                [-0.558218, 0.827238, 0.063792],
            ),
            (
                [0.0186814368, 0.742906, 0.669135],
                [0.063792, -0.668773, 0.740724],
            ),
        ];
        for (x, y) in cases {
            let a = Affine::from_mcnp(&tr([0.0; 3], &x), false).unwrap();
            for (got, want) in col(&a, 1).iter().zip(y) {
                assert!((got - want).abs() < 2e-6, "{x:?}: {:?}", col(&a, 1));
            }
            assert!(!a.is_reflection());
        }
    }

    #[test]
    fn near_orthonormal_matrices_are_renormalized_like_mcnp() {
        // xy' perturbed by 2e-3: MCNP moves every axis
        let mut p = R;
        p[3] += 0.002;
        let a = Affine::from_mcnp(&tr([0.0; 3], &p), false).unwrap();
        let want = [
            [0.782218, 0.549054, -0.294406],
            [-0.481750, 0.832707, 0.272976],
            [0.395032, -0.071697, 0.915865],
        ];
        for (k, want) in want.iter().enumerate() {
            for (got, w) in col(&a, k).iter().zip(want) {
                assert!((got - w).abs() < 3e-6, "{:?}", col(&a, k));
            }
        }
        // only the upper triangle of a perturbed identity counts
        let a = Affine::from_mcnp(
            &tr([0.0; 3], &[1.0, 0.1, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            false,
        )
        .unwrap();
        close(a.rotation, Affine::IDENTITY.rotation, 1e-15);
        let a = Affine::from_mcnp(
            &tr([0.0; 3], &[1.0, 0.0, 0.0, 0.3, 1.0, 0.0, 0.0, 0.0, 1.0]),
            false,
        )
        .unwrap();
        assert!((col(&a, 1)[0] - 0.276173).abs() < 2e-6);
        // `0.7 0.7` axes come out as 1/sqrt(2)
        let a = Affine::from_mcnp(
            &tr([0.0; 3], &[0.7, 0.7, 0.0, -0.7, 0.7, 0.0, 0.0, 0.0, 1.0]),
            false,
        )
        .unwrap();
        assert!((col(&a, 0)[0] - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-15);
    }

    #[test]
    fn right_angles_in_degrees_are_exact() {
        let a = Affine::from_mcnp(
            &[0., 0., 0., 90., 0., 90., 180., 90., 90., 90., 90., 0.],
            true,
        )
        .unwrap();
        assert_eq!(
            a.rotation,
            [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]
        );
        assert_eq!(cos_degrees(-270.0), 0.0);
        assert_eq!(cos_degrees(360.0), 1.0);
        assert!((cos_degrees(60.0) - 0.5).abs() < 1e-15);
    }

    #[test]
    fn reflections_are_kept() {
        let z: Vec<f64> = R[6..].iter().map(|v| -v).collect();
        let rot: Vec<f64> = R[..6].iter().chain(&z).copied().collect();
        let a = Affine::from_mcnp(&tr([0.0; 3], &rot), false).unwrap();
        assert!(a.is_reflection());
        for (got, want) in col(&a, 2).iter().zip(&z) {
            assert!((got - want).abs() < 1e-11);
        }
    }

    #[test]
    fn composition_and_inverse() {
        let a = Affine::from_mcnp(&tr([1.5, -2.25, 3.125], &R), false).unwrap();
        let b =
            Affine::from_mcnp(&[0., 0., 5., 0., 1., 0., -1., 0., 0., 0., 0., 1.], false).unwrap();
        let p = [0.3, -1.2, 4.0];
        let ab = a.then(&b);
        let direct = b.apply(a.apply(p));
        for (x, y) in ab.apply(p).iter().zip(direct) {
            assert!((x - y).abs() < 1e-12);
        }
        let back = a.inverse().apply(a.apply(p));
        for (x, y) in back.iter().zip(p) {
            assert!((x - y).abs() < 1e-12);
        }
        let id = a.then(&a.inverse());
        close(id.rotation, Affine::IDENTITY.rotation, 1e-12);
    }

    #[test]
    fn bad_lengths_and_m() {
        assert!(Affine::from_mcnp(&[0.0; 4], false)
            .unwrap_err()
            .contains("4 values"));
        let mut v = tr([0.0; 3], &R);
        v.push(2.0);
        assert!(Affine::from_mcnp(&v, false)
            .unwrap_err()
            .contains("1 or -1"));
        assert!(Affine::from_mcnp(&tr([0.0; 3], &[0.0; 9]), false)
            .unwrap_err()
            .contains("degenerate"));
    }
}
