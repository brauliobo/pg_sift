use crate::abi::sift_types::CSiftCell;
use crate::f2::storage::abi::base::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_GRANULE_ROWS};
use crate::f2::storage::abi::consts::SIFT_L0_COMPACT_HDR;
use crate::f2::storage::abi::structs::{CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::build::bl::l0_batch_bytes;
use crate::f2::storage::common::corrupt_err;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_BOUND_BYTES;
pub use sift_f2_l0::batch_wire::{
    BatchHeader, CELL_BYTES_MAX, CELL_NULL, CELL_TAGGED, CELL_VALUE, CELL_VALUE_TAGGED, cell_state_of, count_top_cols,
    get_varint, put_varint, rb_is_child, skip_cell_wire, take_slice, unzigzag, zigzag,
};
use sift_pg_base::pg::frame::pg_result;
#[inline]
unsafe fn sift_f2d_row_key(
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cells: *const CSiftCell,
    tid: u64,
    key_out: *mut u8,
) {
    unsafe { crate::f2::storage::build::hooks::sift_f2d_row_key(spec, cells.cast(), tid, key_out) };
}
use crate::f2::storage::build::granule_hooks::{
    sift_f2d_l0_decode_granule_batch_try, sift_f2d_l0_granule_batch_tids_try,
};
use crate::f2::storage::build::hooks::sift_f2d_rowbuf_add_try;
use crate::f2::storage::root::stor::sift_f2d_phase_stage_decode;
fn get_cell(data: &[u8], pos: &mut usize, kind: i32, state: u8) -> Result<CSiftCell, sift_host::SiftError> {
    if state > CELL_VALUE_TAGGED {
        return Err(corrupt_err(format!("sift: a compact slab batch holds a cell of state {state}")));
    }
    let mut c = CSiftCell { isnull: state == CELL_NULL || state == CELL_TAGGED, ..CSiftCell::default() };
    if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
        c.tag = take_slice(data, pos, 1)?[0];
        let len = get_varint(data, pos)?;
        if len > 0 {
            let sl = take_slice(data, pos, (len - 1) as usize)?;
            c.xp = sl.as_ptr().cast::<c_char>();
            c.xplen = (len - 1) as u32;
        }
    }
    if c.isnull {
        return Ok(c);
    }
    if kind == (SIFT_CELL_INT as i32) {
        c.i = unzigzag(get_varint(data, pos)?);
    } else if kind == (SIFT_CELL_F8 as i32) {
        let b = take_slice(data, pos, 8)?;
        c.f = f64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    } else {
        let len = get_varint(data, pos)? as usize;
        let sl = take_slice(data, pos, len)?;
        c.s = sl.as_ptr().cast::<c_char>();
        c.slen = len as u32;
    }
    Ok(c)
}
#[inline]
fn skip_cell(data: &[u8], pos: &mut usize, kind: i32, state: u8) -> Result<(), sift_host::SiftError> {
    skip_cell_wire(data, pos, kind, SIFT_CELL_INT as i32, SIFT_CELL_F8 as i32, state)
}
fn check_batch_compact(b: *const u8) -> Result<(bool, u16, u32, u32, u32), sift_host::SiftError> {
    let head = BatchHeader::read(unsafe { l0_batch_bytes(b.cast()) })?;
    Ok((head.compact, head.nrows, head.bytes, head.xmin, head.cmin))
}
fn read_compact_tid(data: &[u8], pos: &mut usize, tid: &mut u64, first: bool) -> Result<(), sift_host::SiftError> {
    if first {
        if data.len() - *pos < 8 {
            return Err(corrupt_err("sift: a compact slab batch ends inside an address"));
        }
        let b = &data[*pos..*pos + 8];
        *tid = u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        *pos += 8;
    } else {
        *tid = tid.wrapping_add(unzigzag(get_varint(data, pos)?) as u64);
    }
    Ok(())
}
pub unsafe fn sift_rs_l0_decode_batch_cols(
    rel: *mut HostRel,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    b: *const u8,
    want: u64,
    want_cols: *const bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (compact, nrows, bytes, xmin, cmin) = check_batch_compact(b)?;
        if !compact {
            sift_f2d_l0_decode_granule_batch_try(rel, rb, spec, b, want, want_cols)?;
            return Ok(());
        }
        let data = sift_pg_base::guard::opt_slice(b.add(SIFT_L0_COMPACT_HDR), (bytes as usize) - SIFT_L0_COMPACT_HDR);
        if want != 0 && nrows == 1 && data.len() >= 8 {
            let t0 = u64::from_ne_bytes([data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7]]);
            if t0 != want {
                return Ok(());
            }
        }
        let rbr = &*rb.cast::<CSiftRowBuf>();
        let ncols = rbr.ncols as usize;
        let parent = opt_slice(rbr.parent, ncols);
        let ngroups = usize::try_from(rbr.ngroups).unwrap_or(0);
        let (kinds, groups, child_off, children, estart) =
            (rbr.kinds, rbr.groups, rbr.child_off, rbr.children, rbr.estart);
        let masklen = (2 * count_top_cols(parent, ncols)).div_ceil(8);
        let mut pos = 0usize;
        let mut tid = 0u64;
        let mut cells = vec![CSiftCell::default(); ncols.max(1)];
        let mut elem_vecs: Vec<Vec<CSiftCell>> = (0..ncols.max(1)).map(|_| Vec::new()).collect();
        let mut elem_ptrs: Vec<*const CSiftCell> = vec![ptr::null(); ncols.max(1)];
        let mut key = [0u8; SIFT_BOUND_BYTES];
        for r in 0..usize::from(nrows) {
            read_compact_tid(data, &mut pos, &mut tid, r == 0)?;
            if data.len() - pos < masklen {
                return Err(corrupt_err("sift: a compact slab batch ends inside its null bits"));
            }
            let mask = &data[pos..pos + masklen];
            pos += masklen;
            cells.fill(CSiftCell::default());
            elem_ptrs.fill(ptr::null());
            let mut k = 0usize;
            for (c, cell_slot) in cells.iter_mut().enumerate().take(ncols) {
                if rb_is_child(parent, c) {
                    continue;
                }
                let st = (mask[(2 * k) / 8] >> ((2 * k) % 8)) & 3;
                let need = want_cols.is_null()
                    || *want_cols.add(c)
                    || (ngroups > 0 && !estart.is_null() && !(*estart.add(c)).is_null());
                let ck = *kinds.add(c);
                if need {
                    *cell_slot = get_cell(data, &mut pos, ck, st)?;
                } else {
                    skip_cell(data, &mut pos, ck, st)?;
                    cell_slot.isnull = true;
                }
                k += 1;
            }
            for gi in 0..ngroups {
                let g = (*groups.add(gi)) as usize;
                let need_grp = want_cols.is_null() || *want_cols.add(g);
                let cnt = if cells[g].isnull { 0 } else { cells[g].i as u32 } as usize;
                let co0 = (*child_off.add(gi)) as usize;
                let co1 = (*child_off.add(gi + 1)) as usize;
                for ci in co0..co1 {
                    let c = (*children.add(ci)) as usize;
                    if cnt > data.len() - pos {
                        return Err(corrupt_err(format!(
                            "sift: a compact slab batch holds {cnt} elements in {} bytes",
                            data.len() - pos
                        )));
                    }
                    let ck = *kinds.add(c);
                    if !need_grp {
                        for _ in 0..cnt {
                            let state = take_slice(data, &mut pos, 1)?[0];
                            skip_cell(data, &mut pos, ck, state)?;
                        }
                        continue;
                    }
                    elem_vecs[c].clear();
                    elem_vecs[c].reserve(cnt);
                    for _ in 0..cnt {
                        let state = take_slice(data, &mut pos, 1)?[0];
                        elem_vecs[c].push(get_cell(data, &mut pos, ck, state)?);
                    }
                    elem_ptrs[c] = elem_vecs[c].as_ptr();
                }
                if !need_grp {
                    cells[g] = CSiftCell { isnull: true, ..CSiftCell::default() };
                }
            }
            if want == 0 || tid == want {
                key.fill(0);
                if want_cols.is_null() {
                    sift_f2d_row_key(spec, cells.as_ptr(), tid, key.as_mut_ptr());
                }
                sift_f2d_rowbuf_add_try(
                    rb,
                    tid,
                    xmin,
                    cmin,
                    key.as_ptr(),
                    cells.as_ptr().cast(),
                    elem_ptrs.as_ptr().cast(),
                )?;
            }
            if want != 0 && tid == want {
                break;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_l0_batch_tids(p_0: *mut c_void, p_1: *const u8, p_2: *const c_void, p_3: *mut u64) {
    unsafe { pg_result(p_0.cast(), || sift_rs_l0_batch_tids(p_0.cast(), p_1, p_2.cast(), p_3)) };
}
pub unsafe fn sift_rs_l0_batch_tids(
    rel: *mut HostRel,
    b: *const u8,
    spec: *const CSiftPartSpec,
    tids: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2d_phase_stage_decode(0);
        let (compact, nrows, bytes, _, _) = check_batch_compact(b)?;
        if usize::from(nrows) > SIFT_GRANULE_ROWS {
            return Err(corrupt_err(format!("sift: invalid slab batch of {nrows} rows")));
        }
        if !compact {
            sift_f2d_l0_granule_batch_tids_try(rel, b, tids)?;
            return Ok(());
        }
        let data = sift_pg_base::guard::opt_slice(b.add(SIFT_L0_COMPACT_HDR), (bytes as usize) - SIFT_L0_COMPACT_HDR);
        let sp = &*spec.cast::<CSiftPartSpec>();
        let ncols = sp.ncols as usize;
        let kinds = opt_slice(sp.kinds, ncols);
        let parent = opt_slice(sp.parent, if nrows > 1 { ncols } else { 0 });
        let ntop = count_top_cols(parent, ncols);
        let masklen = (2 * ntop).div_ceil(8);
        let (mut pos, mut tid) = (0usize, 0u64);
        let mut nonempty = vec![false; ncols.max(1)];
        let mut child_pairs: Vec<u32> = Vec::new();
        for r in 0..usize::from(nrows) {
            read_compact_tid(data, &mut pos, &mut tid, r == 0)?;
            *tids.add(r) = tid;
            if r + 1 < usize::from(nrows) {
                sift_f2d_phase_stage_decode(1);
                let mask = take_slice(data, &mut pos, masklen)?;
                let mut len_pos = pos;
                nonempty[..ncols].fill(false);
                let mut k = 0usize;
                for (c, ne_slot) in nonempty.iter_mut().enumerate().take(ncols) {
                    if rb_is_child(parent, c) {
                        continue;
                    }
                    let st = (mask[k / 4] >> (2 * (k % 4))) & 3;
                    let cell = get_cell(data, &mut pos, kinds[c], st)?;
                    if c <= usize::from(i16::MAX as u16) && cell.i != 0 {
                        *ne_slot = true;
                    }
                    k += 1;
                }
                if parent.is_empty() {
                    continue;
                }
                sift_f2d_phase_stage_decode(2);
                child_pairs.clear();
                for (c, &g) in parent.iter().enumerate() {
                    if g < 0 || !nonempty[g as usize] {
                        continue;
                    }
                    child_pairs.push(((g as u32) << 16) | (c as u32));
                }
                child_pairs.sort_unstable();
                let (mut ci, mut lk) = (0usize, 0usize);
                for c in 0..ncols {
                    if ci >= child_pairs.len() {
                        break;
                    }
                    if rb_is_child(parent, c) {
                        continue;
                    }
                    let st = (mask[lk / 4] >> (2 * (lk % 4))) & 3;
                    let cell = get_cell(data, &mut len_pos, kinds[c], st)?;
                    lk += 1;
                    for &cp in child_pairs[ci..].iter().take_while(|&&cp| (cp >> 16) == (c as u32)) {
                        let col = (cp & 0xFFFF) as usize;
                        ci += 1;
                        let ck = kinds[col];
                        for _ in 0..(cell.i as u32) {
                            let state = take_slice(data, &mut pos, 1)?[0];
                            let _ = get_cell(data, &mut pos, ck, state)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_l0_batch_tid_bounds(
    rel: *mut HostRel,
    b: *const u8,
    spec: *const sift_abi::handles::SiftAggSpec,
    tid_min: &mut u64,
    tid_max: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2d_phase_stage_decode(3);
        let mut tids = [0u64; SIFT_GRANULE_ROWS];
        sift_rs_l0_batch_tids(rel, b, spec.cast(), tids.as_mut_ptr())?;
        let nrows = usize::from(ptr::read_unaligned(b.cast::<u16>()));
        let (mut lo, mut hi) = (*tid_min, *tid_max);
        for &t in &tids[..nrows] {
            lo = lo.min(t);
            hi = hi.max(t);
        }
        *tid_min = lo;
        *tid_max = hi;
        Ok(())
    }
}
