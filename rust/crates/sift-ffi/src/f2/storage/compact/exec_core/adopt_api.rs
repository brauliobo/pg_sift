//! Direct C-ABI entrypoints replacing `src/col/f2/compact/adopt.c` (318 C LOC).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_compact::compact_exec::{
    AdoptDelRec, collect_set_bit_rows, keep_meanwhile_entry, keep_unsettled_entry,
    run_adopt_deletes,
};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    CDvXmaxEntry, CGranuleDesc, CPendDelRec, INVALID_BLOCK_NUMBER, pg_free, sift_f2d_alloc_huge,
    sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_mcxt_switch,
    sift_f2d_repalloc_huge, sift_f2d_xid_horizon_status,
};
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::abi_structs::CSiftPartSpec;
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_open_input, sift_compact_release_outputs_dv,
};
use crate::f2d_storage_ffi::compact_exec_ffi::{CSiftCompactDeletes, CSiftDv, CSiftDvGran};
use crate::f2d_storage_ffi::{err_from_buf, invalid_err};
use crate::guard::opt_slice;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::xid_cache::{CXidHorizonCache, sift_xid_horizon_init};
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::sift_del_locate;
use crate::r3_f2_gp_ffi::delvec_ffi::api::{
    sift_dv_image_merge, sift_dv_image_read, sift_dv_walk_begin, sift_dv_walk_next,
};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{sift_dv_gran_free, sift_dv_walk_end};
use crate::r3_f2_gp_ffi::delvec_ffi::{CDvGran, CDvMark, CDvWalk};

use super::pg_leaves::sift_f2c_fold_row_tids_fn;
use super::pg_try::{
    McxtOwnedGuard, McxtSwitchGuard, SIFT_COMPACT_ADOPT_MAX, pg_try, pg_try_void, run_pg_call,
    run_pg_call_out,
};

type RowTidsFn = Option<
    unsafe extern "C" fn(fold: *mut c_void, part_gen: u64, granule_id: u32, tids: *mut u64, n: u32),
>;

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftDvStream {
    bytes: *mut c_char,
    len: u32,
    _pad: u32,
    dv_gen: u64,
}

const _: () = assert!(size_of::<CSiftDvStream>() == 24);

struct AdoptReadState {
    rel: *mut c_void,
    part_id: u64,
    d: *const CSiftPartDesc,
    part: *mut CSiftPart,
    dir: *mut CGranuleDesc,
    icx: *mut HostMemCtx,
    caller_cx: *mut HostMemCtx,
    row_tids: RowTidsFn,
    fold: *mut c_void,
}

impl Drop for AdoptReadState {
    fn drop(&mut self) {
        if !self.icx.is_null() {
            // SAFETY: deletes lazily opened input MemoryContext.
            unsafe { sift_f2d_mcxt_delete(self.icx) };
        }
    }
}

#[derive(Default)]
struct AdoptionSlot {
    marks: Vec<CDvMark>,
    grows: Vec<u16>,
    ngranules: u32,
}

use super::rust_deps::sift_part_open_desc;

unsafe extern "C" {

    fn sift_dv_write_streams(
        rel: *mut c_void,
        part_id: u32,
        streams: *const CSiftDvStream,
        descs: *mut *mut CSiftPartDesc,
        n: c_int,
        guard: *mut c_void,
    );
}
#[allow(unused_imports)]
pub(crate) use crate::pg::externs::sift_manifest_new_gen;

#[cfg(feature = "testing")]
#[inline]
unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry,
    n_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(
            rel,
            e.cast(),
            n_out,
        )
    }
}

#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const CSiftPart) -> *mut CGranuleDesc {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_granule_dir(rel, part.cast()) }).cast()
}

#[inline]
unsafe fn sift_part_read_tids(
    rel: *mut c_void,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
) -> *mut u64 {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_tids(rel, part.cast(), dir.cast(), g)
    }
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_f2c_adopt_limit;
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_test_compact_delete_take, sift_f2c_test_delete_aborted_subxact,
};

#[cfg(feature = "testing")]
use super::rust_deps::sift_manifest_find_entry;
#[cfg(feature = "testing")]
#[allow(clippy::too_many_arguments)]
unsafe fn sift_del_bulk(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    fold_pending: bool,
    spec: *const CSiftPartSpec,
) -> c_int {
    unsafe {
        super::rust_deps::sift_del_bulk(rel, part_id, key_lo, recs.cast(), n, fold_pending, spec)
    }
}

