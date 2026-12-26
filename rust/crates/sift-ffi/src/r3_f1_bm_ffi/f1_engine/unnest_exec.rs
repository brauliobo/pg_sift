//! Full Rust execution driver for Format 1 LATERAL unnest (`open`, `batch`, `read`, `close`,
//! `decide_tests`, `tests_from_heap`, `un_heap_flags`, `run`, `run_arms`, parallel callbacks),
//! replacing orchestration loops and state machines previously in `f1_pg_eng_unnest_a.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::SiftF1UnitSinkC;
use crate::r3_f1_bm_ffi::f1_engine::unnest::sift_rs_eng_unnest_need_met;
use crate::r3_f1_bm_ffi::f1_engine::unnest_driver::{
    UnCountBindInC, UnCubeBindInC, un_cnt_create_impl, un_cube_create_impl,
};
use crate::r3_f1_bm_ffi::f1_engine::unnest_orch::{
    SiftAggInColC, SiftF1ElemSpecC, sift_rs_eng_unnest_apply_tests, sift_rs_eng_unnest_bq_split,
    sift_rs_eng_unnest_emit_tested, sift_rs_eng_unnest_prep_mask, sift_rs_eng_unnest_union_arm,
    sift_rs_eng_unnest_walk_bits,
};

const SIFT_AGG_XTESTS: usize = 16;
const SIFT_AGG_XSTREAMS: usize = 4;
const SIFT_UN_BATCH: u32 = 1024;
const SIFT_GATHER_NONE: u32 = u32::MAX;

// Thin PG leaf opcodes implemented in `src/host_pg/f1_pg_eng_unnest_a.c`.
const UN_OP_ALLOC_RUNS: c_int = 1;
const UN_OP_OPEN_CORE: c_int = 2;
const UN_OP_CUBE_EXTRACT: c_int = 3;
const UN_OP_SET_CUBE: c_int = 4;
const UN_OP_COUNT_EXTRACT: c_int = 5;
const UN_OP_SOURCE_OPEN: c_int = 6;
const UN_OP_SOURCE_NEXT: c_int = 7;
const UN_OP_SOURCE_CLOSE: c_int = 8;
const UN_OP_CLOSE_RUN: c_int = 9;
const UN_OP_BATCH_PREP: c_int = 10;
const UN_OP_DECIDE_EVAL: c_int = 11;
const UN_OP_DECIDE_FLAGS: c_int = 12;
const UN_OP_BATCH_WHERE_BQ: c_int = 13;
const UN_OP_BATCH_EMIT_ELEMS: c_int = 14;
const UN_OP_EMIT_PAIRS: c_int = 15;
const UN_OP_EMIT_HEAP_ROW: c_int = 16;
const UN_OP_HEAP_LOAD_BEGIN: c_int = 17;
const UN_OP_HEAP_LOAD_END: c_int = 18;
const UN_OP_HEAP_TEST_EXPR: c_int = 19;
const UN_OP_HEAP_STREAM_EVAL: c_int = 20;
const UN_OP_HEAP_EMIT_LATE: c_int = 21;
const UN_OP_HEAP_FINISH_TESTED: c_int = 22;
const UN_OP_ARM_INFO: c_int = 23;
const UN_OP_ARMS_OPEN_SHARED: c_int = 24;
const UN_OP_ARM_PROJECT: c_int = 25;
const UN_OP_ARM_OPEN_ALONE: c_int = 26;
const UN_OP_BATCH_TAGS: c_int = 27;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct UnBatchInfoC {
    pub n: c_int,
    pub words: u32,
    pub ntests: c_int,
    pub nst: c_int,
    pub nbq: c_int,
    pub has_where: bool,
    pub where_flags: bool,
    pub has_bq: bool,
    pub row_tests: bool,
    pub b_mask: *const u64,
    pub bs_mask: *mut u64,
    pub poison: *mut u64,
    pub held: *mut u64,
    pub raises: *const *const u64,
    pub bqcol: *const c_int,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub b_tags: *const u64,
    pub sp: [*const u64; SIFT_AGG_XSTREAMS],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct UnTestMetaC {
    pub needs: [c_int; SIFT_AGG_XTESTS],
    pub nullables: [bool; SIFT_AGG_XTESTS],
    pub fneed: [bool; SIFT_AGG_XTESTS],
    pub flag_used: [bool; SIFT_AGG_XTESTS],
    pub stream: [c_int; SIFT_AGG_XTESTS],
    pub has_heap_test: [bool; SIFT_AGG_XTESTS],
    pub yes_p: [*const u64; SIFT_AGG_XTESTS],
    pub kn_p: [*const u64; SIFT_AGG_XTESTS],
    pub flag_data: [*mut i64; SIFT_AGG_XTESTS],
    pub flag_valid: [*mut u64; SIFT_AGG_XTESTS],
}

impl Default for UnTestMetaC {
    fn default() -> Self {
        Self {
            needs: [0; SIFT_AGG_XTESTS],
            nullables: [false; SIFT_AGG_XTESTS],
            fneed: [false; SIFT_AGG_XTESTS],
            flag_used: [false; SIFT_AGG_XTESTS],
            stream: [0; SIFT_AGG_XTESTS],
            has_heap_test: [false; SIFT_AGG_XTESTS],
            yes_p: [ptr::null(); SIFT_AGG_XTESTS],
            kn_p: [ptr::null(); SIFT_AGG_XTESTS],
            flag_data: [ptr::null_mut(); SIFT_AGG_XTESTS],
            flag_valid: [ptr::null_mut(); SIFT_AGG_XTESTS],
        }
    }
}

use crate::r3_f1_bm_ffi::f1_engine::pg_unnest::{sift_cpg_un_arm_path_eq, sift_cpg_un_op};

#[inline]
fn un_op(op: c_int, c: &mut CpgCall) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_cpg_un_op(op, c, eb) })
}

