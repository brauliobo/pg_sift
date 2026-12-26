//! Spill pricing, key sampling, open-unit spillover, and scope reporting for
//! Format 1 index build (`src/host_pg/f1_leaf_a1.c` op 2).

use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{
    SiftColRowC, SiftColRowRefC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim,
};
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::open_orch::{
    sift_rs_colb_key_leaf, sift_rs_colb_key_of, sift_rs_colb_make_room, sift_rs_colb_open_allowed,
    sift_rs_colb_open_finish, sift_rs_colb_open_take_held, sift_rs_colb_spill_leaf_of,
};
use crate::r3_f1_bm_ffi::build::orch::{
    sift_rs_colb_spill_batch, sift_rs_colb_spill_finish_drain, sift_rs_colb_spill_row_bytes,
};
use crate::r3_f1_bm_ffi::build::pg_build_ops::{
    ColBuild, ColSpill, F1_ROWFILE_BLOCK_MAX, F1_ROWFILE_BLOCK_MIN, SCOPE_ROWS_FACTOR,
    SIFT_DIR_WIDE_MAX_I32, SIFT_MEM_MIN_MAINT_BYTES, SIFT_SB_PAGES, SIFT_SB_SHIFT, StringInfoDataC,
    build_env_info, col_rel_info, colb_spill_fits_cb, colb_spill_run_cb, colb_switch_mcxt_cb,
    pg_cbatch_add, pg_make_row, pg_mem_assert_within, pg_mem_init_sub, pg_rel_nblocks,
};
use crate::r3_f1_bm_ffi::build::pg_build_run::colb_write_run;
use crate::r3_f1_bm_ffi::build::pg_choices_par::col_final_name_impl;
use crate::r3_f1_bm_ffi::build::pg_choices_par::sift_colb_peak_note;
use crate::r3_f1_bm_ffi::build::run::sift_rs_colb_budget;
use crate::r3_f1_bm_ffi::build::spill_orch::{
    sift_rs_colb_scope_report_msg, sift_rs_colb_scope_say_rollup, sift_rs_colb_spill_start_run,
};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::pg_req_a::{ERRCODE_PROGRAM_LIMIT_EXCEEDED, SiftF1APgReq};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, cur_mcxt, dir_read_snap, mcxt_allocated, mcxt_create, mcxt_delete, mcxt_reset,
    mcxt_switch, opt_str, palloc_cur, pfree,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{pg_error, repalloc};
use crate::r3_f1_bm_ffi::root::spool_driver_ffi::{
    sift_rs_chunkplan_make, sift_rs_chunkplan_row_bytes,
};
use crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_member;
use crate::r3_f1_bm_ffi::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{ColSegWriter, sift_colw_set_index_rows};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};
use crate::r3_f1_ct_ffi::core_f1_eng::sift_colk_run_rows;
use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_new_gen;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

unsafe fn temp_room() -> (f64, i32) {
    let mut r = SiftF1APgReq::sub(2).i(1, 0);
    // SAFETY: queries `statvfs` on temp tablespaces.
    unsafe { call1_infallible(2, &mut r) };
    let mut room = r.f64s[0];
    let n = r.i32s[2].max(1);
    #[cfg(feature = "testing")]
    {
        let ov = crate::r3_f1_bm_ffi::build::sift_test_col_temp_free_kb.load(Ordering::Relaxed);
        if ov >= 0 {
            room = f64::from(ov) * 1024.0;
        }
    }
    let scaled = if room < 0.0 {
        -1.0
    } else {
        room * f64::from(n) / 2.0
    };
    (scaled, r.i32s[3])
}

pub(super) unsafe fn spill_fits_raw(need: f64, limit: &mut f64, room: &mut f64) -> bool {
    let (rm, tfl) = unsafe { temp_room() };
    *room = rm;
    *limit = if tfl >= 0 {
        f64::from(tfl) * 1024.0
    } else {
        -1.0
    };
    (*limit < 0.0 || need <= *limit) && (*room < 0.0 || need <= *room)
}