#[inline]
fn check_interrupts() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: checks PG interrupt state under `SIFT_HOST_TRY`.
    let st = unsafe { sift_host_check_interrupts(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

unsafe fn gran_bits_slice<'a>(
    bits_arr: *const *const u64,
    gid: u32,
    nrows: u16,
) -> Option<&'a [u64]> {
    if bits_arr.is_null() {
        return None;
    }
    // SAFETY: `gid < ngranules` validated by caller.
    let wptr = unsafe { *bits_arr.add(gid as usize) };
    if wptr.is_null() {
        return None;
    }
    let nwords = usize::from(nrows).div_ceil(64);
    // SAFETY: bitmask has `nwords` u64s.
    Some(unsafe { opt_slice(wptr, nwords) })
}

fn collect_kept_del_rows<F>(
    rows: &[u16],
    xmaxs: &[CDvXmaxEntry],
    hc: *mut c_void,
    min_xm: u32,
    mut keep: F,
) -> Result<Vec<(u16, u32, u32)>, SiftError>
where
    F: FnMut(u16, u32, i32) -> bool,
{
    let mut kept = Vec::new();
    for (k, &row) in rows.iter().enumerate() {
        check_interrupts()?;
        let (xm, cm) = xmaxs.get(k).map_or((0, 0), |e| (e.xmax, e.cmax));
        let st = if xm >= min_xm {
            // SAFETY: queries xid horizon status cache when `xm >= min_xm`.
            unsafe { sift_f2d_xid_horizon_status(hc, xm) }
        } else {
            0
        };
        if keep(row, xm, st) {
            kept.push((row, xm, cm));
        }
    }
    Ok(kept)
}

unsafe fn push_kept_del_tids(
    del: *mut CSiftCompactDeletes,
    tids: *const u64,
    kept: &[(u16, u32, u32)],
) {
    for &(row, xm, cm) in kept {
        // SAFETY: `del->recs` has reserved capacity; `tids` holds granule TIDs.
        unsafe {
            let tid = *tids.add(usize::from(row));
            let idx = (*del).n as usize;
            *(*del).recs.add(idx) = CPendDelRec {
                tid,
                xmax: xm,
                cmax: cm,
            };
            (*del).n += 1;
        }
    }
    // SAFETY: frees PG-allocated `tids`.
    unsafe { pg_free(tids.cast_mut().cast()) };
}

fn reserve_deletes_inner(del: *mut CSiftCompactDeletes, more: i64) -> Result<(), SiftError> {
    if more == 0 {
        return Ok(());
    }
    // SAFETY: reads effective `compact_adopt_max` limit.
    let max_adopt = unsafe { sift_f2c_adopt_limit() };
    let max_i64 = if max_adopt > 0 {
        i64::from(max_adopt)
    } else {
        SIFT_COMPACT_ADOPT_MAX
    };
    // SAFETY: `del` non-null.
    let cur_n = i64::from(unsafe { (*del).n });
    if more > max_i64 - cur_n {
        return Err(SiftError::Limit {
            msg: format!(
                "sift: a compaction adopts at most {max_i64} deletes that reached its inputs"
            ),
            detail: String::new(),
            hint: "Run VACUUM again once the deletes settle.".into(),
        });
    }
    let bytes = ((cur_n + more) as usize) * size_of::<CPendDelRec>();
    let mut eb = SiftErrBuf::default();
    // SAFETY: huge-allocs or huge-repallocs `del->recs` under `SIFT_HOST_TRY`.
    let p = unsafe {
        if (*del).recs.is_null() {
            sift_f2d_alloc_huge(ptr::null_mut(), bytes, false, &mut eb)
        } else {
            sift_f2d_repalloc_huge((*del).recs.cast(), bytes, &mut eb)
        }
    };
    if p.is_null() {
        return Err(err_from_buf(SiftStatus::ErrHostPropagate, &eb));
    }
    // SAFETY: `del` non-null.
    unsafe { (*del).recs = p.cast() };
    Ok(())
}

