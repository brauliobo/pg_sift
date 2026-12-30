use crate::f2::storage::abi::SiftPartBuf;
use crate::f2::storage::common::{part_buf_append, part_buf_free, read_u32_le};
use crate::f2::storage::preagg::types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::host::sift_preagg_soa_gran_unpack_into;
use core::ffi::c_int;
use core::ptr;
use sift_f2_preagg::compact::{rollup_elidable, unpack_cell};
use sift_f2_preagg::wire::{
    PreaggCubeDesc, PreaggMeasure, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED, Span,
};
const WIRE_LEGACY_V2: u32 = 1;
const WIRE_COMPACT: u32 = 3;
const WIRE_SOA: u32 = 4;
use core::cmp::Ordering;
use sift_f2_preagg::rollup_elide::{
    children_by_group, elide_rollup_cells, group_end, project_child, projected_cmp,
};
pub unsafe fn sift_preagg_rollup_elidable(
    full: *const SiftPreaggCubeDesc,
    cd: *const SiftPreaggCubeDesc,
) -> bool {
    unsafe {
        let (Some(f), Some(c)) = (full.as_ref(), cd.as_ref()) else {
            return false;
        };
        rollup_elidable(f, c)
    }
}
fn part_buf_bytes(b: &SiftPartBuf) -> &[u8] {
    unsafe { crate::guard::opt_slice(b.data, b.len as usize) }
}
#[derive(Debug)]
pub struct SiftPreaggRollupElideArgs<'a0> {
    pub _full: &'a0 SiftPreaggCubeDesc,
    pub ffirst: *const u32,
    pub fcells: *const SiftPartBuf,
    pub cd: *const SiftPreaggCubeDesc,
    pub first: *const u32,
    pub cells: *const SiftPartBuf,
    pub ng: u32,
    pub dist: *const SiftPartBuf,
    pub out: *mut SiftPartBuf,
    pub out_first: *mut u32,
}
pub unsafe fn sift_preagg_rollup_elide(
    SiftPreaggRollupElideArgs {
        _full,
        ffirst,
        fcells,
        cd,
        first,
        cells,
        ng,
        dist,
        out,
        out_first,
    }: SiftPreaggRollupElideArgs<'_>,
) -> bool {
    unsafe {
        let (Some(c), Some(fc_buf), Some(c_buf), Some(d_buf), Some(out_buf)) = (
            cd.as_ref(),
            fcells.as_ref(),
            cells.as_ref(),
            dist.as_ref(),
            out.as_mut(),
        ) else {
            return false;
        };
        if ffirst.is_null() || first.is_null() || out_first.is_null() {
            return false;
        }
        let ng_u = ng as usize;
        let csize = c.cell_size();
        let ndims = usize::from(c.ndims);
        let (ff, cf, of) = (
            sift_pg_base::guard::opt_slice(ffirst, ng_u + 1),
            sift_pg_base::guard::opt_slice(first, ng_u + 1),
            sift_pg_base::guard::opt_slice_mut(out_first, ng_u + 1),
        );
        let (fc_bytes, c_bytes, dist_bytes) = (
            part_buf_bytes(fc_buf),
            part_buf_bytes(c_buf),
            part_buf_bytes(d_buf),
        );
        *out_buf = SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let Some(scratch) = elide_rollup_cells(
            csize,
            ndims,
            c.refs_offset(),
            usize::from(c.nsketches) + c.cell_ndist(),
            ff,
            cf,
            fc_bytes,
            c_bytes,
            dist_bytes,
            of,
        ) else {
            return false;
        };
        if !part_buf_append(out_buf, &scratch) {
            part_buf_free(out_buf);
            return false;
        }
        true
    }
}
pub unsafe fn sift_preagg_rollup_fill(
    cd: *const SiftPreaggCubeDesc,
    full: *const u8,
    nfull: u32,
    stored: *const u8,
    nstored: u32,
    out: *mut u8,
) -> u32 {
    unsafe {
        let Some(c) = cd.as_ref() else {
            return u32::MAX;
        };
        let csize = c.cell_size();
        let (ndims, nf, ns) = (usize::from(c.ndims), nfull as usize, nstored as usize);
        let full_s = if nf == 0 || full.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(full, nf * csize)
        };
        let stored_s = if ns == 0 || stored.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(stored, ns * csize)
        };
        let out_cap = (nf + ns) * csize;
        if out_cap > 0 && out.is_null() {
            return u32::MAX;
        }
        let out_s = if out_cap == 0 {
            &mut [][..]
        } else {
            sift_pg_base::guard::opt_slice_mut(out, out_cap)
        };
        let idx = children_by_group(full_s, nf, csize, ndims);
        let (mut n, mut at, mut j) = (0usize, 0usize, 0usize);
        while at != nf || j != ns {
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
fn sec_gran_unpack(
    sec: &[u8],
    layout: u32,
    cd: &SiftPreaggCubeDesc,
    g: u32,
    cells: &mut SiftPartBuf,
    ncells: &mut u32,
) -> bool {
    unsafe {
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
        let csize = cd.cell_size();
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
                return part_buf_append(cells, &sec[src_start..src_start + count * csize]);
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
            return part_buf_append(cells, &unpacked);
        }
        let wire_start = (cd.cells_off as usize) + (pf0 as usize);
        let wire_len = (pf1 - pf0) as usize;
        let wire = &sec[wire_start..wire_start + wire_len];
        if layout == WIRE_SOA {
            return sift_preagg_soa_gran_unpack_into(
                cd,
                wire.as_ptr().cast(),
                wire_len as u64,
                cells,
                ncells,
            );
        }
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
        let mut unpacked = Vec::with_capacity((cnt as usize) * csize);
        for _ in 0..cnt {
            let Some(cell) = unpack_cell(cd, &mut sp) else {
                return false;
            };
            encode_aos_cell(cd, &cell, &mut unpacked);
        }
        if !sp.is_empty() || !part_buf_append(cells, &unpacked) {
            return false;
        }
        *ncells = cnt;
        true
    }
}
#[derive(Debug)]
pub struct SiftPreaggSecGranCellsArgs<'a0> {
    pub sec: *const u8,
    pub slen: u64,
    pub layout: u32,
    pub cubes: *const SiftPreaggCubeDesc,
    pub k: c_int,
    pub g: u32,
    pub cells: *mut SiftPartBuf,
    pub ncells_ref: &'a0 mut u32,
}
pub unsafe fn sift_preagg_sec_gran_cells(
    SiftPreaggSecGranCellsArgs {
        sec,
        slen,
        layout,
        cubes,
        k,
        g,
        cells,
        ncells_ref,
    }: SiftPreaggSecGranCellsArgs<'_>,
) -> bool {
    unsafe {
        if sec.is_null() || cubes.is_null() || cells.is_null() || k < 0 {
            return false;
        }
        let (sec_s, cubes_s, cells_buf) = (
            sift_pg_base::guard::opt_slice(sec, slen as usize),
            sift_pg_base::guard::opt_slice(cubes, (k.max(0) as usize) + 1),
            &mut *cells,
        );
        let cd = &cubes_s[k as usize];
        let csize = cd.cell_size();
        let base = cells_buf.len;
        if !sec_gran_unpack(sec_s, layout, cd, g, cells_buf, ncells_ref) {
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
        if !sec_gran_unpack(sec_s, layout, &cubes_s[0], g, &mut full, &mut nfull) {
            part_buf_free(&mut full);
            return false;
        }
        if nfull > 0 {
            let cap = ((nfull as usize) + (*ncells_ref as usize)) * csize;
            let mut filled = vec![0u8; cap];
            let stored_ptr = cells_buf.data.add(base as usize);
            let n = sift_preagg_rollup_fill(
                cd,
                full.data,
                nfull,
                stored_ptr,
                *ncells_ref,
                filled.as_mut_ptr(),
            );
            part_buf_free(&mut full);
            if n == u32::MAX {
                return false;
            }
            *ncells_ref = n;
            cells_buf.len = base;
            return part_buf_append(cells_buf, &filled[..(n as usize) * csize]);
        }
        part_buf_free(&mut full);
        true
    }
}
