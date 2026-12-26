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
use sift_f2_agg::f2_root::pack_plan::SIFT_PACKED_MAX_SLOTS;
use sift_f2_agg::f2_root::par_pin_state::{
    PinWinZoneState, par_part_flags, pin_win_next_slab_cap, plan_window_bytes,
};
use sift_f2_manifest::wire::SiftManifestScopeRef;

use crate::guard::{opt_slice, opt_slice_mut};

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

pub extern "C" fn sift_f2rs_plan_snap_memo_get(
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

pub extern "C" fn sift_f2rs_plan_snap_memo_put(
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
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPackGroupC {
    pub part_id: u64,
    pub slots: [i32; SIFT_PACKED_MAX_SLOTS],
    pub n: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPackSwapMatchC {
    pub slot_idx: i32,
    pub live_part_idx: i32,
    pub release_blk: u32,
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

pub extern "C" fn sift_f2rs_part_id_table_len(n: i32) -> u32 {
    let mut out = 32u32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        out = part_id_table_len(n.max(0) as usize) as u32;
        Ok(())
    });
    out
}

/// # Safety
/// `part_ids` must cover `n` entries and `ht` must cover `ht_len` writable entries.
pub unsafe extern "C" fn sift_f2rs_build_part_id_table(
    part_ids: *const u64,
    n: i32,
    ht: *mut u32,
    ht_len: u32,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: caller guarantees valid slice bounds.
        let (pids, tbl) = unsafe {
            (
                opt_slice(part_ids, n.max(0) as usize),
                opt_slice_mut(ht, ht_len as usize),
            )
        };
        build_part_id_table(pids, tbl);
        Ok(())
    });
}

/// # Safety
/// All non-null pointers must satisfy their respective element counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2rs_match_reused_partlists(
    src_pids: *const u64,
    src_gens: *const u64,
    src_n: i32,
    src_ht: *const u32,
    src_ht_len: u32,
    src_mask: u32,
    new_pids: *const u64,
    new_gens: *const u64,
    new_n: i32,
    match_out: *mut i32,
    reused_out: *mut bool,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let sn = src_n.max(0) as usize;
        let nn = new_n.max(0) as usize;
        // SAFETY: caller guarantees valid buffer lengths.
        let (sp, sg, np, ng, mo, ro, ht_opt) = unsafe {
            let ht = if src_ht.is_null() || src_ht_len == 0 {
                None
            } else {
                Some((opt_slice(src_ht, src_ht_len as usize), src_mask))
            };
            (
                opt_slice(src_pids, sn),
                opt_slice(src_gens, sn),
                opt_slice(new_pids, nn),
                opt_slice(new_gens, nn),
                opt_slice_mut(match_out, nn),
                opt_slice_mut(reused_out, sn),
                ht,
            )
        };
        match_reused_partlists(sp, sg, ht_opt, np, ng, mo, ro);
        Ok(())
    });
}

/// # Safety
/// All non-null pointers must satisfy their respective element counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2rs_should_keep_card_view(
    meta: *const F2RsCardKeepMetaC,
    reused: *const bool,
    reused_n: i32,
    sampled: *const F2RsPartKeyC,
    nsampled: i32,
    live: *const F2RsPartKeyC,
    nlive: i32,
    card_ver_out: *mut u64,
) -> bool {
    let mut keep = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if meta.is_null() {
            return Ok(());
        }
        // SAFETY: `meta` is non-null; slice pointers match their counts.
        let (mc, r_sl, s_sl, l_sl) = unsafe {
            (
                *meta,
                opt_slice(reused, reused_n.max(0) as usize),
                opt_slice(sampled, nsampled.max(0) as usize),
                opt_slice(live, nlive.max(0) as usize),
            )
        };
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
        let sp: Vec<(u64, u32)> = s_sl.iter().map(|k| (k.part_gen, k.header_blk)).collect();
        let lp: Vec<(u64, u32)> = l_sl.iter().map(|k| (k.part_gen, k.header_blk)).collect();
        let (ok, new_ver) = should_keep_card_view(&m, r_sl, &sp, &lp);
        keep = ok;
        if !card_ver_out.is_null() {
            // SAFETY: `card_ver_out` is non-null and writable.
            unsafe { *card_ver_out = new_ver };
        }
        Ok(())
    });
    keep
}

/// # Safety
/// All non-null pointers must satisfy their respective element counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2rs_match_next_scope_maps(
    old_loaded: *const bool,
    old_ords: *const u16,
    old_gens: *const u64,
    nold: i32,
    new_ords: *const u16,
    new_gens: *const u64,
    nnew: i32,
    out_old_idx: *mut i32,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let no = nold.max(0) as usize;
        let nn = nnew.max(0) as usize;
        // SAFETY: caller guarantees valid buffer lengths for old/new slices and out_old_idx.
        unsafe {
            match_next_scope_maps(
                opt_slice(old_loaded, no),
                opt_slice(old_ords, no),
                opt_slice(old_gens, no),
                opt_slice(new_ords, nn),
                opt_slice(new_gens, nn),
                opt_slice_mut(out_old_idx, nn),
            );
        }
        Ok(())
    });
}