pub(super) unsafe fn colb_spill_fits(need: f64, allowed: &mut f64) -> bool {
    let mut l = 0.0;
    let mut r = 0.0;
    let f = unsafe { spill_fits_raw(need, &mut l, &mut r) };
    *allowed = if l < 0.0 {
        r
    } else if r < 0.0 {
        l
    } else {
        l.min(r)
    };
    f
}

unsafe fn spill_run_cap(run_cap: usize) -> usize {
    #[cfg(feature = "testing")]
    {
        let ov = crate::r3_f1_bm_ffi::build::sift_test_col_spill_run_kb.load(Ordering::Relaxed);
        if ov > 0 {
            return ov as usize * 1024;
        }
    }
    let env = unsafe { build_env_info() };
    run_cap
        .max(SIFT_MEM_MIN_MAINT_BYTES)
        .min(env.max_alloc_size / 4 * 3)
}

struct PriceState {
    cr: *mut c_void,
    batch: *mut SiftColBatchC,
    cx: *mut HostMemCtx,
    tmpcx: *mut HostMemCtx,
    last: CItemPointerData,
    stride: u32,
    seen: u32,
    n: u32,
}

pub(super) unsafe fn price_cb_impl(
    state: *mut c_void,
    tid: *const CItemPointerData,
    values: *const usize,
    isnull: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: `state` is `&mut PriceState`.
    let p = unsafe { &mut *state.cast::<PriceState>() };
    p.seen += 1;
    if p.seen % p.stride != 0
        || p.n == 16384
        || unsafe { mcxt_allocated(p.cx, false) } > (8i64 << 20)
    {
        return Ok(());
    }
    let t = unsafe { &*tid };
    let t_key = crate::r3_f1_ws_ffi::amscan::tid_to_key_d(t);
    let l_key = crate::r3_f1_ws_ffi::amscan::tid_to_key_d(&p.last);
    if t_key <= l_key {
        return Ok(());
    }
    p.last = *t;
    let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
    unsafe {
        pg_make_row(p.cr, tid, values, isnull, &mut row, p.tmpcx)?;
        pg_cbatch_add(p.batch, &row)?;
        p.n += 1;
        mcxt_reset(p.tmpcx);
    }
    Ok(())
}

