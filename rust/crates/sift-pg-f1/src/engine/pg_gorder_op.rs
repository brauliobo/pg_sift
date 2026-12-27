//! `gord_op` dispatcher and rows-fold / head-sink helpers (`f1_pg_parallel_build.c` op 2/3).

use crate::abi::pg_req::{
    ParallelJson, ParallelPlanner, RootDescriptor, RootFormat, RootMemory, RootPage,
};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::abi::ws::{SiftCHeadEntC, SiftF1ScanC, SiftSrcUnitC};

use crate::col::pg_prim::CpgCall;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::gorder::{GWalkRunSpec, GWalkWinnersOut};
use crate::engine::pg_cal_key::SiftSrcFoldArgsC;
use crate::engine::pg_gorder::{
    COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, GORD_SCAN_MIN, GORD_SCAN_MULT, GORD_ZONE_TESTS,
    GW_CBS, SIFT_AGG_MAX_KEYS, SIFT_CMP_GT, SIFT_CRUN_HEAD_MAX, SiftF1GOrdKeepC, SiftF1GWalkShapeC,
    SiftRowsKeepC, SiftStoreQualsC, WalkHost, cmp_clause, gord_answered, int_key_type, int_leaf,
    pin_values, ucol_add, walk_shape_init,
};
use crate::engine::{sift_rs_eng_int_bound_narrow, sift_rs_eng_strat_range};
use crate::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::execution_kernels::group_topk::CSiftAggTopKItem;
use crate::execution_kernels::topn_rows::sift_agg_rows_bound;
use crate::root::pg_callbacks::{
    cur_mcxt, list_len, list_nth_ptr, mcxt_reset, mcxt_switch, palloc_cur, rel_meta_info,
};
use crate::scan::SIFT_GORD_PIN_MAX;
use crate::store_ops::sift_f1_att_leaf;
use crate::store_ops::zone::{sift_rs_f1_key_scan, sift_rs_f1_star_prunes};

unsafe fn keep_reader(
    k: &mut SiftF1GOrdKeepC,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    snap: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    if !k.reader.is_null() && k.index == im.oid && k.snapshot == snap {
        let mut rcs = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 7, p0: k.reader);
        unsafe { rcs.try_call()? };
        let mut rre = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 8, p0: rcs.p3);
        unsafe { rre.try_call()? };
        if rre.b1 {
            return Ok(k.reader);
        }
    }
    if !k.reader.is_null() {
        let mut rcl = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: k.reader);
        unsafe { rcl.try_call()? };
    }
    unsafe { mcxt_reset(k.cx) };
    k.index = im.oid;
    k.snapshot = snap;
    let mut rop = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: heap.cast(), p2: index.cast(), p3: snap, p4: k.cx.cast());
    unsafe { rop.try_call()? };
    k.reader = rop.p3;
    Ok(k.reader)
}

unsafe fn sort_desc(item: &CSiftAggTopKItem) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 1, u32s_0: item.sortop);
    unsafe { r.try_call()? };
    Ok(r.i32s_2 == SIFT_CMP_GT)
}

pub(super) unsafe fn rows_shape(spec: &CSiftAggSpec) -> Result<SiftF1GWalkShapeC, SiftError> {
    let item = &spec.topk_item[0];
    Ok(SiftF1GWalkShapeC {
        nkeys: spec.nkeys,
        key: spec.key,
        lead: item.pos,
        collid: item.collid,
        desc: unsafe { sort_desc(item)? },
        nulls_first: item.nulls_first,
        ties: spec.nkeys > 1 || spec.topk_ties,
        rows: u64::from(spec.topk),
        skip: spec.skip_rows,
        clauses: ptr::null_mut(),
        relid: 1,
    })
}

struct RowsFoldCtx {
    rows: *mut c_void,
    totals: *mut c_void,
    fold: core::cell::Cell<*mut c_void>,
}

