//! C-ABI FFI exports replacing `src/col/f2/preagg/rollup_elide.c`, backed by
//! `sift-f2-preagg`.

use crate::f2c_preagg_derived_ffi::preagg_soa_read::sift_preagg_soa_gran_unpack_into;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use core::slice;

use sift_f2_preagg::compact::{rollup_elidable, unpack_cell};
use sift_f2_preagg::wire::{
    PreaggCubeDesc, PreaggMeasure, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PREAGG_MAX_DIMS, Span, key_cmp,
};

use crate::f2_store::abi::SiftPartBuf;
use crate::f2_store::common::part_buf_append;
use crate::f2_store::common::part_buf_free;
use crate::f2_store::common::read_u32_le;
use crate::f2_store::common::read_u64_le;
use crate::f2_store::preagg::types::{SiftPreaggCubeDesc, SiftPreaggDistRef, SiftPreaggGroupHdr};

const WIRE_LEGACY_V2: u32 = 1;
const WIRE_COMPACT: u32 = 3;
const WIRE_SOA: u32 = 4;

#[inline]
fn projected_mask(mask: u16, ndims: usize) -> u16 {
    mask & (((1u32 << ndims) - 1) as u16)
}

#[inline]
fn read_hdr(cell: &[u8]) -> (u16, [i64; SIFT_PREAGG_MAX_DIMS]) {
    let mask = u16::from_le_bytes([cell[8], cell[9]]);
    let mut keys = [0i64; SIFT_PREAGG_MAX_DIMS];
    for (d, slot) in keys.iter_mut().enumerate() {
        *slot = read_u64_le(cell, 16 + d * 8) as i64;
    }
    (mask, keys)
}

#[inline]
fn projected_cmp(child: &[u8], cell: &[u8], ndims: usize) -> Ordering {
    let (cm, ck) = read_hdr(child);
    let (gm, gk) = read_hdr(cell);
    key_cmp(projected_mask(cm, ndims), &ck, gm, &gk, ndims)
}

