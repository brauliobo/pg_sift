//! Planner and maintenance hook dispatch and join source caching.

use super::{pg_args, pg_leaf};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::sys::pg_layout;
use std::cell::RefCell;

use sift_host::SiftError;

use crate::SiftAnalyzerConfig;
use crate::analyze_api::sift_analyzer_config_from_options;
use crate::bm25_host::sift_agg_path_has_sift_op;
use crate::bm25_host::sift_damage_caught;
use crate::bm25_host::sift_db_has_extension;
use crate::bm25_host::sift_store_meta_has_flag;
use crate::bm25_host::sift_store_ops_any;
use crate::bm25_host::sift_subxact_must_rethrow;
use crate::bm25_host::sift_try_open_index;
use crate::bm25_host::{sift_agg_materialize_inner, sift_agg_rels_have_index};
use crate::bm25_host::{sift_par_enter, sift_par_launch, sift_par_setup};
use crate::bm25_host::{sift_recycle, sift_store_new_gen};
use crate::bm25_host::{sift_wt_abort, sift_wt_begin};
use crate::host::{r3_host_mcxt_switch, rs_register_drop};
use crate::index_access::host_ranges::bm25a_extract_tsort_bytea_put_try;
use crate::planner_maintenance::Bm25PgCall;
use crate::planner_maintenance::exports_plan::sift_bm25_scans_only;
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, BufferGetBlockNumber, CommitTransactionCommand, GetCurrentTransactionId,
    GetTransactionSnapshot, PopActiveSnapshot, PushActiveSnapshot, ReleaseSysCache,
    SearchSysCache3, UnlockReleaseBuffer, adjust_appendrel_attrs_multilevel,
    bm25_pg_start_xact_cmd, bms_add_member, bms_membership, clamp_row_est, compute_bitmap_pages,
    compute_parallel_worker, cost_bitmap_tree_node, deconstruct_array, fmgr_info,
    get_op_opfamily_strategy, get_opfamily_proc, get_sortgroupclause_expr, get_typlenbyvalalign,
    index_close, lappend, list_member, pg_try, tbm_calculate_entries,
};
#[cfg(feature = "testing")]
use crate::planner_maintenance::pg_syms::{
    InitMaterializedSRF, MemoryContextMemAllocated, TIDOID, cstring_to_text, index_open, palloc,
    sift_rel_must_exist,
};
use crate::planner_maintenance::plan_ast::{list_len, list_nth};

use sift_pg_base::abi::consts::SIFT_WRITE_SHARED;

#[inline]
pub(super) unsafe fn c_list_len(list: *mut c_void) -> usize {
    unsafe { pg_leaf(20, 1, pg_args([list]).ints([0])).i[2] as usize }
}

#[inline]
pub(super) unsafe fn c_list_nth(list: *mut c_void, idx: usize) -> *mut c_void {
    unsafe { pg_leaf(20, 1, pg_args([list]).ints([1, idx as i64])).p[1] }
}

#[derive(Copy, Clone)]
struct JoinSourcesCache {
    root: *mut c_void,
    scored: *mut c_void,
    op_rels: *mut c_void,
    aggregate: bool,
}

thread_local! {
    static JS_CACHE: RefCell<Option<JoinSourcesCache>> = const { RefCell::new(None) };
}

unsafe extern "C" fn clear_js_cache(root: *mut c_void) {
    JS_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_some_and(|cur| cur.root == root) {
            *slot = None;
        }
    });
}

fn ensure_join_sources(rt: *mut c_void) -> Result<JoinSourcesCache, SiftError> {
    if let Some(cur) = JS_CACHE.with(|cell| *cell.borrow())
        && cur.root == rt
    {
        return Ok(cur);
    }
    pg_try(|| unsafe {
        let rt_info = pg_leaf(25, 19, pg_args([rt]));
        let planner_cxt = rt_info.p[1];
        let all_baserels = rt_info.p[2];
        let arr_size = rt_info.i[1] as usize;
        let old = r3_host_mcxt_switch(planner_cxt);
        let aggregate = sift_agg_rels_have_index(rt, all_baserels);
        let mut scored = ptr::null_mut();
        let mut op_rels = ptr::null_mut();
        let check_ops = !aggregate && sift_store_ops_any() && sift_db_has_extension();
        for i in 1..arr_size {
            let ri = pg_leaf(25, 20, pg_args([rt]).ints([i as i64]));
            let r = ri.p[1];
            if r.is_null() || ri.i[2] != i64::from(pg_layout().relopt_baserel) {
                continue;
            }
            let plist = ri.p[2];
            for j in 0..c_list_len(plist) {
                let p = c_list_nth(plist, j);
                if sift_bm25_scans_only(p) {
                    scored = lappend(scored, r);
                    break;
                }
            }
            let cheap = ri.p[3];
            if check_ops && !cheap.is_null() && sift_agg_path_has_sift_op(rt, cheap) {
                op_rels = bms_add_member(op_rels, i as c_int);
            }
        }
        let _ = r3_host_mcxt_switch(old);
        rs_register_drop(planner_cxt, rt, clear_js_cache);
        let entry = JoinSourcesCache {
            root: rt,
            scored,
            op_rels,
            aggregate,
        };
        JS_CACHE.with(|cell| *cell.borrow_mut() = Some(entry));
        entry
    })
}

