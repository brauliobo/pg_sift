//! Rust orchestration replacing the list, predicate executor, and tuplesort
//! loops from `src/host_pg/f2_scope_pg_cfg_leaf.c`.

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::host::p_list_len;
use crate::host::p_list_nth;
use crate::shared::CColView;

use crate::scope::store::cfg::structs::CChunkRef;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CGranuleView;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::map_cells::CSiftScopeMapMeasure;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_list_append_int;
use crate::scope::store::pg::phase_stats::sift_pg_col_value_lanes;
use crate::scope::store::pg::phase_stats::sift_pg_list_has_int;
use crate::scope::store::pg::phase_stats::sift_pg_store_is_table;
use crate::scope::store::slot_abi::CScopeRowsFull;
use crate::scope::store::slot_abi::CScopeSlotFull;
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::structs::CScopeSlot;

#[repr(C)]
struct ScopePredicate {
    es: *mut c_void,
    ctx: *mut c_void,
    qual: *mut c_void,
    slot: *mut c_void,
    atts: *mut c_void,
    leaves: *mut i32,
    null_leaf: i32,
    want_null: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct VariantExcEntry {
    row_idx: u16,
    kind: u8,
    reserved: u8,
    payload_off: u32,
}
const _: () = assert!(size_of::<VariantExcEntry>() == 8);

/* ---- Indkey / List / Pull-Var / Map-Measure Matching ---- */

pub(crate) unsafe fn sift_pg_rel_indkey_find(base: *mut c_void, natts: i32, att: i16) -> i32 {
    let mut a_p1 = core::ptr::null_mut();
    let _ =
        unsafe { crate::scope::store::pg::reads::sift_f2s_pg_rel_indkey_find(base, &raw mut a_p1) };
    let vals = a_p1.cast::<i16>();
    for i in 0..natts.max(0) as usize {
        if unsafe { *vals.add(i) } == att {
            return i as i32;
        }
    }
    -1
}

pub(crate) unsafe fn sift_pg_list_has_str(list: *const c_void, s: *const c_char) -> bool {
    let target = unsafe { CStr::from_ptr(s) }.to_bytes();
    let n = p_list_len(list as usize as u64);
    for i in 0..n {
        let nm = p_list_nth(list as usize as u64, i) as usize as *const c_char;
        if !nm.is_null() && unsafe { CStr::from_ptr(nm) }.to_bytes() == target {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn sift_pg_pull_var_attnos(
    pred: *const c_void,
    atts_out: *mut *mut i32,
    natts_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *atts_out = ptr::null_mut();
        *natts_out = 0;
    }
    let mut a_p1 = core::ptr::null_mut();
    crate::try_status!(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_pull_var_clause(
            pred.cast_mut(),
            &raw mut a_p1,
            err,
        )
    });
    let vars = a_p1;
    let n = p_list_len(vars as usize as u64);
    if n > 0 {
        let arr = unsafe {
            crate::f2::scope::store::common::host_alloc_cur(n * size_of::<i32>(), false, err)
        }
        .cast::<i32>();
        if arr.is_null() {
            return SiftStatus::ErrOom;
        }
        for i in 0..n {
            let v = p_list_nth(vars as usize as u64, i) as usize as *mut c_void;

            unsafe {
                *arr.add(i) = crate::scope::store::pg::reads::sift_f2s_pg_pull_var_attnos(v) as i32
            };
        }
        unsafe {
            *atts_out = arr;
            *natts_out = n as i32;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_mm_match_list(
    c: *const CScopeCfgFull,
    base_meas: i32,
    ms: *const c_void,
    ok_out: &mut bool,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = true;
    let cfg = unsafe { &*c };
    let n = p_list_len(ms as usize as u64);
    for i in 0..n {
        let b = p_list_nth(ms as usize as u64, i);
        let p0 = p_list_nth(b, 0) as usize as *mut c_void;

        let sl = unsafe { crate::scope::store::pg::reads::sift_f2s_pg_int_val(p0) as i32 };
        if sl < base_meas
            || sl >= cfg.shape.nmeas as i32
            || cfg.map_meas.is_null()
            || (sl - base_meas) >= i32::from(unsafe { (*cfg.map_meas).n })
        {
            *ok_out = false;
            break;
        }
        let m = unsafe { &(*cfg.map_meas).entry[(sl - base_meas) as usize] };
        let p1 = p_list_nth(b, 1) as usize as *mut c_void;
        let p2 = p_list_nth(b, 2) as usize as *mut c_void;

        let val_leaf_1 = unsafe { crate::scope::store::pg::reads::sift_f2s_pg_int_val(p1) as i32 };
        let mut q2_p1 = core::ptr::null_mut();
        let key_str = unsafe {
            crate::scope::store::pg::reads::sift_f2s_pg_str_val(p2, &raw mut q2_p1) as usize
                as *const c_char
        };
        if m.key[0] == 0
            || i32::from(m.val_leaf) + 1 != val_leaf_1
            || unsafe {
                CStr::from_ptr(m.key.as_ptr().cast()).to_bytes()
                    != CStr::from_ptr(key_str).to_bytes()
            }
        {
            *ok_out = false;
            break;
        }
    }
    SiftStatus::Ok
}

/* ---- Predicate Executor Orchestration ---- */

unsafe fn pred_lf(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    lf: i32,
    ph_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ph = -1i32;
        crate::try_status!(host_try_copy(err, || {
            ph = crate::scope::store::slot_meta_rt::sift_f2s_slot_phys(p, s, lf);
        }));
        let map = (*(s.cast::<CScopeSlotFull>())).map;
        let mut mode = 0i32;
        if !map.is_null() {
            crate::scope::store::pg::phase_stats::sift_pg_w5a_col_map_info(
                map,
                lf,
                ptr::null_mut(),
                &mut mode,
                ptr::null_mut(),
            );
        }
        if ph < 0 || (!map.is_null() && mode != 0) {
            let name = (*(*(*((*p).store.cast::<CF2Store>())).schema)
                .cols
                .add(lf as usize))
            .name;
            return crate::scope::store::pg::access::sift_f2s_pg_error_pred_lf(
                (c"column".as_ptr().cast() as *const core::ffi::c_void).cast_mut(),
                name.cast_mut().cast(),
                err,
            );
        }
        *ph_out = ph;
        SiftStatus::Ok
    }
}

unsafe fn pred_null_match(
    p: &CScopeParts,
    nl: bool,
    tag: u8,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pr = unsafe { &*p.predicate.cast::<ScopePredicate>() };
    let store = unsafe { &*p.store.cast::<CF2Store>() };
    let d = unsafe { &*(*store.schema).cols.add(pr.null_leaf as usize) };
    let res = crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_null_match(
        d.r#type,
        unsafe { sift_pg_store_is_table(p.store) },
        pr.want_null,
        nl,
        tag,
    );
    if res < 0 {
        return unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_error_pred_lf(
                (c"value in column".as_ptr().cast() as *const core::ffi::c_void).cast_mut(),
                (d.name.cast() as *const core::ffi::c_void).cast_mut(),
                err,
            )
        };
    }
    *ok_out = res != 0;
    SiftStatus::Ok
}

unsafe fn pred_match(
    p: *mut CScopeParts,
    vws: *const CColView,
    s: *mut CScopeSlot,
    v: *const CGranuleView,
    rb: *const c_void,
    row: i32,
    mt_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pr = &*(*p).predicate.cast::<ScopePredicate>();
        let mut ba_p2 = core::ptr::null_mut();
        crate::try_status!(
            crate::scope::store::pg::storage::sift_f2s_pg_exec_clear_tuple(
                pr.slot,
                pr.ctx,
                &raw mut ba_p2,
                err
            )
        );
        let old_cx = ba_p2;
        let natts = p_list_len(pr.atts as usize as u64);
        let cols = (*(*(*p).store.cast::<CF2Store>()).schema).cols;
        for idx in 0..natts {
            let att = crate::host::p_list_nth_int(pr.atts as usize as u64, idx);
            let lf = *pr.leaves.add(att as usize);
            let mut ph = -1i32;
            let mut sb = [core::mem::zeroed::<CColView>(); 8];
            let cv_ptr = if !rb.is_null() {
                let lanes = sift_pg_col_value_lanes(cols.add(lf as usize)).min(8);
                let st_v = host_try_copy(err, || {
                    for k in 0..lanes {
                        let cv = crate::host::sift_f2_rowbuf_view(rb.cast(), lf + k);
                        ptr::copy_nonoverlapping(
                            (&raw const cv).cast::<u8>(),
                            (&raw mut sb[k as usize]).cast::<u8>(),
                            size_of::<CColView>(),
                        );
                    }
                });
                if st_v != SiftStatus::Ok {
                    let _ = crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch(old_cx);
                    return st_v;
                }
                sb.as_ptr()
            } else {
                let st_lf = pred_lf(p, s, lf, &mut ph, err);
                if st_lf != SiftStatus::Ok {
                    let _ = crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch(old_cx);
                    return st_lf;
                }
                vws.add(lf as usize)
            };
            let _da = match {
                crate::check_status(crate::scope::store::pg::storage::sift_f2s_pg_pred_match(
                    i64::from(att),
                    i64::from(lf),
                    i64::from(ph),
                    i64::from(row),
                    p.cast(),
                    pr.slot,
                    v.cast_mut().cast(),
                    cv_ptr.cast_mut().cast(),
                    err,
                ))
                .map(|()| ())
            } {
                Ok(a) => a,
                Err(st_d) => return st_d,
            };
            let st_d = SiftStatus::Ok;
            if st_d != SiftStatus::Ok {
                let _ = crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch(old_cx);
                return st_d;
            }
        }
        let mut qa_u1: u64 = 0;
        let st_q = crate::scope::store::pg::storage::sift_f2s_pg_exec_store_virtual_tuple(
            pr.slot,
            pr.qual,
            pr.ctx,
            old_cx,
            &raw mut qa_u1,
            err,
        );
        if st_q == SiftStatus::Ok {
            *mt_out = qa_u1 != 0;
        } else {
            let _ = crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch(old_cx);
        }
        st_q
    }
}

pub(crate) unsafe fn sift_pg_pred_init(
    p_in: *const CScopeParts,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out = ptr::null_mut();
        let p = &*p_in;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        if sc.predicate.is_null() {
            return SiftStatus::Ok;
        }
        let pr = match crate::scope::store::pg::pg_alloc_raw::<ScopePredicate>(1, true, err) {
            Ok(p) => p,
            Err(st) => return st,
        };

        let natts = crate::scope::store::pg::reads::sift_f2s_pg_rel_natts(p.heap.cast()) as usize;
        let leaves = crate::f2::scope::store::common::host_alloc_cur(
            (natts + 1) * size_of::<i32>(),
            true,
            err,
        )
        .cast::<i32>();
        if leaves.is_null() {
            return SiftStatus::ErrOom;
        }
        (*pr).leaves = leaves;
        let mut atts_arr = ptr::null_mut();
        let mut nvars = 0i32;
        crate::try_status!(sift_pg_pull_var_attnos(
            sc.predicate,
            &mut atts_arr,
            &mut nvars,
            err
        ));
        for &att in sift_pg_base::guard::opt_slice(atts_arr, nvars.max(0) as usize) {
            let mut lf = -1i32;
            crate::try_status!(host_try_copy(err, || {
                lf = crate::scope::store::cfg::api::sift_f2s_predicate_col(
                    p.rel, p.store, att as i16,
                );
            }));
            if !sift_pg_list_has_int((*pr).atts, att) {
                crate::try_status!(sift_pg_list_append_int(
                    (&raw mut (*pr).atts).cast(),
                    att,
                    err
                ));
            }
            *leaves.add(att as usize) = lf;
        }
        let mut nt_i0: i64 = 0;
        let mut nt_u1: u64 = 0;
        let mut nt_u2: u64 = 0;
        crate::try_status!(crate::scope::store::pg::storage::sift_f2s_pg_null_test(
            sc.predicate.cast_mut(),
            &raw mut nt_i0,
            &raw mut nt_u1,
            &raw mut nt_u2,
            err,
        ));
        let mut is_nt = false;
        if nt_u1 != 0 {
            let lf = *leaves.add(nt_i0 as usize);
            let cols = (*(*(p.store.cast::<CF2Store>())).schema).cols;
            let plain =
                crate::scope::store::cfg::maps::sift_f2s_plain_leaf(cols.add(lf as usize).cast());
            if plain {
                (*pr).null_leaf = lf;
                (*pr).want_null = nt_u2 != 0;

                is_nt = true;
            }
        }
        if !is_nt {
            let mut td_q_p1 = core::ptr::null_mut();
            let ds = crate::scope::store::pg::reads::sift_f2s_pg_tuple_desc(
                p.heap.cast(),
                &raw mut td_q_p1,
            ) as usize as *mut c_void;
            let mut ei_p2 = core::ptr::null_mut();
            let mut ei_p3 = core::ptr::null_mut();
            let mut ei_p4 = core::ptr::null_mut();
            let mut ei_p5 = core::ptr::null_mut();
            crate::try_status!(
                crate::scope::store::pg::storage::sift_f2s_pg_create_executor_state(
                    sc.predicate.cast_mut(),
                    ds,
                    &raw mut ei_p2,
                    &raw mut ei_p3,
                    &raw mut ei_p4,
                    &raw mut ei_p5,
                    err,
                )
            );

            (*pr).null_leaf = -1;
            (*pr).es = ei_p2;
            (*pr).qual = ei_p3;
            (*pr).ctx = ei_p4;
            (*pr).slot = ei_p5;
        }
        *out = pr.cast();
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_pred_want(
    p_in: *mut CScopeParts,
    s_in: *mut CScopeSlot,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = p_in;
    let s = s_in;
    let pr = unsafe { &*(*p).predicate.cast::<ScopePredicate>() };
    let cols = unsafe { (*(*(*p).store.cast::<CF2Store>()).schema).cols };
    let n = p_list_len(pr.atts as usize as u64);
    for idx in 0..n {
        let att = crate::host::p_list_nth_int(pr.atts as usize as u64, idx);
        let lf = unsafe { *pr.leaves.add(att as usize) };
        let ln = unsafe { sift_pg_col_value_lanes(cols.add(lf as usize)) };
        for k in 0..ln {
            let mut ph = -1i32;
            crate::try_status!(unsafe { pred_lf(p, s, lf + k, &mut ph, err) });
            unsafe { *want.add(ph as usize) = true };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_pred_slab(
    p_in: *mut CScopeParts,
    rb: *const c_void,
    row: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = p_in;
        let pr_ptr = (*p).predicate.cast::<ScopePredicate>();
        if pr_ptr.is_null() {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let pr = &*pr_ptr;
        if pr.null_leaf >= 0 {
            let mut cv: CColView = core::mem::zeroed();
            let nl_lf = pr.null_leaf;
            crate::try_status!(host_try_copy(err, || {
                let v = crate::host::sift_f2_rowbuf_view(rb.cast(), nl_lf);
                ptr::copy_nonoverlapping(
                    (&raw const v).cast::<u8>(),
                    (&raw mut cv).cast::<u8>(),
                    size_of::<CColView>(),
                );
            }));
            let nl = *cv.isnull.add(row as usize);
            let tg = if cv.tag.is_null() {
                0
            } else {
                *cv.tag.add(row as usize)
            };
            let mut ok = false;
            let st2 = pred_null_match(&*(p), nl, tg, &mut ok, err);
            if st2 == SiftStatus::Ok {
                *ok_out = ok;
            }
            return st2;
        }
        let mut mt = false;
        let st = pred_match(
            p,
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            rb,
            row,
            &mut mt,
            err,
        );
        if st == SiftStatus::Ok {
            *ok_out = mt;
        }
        st
    }
}

pub(crate) unsafe fn sift_pg_pred_filter(
    p_in: *mut CScopeParts,
    s_in: *mut CScopeSlot,
    v_in: *const CGranuleView,
    at: *const u16,
    r_in: *mut CScopeRowsFull,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = p_in;
        let s = s_in;
        let v = v_in;
        let (r, pr, store) = (
            &mut *r_in,
            &*(*p).predicate.cast::<ScopePredicate>(),
            &*(*p).store.cast::<CF2Store>(),
        );
        let cols = (*store.schema).cols;
        if pr.null_leaf >= 0 {
            let mut ph = -1i32;
            let st = pred_lf(p, s, pr.null_leaf, &mut ph, err);
            sift_pg_base::try_status!(st);
            let flags = {
                let chunks = (*v).hdr.add(1).cast::<CChunkRef>();
                (*chunks.add((ph + 1) as usize)).flags
            };
            let fast = crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_null_filter_fast(
                flags,
                pr.want_null,
            );
            if fast >= 0 {
                *any_out = fast != 0;
                return SiftStatus::Ok;
            }
            let d = &*cols.add(pr.null_leaf as usize);
            let rn = r.n.max(1) as usize;
            let ex = crate::f2::scope::store::common::host_alloc_cur(rn, false, err).cast::<u8>();
            if ex.is_null() {
                return SiftStatus::ErrOom;
            }
            let mut ch = [0u64; 11]; // SiftChunk (88 bytes)
            let oa = match {
                let mut result_i1: i64 = 0;
                let mut result_p2 = core::ptr::null_mut();
                let mut result_u1: u64 = 0;
                crate::check_status(
                    crate::scope::store::pg::storage::sift_f2s_pg_chunk_open_col(
                        i64::from(ph),
                        v.cast_mut().cast(),
                        ch.as_mut_ptr().cast(),
                        &raw mut result_i1,
                        &raw mut result_p2,
                        &raw mut result_u1,
                        err,
                    ),
                )
                .map(|()| (result_i1, result_p2, result_u1))
            } {
                Ok(a) => a,
                Err(st) => return st,
            };
            let ch_nrows = oa.2 as usize;
            let exc_entries = oa.1.cast::<VariantExcEntry>();
            let exc_n = oa.0.max(0) as usize;
            let mut tg = if !exc_entries.is_null() {
                let mut buf = vec![0u8; ch_nrows.max(1)];
                for &ent in sift_pg_base::guard::opt_slice(exc_entries, exc_n) {
                    if (ent.row_idx as usize) < buf.len() {
                        buf[ent.row_idx as usize] = ent.reserved;
                    }
                }
                Some(buf)
            } else {
                None
            };
            let mut rtg = tg.as_ref().map(|_| vec![0u8; rn]);
            let mut valid = vec![false; rn];
            let close_ch = |ch: &mut [u64; 11], err: *mut SiftErrBuf| {
                crate::scope::store::pg::storage::sift_f2s_pg_chunk_close(
                    ch.as_mut_ptr().cast(),
                    err,
                )
            };
            for i in 0..r.n as usize {
                let rw = if at.is_null() {
                    i as u32
                } else {
                    u32::from(*at.add(i))
                };
                let mut va_u2: u64 = 0;
                let st3 = crate::scope::store::pg::storage::sift_f2s_pg_chunk_row_valid(
                    ch.as_mut_ptr().cast(),
                    u64::from(rw),
                    &raw mut va_u2,
                    err,
                );
                if st3 != SiftStatus::Ok {
                    let _ = close_ch(&mut ch, err);
                    return st3;
                }
                valid[i] = va_u2 != 0;
                if let (Some(t), Some(rt)) = (tg.as_ref(), rtg.as_mut()) {
                    rt[i] = t[rw as usize];
                }
            }
            crate::try_status!(close_ch(&mut ch, err));
            let fres = crate::scope::store::cfg::hooks::sift_rs_f2b_cfg_null_filter_rows(
                d.r#type,
                sift_pg_store_is_table((*p).store),
                pr.want_null,
                r.excluded,
                valid.as_ptr(),
                rtg.as_ref().map_or(ptr::null(), Vec::as_ptr),
                r.n,
                ex,
            );
            if fres < 0 {
                return crate::scope::store::pg::access::sift_f2s_pg_error_pred_lf(
                    (c"value in column".as_ptr().cast() as *const core::ffi::c_void).cast_mut(),
                    (d.name.cast() as *const core::ffi::c_void).cast_mut(),
                    err,
                );
            }
            r.excluded = ex;
            *any_out = fres != 0;
            let _ = tg.take();
            return SiftStatus::Ok;
        }
        let ncols = store.ncols.max(1) as usize;
        let mut vs = vec![core::mem::zeroed::<CColView>(); ncols];
        let ex = crate::f2::scope::store::common::host_alloc_cur(r.n.max(1) as usize, false, err)
            .cast::<u8>();
        if ex.is_null() {
            return SiftStatus::ErrOom;
        }
        let vnrows = i32::from((*(*v).hdr).nrows);
        let natts = p_list_len(pr.atts as usize as u64);
        for idx in 0..natts {
            let att = crate::host::p_list_nth_int(pr.atts as usize as u64, idx);
            let lf = *pr.leaves.add(att as usize);
            let ln = sift_pg_col_value_lanes(cols.add(lf as usize));
            for k in 0..ln {
                let mut ph = -1i32;
                crate::try_status!(pred_lf(p, s, lf + k, &mut ph, err));
                let dst = vs.as_mut_ptr().add((lf + k) as usize);
                let rn = r.n;
                crate::try_status!(host_try_copy(err, || {
                    let cv = crate::host::sift_f2_decode_view(
                        cols.add((lf + k) as usize).cast(),
                        v,
                        ph,
                        vnrows,
                        false,
                        at,
                        rn as i32,
                    );
                    ptr::copy_nonoverlapping(
                        (&raw const cv).cast::<u8>(),
                        dst.cast::<u8>(),
                        size_of::<CColView>(),
                    );
                }));
            }
        }
        for i in 0..r.n as usize {
            let prev = !r.excluded.is_null() && *r.excluded.add(i) != 0;
            let excl = if prev {
                true
            } else {
                let rw = if at.is_null() {
                    i as i32
                } else {
                    i32::from(*at.add(i))
                };
                let mut mt = false;
                crate::try_status!(pred_match(
                    p,
                    vs.as_ptr(),
                    s,
                    v,
                    ptr::null(),
                    rw,
                    &mut mt,
                    err
                ));
                !mt
            };
            *ex.add(i) = u8::from(excl);
        }
        r.excluded = ex;
        *any_out = true;
        SiftStatus::Ok
    }
}

/* ---- Tuplesort Orchestration ---- */

pub(crate) unsafe fn sift_pg_mm_sort_begin(
    work_kb: i32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p0 = core::ptr::null_mut();
    unsafe {
        *out = ptr::null_mut();
        let st = crate::scope::store::pg::storage::sift_f2s_pg_tuplesort_begin_datum(
            i64::from(work_kb),
            &raw mut a_p0,
            err,
        );
        *out = a_p0;
        st
    }
}

pub(crate) unsafe fn sift_pg_mm_sort_put_rec(
    sort: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    cnt: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_scope_note_map_sort_put(
            sort,
            m.cast_mut().cast(),
            cnt,
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_mm_sort_finish_all(
    sort: *mut c_void,
    im_out: *mut *mut CSiftScopeMapMeasure,
    ic_out: *mut *mut u64,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *im_out = ptr::null_mut();
        *ic_out = ptr::null_mut();
        *n_out = 0;
    }

    crate::try_status!(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_tuplesort_performsort(sort, err)
    });
    let mut im = Vec::<CSiftScopeMapMeasure>::with_capacity(64);
    let mut ic = Vec::<u64>::with_capacity(64);
    loop {
        let mut rec: CSiftScopeMapMeasure = unsafe { core::mem::zeroed() };
        let mut ga_u1: u64 = 0;
        let mut ga_u2: u64 = 0;
        crate::try_status!(unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_tuplesort_getdatum(
                sort,
                (&raw mut rec).cast(),
                &raw mut ga_u1,
                &raw mut ga_u2,
                err,
            )
        });
        if ga_u1 == 0 {
            break;
        }
        im.push(rec);
        ic.push(ga_u2);
    }

    crate::try_status!(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_tuplesort_end(sort, err)
    });
    unsafe { crate::scope::store::pg::pg_alloc_pair_copy(&im, &ic, im_out, ic_out, n_out, err) }
}