fn read_tids_for(st: &mut AdoptReadState, gid: u32, nrows: u16) -> Result<*mut u64, SiftError> {
    let rel = st.rel;
    let part_id = st.part_id as u32;
    let d = st.d;
    let caller_cx = st.caller_cx;
    let row_tids = st.row_tids;
    let fold = st.fold;
    let part_ptr = &raw mut st.part;
    let dir_ptr = &raw mut st.dir;
    let icx_ptr = &raw mut st.icx;
    // SAFETY: executes PG/part read calls under `pg_try` with zero Drop locals in closure.
    unsafe {
        pg_try(move || {
            let prev = if !caller_cx.is_null() {
                sift_f2d_mcxt_switch(caller_cx)
            } else {
                ptr::null_mut()
            };
            if (*part_ptr).is_null() {
                let mut icx_raw: *mut c_void = ptr::null_mut();
                *part_ptr = sift_compact_open_input(rel, d.cast(), part_id, &mut icx_raw).cast();
                *icx_ptr = icx_raw.cast();
                *dir_ptr = sift_part_granule_dir(rel, *part_ptr);
            }
            let tids = sift_part_read_tids(rel, *part_ptr, *dir_ptr, gid);
            if let Some(cb) = row_tids {
                let n = if nrows != 0 {
                    u32::from(nrows)
                } else {
                    u32::from((*(*dir_ptr).add(gid as usize)).nrows)
                };
                cb(fold, (*d).part_gen, gid, tids, n);
            }
            if !prev.is_null() {
                sift_f2d_mcxt_switch(prev);
            }
            tids
        })
    }
}

