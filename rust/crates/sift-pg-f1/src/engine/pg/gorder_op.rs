use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootDescriptor, RootFormat};
use crate::abi::ws::{SiftCHeadEntC, SiftF1ScanC, SiftSrcUnitC};
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::cube_abi::SiftF1UnitSinkC;
use crate::engine::gorder::GWalkRunSpec;
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::gorder::{
    COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, GORD_SCAN_MIN, GORD_SCAN_MULT, GORD_ZONE_TESTS, HeapRowSlot,
    RowReader, SIFT_AGG_MAX_KEYS, SIFT_CMP_GT, SIFT_CRUN_HEAD_MAX, SiftF1GOrdKeepC, SiftRowsKeepC, SiftStoreQualsC,
    WalkHost, WalkShape, Winners, cmp_clause, gord_answered, int_key_type, int_leaf, pin_values, ucol_add,
    walk_shape_init,
};
use crate::engine::{sift_rs_eng_int_bound_narrow, sift_rs_eng_strat_range};
use crate::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::execution_kernels::group_topk::CSiftAggTopKItem;
use crate::execution_kernels::topn_rows::sift_agg_rows_bound;
use crate::leaf::pg;
use crate::root::pg_callbacks::{cur_mcxt, mcxt_reset, palloc_cur, rel_meta_info};
use crate::scan::SIFT_GORD_PIN_MAX;
use crate::store_run::sift_f1_att_leaf;
use crate::store_run::zone::f1_key_scan_impl;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
unsafe fn keep_reader(
    k: &mut SiftF1GOrdKeepC,
    heap: &HostRel,
    index: &HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let im = rel_meta_info(index.as_ptr())?;
        if !k.reader.is_null() && k.index == im.oid && k.snapshot == snap {
            let rcs = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 7, p0: k.reader).try_run()?;
            let rre = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 8, p0: rcs.p3).try_run()?;
            if rre.b1 {
                return Ok(k.reader);
            }
        }
        if !k.reader.is_null() {
            let _rcl = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: k.reader).try_run()?;
        }
        mcxt_reset(k.cx);
        k.index = im.oid;
        k.snapshot = snap;
        let rop = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: heap.as_ptr(), p2: index.as_ptr(), p3: snap, p4: k.cx)
            .try_run()?;
        k.reader = rop.p3;
        Ok(k.reader)
    }
}
fn sort_desc(item: &CSiftAggTopKItem) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 1, u32s_0: item.sortop);
    unsafe { r.try_call()? };
    Ok(r.i32s_2 == SIFT_CMP_GT)
}
pub(crate) fn rows_shape(spec: &CSiftAggSpec) -> Result<WalkShape<'_>, SiftError> {
    let item = &spec.topk_item[0];
    Ok(WalkShape {
        keys: &spec.keys,
        lead: item.pos as usize,
        collid: item.collid,
        desc: sort_desc(item)?,
        nulls_first: item.nulls_first,
        ties: spec.keys.count() > 1 || spec.topk_ties,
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
        pg_global::result(|| {
            let f = &*arg.cast::<RowsFoldCtx>();
            let rt = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 4, p0: f.fold.get()).try_run()?;
            let _ru = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: f.rows, p1: bs.cast_mut(), p2: kv.cast_mut(), p3: rt.p1, b2: true).try_run()?;
            if !f.totals.is_null() {
                let _rg = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: f.totals, p1: bs.cast_mut(), p2: kv.cast_mut(), p3: av.cast_mut()).try_run()?;
            }
            Ok(())
        });
    }
}
struct RowsOpenCtx {
    cx: *mut HostMemCtx,
    snap: *mut sift_abi::HostSnap,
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
        pg_global::result(|| {
            let o = &*arg.cast::<RowsOpenCtx>();
            let mut sc = o.scan;
            sc.texts = texts;
            let ro = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: o.cx, p1: o.snap, p2: in_p.cast_mut(), p3: quals.cast_mut(), p4: ptr::from_ref(&sc).cast_mut()).try_run()?;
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
        pg_global::result(|| {
            let h = &mut *arg.cast::<HeadSink>();
            let mut ents: [SiftCHeadEntC; SIFT_CRUN_HEAD_MAX as usize] = sift_pg_base::zero::FromZeros::new_zeroed();
            let r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 13, p0: rd.cast_mut(), p1: src, p2: unit.cast_mut(), i32s_3: h.leaf, b1: h.desc, u32s_0: h.want, p3: ents.as_mut_ptr()).try_run()?;
            if !r.b0 {
                out = false;
                return Ok(());
            }
            let isnull = false;
            for i in 0..h.want as usize {
                let _rp = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: h.rows, p1: ptr::addr_of!(ents[i].key).cast_mut(), p2: ptr::from_ref(&isnull).cast_mut(), u64s_0: ents[i].addr, b1: true).try_run()?;
            }
            (&mut *h.stats).run_heads += 1;
            out = true;
            Ok(())
        });
    }
    out
}
pub(crate) unsafe fn begin_walk<'a>(
    sh: &WalkShape<'a>,
    heap: &'a HostRel,
    index: &'a HostRel,
    snap: *mut sift_abi::HostSnap,
    keep: Option<&mut SiftF1GOrdKeepC>,
) -> Result<Option<(Box<WalkHost<'a>>, GWalkRunSpec, *mut c_void)>, SiftError> {
    let Some((lay, leaf, heap_att, collid)) = (unsafe { walk_shape_init(sh, index)? }) else {
        return Ok(None);
    };
    let im = unsafe { rel_meta_info(index.as_ptr())? };
    let indkey_sl = unsafe { opt_slice(im.indkey, im.natts as usize) };
    let nblocks = unsafe { pg_leaf!(RootFormat; i32s_0: 14, p0: heap.as_ptr()).try_run()? }.u32s_1;
    let mut p = Box::new(WalkHost {
        sh: *sh,
        lay,
        heap,
        index,
        heap_att,
        typid: sh.keys[sh.lead].typid,
        collid,
        bound: sift_pg_base::zero::FromZeros::new_zeroed(),
        bounded: Vec::new(),
        pinned: Vec::new(),
        zone: sift_pg_base::zero::FromZeros::new_zeroed(),
        nzone: 0,
        att: [0; SIFT_AGG_MAX_KEYS],
        byval: [false; SIFT_AGG_MAX_KEYS],
        typlen: [0; SIFT_AGG_MAX_KEYS],
        ucol: Default::default(),
        ukeys: true,
        uquals: true,
        quals: ptr::null_mut(),
        econtext: ptr::null_mut(),
        stored: unsafe { HeapRowSlot::for_values(heap)? },
        confirmed: unsafe { HeapRowSlot::for_table(heap)? },
        exact: unsafe { HeapRowSlot::for_table(heap)? },
        reader: unsafe { RowReader::open(heap, snap)? },
        nblocks,
    });
    for (i, k) in sh.keys.iter().enumerate() {
        p.att[i] = indkey_sl[(k.attno - 1) as usize];
        let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: i32::from(p.att[i]), p0: heap.as_ptr()).try_run()? };
        p.typlen[i] = rtd.i32s_3 as i16;
        p.byval[i] = rtd.b3;
        if i != sh.lead {
            let att_i = p.att[i];
            p.ukeys &= int_key_type(k.typid) && unsafe { ucol_add(&mut p, att_i)? };
        }
    }
    for q in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sh.clauses.cast()) } {
        let mut att = 0i16;
        let mut vals = [0i64; SIFT_GORD_PIN_MAX];
        let strat = unsafe { cmp_clause(q.cast(), sh.relid, &mut att, &mut vals[0])? };
        let n = unsafe { pin_values(q, sh.relid, strat, &mut att, &mut vals)? };
        let qleaf = if strat != 0 || n > 0 { unsafe { int_leaf(lay, index, att)? } } else { -1 };
        if qleaf >= 0 && (p.nzone as usize) < GORD_ZONE_TESTS {
            let idx = p.nzone as usize;
            p.zone[idx] = sift_pg_base::zero::FromZeros::new_zeroed();
            p.zone[idx].col = qleaf;
            p.zone[idx].lo = i64::MIN;
            p.zone[idx].hi = i64::MAX;
            if strat == 0 {
                for k in 0..n {
                    p.zone[idx].vals[k] = vals[k];
                }
                p.zone[idx].nvals = n as c_int;
                p.nzone += 1;
            } else if sift_rs_eng_strat_range(strat, vals[0], &mut p.zone[idx].lo, &mut p.zone[idx].hi) {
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
        } else if qleaf >= 0 && p.collid == 0 && n > 0 && n <= SIFT_GORD_PIN_MAX - (p.bound.npin as usize) {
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
    let reader = if let Some(keep) = keep {
        unsafe { keep_reader(keep, heap, index, snap)? }
    } else {
        let rop = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: heap.as_ptr(), p2: index.as_ptr(), p3: snap, p4: cur_mcxt())
                .try_run()?
        };
        rop.p3
    };
    let rcs = unsafe { pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 7, p0: reader).try_run()? };
    let mut rst = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 4, p0: heap.as_ptr(), i32s_2: i32::from(p.heap_att));
    unsafe { rst.try_call()? };
    let relpages = rst.f64s_2;
    let vis = if relpages > 0.0 { (rst.f64s_3 / relpages).min(1.0) } else { 0.0 };
    let corr = if rst.b0 { rst.f64s_1 } else { 0.0 };
    let spec = GWalkRunSpec {
        cx: unsafe { cur_mcxt() },
        colsource: rcs.p3.cast(),
        leaf,
        rows: sh.rows as u32,
        skip: sh.skip,
        desc: sh.desc,
        nulls_first: sh.nulls_first,
        ties: sh.ties,
        is_text: collid != 0,
        collid,
        budget: GORD_SCAN_MIN.max(GORD_SCAN_MULT * sh.rows),
        has_clauses: !sh.clauses.is_null(),
        relpages,
        vis,
        corr,
    };
    Ok(Some((p, spec, reader)))
}
/// # Safety
/// `reader` is null or the open reader of the walk, and nobody else closes it when `close_reader` is set.
pub(crate) unsafe fn end_walk(p: Box<WalkHost<'_>>, reader: *mut c_void, close_reader: bool) {
    if close_reader && !reader.is_null() {
        let _ = unsafe { pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: reader).try_run() };
    }
    let econtext = p.econtext;
    drop(p);
    if !econtext.is_null() {
        let _ = unsafe { pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: econtext).try_run() };
    }
}
pub(crate) unsafe fn can_use_gorder(
    spec_p: *const sift_abi::handles::SiftAggSpec,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    simple: bool,
) -> bool {
    let spec = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    if !simple || index.is_null() || spec.nderive != 0 || (spec.rows_unbounded && !spec.vqual.is_null()) {
        return false;
    }
    for i in 0..nkeys {
        let strat = unsafe { core::ptr::read_unaligned(keys.byte_add(i as usize * 72 + 6).cast::<u16>()) } as i32;
        if strat == i32::from(COL_STRAT_JSONB_EXISTS) || strat == i32::from(COL_STRAT_JSONB_TYPE) {
            return false;
        }
    }
    true
}
pub(crate) unsafe fn prepare_rows<'a>(
    cx: *mut HostMemCtx,
    spec_p: *const sift_abi::handles::SiftAggSpec,
    index: *mut HostRel,
    keys: *mut c_void,
    keep_p: *mut c_void,
    nkeys: c_int,
) -> Result<(WalkShape<'a>, *mut SiftF1GOrdKeepC), SiftError> {
    let spec: &'a CSiftAggSpec = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    let sh = {
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let mut val = rows_shape(spec)?;
        let rsq = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: index, p1: keys, i32s_3: nkeys, b0: true)
                .try_run()?
        };
        val.clauses = unsafe { pg::list_concat(rsq.p2.cast(), spec.vqual.cast()) }?.cast();
        val
    };
    let keep = keep_p.cast::<SiftRowsKeepC>();
    if let Some(kr) = unsafe { keep.as_mut() }
        && kr.state.is_null()
    {
        let kcx = kr.cx;
        let k = {
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(kcx) };
            let k = unsafe { palloc_cur(size_of::<SiftF1GOrdKeepC>(), true)? }.cast::<SiftF1GOrdKeepC>();
            unsafe { (&mut *k).cx = crate::root::pg_callbacks::mcxt_create_mem(kcx, c"sift f1 gorder kept reader")? };
            k
        };
        kr.state = k.cast();
    }
    Ok((sh, unsafe { keep.as_ref().map_or(ptr::null_mut(), |kr| kr.state.cast()) }))
}
pub(crate) unsafe fn release_rows(
    rows: *mut c_void,
    stats_p: *mut sift_abi::handles::SiftAggScanStats,
    w: &Winners,
    nkeys: usize,
    answered: bool,
) -> Result<(), SiftError> {
    let stats = unsafe { &mut *stats_p.cast::<CSiftAggScanStats>() };
    if answered {
        for (tid, values, nulls) in w.rows(nkeys) {
            let (values, nulls) = (values.as_ptr().cast_mut(), nulls.as_ptr().cast_mut());
            unsafe {
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 3, p0: rows, p1: values, p2: nulls, u64s_0: tid, b0: true).try_run()?
            };
        }
    }
    stats.batches += u64::from(answered);
    stats.rows += w.examined;
    stats.global_order_reads += u64::from(answered);
    stats.global_order_fetches += if answered { w.fetched } else { 0 };
    stats.rows_skipped = if answered { w.skipped } else { 0 };
    gord_answered(answered);
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn finish_order(
    cx: *mut HostMemCtx,
    spec_p: *const sift_abi::handles::SiftAggSpec,
    rows: *mut c_void,
    totals: *mut c_void,
    star: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    quals_p: *const sift_abi::PgList,
    snap: *mut sift_abi::HostSnap,
    stats_p: *mut sift_abi::handles::SiftAggScanStats,
    next_chunk_p: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    let spec = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    let quals = quals_p.cast::<SiftStoreQualsC>();
    let stats = stats_p.cast::<CSiftAggScanStats>();
    let next_chunk = next_chunk_p as usize;
    let is_table = index.is_null();
    let host = if is_table { heap } else { index };
    let mut scan: SiftF1ScanC = sift_pg_base::zero::FromZeros::new_zeroed();
    if !is_table {
        scan = unsafe {
            f1_key_scan_impl(
                &*index,
                opt_slice(keys.cast(), nkeys.max(0) as usize),
                Some(spec),
                star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
            )?
        };
    }
    let q_list = if is_table {
        unsafe { (&*quals).clauses }
    } else {
        let rsq = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: index, p1: keys, i32s_3: nkeys, b0: true)
                .try_run()?
        };
        rsq.p2.cast()
    };
    let mut emit = RowsFoldCtx { rows, totals, fold: core::cell::Cell::default() };
    let mut a = SiftSrcFoldArgsC {
        spec: spec_p.cast(),
        group: if !star.is_null() { totals } else { ptr::null_mut() },
        stats: stats.cast(),
        star,
        rows: if !star.is_null() { rows } else { ptr::null_mut() },
        gate: ptr::null(),
        emit: if star.is_null() { Some(rows_emit_tramp) } else { None },
        emit_arg: if star.is_null() { ptr::from_mut(&mut emit).cast() } else { ptr::null_mut() },
        host: host.cast(),
        is_table,
        quals: q_list.cast(),
        estate: if is_table { unsafe { (&*quals).estate } } else { ptr::null_mut() },
    };
    let fold = unsafe { crate::engine::pg::hyb_scope::create_fold(cx, c"sift f1 rows fold", &mut a)? };
    emit.fold.set(fold);
    let spec_keys = &*spec.keys;
    let k0 = &spec_keys[spec.topk_item[0].pos as usize];
    let mut hs_box: Option<Box<HeadSink>> = None;
    if totals.is_null() && star.is_null() && next_chunk == 0 {
        let filtered = if is_table { !unsafe { (&*quals).clauses.is_null() } } else { nkeys > 0 };
        if !filtered
            && spec.keys.count() == 1
            && k0.jleaf == 0
            && int_key_type(k0.typid)
            && spec.nderive == 0
            && spec.vqual.is_null()
            && spec.topk > 0
            && spec.topk <= SIFT_CRUN_HEAD_MAX
        {
            let rlay = unsafe {
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: host, b0: is_table).try_run()?
            };
            let lay = rlay.p3.cast::<SiftSrcLayoutC>();
            let lp = unsafe { sift_f1_att_leaf(lay, k0.attno) };
            if !lp.is_null() {
                let mut h = Box::new(HeadSink {
                    sink: SiftF1UnitSinkC { offer: Some(head_offer_tramp), arg: ptr::null_mut() },
                    rows,
                    stats,
                    leaf: unsafe { lp.offset_from((&*lay).leaf) as c_int },
                    desc: sort_desc(&spec.topk_item[0])?,
                    want: spec.topk,
                });
                let hptr: *mut HeadSink = &mut *h;
                h.sink.arg = hptr.cast();
                scan.cube = ptr::addr_of!(h.sink).cast();
                hs_box = Some(h);
            }
        }
    }
    if !is_table && totals.is_null() && star.is_null() && k0.jleaf == 0 {
        scan.bound = unsafe { sift_agg_rows_bound(rows.cast()).cast() };
        scan.bound_att = k0.attno;
    }
    let mut ropen = RowsOpenCtx { cx, snap, scan };
    if next_chunk == 0 {
        let _rr = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 1, p0: fold, p1: ptr::from_mut(&mut ropen), p2: rows_open_tramp as *mut u8).try_run()?
        };
    } else {
        loop {
            let rnc = unsafe {
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 7, p0: next_chunk as *mut u8, p1: chunk_arg)
                    .try_run()?
            };
            if !rnc.b0 {
                break;
            }
            let bridge = rnc.p2;
            let _rcc =
                unsafe { pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 5, p0: stats, p1: bridge).try_run()? };
            ropen.scan.bridge = bridge;
            let _rr = unsafe {
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 1, p0: fold, p1: ptr::from_mut(&mut ropen), p2: rows_open_tramp as *mut u8).try_run()?
            };
        }
    }
    let _rfin = unsafe { pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 2, p0: fold, b0: true).try_run()? };
    drop(hs_box);
    Ok(())
}