pub(super) unsafe fn colb_spill_price(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    total_rows: u64,
) -> Result<f64, SiftError> {
    let nb = unsafe { pg_rel_nblocks(heap)? };
    let nsb = nb.div_ceil(SIFT_SB_PAGES);
    let take = nsb.min(16);
    let cx = unsafe { mcxt_create(cur_mcxt(), c"sift_col build price", false)? };
    let old = unsafe { mcxt_switch(cx) };
    let res = (|| -> Result<f64, SiftError> {
        let cr = unsafe { col_rel_info(index, cx)? };
        let tmpcx = unsafe { mcxt_create(cx, c"sift_col build price row", true)? };
        let share = unsafe { sift_rs_colb_budget(1) };
        let mut p = PriceState {
            cr: cr.cr,
            batch: ptr::null_mut(),
            cx,
            tmpcx,
            last: CItemPointerData {
                bi_hi: 0,
                bi_lo: 0,
                ip_posid: 0,
            },
            stride: ((total_rows as f64 / f64::from(nsb.max(1)) * f64::from(take)) / 16384.0)
                .max(1.0) as u32,
            seen: 0,
            n: 0,
        };
        let mut held: Vec<*mut SiftColBatchC> = Vec::with_capacity(take as usize);
        for i in 0..take {
            let st = ((u64::from(i) * u64::from(nsb) / u64::from(take)
                + u64::from(nsb) / u64::from(take) / 2)
                * u64::from(SIFT_SB_PAGES)) as u32;
            if st >= nb {
                continue;
            }
            p.batch = unsafe { sift_cbatch_create(cx, cr.schema) };
            unsafe { sift_cbatch_reset(p.batch, st >> SIFT_SB_SHIFT) };
            p.last = CItemPointerData {
                bi_hi: 0,
                bi_lo: 0,
                ip_posid: 0,
            };
            let mut rs = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 1)
                .p(0, heap)
                .p(1, index)
                .p(2, info)
                .p(3, ptr::from_mut(&mut p).cast())
                .u(0, st)
                .u(1, SIFT_SB_PAGES.min(nb - st));
            unsafe { call1(2, &mut rs)? };
            held.push(p.batch);
        }
        let mut refs: Vec<SiftColRowRefC> = Vec::with_capacity(16384);
        for &hb in &held {
            let nr = unsafe { (*hb).nrows };
            for r in 0..nr {
                refs.push(SiftColRowRefC { b: hb, row: r });
            }
        }
        let n = refs.len() as u32;
        let alloc_bytes = unsafe { mcxt_allocated(cx, true).max(1) } as f64;
        let rc = unsafe { spill_run_cap(share) } as f64;
        let nr = (((4.0 * total_rows as f64) / ((rc * f64::from(n) / alloc_bytes).max(1.0))).ceil())
            .clamp(3.0, 512.0) as c_int;
        let mut plan: *mut c_void = ptr::null_mut();
        if n > 0 {
            let mut eb = SiftErrBuf::zeroed();
            let st = unsafe {
                sift_rs_chunkplan_make(cr.schema, refs.as_ptr(), n, nr, share, &mut plan, &mut eb)
            };
            check_host_st(st, &eb)?;
        }
        let mut pr = 0.0f64;
        if !plan.is_null() {
            pr = unsafe { sift_rs_chunkplan_row_bytes(plan) };
        } else if n > 0 {
            let const_arr: Vec<*const SiftColBatchC> =
                held.iter().map(|&b| b.cast_const()).collect();
            let mut scr = StringInfoDataC {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
            };
            let mut eb = SiftErrBuf::zeroed();
            let st = unsafe {
                crate::r3_col_ffi::pg_prim::sift_cpg_strinfo_init(
                    ptr::from_mut(&mut scr).cast(),
                    &mut eb,
                )
            };
            check_host_st(st, &eb)?;
            let blk_sz =
                (share / (nr as usize * 2)).clamp(F1_ROWFILE_BLOCK_MIN, F1_ROWFILE_BLOCK_MAX);
            let st2 = unsafe {
                sift_rs_colb_spill_row_bytes(
                    cr.schema,
                    const_arr.as_ptr(),
                    const_arr.len() as c_int,
                    u64::from(n),
                    blk_sz,
                    ptr::from_mut(&mut scr).cast(),
                    &mut pr,
                    &mut eb,
                )
            };
            if !scr.data.is_null() {
                unsafe { pfree(scr.data.cast()) };
            }
            check_host_st(st2, &eb)?;
        }
        Ok(pr)
    })();
    unsafe {
        mcxt_switch(old);
        mcxt_delete(cx);
    }
    res
}

unsafe fn colb_open_take_held(b: &mut ColBuild) -> Result<(), SiftError> {
    let arr: Vec<*mut SiftColBatchC> = core::mem::take(&mut b.held);
    let env = b.writer_env();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_colb_open_take_held(
            &env,
            b.open.cast(),
            arr.as_ptr(),
            arr.len() as c_int,
            b.heldcxt,
            &mut eb,
        )
    };
    check_host_st(st, &eb)?;
    b.held_rows = 0;
    Ok(())
}

pub(super) unsafe fn colb_open_finish(b: &mut ColBuild) -> Result<(), SiftError> {
    let env = b.writer_env();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_rs_colb_open_finish(&env, b.open.cast(), &mut eb) };
    check_host_st(st, &eb)?;
    b.open = ptr::null_mut();
    Ok(())
}

pub(super) unsafe fn colb_make_room(b: &mut ColBuild) -> Result<(), SiftError> {
    let env = b.writer_env();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_rs_colb_make_room(&env, &mut eb) };
    check_host_st(st, &eb)
}