struct WalkCtx {
    u: *mut c_void,
    b: *const c_void,
    ntests: c_int,
    nst: c_int,
    row_tests: bool,
    b_tags: *const u64,
    err: Option<SiftError>,
}

unsafe extern "C" fn walk_emit_pairs_cb(cp: *mut c_void, m: u32) {
    let ctx = unsafe { &mut *cp.cast::<WalkCtx>() };
    if ctx.err.is_some() {
        return;
    }
    let mut c = CpgCall::default();
    c.p[0] = ctx.u;
    c.u[0] = u64::from(m);
    if let Err(e) = un_op(UN_OP_EMIT_PAIRS, &mut c) {
        ctx.err = Some(e);
    }
}

unsafe extern "C" fn walk_heap_cb(cp: *mut c_void, row: u32) {
    let ctx = unsafe { &mut *cp.cast::<WalkCtx>() };
    if ctx.err.is_some() {
        return;
    }
    let res = if ctx.ntests > 0 {
        let tag = unsafe { *ctx.b_tags.add(row as usize) };
        tests_from_heap_impl(ctx.u, ctx.ntests, ctx.nst, ctx.row_tests, tag, row)
    } else {
        let mut c = CpgCall::default();
        c.p[0] = ctx.u;
        c.p[1] = ctx.b.cast_mut();
        c.u[0] = u64::from(row);
        un_op(UN_OP_EMIT_HEAP_ROW, &mut c)
    };
    if let Err(e) = res {
        ctx.err = Some(e);
    }
}

