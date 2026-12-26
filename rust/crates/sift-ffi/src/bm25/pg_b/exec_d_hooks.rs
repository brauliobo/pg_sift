//! Additional Rust orchestration for BM25 Slice B hooks and planner/maint/sql ops,
//! keeping `src/host_pg/bm25_pg_d.c` under 950 LOC.

#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::cell::RefCell;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::agg2_planner_ffi::join_batch_agg_ffi::sift_agg_path_has_sift_op;
use crate::bm25::host::{r3_host_mcxt_switch, rs_register_drop};
use crate::bm25::pg_a::host_ranges::bm25a_extract_tsort_bytea_put_try;
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_b::exports_plan::sift_bm25_scans_only;
use crate::bm25::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, BufferGetBlockNumber, CommitTransactionCommand, GetCurrentTransactionId,
    GetTransactionSnapshot, PopActiveSnapshot, PushActiveSnapshot, ReleaseSysCache,
    SearchSysCache3, UnlockReleaseBuffer, adjust_appendrel_attrs_multilevel,
    bm25_pg_start_xact_cmd, bms_add_member, bms_membership, clamp_row_est, compute_bitmap_pages,
    compute_parallel_worker, cost_bitmap_tree_node, deconstruct_array, fmgr_info,
    get_op_opfamily_strategy, get_opfamily_proc, get_sortgroupclause_expr, get_typlenbyvalalign,
    index_close, lappend, list_member, pg_try, tbm_calculate_entries,
};
#[cfg(feature = "testing")]
use crate::bm25::pg_b::pg_syms::{
    InitMaterializedSRF, MemoryContextMemAllocated, TIDOID, cstring_to_text, index_open, palloc,
    sift_rel_must_exist,
};
use crate::bm25::pg_b::plan_ast::{list_len, list_nth};
use crate::bm25::pg_b::{Bm25PgCall, sift_bm25_pg_op};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::analyze_api::sift_analyzer_config_from_options;
use crate::maint_pg_ffi::core_ops_req::sift_try_open_index;
use crate::r3_ajsp_ffi::quar_pg_ops::sift_damage_caught;
use crate::r3_core_ffi::crt::io_stream::{sift_wt_abort, sift_wt_begin};
use crate::r3_core_ffi::crt::pg_syms::sift_db_has_extension;
use crate::r3_core_ffi::crt::runtime_ext::sift_subxact_must_rethrow;
use crate::r3_core_ffi::crt::worker_par::{sift_par_enter, sift_par_launch, sift_par_setup};
use crate::r3_csys_ffi::store_ops::sift_store_ops_any;
use crate::r3_f1_ct_ffi::core_f1_store_abi2::sift_store_meta_has_flag;
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::{sift_recycle, sift_store_new_gen};
use crate::tbc_rest_ffi::agg_join_ffi::exports::{
    sift_agg_materialize_inner, sift_agg_rels_have_index,
};

use crate::abi::consts::{BMS_SINGLETON, RELOPT_BASEREL, SIFT_WRITE_SHARED};

#[inline]
pub(super) unsafe fn c_list_len(list: *mut c_void) -> usize {
    unsafe {
        c_d(20, 1, |x| {
            x.p[0] = list;
            x.i[1] = 0;
        })
        .i[2] as usize
    }
}

