//! Collecting libass's pieces into one sheet, for the GPU.

use std::ffi::{c_int, c_void};
use super::color::{apply, Matrix};
use super::Piece;

#[derive(Default)]
pub(super) struct Sheet {
    pub(super) fix: Option<(Matrix, Matrix)>,
    pub(super) pieces: Vec<Piece>,
    pub(super) bits: Vec<Vec<u8>>,
}

pub(super) unsafe extern "C" fn add_piece(ctx: *mut c_void, w: c_int, h: c_int, stride: c_int, alpha: *const u8, color: u32, x: c_int, y: c_int) {
    let s = &mut *(ctx as *mut Sheet);
    let mut a = Vec::with_capacity((w * h) as usize);
    for row in 0..h as usize {
        a.extend_from_slice(std::slice::from_raw_parts(alpha.add(row * stride as usize), w as usize));
    }
    let mut rgb = [(color >> 24) as u8, (color >> 16) as u8, (color >> 8) as u8];
    if let Some((to_yuv, to_rgb)) = &s.fix {
        rgb = apply(to_rgb, apply(to_yuv, rgb));
    }
    s.bits.push(a);
    s.pieces.push(Piece { x, y, w: w as u32, h: h as u32, u: 0, v: 0, sw: w as u32, sh: h as u32, color: [rgb[0], rgb[1], rgb[2], 255 - color as u8] });
}

/// places boxes in rows, tallest first: the sheet's size, and where each goes
pub(super) fn pack(sizes: &[(u32, u32)]) -> ((u32, u32), Vec<(u32, u32)>) {
    let width = sizes.iter().map(|s| s.0).max().unwrap_or(1).max(1024);
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(sizes[*i].1));
    let mut at = vec![(0, 0); sizes.len()];
    let (mut x, mut y, mut row) = (0, 0, 0);
    for i in order {
        let (w, h) = sizes[i];
        if x + w > width {
            (x, y, row) = (0, y + row, 0);
        }
        at[i] = (x, y);
        x += w;
        row = row.max(h);
    }
    ((width, (y + row).max(1)), at)
}

impl Sheet {
    pub(super) fn finish(&mut self) -> ((u32, u32), Vec<u8>) {
        let (size, at) = pack(&self.pieces.iter().map(|p| (p.w, p.h)).collect::<Vec<_>>());
        let mut out = vec![0u8; size.0 as usize * size.1 as usize];
        for ((p, bits), (u, v)) in self.pieces.iter_mut().zip(&self.bits).zip(at) {
            (p.u, p.v) = (u, v);
            for r in 0..p.h as usize {
                let to = (v as usize + r) * size.0 as usize + u as usize;
                out[to..to + p.w as usize].copy_from_slice(&bits[r * p.w as usize..(r + 1) * p.w as usize]);
            }
        }
        (size, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_are_packed_apart() {
        let mut s = Sheet::default();
        for (w, h) in [(700, 10), (700, 30), (300, 20)] {
            s.bits.push(vec![h as u8; (w * h) as usize]);
            s.pieces.push(Piece { x: 0, y: 0, w, h, u: 0, v: 0, sw: w, sh: h, color: [0; 4] });
        }
        let ((w, h), a) = s.finish();
        assert_eq!((w, h), (1024, 40));
        for p in &s.pieces {
            for (x, y) in [(p.u, p.v), (p.u + p.w - 1, p.v + p.h - 1)] {
                assert_eq!(a[(y * w + x) as usize], p.h as u8);
            }
        }
    }
}
