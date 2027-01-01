use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use crate::build::ColRangesC;
use crate::build::ranges::sift_rs_colb_range_of_key;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, SiftColRowRefC};
use crate::core::rows::Columns;
use crate::core::rows::{RowBatch, RowBuf};
use crate::order::crun_key;
use crate::order::streams::sift_rs_colk_streams;
use crate::pg::mcxt::host_mcxt_reset;
#[cfg(feature = "testing")]
use crate::root::chunk_spool::sift_rs_chunkspool_bytes;
use crate::root::chunk_spool::{
    sift_rs_chunkspool_add_rows, sift_rs_chunkspool_create, sift_rs_chunkspool_read_into, sift_rs_chunkspool_seal,
};
use crate::root::rowfile::{PackedRowFile, Sink};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::pagg::rollup_bytes;
use crate::seg::zone_prune::kinds_exact;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::table::host_helpers::host_alloc;
use crate::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
#[inline]
fn key_of_val(def: &SiftColDef, v: &SiftColValueC) -> i64 {
    if def.store == SIFT_COLS_INT {
        v.v as i64
    } else {
        let f = f64::from_bits(v.v as u64);
        crun_key(def, f8_key(f))
    }
}
#[inline]
fn range_of_val(g: &ColRangesC, v: &SiftColValueC) -> usize {
    unsafe {
        if v.isnull || v.overflow {
            (g.n - 1).max(0) as usize
        } else {
            let def = &*g.def.cast::<SiftColDef>();
            sift_rs_colb_range_of_key(g, key_of_val(def, v)).max(0) as usize
        }
    }
}
#[inline]
fn range_of_row(g: &ColRangesC, b: &SiftColBatchC, r: u32) -> usize {
    unsafe {
        let leaf = g.leaf as usize;
        let kv = &opt_slice(b.col, leaf + 1)[leaf];
        if crate::common::bit_test(kv.nulls, r) || crate::common::bit_test(kv.ovf, r) {
            (g.n - 1).max(0) as usize
        } else {
            let def = &*g.def.cast::<SiftColDef>();
            let k = opt_slice(kv.key, r as usize + 1)[r as usize];
            sift_rs_colb_range_of_key(g, crun_key(def, k)).max(0) as usize
        }
    }
}
pub unsafe fn sift_rs_colb_copy_row(
    sc: *const SiftColSchema,
    sr: &SiftColRowC,
    dst: *mut SiftColRowC,
    mcxt: &HostMemCtx,
) {
    unsafe {
        let dr = &mut *dst;
        let nc = sr.ncols.max(0) as usize;
        dr.tid = sr.tid;
        dr.ncols = sr.ncols;
        dr.val = (host_alloc(mcxt.as_ptr(), nc.max(1) * size_of::<SiftColValueC>(), 8, false)).cast::<SiftColValueC>();
        dr.elem = (host_alloc(mcxt.as_ptr(), nc.max(1) * size_of::<*mut SiftColValueC>(), 8, true))
            .cast::<*mut SiftColValueC>();
        let sr_vals = opt_slice(sr.val, nc);
        let dr_vals = opt_slice_mut(dr.val, nc);
        let sr_elems = opt_slice(sr.elem, nc);
        let dr_elems = opt_slice_mut(dr.elem, nc);
        dr_vals.copy_from_slice(sr_vals);
        for (c, def) in opt_slice((*sc).cols_ptr(), nc).iter().enumerate() {
            if def.parent < 0 {
                let sv = &sr_vals[c];
                if def.store == SIFT_COLS_STR && !sv.isnull {
                    let len = sv.len as usize;
                    let s = host_alloc(mcxt.as_ptr(), len.max(1), 1, false).cast::<u8>();
                    if len > 0 {
                        sift_pg_base::guard::copy_opt(sv.str_bytes().as_ptr(), s, len);
                    }
                    dr_vals[c].v = s as usize;
                }
            } else {
                let se = sr_elems[c];
                if !se.is_null() {
                    let pv = &sr_vals[def.parent as usize];
                    let n = if pv.isnull { 0usize } else { (pv.v as i64).max(0) as usize };
                    let de = host_alloc(mcxt.as_ptr(), n.max(1) * size_of::<SiftColValueC>(), 8, false)
                        .cast::<SiftColValueC>();
                    let de_sl = opt_slice_mut(de, n);
                    de_sl.copy_from_slice(opt_slice(se, n));
                    dr_elems[c] = de;
                    if def.store == SIFT_COLS_STR {
                        for ev in de_sl {
                            if !ev.isnull {
                                let len = ev.len as usize;
                                let s = host_alloc(mcxt.as_ptr(), len.max(1), 1, false).cast::<u8>();
                                if len > 0 {
                                    sift_pg_base::guard::copy_opt(ev.str_bytes().as_ptr(), s, len);
                                }
                                ev.v = s as usize;
                            }
                        }
                    }
                }
            }
        }
    }
}
pub unsafe fn sift_rs_colb_spill_row_bytes(
    sc: *const SiftColSchema,
    batches: *const *const SiftColBatchC,
    nbatches: c_int,
    held_rows: u64,
    block: usize,
    out_pr: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        let stride = (held_rows / 4096).max(1);
        let (mut seen, mut taken) = (0u64, 0u64);
        let mut f = PackedRowFile::new(
            &*crate::col::pg_prim::sift_cpg_mcxt_current(),
            Columns::of(&*sc),
            Sink::Count,
            block,
            false,
        )?;
        let mut packed = Vec::new();
        let mut values = RowBuf::default();
        for &ba in opt_slice(batches, nbatches.max(0) as usize) {
            let nrows = (*ba).nrows;
            for r in 0..nrows {
                let cur = seen;
                seen += 1;
                if cur % stride == 0 {
                    let row = RowBatch::of(&*ba).read(r, &mut values);
                    f.put(&row, [0, 0], &mut packed)?;
                    taken += 1;
                }
            }
        }
        f.seal()?;
        let bytes = f.bytes();
        *out_pr = (bytes as f64) / (taken.max(1) as f64);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_colb_spill_batch(
    g: *const ColRangesC,
    scx: &HostMemCtx,
    plan: Option<PgRef<'_, sift_pg_base::sys::pg::Plan>>,
    chunks: *mut *mut c_void,
    files: *mut *mut c_void,
    rows_cnt: &mut [u64],
    batch: *const SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let gr = &*g;
        let ng = gr.n.max(0) as usize;
        let nr = (*batch).nrows;
        let rows_sl = &mut *rows_cnt;
        if !plan.is_none() {
            let chunks_sl = opt_slice_mut(chunks, ng);
            let mut rng = vec![0u16; nr as usize];
            let mut start = vec![0u32; ng + 1];
            for r in 0..nr {
                let i = range_of_row(gr, &*batch, r);
                rng[r as usize] = i as u16;
                start[i + 1] += 1;
            }
            for i in 0..ng {
                start[i + 1] += start[i];
            }
            let mut fill = start[..ng].to_vec();
            let mut refs = vec![SiftColRowRefC { b: batch, row: 0 }; nr as usize];
            for r in 0..nr {
                let bkt = rng[r as usize] as usize;
                refs[fill[bkt] as usize] = SiftColRowRefC { b: batch, row: r };
                fill[bkt] += 1;
            }
            for i in 0..ng {
                let cnt = start[i + 1] - start[i];
                if cnt == 0 {
                    continue;
                }
                if chunks_sl[i].is_null() {
                    chunks_sl[i] = sift_rs_chunkspool_create(
                        &*scx.as_ptr(),
                        &mut *plan.map_or(core::ptr::null_mut(), PgRef::as_ptr).cast(),
                    )?;
                }
                let s0 = start[i] as usize;
                sift_rs_chunkspool_add_rows(&mut *chunks_sl[i].cast(), &refs[s0..s0 + (cnt as usize)])?;
                rows_sl[i] += u64::from(cnt);
            }
            return Ok(());
        }
        let files_sl = opt_slice(files, ng);
        let mut values = RowBuf::default();
        let mut packed = Vec::new();
        let leaf = gr.leaf as usize;
        for r in 0..nr {
            let row = RowBatch::of(&*batch).read(r, &mut values);
            let i = range_of_val(gr, &opt_slice(row.raw().val, leaf + 1)[leaf]);
            (&mut *files_sl[i].cast::<PackedRowFile<'_>>()).put(&row, [0, 0], &mut packed)?;
            rows_sl[i] += 1;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_colb_spill_finish_drain(
    ng: c_int,
    has_plan: bool,
    chunks: *mut *mut c_void,
    files: *mut *mut c_void,
    rows_cnt: &[u64],
    target: u64,
    batch_io: *mut *mut SiftColBatchC,
    flush_run_cb: unsafe fn(ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = ng.max(0) as usize;
        let chunks_sl = opt_slice(chunks, n);
        let files_sl = opt_slice(files, n);
        let rows_sl = rows_cnt;
        if has_plan {
            for &c in chunks_sl {
                if !c.is_null() {
                    sift_rs_chunkspool_seal(&mut *c.cast())?;
                }
            }
        } else {
            for &f in files_sl {
                (&mut *f.cast::<PackedRowFile<'_>>()).seal()?;
            }
        }
        #[cfg(feature = "testing")]
        {
            for k in 0..n {
                let b = if !has_plan {
                    (&*files_sl[k].cast::<PackedRowFile<'_>>()).bytes()
                } else {
                    let c = chunks_sl[k];
                    if c.is_null() { 0 } else { sift_rs_chunkspool_bytes(&*c.cast()) }
                };
                crate::build::SIFT_TEST_COL_SPILL_BYTES.fetch_add(b as i32, Ordering::Relaxed);
                crate::build::SIFT_TEST_COL_SPILL_ROWS.fetch_add(rows_sl[k] as i32, Ordering::Relaxed);
            }
        }
        let mut i = 0usize;
        loop {
            if i >= n {
                break;
            }
            let (mut rows, mut j) = (0u64, i);
            for (k, &rk) in rows_sl.iter().enumerate().skip(i) {
                if k > i && rows + rk > target {
                    break;
                }
                rows += rk;
                j = k + 1;
            }
            for k in i..j {
                if has_plan {
                    let c = chunks_sl[k];
                    if !c.is_null() {
                        loop {
                            let b = *batch_io;
                            if !sift_rs_chunkspool_read_into(&mut *c.cast(), &mut *b)? {
                                break;
                            }
                            if u64::from((**batch_io).nrows) >= target {
                                host_result!(flush_run_cb(ctx))?;
                            }
                        }
                        crate::root::chunk_spool::close_spool_inner(sift_pg_base::pg::borrow::PgRef::from_raw(
                            c.cast(),
                        ))?;
                    }
                } else {
                    let file = &mut *files_sl[k].cast::<PackedRowFile<'_>>();
                    let mut buf = RowBuf::default();
                    for _ in 0..rows_sl[k] {
                        let Some((row, version)) = file.next(&mut buf)? else {
                            return Err(SiftError::invariant(
                                "sift_col build: the file of a key range ends before its rows",
                            ));
                        };
                        crate::core::batch_copy::batch_add_row(&mut **batch_io, row.raw(), version)?;
                        if u64::from((**batch_io).nrows) >= target {
                            host_result!(flush_run_cb(ctx))?;
                        }
                    }
                    file.close();
                }
            }
            host_result!(flush_run_cb(ctx))?;
            i = j;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_colb_scope_rollup_bytes(
    index: &HostRel,
    mcxt: &HostMemCtx,
    segs: &[SiftSegEntry],
) -> Result<f64, SiftError> {
    unsafe {
        let mut bytes = 0.0f64;
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let seg = cseg_open_impl(index, e, mcxt)?;
            let r = rollup_bytes(seg, 64);
            let cl = cseg_close_impl(seg);
            let scope_bytes = r?;
            cl?;
            bytes += scope_bytes;
        }
        Ok(bytes)
    }
}
pub(super) struct OldSegments {
    pub inputs: Vec<SiftSegEntry>,
    pub buffers: Vec<SiftSegEntry>,
    pub rows: u64,
    pub refusal: Option<&'static str>,
}
pub(super) unsafe fn check_old_segments(
    view: &HostRel,
    cr: &super::pg::ops::ColRelInfo,
    context: sift_pg_base::pg::McxtRef<'_>,
    segs: &[SiftSegEntry],
    next_xid: u32,
) -> Result<OldSegments, SiftError> {
    unsafe {
        let view = view.as_ptr();
        let sc = cr.schema;
        let seg_cx = context.as_ptr();
        let (mut inputs, mut buffers, mut rows) = (Vec::new(), Vec::new(), 0u64);
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                inputs.push(*e);
                rows += e.ndocs;
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (r, _) = sift_rs_cwbuf_summary(&*view.cast(), &*ptr::from_ref(e).cast())?;
                if r > 0 {
                    buffers.push(*e);
                    rows += r;
                }
            }
        }
        let mut why = (inputs.is_empty() && buffers.is_empty()).then_some("the index holds no rows");
        for e in &inputs {
            if why.is_some() {
                break;
            }
            if (e.flags & SIFT_SEG_SCOPE) != 0 {
                why = Some("the index has scope segments");
                break;
            }
            let seg = cseg_open_impl(&*view.cast(), e, sift_pg_base::pg::context(seg_cx))?;
            let r = (|| -> Result<(), SiftError> {
                if !crate::pg::pg_try_call(|| {
                    let desc = sift_pg_base::sys::pg_relation_desc(view.cast());
                    sift_pg_table::col_am::rel::sift_cschema_same_leaves((*seg).schema.cast(), sc.cast(), desc.cast())
                })
                .unwrap_or(false)
                {
                    why = Some("the index has other column leaves");
                } else if !kinds_exact(seg)? {
                    why = Some("a segment does not keep the kinds of its values");
                }
                Ok(())
            })();
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            host_mcxt_reset(seg_cx)?;
        }
        if why.is_none() && cr.track {
            for e in &buffers {
                let ins = sift_rs_cwbuf_inserted_since(&*view.cast(), &*ptr::from_ref(e).cast(), &*sc, next_xid)?;
                if ins > 0 {
                    why = Some("a write buffer record does not say who inserted it");
                    break;
                }
            }
        }
        if why.is_none()
            && cr.track
            && !inputs.is_empty()
            && crate::store::eng::sift_xstamp_inputs(opt_slice(inputs.as_ptr().cast(), inputs.len())).next < 3
        {
            why = Some("a segment does not say who inserted its rows");
        }
        for e in &inputs {
            if why.is_some() {
                break;
            }
            let seg = cseg_open_impl(&*view.cast(), e, sift_pg_base::pg::context(seg_cx))?;
            let (mut st, mut loose) = (false, false);
            let r = sift_rs_colk_streams(
                &mut st,
                &core::ptr::from_ref(seg.record()).cast_mut(),
                1,
                cr.cut,
                cr.ncut,
                &*seg_cx,
                &mut loose,
            );
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            host_mcxt_reset(seg_cx)?;
            if loose || (cr.key_cut && !st) {
                why = Some("the segments are cut by another key");
            }
        }
        Ok(OldSegments { inputs, buffers, rows, refusal: why })
    }
}
pub(super) fn format_choose_detail(
    init: &super::btree_reuse::RebuildInit,
    old: Option<&super::btree_reuse::ColOld>,
    old_us: f64,
    price: &super::btree_reuse::ReusePlanResult,
    participants: c_int,
) -> String {
    use core::fmt::Write;
    let (hblks, sp_leaves) = (init.hblks, init.sp_leaves);
    let ranges = init.key_cut;
    let heap_priced = price.files_priced;
    let (heap_mb, heap_us) = price.btree.as_ref().map_or((0.0, 0.0), |bt| (bt.spool_mb, bt.spool_us));
    let mut s = String::with_capacity(512);
    if let Some(o) = old.filter(|o| o.why.is_none()) {
        let (old_rows, old_blocks) = (o.rows, o.blocks);
        let _ = write!(
            s,
            "index it replaces: {old_rows} entries in {old_blocks} blocks, no heap block, no temporary files for the rows, {:.2} s. ",
            old_us / 1e6
        );
    } else if let Some(reason) = old.and_then(|o| o.why) {
        let _ = write!(s, "the index it replaces cannot give the rows: {}. ", reason);
    }
    if let Some(bt) = &price.btree {
        let m = if bt.cost.measured { "measured" } else { "set" };
        let es = if participants == 1 { "" } else { "es" };
        let _ = write!(
            s,
            "btree \"{}\": {:.0} heap blocks, {:.0} at random, at {:.1} us ({m}), no temporary files for the rows, {:.2} s with {participants} process{es}",
            bt.name,
            bt.reads,
            bt.random_reads,
            bt.cost.random_us,
            bt.btree_us / 1e6
        );
        if heap_priced && bt.break_even_us < 1e6 {
            let _ = write!(s, ", as long as the key ranges at {:.1} us", bt.break_even_us);
        }
        s.push_str(". ");
    }
    let kind = if ranges { "key ranges" } else { "heap scan" };
    let _ = write!(s, "{kind}: {hblks} heap blocks");
    if ranges && heap_priced {
        let _ = write!(s, ", {:.0} MB of temporary files", heap_mb);
    } else if ranges {
        s.push_str(", temporary files not priced");
    } else {
        s.push_str(", no temporary files for the rows");
    }
    if heap_priced {
        let _ = write!(s, ", {:.2} s", heap_us / 1e6);
    }
    s.push_str(". ");
    let bts = &price.btrees;
    if !bts.is_empty() {
        let _ = write!(s, "Btrees: {bts}. ");
    }
    if sp_leaves > 0 {
        let pl = if sp_leaves == 1 { "" } else { "s" };
        let _ = write!(
            s,
            "The segment writer sorts the entries of {sp_leaves} leaf{pl} (order arrays and point directories) on temporary files, from whichever path the rows come."
        );
    }
    s
}