pub(crate) fn try_hook_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    match (op, sub) {
        (4, 0) => Some(pg_try(|| unsafe {
            let idx = c.p[0];
            let inf = pg_leaf(4, 8, pg_args([idx]));
            let mut pos = sift_store_meta_has_flag(idx, 1 << 4) && inf.b[1];
            if pos {
                let mut cfg = SiftAnalyzerConfig::zeroed();
                sift_analyzer_config_from_options(inf.p[1], &mut cfg);
                pos = !cfg.keyword;
            }
            *c = Bm25PgCall::zeroed();
            c.b = [inf.b[0], pos, inf.b[2], false];
        })),
        (5, 5) => Some(pg_try(|| unsafe {
            let buf = c.i[1] as i32;
            c.u[0] = u64::from(BufferGetBlockNumber(buf));
            UnlockReleaseBuffer(buf);
        })),
        (14, 3) => Some({
            let (sort, raw, len) = (c.p[0], c.p[1].cast::<u8>(), c.u[0] as usize);
            crate::guard::host_try(|eb| unsafe {
                bm25a_extract_tsort_bytea_put_try(sort, raw, len, eb)
            })
        }),
        (16, 3) => Some(pg_try(|| unsafe {
            let (idx, snap, q, cap) = (c.p[0], c.p[1], c.p[2], c.u[0]);
            let mut nsegs: c_int = 0;
            let _ = crate::host_ops::live_ops::r3_host_dir_segs(snap, &mut nsegs);
            let lim = pg_leaf(16, 9, pg_args([idx, ptr::null_mut(), q]));
            if i64::from(nsegs) > lim.i[1] {
                let irred = if !q.is_null() {
                    lim.i[2] as c_int
                } else {
                    crate::caches_api::sift_merge_irreducible(snap.cast(), cap)
                };
                if irred > 0 {
                    let _ = pg_leaf(
                        16,
                        10,
                        pg_args([idx])
                            .ints([i64::from(irred), i64::from(nsegs)])
                            .uints([cap]),
                    );
                }
            }
        })),
        (21, 2) if c.i[1] == 2 => Some(pg_try(|| unsafe {
            let (rt, rel, ii) = (c.p[0], c.p[1], c.p[2]);
            let inf = pg_leaf(21, 3, pg_args([rt, rel, ii]));
            let ii_info = pg_leaf(21, 1, pg_args([ii]).ints([2]));
            let mut corr = 0.0f64;
            if ii_info.u[2] == 403 && inf.i[1] != 0 {
                let tup = SearchSysCache3(
                    pg_leaf(21, 6, pg_args([])).i[1] as c_int,
                    inf.u[1] as usize,
                    (inf.i[1] as i16) as u16 as usize,
                    0,
                );
                if !tup.is_null() {
                    corr = pg_leaf(21, 6, pg_args([tup])).f[0];
                    ReleaseSysCache(tup);
                }
            }
            c.f[0] = corr;
        })),
        (21, 2) if c.i[1] == 7 => Some(pg_try(|| unsafe {
            let (rt, rel, bp) = (c.p[0], c.p[1], c.p[2]);
            let rinf = pg_leaf(21, 0, pg_args([rel]).ints([1]));
            let bmqual = pg_leaf(20, 0, pg_args([bp])).p[1];
            let wm = pg_leaf(20, 4, pg_args([]).ints([1])).i[3] as usize;
            let (mut ic, mut tups, mut bsel) = (0.0f64, 0.0f64, 0.0f64);
            let pg = compute_bitmap_pages(rt, rel, bmqual, 1.0, &mut ic, &mut tups);
            cost_bitmap_tree_node(bmqual, &mut ic, &mut bsel);
            *c = Bm25PgCall::zeroed();
            c.p[3] = bmqual;
            c.u = [
                rinf.f[0] as u64,
                rinf.u[0],
                tbm_calculate_entries(wm * 1024) as u64,
                0,
                0,
                0,
                0,
                0,
            ];
            c.f = [pg, ic, bsel, clamp_row_est(bsel * rinf.f[0])];
        })),
        (21, 2) if c.i[1] == 3 => Some(pg_try(|| unsafe {
            let (ii, qual) = (c.p[0], c.p[1]);
            let inf = pg_leaf(21, 4, pg_args([ii, qual]));
            c.b[0] = false;
            if !inf.b[0] {
                return;
            }
            let (opno, opfam, coll) = (inf.u[0] as u32, inf.u[1] as u32, inf.u[2] as u32);
            let strat = get_op_opfamily_strategy(opno, opfam);
            if strat == 0 {
                return;
            }
            if !inf.b[1] {
                *c = Bm25PgCall::zeroed();
                c.i[2] = i64::from(strat);
                c.u = [inf.u[3], inf.u[4], inf.u[4], 0, 0, 0, 0, 0];
                c.b[0] = true;
                return;
            }
            let et = inf.u[3] as u32;
            let cmp = get_opfamily_proc(opfam, et, et, 1);
            if strat != 3 || cmp == 0 {
                return;
            }
            let (mut tl, mut bv, mut al) = (0i16, false, 0 as _);
            get_typlenbyvalalign(et, &mut tl, &mut bv, &mut al);
            let (mut el, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            deconstruct_array(
                inf.p[2],
                et,
                c_int::from(tl),
                bv,
                al,
                &mut el,
                &mut nl,
                &mut n,
            );
            let mut fl = [0usize; 8];
            fmgr_info(cmp, fl.as_mut_ptr().cast());
            let (mut mn, mut mx, mut any) = (0usize, 0usize, false);
            for i in 0..(n.max(0) as usize) {
                if *nl.add(i) {
                    continue;
                }
                let v = *el.add(i);
                if !any
                    || pg_leaf(
                        21,
                        5,
                        pg_args([fl.as_mut_ptr().cast()]).uints([
                            u64::from(coll),
                            v as u64,
                            mn as u64,
                        ]),
                    )
                    .i[1]
                        < 0
                {
                    mn = v;
                }
                if !any
                    || pg_leaf(
                        21,
                        5,
                        pg_args([fl.as_mut_ptr().cast()]).uints([
                            u64::from(coll),
                            v as u64,
                            mx as u64,
                        ]),
                    )
                    .i[1]
                        > 0
                {
                    mx = v;
                }
                any = true;
            }
            *c = Bm25PgCall::zeroed();
            c.i[2] = i64::from(strat);
            c.u = [u64::from(et), mn as u64, mx as u64, 0, 0, 0, 0, 0];
            c.b[0] = any;
        })),
        (12, 1) => Some(pg_try(|| unsafe {
            let (kind, name, err_p, oid) = (c.p[0], c.p[1], c.p[2], c.u[0] as u32);
            let damaged = sift_damage_caught(err_p);
            bm25_pg_start_xact_cmd();
            let idx = sift_try_open_index(oid, ACCESS_SHARE_LOCK);
            let _ = pg_leaf(12, 7, pg_args([kind, name, idx, err_p]).flags([damaged]));
            if !idx.is_null() {
                index_close(idx, ACCESS_SHARE_LOCK);
            }
            CommitTransactionCommand();
            c.b[0] = damaged;
        })),
        (12, 4) => Some(pg_try(|| unsafe {
            let (idx, fn_p, arg_p) = (c.p[0], c.p[1], c.p[2]);
            sift_recycle(idx);
            let wt = sift_wt_begin(idx, SIFT_WRITE_SHARED);
            let e = pg_leaf(12, 8, pg_args([idx, wt, fn_p, arg_p])).p[4];
            if !e.is_null() {
                sift_wt_abort(wt);
            }
            *c = Bm25PgCall::zeroed();
            c.p[3] = e;
            c.b[1] = !e.is_null() && sift_subxact_must_rethrow(e);
            c.b[2] = !e.is_null() && sift_damage_caught(e);
        })),
        (13, 10) => Some(pg_try(|| unsafe {
            let (idx, wt, segs, cuts) = (c.p[0], c.p[1], c.p[2], c.p[3]);
            let (nlive, ncuts, nw) = (c.i[1] as c_int, c.i[2] as c_int, c.i[3] as c_int);
            let _ = GetCurrentTransactionId();
            PushActiveSnapshot(GetTransactionSnapshot());
            let ldr = sift_par_enter(false);
            let sh_sz = pg_leaf(13, 16, pg_args([])).u[0] as usize;
            if !sift_par_setup(
                ldr,
                c"sift_merge_worker".as_ptr(),
                nw,
                sh_sz,
                size_of::<c_int>(),
                ptr::null_mut(),
            ) {
                PopActiveSnapshot();
                c.b[0] = false;
                return;
            }
            let sh = pg_leaf(
                13,
                17,
                pg_args([ldr, idx, wt, segs, cuts]).ints([
                    i64::from(nlive),
                    i64::from(ncuts),
                    i64::from(nw),
                ]),
            )
            .p[5];
            if !sift_par_launch(ldr, c"sift merge for".as_ptr(), idx, nw, ptr::null_mut()) {
                PopActiveSnapshot();
                c.b[0] = false;
                return;
            }
            *c = Bm25PgCall::zeroed();
            c.p[4] = ldr;
            c.p[5] = sh;
            c.u[0] = sift_store_new_gen(idx);
            c.b[0] = true;
        })),
        (22, 11) => Some(pg_try(|| unsafe {
            let tp = pg_leaf(21, 0, pg_args([c.p[2]]).ints([1])).p[1];
            c.p[3] = adjust_appendrel_attrs_multilevel(c.p[0], c.p[1], c.p[2], tp);
        })),
        (23, 8) => Some(pg_try(|| unsafe {
            let ii_info = pg_leaf(21, 1, pg_args([c.p[1]]).ints([2]));
            let guc = pg_leaf(20, 4, pg_args([]).ints([1]));
            c.i[1] = i64::from(compute_parallel_worker(
                c.p[0],
                -1.0,
                ii_info.u[3] as f64,
                guc.i[4] as c_int,
            ));
        })),
        (25, 0) => Some(pg_try(|| unsafe {
            let (p, expr) = (c.p[0], c.p[1]);
            let pt = pg_leaf(25, 27, pg_args([p]).flags([false]));
            if !list_member(pt.p[2], expr) {
                let target = if pt.b[0] {
                    pg_leaf(25, 27, pg_args([p]).flags([true])).p[1]
                } else {
                    pt.p[1]
                };
                crate::planner_maintenance::pg_syms::add_column_to_pathtarget(target, expr, 0);
            }
        })),
        (25, 14) => Some((|| {
            let mt = c.p[0];
            let rlists = pg_try(|| unsafe { pg_leaf(20, 0, pg_args([mt])).p[4] })?;
            let n = list_len(rlists)?;
            let mut out = ptr::null_mut();
            for i in 0..n {
                let rl = list_nth(rlists, i)?;
                let m = pg_try(|| unsafe { pg_leaf(25, 28, pg_args([mt, rl])).p[2] })?;
                out = pg_try(|| unsafe { lappend(out, m) })?;
            }
            pg_try(|| unsafe {
                let _ = pg_leaf(25, 29, pg_args([mt, out]));
            })
        })()),
        (25, 1) => Some((|| {
            let (rt, jr, o, i, jt, ex) = (c.p[0], c.p[1], c.p[2], c.p[3], c.i[1] as c_int, c.p[4]);
            pg_try(|| unsafe {
                sift_agg_materialize_inner(rt, jr, o, i, jt, ex);
                let _ = pg_leaf(25, 21, pg_args([rt, jr, o, i, ex]).ints([i64::from(jt)]));
            })?;
            let js = ensure_join_sources(rt)?;
            *c = Bm25PgCall::zeroed();
            c.p[5] = js.scored;
            c.p[6] = js.op_rels;
            c.b[0] = js.aggregate;
            Ok(())
        })()),
        (25, 8) => Some((|| {
            let (rt, in_rel, out_rel) = (c.p[0], c.p[1], c.p[2]);
            let info = pg_try(|| unsafe { pg_leaf(25, 22, pg_args([rt, in_rel, out_rel])) })?;
            if !info.b[0]
                || pg_try(|| unsafe { bms_membership(info.p[6]) })? != pg_layout().bms_singleton
            {
                c.b[0] = false;
                return Ok(());
            }
            let gclause = info.p[3];
            let tlist = info.p[4];
            let ng = list_len(gclause)?;
            let mut gexprs = ptr::null_mut();
            for idx in 0..ng {
                let sgc = list_nth(gclause, idx)?;
                let ge = pg_try(|| unsafe { get_sortgroupclause_expr(sgc, tlist) })?;
                if ge.is_null() {
                    c.b[0] = false;
                    return Ok(());
                }
                gexprs = pg_try(|| unsafe { lappend(gexprs, ge) })?;
            }
            *c = Bm25PgCall::zeroed();
            c.p = [
                rt,
                in_rel,
                out_rel,
                gexprs,
                info.p[5],
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            c.u[0] = info.u[0];
            c.b[0] = true;
            Ok(())
        })()),
        (25, 9) => Some((|| {
            let (rt, rel) = (c.p[0], c.p[1]);
            let js = ensure_join_sources(rt)?;
            let rinfo = pg_try(|| unsafe { pg_leaf(25, 23, pg_args([rt, rel])) })?;
            *c = Bm25PgCall::zeroed();
            c.p[2] = js.scored;
            c.i[1] = rinfo.i[1];
            c.b[0] = rinfo.b[0];
            Ok(())
        })()),
        #[cfg(feature = "testing")]
        (32, 2) => Some(pg_try(|| unsafe {
            let (fcinfo, o, reset) = (c.p[0], c.p[1].cast::<u64>(), c.b[0]);
            InitMaterializedSRF(fcinfo, 0);
            let (mut us, mut uh) = (0u64, 0u64);
            crate::bm25_host::sift_uniq_persist_stats(&mut us, &mut uh);
            let _ = pg_leaf(32, 5, pg_args([ptr::null_mut(), o.cast()]).flags([reset]));
            *o.add(25) = us;
            *o.add(26) = uh;
            *o.add(31) = crate::pg_cache_api::sift_segcache_bytes() as u64;
            *o.add(32) = crate::bm25_host::sift_cache_total_bytes() as u64;
        })),
        #[cfg(feature = "testing")]
        (32, 3) if c.i[1] == 0 => Some(pg_try(|| unsafe {
            let local = if c.p[0].is_null() {
                0
            } else {
                MemoryContextMemAllocated(c.p[0], true)
            };
            if !c.p[1].is_null() {
                crate::bm25_host::sift_memtrack_note(c.p[1], local);
            }
            let _ = pg_leaf(
                32,
                6,
                pg_args([ptr::null_mut(), ptr::null_mut(), c.p[2]])
                    .ints([0, c.i[2]])
                    .uints([
                        local as u64,
                        (local.saturating_add(1023) / 1024).min(i32::MAX as usize) as u64,
                    ]),
            );
        })),
        #[cfg(feature = "testing")]
        (32, 0) if c.i[1] == 5 => Some(pg_try(|| unsafe {
            let fcinfo = c.p[0];
            InitMaterializedSRF(fcinfo, 0);
            let args = pg_leaf(32, 4, pg_args([fcinfo]));
            let idx = index_open(sift_rel_must_exist(args.u[0] as u32), ACCESS_SHARE_LOCK);
            let mut el: *mut usize = ptr::null_mut();
            let mut n: c_int = 0;
            deconstruct_array(
                args.p[2],
                TIDOID,
                6,
                false,
                b's' as c_char,
                &mut el,
                ptr::null_mut(),
                &mut n,
            );
            let tids = palloc((n.max(1) as usize) * 6).cast::<u8>();
            for i in 0..(n.max(0) as usize) {
                let src = (*el.add(i)) as *const u8;
                ptr::copy_nonoverlapping(src, tids.add(i * 6), 6);
            }
            *c = Bm25PgCall::zeroed();
            c.p = [
                fcinfo,
                idx,
                args.p[1],
                tids.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            c.i[2] = i64::from(n);
            c.i[3] = args.i[1];
            c.u[0] = args.u[1];
            c.u[1] = args.u[2];
        })),
        #[cfg(feature = "testing")]
        (32, 0) if c.i[1] == 6 => Some(pg_try(|| unsafe {
            c.u[0] = cstring_to_text(c.p[0].cast()) as usize as u64;
        })),
        _ => None,
    }
}
