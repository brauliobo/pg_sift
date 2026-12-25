//! Live C-ABI cutover replacing `src/col/f2/build/stage_cursor.c`.

mod io;
#[path = "../stage_cursor_exports.rs"]
pub mod stage_cursor_exports;
use self::io::{cursor_cmp_col, load_chunk};
pub(crate) use self::io::{
    stage_cursor_close_impl, stage_cursor_emit_impl, stage_cursor_open_impl,
};
#[allow(unused_imports)]
pub use stage_cursor_exports::*;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_buffile_read_exact, sift_host_buffile_seek, sift_host_realloc,
    sift_host_stringinfo_reset,
};
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::flip7_core_root::range::{
    SiftBound, sift_bound_clear, sift_bound_pack, sift_bound_push_key_i64,
    sift_bound_push_key_null, sift_bound_push_tid,
};
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::{
    CStageScratchSlab, CStageSlice, CStageSliceCursorExt, CStageSliceHdr, SIFT_KEY_DESC,
    SIFT_KEY_NULLS_FIRST, STAGE_CHUNK_ALL_FROZEN, STAGE_COL_ALL_NULL, STAGE_COL_ALL_VALID,
    STAGE_COL_EMPTY, STAGE_COL_EMPTY_GROUP, STAGE_COL_HAS_TAG, STAGE_COL_HAS_XPAY, STAGE_ENC_CONST,
    STAGE_ENC_U8, STAGE_ENC_U16, STAGE_ENC_U32, STAGE_SLICE_MAGIC, STAT_BUF_FILE_SEEKS,
    STAT_CHUNKS_DECODED, STAT_VAL_PAYLOAD_DECODED, sift_r3_st_buffile_close_try,
    sift_r3_st_buffile_read_try, sift_r3_st_chunk_cx, sift_r3_st_in_validation,
    sift_r3_st_rowbuf_add_try, sift_r3_st_sb_enlarge_try, sift_r3_st_stats_add,
    sift_r3_stage_buffile_tell, spec_int_keys,
};
use crate::r3_f2_gp_ffi::build_ffi::{CStageColView, CStageSliceCursor};
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CC_ALG_NONE, SIFT_CELL_F8, SIFT_CELL_INT, sift_colz_decompress, sift_r3_mcxt_current,
    sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CCell, CPartSpec, CRowBuf, FROZEN_TRANSACTION_ID, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS,
    sift_r3_rb_repalloc_huge,
};
use crate::r3_f2_gp_ffi::stage_slice_ffi::{CStageChunkHdr, CStageDel};
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, maxalign, scope_alloc, scope_alloc_huge, scope_free, status_from_eb,
};

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

pub(crate) fn stage_chunk_scratch_impl(
    spec: &CPartSpec,
    nrows: u32,
    ndels: u32,
    raw_len: u32,
) -> usize {
    let nc = spec.ncols as usize;
    let nr = nrows as usize;
    let nd = ndels as usize;
    maxalign(nc * core::mem::size_of::<CStageColView>())
        + maxalign(nr * SIFT_BOUND_BYTES)
        + maxalign(nr * 8)
        + maxalign(nr * 4) * 2
        + maxalign(nd * core::mem::size_of::<CStageDel>())
        + nc * (maxalign((nr + 1) * 4) + maxalign(nr * 24) + 64)
        + if !spec.parent.is_null() {
            (raw_len as usize) * 2
        } else {
            0
        }
        + 512
}

pub(crate) unsafe fn stage_group_parents_impl(
    cx: *mut c_void,
    spec: &CPartSpec,
) -> Result<*mut bool, SiftError> {
    // SAFETY: `cx` is a valid MemoryContext and `spec` is valid.
    unsafe {
        let p = crate::r3_f2_gp_ffi::mcxt_alloc(cx, spec.ncols.max(1) as usize, true)?;
        let is_grp = p.cast::<bool>();
        if !spec.parent.is_null() {
            for j in 0..spec.ncols as usize {
                let par = *spec.parent.add(j);
                if par >= 0 {
                    *is_grp.add(par as usize) = true;
                }
            }
        }
        Ok(is_grp)
    }
}

unsafe fn cursor_free_ovf(cur: &mut CStageSliceCursor) {
    // SAFETY: `cur.scratch_ovf` is null or a valid chain of `CStageScratchSlab`.
    unsafe {
        let mut slab = cur.scratch_ovf.cast::<CStageScratchSlab>();
        while !slab.is_null() {
            let next = (*slab).next;
            scope_free(slab.cast());
            slab = next;
        }
        cur.scratch_ovf = ptr::null_mut();
        cur.scratch_ovf_bytes = 0;
    }
}