pub(super) unsafe fn colb_spill_start(b: &mut ColBuild) -> Result<bool, SiftError> {
    let leaf = if b.shared {
        -1
    } else {
        unsafe { sift_rs_colb_key_leaf(b.r.schema, b.r.cut, b.r.ncut) }
    };
    if leaf < 0 || b.ksample.is_null() || b.entries == 0 || b.held_rows == 0 {
        return Ok(false);
    }
    #[cfg(feature = "testing")]
    if crate::r3_f1_bm_ffi::build::sift_test_col_build_runs_overlap.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let fname = unsafe { col_final_name_impl(b.index)? };
    let mut s = Box::new(ColSpill {
        g: crate::r3_f1_bm_ffi::build::ColRangesC {
            n: 0,
            leaf: 0,
            def: ptr::null(),
            bound: ptr::null_mut(),
            single: ptr::null_mut(),
        },
        cx: ptr::null_mut(),
        plan: ptr::null_mut(),
        chunk: ptr::null_mut(),
        file: ptr::null_mut(),
        rows: ptr::null_mut(),
        scratch: StringInfoDataC {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
        },
    });
    let mut op: *mut c_void = ptr::null_mut();
    let mut started = false;
    let mut eb = SiftErrBuf::zeroed();
    let open_ok = sift_rs_colb_open_allowed(b.shared, b.scope_leaf, b.btree != 0);
    let rcap = unsafe { spill_run_cap(b.run_cap) };
    unsafe extern "C" fn rs_colk_run_rows(
        index: *mut c_void,
        in_b: *const *mut SiftColBatchC,
        n: c_int,
    ) -> u32 {
        unsafe { sift_colk_run_rows(index, in_b.cast(), n) }
    }
    let st = unsafe {
        sift_rs_colb_spill_start_run(
            b.index,
            fname,
            b.cxt,
            b.heldcxt,
            b.r.schema,
            leaf,
            b.scope_leaf,
            b.budget,
            rcap,
            b.entries,
            b.ksample,
            b.nksample,
            b.held.as_ptr(),
            b.held.len() as c_int,
            b.held_rows,
            open_ok,
            colb_spill_fits_cb,
            rs_colk_run_rows,
            &mut s.g,
            ptr::addr_of_mut!(op).cast(),
            &mut s.cx,
            &mut s.plan,
            &mut s.chunk,
            &mut s.file,
            &mut s.rows,
            ptr::addr_of_mut!(s.scratch).cast(),
            &mut b.spill_aim,
            &mut b.spill_run_rows,
            &mut started,
            &mut eb,
        )
    };
    check_host_st(st, &eb)?;
    if !started {
        return Ok(false);
    }
    if !op.is_null() {
        b.open = op;
        unsafe { colb_open_take_held(b)? };
        return Ok(true);
    }
    b.spill = Some(s);
    b.held.clear();
    b.held_rows = 0;
    b.trimmed = 0;
    Ok(true)
}

pub(super) unsafe fn r3_spill_run(b: &mut ColBuild) -> Result<(), SiftError> {
    if unsafe { (*b.batch).nrows } == 0 {
        return Ok(());
    }
    unsafe { sift_cbatch_trim(b.batch) };
    b.held.clear();
    b.held.push(b.batch);
    b.held_rows = u64::from(unsafe { (*b.batch).nrows });
    unsafe { colb_write_run(b, false)? };
    b.batch = unsafe { sift_cbatch_create(b.heldcxt, b.r.schema) };
    unsafe {
        (*b.batch).keyed = true;
        (*b.batch).unsorted = true;
    }
    Ok(())
}

pub(super) unsafe fn colb_spill_batch(
    b: &mut ColBuild,
    batch: *const SiftColBatchC,
) -> Result<(), SiftError> {
    let s = b.spill.as_ref().expect("colb_spill_batch without spill");
    let mut mt = SiftMemTrackerC::default();
    unsafe { pg_mem_init_sub(&mut mt, c"col_build_spool", s.cx, sift_rs_colb_budget(1))? };
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_colb_spill_batch(&s.g, s.cx, s.plan, s.chunk, s.file, s.rows, batch, &mut eb)
    };
    check_host_st(st, &eb)?;
    if !s.plan.is_null() {
        unsafe { pg_mem_assert_within(&mut mt)? };
    }
    Ok(())
}

