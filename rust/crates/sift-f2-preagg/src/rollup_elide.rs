//! Pure-Rust pre-aggregate rollup cell projection and elision (`#![forbid(unsafe_code)]`).

use crate::wire::{SIFT_PREAGG_MAX_DIMS, key_cmp};
use core::cmp::Ordering;

#[inline]
pub const fn projected_mask(mask: u16, ndims: usize) -> u16 {
    mask & (((1u32 << ndims) - 1) as u16)
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[inline]
pub fn read_cell_hdr(cell: &[u8]) -> (u16, [i64; SIFT_PREAGG_MAX_DIMS]) {
    let mask = u16::from_le_bytes([cell[8], cell[9]]);
    let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
    for (d, slot) in keys.iter_mut().enumerate() {
        *slot = read_u64_le(cell, 16 + d * 8) as i64;
    }
    (mask, keys)
}

#[inline]
pub fn projected_cmp(child: &[u8], cell: &[u8], ndims: usize) -> Ordering {
    let (cm, ck) = read_cell_hdr(child);
    let (gm, gk) = read_cell_hdr(cell);
    key_cmp(projected_mask(cm, ndims), &ck, gm, &gk, ndims)
}

pub fn children_by_group(cells: &[u8], n: usize, csize: usize, ndims: usize) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..n).collect();
    sift_host::sort::sort_by(&mut idx[..], &mut |&a, &b| {
        let xa = &cells[a * csize..(a + 1) * csize];
        let xb = &cells[b * csize..(b + 1) * csize];
        let (am, ak) = read_cell_hdr(xa);
        let (bm, bk) = read_cell_hdr(xb);
        key_cmp(
            projected_mask(am, ndims),
            &ak,
            projected_mask(bm, ndims),
            &bk,
            ndims,
        )
    });
    idx
}

pub fn group_end(cells: &[u8], csize: usize, ndims: usize, idx: &[usize], at: usize) -> usize {
    let first = &cells[idx[at] * csize..(idx[at] + 1) * csize];
    let (fm, fk) = read_cell_hdr(first);
    let pm = projected_mask(fm, ndims);
    at + 1
        + idx[at + 1..]
            .iter()
            .take_while(|&&ix| {
                let cur = &cells[ix * csize..(ix + 1) * csize];
                let (cm, ck) = read_cell_hdr(cur);
                key_cmp(projected_mask(cm, ndims), &ck, pm, &fk, ndims) == Ordering::Equal
            })
            .count()
}

pub fn project_child(child: &[u8], ndims: usize, out: &mut [u8]) {
    out.copy_from_slice(child);
    let (cm, _) = read_cell_hdr(child);
    let pm = projected_mask(cm, ndims);
    out[8..10].copy_from_slice(&pm.to_le_bytes());
    let (zero_start, zero_end) = (16 + ndims * 8, 16 + SIFT_PREAGG_MAX_DIMS * 8);
    out[zero_start..zero_end].fill(0);
}

pub fn same_refs(a: &[u8], b: &[u8], nrefs: usize, dist: &[u8]) -> bool {
    for i in 0..nrefs {
        let o = i * 8;
        let x_off = u32::from_le_bytes([a[o], a[o + 1], a[o + 2], a[o + 3]]);
        let x_len = u16::from_le_bytes([a[o + 4], a[o + 5]]);
        let x_mode = a[o + 6];
        let x_cnt = a[o + 7];
        let y_off = u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let y_len = u16::from_le_bytes([b[o + 4], b[o + 5]]);
        let y_mode = b[o + 6];
        let y_cnt = b[o + 7];
        if x_len != y_len || x_mode != y_mode || x_cnt != y_cnt {
            return false;
        }
        if x_len == 0 {
            if x_off != y_off {
                return false;
            }
        } else {
            let (xl, xo, yo) = (usize::from(x_len), x_off as usize, y_off as usize);
            if xo.checked_add(xl).is_none_or(|e| e > dist.len())
                || yo.checked_add(xl).is_none_or(|e| e > dist.len())
            {
                return false;
            }
            if dist[xo..xo + xl] != dist[yo..yo + xl] {
                return false;
            }
        }
    }
    true
}

#[inline]
pub fn same_cell_raw(
    refs_off: usize,
    nrefs: usize,
    projected: &[u8],
    cell: &[u8],
    dist: &[u8],
) -> bool {
    projected[..refs_off] == cell[..refs_off]
        && same_refs(&projected[refs_off..], &cell[refs_off..], nrefs, dist)
}

#[allow(clippy::too_many_arguments)]
pub fn elide_rollup_cells(
    csize: usize,
    ndims: usize,
    refs_off: usize,
    nrefs: usize,
    ff: &[u32],
    cf: &[u32],
    fc_bytes: &[u8],
    c_bytes: &[u8],
    dist_bytes: &[u8],
    out_first: &mut [u32],
) -> Option<Vec<u8>> {
    let ng_u = ff.len().saturating_sub(1);
    let (mut saved, mut extra) = (0u64, 0u64);
    let mut projected = vec![0u8; csize];
    let mut scratch = Vec::new();
    for g in 0..ng_u {
        let nfull = (ff[g + 1] - ff[g]) as usize;
        let ncells = (cf[g + 1] - cf[g]) as usize;
        let gstart = (cf[g] as usize) * csize;
        let gend = gstart + ncells * csize;
        out_first[g] = (scratch.len() / csize) as u32;
        if nfull == 0 || ncells == 0 {
            scratch.extend_from_slice(&c_bytes[gstart..gend]);
            continue;
        }
        let fstart = (ff[g] as usize) * csize;
        let fend = fstart + nfull * csize;
        let gfull = &fc_bytes[fstart..fend];
        let gcells = &c_bytes[gstart..gend];
        let idx = children_by_group(gfull, nfull, csize, ndims);
        let base_len = scratch.len();
        let (mut kept, mut paired, mut at, mut j) = (0u32, true, 0usize, 0usize);
        while paired && at < nfull {
            let end = group_end(gfull, csize, ndims, &idx, at);
            if j >= ncells {
                paired = false;
                break;
            }
            let child = &gfull[idx[at] * csize..(idx[at] + 1) * csize];
            let cell = &gcells[j * csize..(j + 1) * csize];
            if projected_cmp(child, cell, ndims) != Ordering::Equal {
                paired = false;
                break;
            }
            if end - at == 1 {
                project_child(child, ndims, &mut projected);
            }
            if end - at > 1 || !same_cell_raw(refs_off, nrefs, &projected, cell, dist_bytes) {
                scratch.extend_from_slice(cell);
                kept += 1;
            }
            at = end;
            j += 1;
        }
        paired &= j == ncells;
        if !paired {
            scratch.truncate(base_len);
            return None;
        }
        if kept == 0 {
            scratch.extend_from_slice(&gcells[..csize]);
            kept = 1;
        }
        saved += (ncells as u64) - u64::from(kept);
        extra += nfull as u64;
    }
    out_first[ng_u] = (scratch.len() / csize) as u32;
    if saved == 0 || 2 * saved < extra {
        return None;
    }
    Some(scratch)
}