unsafe fn cursor_arena_alloc(
    cur: &mut CStageSliceCursor,
    bytes: usize,
) -> Result<*mut u8, SiftError> {
    // SAFETY: `cur` is a valid `StageSliceCursor`.
    unsafe {
        let need = maxalign(bytes);
        if cur.scratch_used + need <= cur.scratch_cap {
            let p = cur.scratch_buf.cast::<u8>().add(cur.scratch_used);
            cur.scratch_used += need;
            return Ok(p);
        }
        let ovf = cur.scratch_ovf.cast::<CStageScratchSlab>();
        if ovf.is_null() || (*ovf).used + need > (*ovf).cap {
            let slab_cap = need.max(65536).max(cur.scratch_cap / 2);
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(sift_r3_st_chunk_cx(
                (cur as *const CStageSliceCursor).cast(),
            ));
            let alloc_res = scope_alloc_huge(core::mem::size_of::<CStageScratchSlab>() + slab_cap);
            sift_r3_mcxt_switch(old);
            let slab = alloc_res?.cast::<CStageScratchSlab>();
            (*slab).next = ovf;
            (*slab).cap = slab_cap;
            (*slab).used = 0;
            cur.scratch_ovf = slab.cast();
        }
        let slab = cur.scratch_ovf.cast::<CStageScratchSlab>();
        let p = slab
            .cast::<u8>()
            .add(core::mem::size_of::<CStageScratchSlab>() + (*slab).used);
        (*slab).used += need;
        cur.scratch_ovf_bytes += need;
        Ok(p)
    }
}

unsafe fn cursor_seek(cur: &mut CStageSliceCursor) -> Result<(), SiftError> {
    // SAFETY: `cur.spill_file` is a valid `BufFile`.
    unsafe {
        if cur.owns_file {
            return Ok(());
        }
        sift_r3_st_stats_add(STAT_BUF_FILE_SEEKS, 1);
        buffile_seek_checked(
            cur.spill_file,
            cur.next_fileno,
            cur.next_offset,
            "sift: staged build spill seek failed",
        )
    }
}

pub(crate) unsafe fn buffile_seek_checked(
    file: *mut c_void,
    fileno: c_int,
    offset: i64,
    _err_msg: &str,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: seeks BufFile inside `SIFT_HOST_TRY`.
        unsafe { sift_host_buffile_seek(file.cast(), fileno, offset, 0, eb) }
    })?;
    Ok(())
}

unsafe fn cursor_read_spill(
    cur: &mut CStageSliceCursor,
    dst: *mut u8,
    mut n: usize,
) -> Result<(), SiftError> {
    // SAFETY: `dst` has `n` writable bytes.
    unsafe {
        let mut out = dst;
        while n > 0 {
            let avail = (cur.io_len - cur.io_pos) as usize;
            if avail > 0 {
                let take = n.min(avail);
                ptr::copy_nonoverlapping(
                    cur.io_buf.cast::<u8>().add(cur.io_pos as usize),
                    out,
                    take,
                );
                cur.io_pos += take as u32;
                out = out.add(take);
                n -= take;
            } else if cur.io_buf.is_null() || n >= cur.io_cap as usize {
                cursor_seek(cur)?;
                crate::guard::host_try(|eb| {
                    sift_host_buffile_read_exact(cur.spill_file.cast(), out.cast(), n, eb)
                })?;
                if !cur.owns_file {
                    crate::guard::host_try(|eb| {
                        sift_r3_stage_buffile_tell(
                            cur.spill_file,
                            &mut cur.next_fileno,
                            &mut cur.next_offset,
                            eb,
                        )
                    })?;
                }
                return Ok(());
            } else {
                cursor_seek(cur)?;
                let mut got = 0usize;
                crate::guard::host_try(|eb| {
                    sift_r3_st_buffile_read_try(
                        cur.spill_file,
                        cur.io_buf.cast(),
                        cur.io_cap as usize,
                        &mut got,
                        eb,
                    )
                })?;
                if !cur.owns_file {
                    crate::guard::host_try(|eb| {
                        sift_r3_stage_buffile_tell(
                            cur.spill_file,
                            &mut cur.next_fileno,
                            &mut cur.next_offset,
                            eb,
                        )
                    })?;
                }
                if got == 0 {
                    return Err(corrupt_err("sift: staged build spill truncated"));
                }
                cur.io_pos = 0;
                cur.io_len = got as u32;
            }
        }
        Ok(())
    }
}

#[inline]
unsafe fn take_bytes(p: &mut *const u8, end: *const u8, n: usize) -> Result<*const u8, SiftError> {
    // SAFETY: `*p <= end` within the same decoded chunk buffer.
    unsafe {
        let rem = end.offset_from(*p);
        if rem < 0 || (rem as usize) < n {
            return Err(corrupt_err("sift: staged build chunk truncated"));
        }
        let res = *p;
        *p = res.add(n);
        Ok(res)
    }
}