fn children_by_group(cells: &[u8], n: usize, csize: usize, ndims: usize) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..n).collect();
    idx.sort_by(|&a, &b| {
        let xa = &cells[a * csize..(a + 1) * csize];
        let xb = &cells[b * csize..(b + 1) * csize];
        let (am, ak) = read_hdr(xa);
        let (bm, bk) = read_hdr(xb);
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

fn group_end(cells: &[u8], csize: usize, ndims: usize, idx: &[usize], at: usize) -> usize {
    let first = &cells[idx[at] * csize..(idx[at] + 1) * csize];
    let (fm, fk) = read_hdr(first);
    let pm = projected_mask(fm, ndims);
    let mut end = at + 1;
    while end < idx.len() {
        let cur = &cells[idx[end] * csize..(idx[end] + 1) * csize];
        let (cm, ck) = read_hdr(cur);
        if key_cmp(projected_mask(cm, ndims), &ck, pm, &fk, ndims) != Ordering::Equal {
            break;
        }
        end += 1;
    }
    end
}

fn project_child(child: &[u8], ndims: usize, out: &mut [u8]) {
    out.copy_from_slice(child);
    let (cm, _) = read_hdr(child);
    let pm = projected_mask(cm, ndims);
    out[8..10].copy_from_slice(&pm.to_le_bytes());
    let zero_start = 16 + ndims * 8;
    let zero_end = 16 + SIFT_PREAGG_MAX_DIMS * 8;
    out[zero_start..zero_end].fill(0);
}

fn same_refs(a: &[u8], b: &[u8], nrefs: usize, dist: &[u8]) -> bool {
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
            let xl = usize::from(x_len);
            let xo = x_off as usize;
            let yo = y_off as usize;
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

fn same_cell(cd: &SiftPreaggCubeDesc, projected: &[u8], cell: &[u8], dist: &[u8]) -> bool {
    let refs_off = cd.refs_offset();
    let nrefs = usize::from(cd.nsketches) + (cd.cell_ndist() as usize);
    let _ = core::mem::size_of::<SiftPreaggDistRef>();
    projected[..refs_off] == cell[..refs_off]
        && same_refs(&projected[refs_off..], &cell[refs_off..], nrefs, dist)
}

/// # Safety
/// `full` and `cd` must point to valid `SiftPreaggCubeDesc` structs.
pub unsafe extern "C" fn sift_preagg_rollup_elidable(
    full: *const SiftPreaggCubeDesc,
    cd: *const SiftPreaggCubeDesc,
) -> bool {
    // SAFETY: caller passes valid `SiftPreaggCubeDesc` pointers.
    let (Some(f), Some(c)) = (unsafe { full.as_ref() }, unsafe { cd.as_ref() }) else {
        return false;
    };
    rollup_elidable(&f.to_rust(), &c.to_rust())
}

unsafe fn part_buf_bytes(b: &SiftPartBuf) -> &[u8] {
    {
        // SAFETY: caller guarantees `b.data` holds `b.len` readable bytes.
        unsafe { crate::guard::opt_slice(b.data, b.len as usize) }
    }
}

/// # Safety
/// All array/buffer pointers must satisfy C caller invariants from `rollup_elide.c`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_preagg_rollup_elide(
    _full: *const SiftPreaggCubeDesc,
    ffirst: *const u32,
    fcells: *const SiftPartBuf,
    cd: *const SiftPreaggCubeDesc,
    first: *const u32,
    cells: *const SiftPartBuf,
    ng: u32,
    dist: *const SiftPartBuf,
    out: *mut SiftPartBuf,
    out_first: *mut u32,
) -> bool {
    // SAFETY: caller passes valid non-null descriptor and buffer pointers.
    let (Some(c), Some(fc_buf), Some(c_buf), Some(d_buf), Some(out_buf)) = (
        unsafe { cd.as_ref() },
        unsafe { fcells.as_ref() },
        unsafe { cells.as_ref() },
        unsafe { dist.as_ref() },
        unsafe { out.as_mut() },
    ) else {
        return false;
    };
    if ffirst.is_null() || first.is_null() || out_first.is_null() {
        return false;
    }
    let ng_u = ng as usize;
    let csize = c.cell_size() as usize;
    let ndims = usize::from(c.ndims);
    // SAFETY: `ffirst`, `first`, and `out_first` each have `ng + 1` elements.
    let ff = unsafe { slice::from_raw_parts(ffirst, ng_u + 1) };
    // SAFETY: `first` has `ng + 1` elements.
    let cf = unsafe { slice::from_raw_parts(first, ng_u + 1) };
    // SAFETY: `out_first` has `ng + 1` writable elements.
    let of = unsafe { slice::from_raw_parts_mut(out_first, ng_u + 1) };
    // SAFETY: buffers are valid `SiftPartBuf`s.
    let (fc_bytes, c_bytes, dist_bytes) = unsafe {
        (
            part_buf_bytes(fc_buf),
            part_buf_bytes(c_buf),
            part_buf_bytes(d_buf),
        )
    };

    *out_buf = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    let mut saved = 0u64;
    let mut extra = 0u64;
    let mut projected = vec![0u8; csize];
    let mut scratch = Vec::new();

    for g in 0..ng_u {
        let nfull = (ff[g + 1] - ff[g]) as usize;
        let ncells = (cf[g + 1] - cf[g]) as usize;
        let gstart = (cf[g] as usize) * csize;
        let gend = gstart + ncells * csize;
        of[g] = (scratch.len() / csize) as u32;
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
        let mut kept = 0u32;
        let mut paired = true;
        let mut at = 0usize;
        let mut j = 0usize;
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
            if end - at > 1 || !same_cell(c, &projected, cell, dist_bytes) {
                scratch.extend_from_slice(cell);
                kept += 1;
            }
            at = end;
            j += 1;
        }
        paired &= j == ncells;
        if !paired {
            scratch.truncate(base_len);
            return false;
        }
        if kept == 0 {
            scratch.extend_from_slice(&gcells[..csize]);
            kept = 1;
        }
        saved += (ncells as u64) - u64::from(kept);
        extra += nfull as u64;
    }
    of[ng_u] = (scratch.len() / csize) as u32;
    if saved == 0 || 2 * saved < extra {
        return false;
    }
    // SAFETY: `out_buf` is a valid initialized `SiftPartBuf`.
    if !unsafe { part_buf_append(out_buf, &scratch) } {
        // SAFETY: `out_buf` is valid.
        unsafe { part_buf_free(out_buf) };
        return false;
    }
    true
}

/// # Safety
/// `cd`, `full` (`nfull` cells), `stored` (`nstored` cells), and `out` (`nfull + nstored` cells) must be valid.
pub unsafe fn sift_preagg_rollup_fill(
    cd: *const SiftPreaggCubeDesc,
    full: *const u8,
    nfull: u32,
    stored: *const u8,
    nstored: u32,
    out: *mut u8,
) -> u32 {
    // SAFETY: caller passes valid `cd`.
    let Some(c) = (unsafe { cd.as_ref() }) else {
        return u32::MAX;
    };
    let csize = c.cell_size() as usize;
    let ndims = usize::from(c.ndims);
    let nf = nfull as usize;
    let ns = nstored as usize;
    let full_s = if nf == 0 || full.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `full` holds `nf * csize` readable bytes.
        unsafe { slice::from_raw_parts(full, nf * csize) }
    };
    let stored_s = if ns == 0 || stored.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `stored` holds `ns * csize` readable bytes.
        unsafe { slice::from_raw_parts(stored, ns * csize) }
    };
    let out_cap = (nf + ns) * csize;
    if out_cap > 0 && out.is_null() {
        return u32::MAX;
    }
    let out_s = if out_cap == 0 {
        &mut [][..]
    } else {
        // SAFETY: caller guarantees `out` holds `(nf + ns) * csize` writable bytes.
        unsafe { slice::from_raw_parts_mut(out, out_cap) }
    };
    let idx = children_by_group(full_s, nf, csize, ndims);
    let mut n = 0usize;
    let mut at = 0usize;
    let mut j = 0usize;
    while at < nf || j < ns {
        let end = if at < nf {
            group_end(full_s, csize, ndims, &idx, at)
        } else {
            at
        };
        let child = (at < nf).then(|| &full_s[idx[at] * csize..(idx[at] + 1) * csize]);
        let cmp = match child {
            None => Ordering::Greater,
            Some(ch) if j == ns => {
                let _ = ch;
                Ordering::Less
            }
            Some(ch) => projected_cmp(ch, &stored_s[j * csize..(j + 1) * csize], ndims),
        };
        let dst = &mut out_s[n * csize..(n + 1) * csize];
        if cmp != Ordering::Less {
            dst.copy_from_slice(&stored_s[j * csize..(j + 1) * csize]);
            j += 1;
        } else if end - at == 1 {
            if let Some(ch) = child {
                project_child(ch, ndims, dst);
            }
        } else {
            return u32::MAX;
        }
        n += 1;
        if cmp != Ordering::Greater {
            at = end;
        }
    }
    n as u32
}

