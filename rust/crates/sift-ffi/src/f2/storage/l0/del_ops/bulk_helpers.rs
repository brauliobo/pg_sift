//! Rust helpers draining bulk-delete orchestration out of `src/col/f2/del/bulk_pg_ext.c`
//! into safe `sift_f2_l0::del_route` + direct calls to existing `del_ops_ffi`/`delvec_ffi`/`f2_part_ffi`
//! Rust implementations.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::del_route::{
    count_unresolved, dv_delta_updated_section_flags, lf_view_raced, part_may_hold_dels,
};

use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc, CPendDelRec};
use crate::f2::storage::common::{
    err_from_buf, limit_err, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_huge,
};
use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use crate::f2::storage::l0::del_ops::delete::{
    sift_r3_del_drop_aborted, sift_r3_del_locate, sift_r3_del_unresolved_waiting,
};
use crate::f2::storage::l0::del_ops::{
    INVALID_BLOCK_NUMBER, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_SLAB,
    sift_r3_pend_del_unpair,
};
use crate::f2::storage::l0::delvec::dv_core::CDvImage;
use crate::f2::storage::l0::delvec::v2_append::sift_r3_dv_write_delta;
use crate::f2::storage::l0::delvec::{
    CDvAppend, CDvMark, DESC_DV_BLK_OFF, DESC_SEC_FLAGS_OFF, SIFT_PART_DESC_DV_META,
    SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL, desc_u32_mut,
    sift_r3_dv_image_read,
};
use crate::f2::storage::part::base::sift_r3_part_open_desc;
use crate::ffi_guard;

/// # Safety
/// `recs` and `done` must hold `n` valid entries when `n > 0`.
pub unsafe extern "C" fn sift_rs_del_part_may_hold(
    recs: *const CPendDelRec,
    n: c_int,
    done: *const bool,
    tid_min: u64,
    tid_max: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `recs` and `done` hold `nu` entries.
        let (rs, ds) = unsafe { (raw_slice(recs, nu), raw_slice(done, nu)) };
        let tids: Vec<u64> = rs.iter().map(|r| r.tid).collect();
        let may = part_may_hold_dels(&tids, ds, tid_min, tid_max);
        // SAFETY: `out` is null-checked before writing.
        unsafe {
            if let Some(p) = out.as_mut() {
                *p = may;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Combines pending and incoming delete records, unpairs update pairs, and drops aborted XIDs.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_del_combine_recs(
    pend: *const CPendDelRec,
    npend: c_int,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    recs_out: *mut *mut CPendDelRec,
    keep_out: *mut *mut CPendDelRec,
    nkeep_out: *mut c_int,
    running_out: *mut *mut bool,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let total = (n_in as i64) + (npend as i64);
        if total >= i64::from(i32::MAX) {
            return Err(limit_err(
                format!(
                    "sift: a bulk delete of {n_in} rows meets {npend} pending deletes, more than {}",
                    i32::MAX - 1
                ),
                "Delete the rows in smaller batches.",
            ));
        }
        let tot_u = total.max(0) as usize;
        let rec_bytes = tot_u.max(1) * core::mem::size_of::<CPendDelRec>();
        let recs_ptr = scope_alloc_huge(rec_bytes)?.cast::<CPendDelRec>();
        let np = npend.max(0) as usize;
        let ni = n_in.max(0) as usize;
        // SAFETY: `recs_ptr` holds `tot_u` entries; `pend` holds `np` and `recs_in` holds `ni`.
        unsafe {
            let dst = raw_slice_mut(recs_ptr, tot_u);
            if np > 0 {
                dst[..np].copy_from_slice(raw_slice(pend, np));
            }
            if ni > 0 {
                dst[np..np + ni].copy_from_slice(raw_slice(recs_in, ni));
            }
        }
        let mut unp = 0;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: unpairs update records in `recs_ptr[..tot_u]`.
        let st = unsafe {
            sift_r3_pend_del_unpair(
                recs_ptr,
                tot_u as c_int,
                0,
                keep_out,
                nkeep_out,
                &mut unp,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let run_ptr =
            scope_alloc_huge((unp.max(1) as usize) * core::mem::size_of::<bool>())?.cast::<bool>();
        let mut out_cnt = 0;
        // SAFETY: drops aborted XIDs from `recs_ptr[..unp]` and populates `run_ptr`.
        let st2 =
            unsafe { sift_r3_del_drop_aborted(recs_ptr, unp, run_ptr, &mut out_cnt, &mut eb) };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb));
        }
        // SAFETY: writes output pointers and count.
        unsafe {
            *recs_out = recs_ptr;
            *running_out = run_ptr;
            *out_n = out_cnt;
        }
        Ok(())
    })
}

/// # Safety
/// Allocates and fills unresolved waiting delete records (`r3_unresolved_waiting`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_del_unresolved_waiting_alloc(
    recs: *const CPendDelRec,
    n: c_int,
    done: *const bool,
    running: *const bool,
    wait: u16,
    budget_spent: bool,
    out_ptr: *mut *mut CPendDelRec,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `done` holds `nu` booleans.
        let nun = count_unresolved(unsafe { raw_slice(done, nu) });
        if nun == 0 {
            // SAFETY: writes empty output count.
            unsafe { *out_n = 0 };
            return Ok(());
        }
        let keep_all =
            budget_spent || (wait & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
        let buf =
            scope_alloc_huge(nun * core::mem::size_of::<CPendDelRec>())?.cast::<CPendDelRec>();
        // SAFETY: filters unresolved waiting records into `buf`.
        let cnt = unsafe { sift_r3_del_unresolved_waiting(recs, n, done, running, keep_all, buf) };
        // SAFETY: writes output buffer and count.
        unsafe {
            *out_ptr = buf;
            *out_n = cnt;
        }
        Ok(())
    })
}