#[inline]
unsafe fn read_bytes(
    p: &mut *const u8,
    end: *const u8,
    dst: *mut u8,
    n: usize,
) -> Result<(), SiftError> {
    // SAFETY: `dst` has `n` writable bytes.
    unsafe {
        let src = take_bytes(p, end, n)?;
        ptr::copy_nonoverlapping(src, dst, n);
        Ok(())
    }
}

#[inline]
unsafe fn cursor_set_key_prefix(cur: &mut CStageSliceCursor) {
    // SAFETY: `cur.keys` has `cur.row` in bounds.
    unsafe {
        let k = (*cur.keys.add(cur.row as usize)).as_ptr();
        let hi = u64::from_be_bytes(*k.cast::<[u8; 8]>());
        let lo = u64::from_be_bytes(*k.add(8).cast::<[u8; 8]>());
        cur.key_hi = hi;
        cur.key_lo = lo;
    }
}

unsafe fn decode_compact_ints(
    cur: &mut CStageSliceCursor,
    nvals: u32,
    p: &mut *const u8,
    end: *const u8,
) -> Result<*mut i64, SiftError> {
    // SAFETY: `p..end` is a valid encoded chunk range.
    unsafe {
        let nv = nvals as usize;
        let iv = cursor_arena_alloc(cur, nv * 8)?.cast::<i64>();
        let mut enc = 0u8;
        read_bytes(p, end, &mut enc, 1)?;
        if enc == STAGE_ENC_CONST {
            let mut v = 0i64;
            read_bytes(p, end, (&mut v as *mut i64).cast(), 8)?;
            for i in 0..nv {
                *iv.add(i) = v;
            }
        } else if matches!(enc, STAGE_ENC_U8 | STAGE_ENC_U16 | STAGE_ENC_U32) {
            let mut base = 0i64;
            read_bytes(p, end, (&mut base as *mut i64).cast(), 8)?;
            let width = match enc {
                STAGE_ENC_U8 => 1usize,
                STAGE_ENC_U16 => 2,
                _ => 4,
            };
            let raw = take_bytes(p, end, nv * width)?;
            let b = base as u64;
            for i in 0..nv {
                let d: u64 = match width {
                    1 => u64::from(*raw.add(i)),
                    2 => u64::from(ptr::read_unaligned(raw.add(i * 2).cast::<u16>())),
                    _ => u64::from(ptr::read_unaligned(raw.add(i * 4).cast::<u32>())),
                };
                *iv.add(i) = b.wrapping_add(d) as i64;
            }
        } else {
            let raw = take_bytes(p, end, nv * 8)?;
            ptr::copy_nonoverlapping(raw, iv.cast::<u8>(), nv * 8);
        }
        Ok(iv)
    }
}

unsafe fn decode_compact_u32s(
    dst: *mut u32,
    nvals: u32,
    p: &mut *const u8,
    end: *const u8,
) -> Result<(), SiftError> {
    // SAFETY: `dst` has `nvals` writable `u32` slots.
    unsafe {
        let nv = nvals as usize;
        let mut enc = 0u8;
        read_bytes(p, end, &mut enc, 1)?;
        if enc == STAGE_ENC_CONST {
            let mut v = 0u32;
            read_bytes(p, end, (&mut v as *mut u32).cast(), 4)?;
            for i in 0..nv {
                *dst.add(i) = v;
            }
        } else if enc == STAGE_ENC_U8 {
            let d = take_bytes(p, end, nv)?;
            for i in 0..nv {
                *dst.add(i) = *d.add(i) as u32;
            }
        } else if enc == STAGE_ENC_U16 {
            let raw = take_bytes(p, end, nv * 2)?;
            for i in 0..nv {
                *dst.add(i) = ptr::read_unaligned(raw.add(i * 2).cast::<u16>()) as u32;
            }
        } else {
            let raw = take_bytes(p, end, nv * 4)?;
            ptr::copy_nonoverlapping(raw, dst.cast::<u8>(), nv * 4);
        }
        Ok(())
    }
}

