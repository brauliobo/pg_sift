use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use crate::build::open_orch::{sift_rs_colb_range_of_row, sift_rs_colb_range_of_val};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, SiftColRowRefC};
use crate::core::rows::Columns;
use crate::core::rows::{RowBatch, RowBuf};
use crate::order::streams::sift_rs_colk_streams;
#[cfg(feature = "testing")]
use crate::root::chunk_spool::sift_rs_chunkspool_bytes;
use crate::root::chunk_spool::{
    sift_rs_chunkspool_add_rows, sift_rs_chunkspool_create, sift_rs_chunkspool_read_into, sift_rs_chunkspool_seal,
};
use crate::root::rowfile::{PackedRowFile, Sink};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::pagg::rollup_bytes;
use crate::seg::zone_prune::kinds_exact;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;
use crate::table::host_helpers::host_alloc;
use crate::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
pub unsafe fn sift_rs_colb_copy_row(sc: &SiftColSchema, sr: &SiftColRowC, dr: &mut SiftColRowC, mcxt: &HostMemCtx) {
    unsafe {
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
        for (c, def) in opt_slice(sc.cols_ptr(), nc).iter().enumerate() {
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
pub unsafe fn sift_rs_colb_spill_row_bytes<'a>(
    sc: &SiftColSchema,
    batches: impl Iterator<Item = &'a SiftColBatchC>,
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
        for ba in batches {
            let nrows = ba.nrows;
            for r in 0..nrows {
                let cur = seen;
                seen += 1;
                if cur % stride == 0 {
                    let row = RowBatch::of(ba).read(r, &mut values);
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
use crate::build::pg::ops::{ColBuild, ColSpill, SpillStorage};
use crate::build::pg::spill::spill_run;
pub(crate) unsafe fn sift_rs_colb_spill_batch(spill: &mut ColSpill, batch: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        let gr = &spill.g;
        let ng = gr.len();
        let nr = batch.nrows;
        let rows_sl = &mut spill.rows;
        match &mut spill.storage {
            SpillStorage::Chunks { plan, chunks } => {
                let mut rng = vec![0u16; nr as usize];
                let mut start = vec![0u32; ng + 1];
                for r in 0..nr {
                    let i = sift_rs_colb_range_of_row(gr, &*batch, r) as usize;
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
                    let chunk = match &mut chunks[i] {
                        Some(c) => c,
                        slot @ None => {
                            slot.insert(ptr::NonNull::from(sift_rs_chunkspool_create(spill.cx.mcxt(), plan)?))
                        }
                    };
                    let s0 = start[i] as usize;
                    sift_rs_chunkspool_add_rows(chunk.as_mut(), plan, &refs[s0..s0 + (cnt as usize)])?;
                    rows_sl[i] += u64::from(cnt);
                }
            }
            SpillStorage::Files(files) => {
                let mut values = RowBuf::default();
                let mut packed = Vec::new();
                let leaf = gr.leaf as usize;
                for r in 0..nr {
                    let row = RowBatch::of(&*batch).read(r, &mut values);
                    let i = sift_rs_colb_range_of_val(gr, &opt_slice(row.raw().val, leaf + 1)[leaf]) as usize;
                    files[i].as_mut().put(&row, [0, 0], &mut packed)?;
                    rows_sl[i] += 1;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_colb_spill_finish_drain(
    mut spill: ColSpill,
    build: &mut ColBuild<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let target = build.spill_run_rows;
        let rows_sl = &spill.rows;
        let n = rows_sl.len();
        match &mut spill.storage {
            SpillStorage::Chunks { chunks, plan } => {
                for c in chunks.iter_mut().flatten() {
                    sift_rs_chunkspool_seal(c.as_mut(), plan)?;
                }
            }
            SpillStorage::Files(files) => {
                for f in files {
                    f.as_mut().seal()?;
                }
            }
        }
        #[cfg(feature = "testing")]
        {
            for k in 0..n {
                let b = match &spill.storage {
                    SpillStorage::Files(files) => files[k].as_ref().bytes(),
                    SpillStorage::Chunks { chunks, .. } => {
                        chunks[k].map_or(0, |c| sift_rs_chunkspool_bytes(c.as_ref()))
                    }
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
                match &mut spill.storage {
                    SpillStorage::Chunks { chunks, plan } => {
                        if let Some(mut c) = chunks[k].take() {
                            while sift_rs_chunkspool_read_into(c.as_mut(), plan, &mut *build.batch.as_ptr())? {
                                if u64::from((*build.batch.as_ptr()).nrows) >= target {
                                    spill_run(build)?;
                                }
                            }
                            crate::root::chunk_spool::close_spool_inner(PgRef::from_raw(c.as_ptr()))?;
                        }
                    }
                    SpillStorage::Files(files) => {
                        let file = files[k].as_mut();
                        let mut buf = RowBuf::default();
                        for _ in 0..rows_sl[k] {
                            let Some((row, version)) = file.next(&mut buf)? else {
                                return Err(SiftError::invariant(
                                    "sift_col build: the file of a key range ends before its rows",
                                ));
                            };
                            crate::core::batch_copy::batch_add_row(&mut *build.batch.as_ptr(), row.raw(), version)?;
                            if u64::from((*build.batch.as_ptr()).nrows) >= target {
                                spill_run(build)?;
                            }
                        }
                        file.close();
                    }
                }
            }
            spill_run(build)?;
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
pub(super) struct OldSegments {
    pub inputs: Vec<SiftSegEntry>,
    pub buffers: Vec<SiftSegEntry>,
    pub rows: u64,
    pub refusal: Option<&'static str>,
}
pub(super) unsafe fn check_old_segments(
    view: &HostRel,
    cr: &super::pg::ops::ColRelInfo,
    context: &mut sift_pg_base::pg::PgMemCtx<'_>,
    segs: &[SiftSegEntry],
    next_xid: u32,
) -> Result<OldSegments, SiftError> {
    unsafe {
        let view = view.as_ptr();
        let sc = cr.schema.as_ptr();
        let seg_cx = context.mcxt().as_ptr();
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
            let seg = cseg_open_impl(&*view.cast(), e, context.mcxt())?;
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
            context.reset()?;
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
            let seg = cseg_open_impl(&*view.cast(), e, context.mcxt())?;
            let mut st = false;
            let r = sift_rs_colk_streams(core::slice::from_mut(&mut st), &[seg], cr.cut(), &*seg_cx);
            let cl = cseg_close_impl(seg);
            let loose = r?;
            cl?;
            context.reset()?;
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
