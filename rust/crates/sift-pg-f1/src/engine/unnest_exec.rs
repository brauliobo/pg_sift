use super::NO_GATHER;
use crate::abi::src::SiftAggInputC;
use crate::abi::ws::{SiftAggBatchC, SiftF1ElemBatchC};
use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::pg::unnest::{SIFT_AGG_MAX_COLS, UnRun, sift_cpg_un_arm_path_eq};
use crate::engine::pg::unnest_batch as batch;
use crate::engine::pg::unnest_open as source;
use crate::engine::planner::ScanArm;
use crate::engine::unnest::sift_rs_eng_unnest_need_met;
use crate::engine::unnest_driver::{un_cnt_create_impl, un_cube_create_impl};
use crate::engine::unnest_orch::{
    SiftF1ElemSpecC, sift_rs_eng_unnest_apply_tests, sift_rs_eng_unnest_emit_tested,
    sift_rs_eng_unnest_prep_mask, sift_rs_eng_unnest_union_arm, sift_rs_eng_unnest_walk_bits,
};
use crate::root::pg_callbacks::palloc_cur;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::{SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS};
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
pub(super) use sift_pg_base::abi::consts::UNNEST_BATCH_ROWS;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[derive(Copy, Clone, Default)]
pub(crate) struct UnBatchInfoC {
    pub n: c_int,
    pub ntests: c_int,
    pub nst: c_int,
    pub nbq: c_int,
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
#[derive(Copy, Clone)]
pub(crate) struct UnTestMetaC {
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
    unsafe {
        let ctx = &mut *cp.cast::<WalkCtx>();
        if ctx.err.is_some() {
            return;
        }
        if let Err(e) = batch::emit_pairs(&mut *ctx.u, m) {
            ctx.err = Some(e);
        }
    }
}
unsafe extern "C" fn walk_heap_cb(cp: *mut c_void, row: u32) {
    unsafe {
        let ctx = &mut *cp.cast::<WalkCtx>();
        if ctx.err.is_some() {
            return;
        }
        let res = if ctx.ntests > 0 {
            let tag = opt_slice(ctx.b_tags, (row as usize) + 1)[row as usize];
            tests_from_heap_impl(ctx.u, ctx.ntests, ctx.nst, ctx.row_tests, tag, row)
        } else {
            batch::emit_heap_row(&mut *ctx.u, &*ctx.b, row as usize)
        };
        if let Err(e) = res {
            ctx.err = Some(e);
        }
    }
}
#[allow(clippy::too_many_arguments)]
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
    unsafe {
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
                (known[k], yes[k]) = batch::test_expr(&mut *u, k)?;
                if where_pass
                    && !sift_rs_eng_unnest_need_met(
                        meta.needs[k],
                        meta.nullables[k],
                        yes[k],
                        known[k],
                    )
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
            let joined = batch::evaluate_stream(&mut *u, &elems, yes, err_out, s, row, where_pass)?;
            if !err_out.is_null() {
                return Ok(!joined);
            }
            if where_pass {
                for k in 0..ntests {
                    if meta.needs[k] != 0
                        && meta.stream[k] == (s as c_int)
                        && !sift_rs_eng_unnest_need_met(
                            meta.needs[k],
                            meta.nullables[k],
                            yes[k],
                            known[k],
                        )
                    {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(false)
    }
}
fn tests_from_heap_impl(
    u: *mut UnRun,
    ntests: c_int,
    nst: c_int,
    row_tests: bool,
    tag: u64,
    row: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut meta = UnTestMetaC::default();
        let (_mcxt, mut kept) = batch::load_heap(&mut *u, tag, &mut meta)?;
        let res = (|| -> Result<(), SiftError> {
            let mut yes = [false; SIFT_AGG_XTESTS];
            let mut known = [false; SIFT_AGG_XTESTS];
            let (mut err_ptr, mut groups) = (ptr::null_mut(), false);
            let (nt, ns) = (ntests as usize, nst as usize);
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
                kept =
                    sift_rs_eng_unnest_need_met(meta.needs[k], meta.nullables[k], yes[k], known[k]);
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
                batch::emit_late(&mut *u, row, err_ptr, groups)?;
                kept = false;
            }
            if kept {
                let r_idx = row as usize;
                let w_idx = (row >> 6) as usize;
                for k in 0..nt {
                    if meta.flag_used[k] {
                        opt_slice_mut(meta.flag_data[k], r_idx + 1)[r_idx] = i64::from(yes[k]);
                        if !meta.nullables[k] || known[k] {
                            opt_slice_mut(meta.flag_valid[k], w_idx + 1)[w_idx] |=
                                1u64 << (row & 63);
                        }
                    }
                }
                batch::finish_tested(&mut *u, row, row_tests)?;
            }
            Ok(())
        })();
        res
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn unnest_open_impl(
    u: *mut UnRun,
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    with_count: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let run = &mut *u;
        let (host, parent_cx, joins_none) = source::open_core(
            run,
            spec.cast::<crate::execution_kernels::agg_abi::CSiftAggSpec>()
                .cast_mut(),
            g,
            heap,
            index,
            stats.cast(),
            star,
        )?;
        let mut sink = if let Some(cube_bi) = source::extract_cube(run, host)? {
            un_cube_create_impl(parent_cx, &cube_bi)?
        } else {
            ptr::null_mut()
        };
        if with_count && !joins_none {
            if let Some(cnt_bi) = source::extract_count(run)? {
                sink = un_cnt_create_impl(parent_cx, sink.cast::<SiftF1UnitSinkC>(), &cnt_bi)?;
            }
        }
        if !sink.is_null() {
            run.cube = sink;
        }
        Ok(joins_none)
    }
}
fn unnest_batch_impl(
    u: *mut UnRun,
    b: *const SiftAggBatchC,
    eb: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let (mut bi, input) = (UnBatchInfoC::default(), &*b);
        let elements = eb.cast::<*const SiftF1ElemBatchC>().cast_mut();
        batch::prepare_batch(&mut *u, input, elements, &mut bi)?;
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
        if bi.ntests > 0 {
            let mut meta = UnTestMetaC::default();
            batch::evaluate_tests(&mut *u, input, elements, &mut meta)?;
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
            batch::set_flags(&mut *u, &meta, bi.n)?;
        }
        batch::filter_batch(&mut *u, input, elements)?;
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
                (&raw mut wctx).cast(),
            );
        } else if !eb.is_null() {
            let mut fallback = [0u64; SIFT_VEC_WORDS];
            batch::emit_elements(&mut *u, &**elements, fallback.as_mut_ptr())?;
            sift_rs_eng_unnest_walk_bits(
                bi.n as u32,
                fallback.as_ptr(),
                walk_heap_cb,
                (&raw mut wctx).cast(),
            );
        } else {
            sift_rs_eng_unnest_walk_bits(
                bi.n as u32,
                bi.bs_mask,
                walk_heap_cb,
                (&raw mut wctx).cast(),
            );
        }
        if let Some(e) = wctx.err {
            return Err(e);
        }
        Ok(())
    }
}
pub(super) unsafe fn unnest_read_impl(
    u: *mut UnRun,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    range: *const c_void,
) -> Result<(), SiftError> {
    let (src, has_elems) =
        unsafe { source::open_source(&mut *u, heap, index, keys, snap, range, nkeys)? };
    let mut storage = [0u64; 16];
    while let Some(elements) =
        unsafe { source::next_batch(src.cast(), storage.as_mut_ptr().cast(), has_elems)? }
    {
        unnest_batch_impl(u, storage.as_ptr().cast(), elements)?;
    }
    unsafe { source::close_source(u, src.cast()) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_unnest_run(
    spec: *const sift_abi::handles::SiftAggSpec,
    g: *mut c_void,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let run = source::allocate_runs(1)?;
        let joins_none = unnest_open_impl(run, spec, g, heap, index, stats, star, true)?;
        if !joins_none {
            unnest_read_impl(run, heap, index, keys, nkeys, snap, ptr::null())?;
        }
        source::close_run(&mut *run)
    }
}
pub(crate) unsafe fn sift_rs_f1_unnest_arms(
    cohort: *mut CSiftAggFuseCohort,
    arms: *const ScanArm,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    alone: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let n = (&*cohort).narms as usize;
        let runs = source::allocate_runs(n)?;
        let maps = source::allocate_maps(n)?;
        let input = palloc_cur(size_of::<SiftAggInputC>(), true)?.cast::<SiftAggInputC>();
        let elem = palloc_cur(size_of::<SiftF1ElemSpecC>(), true)?.cast::<SiftF1ElemSpecC>();
        let arms_sl = opt_slice(arms, n);
        let alone_sl = opt_slice_mut(alone, n);
        let maps_sl = opt_slice_mut(maps, n);
        let mut elems = false;
        for (i, arm) in arms_sl.iter().enumerate() {
            let run = runs.add(i);
            unnest_open_impl(
                run,
                arm.spec.cast(),
                arm.group.cast(),
                heap,
                index,
                arm.stats.cast(),
                arm.star.cast(),
                false,
            )?;
            let (u, m, inp) = (&mut *run, &mut maps_sl[i], &mut *input);
            if i == 0 {
                *inp = u.r#in;
                inp.ncols = 0;
            }
            let is_alone = (&*u.spec).tid_range
                || u.nst > 1
                || !sift_rs_eng_unnest_union_arm(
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
                );
            alone_sl[i] = is_alone;
        }
        let shared = batch::open_shared(runs, alone, n, snap, input, elem, elems)?;
        let mut storage = [0u64; 16];
        let mut view = [0u64; 16];
        while source::next_batch(shared.cast(), storage.as_mut_ptr().cast(), elems)?.is_some() {
            for i in 0..n {
                if alone_sl[i] {
                    continue;
                }
                let run = runs.add(i);
                let elements = batch::project_arm(
                    &*run,
                    &mut maps_sl[i],
                    shared.cast(),
                    &*storage.as_ptr().cast(),
                    &mut *view.as_mut_ptr().cast(),
                )?;
                unnest_batch_impl(run, view.as_ptr().cast(), elements.cast())?;
            }
        }
        source::close_source(ptr::null_mut(), shared.cast())?;
        for i in 0..n {
            let run = runs.add(i);
            if alone_sl[i] {
                let src = batch::open_alone(&mut *run, snap)?;
                while let Some(elements) =
                    source::next_batch(src.cast(), storage.as_mut_ptr().cast(), (&*run).has_elems)?
                {
                    unnest_batch_impl(run, storage.as_ptr().cast(), elements)?;
                }
                source::close_source(ptr::null_mut(), src.cast())?;
            }
            source::close_run(&mut *run)?;
        }
        Ok(())
    }
}