pub(super) unsafe fn colb_spill_finish(b: &mut ColBuild) -> Result<(), SiftError> {
    let s = b.spill.take().expect("colb_spill_finish without spill");
    let ncols = unsafe { (*b.r.schema).ncols } as usize;
    let rcx = unsafe { mcxt_create(b.cxt, c"sift_col build range row", false)? };
    b.spill_final = true;
    let old = unsafe { mcxt_switch(b.cxt) };
    let row_val_res = unsafe { palloc_cur(ncols * size_of::<SiftColValueC>(), false) };
    let row_elem_res = unsafe { palloc_cur((ncols + 1) * size_of::<*mut SiftColValueC>(), true) };
    unsafe { mcxt_switch(old) };
    let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
    row.val = row_val_res?.cast();
    row.elem = row_elem_res?.cast();
    unsafe { mcxt_reset(b.heldcxt) };
    b.held.clear();
    b.held_rows = 0;
    b.trimmed = 0;
    b.batch = unsafe { sift_cbatch_create(b.heldcxt, b.r.schema) };
    unsafe {
        (*b.batch).keyed = true;
        (*b.batch).unsorted = true;
    }
    let mut eb = SiftErrBuf::zeroed();
    let b_ptr: *mut c_void = ptr::from_mut(b).cast();
    let st = unsafe {
        sift_rs_colb_spill_finish_drain(
            s.g.n,
            !s.plan.is_null(),
            s.chunk,
            s.file,
            s.rows,
            b.spill_run_rows,
            rcx,
            &mut row,
            &raw mut b.batch,
            colb_spill_run_cb,
            colb_switch_mcxt_cb,
            b_ptr,
            &mut eb,
        )
    };
    if s.plan.is_null() && !s.scratch.data.is_null() {
        unsafe { pfree(s.scratch.data.cast()) };
    }
    unsafe {
        mcxt_delete(s.cx);
        mcxt_delete(rcx);
    }
    check_host_st(st, &eb)
}

#[inline]
fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

#[inline]
fn sample_next(at: u64, stride: u32) -> u64 {
    at + 1 + fmix64(at) % (2 * u64::from(stride) - 1)
}

struct SampleKeys {
    b: *mut ColBuild,
    leaf: c_int,
    scope: c_int,
    att: i16,
    typid: u32,
    keys: *mut i64,
    n: u32,
    cap: u32,
    rows: u64,
    entries: u64,
}

struct SampleState {
    b: *mut ColBuild,
    stride: u32,
    seen: u64,
    next: u64,
    of: Vec<SampleKeys>,
    row: *mut u32,
    key: *mut i64,
    rowcap: u32,
    cx: *mut HostMemCtx,
}