fn heap_flags_impl(
    u: *mut c_void,
    ntests: usize,
    nst: usize,
    meta: &UnTestMetaC,
    row: u32,
    where_pass: bool,
    yes: &mut [bool; SIFT_AGG_XTESTS],
    known: &mut [bool; SIFT_AGG_XTESTS],
    err_out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let mut elems = [false; SIFT_AGG_XTESTS];
    let mut streams = [false; SIFT_AGG_XSTREAMS];
    for k in 0..ntests {
        if (meta.needs[k] != 0) != where_pass {
            continue;
        }
        known[k] = true;
        yes[k] = false;
        if !meta.flag_used[k] && !where_pass {
            continue;
        }
        if meta.has_heap_test[k] {
            let mut c = CpgCall::default();
            c.p[0] = u;
            c.i[0] = k as i64;
            un_op(UN_OP_HEAP_TEST_EXPR, &mut c)?;
            known[k] = c.b[0];
            yes[k] = c.b[1];
            if where_pass
                && !unsafe {
                    sift_rs_eng_unnest_need_met(meta.needs[k], meta.nullables[k], yes[k], known[k])
                }
            {
                return Ok(false);
            }
            continue;
        }
        elems[k] = true;
        streams[meta.stream[k] as usize] = true;
    }
    for s in 0..nst {
        if !streams[s] {
            continue;
        }
        let mut c = CpgCall::default();
        c.p[0] = u;
        c.p[1] = elems.as_ptr().cast_mut().cast();
        c.p[2] = yes.as_mut_ptr().cast();
        c.p[3] = (err_out as *mut *mut c_void).cast();
        c.i[0] = s as i64;
        c.u[0] = u64::from(row);
        c.b[0] = where_pass;
        un_op(UN_OP_HEAP_STREAM_EVAL, &mut c)?;
        let joined = c.b[0];
        if !err_out.is_null() {
            return Ok(!joined);
        }
        if where_pass {
            for k in 0..ntests {
                if meta.needs[k] != 0
                    && meta.stream[k] == (s as c_int)
                    && !unsafe {
                        sift_rs_eng_unnest_need_met(
                            meta.needs[k],
                            meta.nullables[k],
                            yes[k],
                            known[k],
                        )
                    }
                {
                    return Ok(false);
                }
            }
        }
    }
    Ok(false)
}

fn tests_from_heap_impl(
    u: *mut c_void,
    ntests: c_int,
    nst: c_int,
    row_tests: bool,
    tag: u64,
    row: u32,
) -> Result<(), SiftError> {
    let mut meta = UnTestMetaC::default();
    let mut c = CpgCall::default();
    c.p[0] = u;
    c.p[1] = (&mut meta as *mut UnTestMetaC).cast();
    c.u[0] = tag;
    un_op(UN_OP_HEAP_LOAD_BEGIN, &mut c)?;
    let old_cx = c.p[2];
    let mut kept = c.b[0];
    let res = (|| -> Result<(), SiftError> {
        let mut yes = [false; SIFT_AGG_XTESTS];
        let mut known = [false; SIFT_AGG_XTESTS];
        let mut err_ptr: *mut c_void = ptr::null_mut();
        let mut groups = false;
        let nt = ntests as usize;
        let ns = nst as usize;
        if kept {
            let _ = heap_flags_impl(
                u,
                nt,
                ns,
                &meta,
                row,
                true,
                &mut yes,
                &mut known,
                &mut err_ptr,
            )?;
        }
        for k in 0..nt {
            if !kept || !err_ptr.is_null() {
                break;
            }
            kept = unsafe {
                sift_rs_eng_unnest_need_met(meta.needs[k], meta.nullables[k], yes[k], known[k])
            };
        }
        if kept && err_ptr.is_null() {
            groups = heap_flags_impl(
                u,
                nt,
                ns,
                &meta,
                row,
                false,
                &mut yes,
                &mut known,
                &mut err_ptr,
            )?;
        }
        if kept && !err_ptr.is_null() {
            let mut ec = CpgCall::default();
            ec.p[0] = u;
            ec.p[1] = err_ptr;
            ec.u[0] = u64::from(row);
            ec.b[0] = groups;
            un_op(UN_OP_HEAP_EMIT_LATE, &mut ec)?;
            kept = false;
        }
        if kept {
            for k in 0..nt {
                if meta.flag_used[k] {
                    unsafe {
                        *meta.flag_data[k].add(row as usize) = i64::from(yes[k]);
                        if !meta.nullables[k] || known[k] {
                            *meta.flag_valid[k].add((row >> 6) as usize) |= 1u64 << (row & 63);
                        }
                    }
                }
            }
            let mut fc = CpgCall::default();
            fc.p[0] = u;
            fc.u[0] = u64::from(row);
            fc.b[0] = row_tests;
            un_op(UN_OP_HEAP_FINISH_TESTED, &mut fc)?;
        }
        Ok(())
    })();
    let mut end_c = CpgCall::default();
    end_c.p[0] = old_cx;
    let _ = un_op(UN_OP_HEAP_LOAD_END, &mut end_c);
    res
}

