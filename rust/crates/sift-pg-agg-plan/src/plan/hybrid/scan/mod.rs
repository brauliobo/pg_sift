#[cfg(feature = "host-pg")]
pub mod rows;
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::pg::planner_node;
use crate::plan::common::StoredHandle;
use crate::plan::consts::{SIFT_TIDB_POINT_MAX, TAG_VAR, TEXTARRAYOID, UUID_LEN};
use crate::plan::hybrid::bitmask::{
    CSiftMatchKeys, hybrid_usable_output_core, match_keys_next_impl, match_pages_next_impl, sift_hybrid_key_of_tid,
    sift_hybrid_tid_of_core,
};
use crate::plan::hybrid::exec::check_interrupts;
use crate::plan::hybrid::quals::hybrid_open;
use crate::plan::hybrid::state::{
    CSiftHybridBatch, HC_CTID, HC_SCORE, HC_VAR, HybShell, HybridCol, RustHybState, SIFT_HYB_ADAPTIVE,
    SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_HYB_OR, hyb_explain_bool, hyb_explain_int, hyb_or_taken_max,
    hyb_plan_docs, hyb_plan_recheck_needed, hyb_run_stats, hyb_start_or_tail,
};
use crate::plan::hybrid::store::{
    hybrid_bind, hybrid_bind_candidates, hybrid_close, hybrid_explain_strategy, hybrid_finish, hybrid_heap_check,
    hybrid_next_candidate, hybrid_next_hit, hybrid_open_visibility, hybrid_rest_row, hybrid_runtime_route,
    hybrid_unscored_plan, hybrid_verify_a,
};
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::S1Io;
use crate::plan::s1::hybrid::custom_scan;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::{NUMERICOID, TEXTOID, UUIDOID, VARCHAROID, VARHDRSZ};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_derive::CColView;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_planner::hybrid_scan::SIFT_OFFMASK_WORDS;
const SIFT_COLD_BAD_FLAGS: u32 = (1 << 0) | (1 << 1);
const GSEL_EMPTY: u32 = 0;
const GSEL_SPARSE_SEL: u32 = 2;
use crate::abi::consts::{INT4ARRAYOID, INT8ARRAYOID};
use crate::plan::consts::SELF_ITEM_POINTER_ATTNO_INT as SELF_ITEM_POINTER_ATTNO;
fn setup_columns(sh: HybShell<'_>, st: &mut RustHybState) -> Result<(), SiftError> {
    // SAFETY: `st` fields point to live PG catalog/tlist/schema arrays owned by this scan.
    unsafe {
        let (tlist, is_table, store_index, tsch_att_first, scanrelid) = (
            st.scan_tlist.borrow().as_ptr().cast::<sift_abi::PgNode>().cast::<sift_abi::PgList>(),
            st.is_table,
            crate::pg::node_ptr(st.store_index),
            st.tsch_att_first.borrow().as_ptr().cast::<sift_abi::PgNode>().cast::<c_int>(),
            st.scanrelid,
        );
        let ncols = crate::pg::planner_list(&tlist.cast()).len();
        let mut cols = Vec::with_capacity(ncols);
        let mut leaves = Vec::with_capacity(ncols);
        let (mut covered, mut scored) = (true, false);
        let (indnatts, indkey_p, first_p) = if !is_table {
            (
                crate::plan::s1::hybrid::exec::scan_catalog(PgRef::from_raw(store_index))? as usize,
                crate::plan::s1::hybrid::exec::index_key_columns(PgRef::from_raw(store_index))?.as_ptr().cast::<i16>(),
                crate::plan::s1::hybrid::exec::col_rel(PgRef::from_raw(store_index))?.as_ptr().cast::<c_int>(),
            )
        } else {
            (0, ptr::null_mut(), ptr::null_mut())
        };
        let indkey = opt_slice(indkey_p, indnatts);
        for idx in 0..ncols {
            let te = crate::pg::opt_abi(crate::pg::planner_list(&tlist.cast()).get((idx as i64) as usize))
                .as_ptr()
                .cast::<sift_abi::PgNode>();
            let ex = pg_fields::target_expr(planner_node(&te.cast())).as_ptr();
            if pg_fields::tag(planner_node(&ex.cast())) == TAG_VAR {
                let vp = pg_fields::var_info(planner_node(&ex.cast()));
                let attno = ((vp >> 16) & 0xffff) as i16 as i32;
                let typid = pg_fields::var_type(planner_node(&ex.cast())) as u32;
                if attno == SELF_ITEM_POINTER_ATTNO {
                    cols.push(HybridCol { kind: HC_CTID, attno, typid, scale: 0, leaf: -1 });
                    continue;
                }
                let leaf = if is_table {
                    sift_pg_base::guard::opt_slice(tsch_att_first, attno as usize + 1)[attno as usize]
                } else {
                    let first_s = sift_pg_base::guard::opt_slice(first_p, indkey.len() + 1);
                    indkey
                        .iter()
                        .enumerate()
                        .filter(|&(_, &k)| i32::from(k) == attno)
                        .map(|(i, _)| first_s[i + 1])
                        .last()
                        .unwrap_or(-1)
                };
                let (cflags, num_ok, scale) = if !is_table && leaf >= 0 {
                    let ci = crate::plan::s1::hybrid::exec::column_definition(
                        sh,
                        PgRef::from_raw(store_index),
                        leaf as u32 as u64,
                        u64::from(typid),
                    )?;
                    ((ci.0 & 0xffff) as u32, ((ci.0 >> 17) & 1) != 0, ci.1 as i32)
                } else {
                    (0u32, false, 0i32)
                };
                if num_ok {
                    leaves.push(leaf);
                    cols.push(HybridCol { kind: HC_VAR, attno, typid, scale, leaf });
                } else if leaf >= 0 && hybrid_usable_output_core(is_table, typid, cflags, SIFT_COLD_BAD_FLAGS) {
                    leaves.push(leaf);
                    cols.push(HybridCol { kind: HC_VAR, attno, typid, scale: 0, leaf });
                } else {
                    covered = false;
                    cols.push(HybridCol { kind: HC_VAR, attno, typid, scale: 0, leaf });
                }
            } else {
                let sr = custom_scan::is_score_expr(PgRef::from_raw(ex.cast()), u64::from(scanrelid))?;
                if sr != 1 {
                    return Err(SiftError::invalid("sift: the hybrid scan outputs scores only"));
                }
                scored = true;
                cols.push(HybridCol { kind: HC_SCORE, attno: 0, typid: 0, scale: 0, leaf: -1 });
            }
        }
        st.cols = cols;
        st.leaves = leaves;
        st.covered = covered;
        st.scored = scored;
        Ok(())
    }
}
#[derive(Copy, Clone, Debug)]
struct ColViews<'a> {
    slots: &'a [core::mem::MaybeUninit<CColView>],
    rows: usize,
}
impl ColViews<'_> {
    fn width(st: &RustHybState) -> usize {
        st.leaves.iter().max().map_or(0, |&leaf| leaf as usize + 1)
    }
    #[inline]
    fn view_row_bytes(self, cols: &[HybridCol], r: usize) -> usize {
        // SAFETY: only projected leaves have initialized views. Read just their row arrays, never padding.
        unsafe {
            let mut vbytes = 0usize;
            for col in cols {
                if col.kind != HC_VAR || col.leaf < 0 {
                    continue;
                }
                let cv = self.slots[col.leaf as usize].as_ptr();
                if opt_slice((*cv).isnull, self.rows).get(r).is_some_and(|&null| null != 0) {
                    continue;
                }
                let slen = opt_slice((*cv).slen, self.rows).get(r).copied().unwrap_or_default() as usize;
                match col.typid {
                    TEXTOID | VARCHAROID => vbytes += VARHDRSZ as usize + slen,
                    UUIDOID => vbytes += UUID_LEN,
                    TEXTARRAYOID | INT4ARRAYOID | INT8ARRAYOID => vbytes += slen,
                    NUMERICOID => vbytes += 32,
                    _ => {}
                }
            }
            vbytes
        }
    }
    fn decode_cell(self, sh: HybShell<'_>, col: &HybridCol, r: usize) -> Result<Option<(usize, bool)>, SiftError> {
        let cv = self
            .slots
            .get(col.leaf as usize)
            .filter(|_| r < self.rows)
            .ok_or_else(|| SiftError::invariant("hybrid cell outside its batch"))?;
        let io_out = crate::plan::s1::hybrid::exec::view_value_datum(
            sh,
            crate::plan::hybrid::state::ref_node(cv),
            r as u64,
            u64::from(col.typid),
            i64::from(col.scale),
        )?;
        if io_out.0 == 0 {
            return Ok(None);
        }
        if io_out.1 != 0 {
            return Ok(Some((0, true)));
        }
        Ok(Some((io_out.2 as usize, false)))
    }
}
fn keep_row(
    sh: HybShell<'_>,
    st: &mut RustHybState,
    views: ColViews<'_>,
    tids: &[u64],
    scores: Option<&[f32]>,
    maybe: Option<&[u64]>,
    fetch_heap: bool,
    budget: usize,
    r: usize,
) -> Result<(), SiftError> {
    let key = tids[r];
    let sc = scores.map_or(0.0, |s| s[r]);
    let nh = fetch_heap || maybe.is_some_and(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
    let vbytes = if !nh { views.view_row_bytes(&st.cols, r) } else { 0 };
    let ncols = st.cols.len();
    let Some(va) = st.chunk_buf.push(key, sc, nh, ncols, vbytes, budget) else {
        return Ok(());
    };
    // SAFETY: `st.chunk_cxt` is a live PostgreSQL `MemoryContext`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(st.chunk_cxt.borrow().as_ptr().cast()) };
    let mut all_ok = true;
    for c in 0..ncols {
        let col = st.cols[c];
        if col.kind != HC_VAR {
            continue;
        }
        match views.decode_cell(sh, &col, r)? {
            Some((d, isnull)) => {
                st.chunk_buf.vals[va + c] = d;
                st.chunk_buf.nulls[va + c] = isnull;
            }
            None => {
                all_ok = false;
            }
        }
    }
    drop(_mcxt);
    if !all_ok {
        st.chunk_buf.mark_heap();
    }
    Ok(())
}
fn row_sink(sh: HybShell<'_>, b: &CSiftHybridBatch) -> Result<(), SiftError> {
    // SAFETY: batch callback guarantees `b`'s arrays cover `b.n` rows.
    unsafe {
        let budget = (sh.work_mem_kb()?.max(1) as usize) * 512;
        let sel_kind = if b.sel.is_null() { None } else { Some((*b.sel).kind) };
        if sel_kind == Some(GSEL_EMPTY) {
            return Ok(());
        }
        let n = b.n.max(0) as usize;
        let words = n.div_ceil(64);
        let tids = opt_slice(b.tid, n);
        let scores = (!b.score.is_null()).then(|| opt_slice(b.score, n));
        let maybe = (!b.maybe.is_null()).then(|| opt_slice(b.maybe, words));
        sh.with_state_mut(|st| {
            let views = ColViews { slots: opt_slice(b.cols.cast(), ColViews::width(st)), rows: n };
            let (fetch_heap, chunk_cxt) = (st.fetch_heap, st.chunk_cxt.borrow().as_ptr().cast::<sift_abi::PgNode>());
            if sel_kind == Some(GSEL_SPARSE_SEL) {
                let used = crate::plan::host::pg::allocated(chunk_cxt, 0)? as usize;
                st.chunk_buf.sync_mem(used, budget);
                let (nsel, offs_p) = ((*b.sel).nselected as usize, (*b.sel).offsets.as_ptr());
                let offs = opt_slice(offs_p, nsel);
                for &off in offs {
                    keep_row(sh, st, views, tids, scores, maybe, fetch_heap, budget, usize::from(off))?;
                }
                return Ok(());
            }
            let live = opt_slice(b.live, words);
            for r in 0..n {
                if (r & 63) == 0 {
                    let used = crate::plan::host::pg::allocated(chunk_cxt, 0)? as usize;
                    st.chunk_buf.sync_mem(used, budget);
                }
                if ((live[r >> 6] >> (r & 63)) & 1) != 0 {
                    keep_row(sh, st, views, tids, scores, maybe, fetch_heap, budget, r)?;
                }
            }
            Ok(())
        })?
    }
}
fn or_sink_scan(sh: HybShell<'_>, b: &CSiftHybridBatch) -> Result<(), SiftError> {
    // SAFETY: batch callback guarantees `b`'s arrays cover `b.n` rows.
    unsafe {
        let (slot, chunk_cxt, covered, exact_quals, heap, heapslot, or_rows, out_tid_ptr, ncols, width) = sh
            .with_state(|st| {
                (
                    st.scan_slot.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                    st.chunk_cxt.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                    st.covered,
                    st.exact_quals,
                    crate::pg::node_ptr(st.heap),
                    st.heapslot.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                    st.or_rows.borrow().as_ptr().cast::<sift_abi::PgNode>(),
                    st.out_tid_ptr,
                    st.cols.len(),
                    ColViews::width(st),
                )
            })?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(chunk_cxt.cast());
        let columnar = !b.cols.is_null() && covered && exact_quals;
        let n = b.n.max(0) as usize;
        let words = n.div_ceil(64);
        let tids = opt_slice(b.tid, n);
        let live = (!b.live.is_null()).then(|| opt_slice(b.live, words));
        let maybe = (!b.maybe.is_null()).then(|| opt_slice(b.maybe, words));
        let mut vis_bits: Option<Vec<u64>> = None;
        if columnar && !b.exact_vis {
            let mut vb = vec![0u64; words.max(1)];
            for (r, &tid) in tids.iter().enumerate() {
                let live_ok = live.is_none_or(|l| ((l[r >> 6] >> (r & 63)) & 1) != 0);
                if !live_ok {
                    continue;
                }
                let blk = (tid >> 16) as u32;
                if crate::plan::s1::hybrid::exec::block_all_visible(sh, PgRef::from_raw(heap), u64::from(blk))? != 0 {
                    vb[r >> 6] |= 1u64 << (r & 63);
                }
            }
            if let Some(trusted) = b.vm_trusted
                && crate::plan::s1::hybrid::exec::accepts_key(Some(trusted), PgRef::from_raw(b.vm_arg.cast()))? == 0
            {
                vb.fill(0);
            }
            vis_bits = Some(vb);
        }
        let views = ColViews { slots: opt_slice(b.cols.cast(), width), rows: n };
        for (r, &raw_key) in tids.iter().enumerate() {
            if live.is_some_and(|l| ((l[r >> 6] >> (r & 63)) & 1) == 0) {
                continue;
            }
            let mut key = raw_key;
            let _ = crate::plan::host::pg::clear_tuple(slot)?;
            let vis_ok = vis_bits.as_ref().is_none_or(|vb| ((vb[r >> 6] >> (r & 63)) & 1) != 0);
            let maybe_bit = maybe.is_some_and(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0);
            let mut ok = false;
            if columnar && vis_ok && !maybe_bit {
                let _ = crate::plan::s1::hybrid::exec::set_output_tid(sh, key)?;
                ok = true;
                for c in 0..ncols {
                    if !ok {
                        break;
                    }
                    let col = sh.with_state(|st| st.cols[c])?;
                    if col.kind == HC_CTID {
                        let _ = executor::set_slot_value(PgRef::from_raw(slot), c as u64, out_tid_ptr, false)?;
                    } else if let Some((d, isnull)) = views.decode_cell(sh, &col, r)? {
                        let _ = executor::set_slot_value(PgRef::from_raw(slot), c as u64, d as u64, isnull)?;
                    } else {
                        ok = false;
                    }
                }
                if ok {
                    let _ = crate::plan::host::pg::store_virtual(slot)?;
                }
            }
            if !ok {
                if !hybrid_heap_check(sh, key, true)? {
                    continue;
                }
                key = sh.with_state(|st| st.fetched_tid)?;
                let _ = crate::plan::s1::hybrid::exec::set_output_tid(sh, key)?;
                let sc0 = crate::plan::s1::hybrid::exec::float4_datum(&mut [0.0; 4])?;
                for c in 0..ncols {
                    let col = sh.with_state(|st| st.cols[c])?;
                    if col.kind == HC_SCORE {
                        let _ = executor::set_slot_value(PgRef::from_raw(slot), c as u64, sc0, false)?;
                    } else if col.kind == HC_CTID {
                        let _ = executor::set_slot_value(PgRef::from_raw(slot), c as u64, out_tid_ptr, false)?;
                    } else {
                        let got = executor::slot_value(PgRef::from_raw(heapslot), i64::from(col.attno))?;
                        let _ = executor::set_slot_value(PgRef::from_raw(slot), c as u64, got.0, got.1 != 0)?;
                    }
                }
                let _ = crate::plan::host::pg::store_virtual(slot)?;
            }
            let _ = crate::plan::s1::hybrid::exec::or_rows_put(sh, PgRef::from_raw(or_rows), PgRef::from_raw(slot))?;
            sh.with_state_mut(|st| st.remember_or(key))?;
        }
        let _ = crate::plan::host::pg::clear_tuple(slot)?;
        drop(_mcxt);
        let _ = crate::plan::host::pg::reset_context(chunk_cxt)?;
        Ok(())
    }
}
fn fill_chunk(sh: HybShell<'_>, ranked: bool) -> Result<(), SiftError> {
    let wm = sh.work_mem_kb()?.max(1) as usize;
    let rows_budget = (wm * 1024 / 2).max(64 * 1024);
    let (chunk_cxt, run, plan, scored, rank, k) = sh.with_state_mut(|st| {
        st.chunk_buf.reset(rows_budget, false);
        (crate::plan::hybrid::state::nn_ptr!(st.chunk_cxt), st.run, st.plan, st.scored, st.rank, st.k)
    })?;
    let _ = crate::plan::host::pg::reset_context(chunk_cxt)?;
    loop {
        let (active, has_mit) = sh.with_state(|st| (st.chunk_buf.empty_and_active(), st.has_matches()))?;
        if !active {
            break;
        }
        let got = if has_mit {
            if hyb_plan_recheck_needed(plan) {
                crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 0, 0, 0)? != 0
            } else {
                crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 1, 0, 0)? != 0
            }
        } else {
            crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 0, 1, u64::from(scored))? != 0
        };
        if !got {
            sh.with_state_mut(|st| st.chunk_buf.chunks_done = true)?;
            break;
        }
        let fb_rank = if ranked { rank } else { 0 };
        let _ = crate::plan::s1::hybrid::exec::emit_chunk(sh, run, 2, fb_rank, k as u64)?;
    }
    sh.with_state_mut(|st| st.chunk_buf.finish(ranked))?;
    Ok(())
}
