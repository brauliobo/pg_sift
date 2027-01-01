use core::cell::RefCell;
use core::ffi::CStr;
#[cfg(feature = "testing")]
use sift_f2_agg::f2_root::cache_plan::{build_part_id_table, match_reused_partlists};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_table::types::CSiftPlanSnapshot;

use sift_f2_agg::f2_root::cache_plan::{
    AdmitDirectoryBytesArgs, CardViewKeepMeta, PlanCycleMemo, PlanPartFpEntry, PlanPartStatInput,
    admit_directory_bytes, aggregate_plan_part_stats, fingerprint_plan_parts, part_id_table_len, scope_ord_position,
    should_keep_card_view,
};
use sift_f2_agg::f2_root::order_choices::{
    AutoCandSummary, ends_in_id, pick_auto_order_summary, sample_range_blocks, top_k_encodings,
};
use sift_f2_agg::f2_root::par_pin_state::par_part_flags;
use sift_f2_manifest::wire::SiftManifestScopeRef;

#[cfg(feature = "testing")]
use crate::guard::opt_slice;

sift_pg_base::pg_backend_local! {
    static PLAN_SNAP_MEMO: RefCell<PlanCycleMemo<Option<PgRef<'static,CSiftPlanSnapshot>>>> = RefCell::new(PlanCycleMemo::new());
}

pub fn sift_f2rs_plan_snap_memo_get(
    epoch: u64,
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    inval: u64,
    cid: u32,
) -> Option<PgRef<'static, CSiftPlanSnapshot>> {
    PLAN_SNAP_MEMO.with(|m| m.borrow_mut().get(epoch, (spc_oid, db_oid, rel_number), inval, cid)).flatten()
}
pub fn sift_f2rs_plan_snap_memo_put(
    epoch: u64,
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    inval: u64,
    cid: u32,
    snap: Option<PgRef<'static, CSiftPlanSnapshot>>,
) {
    PLAN_SNAP_MEMO.with(|m| {
        m.borrow_mut().put(epoch, (spc_oid, db_oid, rel_number), inval, cid, snap);
    });
}

pub use sift_f2_agg::source_root_abi_types::{
    F2RsAutoCandSummaryC, F2RsCardKeepMetaC, F2RsPartFpEntryC, F2RsPartKeyC, F2RsPlanPartStatInC, F2RsPlanPartStatsOutC,
};

// ---- cache.c / cache_views.c ----

