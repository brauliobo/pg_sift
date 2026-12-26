//! Live Rust C-ABI cutover for `src/agg/group/rows.c` (replay, tuplesort, hold, free).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::{sift_host_alloc_huge, sift_host_realloc_huge, write_err_buf};
use crate::agg::exec::spill::group::sift_rs_group_reset_state;
use crate::agg::exec::spill::rows::{rows_unlock, stage_flush};
use crate::agg::exec::spill::rows_abi::*;
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_seek, sift_host_check_interrupts, sift_host_free,
};

unsafe fn head_read(mut p: *const u8, h: &mut RowHead) -> *const u8 {
    // SAFETY: p points into a valid serialized row record.
    unsafe {
        let header = *p;
        p = p.add(1);
        *h = RowHead {
            tag: header >> ROW_TAG_SHIFT,
            flags: header & ROW_FLAGS,
            scale: 0,
            typid: 0,
            typlen: 0,
            typbyval: false,
        };
        if h.tag == 0 {
            return p;
        }
        ptr::copy_nonoverlapping(p, (&raw mut h.scale).cast::<u8>(), 2);
        p = p.add(2);
        if (h.tag as i32) - 1 == (SVEC_DATUM as i32) {
            ptr::copy_nonoverlapping(p, (&raw mut h.typid).cast::<u8>(), 4);
            p = p.add(4);
            ptr::copy_nonoverlapping(p, (&raw mut h.typlen).cast::<u8>(), 2);
            p = p.add(2);
            h.typbyval = *p != 0;
            p = p.add(1);
        }
        p
    }
}

unsafe fn row_input(mut p: *const u8, inp: &mut RowInput) -> *const u8 {
    // SAFETY: p points into a valid serialized row record.
    unsafe {
        p = head_read(p, &mut inp.head);
        inp.len = 0;
        if (inp.head.flags & ROW_VALID) != 0 {
            let t = (inp.head.tag as i32) - 1;
            if t == (SVEC_STRVIEW as i32) || t == (SVEC_DATUM as i32) {
                ptr::copy_nonoverlapping(p, (&raw mut inp.len).cast::<u8>(), 4);
                p = p.add(4);
            } else {
                inp.len = vec_cell_size(t) as u32;
            }
        }
        inp.payload = p;
        p.add(inp.len as usize)
    }
}

fn slot_is(sl: &RowSlot, h: &RowHead) -> bool {
    h.tag == sl.tag
        && (h.tag == 0
            || (h.scale == sl.vec.scale
                && h.typid == sl.typid
                && h.typlen == sl.typlen
                && h.typbyval == sl.typbyval))
}

fn slot_begin(sl: &mut RowSlot, h: &RowHead) {
    sl.tag = h.tag;
    sl.typid = h.typid;
    sl.typlen = h.typlen;
    sl.typbyval = h.typbyval;
    sl.vec = SiftVec {
        data: sl.data.cast(),
        dense: true,
        vtype: (h.tag as i32) - 1,
        scale: h.scale,
        typid: h.typid,
        typlen: h.typlen,
        typbyval: h.typbyval,
        ..SiftVec::default()
    };
    sl.valid = [0; SIFT_VEC_WORDS];
    sl.nan = [0; SIFT_VEC_WORDS];
    sl.bytes.len = 0;
    sl.all_valid = true;
    sl.any_nan = false;
}