/// # Safety
/// All non-null pointers must satisfy their respective element counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2rs_fingerprint_plan_parts(
    part_ids: *const u64,
    nparts_per: *const u32,
    npartitions: i32,
    parts: *const F2RsPartFpEntryC,
    total_parts: i32,
    parts_fp_out: *mut u64,
    vis_fp_out: *mut u64,
    visited_out: *mut u64,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let np = npartitions.max(0) as usize;
        let tp = total_parts.max(0) as usize;
        // SAFETY: caller guarantees valid slice bounds.
        let (pids, nper, psl) = unsafe {
            (
                opt_slice(part_ids, np),
                opt_slice(nparts_per, np),
                opt_slice(parts, tp),
            )
        };
        let entries: Vec<PlanPartFpEntry> = psl.iter().map(PlanPartFpEntry::from).collect();
        let (h, v, visited) = fingerprint_plan_parts(pids, nper, &entries);
        // SAFETY: writes non-null out pointers.
        unsafe {
            if !parts_fp_out.is_null() {
                *parts_fp_out = h;
            }
            if !vis_fp_out.is_null() {
                *vis_fp_out = v;
            }
            if !visited_out.is_null() {
                *visited_out = visited;
            }
        }
        Ok(())
    });
}

/// # Safety
/// `nparts_per` must cover `npartitions` entries when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2rs_admit_directory_bytes(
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
pub unsafe extern "C" fn sift_f2rs_scope_ord_position(
    scopes: *const SiftManifestScopeRef,
    nscopes: i32,
    ord: i32,
    steps_out: *mut u64,
) -> i32 {
    let mut pos = -1i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `scopes` covers `nscopes` entries.
        let scopes = unsafe { opt_slice(scopes, nscopes.max(0) as usize) };
        let (p, steps) = scope_ord_position(scopes, ord, |s| s.scope_ord);
        pos = p;
        if !steps_out.is_null() {
            // SAFETY: `steps_out` is non-null and writable.
            unsafe { *steps_out = steps };
        }
        Ok(())
    });
    pos
}

/// # Safety
/// `entries` must cover `n` elements and `out` must be writable when non-null.
pub unsafe extern "C" fn sift_f2rs_aggregate_plan_part_stats(
    entries: *const F2RsPlanPartStatInC,
    n: i32,
    out: *mut F2RsPlanPartStatsOutC,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if out.is_null() {
            return Ok(());
        }
        // SAFETY: `entries` covers `n` elements.
        let sl = unsafe { opt_slice(entries, n.max(0) as usize) };
        let inp: Vec<PlanPartStatInput> = sl
            .iter()
            .map(|e| PlanPartStatInput {
                nparts: e.nparts,
                uncomp_raw: e.uncomp_raw,
                has_tail: e.has_tail,
            })
            .collect();
        let st = aggregate_plan_part_stats(&inp);
        // SAFETY: `out` is non-null and writable.
        unsafe {
            *out = F2RsPlanPartStatsOutC {
                nparts: st.nparts,
                uncompacted: st.uncompacted,
                tails: st.tails,
            };
        }
        Ok(())
    });
}

// ---- pack.c ----

// ---- order.c / choices.c ----

/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_f2rs_ends_in_id(name: *const c_char) -> bool {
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

/// # Safety
/// `start_out` and `len_out` must be writable when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2rs_sample_range_blocks(
    i: u32,
    ranges: u32,
    pages: u32,
    page_budget: u32,
    capacity: u32,
    tuples: f64,
    start_out: *mut u32,
    len_out: *mut u32,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let (st, ln) = sample_range_blocks(i, ranges, pages, page_budget, capacity, tuples);
        // SAFETY: writes non-null out pointers.
        unsafe {
            if !start_out.is_null() {
                *start_out = st;
            }
            if !len_out.is_null() {
                *len_out = ln;
            }
        }
        Ok(())
    });
}

/// # Safety
/// `cands` covers `n` entries; `entity_out` and `time_out` must be writable when non-null.
pub unsafe extern "C" fn sift_f2rs_auto_order_pick(
    cands: *const F2RsAutoCandSummaryC,
    n: i32,
    rows: u32,
    catalog_only: bool,
    entity_out: *mut i32,
    time_out: *mut i32,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `cands` covers `n` entries.
        let sl = unsafe { opt_slice(cands, n.max(0) as usize) };
        let summaries: Vec<AutoCandSummary> = sl.iter().map(AutoCandSummary::from).collect();
        let (ent, best_t) = pick_auto_order_summary(&summaries, rows, catalog_only);
        // SAFETY: writes non-null out pointers.
        unsafe {
            if !entity_out.is_null() {
                *entity_out = ent;
            }
            if !time_out.is_null() {
                *time_out = best_t;
            }
        }
        Ok(())
    });
}

pub extern "C" fn sift_f2rs_encoding_label(enc: u16) -> *const c_char {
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

pub extern "C" fn sift_f2rs_tier_of_level(level: u8) -> u32 {
    tier_of_level(level)
}

/// # Safety
/// `counts` covers `ncounts`; `enc_out` and `cnt_out` cover `k`.
pub unsafe extern "C" fn sift_f2rs_top_k_encodings(
    counts: *const u64,
    ncounts: i32,
    k: i32,
    enc_out: *mut u16,
    cnt_out: *mut u64,
) -> i32 {
    guarded_i32(|| {
        let ku = k.max(0) as usize;
        // SAFETY: caller guarantees valid buffer lengths.
        unsafe {
            top_k_encodings(
                opt_slice(counts, ncounts.max(0) as usize),
                ku,
                opt_slice_mut(enc_out, ku),
                opt_slice_mut(cnt_out, ku),
            ) as i32
        }
    })
}

// ---- par.c / pin_win.c ----

pub extern "C" fn sift_f2rs_plan_window_bytes(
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
pub unsafe extern "C" fn sift_f2rs_pin_win_note_zone(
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

pub extern "C" fn sift_f2rs_pin_win_slab_cap(cur_cap: usize, need: usize) -> usize {
    pin_win_next_slab_cap(cur_cap, need)
}
