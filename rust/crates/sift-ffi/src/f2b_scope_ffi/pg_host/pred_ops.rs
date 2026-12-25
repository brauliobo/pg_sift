//! Rust orchestration replacing the list, predicate executor, and tuplesort
//! loops from `src/host_pg/f2_scope_pg_cfg_leaf.c`.

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::planner_ir_ffi::pl_cte_leaf::{p_list_len, p_list_nth};

use super::super::cfg_structs::{CChunkRef, CF2Store, CGranuleView, CScopeCfgFull};
use super::super::map_cells::CSiftScopeMapMeasure;
use super::super::scope_structs::{CScopeParts, CScopeSlot};
use super::super::w5a_structs::{CScopeRowsFull, CScopeSlotFull};
use super::leaves_a::{sift_pg_col_value_lanes, sift_pg_list_has_int, sift_pg_store_is_table};
use super::leaves_b::sift_pg_list_append_int;
use super::{F2ScopeArgs, host_try_copy, pg_b, pg_err_a, pg_q};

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
    let mut a = F2ScopeArgs::default();
    a.u[0] = 14;
    a.p[0] = base;
    let _ = unsafe { pg_q(20, &mut a) };
    let vals = a.p[1].cast::<i16>();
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
    natts_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *atts_out = ptr::null_mut();
        *natts_out = 0;
    }
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = pred.cast_mut();
    let st = unsafe { pg_b(2, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let vars = a.p[1];
    let n = p_list_len(vars as usize as u64);
    if n > 0 {
        let arr = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                n * size_of::<i32>(),
                0,
                false,
                err,
            )
        }
        .cast::<i32>();
        if arr.is_null() {
            return SiftStatus::ErrOom;
        }
        for i in 0..n {
            let v = p_list_nth(vars as usize as u64, i) as usize as *mut c_void;
            let mut va = F2ScopeArgs::default();
            va.u[0] = 5;
            va.p[0] = v;
            unsafe { *arr.add(i) = pg_q(29, &mut va) as i32 };
        }
        unsafe {
            *atts_out = arr;
            *natts_out = n as i32;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_mm_match_list(
    c: *const c_void,
    base_meas: i32,
    ms: *const c_void,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = true };
    let cfg = unsafe { &*c.cast::<CScopeCfgFull>() };
    let n = p_list_len(ms as usize as u64);
    for i in 0..n {
        let b = p_list_nth(ms as usize as u64, i);
        let p0 = p_list_nth(b, 0) as usize as *mut c_void;
        let mut q0 = F2ScopeArgs::default();
        q0.u[0] = 3;
        q0.p[0] = p0;
        let sl = unsafe { pg_q(29, &mut q0) as i32 };
        if sl < base_meas
            || sl >= cfg.shape.nmeas as i32
            || cfg.map_meas.is_null()
            || (sl - base_meas) >= i32::from(unsafe { (*cfg.map_meas).n })
        {
            unsafe { *ok_out = false };
            break;
        }
        let m = unsafe { &(*cfg.map_meas).entry[(sl - base_meas) as usize] };
        let p1 = p_list_nth(b, 1) as usize as *mut c_void;
        let p2 = p_list_nth(b, 2) as usize as *mut c_void;
        let mut q1 = F2ScopeArgs::default();
        q1.u[0] = 3;
        q1.p[0] = p1;
        let val_leaf_1 = unsafe { pg_q(29, &mut q1) as i32 };
        let mut q2 = F2ScopeArgs::default();
        q2.u[0] = 4;
        q2.p[0] = p2;
        let key_str = unsafe { pg_q(29, &mut q2) as usize as *const c_char };
        if m.key[0] == 0
            || i32::from(m.val_leaf) + 1 != val_leaf_1
            || unsafe {
                CStr::from_ptr(m.key.as_ptr().cast()).to_bytes()
                    != CStr::from_ptr(key_str).to_bytes()
            }
        {
            unsafe { *ok_out = false };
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
    let mut ph = -1i32;
    let st = unsafe {
        host_try_copy(
            || {
                ph = super::super::slot_meta_rt::sift_f2s_slot_phys(p, s, lf);
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let map = unsafe { (*(s.cast::<CScopeSlotFull>())).map };
    let mut mode = 0i32;
    if !map.is_null() {
        unsafe {
            super::leaves_a::sift_pg_w5a_col_map_info(
                map,
                lf,
                ptr::null_mut(),
                &mut mode,
                ptr::null_mut(),
            );
        }
    }
    if ph < 0 || (!map.is_null() && mode != 0) {
        let name = unsafe {
            (*(*(*((*p).store.cast::<CF2Store>())).schema)
                .cols
                .add(lf as usize))
            .name
        };
        return unsafe { pg_err_a(11, c"column".as_ptr().cast(), name.cast(), 0, 0, 0, err) };
    }
    *ph_out = ph;
    SiftStatus::Ok
}

unsafe fn pred_null_match(
    p: *const CScopeParts,
    nl: bool,
    tag: u8,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pr = unsafe { &*(*p).predicate.cast::<ScopePredicate>() };
    let store = unsafe { &*(*p).store.cast::<CF2Store>() };
    let d = unsafe { &*(*store.schema).cols.add(pr.null_leaf as usize) };
    let res = super::super::cfg_hooks_ffi::sift_rs_f2b_cfg_null_match(
        d.col_type,
        unsafe { sift_pg_store_is_table((*p).store) },
        pr.want_null,
        nl,
        tag,
    );
    if res < 0 {
        return unsafe {
            pg_err_a(
                11,
                c"value in column".as_ptr().cast(),
                d.name.cast(),
                0,
                0,
                0,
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
    let pr = unsafe { &*(*p).predicate.cast::<ScopePredicate>() };
    let mut ba = F2ScopeArgs::default();
    ba.u[0] = 2;
    ba.p[0] = pr.slot;
    ba.p[1] = pr.ctx;
    let st = unsafe { pg_b(36, &mut ba, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let old_cx = ba.p[2];
    let natts = p_list_len(pr.atts as usize as u64);
    let cols = unsafe { (*(*(*p).store.cast::<CF2Store>()).schema).cols };
    for idx in 0..natts {
        let att = crate::planner_ir_ffi::pl_cte_leaf::p_list_nth_int(pr.atts as usize as u64, idx);
        let lf = unsafe { *pr.leaves.add(att as usize) };
        let mut ph = -1i32;
        let mut sb = [unsafe { core::mem::zeroed::<CColView>() }; 8];
        let cv_ptr = if !rb.is_null() {
            let lanes = unsafe { sift_pg_col_value_lanes(cols.add(lf as usize)) }.min(8);
            let st_v = unsafe {
                host_try_copy(
                    || {
                        for k in 0..lanes {
                            let cv = crate::f2d_storage_ffi::view_api::sift_f2_rowbuf_view(
                                rb.cast(),
                                lf + k,
                            );
                            ptr::copy_nonoverlapping(
                                (&raw const cv).cast::<u8>(),
                                (&raw mut sb[k as usize]).cast::<u8>(),
                                size_of::<CColView>(),
                            );
                        }
                    },
                    err,
                )
            };
            if st_v != SiftStatus::Ok {
                let _ = unsafe { super::leaves_a::sift_pg_mcxt_switch(old_cx) };
                return st_v;
            }
            sb.as_ptr()
        } else {
            let st_lf = unsafe { pred_lf(p, s, lf, &mut ph, err) };
            if st_lf != SiftStatus::Ok {
                let _ = unsafe { super::leaves_a::sift_pg_mcxt_switch(old_cx) };
                return st_lf;
            }
            unsafe { vws.add(lf as usize) }
        };
        let mut da = F2ScopeArgs::default();
        da.u[0] = 3;
        da.p[0] = p.cast();
        da.p[1] = pr.slot;
        da.p[2] = v.cast_mut().cast();
        da.p[3] = cv_ptr.cast_mut().cast();
        da.i[0] = i64::from(att);
        da.i[1] = i64::from(lf);
        da.i[2] = i64::from(ph);
        da.i[3] = i64::from(row);
        let st_d = unsafe { pg_b(36, &mut da, err) };
        if st_d != SiftStatus::Ok {
            let _ = unsafe { super::leaves_a::sift_pg_mcxt_switch(old_cx) };
            return st_d;
        }
    }
    let mut qa = F2ScopeArgs::default();
    qa.u[0] = 4;
    qa.p[0] = pr.slot;
    qa.p[1] = pr.qual;
    qa.p[2] = pr.ctx;
    qa.p[3] = old_cx;
    let st_q = unsafe { pg_b(36, &mut qa, err) };
    if st_q == SiftStatus::Ok {
        *mt_out = qa.u[1] != 0;
    } else {
        let _ = unsafe { super::leaves_a::sift_pg_mcxt_switch(old_cx) };
    }
    st_q
}

pub(crate) unsafe fn sift_pg_pred_init(
    p_in: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let p = unsafe { &*p_in.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    if sc.predicate.is_null() {
        return SiftStatus::Ok;
    }
    let pr = match unsafe { super::pg_alloc_raw::<ScopePredicate>(1, true, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let mut qa = F2ScopeArgs::default();
    qa.u[0] = 18;
    qa.p[0] = p.heap;
    let natts = unsafe { pg_q(20, &mut qa) as usize };
    let leaves = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (natts + 1) * size_of::<i32>(),
            0,
            true,
            err,
        )
    }
    .cast::<i32>();
    if leaves.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe { (*pr).leaves = leaves };
    let mut atts_arr: *mut i32 = ptr::null_mut();
    let mut nvars = 0i32;
    let st = unsafe { sift_pg_pull_var_attnos(sc.predicate, &mut atts_arr, &mut nvars, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    for i in 0..nvars.max(0) as usize {
        let att = unsafe { *atts_arr.add(i) };
        let mut lf = -1i32;
        let st2 = unsafe {
            host_try_copy(
                || {
                    lf = super::super::scope_cfg_api::sift_f2s_predicate_col(
                        p.rel,
                        p.store.cast(),
                        att as i16,
                    );
                },
                err,
            )
        };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if !unsafe { sift_pg_list_has_int((*pr).atts, att) } {
            let st3 = unsafe { sift_pg_list_append_int(&raw mut (*pr).atts, att, err) };
            if st3 != SiftStatus::Ok {
                return st3;
            }
        }
        unsafe { *leaves.add(att as usize) = lf };
    }
    let mut nt = F2ScopeArgs::default();
    nt.p[0] = sc.predicate.cast_mut();
    let st_nt = unsafe { pg_b(36, &mut nt, err) };
    if st_nt != SiftStatus::Ok {
        return st_nt;
    }
    let mut is_nt = false;
    if nt.u[1] != 0 {
        let lf = unsafe { *leaves.add(nt.i[0] as usize) };
        let cols = unsafe { (*(*(p.store.cast::<CF2Store>())).schema).cols };
        let plain = unsafe {
            super::super::cfg_maps_ffi::sift_f2s_plain_leaf(cols.add(lf as usize).cast())
        };
        if plain {
            unsafe {
                (*pr).null_leaf = lf;
                (*pr).want_null = nt.u[2] != 0;
            }
            is_nt = true;
        }
    }
    if !is_nt {
        let mut td_q = F2ScopeArgs::default();
        td_q.u[0] = 27;
        td_q.p[0] = p.heap;
        let ds = unsafe { pg_q(20, &mut td_q) as usize as *mut c_void };
        let mut ei = F2ScopeArgs::default();
        ei.u[0] = 1;
        ei.p[0] = sc.predicate.cast_mut();
        ei.p[1] = ds;
        let st_ei = unsafe { pg_b(36, &mut ei, err) };
        if st_ei != SiftStatus::Ok {
            return st_ei;
        }
        unsafe {
            (*pr).null_leaf = -1;
            (*pr).es = ei.p[2];
            (*pr).qual = ei.p[3];
            (*pr).ctx = ei.p[4];
            (*pr).slot = ei.p[5];
        }
    }
    unsafe { *out = pr.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_pred_want(
    p_in: *mut c_void,
    s_in: *mut c_void,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = p_in.cast::<CScopeParts>();
    let s = s_in.cast::<CScopeSlot>();
    let pr = unsafe { &*(*p).predicate.cast::<ScopePredicate>() };
    let cols = unsafe { (*(*(*p).store.cast::<CF2Store>()).schema).cols };
    let n = p_list_len(pr.atts as usize as u64);
    for idx in 0..n {
        let att = crate::planner_ir_ffi::pl_cte_leaf::p_list_nth_int(pr.atts as usize as u64, idx);
        let lf = unsafe { *pr.leaves.add(att as usize) };
        let ln = unsafe { sift_pg_col_value_lanes(cols.add(lf as usize)) };
        for k in 0..ln {
            let mut ph = -1i32;
            let st = unsafe { pred_lf(p, s, lf + k, &mut ph, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe { *want.add(ph as usize) = true };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_pred_slab(
    p_in: *mut c_void,
    rb: *const c_void,
    row: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = p_in.cast::<CScopeParts>();
    let pr_ptr = unsafe { (*p).predicate.cast::<ScopePredicate>() };
    if pr_ptr.is_null() {
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let pr = unsafe { &*pr_ptr };
    if pr.null_leaf >= 0 {
        let mut cv: CColView = unsafe { core::mem::zeroed() };
        let nl_lf = pr.null_leaf;
        let st = unsafe {
            host_try_copy(
                || {
                    let v = crate::f2d_storage_ffi::view_api::sift_f2_rowbuf_view(rb.cast(), nl_lf);
                    ptr::copy_nonoverlapping(
                        (&raw const v).cast::<u8>(),
                        (&raw mut cv).cast::<u8>(),
                        size_of::<CColView>(),
                    );
                },
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let nl = unsafe { *cv.isnull.add(row as usize) };
        let tg = if cv.tag.is_null() {
            0
        } else {
            unsafe { *cv.tag.add(row as usize) }
        };
        let mut ok = false;
        let st2 = unsafe { pred_null_match(p, nl, tg, &mut ok, err) };
        if st2 == SiftStatus::Ok {
            unsafe { *ok_out = ok };
        }
        return st2;
    }
    let mut mt = false;
    let st = unsafe {
        pred_match(
            p,
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            rb,
            row,
            &mut mt,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = mt };
    }
    st
}

pub(crate) unsafe fn sift_pg_pred_filter(
    p_in: *mut c_void,
    s_in: *mut c_void,
    v_in: *const c_void,
    at: *const u16,
    r_in: *mut c_void,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = p_in.cast::<CScopeParts>();
    let s = s_in.cast::<CScopeSlot>();
    let v = v_in.cast::<CGranuleView>();
    let r = unsafe { &mut *r_in.cast::<CScopeRowsFull>() };
    let pr = unsafe { &*(*p).predicate.cast::<ScopePredicate>() };
    let store = unsafe { &*(*p).store.cast::<CF2Store>() };
    let cols = unsafe { (*store.schema).cols };
    if pr.null_leaf >= 0 {
        let mut ph = -1i32;
        let st = unsafe { pred_lf(p, s, pr.null_leaf, &mut ph, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let flags = unsafe {
            let chunks = (*v).hdr.add(1).cast::<CChunkRef>();
            (*chunks.add((ph + 1) as usize)).flags
        };
        let fast =
            super::super::cfg_hooks_ffi::sift_rs_f2b_cfg_null_filter_fast(flags, pr.want_null);
        if fast >= 0 {
            unsafe { *any_out = fast != 0 };
            return SiftStatus::Ok;
        }
        let d = unsafe { &*cols.add(pr.null_leaf as usize) };
        let rn = r.n.max(1) as usize;
        let ex = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), rn, 0, false, err) }
            .cast::<u8>();
        if ex.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut ch = [0u64; 11]; // SiftChunk (88 bytes)
        let oa = match unsafe {
            super::pg_b_call(
                36,
                5,
                &[v.cast_mut().cast(), ch.as_mut_ptr().cast()],
                &[],
                &[i64::from(ph)],
                err,
            )
        } {
            Ok(a) => a,
            Err(st) => return st,
        };
        let ch_nrows = oa.u[1] as usize;
        let exc_entries = oa.p[2].cast::<VariantExcEntry>();
        let exc_n = oa.i[1].max(0) as usize;
        let mut tg = if !exc_entries.is_null() {
            let mut buf = vec![0u8; ch_nrows.max(1)];
            for i in 0..exc_n {
                let ent = unsafe { *exc_entries.add(i) };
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
            let mut ca = F2ScopeArgs::default();
            ca.u[0] = 7;
            ca.p[0] = ch.as_mut_ptr().cast();
            unsafe { pg_b(36, &mut ca, err) }
        };
        for i in 0..r.n as usize {
            let rw = if at.is_null() {
                i as u32
            } else {
                u32::from(unsafe { *at.add(i) })
            };
            let mut va = F2ScopeArgs::default();
            va.u[0] = 6;
            va.p[0] = ch.as_mut_ptr().cast();
            va.u[1] = u64::from(rw);
            let st3 = unsafe { pg_b(36, &mut va, err) };
            if st3 != SiftStatus::Ok {
                let _ = close_ch(&mut ch, err);
                return st3;
            }
            valid[i] = va.u[2] != 0;
            if let (Some(t), Some(rt)) = (tg.as_ref(), rtg.as_mut()) {
                rt[i] = t[rw as usize];
            }
        }
        let st4 = close_ch(&mut ch, err);
        if st4 != SiftStatus::Ok {
            return st4;
        }
        let fres = unsafe {
            super::super::cfg_hooks_ffi::sift_rs_f2b_cfg_null_filter_rows(
                d.col_type,
                sift_pg_store_is_table((*p).store),
                pr.want_null,
                r.excluded,
                valid.as_ptr(),
                rtg.as_ref().map_or(ptr::null(), Vec::as_ptr),
                r.n,
                ex,
            )
        };
        if fres < 0 {
            return unsafe {
                pg_err_a(
                    11,
                    c"value in column".as_ptr().cast(),
                    d.name.cast(),
                    0,
                    0,
                    0,
                    err,
                )
            };
        }
        r.excluded = ex;
        unsafe { *any_out = fres != 0 };
        let _ = tg.take();
        return SiftStatus::Ok;
    }
    let ncols = store.ncols.max(1) as usize;
    let mut vs = vec![unsafe { core::mem::zeroed::<CColView>() }; ncols];
    let ex = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            r.n.max(1) as usize,
            0,
            false,
            err,
        )
    }
    .cast::<u8>();
    if ex.is_null() {
        return SiftStatus::ErrOom;
    }
    let vnrows = i32::from(unsafe { (*(*v).hdr).nrows });
    let natts = p_list_len(pr.atts as usize as u64);
    for idx in 0..natts {
        let att = crate::planner_ir_ffi::pl_cte_leaf::p_list_nth_int(pr.atts as usize as u64, idx);
        let lf = unsafe { *pr.leaves.add(att as usize) };
        let ln = unsafe { sift_pg_col_value_lanes(cols.add(lf as usize)) };
        for k in 0..ln {
            let mut ph = -1i32;
            let st = unsafe { pred_lf(p, s, lf + k, &mut ph, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let dst = unsafe { vs.as_mut_ptr().add((lf + k) as usize) };
            let rn = r.n;
            let st2 = unsafe {
                host_try_copy(
                    || {
                        let cv = crate::f2d_storage_ffi::view_api::sift_f2_decode_view(
                            cols.add((lf + k) as usize).cast(),
                            v.cast(),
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
                    },
                    err,
                )
            };
            if st2 != SiftStatus::Ok {
                return st2;
            }
        }
    }
    for i in 0..r.n as usize {
        let prev = !r.excluded.is_null() && unsafe { *r.excluded.add(i) } != 0;
        let excl = if prev {
            true
        } else {
            let rw = if at.is_null() {
                i as i32
            } else {
                i32::from(unsafe { *at.add(i) })
            };
            let mut mt = false;
            let st = unsafe { pred_match(p, vs.as_ptr(), s, v, ptr::null(), rw, &mut mt, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            !mt
        };
        unsafe { *ex.add(i) = u8::from(excl) };
    }
    r.excluded = ex;
    unsafe { *any_out = true };
    SiftStatus::Ok
}

/* ---- Tuplesort Orchestration ---- */

pub(crate) unsafe fn sift_pg_mm_sort_begin(
    work_kb: i32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.i[0] = i64::from(work_kb);
    unsafe {
        *out = ptr::null_mut();
        let st = pg_b(37, &mut a, err);
        *out = a.p[0];
        st
    }
}

pub(crate) unsafe fn sift_pg_mm_sort_put_rec(
    sort: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    cnt: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = sort;
    a.p[1] = m.cast_mut().cast();
    a.u[1] = cnt;
    unsafe { pg_b(37, &mut a, err) }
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
    let mut pa = F2ScopeArgs::default();
    pa.u[0] = 2;
    pa.p[0] = sort;
    let st = unsafe { pg_b(37, &mut pa, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut im = Vec::<CSiftScopeMapMeasure>::with_capacity(64);
    let mut ic = Vec::<u64>::with_capacity(64);
    loop {
        let mut rec: CSiftScopeMapMeasure = unsafe { core::mem::zeroed() };
        let mut ga = F2ScopeArgs::default();
        ga.u[0] = 3;
        ga.p[0] = sort;
        ga.p[1] = (&raw mut rec).cast();
        let st2 = unsafe { pg_b(37, &mut ga, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if ga.u[1] == 0 {
            break;
        }
        im.push(rec);
        ic.push(ga.u[2]);
    }
    let mut ea = F2ScopeArgs::default();
    ea.u[0] = 4;
    ea.p[0] = sort;
    let st3 = unsafe { pg_b(37, &mut ea, err) };
    if st3 != SiftStatus::Ok {
        return st3;
    }
    unsafe { super::pg_alloc_pair_copy(&im, &ic, im_out, ic_out, n_out, err) }
}