pub(super) unsafe fn sample_cb_impl(
    state: *mut c_void,
    tid: *const CItemPointerData,
    values: *const usize,
    isnull: *const bool,
) -> Result<(), SiftError> {
    let sm = unsafe { &mut *state.cast::<SampleState>() };
    let s = sm.seen;
    sm.seen += 1;
    if s != sm.next {
        return Ok(());
    }
    sm.next = sample_next(sm.next, sm.stride);
    let b = unsafe { &*sm.b };
    for k in &mut sm.of {
        if k.scope < 0 {
            let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
            unsafe { pg_make_row(b.r.cr, tid, values, isnull, &mut row, sm.cx)? };
            let v = unsafe { &*row.val.add(k.leaf as usize) };
            if !v.isnull && !v.overflow && k.n < k.cap {
                let def = unsafe { (*b.r.schema).cols.add(k.leaf as usize) };
                let kv = unsafe { sift_rs_colb_key_of(def, v) };
                unsafe { *k.keys.add(k.n as usize) = kv };
                k.n += 1;
            }
        } else if !unsafe { *isnull.add((k.att - 1) as usize) } {
            let old = unsafe { mcxt_switch(b.cxt) };
            let mut m = 0i64;
            let mut n = 0u32;
            let mut eb = SiftErrBuf::zeroed();
            let st1 = unsafe {
                sift_rs_scope_fill_member(
                    b.sfill,
                    k.scope,
                    k.typid,
                    *values.add((k.att - 1) as usize),
                    &mut m,
                    &mut eb,
                )
            };
            let st2 = if st1 == SiftStatus::Ok {
                unsafe {
                    sift_rs_scope_fill_expand(
                        b.sfill,
                        k.scope,
                        &m,
                        ptr::null(),
                        1,
                        &mut sm.row,
                        &mut sm.key,
                        &mut sm.rowcap,
                        &mut n,
                        &mut eb,
                    )
                }
            } else {
                st1
            };
            unsafe { mcxt_switch(old) };
            check_host_st(st2, &eb)?;
            k.rows += 1;
            k.entries += u64::from(n);
            for j in 0..n {
                if k.n >= k.cap {
                    break;
                }
                unsafe { *k.keys.add(k.n as usize) = *sm.key.add(j as usize) };
                k.n += 1;
            }
        }
    }
    unsafe { mcxt_reset(sm.cx) };
    Ok(())
}

unsafe fn sample_add(
    sm: &mut SampleState,
    b: *mut ColBuild,
    scope: c_int,
) -> Result<(), SiftError> {
    let br = unsafe { &*b };
    let leaf = unsafe { sift_rs_colb_key_leaf(br.r.schema, br.r.cut, br.r.ncut) };
    let (att, typid, cap) = if scope >= 0 {
        let root_b = unsafe { &*sm.b };
        let sl = unsafe { *root_b.r.scope_leaf.add(scope as usize) };
        let attno = unsafe { (*(*root_b.r.schema).cols.add(sl as usize)).attno };
        let mut rtd = SiftF1APgReq::sub(i32::from(attno)).p(0, root_b.index);
        unsafe { call3(4, &mut rtd)? };
        (attno, rtd.u32s[0], (100_000 * SCOPE_ROWS_FACTOR) as u32)
    } else {
        (0, 0, 200_000)
    };
    let old = unsafe { mcxt_switch(br.cxt) };
    let keys_res = unsafe { palloc_cur(cap as usize * size_of::<i64>(), false) };
    unsafe { mcxt_switch(old) };
    sm.of.push(SampleKeys {
        b,
        leaf,
        scope,
        att,
        typid,
        keys: keys_res?.cast(),
        n: 0,
        cap,
        rows: 0,
        entries: 0,
    });
    Ok(())
}

