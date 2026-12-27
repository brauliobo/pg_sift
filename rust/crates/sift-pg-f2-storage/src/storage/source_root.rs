//! Thin `ffi_guard`-wrapped C-ABI shims for `src/col/f2/*.c` root state machines,
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::f2_root`.

use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::ptr;

use sift_f2_agg::f2_root::cache_plan::{
    CardViewKeepMeta, PlanCycleMemo, PlanPartFpEntry, PlanPartStatInput, admit_directory_bytes,
    aggregate_plan_part_stats, build_part_id_table, fingerprint_plan_parts, match_next_scope_maps,
    match_reused_partlists, part_id_table_len, scope_ord_position, should_keep_card_view,
};
use sift_f2_agg::f2_root::order_choices::{
    AutoCandSummary, ends_in_id, pick_auto_order_summary, sample_range_blocks, tier_of_level,
    top_k_encodings,
};
use sift_f2_agg::f2_root::par_pin_state::{
    PinWinZoneState, par_part_flags, pin_win_next_slab_cap, plan_window_bytes,
};
use sift_f2_manifest::wire::SiftManifestScopeRef;

use crate::guard::opt_slice;

#[inline]
fn guarded_i32(f: impl FnOnce() -> i32) -> i32 {
    let mut out = 0i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        out = f();
        Ok(())
    });
    out
}

thread_local! {
    static PLAN_SNAP_MEMO: RefCell<PlanCycleMemo<usize>> = RefCell::new(PlanCycleMemo::new());
}

pub fn sift_f2rs_plan_snap_memo_get(
    epoch: u64,
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    inval: u64,
    cid: u32,
) -> *const core::ffi::c_void {
    let mut out = ptr::null();
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        out = PLAN_SNAP_MEMO.with(|m| {
            m.borrow_mut()
                .get(epoch, (spc_oid, db_oid, rel_number), inval, cid)
                .map_or(ptr::null(), |addr| addr as *const core::ffi::c_void)
        });
        Ok(())
    });
    out
}

pub fn sift_f2rs_plan_snap_memo_put(
    epoch: u64,
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    inval: u64,
    cid: u32,
    snap: *const core::ffi::c_void,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        PLAN_SNAP_MEMO.with(|m| {
            m.borrow_mut().put(
                epoch,
                (spc_oid, db_oid, rel_number),
                inval,
                cid,
                snap as usize,
            );
        });
        Ok(())
    });
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2RsCardKeepMetaC {
    pub card_built: bool,
    pub card_view_present: bool,
    pub card_version: u64,
    pub card_live_rows: u64,
    pub card_nparts: u32,
    pub old_manifest_version: u64,
    pub old_total_rows: u64,
    pub old_total_dead: u64,
    pub old_total_bytes: u64,
    pub new_manifest_version: u64,
    pub new_total_rows: u64,
    pub new_total_dead: u64,
    pub new_total_bytes: u64,
    pub old_npartitions: u32,
    pub new_npartitions: u32,
    pub new_nparts: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2RsPartKeyC {
    pub part_gen: u64,
    pub header_blk: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2RsPartFpEntryC {
    pub part_gen: u64,
    pub header_blk: u32,
    pub min_xid: u64,
    pub dv_blk: u32,
    pub dv_gen: u64,
    pub flags: u16,
    pub ext_flags: u8,
}

impl From<&F2RsPartFpEntryC> for PlanPartFpEntry {
    #[inline]
    fn from(e: &F2RsPartFpEntryC) -> Self {
        Self {
            part_gen: e.part_gen,
            header_blk: e.header_blk,
            min_xid: e.min_xid,
            dv_blk: e.dv_blk,
            dv_gen: e.dv_gen,
            flags: e.flags,
            ext_flags: e.ext_flags,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2RsPlanPartStatInC {
    pub nparts: u32,
    pub uncomp_raw: u64,
    pub has_tail: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPlanPartStatsOutC {
    pub nparts: u64,
    pub uncompacted: u64,
    pub tails: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2RsAutoCandSummaryC {
    pub hatt: i16,
    pub is_time: bool,
    pub is_entity: bool,
    pub is_fk: bool,
    pub is_unique: bool,
    pub nn: u32,
    pub ndv: u32,
}

impl From<&F2RsAutoCandSummaryC> for AutoCandSummary {
    #[inline]
    fn from(c: &F2RsAutoCandSummaryC) -> Self {
        Self {
            is_time: c.is_time,
            is_entity: c.is_entity,
            is_fk: c.is_fk,
            is_unique: c.is_unique,
            nn: c.nn,
            ndv: c.ndv,
        }
    }
}

// ---- cache.c / cache_views.c ----

pub fn sift_f2rs_part_id_table_len(n: i32) -> u32 {
    let mut out = 32u32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        out = part_id_table_len(n.max(0) as usize) as u32;
        Ok(())
    });
    out
}

pub fn sift_f2rs_build_part_id_table(part_ids: &[u64], ht: &mut [u32]) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        build_part_id_table(part_ids, ht);
        Ok(())
    });
}

pub fn sift_f2rs_match_reused_partlists(
    src_pids: &[u64],
    src_gens: &[u64],
    src_ht: Option<(&[u32], u32)>,
    new_pids: &[u64],
    new_gens: &[u64],
    match_out: &mut [i32],
    reused_out: &mut [bool],
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        match_reused_partlists(
            src_pids, src_gens, src_ht, new_pids, new_gens, match_out, reused_out,
        );
        Ok(())
    });
}

pub fn sift_f2rs_should_keep_card_view(
    mc: &F2RsCardKeepMetaC,
    reused: &[bool],
    sampled: &[F2RsPartKeyC],
    live: &[F2RsPartKeyC],
    card_ver_out: &mut u64,
) -> bool {
    let mut keep = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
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
        keep = ok;
        *card_ver_out = new_ver;
        Ok(())
    });
    keep
}

pub fn sift_f2rs_match_next_scope_maps(
    old_loaded: &[bool],
    old_ords: &[u16],
    old_gens: &[u64],
    new_ords: &[u16],
    new_gens: &[u64],
    out_old_idx: &mut [i32],
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        match_next_scope_maps(
            old_loaded,
            old_ords,
            old_gens,
            new_ords,
            new_gens,
            out_old_idx,
        );
        Ok(())
    });
}

pub fn sift_f2rs_fingerprint_plan_parts(
    part_ids: &[u64],
    nparts_per: &[u32],
    parts: &[F2RsPartFpEntryC],
    parts_fp_out: &mut u64,
    vis_fp_out: &mut u64,
    visited_out: &mut u64,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let entries: Vec<_> = parts.iter().map(PlanPartFpEntry::from).collect();
        (*parts_fp_out, *vis_fp_out, *visited_out) =
            fingerprint_plan_parts(part_ids, nparts_per, &entries);
        Ok(())
    });
}

/// # Safety
/// `nparts_per` must cover `npartitions` entries when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2rs_admit_directory_bytes(
    npartitions: i32,
    nscopes: i32,
    nparts_per: *const u32,
    snap_sz: usize,
    scope_ref_sz: usize,
    part_list_sz: usize,
    part_entry_sz: usize,
    part_desc_sz: usize,
) -> u64 {
    let mut out = 0u64;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let np = npartitions.max(0) as usize;
        // SAFETY: `nparts_per` covers `np` entries.
        let nper = unsafe { opt_slice(nparts_per, np) };
        out = admit_directory_bytes(
            np,
            nscopes.max(0) as usize,
            nper,
            snap_sz,
            scope_ref_sz,
            part_list_sz,
            part_entry_sz,
            part_desc_sz,
        );
        Ok(())
    });
    out
}

/// # Safety
/// `scopes` must cover `nscopes` entries ascending by `scope_ord`; `steps_out` may be null.
pub unsafe fn sift_f2rs_scope_ord_position(
    scopes: *const SiftManifestScopeRef,
    nscopes: i32,
    ord: i32,
    steps_out: &mut u64,
) -> i32 {
    let mut pos = -1i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `scopes` covers `nscopes` entries.
        let scopes = unsafe { opt_slice(scopes, nscopes.max(0) as usize) };
        let (p, steps) = scope_ord_position(scopes, ord, |s| s.scope_ord);
        pos = p;
        *steps_out = steps;
        Ok(())
    });
    pos
}

pub fn sift_f2rs_aggregate_plan_part_stats(
    entries: &[F2RsPlanPartStatInC],
    out: &mut F2RsPlanPartStatsOutC,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let inp: Vec<PlanPartStatInput> = entries
            .iter()
            .map(|e| PlanPartStatInput {
                nparts: e.nparts,
                uncomp_raw: e.uncomp_raw,
                has_tail: e.has_tail,
            })
            .collect();
        let st = aggregate_plan_part_stats(&inp);
        *out = F2RsPlanPartStatsOutC {
            nparts: st.nparts,
            uncompacted: st.uncompacted,
            tails: st.tails,
        };
        Ok(())
    });
}

// ---- pack.c ----

// ---- order.c / choices.c ----

/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
pub unsafe fn sift_f2rs_ends_in_id(name: *const c_char) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if !name.is_null() {
            // SAFETY: caller passes a valid NUL-terminated C string.
            if let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str() {
                ok = ends_in_id(s);
            }
        }
        Ok(())
    });
    ok
}

#[allow(clippy::too_many_arguments)]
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
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let (st, ln) = sample_range_blocks(i, ranges, pages, page_budget, capacity, tuples);
        *start_out = st;
        *len_out = ln;
        Ok(())
    });
}

pub fn sift_f2rs_auto_order_pick(
    cands: &[F2RsAutoCandSummaryC],
    rows: u32,
    catalog_only: bool,
    entity_out: &mut i32,
    time_out: &mut i32,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let summaries: Vec<AutoCandSummary> = cands.iter().map(AutoCandSummary::from).collect();
        let (ent, best_t) = pick_auto_order_summary(&summaries, rows, catalog_only);
        *entity_out = ent;
        *time_out = best_t;
        Ok(())
    });
}

pub fn sift_f2rs_encoding_label(enc: u16) -> *const c_char {
    const LABELS: [&CStr; 27] = [
        c"unknown",
        c"tid_delta",
        c"frame_of_reference",
        c"delta",
        c"constant",
        c"dictionary",
        c"string_inline",
        c"float_raw",
        c"list_lengths",
        c"all_null",
        c"bool_bits",
        c"numeric64",
        c"numeric128",
        c"uuid16",
        c"interval16",
        c"run_length",
        c"alp",
        c"scale",
        c"string_view",
        c"tid_block",
        c"float_byte_split",
        c"fsst",
        c"string_block",
        c"fixed16",
        c"key_present",
        c"alp_rd",
        c"string_promoted",
    ];
    let idx = (enc & 0x00FF) as usize;
    LABELS.get(idx).copied().unwrap_or(c"unknown").as_ptr()
}

pub fn sift_f2rs_tier_of_level(level: u8) -> u32 {
    tier_of_level(level)
}

pub fn sift_f2rs_top_k_encodings(counts: &[u64], enc_out: &mut [u16], cnt_out: &mut [u64]) -> i32 {
    guarded_i32(|| top_k_encodings(counts, enc_out.len(), enc_out, cnt_out) as i32)
}

// ---- par.c / pin_win.c ----

pub fn sift_f2rs_plan_window_bytes(
    partdir_max_level: usize,
    blcksz: usize,
    stream_fixed: usize,
) -> usize {
    plan_window_bytes(partdir_max_level, blcksz, stream_fixed)
}

pub extern "C" fn sift_f2rs_par_part_flags(
    inserts_settled: bool,
    has_dv: bool,
    has_pend_del: bool,
    has_col_delta: bool,
) -> u32 {
    par_part_flags(inserts_settled, has_dv, has_pend_del, has_col_delta)
}

/// # Safety
/// `zones_ok`, `zmin`, and `zmax` must be valid writable pointers.
pub unsafe fn sift_f2rs_pin_win_note_zone(
    has_zone: bool,
    min_v: i64,
    max_v: i64,
    zones_ok: *mut bool,
    zmin: *mut i64,
    zmax: *mut i64,
) -> bool {
    let mut job_ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if zones_ok.is_null() || zmin.is_null() || zmax.is_null() {
            return Ok(());
        }
        // SAFETY: pointers checked non-null above.
        unsafe {
            let mut st = PinWinZoneState {
                zones_ok: *zones_ok,
                zmin: *zmin,
                zmax: *zmax,
            };
            job_ok = st.note_zone(has_zone, min_v, max_v);
            *zones_ok = st.zones_ok;
            *zmin = st.zmin;
            *zmax = st.zmax;
        }
        Ok(())
    });
    job_ok
}

pub fn sift_f2rs_pin_win_slab_cap(cur_cap: usize, need: usize) -> usize {
    pin_win_next_slab_cap(cur_cap, need)
}