/// # Safety
/// `del` must point to a valid `SiftCompactDeletes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_deletes_reserve(del: *mut CSiftCompactDeletes, more: i64) {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe { run_pg_call(ptr::null_mut(), || reserve_deletes_inner(del, more)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_collect_meanwhile`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_collect_meanwhile(
    rel: *mut c_void,
    part_id: u32,
    d: *const CSiftPartDesc,
    committed: *const *const u64,
    now: *const CSiftDv,
    fold: *mut c_void,
    del: *mut CSiftCompactDeletes,
) {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call(rel, || {
            if now.is_null() || del.is_null() {
                return Err(invalid_err("null collect_meanwhile arg"));
            }
            let mut hc: CXidHorizonCache = zeroed();
            sift_xid_horizon_init(&mut hc, CFullTransactionId { value: 0 });
            let row_tids = if !fold.is_null() {
                sift_f2c_fold_row_tids_fn()
            } else {
                None
            };
            let mut st = AdoptReadState {
                rel,
                part_id: u64::from(part_id),
                d,
                part: ptr::null_mut(),
                dir: ptr::null_mut(),
                icx: ptr::null_mut(),
                caller_cx: ptr::null_mut(),
                row_tids,
                fold,
            };
            let dv = &*now;
            let ndirty = dv.ndirty.max(0) as usize;
            let grans = opt_slice(dv.gran, ndirty);
            let mut keep_per_g: Vec<Vec<(u16, u32, u32)>> = Vec::with_capacity(ndirty);
            let mut total = 0i64;
            for dg in grans {
                let ndead = dg.ndead.max(0) as usize;
                let rows = opt_slice(dg.rows, ndead);
                let xmaxs = if dg.xmax.is_null() {
                    &[]
                } else {
                    opt_slice(dg.xmax, ndead)
                };
                let cwords = if committed.is_null() {
                    None
                } else {
                    let p = *committed.add(dg.granule_id as usize);
                    if p.is_null() {
                        None
                    } else {
                        let max_r = rows.iter().copied().max().unwrap_or(0);
                        let nw = (usize::from(max_r) >> 6) + 1;
                        Some(opt_slice(p, nw))
                    }
                };
                let kept =
                    collect_kept_del_rows(rows, xmaxs, (&raw mut hc).cast(), 3, |row, xm, st| {
                        keep_meanwhile_entry(cwords, row, xm, st)
                    })?;
                total += kept.len() as i64;
                keep_per_g.push(kept);
            }
            if total == 0 {
                return Ok(());
            }
            reserve_deletes_inner(del, total)?;
            for (i, kept) in keep_per_g.iter().enumerate() {
                if kept.is_empty() {
                    continue;
                }
                let tids = read_tids_for(&mut st, grans[i].granule_id, 0)?;
                push_kept_del_tids(del, tids, kept);
            }
            Ok(())
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_collect_settled_dead`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_collect_settled_dead(
    rel: *mut c_void,
    part_id: u64,
    d: *const CSiftPartDesc,
    ngranules: u32,
    grows: *const u16,
    settled: *const *const u64,
    row_tids: RowTidsFn,
    fold: *mut c_void,
    del: *mut CSiftCompactDeletes,
) {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call(rel, || {
            if del.is_null() || settled.is_null() {
                return Ok(());
            }
            let mut st = AdoptReadState {
                rel,
                part_id,
                d,
                part: ptr::null_mut(),
                dir: ptr::null_mut(),
                icx: ptr::null_mut(),
                caller_cx: ptr::null_mut(),
                row_tids,
                fold,
            };
            let gr = opt_slice(grows, ngranules as usize);
            for g in 0..ngranules {
                let nrows = gr[g as usize];
                let Some(words) = gran_bits_slice(settled, g, nrows) else {
                    continue;
                };
                let rows = collect_set_bit_rows(words, nrows);
                if rows.is_empty() {
                    continue;
                }
                let tids = read_tids_for(&mut st, g, nrows)?;
                if let Err(e) = reserve_deletes_inner(del, rows.len() as i64) {
                    pg_free(tids.cast());
                    return Err(e);
                }
                let kept: Vec<(u16, u32, u32)> = rows.into_iter().map(|r| (r, 0, 0)).collect();
                push_kept_del_tids(del, tids, &kept);
            }
            Ok(())
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_collect_unsettled_dead`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_collect_unsettled_dead(
    rel: *mut c_void,
    part_id: u64,
    d: *const CSiftPartDesc,
    ngranules: u32,
    grows: *const u16,
    all: *const *const u64,
    settled: *const *const u64,
    hc: *mut c_void,
    row_tids: RowTidsFn,
    fold: *mut c_void,
    del: *mut CSiftCompactDeletes,
) {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call(rel, || {
            if d.is_null() || (*d).dv_blk == INVALID_BLOCK_NUMBER || all.is_null() || del.is_null()
            {
                return Ok(());
            }
            let caller_cx = sift_f2d_current_mcxt();
            let walk_cx = pg_try(move || {
                sift_mem_allocset_create(caller_cx, c"sift compact unsettled dv".as_ptr())
            })?;
            let _walk_owned = McxtOwnedGuard::new(walk_cx, true);
            let _walk_sw = McxtSwitchGuard::switch(walk_cx);
            let mut st = AdoptReadState {
                rel,
                part_id,
                d,
                part: ptr::null_mut(),
                dir: ptr::null_mut(),
                icx: ptr::null_mut(),
                caller_cx,
                row_tids,
                fold,
            };
            let mut w: CDvWalk = zeroed();
            let w_ptr = &raw mut w;
            pg_try_void(move || sift_dv_walk_begin(w_ptr, rel, d.cast(), grows))?;
            let gr = opt_slice(grows, ngranules as usize);
            let walk_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut g: CDvGran = zeroed();
                    let g_ptr = &raw mut g;
                    if !pg_try(move || sift_dv_walk_next(w_ptr, g_ptr))? {
                        break;
                    }
                    let dg = &*(&raw const g).cast::<CSiftDvGran>();
                    let step_res = (|| -> Result<(), SiftError> {
                        if dg.granule_id < ngranules {
                            let _sw = McxtSwitchGuard::switch(caller_cx);
                            let nrows = gr[dg.granule_id as usize];
                            let all_w = gran_bits_slice(all, dg.granule_id, nrows);
                            if all_w.is_some() {
                                let set_w = gran_bits_slice(settled, dg.granule_id, nrows);
                                let ndead = dg.ndead.max(0) as usize;
                                let rows = opt_slice(dg.rows, ndead);
                                let xmaxs = if dg.xmax.is_null() {
                                    &[]
                                } else {
                                    opt_slice(dg.xmax, ndead)
                                };
                                let kept =
                                    collect_kept_del_rows(rows, xmaxs, hc, 1, |r, xm, xs| {
                                        keep_unsettled_entry(all_w, set_w, r, xm, xs)
                                    })?;
                                if !kept.is_empty() {
                                    let tids = read_tids_for(&mut st, dg.granule_id, nrows)?;
                                    if let Err(e) = reserve_deletes_inner(del, kept.len() as i64) {
                                        pg_free(tids.cast());
                                        return Err(e);
                                    }
                                    push_kept_del_tids(del, tids, &kept);
                                }
                            }
                        }
                        Ok(())
                    })();
                    sift_dv_gran_free(g_ptr);
                    step_res?;
                }
                Ok(())
            })();
            sift_dv_walk_end(w_ptr);
            walk_res
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_adopt_deletes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_adopt_deletes(
    rel: *mut c_void,
    part_id: u64,
    del: *const CSiftCompactDeletes,
    out: *mut CSiftPartDesc,
    nout: c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call_out(rel, false, || {
            if del.is_null() {
                return Err(invalid_err("null adopt_deletes arg"));
            }
            let d = &*del;
            let c_recs = opt_slice(d.recs, d.n.max(0) as usize);
            let recs: Vec<AdoptDelRec> = c_recs
                .iter()
                .map(|r| AdoptDelRec {
                    tid: r.tid,
                    xmax: r.xmax,
                    cmax: r.cmax,
                })
                .collect();
            let caller = sift_f2d_current_mcxt();
            let scratch =
                pg_try(move || sift_mem_allocset_create(caller, c"sift compact adopt".as_ptr()))?;
            let _scratch_owned = McxtOwnedGuard::new(scratch, false);
            let nout_u = nout.max(0) as usize;
            let slots: RefCell<Vec<AdoptionSlot>> =
                RefCell::new((0..nout_u).map(|_| AdoptionSlot::default()).collect());

            run_adopt_deletes(
                &recs,
                nout_u,
                |k, twice, done| {
                    check_interrupts()?;
                    let c_twice: Vec<CPendDelRec> = twice
                        .iter()
                        .map(|r| CPendDelRec {
                            tid: r.tid,
                            xmax: r.xmax,
                            cmax: r.cmax,
                        })
                        .collect();
                    let _sw = McxtSwitchGuard::switch(scratch);
                    let outk = out.add(k);
                    let twice_ptr = c_twice.as_ptr();
                    let nrecs = c_twice.len() as c_int;
                    let done_ptr = done.as_mut_ptr();
                    let (ng, dir, nmarks, marks_ptr) = pg_try(move || {
                        let part = sift_part_open_desc(rel, outk, part_id as u32);
                        let dir = sift_part_granule_dir(rel, part);
                        let ng = (*part).hdr.ngranules;
                        let base = if (*outk).dv_blk != INVALID_BLOCK_NUMBER {
                            let grows_c = crate::f2d_storage_ffi::abi::pg_alloc(
                                ptr::null_mut(),
                                (ng.max(1) as usize) * size_of::<u16>(),
                                false,
                            )
                            .cast::<u16>();
                            for g in 0..ng as usize {
                                *grows_c.add(g) = (*dir.add(g)).nrows;
                            }
                            let mut unaborted = false;
                            sift_dv_image_read(rel, outk.cast(), grows_c, &mut unaborted)
                        } else {
                            ptr::null_mut()
                        };
                        let mut marks_out: *mut CDvMark = ptr::null_mut();
                        let nm = sift_del_locate(
                            rel,
                            part.cast(),
                            dir,
                            twice_ptr,
                            nrecs,
                            done_ptr,
                            &mut marks_out,
                            base,
                            ptr::null(),
                        );
                        (ng, dir, nm, marks_out)
                    })?;
                    let has_marks = nmarks > 0;
                    if has_marks {
                        let mut grows = Vec::with_capacity(ng as usize);
                        for g in 0..ng as usize {
                            grows.push((*dir.add(g)).nrows);
                        }
                        let marks = opt_slice(marks_ptr, nmarks as usize).to_vec();
                        slots.borrow_mut()[k] = AdoptionSlot {
                            marks,
                            grows,
                            ngranules: ng,
                        };
                    }
                    drop(_sw);
                    sift_f2d_mcxt_reset(scratch);
                    Ok(has_marks)
                },
                |k| {
                    let _sw = McxtSwitchGuard::switch(scratch);
                    let slots_b = slots.borrow();
                    let sl = &slots_b[k];
                    let outk = out.add(k);
                    let grows_ptr = sl.grows.as_ptr();
                    let marks_ptr = sl.marks.as_ptr();
                    let nmarks = sl.marks.len() as c_int;
                    let ng = sl.ngranules;
                    pg_try_void(move || {
                        let original = *outk;
                        let mut replacement = original;
                        let mut rep_ptr: *mut CSiftPartDesc = &raw mut replacement;
                        let mut unaborted = false;
                        let base = if original.dv_blk != INVALID_BLOCK_NUMBER {
                            sift_dv_image_read(
                                rel,
                                (&raw const original).cast(),
                                grows_ptr,
                                &mut unaborted,
                            )
                        } else {
                            ptr::null_mut()
                        };
                        let dv_gen = sift_manifest_new_gen(rel, 1);
                        let mut slen = 0u32;
                        let bytes = sift_dv_image_merge(
                            base,
                            marks_ptr,
                            nmarks,
                            original.part_gen,
                            dv_gen,
                            ng,
                            grows_ptr,
                            &mut slen,
                        );
                        let stream = CSiftDvStream {
                            bytes,
                            len: slen,
                            _pad: 0,
                            dv_gen,
                        };
                        sift_dv_write_streams(
                            rel,
                            part_id as u32,
                            &stream,
                            &mut rep_ptr,
                            1,
                            ptr::null_mut(),
                        );
                        *outk = replacement;
                        sift_compact_release_outputs_dv(rel, (&raw const original).cast());
                    })?;
                    drop(_sw);
                    sift_f2d_mcxt_reset(scratch);
                    Ok(())
                },
            )
        })
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_test_delete_first`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_test_delete_first(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    d: *const CSiftPartDesc,
    spec: *const CSiftPartSpec,
    count: c_int,
    xmax: u32,
) {
    // SAFETY: test helper deleting first `count` rows from granule 0.
    unsafe {
        let mut icx: *mut c_void = ptr::null_mut();
        let part =
            sift_compact_open_input(rel, d.cast(), part_id as u32, &mut icx).cast::<CSiftPart>();
        let dir = sift_part_granule_dir(rel, part);
        let tids = sift_part_read_tids(rel, part, dir, 0);
        let n = count.min(c_int::from((*dir).nrows)).max(0) as usize;
        sift_f2d_mcxt_delete(icx.cast());
        let recs: Vec<CPendDelRec> = (0..n)
            .map(|i| CPendDelRec {
                tid: *tids.add(i),
                xmax,
                cmax: 0,
            })
            .collect();
        let _ = sift_del_bulk(
            rel,
            part_id,
            key_lo,
            if recs.is_empty() {
                ptr::null()
            } else {
                recs.as_ptr()
            },
            n as c_int,
            false,
            spec,
        );
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_test_delete_meanwhile`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_test_delete_meanwhile(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    d: *const CSiftPartDesc,
    spec: *const CSiftPartSpec,
) {
    // SAFETY: reads and clears `sift_test_compact_delete` and deletes rows.
    unsafe {
        let mut xmax = 0u32;
        let n = sift_f2c_test_compact_delete_take(&mut xmax);
        sift_compact_test_delete_first(rel, part_id, key_lo, d, spec, n, xmax);
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_test_delete_aborted`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_test_delete_aborted(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    part_gen: u64,
    spec: *const CSiftPartSpec,
    n: c_int,
) {
    // SAFETY: locates `part_gen` and delegates subtransaction rollback to C leaf helper.
    unsafe {
        let mut e: crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry = zeroed();
        if !sift_manifest_find_entry(rel, part_id, key_lo, &mut e) {
            run_pg_call(rel, || {
                Err(SiftError::InvalidParam {
                    msg: format!("sift test: partition {part_id} is not in the manifest"),
                })
            });
            return;
        }
        let mut nparts = 0;
        let parts = sift_manifest_read_parts(rel, &e, &mut nparts);
        let mut at = 0usize;
        while at + 1 < nparts.max(0) as usize && (*parts.add(at)).part_gen != part_gen {
            at += 1;
        }
        sift_f2c_test_delete_aborted_subxact(rel, part_id, key_lo, parts.add(at), spec, n);
    }
}

#[inline]
pub(crate) unsafe fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent.cast(), name).cast()
    }
}