unsafe extern "C" fn rows_emit_tramp(
    arg: *mut c_void,
    bs: *const c_void,
    kv: *const *mut c_void,
    av: *const *mut c_void,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let f = &*arg.cast::<RowsFoldCtx>();
            let mut rt = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 4, p0: f.fold.get());
            rt.try_call()?;
            let mut ru = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: f.rows, p1: bs.cast_mut(), p2: kv.cast_mut().cast(), p3: rt.p1, b2: true);
            ru.try_call()?;
            if !f.totals.is_null() {
                let mut rg = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: f.totals, p1: bs.cast_mut(), p2: kv.cast_mut().cast(), p3: av.cast_mut().cast());
                rg.try_call()?;
            }
            Ok(())
        });
    }
}

struct RowsOpenCtx {
    cx: *mut HostMemCtx,
    snap: *mut c_void,
    scan: SiftF1ScanC,
}

unsafe extern "C" fn rows_open_tramp(
    arg: *mut c_void,
    in_p: *const c_void,
    quals: *const c_void,
    texts: *const c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            let o = &*arg.cast::<RowsOpenCtx>();
            let mut sc = o.scan;
            sc.texts = texts;
            let mut ro = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: o.cx.cast(), p1: o.snap, p2: in_p.cast_mut(), p3: quals.cast_mut(), p4: ptr::from_ref(&sc).cast_mut().cast());
            ro.try_call()?;
            out = ro.p2;
            Ok(())
        });
    }
    out
}

struct HeadSink {
    sink: SiftF1UnitSinkC,
    rows: *mut c_void,
    stats: *mut CSiftAggScanStats,
    leaf: c_int,
    desc: bool,
    want: u32,
}

unsafe extern "C" fn head_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let h = &mut *arg.cast::<HeadSink>();
            let mut ents: [SiftCHeadEntC; SIFT_CRUN_HEAD_MAX as usize] = core::mem::zeroed();
            let mut r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 13, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut().cast(), i32s_3: h.leaf, b1: h.desc, u32s_0: h.want, p3: ents.as_mut_ptr().cast());
            r.try_call()?;
            if !r.b0 {
                out = false;
                return Ok(());
            }
            let isnull = false;
            for i in 0..h.want as usize {
                let mut rp = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: h.rows, p1: ptr::addr_of!(ents[i].key).cast_mut().cast(), p2: ptr::from_ref(&isnull).cast_mut().cast(), u64s_0: ents[i].addr, b1: true);
                rp.try_call()?;
            }
            (*h.stats).run_heads += 1;
            out = true;
            Ok(())
        });
    }
    out
}