pub(super) unsafe fn colb_spill_sample(
    b: &mut ColBuild,
    heap: *mut c_void,
    info: *mut c_void,
) -> Result<(), SiftError> {
    let nb = unsafe { pg_rel_nblocks(heap)? };
    let nsb = nb.div_ceil(SIFT_SB_PAGES);
    let b_ptr: *mut ColBuild = b;
    let mut sm = SampleState {
        b: b_ptr,
        stride: 1,
        seen: 0,
        next: 0,
        of: Vec::new(),
        row: ptr::null_mut(),
        key: ptr::null_mut(),
        rowcap: 0,
        cx: ptr::null_mut(),
    };
    if b.r.key_cut
        && !b.shared
        && unsafe {
            sift_rs_colb_spill_leaf_of(
                b.r.schema,
                b.r.cut,
                b.r.ncut,
                u64::from(nb),
                b.total_rows,
                b.budget,
            )
        } >= 0
    {
        unsafe { sample_add(&mut sm, b_ptr, -1)? };
    }
    for s in 0..b.scopes.len() {
        let sb: *mut ColBuild = &mut *b.scopes[s];
        let sbr = unsafe { &*sb };
        if !sbr.shared
            && unsafe {
                sift_rs_colb_spill_leaf_of(
                    sbr.r.schema,
                    sbr.r.cut,
                    sbr.r.ncut,
                    u64::from(nb) * SCOPE_ROWS_FACTOR,
                    sbr.total_rows,
                    sbr.budget,
                )
            } >= 0
        {
            unsafe { sample_add(&mut sm, sb, s as c_int)? };
        }
    }
    if sm.of.is_empty() {
        return Ok(());
    }
    let take = nsb.min(512);
    sm.stride = ((b.total_rows as f64 / f64::from(nsb.max(1)) * f64::from(take)) / 100_000.0)
        .max(1.0) as u32;
    sm.cx = unsafe { mcxt_create(b.cxt, c"sift_col build sample", true)? };
    for i in 0..take {
        let st = ((u64::from(i) * u64::from(nsb) / u64::from(take)
            + u64::from(nsb) / u64::from(take) / 2)
            * u64::from(SIFT_SB_PAGES)) as u32;
        if st < nb {
            let mut rs = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 2)
                .p(0, heap)
                .p(1, b.index)
                .p(2, info)
                .p(3, ptr::from_mut(&mut sm).cast())
                .u(0, st)
                .u(1, SIFT_SB_PAGES.min(nb - st));
            if let Err(e) = unsafe { call1(2, &mut rs) } {
                unsafe { mcxt_delete(sm.cx) };
                return Err(e);
            }
        }
    }
    unsafe { mcxt_delete(sm.cx) };
    for k in &mut sm.of {
        if k.n > 1 {
            // SAFETY: `k.keys[..k.n]` is initialized.
            unsafe { core::slice::from_raw_parts_mut(k.keys, k.n as usize) }.sort_unstable();
        }
        let kb = unsafe { &mut *k.b };
        kb.ksample = k.keys;
        kb.nksample = k.n;
        if k.scope >= 0 && k.rows > 0 {
            kb.entries = (kb.total_rows as f64 * k.entries as f64 / k.rows as f64) as u64;
        }
    }
    Ok(())
}

pub(crate) unsafe fn sift_r3_ch_scope_report(
    index: *mut c_void,
    r_p: *const c_void,
    s: c_int,
    rows: u64,
    entries: u64,
    before: u64,
    added: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let cr = if r_p.is_null() {
            unsafe { col_rel_info(index, ptr::null_mut())? }
        } else {
            unsafe { col_rel_info(index, ptr::null_mut())? }
        };
        let sl = unsafe { *cr.scope_leaf.add(s as usize) };
        let path_c = unsafe { CStr::from_ptr((*(*cr.schema).cols.add(sl as usize)).path) };
        let path_s = path_c.to_str().unwrap_or("");
        let stripped = path_s.strip_suffix("#scope").unwrap_or(path_s);
        let cwhat = crate::r3_f1_bm_ffi::root::a3_ops::cstr_of(stripped);
        let mut rsp = SiftF1APgReq::sub(0).i(1, 5).p(0, index).i(2, s);
        unsafe { call1(2, &mut rsp)? };
        let limit = rsp.f64s[0];
        let mut eb2 = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_rs_colb_scope_report_msg(
                cwhat.as_ptr(),
                limit,
                rows,
                entries,
                before,
                added,
                &mut eb2,
            )
        };
        check_host_st(st, &eb2)
    })();
    status_from_res(res, eb)
}

pub(super) unsafe fn segs_sum(segs: *const SiftSegEntry, n: c_int, bytes: bool) -> u64 {
    let mut sum = 0u64;
    for i in 0..n as usize {
        // SAFETY: `i < n`.
        let e = unsafe { &*segs.add(i) };
        sum += if bytes { e.bytes } else { e.ndocs };
    }
    sum
}

