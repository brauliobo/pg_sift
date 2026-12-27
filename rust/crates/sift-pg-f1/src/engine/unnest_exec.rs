//! Full Rust execution driver for Format 1 LATERAL unnest (`open`, `batch`, `read`, `close`,
//! `decide_tests`, `tests_from_heap`, `un_heap_flags`, `run`, `run_arms`, parallel callbacks),
//! replacing orchestration loops and state machines previously in `f1_pg_eng_unnest_a.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::unnest::sift_rs_eng_unnest_need_met;
use crate::engine::unnest_driver::{un_cnt_create_impl, un_cube_create_impl};
use crate::engine::unnest_orch::{
    SiftF1ElemSpecC, sift_rs_eng_unnest_apply_tests, sift_rs_eng_unnest_bq_split,
    sift_rs_eng_unnest_emit_tested, sift_rs_eng_unnest_prep_mask, sift_rs_eng_unnest_union_arm,
    sift_rs_eng_unnest_walk_bits,
};

use super::NO_GATHER;
use sift_pg_agg_exec::abi::spec::SIFT_AGG_XSTREAMS;
use sift_pg_agg_exec::abi::spec::SIFT_AGG_XTESTS;
pub(super) use sift_pg_base::abi::consts::UNNEST_BATCH_ROWS;

use super::pg_unnest::{SIFT_AGG_MAX_COLS, UnRun, sift_cpg_un_arm_path_eq};
use super::{pg_unnest_batch as batch, pg_unnest_open as source};
use crate::abi::src::SiftAggInputC;
use crate::abi::ws::{SiftAggBatchC, SiftF1ElemBatchC};
use crate::root::pg_callbacks::{mcxt_switch, palloc_cur};
use core::mem::size_of;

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

struct WalkCtx {
    u: *mut UnRun,
    b: *const SiftAggBatchC,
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
    if let Err(e) = unsafe { batch::emit_pairs(&mut *ctx.u, m) } {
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
        unsafe { batch::emit_heap_row(&mut *ctx.u, &*ctx.b, row as usize) }
    };
    if let Err(e) = res {
        ctx.err = Some(e);
    }
}

fn heap_flags_impl(
    u: *mut UnRun,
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
            (known[k], yes[k]) = unsafe { batch::test_expr(&mut *u, k)? };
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
        let joined =
            unsafe { batch::evaluate_stream(&mut *u, &elems, yes, err_out, s, row, where_pass)? };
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
    u: *mut UnRun,
    ntests: c_int,
    nst: c_int,
    row_tests: bool,
    tag: u64,
    row: u32,
) -> Result<(), SiftError> {
    let mut meta = UnTestMetaC::default();
    let (old_cx, mut kept) = unsafe { batch::load_heap(&mut *u, tag, &mut meta)? };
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
            unsafe { batch::emit_late(&mut *u, row, err_ptr, groups)? };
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
            unsafe { batch::finish_tested(&mut *u, row, row_tests)? };
        }
        Ok(())
    })();
    unsafe { mcxt_switch(old_cx) };
    res
}

pub(super) unsafe fn unnest_open_impl(
    u: *mut UnRun,
    spec: *const c_void,
    g: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    with_count: bool,
) -> Result<bool, SiftError> {
    let run = unsafe { &mut *u };
    let (host, parent_cx, joins_none) = unsafe {
        source::open_core(
            run,
            spec.cast_mut().cast(),
            g,
            heap,
            index,
            stats.cast(),
            star,
        )?
    };

    let mut sink = if let Some(cube_bi) = unsafe { source::extract_cube(run, host)? } {
        un_cube_create_impl(parent_cx, &cube_bi)?
    } else {
        ptr::null_mut()
    };
    if with_count && !joins_none {
        if let Some(cnt_bi) = unsafe { source::extract_count(run)? } {
            sink = un_cnt_create_impl(parent_cx, sink.cast::<SiftF1UnitSinkC>(), &cnt_bi)?;
        }
    }
    if !sink.is_null() {
        run.cube = sink;
    }
    Ok(joins_none)
}

fn unnest_batch_impl(
    u: *mut UnRun,
    b: *const SiftAggBatchC,
    eb: *const c_void,
) -> Result<(), SiftError> {
    let mut bi = UnBatchInfoC::default();

    let input = unsafe { &*b };
    let elements = eb.cast_mut().cast::<*const SiftF1ElemBatchC>();
    unsafe { batch::prepare_batch(&mut *u, input, elements, &mut bi)? };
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
        unsafe { batch::evaluate_tests(&mut *u, input, elements, &mut meta)? };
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
        unsafe { batch::set_flags(&mut *u, &meta, bi.n)? };
    }
    let mut heap_bq = [0u64; SIFT_VEC_WORDS];
    let bq_active = if bi.has_bq && !eb.is_null() {
        unsafe {
            sift_rs_eng_unnest_bq_split(bi.n as u32, bi.bs_mask, bi.poison, heap_bq.as_mut_ptr())
        }
    } else {
        0
    };
    unsafe { batch::filter_batch(&mut *u, input, elements, heap_bq.as_mut_ptr(), bq_active)? };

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
                UNNEST_BATCH_ROWS,
                NO_GATHER,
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
        unsafe { batch::emit_elements(&mut *u, &**elements, fallback.as_mut_ptr())? };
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

