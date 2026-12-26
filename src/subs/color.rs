//! Colours: Y'CbCr matrices, and undoing the colour mix-up of old scripts (mpv's
//! sub-ass-vsfilter-color-compat).

pub(super) type Matrix = ([[f64; 3]; 3], [f64; 3]);

/// Y'CbCr to RGB, 0 to 1 (mpv's mp_get_csp_matrix)
pub(super) fn yuv_to_rgb(system: i32, full: bool) -> Option<Matrix> {
    let (r, g, b) = match system {
        601 => (0.299, 0.587, 0.114),
        709 => (0.2126, 0.7152, 0.0722),
        240 => (0.212, 0.701, 0.087),
        2020 => (0.2627, 0.6780, 0.0593),
        _ => return None,
    };
    let mut m = [[1.0, 0.0, 2.0 * (1.0 - r)], [1.0, -2.0 * (1.0 - b) * b / g, -2.0 * (1.0 - r) * r / g], [1.0, 2.0 * (1.0 - b), 0.0]];
    let (ymin, ymax, cmax, cmid) = if full { (0.0, 1.0, 1.0, 128.0 / 255.0) } else { (16.0 / 255.0, 235.0 / 255.0, 240.0 / 255.0, 128.0 / 255.0) };
    let (ymul, cmul) = (1.0 / (ymax - ymin), 1.0 / (cmax - cmid) / 2.0);
    let mut c = [0.0; 3];
    for i in 0..3 {
        m[i] = [m[i][0] * ymul, m[i][1] * cmul, m[i][2] * cmul];
        c[i] = -m[i][0] * ymin - (m[i][1] + m[i][2]) * cmid;
    }
    Some((m, c))
}

pub(super) fn invert((m, c): Matrix) -> Matrix {
    let co = |a: usize, b: usize, x: usize, y: usize| m[a][x] * m[b][y] - m[a][y] * m[b][x];
    let det = m[0][0] * co(1, 2, 1, 2) - m[0][1] * co(1, 2, 0, 2) + m[0][2] * co(1, 2, 0, 1);
    let i = [
        [co(1, 2, 1, 2) / det, -co(0, 2, 1, 2) / det, co(0, 1, 1, 2) / det],
        [-co(1, 2, 0, 2) / det, co(0, 2, 0, 2) / det, -co(0, 1, 0, 2) / det],
        [co(1, 2, 0, 1) / det, -co(0, 2, 0, 1) / det, co(0, 1, 0, 1) / det],
    ];
    let back = |r: [f64; 3]| -(r[0] * c[0] + r[1] * c[1] + r[2] * c[2]);
    (i, [back(i[0]), back(i[1]), back(i[2])])
}

pub(super) fn apply((m, c): &Matrix, v: [u8; 3]) -> [u8; 3] {
    std::array::from_fn(|i| {
        let x = c[i] + (0..3).map(|k| m[i][k] * v[k] as f64 / 255.0).sum::<f64>();
        (x * 255.0).round_ties_even().clamp(0.0, 255.0) as u8
    })
}

/// The colours of old scripts are written for a player that mixes up the video's colour
/// system; mpv's sub-ass-vsfilter-color-compat undoes that, and so does this. None: the
/// colours are right as they are.
pub(super) fn color_fix(compat: &str, script: i32, video: &str, video_full: bool) -> Option<(Matrix, Matrix)> {
    if compat == "no" || script < 0 {
        return None;
    }
    let (mut from, mut from_full) = (script / 2, script % 2 == 1);
    let (mut to, mut to_full) = match video {
        "bt.601" => (601, video_full),
        "bt.709" => (709, video_full),
        "smpte-240m" => (240, video_full),
        "bt.2020-ncl" => (2020, video_full),
        _ => (0, video_full),
    };
    if compat == "force-601" {
        (from, from_full, to, to_full) = (601, false, 709, false);
    }
    if (from, from_full) == (to, to_full) || (compat == "basic" && (from, from_full, to, to_full) != (601, false, 709, false)) {
        return None;
    }
    Some((invert(yuv_to_rgb(from, from_full)?), yuv_to_rgb(to, to_full)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_fixed_like_mpvs() {
        let (a, b) = color_fix("basic", 601 * 2, "bt.709", false).unwrap();
        let f = |c| apply(&b, apply(&a, c));
        assert_eq!(f([255, 255, 255]), [255, 255, 255]);
        assert_eq!(f([0, 0, 0]), [0, 0, 0]);
        // pure red comes out more orange, as VSFilter's does
        let r = f([255, 0, 0]);
        assert!(r[0] == 255 && r[1] > 10 && r[1] < 40, "{r:?}");
        assert!(color_fix("basic", 709 * 2, "bt.709", false).is_none());
        assert!(color_fix("basic", 601 * 2, "bt.601", false).is_none());
        assert!(color_fix("basic", -1, "bt.709", false).is_none());
        assert!(color_fix("no", 601 * 2, "bt.709", false).is_none());
    }
}