pub(super) unsafe fn gord_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    match op {
        1 => {
            let sh = unsafe { &*c.p[0].cast::<SiftF1GWalkShapeC>() };
            let (heap, index, snap, keep) = (c.p[1], c.p[2], c.p[3], c.p[4]);
            let rs = unsafe { &mut *c.p[5].cast::<GWalkRunSpec>() };
            let Some((lay, leaf, heap_att, collid)) =
                (unsafe { walk_shape_init(sh, index.cast())? })
            else {
                c.b[0] = false;
                return Ok(());
            };
            c.b[0] = true;
            let im = unsafe { rel_meta_info(index.cast())? };
            let mut p = Box::new(WalkHost {
                sh,
                lay,
                heap: heap.cast(),
                index: index.cast(),
                snapshot: snap,
                heap_att,
                typid: unsafe { (*sh.key.add(sh.lead as usize)).typid },
                collid,
                bound: unsafe { MaybeUninit::zeroed().assume_init() },
                bounded: Vec::new(),
                pinned: Vec::new(),
                zone: unsafe { MaybeUninit::zeroed().assume_init() },
                nzone: 0,
                att: [0; SIFT_AGG_MAX_KEYS],
                byval: [false; SIFT_AGG_MAX_KEYS],
                typlen: [0; SIFT_AGG_MAX_KEYS],
                ucol: Vec::new(),
                ucol_leaf: Vec::new(),
                ukeys: true,
                uquals: true,
                quals: ptr::null_mut(),
                econtext: ptr::null_mut(),
                uslot: ptr::null_mut(),
                slot: ptr::null_mut(),
                xslot: ptr::null_mut(),
                fetch: ptr::null_mut(),
                nblocks: 0,
            });
            for (i, k) in unsafe { sift_pg_base::guard::opt_slice(sh.key, sh.nkeys as usize) }
                .iter()
                .enumerate()
            {
                p.att[i] = unsafe { *im.indkey.add((k.attno - 1) as usize) };
                let mut rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(p.att[i]), p0: heap);
                unsafe { rtd.try_call()? };
                p.typlen[i] = rtd.i32s_3 as i16;
                p.byval[i] = rtd.b3;
                if i as c_int != sh.lead {
                    let att_i = p.att[i];
                    p.ukeys &= int_key_type(k.typid) && unsafe { ucol_add(&mut p, att_i)? };
                }
            }
            let nc = unsafe { list_len(sh.clauses) };
            for ci in 0..nc {
                let q = unsafe { list_nth_ptr(sh.clauses, ci) };
                let mut att = 0i16;
                let mut vals = [0i64; SIFT_GORD_PIN_MAX];
                let strat = unsafe { cmp_clause(q, sh.relid, &mut att, &mut vals[0])? };
                let n = unsafe { pin_values(q, sh.relid, strat, &mut att, &mut vals)? };
                let qleaf = if strat != 0 || n > 0 {
                    unsafe { int_leaf(lay, index.cast(), att)? }
                } else {
                    -1
                };
                if qleaf >= 0 && (p.nzone as usize) < GORD_ZONE_TESTS {
                    let idx = p.nzone as usize;
                    p.zone[idx] = unsafe { MaybeUninit::zeroed().assume_init() };
                    p.zone[idx].col = qleaf;
                    p.zone[idx].lo = i64::MIN;
                    p.zone[idx].hi = i64::MAX;
                    if strat == 0 {
                        for k in 0..n {
                            p.zone[idx].vals[k] = vals[k];
                        }
                        p.zone[idx].nvals = n as c_int;
                        p.nzone += 1;
                    } else if sift_rs_eng_strat_range(
                        strat,
                        vals[0],
                        &mut p.zone[idx].lo,
                        &mut p.zone[idx].hi,
                    ) {
                        p.nzone += 1;
                    }
                }
                if strat != 0 && att == p.heap_att {
                    sift_rs_eng_int_bound_narrow(
                        strat,
                        vals[0],
                        &mut p.bound.has_lo,
                        &mut p.bound.lo,
                        &mut p.bound.has_hi,
                        &mut p.bound.hi,
                    );
                    p.bounded.push(q);
                } else if qleaf >= 0
                    && p.collid == 0
                    && n > 0
                    && n <= SIFT_GORD_PIN_MAX - (p.bound.npin as usize)
                {
                    let dup = (0..p.bound.npin as usize).any(|i| p.bound.pinleaf[i] == qleaf);
                    if !dup {
                        for &v in vals.iter().take(n) {
                            let idx = p.bound.npin as usize;
                            p.bound.pinleaf[idx] = qleaf;
                            p.bound.pinval[idx] = v;
                            p.bound.npin += 1;
                            p.pinned.push(q);
                        }
                    }
                }
            }
            let mut rus = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: heap, b0: true);
            unsafe { rus.try_call()? };
            p.uslot = rus.p1;
            let mut rsl1 = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true);
            let mut rsl2 = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true);
            let mut rft = pg_leaf!(RootPage; i32s_0: 8, p0: heap);
            let mut rnb = pg_leaf!(RootFormat; i32s_0: 14, p0: heap);
            unsafe {
                rsl1.try_call()?;
                rsl2.try_call()?;
                rft.try_call()?;
                rnb.try_call()?;
            }
            p.slot = rsl1.p1;
            p.xslot = rsl2.p1;
            p.fetch = rft.p1;
            p.nblocks = rnb.u32s_1;

            let reader = if keep.is_null() {
                let mut rop = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: heap, p2: index, p3: snap, p4: unsafe { cur_mcxt() }.cast());
                unsafe { rop.try_call()? };
                rop.p3
            } else {
                unsafe {
                    keep_reader(
                        &mut *keep.cast::<SiftF1GOrdKeepC>(),
                        heap.cast(),
                        index.cast(),
                        snap,
                    )?
                }
            };
            let mut rcs = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 7, p0: reader);
            unsafe { rcs.try_call()? };
            let mut rst = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 4, p0: heap, i32s_2: i32::from(p.heap_att));
            unsafe { rst.try_call()? };
            let relpages = rst.f64s_2;
            let vis = if relpages > 0.0 {
                (rst.f64s_3 / relpages).min(1.0)
            } else {
                0.0
            };
            let corr = if rst.b0 { rst.f64s_1 } else { 0.0 };

            let has_b = p.bound.has_lo || p.bound.has_hi || p.bound.npin > 0;
            let raw = Box::into_raw(p);
            *rs = GWalkRunSpec {
                cx: unsafe { cur_mcxt() },
                colsource: rcs.p3,
                leaf,
                rows: sh.rows as u32,
                skip: sh.skip,
                desc: sh.desc,
                nulls_first: sh.nulls_first,
                ties: sh.ties,
                is_text: collid != 0,
                collid,
                nkeys: sh.nkeys,
                budget: GORD_SCAN_MIN.max(GORD_SCAN_MULT * sh.rows),
                bound: if has_b {
                    unsafe { ptr::addr_of!((*raw).bound) }
                } else {
                    ptr::null()
                },
                has_clauses: !sh.clauses.is_null(),
                ukeys: unsafe { (*raw).ukeys },
                nucol: unsafe { (*raw).ucol_leaf.len() as c_int },
                ucol_leaf: unsafe { (*raw).ucol_leaf.as_ptr() },
                zone: unsafe { (*raw).zone.as_ptr() },
                nzone: unsafe { (*raw).nzone },
                relpages,
                vis,
                corr,
            };
            c.p[0] = raw.cast();
            c.p[1] = ptr::from_ref(&GW_CBS).cast_mut().cast();
            c.p[2] = reader;
        }
        2 => {
            let p = unsafe { Box::from_raw(c.p[0].cast::<WalkHost>()) };
            if c.b[0] && !c.p[1].is_null() {
                let mut rcl =
                    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: c.p[1]);
                let _ = unsafe { rcl.try_call() };
            }
            let mut rfe = pg_leaf!(RootPage; i32s_0: 7, p0: p.fetch, b0: true);
            let mut rs1 = pg_leaf!(RootPage; i32s_0: 7, p0: p.slot, b1: true);
            let mut rs2 = pg_leaf!(RootPage; i32s_0: 7, p0: p.xslot, b1: true);
            let mut rs3 = pg_leaf!(RootPage; i32s_0: 7, p0: p.uslot, b1: true);
            unsafe {
                let _ = rfe.try_call();
                let _ = rs1.try_call();
                let _ = rs2.try_call();
                let _ = rs3.try_call();
            }
            if !p.econtext.is_null() {
                let mut rfc =
                    pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: p.econtext);
                let _ = unsafe { rfc.try_call() };
            }
        }
        3 => {
            let spec = unsafe { &*c.p[0].cast::<CSiftAggSpec>() };
            let keys = c.p[2];
            let nkeys = c.i[0] as c_int;
            let mut ok = c.b[0]
                && !c.p[1].is_null()
                && spec.nderive == 0
                && !(spec.rows_unbounded && !spec.vqual.is_null());
            for i in 0..nkeys {
                if !ok {
                    break;
                }
                // Read `keys[i].sk_strategy` via `f1_pg_index_scan.c`? No, `ScanKeyData` has `sk_strategy` at fixed offset 8 (int, i16, u16)!
                // Wait: `sk_flags: int32 (0..4), sk_attno: i16 (4..6), sk_strategy: u16 (6..8)`!
                let strat = unsafe { *(keys.byte_add(i as usize * 72 + 6).cast::<u16>()) } as i32;
                ok = strat != i32::from(COL_STRAT_JSONB_EXISTS)
                    && strat != i32::from(COL_STRAT_JSONB_TYPE);
            }
            c.b[1] = ok;
        }
        4 => {
            let cx: *mut HostMemCtx = c.p[0].cast();
            let spec = unsafe { &*c.p[1].cast::<CSiftAggSpec>() };
            let old = unsafe { mcxt_switch(cx) };
            let sh_res = (|| -> Result<*mut SiftF1GWalkShapeC, SiftError> {
                let sh = unsafe { palloc_cur(size_of::<SiftF1GWalkShapeC>(), false)? }
                    .cast::<SiftF1GWalkShapeC>();
                let mut val = unsafe { rows_shape(spec)? };
                let mut rsq = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: c.p[2], p1: c.p[3], i32s_3: c.i[0] as i32, b0: true);
                unsafe { rsq.try_call()? };
                let rcat = unsafe { pg::list_concat(rsq.p2, spec.vqual) }?;
                val.clauses = rcat;
                unsafe { *sh = val };
                Ok(sh)
            })();
            unsafe { mcxt_switch(old) };
            let sh = sh_res?;
            let keep = c.p[4].cast::<SiftRowsKeepC>();
            if !keep.is_null() && unsafe { (*keep).state.is_null() } {
                let kcx = unsafe { (*keep).cx };
                let old2 = unsafe { mcxt_switch(kcx) };
                let k_res = (|| -> Result<*mut SiftF1GOrdKeepC, SiftError> {
                    let k = unsafe { palloc_cur(size_of::<SiftF1GOrdKeepC>(), true)? }
                        .cast::<SiftF1GOrdKeepC>();
                    let mut rmc = pg_leaf!(RootMemory; i32s_0: 0, p0: kcx.cast(), p1: c"sift f1 gorder kept reader".as_ptr().cast_mut().cast(), b1: true);
                    unsafe { rmc.try_call()? };
                    unsafe { (*k).cx = rmc.p2.cast() };
                    Ok(k)
                })();
                unsafe { mcxt_switch(old2) };
                unsafe { (*keep).state = k_res?.cast() };
            }
            c.p[0] = sh.cast();
            c.p[1] = if !keep.is_null() {
                unsafe { (*keep).state }
            } else {
                ptr::null_mut()
            };
        }
        5 => {
            let rows = c.p[0];
            let stats = unsafe { &mut *c.p[1].cast::<CSiftAggScanStats>() };
            let w = unsafe { &*c.p[2].cast::<GWalkWinnersOut>() };
            let nkeys = unsafe { (*c.p[3].cast::<CSiftAggSpec>()).nkeys } as usize;
            if c.b[0] {
                for i in 0..w.n as usize {
                    let mut rp = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: rows, p1: unsafe { w.val.add(i * nkeys).cast() }, p2: unsafe { w.nul.add(i * nkeys).cast() }, u64s_0: unsafe { *w.tid.add(i) }, b0: true);
                    unsafe { rp.try_call()? };
                }
            }
            stats.batches += u64::from(c.b[0]);
            stats.rows += w.examined;
            stats.global_order_reads += u64::from(c.b[0]);
            stats.global_order_fetches += if c.b[0] { w.fetched } else { 0 };
            stats.rows_skipped = if c.b[0] { w.skipped } else { 0 };
            gord_answered(c.b[0]);
        }
        6 => {
            let cx: *mut HostMemCtx = c.p[0].cast();
            let spec = unsafe { &*c.p[1].cast::<CSiftAggSpec>() };
            let (rows, totals, star, heap) = (c.p[2], c.p[3], c.p[4], c.p[5]);
            let index = c.u[0] as usize as *mut c_void;
            let keys = c.u[1] as usize as *mut c_void;
            let quals = c.u[2] as usize as *const SiftStoreQualsC;
            let snap = c.u[3] as usize as *mut c_void;
            let stats = c.u[4] as usize as *mut CSiftAggScanStats;
            let next_chunk = c.u[5] as usize;
            let nkeys = c.i[0] as c_int;
            let chunk_arg = c.i[1] as usize as *mut c_void;
            let is_table = index.is_null();
            let host = if is_table { heap } else { index };

            let mut scan: SiftF1ScanC = unsafe { MaybeUninit::zeroed().assume_init() };
            if !is_table {
                unsafe { sift_rs_f1_key_scan(index.cast(), keys, nkeys, c.p[1], &mut scan) }?;
                unsafe { sift_rs_f1_star_prunes(index.cast(), star, &mut scan) }?;
            }
            let q_list = if is_table {
                unsafe { (*quals).clauses }
            } else {
                let mut rsq = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: index, p1: keys, i32s_3: nkeys, b0: true);
                unsafe { rsq.try_call()? };
                rsq.p2
            };
            let mut emit = RowsFoldCtx {
                rows,
                totals,
                fold: core::cell::Cell::default(),
            };
            let mut a = SiftSrcFoldArgsC {
                spec: c.p[1],
                group: if !star.is_null() {
                    totals
                } else {
                    ptr::null_mut()
                },
                stats: stats.cast(),
                star,
                rows: if !star.is_null() {
                    rows
                } else {
                    ptr::null_mut()
                },
                gate: ptr::null(),
                emit: if star.is_null() {
                    Some(rows_emit_tramp)
                } else {
                    None
                },
                emit_arg: if star.is_null() {
                    ptr::from_mut(&mut emit).cast()
                } else {
                    ptr::null_mut()
                },
                host,
                is_table,
                quals: q_list,
                estate: if is_table {
                    unsafe { (*quals).estate }
                } else {
                    ptr::null_mut()
                },
            };
            let fold = unsafe {
                super::pg_hyb_scope::create_fold(cx.cast(), c"sift f1 rows fold", &mut a)?
            };
            emit.fold.set(fold);

            let mut hs_box: Option<Box<HeadSink>> = None;
            if totals.is_null() && star.is_null() && next_chunk == 0 {
                let filtered = if is_table {
                    !unsafe { (*quals).clauses.is_null() }
                } else {
                    nkeys > 0
                };
                let k0 = unsafe { &*spec.key.add(spec.topk_item[0].pos as usize) };
                if !filtered
                    && spec.nkeys == 1
                    && k0.jleaf == 0
                    && int_key_type(k0.typid)
                    && spec.nderive == 0
                    && spec.vqual.is_null()
                    && spec.topk > 0
                    && spec.topk <= SIFT_CRUN_HEAD_MAX
                {
                    let mut rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: host, b0: is_table);
                    unsafe { rlay.try_call()? };
                    let lay = rlay.p3.cast::<SiftSrcLayoutC>();
                    let lp = unsafe { sift_f1_att_leaf(lay, k0.attno) };
                    if !lp.is_null() {
                        let mut h = Box::new(HeadSink {
                            sink: SiftF1UnitSinkC {
                                offer: Some(head_offer_tramp),
                                arg: ptr::null_mut(),
                            },
                            rows,
                            stats,
                            leaf: unsafe { lp.offset_from((*lay).leaf) as c_int },
                            desc: unsafe { sort_desc(&spec.topk_item[0])? },
                            want: spec.topk,
                        });
                        let hptr: *mut HeadSink = &mut *h;
                        h.sink.arg = hptr.cast();
                        scan.cube = ptr::addr_of!(h.sink).cast();
                        hs_box = Some(h);
                    }
                }
            }
            if !is_table
                && totals.is_null()
                && star.is_null()
                && unsafe { (*spec.key.add(spec.topk_item[0].pos as usize)).jleaf } == 0
            {
                scan.bound = unsafe { sift_agg_rows_bound(rows.cast()).cast() };
                scan.bound_att = unsafe { (*spec.key.add(spec.topk_item[0].pos as usize)).attno };
            }
            let mut ropen = RowsOpenCtx { cx, snap, scan };
            if next_chunk == 0 {
                let mut rr = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 1, p0: fold, p1: ptr::from_mut(&mut ropen).cast(), p2: rows_open_tramp as *mut c_void);
                unsafe { rr.try_call()? };
            } else {
                loop {
                    let mut rnc = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 7, p0: next_chunk as *mut c_void, p1: chunk_arg);
                    unsafe { rnc.try_call()? };
                    if !rnc.b0 {
                        break;
                    }
                    let bridge = rnc.p2;
                    let mut rcc = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 5, p0: stats.cast(), p1: bridge);
                    unsafe { rcc.try_call()? };
                    ropen.scan.bridge = bridge;
                    let mut rr = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 1, p0: fold, p1: ptr::from_mut(&mut ropen).cast(), p2: rows_open_tramp as *mut c_void);
                    unsafe { rr.try_call()? };
                }
            }
            let mut rfin =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 2, p0: fold, b0: true);
            unsafe { rfin.try_call()? };
            drop(hs_box);
        }
        _ => {}
    }
    Ok(())
}