fn unnest_open_impl(
    u: *mut c_void,
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    with_count: bool,
) -> Result<bool, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = u;
    c.p[1] = spec.cast_mut();
    c.p[2] = g;
    c.p[3] = heap;
    c.p[4] = index;
    c.p[5] = stats;
    c.u[0] = star as usize as u64;
    un_op(UN_OP_OPEN_CORE, &mut c)?;
    let host = c.p[0];
    let parent_cx = c.p[1].cast::<HostMemCtx>();
    let joins_none = c.b[0];

    let mut cube_bi = core::mem::MaybeUninit::<UnCubeBindInC>::zeroed();
    let mut cc = CpgCall::default();
    cc.p[0] = u;
    cc.p[1] = host;
    cc.p[2] = cube_bi.as_mut_ptr().cast();
    un_op(UN_OP_CUBE_EXTRACT, &mut cc)?;
    let mut sink: *mut c_void = ptr::null_mut();
    if cc.b[0] {
        // SAFETY: `UN_OP_CUBE_EXTRACT` initialized `cube_bi` when `cc.b[0]` is true.
        sink = un_cube_create_impl(parent_cx, unsafe { cube_bi.assume_init_ref() })?;
    }
    if with_count && !joins_none {
        let mut cnt_bi = core::mem::MaybeUninit::<UnCountBindInC>::zeroed();
        let mut kc = CpgCall::default();
        kc.p[0] = u;
        kc.p[1] = cnt_bi.as_mut_ptr().cast();
        un_op(UN_OP_COUNT_EXTRACT, &mut kc)?;
        if kc.b[0] {
            // SAFETY: `UN_OP_COUNT_EXTRACT` initialized `cnt_bi` when `kc.b[0]` is true.
            sink = un_cnt_create_impl(parent_cx, sink.cast::<SiftF1UnitSinkC>(), unsafe {
                cnt_bi.assume_init_ref()
            })?;
        }
    }
    if !sink.is_null() {
        let mut sc = CpgCall::default();
        sc.p[0] = u;
        sc.p[1] = sink;
        un_op(UN_OP_SET_CUBE, &mut sc)?;
    }
    Ok(joins_none)
}