unsafe fn slot_add(sl: &mut RowSlot, r: u16, inp: &RowInput, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: sl.data and inp.payload are valid.
    unsafe {
        let flags = inp.head.flags;
        let p = inp.payload;
        let len = inp.len;
        let t = (sl.tag as i32) - 1;
        let width = vec_cell_size(t);
        if (flags & ROW_VALID) != 0 {
            sl.valid[(r >> 6) as usize] |= 1u64 << (r & 63);
            if t == (SVEC_STRVIEW as i32) {
                let s = &mut *sl.data.cast::<SiftStrView>().add(r as usize);
                ptr::write_bytes((s as *mut SiftStrView).cast::<u8>(), 0, 16);
                s.len = len;
                if len <= 12 {
                    ptr::copy_nonoverlapping(
                        p,
                        (s as *mut SiftStrView).cast::<u8>().add(4),
                        len as usize,
                    );
                } else {
                    ptr::copy_nonoverlapping(p, s.prefix.as_mut_ptr(), 4);
                    s.u = sl.bytes.len as u64;
                    let st = sift_r3_sp_hbytes_put(
                        (&raw mut sl.bytes).cast(),
                        p.cast(),
                        len as usize,
                        err,
                    );
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            } else if t == (SVEC_DATUM as i32) {
                let dst = sl.data.cast::<usize>().add(r as usize);
                if sl.typbyval {
                    ptr::copy_nonoverlapping(p, dst.cast::<u8>(), core::mem::size_of::<usize>());
                } else {
                    let st = sift_r3_rw_hbytes_align((&raw mut sl.bytes).cast(), err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    *dst = sl.bytes.len;
                    let st = sift_r3_sp_hbytes_put(
                        (&raw mut sl.bytes).cast(),
                        p.cast(),
                        len as usize,
                        err,
                    );
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            } else {
                ptr::copy_nonoverlapping(p, sl.data.add((r as usize) * width), width);
            }
        } else {
            sl.all_valid = false;
            ptr::write_bytes(sl.data.add((r as usize) * width), 0, width);
        }
        if (flags & ROW_NAN) != 0 {
            sl.nan[(r >> 6) as usize] |= 1u64 << (r & 63);
            sl.any_nan = true;
        }
        SiftStatus::Ok
    }
}

unsafe fn slot_end(sl: &mut RowSlot, n: u16) {
    // SAFETY: sl buffers are valid for n rows.
    unsafe {
        sl.vec.len = n;
        sl.vec.all_valid = sl.all_valid;
        sl.vec.valid = if sl.all_valid {
            ptr::null_mut()
        } else {
            sl.valid.as_mut_ptr()
        };
        sl.vec.nan = if sl.any_nan {
            sl.nan.as_ptr()
        } else {
            ptr::null()
        };
        for r in 0..n {
            if !vec_is_valid(&raw const sl.vec, r) {
                continue;
            }
            if sl.vec.vtype == (SVEC_STRVIEW as i32) {
                let sv = &mut *sl.vec.data.cast::<SiftStrView>().add(r as usize);
                if sv.len > 12 {
                    sv.u = sl.bytes.buf.add(sv.u as usize) as usize as u64;
                }
            } else if sl.vec.vtype == (SVEC_DATUM as i32) && !sl.vec.typbyval {
                let dp = sl.vec.data.cast::<usize>().add(r as usize);
                *dp = sl.bytes.buf.add(*dp) as usize;
            }
        }
    }
}

unsafe fn batch_run(g: *mut c_void, rs: *mut AggRows, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g and rs are valid.
    unsafe {
        if (*rs).n == 0 {
            return SiftStatus::Ok;
        }
        let spec: *const c_void = rd(g, G_SPEC);
        let nkeys: i32 = rd(spec, SPEC_NKEYS);
        for i in 0..(*rs).nslots {
            let sl = &mut *(*rs).slot.add(i as usize);
            let v = if sl.tag != 0 {
                slot_end(sl, (*rs).n);
                (&raw mut sl.vec).cast::<c_void>()
            } else {
                ptr::null_mut()
            };
            if i < nkeys {
                *(*rs).keyvec.add(i as usize) = v;
            } else {
                *(*rs).argvec.add((i - nkeys) as usize) = v;
            }
        }
        let st = sift_r3_rw_update_set(g, (*rs).set, (*rs).n, (*rs).keyvec, (*rs).argvec, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*rs).n = 0;
        SiftStatus::Ok
    }
}

unsafe fn batch_add(
    g: *mut c_void,
    rs: *mut AggRows,
    row: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g, rs, and row are valid.
    unsafe {
        let mut p = row.add(ROW_FIXED);
        let mut set: u16 = 0;
        ptr::copy_nonoverlapping(row.add(4), (&raw mut set).cast::<u8>(), 2);
        let mut same = (set as i32) == (*rs).set;
        for i in 0..(*rs).nslots {
            let inp = &mut *(*rs).input.add(i as usize);
            p = row_input(p, inp);
            same &= slot_is(&*(*rs).slot.add(i as usize), &inp.head);
        }
        let budget: u64 = rd(g, G_BUDGET);
        let replay_cap = if budget == u64::MAX {
            256 * 1024
        } else {
            (budget / 4).clamp(16 * 1024, 256 * 1024)
        };
        if (*rs).n > 0
            && ((*rs).n as usize == SIFT_VEC_LEN
                || (*rs).batch_bytes + len as u64 > replay_cap
                || !same)
        {
            let st = batch_run(g, rs, err);
            if st != SiftStatus::Ok {
                return st;
            }
            (*rs).batch_bytes = 0;
        }
        if (*rs).n == 0 {
            (*rs).set = set as i32;
            for i in 0..(*rs).nslots {
                slot_begin(
                    &mut *(*rs).slot.add(i as usize),
                    &(*(*rs).input.add(i as usize)).head,
                );
            }
        }
        for i in 0..(*rs).nslots {
            let inp = &*(*rs).input.add(i as usize);
            if inp.head.tag != 0 {
                let st = slot_add(&mut *(*rs).slot.add(i as usize), (*rs).n, inp, err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
        }
        (*rs).n += 1;
        (*rs).batch_bytes += len as u64;
        SiftStatus::Ok
    }
}

unsafe fn rewind_and_walk_recs(
    rs: *mut AggRows,
    f: *mut c_void,
    err: *mut SiftErrBuf,
    mut on_rec: impl FnMut(*mut u8, u32) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: caller guarantees `rs`, `f`, and `err` are valid.
    unsafe {
        let st = sift_host_buffile_seek(f.cast(), 0, 0, 0, err);
        if st != SiftStatus::Ok {
            return st;
        }
        loop {
            let (mut got, mut len) = (false, 0u32);
            let st = sift_r3_rw_buffile_read_rec(
                f,
                (&raw mut (*rs).in_buf).cast(),
                &mut got,
                &mut len,
                err,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            if !got {
                break;
            }
            let st = on_rec((*rs).in_buf.buf, len);
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

unsafe fn file_replay(
    g: *mut c_void,
    rs: *mut AggRows,
    f: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g, rs, and f are valid.
    unsafe {
        let st = rewind_and_walk_recs(rs, f, err, |buf, len| {
            let st = batch_add(g, rs, buf, len, err);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_host_check_interrupts(err)
        });
        if st != SiftStatus::Ok {
            return st;
        }
        let st = batch_run(g, rs, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*rs).batch_bytes = 0;
        SiftStatus::Ok
    }
}

unsafe fn row_sort_begin(
    g: *mut c_void,
    rs: *mut AggRows,
    f: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g, rs, and f are valid.
    unsafe {
        let work_kb = (rd::<u64>(g, G_BUDGET) / 1024).max(64) as c_int;
        let mut sort: *mut c_void = ptr::null_mut();
        let st = sift_r3_rw_sort_begin((*rs).cx, work_kb, &mut sort, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*rs).sort = sort;
        let mut ord: u64 = 0;
        let st = rewind_and_walk_recs(rs, f, err, |buf, len| {
            let mut hash: u64 = 0;
            ptr::copy_nonoverlapping(buf.add(ROW_HASH), (&raw mut hash).cast::<u8>(), 8);
            let header = [hash.to_be(), ord.to_be()];
            ord += 1;
            let rec = &raw mut (*rs).rec;
            (*rec).len = 0;
            let st = sift_r3_sp_hbytes_room_zero(rec.cast(), 4, err);
            if st != SiftStatus::Ok {
                return st;
            }
            (*rec).len = 4;
            let st = sift_r3_sp_hbytes_put(rec.cast(), header.as_ptr().cast(), 16, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = sift_r3_sp_hbytes_put(rec.cast(), buf.cast(), len as usize, err);
            if st != SiftStatus::Ok {
                return st;
            }
            if (*rec).len > MAX_ALLOC_SIZE {
                let msg = format!("a spilled row of {} bytes is over 1 GB", (*rec).len);
                write_err_buf(
                    err,
                    SiftStatus::ErrLimit,
                    &msg,
                    None,
                    Some("Use shorter or fewer key and value columns."),
                );
                return SiftStatus::ErrLimit;
            }
            let st = sift_r3_rw_sort_put_bytea((*rs).sort, (*rec).buf, (*rec).len as u32, err);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_host_check_interrupts(err)
        });
        if st != SiftStatus::Ok {
            return st;
        }
        sift_r3_rw_sort_perform((*rs).sort, err)
    }
}

unsafe fn row_sort_replay(g: *mut c_void, rs: *mut AggRows, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g and rs are valid.
    unsafe {
        let mut row = (*rs).next_sorted;
        if row.is_null() {
            let st = sift_r3_rw_sort_get_bytea((*rs).sort, &mut row, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if row.is_null() {
            return SiftStatus::Ok;
        }
        let mut hash: u64 = 0;
        ptr::copy_nonoverlapping(row, (&raw mut hash).cast::<u8>(), 8);
        loop {
            let mut len: u32 = 0;
            ptr::copy_nonoverlapping(row.add(SORT_HEAD), (&raw mut len).cast::<u8>(), 4);
            let st = batch_add(g, rs, row.add(SORT_HEAD), len, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = sift_host_check_interrupts(err);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = sift_r3_rw_sort_get_bytea((*rs).sort, &mut row, err);
            if st != SiftStatus::Ok {
                return st;
            }
            if row.is_null() {
                break;
            }
            let mut nh: u64 = 0;
            ptr::copy_nonoverlapping(row, (&raw mut nh).cast::<u8>(), 8);
            if nh != hash {
                break;
            }
        }
        (*rs).next_sorted = row;
        let st = batch_run(g, rs, err);
        if st != SiftStatus::Ok {
            return st;
        }
        (*rs).batch_bytes = 0;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_rows_sorting(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let rs: *const AggRows = rd(g, G_ROWS);
        !rs.is_null() && !(*rs).sort.is_null()
    }
}

unsafe fn pending_push(rs: *mut AggRows, file: RowFile, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: rs is valid.
    unsafe {
        if (*rs).npending == (*rs).cap {
            let new_cap = ((*rs).cap * 2).max(32);
            let bytes = (new_cap as usize) * core::mem::size_of::<RowFile>();
            let np = if (*rs).pending.is_null() {
                sift_host_alloc_huge((*rs).cx.cast(), bytes, 0, false, err)
            } else {
                sift_host_realloc_huge((*rs).pending.cast(), bytes, err)
            };
            if np.is_null() {
                return SiftStatus::ErrOom;
            }
            (*rs).cap = new_cap;
            (*rs).pending = np.cast();
        }
        *(*rs).pending.add((*rs).npending as usize) = file;
        (*rs).npending += 1;
        SiftStatus::Ok
    }
}

unsafe fn out_seal(rs: *mut AggRows, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: rs is valid.
    unsafe {
        let mut input_rows = (*rs).input_rows;
        if input_rows == 0 {
            for p in 0..(*rs).nparts as usize {
                input_rows += (*rs).out[p].rows;
            }
        }
        for p in (0..(*rs).nparts as usize).rev() {
            if !(*rs).out[p].file.is_null() {
                let mut file = (*rs).out[p];
                let st = stage_flush(rs, p, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                sift_host_free((*rs).stage[p].cast());
                (*rs).stage[p] = ptr::null_mut();
                file.level = (*rs).level + 1;
                file.sort = file.level >= ROW_MAX_LEVEL || file.rows >= input_rows - input_rows / 4;
                let st = pending_push(rs, file, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                (*rs).out[p] = RowFile::default();
            }
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_drain(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let rs: *mut AggRows = rd(g, G_ROWS);
        if !rd::<bool>(g, G_SPILLED) || rs.is_null() {
            return SiftStatus::Ok;
        }
        let st = out_seal(rs, err);
        if st != SiftStatus::Ok {
            return st;
        }
        while (*rs).npending > 0 {
            (*rs).npending -= 1;
            let f = (*(*rs).pending.add((*rs).npending as usize)).file;
            let st = file_replay(g, rs, f, err);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_host_buffile_close(f.cast());
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `out_more`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_rs_group_rows_replay(
    g: *mut c_void,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let rs: *mut AggRows = rd(g, G_ROWS);
        if rs.is_null() {
            *out_more = false;
            return SiftStatus::Ok;
        }
        let st = out_seal(rs, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if !(*rs).sort.is_null() && (*rs).next_sorted.is_null() {
            let st = sift_r3_rw_sort_end((*rs).sort, err);
            if st != SiftStatus::Ok {
                return st;
            }
            (*rs).sort = ptr::null_mut();
        }
        if (*rs).sort.is_null() && (*rs).npending == 0 {
            *out_more = false;
            return SiftStatus::Ok;
        }
        let old = crate::agg::exec::common::sift_r3_mcxt_switch(rd::<*mut c_void>(g, G_CX).cast());
        let st = (|| {
            let st = sift_rs_group_reset_state(g, AGG_RESET_RECYCLE as i32, err);
            if st != SiftStatus::Ok {
                return st;
            }
            rows_unlock(g);
            if (*rs).sort.is_null() {
                (*rs).npending -= 1;
                let next = *(*rs).pending.add((*rs).npending as usize);
                (*rs).level = next.level;
                (*rs).input_rows = next.rows;
                let st = if next.sort {
                    row_sort_begin(g, rs, next.file, err)
                } else {
                    file_replay(g, rs, next.file, err)
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                sift_host_buffile_close(next.file.cast());
            }
            if !(*rs).sort.is_null() {
                let st = row_sort_replay(g, rs, err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            sift_r3_rw_group_finish(g, err)
        })();
        crate::agg::exec::common::sift_r3_mcxt_switch(old);
        if st != SiftStatus::Ok {
            return st;
        }
        *out_more = true;
        SiftStatus::Ok
    }
}

unsafe fn rows_deferred(rs: *const AggRows) -> bool {
    // SAFETY: rs is valid.
    unsafe {
        for p in 0..(*rs).nparts as usize {
            if !(*rs).out[p].file.is_null() {
                return true;
            }
        }
        (*rs).npending > 0 || !(*rs).sort.is_null()
    }
}

/// # Safety
/// `g`, `values`, `isnull`, `out_held`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_hold(
    g: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    out_held: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let rs: *mut AggRows = rd(g, G_ROWS);
        if rs.is_null() {
            *out_held = false;
            return SiftStatus::Ok;
        }
        if (*rs).hold == 0 {
            let may_raise = rd::<bool>(g, G_MAY_OVERFLOW) || rd::<bool>(g, G_MERGE_RAISES);
            let need = (!rd::<*const c_void>(g, G_GEN).is_null() || may_raise) && rows_deferred(rs);
            (*rs).hold = if need { 1 } else { -1 };
            if (*rs).hold > 0 {
                let mut slot: *mut c_void = ptr::null_mut();
                let st = sift_r3_rw_hold_groups(
                    g,
                    (*rs).cx,
                    (&raw mut (*rs).held).cast(),
                    &mut slot,
                    values,
                    isnull,
                    err,
                );
                if st != SiftStatus::Ok {
                    return st;
                }
                (*rs).held_slot = slot;
            }
        }
        *out_held = (*rs).hold > 0;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `values`, `isnull`, `out_got`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_held_next(
    g: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    out_got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let rs: *mut AggRows = rd(g, G_ROWS);
        sift_r3_rw_held_next(
            (&raw mut (*rs).held).cast(),
            (*rs).held_slot,
            values,
            isnull,
            out_got,
            err,
        )
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_free(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let rs: *mut AggRows = rd(g, G_ROWS);
        if rs.is_null() {
            return SiftStatus::Ok;
        }
        for p in 0..(*rs).nparts as usize {
            if !(*rs).out[p].file.is_null() {
                sift_host_buffile_close((*rs).out[p].file.cast());
            }
        }
        for i in 0..(*rs).npending as usize {
            sift_host_buffile_close((*(*rs).pending.add(i)).file.cast());
        }
        if !(*rs).sort.is_null() {
            let st = sift_r3_rw_sort_end((*rs).sort, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let st =
            sift_r3_rw_free_resources((*rs).held_slot, (&raw mut (*rs).held).cast(), (*rs).cx, err);
        if st != SiftStatus::Ok {
            return st;
        }
        wr::<*mut c_void>(g, G_ROWS, ptr::null_mut());
        SiftStatus::Ok
    }
}