/// # Safety
/// Opens part + granule dir + existing DV image and locates delete marks (`r3_locate_part_dels`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_del_locate_part(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u64,
    recs: *const CPendDelRec,
    n: c_int,
    done: *mut bool,
    mk_out: *mut *mut CDvMark,
    dead_out: *mut *const CDvImage,
    rm: *const c_void,
    ngranules_out: *mut u32,
    grows_out: *mut *mut u16,
    unaborted_out: *mut bool,
    nm_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut part = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens `SiftPart` from descriptor `d`.
        let st = unsafe { sift_r3_part_open_desc(rel, d, part_id as u32, &mut part, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut dir: *mut CGranuleDesc = ptr::null_mut();
        // SAFETY: reads granule directory for `part`.
        let st2 = unsafe { sift_r3_part_granule_dir(rel, part, &mut dir, &mut eb) };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb));
        }
        // SAFETY: `part->hdr.ngranules` is at offset 48 of `SiftPart`.
        let ng = unsafe { *part.cast::<u8>().add(48).cast::<u32>() };
        let grows = scope_alloc((ng.max(1) as usize) * 2, false)?.cast::<u16>();
        // SAFETY: `dir` holds `ng` 64-byte `CGranuleDesc` entries (`nrows` at offset 12).
        unsafe {
            let dir_bytes = raw_slice(dir.cast::<u8>(), (ng as usize) * 64);
            let dst = raw_slice_mut(grows, ng as usize);
            for (g, slot) in dst.iter_mut().enumerate() {
                let off = g * 64 + 12;
                *slot = u16::from_ne_bytes([dir_bytes[off], dir_bytes[off + 1]]);
            }
        }
        // SAFETY: reads `d->dv_blk` from valid `CPartDesc`.
        let dv_blk = unsafe { *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF) };
        let mut dead: *mut CDvImage = ptr::null_mut();
        if dv_blk != INVALID_BLOCK_NUMBER {
            // SAFETY: reads existing DV image for `d`.
            let st3 =
                unsafe { sift_r3_dv_image_read(rel, d, grows, unaborted_out, &mut dead, &mut eb) };
            if st3 != SiftStatus::Ok {
                return Err(err_from_buf(st3, &eb));
            }
        }
        let mut nm = 0;
        // SAFETY: locates all matching delete marks in `part`.
        let st4 = unsafe {
            sift_r3_del_locate(
                rel,
                part,
                dir,
                recs,
                n,
                done,
                mk_out,
                dead.cast_const(),
                rm,
                &mut nm,
                &mut eb,
            )
        };
        if st4 != SiftStatus::Ok {
            return Err(err_from_buf(st4, &eb));
        }
        // SAFETY: writes output values.
        unsafe {
            *ngranules_out = ng;
            *grows_out = grows;
            *dead_out = dead.cast_const();
            *nm_out = nm;
        }
        Ok(())
    })
}

/// # Safety
/// Applies an in-place DV delta append and updates `updated[*nupdated]` if section flags changed.
pub unsafe extern "C" fn sift_rs_del_apply_dv_delta(
    rel: *mut c_void,
    d: *const CPartDesc,
    append: *const CDvAppend,
    updated: *mut CPartDesc,
    nupdated: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: writes DV delta tail via Rust `delvec_ffi`.
        let st = unsafe { sift_r3_dv_write_delta(rel, d, append, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let sflags = u32::from(SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL);
        // SAFETY: reads `section_flags` from `d` and appends modified copy to `updated` if needed.
        unsafe {
            let cur = *desc_u32_mut(d.cast_mut(), DESC_SEC_FLAGS_OFF);
            if let Some(next_flags) =
                dv_delta_updated_section_flags(cur, sflags, SIFT_PART_DESC_DV_META.into())
            {
                let idx = *nupdated as usize;
                let dst = updated.add(idx);
                ptr::copy_nonoverlapping(d.cast::<u8>(), dst.cast::<u8>(), 312);
                *desc_u32_mut(dst, DESC_SEC_FLAGS_OFF) = next_flags;
                *nupdated = (idx + 1) as c_int;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Pure scalar check for lock-free bulk delete view race validation.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_del_lf_raced(
    now_manifest_blk: u32,
    v_manifest_blk: u32,
    now_manifest_gen: u64,
    v_manifest_gen: u64,
    now_tail_blk: u32,
    v_tail_blk: u32,
    now_l0_head: u32,
    check_pd: bool,
    now_pd_head: u32,
    v_pd_head: u32,
    now_flags: u32,
    v_flags: u32,
    is_index: bool,
    now_tail_seq: u64,
    v_tail_seq: u64,
    now_cd_appends: u64,
    v_cd_appends: u64,
    raced_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let r = lf_view_raced(
            now_manifest_blk,
            v_manifest_blk,
            now_manifest_gen,
            v_manifest_gen,
            now_tail_blk,
            v_tail_blk,
            now_l0_head,
            INVALID_BLOCK_NUMBER,
            check_pd,
            now_pd_head,
            v_pd_head,
            now_flags,
            v_flags,
            is_index,
            now_tail_seq,
            v_tail_seq,
            now_cd_appends,
            v_cd_appends,
        );
        // SAFETY: `raced_out` is null-checked by `write_opt`.
        unsafe { crate::f2::storage::common::write_opt(raced_out, r) };
        Ok(())
    })
}