fn encode_measure_aos(m: &PreaggMeasure, out: &mut Vec<u8>) {
    out.extend_from_slice(&m.count_nonnull.to_le_bytes());
    out.extend_from_slice(&m.flags.to_le_bytes());
    out.extend_from_slice(&m.scale_or_special.to_le_bytes());
    for &w in &m.words {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

fn encode_aos_cell(
    cd: &PreaggCubeDesc,
    cell: &sift_f2_preagg::wire::PreaggCell,
    out: &mut Vec<u8>,
) {
    out.extend_from_slice(&cell.hdr.row_count.to_le_bytes());
    out.extend_from_slice(&cell.hdr.dim_null_mask.to_le_bytes());
    out.push(cell.hdr.flags);
    out.push(0u8);
    out.extend_from_slice(&0u32.to_le_bytes());
    for &k in &cell.hdr.keys {
        out.extend_from_slice(&k.to_le_bytes());
    }
    for m in &cell.measures {
        encode_measure_aos(m, out);
    }
    if cd.bin_meas != 0 {
        cell.bins.unwrap_or_default().encode_into(out);
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        out.extend_from_slice(&cell.fact_count.to_le_bytes());
        for m in &cell.fact_measures {
            encode_measure_aos(m, out);
        }
        if cd.bin_meas != 0 {
            cell.fact_bins.unwrap_or_default().encode_into(out);
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            cell.fact_enum.unwrap_or_default().encode_into(out);
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
            for v in cell.fact_enum_nn.unwrap_or([0; 4]) {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    for sr in &cell.sketches {
        sr.encode_into(out);
    }
    for dr in &cell.dists {
        dr.encode_into(out);
    }
}

unsafe fn sec_gran_unpack(
    sec: &[u8],
    layout: u32,
    cd: &SiftPreaggCubeDesc,
    g: u32,
    cells: &mut SiftPartBuf,
    ncells: &mut u32,
) -> bool {
    *ncells = 0;
    let gdir_off = u64::from(cd.gran_dir_off);
    let need_dir = gdir_off.saturating_add((u64::from(g) + 2) * 4);
    if need_dir > sec.len() as u64 {
        return false;
    }
    let o0 = (gdir_off + u64::from(g) * 4) as usize;
    let pf0 = read_u32_le(sec, o0);
    let pf1 = read_u32_le(sec, o0 + 4);
    let is_byte_dir = layout == WIRE_COMPACT || layout == WIRE_SOA;
    let csize = cd.cell_size() as usize;
    let hdr_v2_size = 48usize;
    let hdr_size = core::mem::size_of::<SiftPreaggGroupHdr>();
    let wsize = if layout == WIRE_LEGACY_V2 {
        hdr_v2_size + (csize - hdr_size)
    } else {
        csize
    };
    if pf0 > pf1 || cd.cells_off > sec.len() as u64 {
        return false;
    }
    let avail = (sec.len() as u64) - cd.cells_off;
    if is_byte_dir {
        if u64::from(pf1) > avail {
            return false;
        }
    } else if u64::from(pf1).saturating_mul(wsize as u64) > avail {
        return false;
    }

    if !is_byte_dir {
        let count = (pf1 - pf0) as usize;
        *ncells = count as u32;
        if count == 0 {
            return true;
        }
        let src_start = (cd.cells_off as usize) + (pf0 as usize) * wsize;
        if layout != WIRE_LEGACY_V2 {
            // SAFETY: `cells` is a valid `SiftPartBuf`.
            return unsafe { part_buf_append(cells, &sec[src_start..src_start + count * csize]) };
        }
        let mut unpacked = Vec::with_capacity(count * csize);
        for i in 0..count {
            let s = &sec[src_start + i * wsize..src_start + (i + 1) * wsize];
            unpacked.extend_from_slice(&s[0..8]); // row_count
            unpacked.extend_from_slice(&u16::from(s[8]).to_le_bytes()); // dim_null_mask
            unpacked.push(s[9]); // flags
            unpacked.push(0); // pad
            unpacked.extend_from_slice(&0u32.to_le_bytes()); // pad2
            unpacked.extend_from_slice(&s[16..48]); // 4 keys
            unpacked.resize(unpacked.len() + 12 * 8, 0); // remaining 12 keys
            if csize > hdr_size {
                unpacked.extend_from_slice(&s[hdr_v2_size..]);
            }
        }
        // SAFETY: `cells` is a valid `SiftPartBuf`.
        return unsafe { part_buf_append(cells, &unpacked) };
    }

    let wire_start = (cd.cells_off as usize) + (pf0 as usize);
    let wire_len = (pf1 - pf0) as usize;
    let wire = &sec[wire_start..wire_start + wire_len];
    if layout == WIRE_SOA {
        // SAFETY: delegates to C `sift_preagg_soa_gran_unpack_into` (never longjmps).
        return unsafe {
            sift_preagg_soa_gran_unpack_into(
                cd,
                wire.as_ptr().cast(),
                wire_len as u64,
                cells,
                ncells,
            )
        };
    }

    // WIRE_COMPACT
    if wire_len == 0 {
        *ncells = 0;
        return true;
    }
    let mut sp = Span::new(wire);
    let Some(cnt) = sp.read_varint32() else {
        return false;
    };
    if cnt == 0 || (cnt as usize) > wire_len {
        return false;
    }
    let r_cd = cd.to_rust();
    let mut unpacked = Vec::with_capacity((cnt as usize) * csize);
    for _ in 0..cnt {
        let Some(cell) = unpack_cell(&r_cd, &mut sp) else {
            return false;
        };
        encode_aos_cell(&r_cd, &cell, &mut unpacked);
    }
    if !sp.is_empty() {
        return false;
    }
    // SAFETY: `cells` is a valid `SiftPartBuf`.
    if !unsafe { part_buf_append(cells, &unpacked) } {
        return false;
    }
    *ncells = cnt;
    true
}

/// # Safety
/// `sec` holds `slen` bytes; `cubes` holds at least `k + 1` descriptors; `cells` and `ncells` are valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_preagg_sec_gran_cells(
    sec: *const u8,
    slen: u64,
    layout: u32,
    cubes: *const SiftPreaggCubeDesc,
    k: c_int,
    g: u32,
    cells: *mut SiftPartBuf,
    ncells: *mut u32,
) -> bool {
    if sec.is_null() || cubes.is_null() || cells.is_null() || ncells.is_null() || k < 0 {
        return false;
    }
    // SAFETY: caller guarantees `sec` holds `slen` readable bytes.
    let sec_s = unsafe { slice::from_raw_parts(sec, slen as usize) };
    // SAFETY: caller guarantees `cubes` holds at least `k + 1` entries.
    let cubes_s = unsafe { slice::from_raw_parts(cubes, (k as usize) + 1) };
    // SAFETY: `cells` and `ncells` are valid writable pointers.
    let cells_buf = unsafe { &mut *cells };
    // SAFETY: `ncells` is valid.
    let ncells_ref = unsafe { &mut *ncells };
    let cd = &cubes_s[k as usize];
    let csize = cd.cell_size() as usize;
    let base = cells_buf.len;

    // SAFETY: `cells_buf` and `ncells_ref` are valid.
    if !unsafe { sec_gran_unpack(sec_s, layout, cd, g, cells_buf, ncells_ref) } {
        return false;
    }
    if k == 0 || (cd.flags & SIFT_PCUBE_ROLLUP_ELIDED) == 0 || *ncells_ref == 0 {
        return true;
    }
    let mut full = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    let mut nfull = 0u32;
    // SAFETY: `full` is a valid stack `SiftPartBuf`.
    if !unsafe { sec_gran_unpack(sec_s, layout, &cubes_s[0], g, &mut full, &mut nfull) } {
        // SAFETY: `full` is valid.
        unsafe { part_buf_free(&mut full) };
        return false;
    }
    if nfull > 0 {
        let cap = ((nfull as usize) + (*ncells_ref as usize)) * csize;
        let mut filled = vec![0u8; cap];
        // SAFETY: `full.data` holds `nfull * csize` bytes, `cells_buf.data + base` holds `*ncells_ref * csize` bytes.
        let stored_ptr = unsafe { cells_buf.data.add(base as usize) };
        // SAFETY: all buffers sized according to `sift_preagg_rollup_fill`.
        let n = unsafe {
            sift_preagg_rollup_fill(
                cd,
                full.data,
                nfull,
                stored_ptr,
                *ncells_ref,
                filled.as_mut_ptr(),
            )
        };
        // SAFETY: `full` is valid.
        unsafe { part_buf_free(&mut full) };
        if n == u32::MAX {
            return false;
        }
        *ncells_ref = n;
        cells_buf.len = base;
        // SAFETY: `cells_buf` is valid.
        return unsafe { part_buf_append(cells_buf, &filled[..(n as usize) * csize]) };
    }
    // SAFETY: `full` is valid.
    unsafe { part_buf_free(&mut full) };
    true
}