fn unnest_batch_impl(u: *mut c_void, b: *const c_void, eb: *const c_void) -> Result<(), SiftError> {
    let mut bi = UnBatchInfoC::default();
    let mut c = CpgCall::default();
    c.p[0] = u;
    c.p[1] = b.cast_mut();
    c.p[2] = eb.cast_mut();
    c.p[3] = (&mut bi as *mut UnBatchInfoC).cast();
    un_op(UN_OP_BATCH_PREP, &mut c)?;
    unsafe {
        sift_rs_eng_unnest_prep_mask(
            bi.n,
            bi.b_mask,
            bi.bs_mask,
            bi.poison,
            !eb.is_null(),
            bi.sp.as_ptr(),
            bi.nst,
            bi.raises,
            bi.bqcol,
            bi.nbq,
        );
    }
    if bi.ntests > 0 {
        let mut meta = UnTestMetaC::default();
        let mut dc = CpgCall::default();
        dc.p[0] = u;
        dc.p[1] = b.cast_mut();
        dc.p[2] = eb.cast_mut();
        dc.p[3] = (&mut meta as *mut UnTestMetaC).cast();
        un_op(UN_OP_DECIDE_EVAL, &mut dc)?;
        unsafe {
            sift_rs_eng_unnest_apply_tests(
                bi.n as u32,
                bi.ntests,
                meta.needs.as_ptr(),
                meta.nullables.as_ptr(),
                meta.fneed.as_ptr(),
                bi.held,
                meta.yes_p.as_ptr(),
                meta.kn_p.as_ptr(),
                bi.bs_mask,
                meta.flag_data.as_ptr(),
                meta.flag_valid.as_ptr(),
            );
        }
        let mut fc = CpgCall::default();
        fc.p[0] = u;
        fc.p[1] = (&meta as *const UnTestMetaC).cast_mut().cast();
        fc.i[0] = i64::from(bi.n);
        un_op(UN_OP_DECIDE_FLAGS, &mut fc)?;
    }
    let mut heap_bq = [0u64; SIFT_VEC_WORDS];
    let bq_active = if bi.has_bq && !eb.is_null() {
        unsafe {
            sift_rs_eng_unnest_bq_split(bi.n as u32, bi.bs_mask, bi.poison, heap_bq.as_mut_ptr())
        }
    } else {
        0
    };
    let mut wc = CpgCall::default();
    wc.p[0] = u;
    wc.p[1] = b.cast_mut();
    wc.p[2] = eb.cast_mut();
    wc.p[3] = heap_bq.as_mut_ptr().cast();
    wc.u[0] = u64::from(bq_active);
    un_op(UN_OP_BATCH_WHERE_BQ, &mut wc)?;

    let mut wctx = WalkCtx {
        u,
        b,
        ntests: bi.ntests,
        nst: bi.nst,
        row_tests: bi.row_tests,
        b_tags: bi.b_tags,
        err: None,
    };
    if bi.row_tests {
        unsafe {
            sift_rs_eng_unnest_emit_tested(
                bi.n as u32,
                SIFT_UN_BATCH,
                SIFT_GATHER_NONE,
                bi.bs_mask,
                bi.held,
                bi.pidx,
                bi.eidx,
                walk_emit_pairs_cb,
                walk_heap_cb,
                (&mut wctx as *mut WalkCtx).cast(),
            );
        }
    } else if !eb.is_null() {
        let mut fallback = [0u64; SIFT_VEC_WORDS];
        let mut ec = CpgCall::default();
        ec.p[0] = u;
        ec.p[1] = eb.cast_mut();
        ec.p[2] = fallback.as_mut_ptr().cast();
        un_op(UN_OP_BATCH_EMIT_ELEMS, &mut ec)?;
        unsafe {
            sift_rs_eng_unnest_walk_bits(
                bi.n as u32,
                fallback.as_ptr(),
                walk_heap_cb,
                (&mut wctx as *mut WalkCtx).cast(),
            );
        }
    } else {
        unsafe {
            sift_rs_eng_unnest_walk_bits(
                bi.n as u32,
                bi.bs_mask,
                walk_heap_cb,
                (&mut wctx as *mut WalkCtx).cast(),
            );
        }
    }
    if let Some(e) = wctx.err {
        return Err(e);
    }
    Ok(())
}