pub(super) unsafe fn colb_scope_say_rollup(index: *mut c_void) -> Result<(), SiftError> {
    let (snap, segs, nsegs, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 0, false, false)? };
    let res = (|| -> Result<(), SiftError> {
        let fname = unsafe { col_final_name_impl(index)? };
        let rcols = unsafe { opt_str(index, 8) };
        let nblks = unsafe { pg_rel_nblocks(index)? };
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_rs_colb_scope_say_rollup(
                index,
                fname,
                rcols,
                cur_mcxt(),
                segs,
                nsegs,
                f64::from(nblks) * 8192.0,
                &mut eb,
            )
        };
        check_host_st(st, &eb)
    })();
    if !snap.is_null() {
        unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
    }
    res
}

pub(super) unsafe fn colb_segs_room(b: &mut ColBuild, n: c_int) -> Result<(), SiftError> {
    if b.nsegs + n <= b.segcap {
        return Ok(());
    }
    if b.segs_fixed || b.nsegs + n > SIFT_DIR_WIDE_MAX_I32 {
        let lim = b.segcap.min(SIFT_DIR_WIDE_MAX_I32);
        return unsafe {
            pg_error(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                &format!("sift_col build needs more than {lim} segments"),
                None,
                Some("Raise maintenance_work_mem: each segment holds up to half of it."),
            )
        };
    }
    let ncap = (b.segcap * 2).max(b.nsegs + n).min(SIFT_DIR_WIDE_MAX_I32);
    let np = unsafe { repalloc(b.segs.cast(), ncap as usize * size_of::<SiftSegEntry>())? };
    b.segs = np.cast();
    b.segcap = ncap;
    Ok(())
}

pub(super) unsafe fn next_gen(b: &ColBuild) -> Result<u64, SiftError> {
    if b.shared || !b.lvl.is_null() || b.metagen {
        let mut g = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe { sift_rs_f1_store_new_gen(b.index, &mut g, &mut eb) };
        check_host_st(st, &eb)?;
        Ok(g)
    } else {
        Ok((b.nsegs + 1) as u64)
    }
}

pub(super) unsafe fn colb_writer_begin(
    b: &mut ColBuild,
    budget: usize,
) -> Result<*mut ColSegWriter, SiftError> {
    b.wcxt = unsafe { mcxt_create(b.cxt, c"sift_col build segment", false)? };
    let gen_id = unsafe { next_gen(b)? };
    let minor = crate::r3_f1_bm_ffi::root::am::sift_col_format_minor
        .load(core::sync::atomic::Ordering::Relaxed);
    let mut w: *mut ColSegWriter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_colw_begin(
            b.wt,
            gen_id,
            b.r.schema,
            b.r.policy.cast(),
            minor,
            b.wcxt,
            budget,
            &mut w,
            &mut eb,
        )
    };
    check_host_st(st, &eb)?;
    if !b.fill.is_null() {
        let st2 = unsafe { sift_rs_colw_set_fill(w, b.fill.cast(), &mut eb) };
        check_host_st(st2, &eb)?;
    }
    unsafe { sift_colw_set_index_rows(w, b.total_rows) };
    let st3 = unsafe { sift_rs_colw_set_preagg(w, b.r.pagg, &mut eb) };
    check_host_st(st3, &eb)?;
    let st4 = unsafe { sift_rs_colw_set_keyed(w, b.aim, b.r.cut, b.r.ncut, &mut eb) };
    check_host_st(st4, &eb)?;
    Ok(w)
}

pub(super) unsafe fn end_segment(b: &mut ColBuild) -> Result<(), SiftError> {
    if !b.w.is_null() {
        unsafe {
            colb_segs_room(b, 1)?;
            sift_colb_peak_note();
            let mut eb = SiftErrBuf::zeroed();
            let dst = b.segs.add(b.nsegs as usize);
            let st = sift_rs_colw_finish(b.w, dst, &mut eb);
            check_host_st(st, &eb)?;
            b.nsegs += 1;
            sift_colb_peak_note();
            mcxt_delete(b.wcxt);
            b.w = ptr::null_mut();
            b.wcxt = ptr::null_mut();
        }
    }
    Ok(())
}