pub(super) unsafe fn unnest_read_impl(
    u: *mut UnRun,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    range: *const c_void,
) -> Result<(), SiftError> {
    let (src, has_elems) =
        unsafe { source::open_source(&mut *u, heap, index, keys, snap, range, nkeys)? };
    let mut storage = [0u64; 16];
    while let Some(elements) =
        unsafe { source::next_batch(src, storage.as_mut_ptr().cast(), has_elems)? }
    {
        unnest_batch_impl(u, storage.as_ptr().cast(), elements)?;
    }
    unsafe { source::close_source(u, src) }
}

/// Top-level Rust driver for `sift_f1_unnest_run`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_unnest_run(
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
        let run = unsafe { source::allocate_runs(1)? };
        let joins_none = unsafe { unnest_open_impl(run, spec, g, heap, index, stats, star, true)? };
        if !joins_none {
            unsafe { unnest_read_impl(run, heap, index, keys, nkeys, snap, ptr::null())? };
        }
        unsafe { source::close_run(&mut *run) }
    })
}

/// Top-level Rust driver for `sift_f1_unnest_run_arms`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_unnest_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    alone: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let n = unsafe {
            (*cohort.cast::<sift_pg_agg_exec::shared::plan_fuse_scope::CSiftAggFuseCohort>()).narms
        } as usize;
        let runs = unsafe { source::allocate_runs(n)? };
        let maps = unsafe { source::allocate_maps(n)? };
        let input =
            unsafe { palloc_cur(size_of::<SiftAggInputC>(), true)? }.cast::<SiftAggInputC>();
        let elem =
            unsafe { palloc_cur(size_of::<SiftF1ElemSpecC>(), true)? }.cast::<SiftF1ElemSpecC>();
        let mut elems = false;
        for i in 0..n {
            let arm = unsafe { &*arms.cast::<super::ScanArm>().add(i) };
            let run = unsafe { runs.add(i) };
            unsafe {
                unnest_open_impl(
                    run,
                    arm.spec.cast(),
                    arm.group,
                    heap,
                    index,
                    arm.stats.cast(),
                    arm.star,
                    false,
                )?
            };
            let (u, m, inp) = unsafe { (&mut *run, &mut *maps.add(i), &mut *input) };
            if i == 0 {
                *inp = u.r#in;
                inp.ncols = 0;
            }
            let is_alone = unsafe { (*u.spec).tid_range }
                || u.nst > 1
                || !unsafe {
                    sift_rs_eng_unnest_union_arm(
                        inp.col.as_mut_ptr(),
                        &mut inp.ncols,
                        SIFT_AGG_MAX_COLS as c_int,
                        u.r#in.col.as_mut_ptr(),
                        u.r#in.ncols,
                        m.col.as_mut_ptr(),
                        u.has_elems,
                        &mut elems,
                        elem,
                        &mut u.espec[0],
                        m.child.as_mut_ptr(),
                        sift_cpg_un_arm_path_eq,
                    )
                };
            unsafe { *alone.add(i) = is_alone };
        }
        let shared = unsafe { batch::open_shared(runs, alone, n, snap, input, elem, elems)? };
        let mut storage = [0u64; 16];
        let mut view = [0u64; 16];
        while unsafe { source::next_batch(shared, storage.as_mut_ptr().cast(), elems)? }.is_some() {
            for i in 0..n {
                if unsafe { *alone.add(i) } {
                    continue;
                }
                let run = unsafe { runs.add(i) };
                let elements = unsafe {
                    batch::project_arm(
                        &*run,
                        &mut *maps.add(i),
                        shared,
                        &*storage.as_ptr().cast(),
                        &mut *view.as_mut_ptr().cast(),
                    )?
                };
                unnest_batch_impl(run, view.as_ptr().cast(), elements.cast())?;
            }
        }
        unsafe { source::close_source(ptr::null_mut(), shared)? };
        for i in 0..n {
            let run = unsafe { runs.add(i) };
            if unsafe { *alone.add(i) } {
                let src = unsafe { batch::open_alone(&mut *run, snap)? };
                while let Some(elements) = unsafe {
                    source::next_batch(src, storage.as_mut_ptr().cast(), (*run).has_elems)?
                } {
                    unnest_batch_impl(run, storage.as_ptr().cast(), elements)?;
                }
                unsafe { source::close_source(ptr::null_mut(), src)? };
            }
            unsafe { source::close_run(&mut *run)? };
        }
        Ok(())
    })
}