unsafe fn decode_col_view(
    cur: &mut CStageSliceCursor,
    c: usize,
    nvals: u32,
    p: &mut *const u8,
    end: *const u8,
    empty_group: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `cur.cols` has `c` in bounds.
    unsafe {
        let mut flags = 0u8;
        read_bytes(p, end, &mut flags, 1)?;
        *empty_group = (flags & STAGE_COL_EMPTY_GROUP) != 0;
        if (flags & STAGE_COL_EMPTY) != 0 || nvals == 0 {
            (*cur.cols.add(c)).all_null = true;
            return Ok(());
        }
        let all_null = (flags & STAGE_COL_ALL_NULL) != 0;
        (*cur.cols.add(c)).all_null = all_null;
        let nv = nvals as usize;
        if !all_null && (flags & STAGE_COL_ALL_VALID) == 0 {
            (*cur.cols.add(c)).isnull = take_bytes(p, end, nv)?.cast::<bool>();
        }
        if (flags & STAGE_COL_HAS_TAG) != 0 {
            (*cur.cols.add(c)).tag = take_bytes(p, end, nv)?;
        }
        if !all_null {
            let kind = *(*cur.spec).kinds.add(c);
            if kind == SIFT_CELL_INT as c_int {
                (*cur.cols.add(c)).i = decode_compact_ints(cur, nvals, p, end)?;
            } else if kind == SIFT_CELL_F8 as c_int {
                let fv = cursor_arena_alloc(cur, nv * 8)?.cast::<f64>();
                let raw = take_bytes(p, end, nv * 8)?;
                ptr::copy_nonoverlapping(raw, fv.cast::<u8>(), nv * 8);
                (*cur.cols.add(c)).f = fv;
            } else {
                let lens = cursor_arena_alloc(cur, nv * 4)?.cast::<u32>();
                let sp = cursor_arena_alloc(cur, nv * 8)?.cast::<*const c_char>();
                let nu = (*cur.cols.add(c)).isnull;
                decode_compact_u32s(lens, nvals, p, end)?;
                for i in 0..nv {
                    if !nu.is_null() && *nu.add(i) {
                        *sp.add(i) = ptr::null();
                    } else if *lens.add(i) == 0 {
                        *sp.add(i) = c"".as_ptr();
                    } else {
                        *sp.add(i) = take_bytes(p, end, *lens.add(i) as usize)?.cast();
                    }
                }
                (*cur.cols.add(c)).s = sp;
                (*cur.cols.add(c)).slen = lens;
            }
        }
        if (flags & STAGE_COL_HAS_XPAY) != 0 {
            let xraw = take_bytes(p, end, nv * 4)?;
            let xlens = cursor_arena_alloc(cur, nv * 4)?.cast::<u32>();
            let xp = cursor_arena_alloc(cur, nv * 8)?.cast::<*const c_char>();
            ptr::copy_nonoverlapping(xraw, xlens.cast::<u8>(), nv * 4);
            for i in 0..nv {
                let xl = *xlens.add(i);
                *xp.add(i) = if xl > 0 {
                    take_bytes(p, end, xl as usize)?.cast()
                } else {
                    ptr::null()
                };
            }
            (*cur.cols.add(c)).xpay = xp;
            (*cur.cols.add(c)).xplen = xlens;
        }
        Ok(())
    }
}

unsafe fn ensure_chunk_buf(
    cur_ptr: *const CStageSliceCursor,
    buf: &mut *mut c_char,
    cap: &mut u32,
    need: u32,
) -> Result<(), SiftError> {
    // SAFETY: switches into cursor chunk context, grows buffer, and restores old context.
    unsafe {
        if need > *cap {
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(sift_r3_st_chunk_cx(cur_ptr.cast()));
            let new_cap = need.max(1024).max(cap.saturating_mul(2));
            let res = if !buf.is_null() {
                let mut eb = SiftErrBuf::zeroed();
                let q =
                    sift_host_realloc((*buf).cast(), ptr::null_mut(), new_cap as usize, &mut eb);
                if q.is_null() {
                    Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb))
                } else {
                    Ok(q.cast::<c_char>())
                }
            } else {
                scope_alloc(new_cap as usize, false).map(|q| q.cast::<c_char>())
            };
            sift_r3_mcxt_switch(old);
            *buf = res?;
            *cap = new_cap;
        }
        Ok(())
    }
}

unsafe fn cursor_ensure_raw(cur: &mut CStageSliceCursor, need: u32) -> Result<(), SiftError> {
    let cur_ptr: *const CStageSliceCursor = cur;
    // SAFETY: `cur` is valid.
    unsafe { ensure_chunk_buf(cur_ptr, &mut cur.raw_buf, &mut cur.raw_cap, need) }
}

unsafe fn cursor_ensure_comp(
    cur: &mut CStageSliceCursor,
    need: u32,
) -> Result<*mut c_char, SiftError> {
    // SAFETY: `cur` is valid.
    unsafe {
        if !cur.comp_scratch.is_null() {
            sift_host_stringinfo_reset(cur.comp_scratch.cast());
            crate::guard::host_try(|eb| {
                sift_r3_st_sb_enlarge_try(cur.comp_scratch, need as c_int, eb)
            })?;
            return Ok((*cur.comp_scratch).data);
        }
        let cur_ptr: *const CStageSliceCursor = cur;
        ensure_chunk_buf(cur_ptr, &mut cur.comp_buf, &mut cur.comp_cap, need)?;
        Ok(cur.comp_buf)
    }
}