fn unnest_read_impl(
    u: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    range: *const c_void,
) -> Result<(), SiftError> {
    let mut oc = CpgCall::default();
    oc.p[0] = u;
    oc.p[1] = heap;
    oc.p[2] = index;
    oc.p[3] = keys;
    oc.p[4] = snap;
    oc.p[5] = range.cast_mut();
    oc.i[0] = i64::from(nkeys);
    un_op(UN_OP_SOURCE_OPEN, &mut oc)?;
    let src = oc.p[0];
    let has_elems = oc.b[0];
    let mut b_storage = [0u64; 16];
    loop {
        let mut nc = CpgCall::default();
        nc.p[0] = src;
        nc.p[1] = b_storage.as_mut_ptr().cast();
        nc.b[0] = has_elems;
        un_op(UN_OP_SOURCE_NEXT, &mut nc)?;
        if !nc.b[0] {
            break;
        }
        unnest_batch_impl(u, b_storage.as_ptr().cast(), nc.p[2])?;
    }
    let mut cc = CpgCall::default();
    cc.p[0] = u;
    cc.p[1] = src;
    cc.b[0] = true;
    un_op(UN_OP_SOURCE_CLOSE, &mut cc)
}

fn unnest_close_impl(u: *mut c_void) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = u;
    un_op(UN_OP_CLOSE_RUN, &mut c)
}

/// Top-level Rust driver for `sift_f1_unnest_open` (used by parallel scan).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unnest_open(
    u: *mut c_void,
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let _ = unnest_open_impl(u, spec, g, heap, index, stats, star, false)?;
        Ok(())
    })
}

/// Top-level Rust driver for `sift_f1_unnest_read` (used by parallel scan).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unnest_read(
    u: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    range: *const c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unnest_read_impl(u, heap, index, keys, nkeys, snap, range)
    })
}

/// Top-level Rust driver for `sift_f1_unnest_close` (used by parallel scan).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unnest_close(
    u: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, { unnest_close_impl(u) })
}

/// Top-level Rust driver for `sift_f1_unnest_run`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_unnest_run(
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut ac = CpgCall::default();
        ac.i[0] = 1;
        un_op(UN_OP_ALLOC_RUNS, &mut ac)?;
        let run = ac.p[0];
        let joins_none = unnest_open_impl(run, spec, g, heap, index, stats, star, true)?;
        if !joins_none {
            unnest_read_impl(run, heap, index, keys, nkeys, snap, ptr::null())?;
        }
        unnest_close_impl(run)
    })
}

