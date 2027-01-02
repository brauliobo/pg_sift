use crate::bm25::SiftSegEntry;
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::build::pg::ops::ColBuild;
use crate::build::ranges::sift_rs_colb_range_of_key;
use crate::build::run::{sift_rs_colb_budget, sift_rs_colb_compact_pick};
use crate::build::{ColRangesC, SIFT_BUILD_SOURCE_HEAP, sift_col_build_source};
use crate::col::pg_prim::{sift_cpg_mem_assert, sift_cpg_store_imm_extents, sift_cpg_wt_release};
use crate::common::host_out;
use crate::consts::{SIFT_ROWFILE_BLOCK_MAX, SIFT_ROWFILE_BLOCK_MIN};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, sift_cbatch_create, sift_cbatch_release};
use crate::core::order_bound::sift_colk_unit_rows;
use crate::core::rows::{Columns, LeafRow};
use crate::core::rows::{RowBatch, RowBuf};
use crate::maint::merge::orch::begin_colw_gen;
use crate::order::merge::colk_merge_rs;
use crate::order::sift_rs_colk_write;
use crate::order::streams::sift_rs_colk_streams;
use crate::pg::mcxt::host_mcxt_delete;
use crate::root::am::sift_col_format_minor;
use crate::root::rowfile::{PackedRowFile, Sink};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg_write::begin::SegWriter;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{sift_colw_full, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_set_arrival, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_VARLENA};
use sift_codec::f8_key;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::externs::MemoryContextMemAllocated;
use sift_pg_core::sys::root::extent::SiftExtent;
const SIFT_BLKSZ: u64 = 8192;
#[cfg(feature = "testing")]
fn open_mut(which: c_int) -> bool {
    crate::build::SIFT_TEST_COL_OPEN_MUTANT.load(Ordering::Relaxed) == which
}
#[cfg(not(feature = "testing"))]
fn open_mut(_which: c_int) -> bool {
    false
}
fn col_def_value_lanes(def: &SiftColDef) -> c_int {
    let shape = (def.flags & SIFT_COLD_SHAPE) != 0;
    let arrlen_head = def.col_type == SIFT_COLT_VARLENA && def.lanes == 3 && !shape;
    if arrlen_head || shape || def.lanes < 2 { 1 } else { c_int::from(def.lanes) }
}
use crate::order::crun_key;
pub fn sift_rs_colb_key_of(def: &SiftColDef, v: &SiftColValueC) -> i64 {
    let (d, vr) = (def, v);
    if d.store == SIFT_COLS_INT { vr.v as i64 } else { crun_key(d, f8_key(f64::from_bits(vr.v as u64))) }
}
pub(crate) fn sift_rs_colb_range_of_val(g: &ColRangesC, v: &SiftColValueC) -> c_int {
    if v.isnull || v.overflow {
        return g.bounds.len() as i32;
    }
    sift_rs_colb_range_of_key(g, sift_rs_colb_key_of(&g.def, v))
}
pub(crate) fn sift_rs_colb_range_of_row(gr: &ColRangesC, batch: &SiftColBatchC, r: u32) -> c_int {
    unsafe {
        let leaf = gr.leaf as usize;
        let kv = &crate::guard::opt_slice(batch.col, leaf + 1)[leaf];
        if kv.nulls.get(r) || kv.ovf.get(r) {
            gr.bounds.len() as i32
        } else {
            let k = crate::guard::opt_slice(kv.key, r as usize + 1)[r as usize];
            sift_rs_colb_range_of_key(gr, crun_key(&gr.def, k))
        }
    }
}
pub fn sift_rs_colb_key_leaf(sc: &SiftColSchema, cut: &[c_int]) -> c_int {
    let Some(&l) = cut.first() else { return -1 };
    let def = &sc.cols()[l as usize];
    if def.parent >= 0
        || (def.store != SIFT_COLS_INT && def.store != SIFT_COLS_F4 && def.store != SIFT_COLS_F8)
        || col_def_value_lanes(def) > 1
    {
        return -1;
    }
    l
}
pub fn sift_rs_colb_spill_leaf_of(
    sc: &SiftColSchema,
    cut: &[c_int],
    nblocks: u64,
    total_rows: u64,
    budget: usize,
) -> c_int {
    #[cfg(feature = "testing")]
    if crate::build::SIFT_TEST_COL_BUILD_RUNS_OVERLAP.load(Ordering::Relaxed) {
        return -1;
    }
    if total_rows == 0 || nblocks.saturating_mul(SIFT_BLKSZ) < (budget as u64) / 2 {
        return -1;
    }
    sift_rs_colb_key_leaf(sc, cut)
}
pub fn sift_rs_colb_open_allowed(shared: bool, scope_leaf: c_int, has_btree: bool) -> bool {
    if shared || scope_leaf >= 0 || has_btree || sift_col_build_source.load(Ordering::Relaxed) == SIFT_BUILD_SOURCE_HEAP
    {
        return false;
    }
    #[cfg(feature = "testing")]
    {
        crate::build::SIFT_TEST_COL_OPEN.load(Ordering::Relaxed) >= 0
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}
pub fn sift_rs_colb_open_forced() -> bool {
    #[cfg(feature = "testing")]
    {
        crate::build::SIFT_TEST_COL_OPEN.load(Ordering::Relaxed) == 1
    }
    #[cfg(not(feature = "testing"))]
    {
        false
    }
}
use crate::build::pg::spill::{colb_writer_begin, finish_writer, next_gen};
pub(crate) fn sift_rs_colb_make_room(env: &mut ColBuild<'_>) -> Result<(), SiftError> {
    unsafe {
        while env.segs.len() + 1 >= env.maxruns as usize {
            let mut pick = [0i32; 32];
            let mut level: c_int = 0;
            let cur_nsegs = env.segs.len();
            let n = sift_rs_colb_compact_pick(
                &env.segs,
                &env.lvl[..cur_nsegs],
                env.maxruns,
                env.budget,
                &mut pick,
                &mut level,
            ) as usize;
            let cx =
                crate::common::allocset_create(env.cxt.mcxt().as_ptr().as_ref(), c"sift_col build merge")?.into_raw();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut segs = Vec::with_capacity(n);
            let mut stream = [false; 32];
            let mut rel_ext: Vec<SiftExtent> = Vec::new();
            let mut neu = SiftSegEntry::default();
            let step = (|| -> Result<(), SiftError> {
                for i in 0..n {
                    let ent = env.segs[pick[i] as usize];
                    let sp = cseg_open_impl(env.index, &ent, sift_pg_base::pg::context(cx))?;
                    segs.push(sp);
                    let mut next: c_int = 0;
                    let exts = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_store_imm_extents(env.index, &ent, &mut next, output, err)
                    })?;
                    if next > 0 {
                        rel_ext.extend_from_slice(crate::guard::opt_slice(exts, next.max(0) as usize));
                    }
                }
                let fmt = sift_col_format_minor.load(Ordering::Relaxed);
                let seg_gen = next_gen(env)?;
                let w = begin_colw_gen(
                    sift_pg_base::pg::borrow::PgRef::from_raw(env.wt.as_ptr().cast()),
                    seg_gen,
                    env.r.schema(),
                    env.r.policy.and_then(|p| sift_pg_base::pg::borrow::PgRef::from_raw(p.as_ptr().cast())),
                    fmt,
                    sift_pg_base::pg::context(cx),
                    env.budget,
                    env.fill.and_then(|f| sift_pg_base::pg::borrow::PgRef::from_raw(f.as_ptr().cast())),
                )?;
                sift_rs_colw_set_preagg(w, env.r.preagg())?;
                sift_colw_set_index_rows(w, env.total_rows);
                sift_rs_colw_set_keyed(w, env.aim, env.r.cut())?;
                sift_rs_colk_streams(&mut stream[..n], &segs, env.r.cut(), sift_pg_base::pg::context(cx))?;
                colk_merge_rs(
                    crate::order::UnitSink::One(&mut *w),
                    &segs,
                    None,
                    env.r.schema(),
                    env.r.cut(),
                    sift_colk_unit_rows(env.aim),
                    (env.budget / 1024) as u64,
                    sift_pg_base::pg::context(cx),
                    0,
                    1,
                    0,
                    &stream[..n],
                    None,
                    None,
                    None,
                )?;
                sift_rs_colw_finish(w, &mut neu)?;
                Ok(())
            })();
            drop(_old_mcxt);
            let mut close_err = Ok(());
            for s in segs {
                let r = cseg_close_impl(s);
                if close_err.is_ok() {
                    close_err = r;
                }
            }
            if step.is_ok() && close_err.is_ok() {
                sift_pg_base::host_result!(sift_cpg_wt_release(
                    env.wt.as_ptr().cast(),
                    rel_ext.as_ptr(),
                    rel_ext.len() as i32
                ))?;
                let (mut keep, mut j) = (0usize, 0usize);
                for i in 0..(cur_nsegs as usize) {
                    if j < n && pick[j] as usize == i {
                        j += 1;
                    } else {
                        env.segs[keep] = env.segs[i];
                        env.lvl[keep] = env.lvl[i];
                        keep += 1;
                    }
                }
                env.segs[keep] = neu;
                env.lvl[keep] = (level + 1) as u8;
                env.segs.truncate(keep + 1);
            }
            let del = host_mcxt_delete(cx);
            step?;
            close_err?;
            del?;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct ColOpenRs {
    g: ColRangesC,
    unit_rows: u32,
    #[cfg(feature = "testing")]
    raw_unit: usize,
    #[cfg(feature = "testing")]
    packed_unit: usize,
    #[cfg(feature = "testing")]
    mem: usize,
    cap: usize,
    wbudget: usize,
    total: usize,
    peak: usize,
    wpeak: usize,
    upeak: usize,
    xpeak: usize,
    block: usize,
    scratch: Vec<u8>,
    pk: Vec<Option<ptr::NonNull<PackedRowFile<'static>>>>,
    nrows: Vec<u32>,
    cx: Vec<Option<PgMemCtx<'static>>>,
    bytes: Vec<usize>,
    pcx: PgMemCtx<'static>,
    ucx: PgMemCtx<'static>,
    xcx: PgMemCtx<'static>,
    w: Option<SegWriter<'static>>,
    #[cfg(feature = "testing")]
    nsingle: c_int,
    rows: u64,
    units: u64,
    evictions: u64,
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_colb_open_plan(
    cxt: &HostMemCtx,
    sc: &SiftColSchema,
    budget: usize,
    entries: u64,
    ksample: &[i64],
    leaf: c_int,
    unit_rows: u32,
    raw_unit: f64,
    packed_unit: f64,
    nranges: c_int,
) -> Result<Option<Box<ColOpenRs>>, SiftError> {
    unsafe {
        if ksample.is_empty() || entries == 0 {
            return Ok(None);
        }
        let (mem, raw_u, pk_u) = (budget, raw_unit as usize, packed_unit as usize);
        let cap = mem / 4;
        #[cfg(feature = "testing")]
        let cap = {
            let okb = crate::build::SIFT_TEST_COL_OPEN_KB.load(Ordering::Relaxed);
            if okb > 0 { (okb as usize) * 1024 } else { cap }
        };
        let max_single = ((cap as f64) / (1.75 * (pk_u as f64))).max(1.0) as i32;
        #[cfg(feature = "testing")]
        let max_single = {
            let os = crate::build::SIFT_TEST_COL_OPEN_SINGLE.load(Ordering::Relaxed);
            if os >= 0 { os } else { max_single }
        };
        let iso = sift_f1_col::key_ranges::isolate_ranges(
            nranges,
            entries,
            ksample,
            ksample.len() as u32,
            u64::from(unit_rows) * 8,
            max_single / 2,
        );
        #[cfg(feature = "testing")]
        let nsingle = iso.nsingle as i32;
        let g = ColRangesC { leaf, def: sc.cols()[leaf as usize], bounds: iso.bounds, single: iso.single };
        if (mem / 4) < 4 * raw_u {
            return Ok(None);
        }
        let gn = g.len();
        let parent = sift_pg_base::pg::context(cxt.as_ptr());
        let pcx = PgMemCtx::small(parent, c"sift_col build open units")?;
        let ucx = PgMemCtx::growing(parent, c"sift_col build unit cut")?;
        let xcx = PgMemCtx::small(parent, c"sift_col build open unit decoded")?;
        let block = (cap / (gn.max(1) * 2)).clamp(SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWFILE_BLOCK_MAX);
        let o = Box::new(ColOpenRs {
            g,
            unit_rows,
            #[cfg(feature = "testing")]
            raw_unit: raw_u,
            #[cfg(feature = "testing")]
            packed_unit: pk_u,
            #[cfg(feature = "testing")]
            mem,
            cap,
            wbudget: mem / 2,
            total: 0,
            peak: 0,
            wpeak: 0,
            upeak: 0,
            xpeak: 0,
            block,
            scratch: Vec::new(),
            pk: vec![None; gn],
            nrows: vec![0; gn],
            cx: (0..gn).map(|_| None).collect(),
            bytes: vec![0; gn],
            pcx,
            ucx,
            xcx,
            w: None,
            #[cfg(feature = "testing")]
            nsingle,
            rows: 0,
            units: 0,
            evictions: 0,
        });
        Ok(Some(o))
    }
}
fn open_append(env: &mut ColBuild<'_>, o: &mut ColOpenRs, i: usize) -> Result<(), SiftError> {
    unsafe {
        let file = o.pk[i].as_mut().ok_or_else(|| SiftError::invariant("missing packed range"))?.as_mut();
        file.seal()?;
        let cur = MemoryContextMemAllocated(
            o.cx[i].as_ref().ok_or_else(|| SiftError::invariant("missing range context"))?.mcxt().as_ptr(),
            false,
        );
        o.total = o.total.wrapping_add(cur).wrapping_sub(o.bytes[i]);
        o.bytes[i] = cur;
        let mut w = match o.w.take() {
            Some(w) => w,
            None => {
                let mut w = colb_writer_begin(env, o.wbudget)?;
                sift_rs_colw_set_arrival(&mut w)?;
                w
            }
        };
        let wcxt = w.context().as_ptr();
        let x = sift_cbatch_create(o.xcx.mcxt().as_ptr(), env.r.schema.as_ptr());
        (*x).keyed = true;
        (*x).unsorted = true;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(o.xcx.mcxt().as_ptr());
        let mut buf = RowBuf::default();
        while let Some((row, version)) = file.next(&mut buf)? {
            crate::core::batch_copy::batch_add_row(&mut *x, row.raw(), version)?;
        }
        drop(_old_mcxt);
        o.units += 1;
        let _old2_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(wcxt);
        let urows = o.unit_rows.max(o.nrows[i]);
        let write_res = (|| -> Result<(), SiftError> {
            let passes = 1 + usize::from(open_mut(3));
            for _ in 0..passes {
                let written = sift_rs_colk_write(
                    &mut w,
                    std::iter::once(&*x),
                    env.r.schema(),
                    env.r.cut(),
                    urows,
                    o.ucx.mcxt(),
                    env.unit_base,
                )?;
                env.unit_base = env.unit_base.wrapping_add(written as u32);
            }
            Ok(())
        })();
        drop(_old2_mcxt);
        write_res?;
        o.wpeak = o.wpeak.max(MemoryContextMemAllocated(wcxt, true));
        o.upeak = o.upeak.max(MemoryContextMemAllocated(o.ucx.mcxt().as_ptr(), true));
        o.xpeak = o.xpeak.max(MemoryContextMemAllocated(o.xcx.mcxt().as_ptr(), true));
        o.ucx.reset()?;
        o.xcx.reset()?;
        sift_colb_peak_note();
        o.total = o.total.wrapping_sub(o.bytes[i]);
        o.bytes[i] = 0;
        o.pk[i] = None;
        o.cx[i] = None;
        o.nrows[i] = 0;
        if sift_colw_full(&mut w) {
            finish_writer(env, w)?;
            env.lvl[env.segs.len() - 1] = 0;
            sift_rs_colb_make_room(env)?;
        } else {
            o.w = Some(w);
        }
        Ok(())
    }
}
pub(crate) fn open_take_inner(env: &mut ColBuild<'_>, o: &mut ColOpenRs, row: &SiftColRowC) -> Result<(), SiftError> {
    unsafe {
        let leaf = o.g.leaf as usize;
        let mut i = sift_rs_colb_range_of_val(&o.g, &crate::guard::opt_slice(row.val, leaf + 1)[leaf]).max(0) as usize;
        if open_mut(1) && (o.rows & 1) != 0 {
            i = 0;
            while !o.g.single[i] {
                i += 1;
            }
        }
        let b1 = sift_rs_colb_budget(1);
        if o.cx[i].is_none() {
            let cx = PgMemCtx::small(sift_pg_base::pg::context(o.pcx.mcxt().as_ptr()), c"sift_col build open unit")?;
            o.nrows[i] = 0;
            o.pk[i] = Some(ptr::NonNull::from(PackedRowFile::in_context(
                &*cx.mcxt().as_ptr(),
                env.r.schema.as_ref(),
                Sink::Memory,
                o.block,
            )?));
            o.cx[i] = Some(cx);
        }
        let file = o.pk[i].as_mut().ok_or_else(|| SiftError::invariant("missing packed range"))?.as_mut();
        let row = LeafRow::of(*row, Columns::of(env.r.schema()));
        file.put(&row, [0, 0], &mut o.scratch)?;
        o.nrows[i] += 1;
        let now = MemoryContextMemAllocated(
            o.cx[i].as_ref().ok_or_else(|| SiftError::invariant("missing range context"))?.mcxt().as_ptr(),
            false,
        );
        o.total = o.total.wrapping_add(now).wrapping_sub(o.bytes[i]);
        o.bytes[i] = now;
        o.peak = o.peak.max(o.total);
        o.rows += 1;
        if o.nrows[i] >= o.unit_rows {
            open_append(env, o, i)?;
        }
        let lim = if open_mut(4) { 8 * o.cap } else { o.cap };
        while o.total > lim {
            o.evictions += 1;
            let open = (0..o.g.len()).rev().filter(|&k| o.cx[k].is_some());
            let vic = open.max_by_key(|&k| o.bytes[k]).ok_or_else(|| SiftError::invariant("no open unit"))?;
            open_append(env, o, vic)?;
        }
        (host_result!(sift_cpg_mem_assert(c"col_build_open".as_ptr(), &*o.pcx.mcxt().as_ptr(), b1)))?;
        Ok(())
    }
}
pub(crate) fn sift_rs_colb_open_take_held(env: &mut ColBuild<'_>, or: &mut ColOpenRs) -> Result<(), SiftError> {
    unsafe {
        let batches = core::mem::take(&mut env.held);
        let mut values = RowBuf::default();
        let step = (|| -> Result<(), SiftError> {
            for mut ba in batches {
                let nr = (*ba.as_ptr()).nrows;
                for r in 0..nr {
                    let row = RowBatch::of(&*ba.as_ptr()).read(r, &mut values);
                    open_take_inner(env, or, row.raw())?;
                }
                sift_cbatch_release(Some(ba.as_mut()))?;
            }
            Ok(())
        })();
        step?;
        env.held_rows = 0;
        env.heldcxt.as_mut().ok_or_else(|| SiftError::invariant("missing held context"))?.reset()
    }
}
pub(crate) fn sift_rs_colb_open_finish(e: &mut ColBuild<'_>, mut ob: Box<ColOpenRs>) -> Result<(), SiftError> {
    for i in 0..ob.g.len() {
        if ob.cx[i].is_some() {
            if ob.nrows[i] == 0 || open_mut(2) {
                ob.pk[i] = None;
                ob.cx[i] = None;
            } else {
                open_append(e, &mut ob, i)?;
            }
        }
    }
    if let Some(w) = ob.w.take() {
        finish_writer(e, w)?;
        e.lvl[e.segs.len() - 1] = 0;
    }
    #[cfg(feature = "testing")]
    {
        let s = format!(
            "ranges={} single={} rows={} units={} evictions={} raw_kb={} pk_kb={} mem_kb={} peak_kb={} w_kb={} u_kb={} x_kb={}",
            ob.g.len(),
            ob.nsingle,
            ob.rows,
            ob.units,
            ob.evictions,
            ob.raw_unit / 1024,
            ob.packed_unit / 1024,
            ob.mem / 1024,
            ob.peak / 1024,
            ob.wpeak / 1024,
            ob.upeak / 1024,
            ob.xpeak / 1024,
        );
        let dst = &crate::build::sift_test_col_open_stats;
        let bytes = s.as_bytes();
        let n = bytes.len().min(dst.len() - 1);
        for (k, &b) in bytes[..n].iter().enumerate() {
            dst[k].store(b, Ordering::Relaxed);
        }
        dst[n].store(0, Ordering::Relaxed);
    }
    Ok(())
}