#[cfg_attr(feature = "testing", unsafe(no_mangle))]
pub fn sift_f2rs_part_id_table_len(n: i32) -> u32 {
    part_id_table_len(n.max(0) as usize) as u32
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_partition_reuse(
    old_ids: *const u64,
    new_ids: *const u64,
    gens: *const u64,
    n: usize,
    table: *mut u32,
    matched: *mut i32,
    reused: *mut bool,
) {
    unsafe {
        let old_ids = opt_slice(old_ids, n);
        let new_ids = opt_slice(new_ids, n);
        let gens = opt_slice(gens, n);
        let table = sift_pg_base::guard::opt_slice_mut(table, part_id_table_len(n));
        build_part_id_table(old_ids, table);
        match_reused_partlists(
            old_ids,
            gens,
            Some((table, table.len() as u32 - 1)),
            new_ids,
            gens,
            sift_pg_base::guard::opt_slice_mut(matched, n),
            sift_pg_base::guard::opt_slice_mut(reused, n),
        );
    }
}

pub fn sift_f2rs_should_keep_card_view(
    mc: &F2RsCardKeepMetaC,
    reused: &[bool],
    sampled: &[F2RsPartKeyC],
    live: &[F2RsPartKeyC],
    card_ver_out: &mut u64,
) -> bool {
    let m = CardViewKeepMeta {
        card_built: mc.card_built,
        card_view_present: mc.card_view_present,
        card_version: mc.card_version,
        card_live_rows: mc.card_live_rows,
        card_nparts: mc.card_nparts,
        old_manifest_version: mc.old_manifest_version,
        old_total_rows: mc.old_total_rows,
        old_total_dead: mc.old_total_dead,
        old_total_bytes: mc.old_total_bytes,
        new_manifest_version: mc.new_manifest_version,
        new_total_rows: mc.new_total_rows,
        new_total_dead: mc.new_total_dead,
        new_total_bytes: mc.new_total_bytes,
        old_npartitions: mc.old_npartitions as usize,
        new_npartitions: mc.new_npartitions as usize,
        new_nparts: mc.new_nparts,
    };
    let sp: Vec<(u64, u32)> = sampled.iter().map(|k| (k.part_gen, k.header_blk)).collect();
    let lp: Vec<(u64, u32)> = live.iter().map(|k| (k.part_gen, k.header_blk)).collect();
    let (ok, new_ver) = should_keep_card_view(&m, reused, &sp, &lp);
    *card_ver_out = new_ver;

    ok
}

pub fn sift_f2rs_fingerprint_plan_parts(
    part_ids: &[u64],
    nparts_per: &[u32],
    parts: &[F2RsPartFpEntryC],
    parts_fp_out: &mut u64,
    vis_fp_out: &mut u64,
    visited_out: &mut u64,
) {
    let entries: Vec<_> = parts.iter().map(PlanPartFpEntry::from).collect();
    (*parts_fp_out, *vis_fp_out, *visited_out) = fingerprint_plan_parts(part_ids, nparts_per, &entries);
}

pub fn sift_f2rs_admit_directory_bytes(
    nscopes: i32,
    nper: &[u32],
    snap_sz: usize,
    scope_ref_sz: usize,
    part_list_sz: usize,
    part_entry_sz: usize,
    part_desc_sz: usize,
) -> u64 {
    admit_directory_bytes(AdmitDirectoryBytesArgs {
        npartitions: nper.len(),
        nscopes: nscopes.max(0) as usize,
        nparts_per_partition: nper,
        snap_sz,
        scope_ref_sz,
        part_list_sz,
        part_entry_sz,
        part_desc_sz,
    })
}

pub fn sift_f2rs_scope_ord_position(scopes: &[SiftManifestScopeRef], ord: i32, steps_out: &mut u64) -> i32 {
    let (p, steps) = scope_ord_position(scopes, ord, |s| s.scope_ord);
    *steps_out = steps;

    p
}

pub fn sift_f2rs_aggregate_plan_part_stats(entries: &[F2RsPlanPartStatInC], out: &mut F2RsPlanPartStatsOutC) {
    let inp: Vec<PlanPartStatInput> = entries
        .iter()
        .map(|e| PlanPartStatInput { nparts: e.nparts, uncomp_raw: e.uncomp_raw, has_tail: e.has_tail })
        .collect();
    let st = aggregate_plan_part_stats(&inp);
    *out = F2RsPlanPartStatsOutC { nparts: st.nparts, uncompacted: st.uncompacted, tails: st.tails };
}

// ---- pack.c ----

// ---- order.c / choices.c ----

pub fn sift_f2rs_ends_in_id(name: &CStr) -> bool {
    name.to_str().is_ok_and(ends_in_id)
}
pub fn sift_f2rs_sample_range_blocks(
    i: u32,
    ranges: u32,
    pages: u32,
    page_budget: u32,
    capacity: u32,
    tuples: f64,
    start_out: &mut u32,
    len_out: &mut u32,
) {
    let (st, ln) = sample_range_blocks(i, ranges, pages, page_budget, capacity, tuples);
    *start_out = st;
    *len_out = ln;
}

pub fn sift_f2rs_auto_order_pick(
    cands: &[F2RsAutoCandSummaryC],
    rows: u32,
    catalog_only: bool,
    entity_out: &mut i32,
    time_out: &mut i32,
) {
    let summaries: Vec<AutoCandSummary> = cands.iter().map(AutoCandSummary::from).collect();
    let (ent, best_t) = pick_auto_order_summary(&summaries, rows, catalog_only);
    *entity_out = ent;
    *time_out = best_t;
}

pub fn sift_f2rs_encoding_label(enc: u16) -> &'static str {
    const LABELS: [&str; 27] = [
        "unknown",
        "tid_delta",
        "frame_of_reference",
        "delta",
        "constant",
        "dictionary",
        "string_inline",
        "float_raw",
        "list_lengths",
        "all_null",
        "bool_bits",
        "numeric64",
        "numeric128",
        "uuid16",
        "interval16",
        "run_length",
        "alp",
        "scale",
        "string_view",
        "tid_block",
        "float_byte_split",
        "fsst",
        "string_block",
        "fixed16",
        "key_present",
        "alp_rd",
        "string_promoted",
    ];
    let idx = (enc & 0x00FF) as usize;
    LABELS.get(idx).copied().unwrap_or("unknown")
}

pub fn sift_f2rs_top_k_encodings(counts: &[u64], enc_out: &mut [u16], cnt_out: &mut [u64]) -> i32 {
    top_k_encodings(counts, enc_out.len(), enc_out, cnt_out) as i32
}

// ---- par.c / pin_win.c ----

pub fn sift_f2rs_par_part_flags(inserts_settled: bool, has_dv: bool, has_pend_del: bool, has_col_delta: bool) -> u32 {
    par_part_flags(inserts_settled, has_dv, has_pend_del, has_col_delta)
}