#[inline]
pub(super) unsafe fn c_list_nth(list: *mut c_void, idx: usize) -> *mut c_void {
    unsafe {
        c_d(20, 1, |x| {
            x.p[0] = list;
            x.i[1] = 1;
            x.i[2] = idx as i64;
        })
        .p[1]
    }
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

#[inline]
pub(super) unsafe fn c_d(op: i32, sub: i64, fill: impl FnOnce(&mut Bm25PgCall)) -> Bm25PgCall {
    let mut x = Bm25PgCall::zeroed();
    x.i[0] = sub;
    fill(&mut x);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_bm25_pg_op` wraps PG calls in `SIFT_HOST_TRY`.
    let st = unsafe { sift_bm25_pg_op(op, &raw mut x, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    x
}

fn ensure_join_sources(rt: *mut c_void) -> Result<JoinSourcesCache, SiftError> {
    if let Some(cur) = JS_CACHE.with(|cell| *cell.borrow())
        && cur.root == rt
    {
        return Ok(cur);
    }
    pg_try(|| unsafe {
        let rt_info = c_d(25, 19, |x| x.p[0] = rt);
        let planner_cxt = rt_info.p[1];
        let all_baserels = rt_info.p[2];
        let arr_size = rt_info.i[1] as usize;
        let old = r3_host_mcxt_switch(planner_cxt);
        let aggregate = sift_agg_rels_have_index(rt, all_baserels);
        let mut scored = ptr::null_mut();
        let mut op_rels = ptr::null_mut();
        let check_ops = !aggregate && sift_store_ops_any() && sift_db_has_extension();
        for i in 1..arr_size {
            let ri = c_d(25, 20, |x| {
                x.p[0] = rt;
                x.i[1] = i as i64;
            });
            let r = ri.p[1];
            if r.is_null() || ri.i[2] != RELOPT_BASEREL as i64 {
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

pub(crate) fn try_d_hooks_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    match (op, sub) {
        (4, 0) => Some(pg_try(|| unsafe {
            let idx = c.p[0];
            let inf = c_d(4, 8, |x| x.p[0] = idx);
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
            let _ = crate::bm25::host_ops::live_ops::r3_host_dir_segs(snap, &mut nsegs);
            let lim = c_d(16, 9, |x| {
                x.p[0] = idx;
                x.p[2] = q;
            });
            if i64::from(nsegs) > lim.i[1] {
                let irred = if !q.is_null() {
                    lim.i[2] as c_int
                } else {
                    crate::flip1_bm25::caches_api::sift_merge_irreducible(snap.cast(), cap)
                };
                if irred > 0 {
                    let _ = c_d(16, 10, |x| {
                        x.p[0] = idx;
                        x.i[1] = i64::from(irred);
                        x.i[2] = i64::from(nsegs);
                        x.u[0] = cap;
                    });
                }
            }
        })),
        (21, 2) if c.i[1] == 2 => Some(pg_try(|| unsafe {
            let (rt, rel, ii) = (c.p[0], c.p[1], c.p[2]);
            let inf = c_d(21, 3, |x| {
                x.p = [
                    rt,
                    rel,
                    ii,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ];
            });
            let ii_info = c_d(21, 1, |x| {
                x.p[0] = ii;
                x.i[1] = 2;
            });
            let mut corr = 0.0f64;
            if ii_info.u[2] == 403 && inf.i[1] != 0 {
                let tup = SearchSysCache3(
                    c_d(21, 6, |_| {}).i[1] as c_int,
                    inf.u[1] as usize,
                    (inf.i[1] as i16) as u16 as usize,
                    0,
                );
                if !tup.is_null() {
                    corr = c_d(21, 6, |x| x.p[0] = tup).f[0];
                    ReleaseSysCache(tup);
                }
            }
            c.f[0] = corr;
        })),
        (21, 2) if c.i[1] == 7 => Some(pg_try(|| unsafe {
            let (rt, rel, bp) = (c.p[0], c.p[1], c.p[2]);
            let rinf = c_d(21, 0, |x| {
                x.p[0] = rel;
                x.i[1] = 1;
            });
            let bmqual = c_d(20, 0, |x| x.p[0] = bp).p[1];
            let wm = c_d(20, 4, |x| x.i[1] = 1).i[3] as usize;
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
            let inf = c_d(21, 4, |x| {
                x.p[0] = ii;
                x.p[1] = qual;
            });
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
                    || c_d(21, 5, |x| {
                        x.p[0] = fl.as_mut_ptr().cast();
                        x.u = [u64::from(coll), v as u64, mn as u64, 0, 0, 0, 0, 0];
                    })
                    .i[1]
                        < 0
                {
                    mn = v;
                }
                if !any
                    || c_d(21, 5, |x| {
                        x.p[0] = fl.as_mut_ptr().cast();
                        x.u = [u64::from(coll), v as u64, mx as u64, 0, 0, 0, 0, 0];
                    })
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
            let _ = c_d(12, 7, |x| {
                x.p = [
                    kind,
                    name,
                    idx,
                    err_p,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ];
                x.b[0] = damaged;
            });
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
            let e = c_d(12, 8, |x| {
                x.p[0] = idx;
                x.p[1] = wt;
                x.p[2] = fn_p;
                x.p[3] = arg_p;
            })
            .p[4];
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
            let sh_sz = c_d(13, 16, |_| {}).u[0] as usize;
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
            let sh = c_d(13, 17, |x| {
                x.p = [
                    ldr,
                    idx,
                    wt,
                    segs,
                    cuts,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ];
                x.i[1] = i64::from(nlive);
                x.i[2] = i64::from(ncuts);
                x.i[3] = i64::from(nw);
            })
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
            let tp = c_d(21, 0, |x| {
                x.p[0] = c.p[2];
                x.i[1] = 1;
            })
            .p[1];
            c.p[3] = adjust_appendrel_attrs_multilevel(c.p[0], c.p[1], c.p[2], tp);
        })),
        (23, 8) => Some(pg_try(|| unsafe {
            let ii_info = c_d(21, 1, |x| {
                x.p[0] = c.p[1];
                x.i[1] = 2;
            });
            let guc = c_d(20, 4, |x| x.i[1] = 1);
            c.i[1] = i64::from(compute_parallel_worker(
                c.p[0],
                -1.0,
                ii_info.u[3] as f64,
                guc.i[4] as c_int,
            ));
        })),
        (25, 0) => Some(pg_try(|| unsafe {
            let (p, expr) = (c.p[0], c.p[1]);
            let pt = c_d(25, 27, |x| {
                x.p[0] = p;
                x.b[0] = false;
            });
            if !list_member(pt.p[2], expr) {
                let target = if pt.b[0] {
                    c_d(25, 27, |x| {
                        x.p[0] = p;
                        x.b[0] = true;
                    })
                    .p[1]
                } else {
                    pt.p[1]
                };
                crate::bm25::pg_b::pg_syms::add_column_to_pathtarget(target, expr, 0);
            }
        })),
        (25, 14) => Some((|| {
            let mt = c.p[0];
            let rlists = pg_try(|| unsafe { c_d(20, 0, |x| x.p[0] = mt).p[4] })?;
            let n = list_len(rlists)?;
            let mut out = ptr::null_mut();
            for i in 0..n {
                let rl = list_nth(rlists, i)?;
                let m = pg_try(|| unsafe {
                    c_d(25, 28, |x| {
                        x.p[0] = mt;
                        x.p[1] = rl;
                    })
                    .p[2]
                })?;
                out = pg_try(|| unsafe { lappend(out, m) })?;
            }
            pg_try(|| unsafe {
                let _ = c_d(25, 29, |x| {
                    x.p[0] = mt;
                    x.p[1] = out;
                });
            })
        })()),
        (25, 1) => Some((|| {
            let (rt, jr, o, i, jt, ex) = (c.p[0], c.p[1], c.p[2], c.p[3], c.i[1] as c_int, c.p[4]);
            pg_try(|| unsafe {
                sift_agg_materialize_inner(rt, jr, o, i, jt, ex);
                let _ = c_d(25, 21, |x| {
                    x.p = [
                        rt,
                        jr,
                        o,
                        i,
                        ex,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ];
                    x.i[1] = i64::from(jt);
                });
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
            let info = pg_try(|| unsafe {
                c_d(25, 22, |x| {
                    x.p[0] = rt;
                    x.p[1] = in_rel;
                    x.p[2] = out_rel;
                })
            })?;
            if !info.b[0]
                || pg_try(|| unsafe { bms_membership(info.p[6]) })? != BMS_SINGLETON as c_int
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
            let rinfo = pg_try(|| unsafe {
                c_d(25, 23, |x| {
                    x.p[0] = rt;
                    x.p[1] = rel;
                })
            })?;
            *c = Bm25PgCall::zeroed();
            c.p[2] = js.scored;
            c.i[1] = rinfo.i[1];
            c.b[0] = rinfo.b[0];
            Ok(())
        })()),
        (30, 6) => Some(pg_try(|| unsafe {
            let _ = c_d(30, 15, |x| *x = *c);
        })),
        #[cfg(feature = "testing")]
        (32, 2) => Some(pg_try(|| unsafe {
            let (fcinfo, o, reset) = (c.p[0], c.p[1].cast::<u64>(), c.b[0]);
            InitMaterializedSRF(fcinfo, 0);
            let (mut us, mut uh) = (0u64, 0u64);
            crate::r3_f2_gp_ffi::uniq_ffi::persist::sift_uniq_persist_stats(&mut us, &mut uh);
            let _ = c_d(32, 5, |x| {
                x.p[1] = o.cast();
                x.b[0] = reset;
            });
            *o.add(25) = us;
            *o.add(26) = uh;
            *o.add(31) = crate::bm25::pg_cache_api::sift_segcache_bytes() as u64;
            *o.add(32) = crate::r3_core_ffi::crt::cache_prog::sift_cache_total_bytes() as u64;
        })),
        #[cfg(feature = "testing")]
        (32, 3) if c.i[1] == 0 => Some(pg_try(|| unsafe {
            let local = if c.p[0].is_null() {
                0
            } else {
                MemoryContextMemAllocated(c.p[0], true)
            };
            if !c.p[1].is_null() {
                crate::r3_core_ffi::core_test::mem_leak::sift_memtrack_note(c.p[1], local);
            }
            let _ = c_d(32, 6, |x| {
                x.p[2] = c.p[2];
                x.i[2] = c.i[2];
                x.u[0] = local as u64;
                x.u[1] = (local.saturating_add(1023) / 1024).min(i32::MAX as usize) as u64;
            });
        })),
        #[cfg(feature = "testing")]
        (32, 0) if c.i[1] == 5 => Some(pg_try(|| unsafe {
            let fcinfo = c.p[0];
            InitMaterializedSRF(fcinfo, 0);
            let args = c_d(32, 4, |x| x.p[0] = fcinfo);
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