/// Top-level Rust driver for `sift_f1_unnest_run_arms`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_unnest_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    alone: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut ac = CpgCall::default();
        ac.p[0] = cohort;
        ac.i[0] = 0;
        un_op(UN_OP_ALLOC_RUNS, &mut ac)?;
        let n = ac.i[0] as usize;
        let u_arr = ac.p[0];
        let m_arr = ac.p[1];
        let in_p = ac.p[2];
        let es_p = ac.p[3];
        let mut elems = false;
        let mut u_ptrs = Vec::with_capacity(n);
        let mut has_elems_vec = Vec::with_capacity(n);
        for i in 0..n {
            let mut ic = CpgCall::default();
            ic.p[0] = u_arr;
            ic.p[1] = m_arr;
            ic.p[2] = arms.cast_mut();
            ic.p[3] = in_p;
            ic.i[0] = i as i64;
            un_op(UN_OP_ARM_INFO, &mut ic)?;
            let ui = ic.p[0];
            let spec = ic.p[1];
            let group = ic.p[2];
            let stats = ic.p[3];
            let star = ic.p[4];
            let _ = unnest_open_impl(ui, spec, group, heap, index, stats, star, false)?;
            let mut uc = CpgCall::default();
            uc.p[0] = u_arr;
            uc.p[1] = m_arr;
            uc.p[2] = in_p;
            uc.i[0] = i as i64;
            uc.b[0] = true;
            un_op(UN_OP_ARM_INFO, &mut uc)?;
            let in_cols = uc.p[0].cast::<SiftAggInColC>();
            let in_ncols = uc.p[1].cast::<c_int>();
            let arm_cols = uc.p[2].cast::<SiftAggInColC>();
            let col_map = uc.p[3].cast::<c_int>();
            let arm_es = uc.p[4].cast::<SiftF1ElemSpecC>();
            let child_map = uc.p[5].cast::<c_int>();
            let arm_ncols = uc.i[0] as c_int;
            let max_cols = uc.i[1] as c_int;
            let tid_range = uc.b[0];
            let multi_stream = uc.b[1];
            let u_has_elems = uc.b[2];
            let is_alone = tid_range
                || multi_stream
                || !unsafe {
                    sift_rs_eng_unnest_union_arm(
                        in_cols,
                        in_ncols,
                        max_cols,
                        arm_cols,
                        arm_ncols,
                        col_map,
                        u_has_elems,
                        &mut elems,
                        es_p.cast(),
                        arm_es,
                        child_map,
                        sift_cpg_un_arm_path_eq,
                    )
                };
            unsafe { *alone.add(i) = is_alone };
            u_ptrs.push(ui);
            has_elems_vec.push(u_has_elems);
        }
        let mut sc = CpgCall::default();
        sc.p[0] = u_arr;
        sc.p[1] = alone.cast();
        sc.p[2] = snap;
        sc.p[3] = in_p;
        sc.p[4] = es_p;
        sc.i[0] = n as i64;
        sc.b[0] = elems;
        un_op(UN_OP_ARMS_OPEN_SHARED, &mut sc)?;
        let shared_src = sc.p[0];
        let mut b_storage = [0u64; 16];
        let mut view_storage = [0u64; 16];
        loop {
            let mut nc = CpgCall::default();
            nc.p[0] = shared_src;
            nc.p[1] = b_storage.as_mut_ptr().cast();
            nc.b[0] = elems;
            un_op(UN_OP_SOURCE_NEXT, &mut nc)?;
            if !nc.b[0] {
                break;
            }
            for i in 0..n {
                if unsafe { *alone.add(i) } {
                    continue;
                }
                let mut pc = CpgCall::default();
                pc.p[0] = u_arr;
                pc.p[1] = m_arr;
                pc.p[2] = shared_src;
                pc.p[3] = b_storage.as_mut_ptr().cast();
                pc.p[4] = view_storage.as_mut_ptr().cast();
                pc.i[0] = i as i64;
                pc.b[0] = elems;
                un_op(UN_OP_ARM_PROJECT, &mut pc)?;
                unnest_batch_impl(u_ptrs[i], view_storage.as_ptr().cast(), pc.p[5])?;
            }
        }
        let mut cc = CpgCall::default();
        cc.p[0] = ptr::null_mut();
        cc.p[1] = shared_src;
        cc.b[0] = false;
        un_op(UN_OP_SOURCE_CLOSE, &mut cc)?;
        for i in 0..n {
            if unsafe { *alone.add(i) } {
                let mut oc = CpgCall::default();
                oc.p[0] = u_ptrs[i];
                oc.p[1] = snap;
                un_op(UN_OP_ARM_OPEN_ALONE, &mut oc)?;
                let asrc = oc.p[0];
                loop {
                    let mut nc = CpgCall::default();
                    nc.p[0] = asrc;
                    nc.p[1] = b_storage.as_mut_ptr().cast();
                    nc.b[0] = has_elems_vec[i];
                    un_op(UN_OP_SOURCE_NEXT, &mut nc)?;
                    if !nc.b[0] {
                        break;
                    }
                    unnest_batch_impl(u_ptrs[i], b_storage.as_ptr().cast(), nc.p[2])?;
                }
                let mut ac2 = CpgCall::default();
                ac2.p[0] = ptr::null_mut();
                ac2.p[1] = asrc;
                ac2.b[0] = false;
                un_op(UN_OP_SOURCE_CLOSE, &mut ac2)?;
            }
            unnest_close_impl(u_ptrs[i])?;
        }
        let _ = UN_OP_BATCH_TAGS;
        Ok(())
    })
}
