//! Thin C-ABI FFI adapter for `hooks_exec.rs` and `ctree_flip_exec::select_p1_dim_candidates`.

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::ctree_flip_exec::{
    P1DimCandidate, P1DimColStats, select_p1_dim_candidates,
};
use sift_f2_scope_store::dims_slot_ent_exec::DimColMeta;
use sift_f2_scope_store::hooks_exec::{
    L1NodeShift, MapKeyCount, MapMeasureEntry, SIFT_SCOPE_MAP_KEY_BYTES, SIFT_SCOPE_MEAS_CAP,
    fast_flip_plan_fill, handoff_patch_l1_node, handoff_remap_l0_slices_bytes,
    lineage_check_has_folded, lineage_eval_retired_lossless, lineage_prune_keep_mask,
    map_key_try_append, rank_and_finalize_map_measures, validate_map_key,
};
use sift_host::SiftError;

use super::ctree_flip_ffi::CF2bFlipSpan;
use super::dims_p1_ffi::{
    CSiftDimCand, CSiftDimStrItem, CSiftScopeDimDesc, dim_cand_arr_flags, dim_cand_dict,
};
use super::dims_slot_ent_ffi::DimColMetaFfi;
use super::host_palloc;
use super::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use super::prebuilt_lineage_ffi::{CSiftLineageEvent, CSiftLineageLogHdr};
use super::scope_state_ffi::alloc_copy_host;
use crate::f2a_cube_ffi::abi::SiftScopeL1NodeC;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

const SIFT_SDIM_INT: u8 = 0;
const SIFT_SDIM_KEY_EXISTS: u8 = 2;

/// Exact C ABI mirror of `SiftP1ScopeCol` (`src/col/f2/build/p1_summary.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftP1ScopeCol {
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub any_key_present: bool,
    pub any_key_absent: bool,
    pub has_int_range: bool,
    pub int_overflow: bool,
    pub int_ndist: u8,
    pub pad0: u8,
    pub int_min: i64,
    pub int_max: i64,
    pub int_seen: [i64; 32],
    pub dict_n: u32,
    pub pad1: u32,
    pub dict_str: *const *const c_char,
    pub dict_len: *const u32,
    pub dict_freq: *const u64,
}

/// FFI mirror of `FlipFillOp`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct FlipFillOpC {
    pub kind: u8,
    pub pad: [u8; 7],
    pub src_off: u64,
    pub dst_off: u64,
    pub len: u64,
}

fn c_to_map_entry(m: CSiftScopeMapMeasure) -> MapMeasureEntry {
    MapMeasureEntry {
        slot: m.slot,
        val_leaf: m.val_leaf,
        key_leaf: m.key_leaf,
        key: m.key,
        has_bins: m.has_bins,
        complete: m.complete,
        bin_cut: m.bin_cut,
    }
}

fn map_entry_to_c(m: MapMeasureEntry) -> CSiftScopeMapMeasure {
    CSiftScopeMapMeasure {
        slot: m.slot,
        val_leaf: m.val_leaf,
        key_leaf: m.key_leaf,
        key: m.key,
        has_bins: m.has_bins,
        complete: m.complete,
        bin_cut: m.bin_cut,
    }
}

// ---------------------------------------------------------------------------
// 1. Map measures FFI (`f2b_pg_hooks13_ext.c`)
// ---------------------------------------------------------------------------

/// Ranks and finalizes map measure candidates (`sift_f2b_hook_mm_pick` & `mm_from_p1`).
///
/// # Safety
/// All non-null slices cover their declared lengths; outputs are writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_mm_rank_finalize(
    items_m: *const CSiftScopeMapMeasure,
    items_cnt: *const u64,
    nitems: u32,
    pre_inexact: *const u16,
    npre: u32,
    base_nmeas: u16,
    allow_spare: bool,
    leaf_has_cut: *const bool,
    leaf_cuts: *const [f64; 2],
    nleaves: u32,
    out_entries: *mut CSiftScopeMapMeasure,
    out_n: *mut u16,
    out_built_n: *mut u16,
) {
    // SAFETY: slices bounded by caller lengths.
    let (ms, cnts, pre, hcut, cuts) = unsafe {
        (
            opt_slice(items_m, nitems as usize),
            opt_slice(items_cnt, nitems as usize),
            opt_slice(pre_inexact, npre as usize),
            opt_slice(leaf_has_cut, nleaves as usize),
            opt_slice(leaf_cuts, nleaves as usize),
        )
    };
    let mut cands = Vec::with_capacity(ms.len());
    for i in 0..ms.len() {
        cands.push(MapKeyCount {
            val_leaf: ms[i].val_leaf,
            key_leaf: ms[i].key_leaf,
            key: ms[i].key,
            count: cnts[i],
            inexact_marker: ms[i].slot == u16::MAX,
        });
    }
    let (entries, built_n) =
        rank_and_finalize_map_measures(&cands, pre, base_nmeas, allow_spare, |vl| {
            let idx = usize::from(vl);
            if idx < hcut.len() && hcut[idx] {
                Some(cuts[idx])
            } else {
                None
            }
        });
    // SAFETY: `out_entries` has space for `SIFT_SCOPE_MEAS_CAP`; scalar outputs writable.
    unsafe {
        let dst = opt_slice_mut(out_entries, SIFT_SCOPE_MEAS_CAP);
        for (i, e) in entries.iter().enumerate() {
            dst[i] = map_entry_to_c(*e);
        }
        *out_n = entries.len() as u16;
        *out_built_n = built_n;
    }
}

/// Accumulates raw un-dicted granule string cells into a bounded 128-entry key table
/// (`sift_f2b_hook_mm_count`). Returns false on null, invalid UTF-8, length >= 64, or overflow.
///
/// # Safety
/// `keys`, `lens`, `cnts` have capacity 128; `cells` covers `ne` elements.
pub(crate) unsafe fn sift_rs_f2b_mm_raw_add_granule(
    keys: *mut [u8; SIFT_SCOPE_MAP_KEY_BYTES],
    lens: *mut u32,
    cnts: *mut u64,
    n_io: *mut u32,
    cells: *const CSiftStrCell,
    ne: u32,
) -> bool {
    // SAFETY: buffers sized to `SIFT_SCOPE_MEAS_CAP` and `ne`.
    let (ks, ls, cs, cell_sl) = unsafe {
        (
            opt_slice_mut(keys, SIFT_SCOPE_MEAS_CAP),
            opt_slice_mut(lens, SIFT_SCOPE_MEAS_CAP),
            opt_slice_mut(cnts, SIFT_SCOPE_MEAS_CAP),
            opt_slice(cells, ne as usize),
        )
    };
    // SAFETY: `n_io` is valid.
    let mut n = unsafe { *n_io } as usize;
    for cell in cell_sl {
        if cell.isnull {
            return false;
        }
        // SAFETY: `cell.p` has `cell.len` readable bytes when `!isnull`.
        let s = unsafe { opt_slice(cell.p.cast::<u8>(), cell.len as usize) };
        if let Some(pos) = (0..n).find(|&i| ls[i] as usize == s.len() && &ks[i][..s.len()] == s) {
            cs[pos] += 1;
        } else {
            if n >= SIFT_SCOPE_MEAS_CAP {
                return false;
            }
            let Some(packed) = validate_map_key(s) else {
                return false;
            };
            ks[n] = packed;
            ls[n] = s.len() as u32;
            cs[n] = 1;
            n += 1;
        }
    }
    // SAFETY: `n_io` writable.
    unsafe { *n_io = n as u32 };
    true
}

/// Checks or appends a key into `SiftScopeMapMeasures` (`f2b_map_key`).
///
/// # Safety
/// `entries` and `slot_cuts` cover `SIFT_SCOPE_MEAS_CAP`; `key_ptr` covers `key_len`.
pub(crate) unsafe fn sift_rs_f2b_mm_key_append(
    entries: *mut CSiftScopeMapMeasure,
    n_io: *mut u16,
    slot_cuts: *mut [f64; 2],
    rep: *const CSiftScopeMapMeasure,
    key_ptr: *const u8,
    key_len: u32,
    allow_append: bool,
) -> bool {
    // SAFETY: slices bounded by `SIFT_SCOPE_MEAS_CAP` and `key_len`.
    let (ent_sl, n_cur, cuts_sl, rep_val, kb) = unsafe {
        let nc = usize::from(*n_io).min(SIFT_SCOPE_MEAS_CAP);
        (
            opt_slice_mut(entries, SIFT_SCOPE_MEAS_CAP),
            nc,
            opt_slice_mut(slot_cuts, SIFT_SCOPE_MEAS_CAP),
            c_to_map_entry(*rep),
            opt_slice(key_ptr, key_len as usize),
        )
    };
    let mut vec: Vec<MapMeasureEntry> = ent_sl[..n_cur]
        .iter()
        .copied()
        .map(c_to_map_entry)
        .collect();
    let mut cuts = [[0.0f64; 2]; SIFT_SCOPE_MEAS_CAP];
    cuts.copy_from_slice(cuts_sl);
    let ok = map_key_try_append(&mut vec, &mut cuts, &rep_val, kb, allow_append);
    if ok {
        for (i, e) in vec.iter().enumerate() {
            ent_sl[i] = map_entry_to_c(*e);
        }
        cuts_sl.copy_from_slice(&cuts);
        // SAFETY: `n_io` writable.
        unsafe { *n_io = vec.len() as u16 };
    }
    ok
}

// ---------------------------------------------------------------------------
// 2. Handoff L1/L0 patch & P1 dims selection (`f2b_pg_hooks10.c`)
// ---------------------------------------------------------------------------

/// Shifts L1 node offsets and inline `SiftScopeMonthCell` entries (`f2b_pg_hooks10.c`).
///
/// # Safety
/// `node`, `blk`, `hi_out`, `is64_out`, `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_handoff_patch_l1_node(
    node: *mut SiftScopeL1NodeC,
    blk: *mut u8,
    blk_len: u32,
    orig_slen: u32,
    orig_ref_len: u32,
    at: u64,
    hi_out: *mut u32,
    is64_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `node` and `blk` are valid for their declared lengths.
        let (nd, blk_sl) = unsafe { (&mut *node, opt_slice_mut(blk, blk_len as usize)) };
        let mut sh = L1NodeShift {
            flags: nd.flags,
            nmonths: nd.nmonths,
            ref_off: nd.ref_off,
            ref_len: nd.ref_len,
            bloom_off: nd.bloom_off,
            bloom_len: nd.bloom_len,
            all_cube_off: nd.all_cube_off,
            all_cube_len: nd.all_cube_len,
            month_dir_off: nd.month_dir_off,
            day_off: nd.day_off,
            day_len: nd.day_len,
            excl_off: nd.excl_off,
            excl_len: nd.excl_len,
        };
        let (hi, is64) = handoff_patch_l1_node(&mut sh, blk_sl, orig_slen, orig_ref_len, at)
            .map_err(|what| {
                SiftError::limit(
                    format!("{what} offset out of range"),
                    "Rebuild the scope summary.",
                )
            })?;
        nd.flags = sh.flags;
        nd.ref_off = sh.ref_off;
        nd.ref_len = sh.ref_len;
        nd.bloom_off = sh.bloom_off;
        nd.all_cube_off = sh.all_cube_off;
        nd.month_dir_off = sh.month_dir_off;
        nd.day_off = sh.day_off;
        nd.excl_off = sh.excl_off;
        // SAFETY: outputs writable.
        unsafe {
            *hi_out = hi;
            *is64_out = is64;
        }
        Ok(())
    })
}

/// Remaps `global_granule_idx` in an array of `SiftScopeL0SliceEntry` (`f2b_pg_hooks10.c`).
///
/// # Safety
/// `entries` covers `nentries * 32` bytes; `remap` covers `nremap` u32s.
pub(crate) unsafe fn sift_rs_f2b_handoff_remap_l0_slices(
    entries: *mut u8,
    nentries: u32,
    remap: *const u32,
    nremap: u32,
) {
    // SAFETY: slices bounded by caller counts.
    let (ent_sl, rm_sl) = unsafe {
        (
            opt_slice_mut(entries, (nentries as usize) * 32),
            opt_slice(remap, nremap as usize),
        )
    };
    handoff_remap_l0_slices_bytes(ent_sl, rm_sl);
}

fn ffi_to_dim_col(c: DimColMetaFfi) -> DimColMeta {
    DimColMeta {
        parent: c.parent,
        flags: c.flags,
        lanes: c.lanes,
        lane: c.lane,
        parent_kind: c.parent_kind,
        kind: c.kind,
        store: c.store,
        col_type: c.col_type,
        is_present: c.is_present,
        is_map_key: c.is_map_key,
        has_path: c.has_path,
        is_jkey: c.is_jkey,
        is_key_order: c.is_key_order,
        kept: c.kept,
        plain_leaf: c.plain_leaf,
        inexact: c.inexact,
        present: c.present,
        absent: c.absent,
    }
}

fn alloc_dim_str_items(items: &[(Vec<u8>, u64)]) -> Result<Vec<CSiftDimStrItem>, SiftError> {
    let mut tmp = Vec::with_capacity(items.len());
    for (s, f) in items {
        let buf = host_palloc(s.len() + 1, false)? as *mut u8;
        if !s.is_empty() {
            // SAFETY: `buf` has `s.len() + 1` writable bytes.
            unsafe { ptr::copy_nonoverlapping(s.as_ptr(), buf, s.len()) };
        }
        // SAFETY: NUL-terminate string buffer.
        unsafe { *buf.add(s.len()) = 0 };
        tmp.push(CSiftDimStrItem {
            s: buf.cast::<c_char>(),
            len: s.len() as u32,
            pad: 0,
            freq: *f,
        });
    }
    Ok(tmp)
}

fn empty_dim_cand(leaf: i16, kind: u8, card: u32) -> CSiftDimCand {
    CSiftDimCand {
        desc: CSiftScopeDimDesc {
            leaf,
            kind,
            ..Default::default()
        },
        card,
        nflags: 0,
        flag_str: [[0u8; 64]; 3],
        pad0: [0u8; 3],
        flag_len: [0u32; 3],
        ndict: 0,
        dict: ptr::null_mut(),
    }
}

/// Selects Phase-1 dimension candidates and materializes `SiftDimCand` entries
/// (`sift_f2b_hook_dims_from_p1_run` in `f2b_pg_hooks10.c`).
///
/// # Safety
/// All slices cover `ncols`; `out_cands` has capacity `SIFT_DIM_RAW_CAP` (16).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_dims_from_p1_select(
    cols: *const DimColMetaFfi,
    p1_cols: *const CSiftP1ScopeCol,
    non_null: *const u64,
    ncols: u32,
    total_rows: u64,
    member_leaf: i32,
    time_leaf: i32,
    excl_leaf: i32,
    out_cands: *mut CSiftDimCand,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncols as usize;
        // SAFETY: slices cover `nc` entries.
        let (col_sl, p1_sl, nn_sl) = unsafe {
            (
                opt_slice(cols, nc),
                opt_slice(p1_cols, nc),
                opt_slice(non_null, nc),
            )
        };
        let meta_vec: Vec<DimColMeta> = col_sl.iter().copied().map(ffi_to_dim_col).collect();
        let mut p1_vec = Vec::with_capacity(nc);
        for i in 0..nc {
            let sc = &p1_sl[i];
            let dn = sc.dict_n as usize;
            let mut dict_vals = Vec::with_capacity(dn);
            if dn > 0 && !sc.dict_str.is_null() && !sc.dict_len.is_null() && !sc.dict_freq.is_null()
            {
                // SAFETY: `dict_str/len/freq` cover `dn` entries.
                let (strs, lens, freqs) = unsafe {
                    (
                        opt_slice(sc.dict_str, dn),
                        opt_slice(sc.dict_len, dn),
                        opt_slice(sc.dict_freq, dn),
                    )
                };
                for k in 0..dn {
                    let bytes = if lens[k] > 0 && !strs[k].is_null() {
                        // SAFETY: `strs[k]` has `lens[k]` bytes when `lens[k] > 0`.
                        unsafe { opt_slice(strs[k].cast::<u8>(), lens[k] as usize) }
                    } else {
                        &[]
                    };
                    dict_vals.push((bytes.to_vec(), freqs[k]));
                }
            }
            p1_vec.push(P1DimColStats {
                non_null: nn_sl[i],
                has_int_range: sc.has_int_range,
                int_overflow: sc.int_overflow,
                int_min: sc.int_min,
                int_max: sc.int_max,
                int_ndist: u32::from(sc.int_ndist),
                has_exc: sc.has_exc,
                any_key_present: sc.any_key_present,
                any_key_absent: sc.any_key_absent,
                dict_overflow: sc.dict_overflow,
                dict_vals,
            });
        }
        let cands = select_p1_dim_candidates(
            &meta_vec,
            &p1_vec,
            total_rows,
            member_leaf,
            time_leaf,
            excl_leaf,
        );
        // SAFETY: `out_cands` has capacity 16 (`SIFT_DIM_RAW_CAP`).
        let dst = unsafe { opt_slice_mut(out_cands, 16) };
        for (idx, c) in cands.iter().enumerate() {
            match c {
                P1DimCandidate::Int { leaf, card } => {
                    dst[idx] = empty_dim_cand(*leaf, SIFT_SDIM_INT, *card);
                }
                P1DimCandidate::KeyExists { leaf } => {
                    dst[idx] = empty_dim_cand(*leaf, SIFT_SDIM_KEY_EXISTS, 2);
                }
                P1DimCandidate::Dict { leaf, items } => {
                    dst[idx] = dim_cand_dict(c_int::from(*leaf), &alloc_dim_str_items(items)?)?;
                }
                P1DimCandidate::ArrFlags { leaf, top } => {
                    let mut tmp = alloc_dim_str_items(top)?;
                    dst[idx] = dim_cand_arr_flags(c_int::from(*leaf), &mut tmp);
                }
            }
        }
        // SAFETY: `out_n` writable.
        unsafe { *out_n = cands.len() as u32 };
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// 3. Lineage lossless, folded check, prune encode & fast-flip fill plan
// ---------------------------------------------------------------------------

/// Checks legacy lineage log for folded rows matching `retired` (`f2b_pg_hooks12_ext2.c`).
///
/// # Safety
/// `retired` covers `nret`; `events` covers `nev`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_lineage_eval_folded(
    retired: *const u64,
    nret: u32,
    events: *const CSiftLineageEvent,
    nev: u32,
    flag_mask: u32,
    count_rows: bool,
    rows_out: *mut u64,
) -> bool {
    // SAFETY: slices bounded by caller counts.
    let (ret_sl, ev_sl) = unsafe {
        (
            opt_slice(retired, nret as usize),
            opt_slice(events, nev as usize),
        )
    };
    let mut flags = Vec::with_capacity(ev_sl.len());
    let mut old_vecs: Vec<Vec<u64>> = Vec::with_capacity(ev_sl.len());
    let mut frows = Vec::with_capacity(ev_sl.len());
    for ev in ev_sl {
        flags.push(ev.hdr.flags);
        frows.push(u64::from(ev.hdr.nfolded_del) + u64::from(ev.hdr.nfolded_upd));
        // SAFETY: `old_parts` has `ev.hdr.nold` entries.
        let ops = unsafe { opt_slice(ev.old_parts, usize::from(ev.hdr.nold)) };
        old_vecs.push(ops.iter().map(|p| p.part_gen).collect());
    }
    let old_refs: Vec<&[u64]> = old_vecs.iter().map(Vec::as_slice).collect();
    let (found, rows) =
        lineage_check_has_folded(ret_sl, &flags, &old_refs, &frows, flag_mask, count_rows);
    if !rows_out.is_null() {
        // SAFETY: `rows_out` writable when non-null.
        unsafe { *rows_out += rows };
    }
    found
}

/// Evaluates retired-part lossless coverage across transform events and optional legacy log
/// (`sift_f2b_hook_lineage_retired_lossless_run`).
///
/// # Safety
/// All non-null slices cover their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lineage_eval_lossless(
    retired: *const u64,
    nret: u32,
    added: *const u64,
    nadd: u32,
    xform_flags: *const u32,
    xform_src_offs: *const u32,
    xform_src_lens: *const u32,
    xform_srcs: *const u64,
    nxform: u32,
    nxform_srcs: u32,
    xform_bad_mask: u32,
    legacy_events: *const CSiftLineageEvent,
    nlegacy: u32,
    legacy_bad_mask: u32,
) -> bool {
    // SAFETY: slices bounded by caller counts.
    let (ret_sl, add_sl, xf_fl, xf_off, xf_len, xf_sr, leg_sl) = unsafe {
        (
            opt_slice(retired, nret as usize),
            opt_slice(added, nadd as usize),
            opt_slice(xform_flags, nxform as usize),
            opt_slice(xform_src_offs, nxform as usize),
            opt_slice(xform_src_lens, nxform as usize),
            opt_slice(xform_srcs, nxform_srcs as usize),
            opt_slice(legacy_events, nlegacy as usize),
        )
    };
    let mut xf_slices: Vec<&[u64]> = Vec::with_capacity(xf_fl.len());
    for i in 0..xf_fl.len() {
        let s = xf_off[i] as usize;
        let e = (s + xf_len[i] as usize).min(xf_sr.len());
        xf_slices.push(&xf_sr[s..e]);
    }
    let mut leg_fl = Vec::with_capacity(leg_sl.len());
    let mut leg_old_v: Vec<Vec<u64>> = Vec::with_capacity(leg_sl.len());
    let mut leg_new_v: Vec<Vec<u64>> = Vec::with_capacity(leg_sl.len());
    for ev in leg_sl {
        leg_fl.push(ev.hdr.flags);
        // SAFETY: `old_parts` covers `ev.hdr.nold`.
        let ops = unsafe { opt_slice(ev.old_parts, usize::from(ev.hdr.nold)) };
        // SAFETY: `new_parts` covers `ev.hdr.nnew`.
        let nps = unsafe { opt_slice(ev.new_parts, usize::from(ev.hdr.nnew)) };
        leg_old_v.push(ops.iter().map(|p| p.part_gen).collect());
        leg_new_v.push(nps.iter().map(|p| p.part_gen).collect());
    }
    let leg_old_r: Vec<&[u64]> = leg_old_v.iter().map(Vec::as_slice).collect();
    let leg_new_r: Vec<&[u64]> = leg_new_v.iter().map(Vec::as_slice).collect();
    lineage_eval_retired_lossless(
        ret_sl,
        add_sl,
        xf_fl,
        &xf_slices,
        xform_bad_mask,
        &leg_fl,
        &leg_old_r,
        &leg_new_r,
        legacy_bad_mask,
    )
}

/// Computes legacy lineage prune reachability and encodes kept events to a host-allocated buffer
/// (`sift_f2b_hook_lineage_prune_run`).
///
/// # Safety
/// All pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lineage_prune_encode(
    named: *const u64,
    nnamed: u32,
    hdr: *const CSiftLineageLogHdr,
    events: *const CSiftLineageEvent,
    nev: u32,
    buf_out: *mut *mut u8,
    len_out: *mut u32,
    kept_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: input slices and header are valid.
        let (named_sl, log_hdr, ev_sl) = unsafe {
            (
                opt_slice(named, nnamed as usize),
                *hdr,
                opt_slice(events, nev as usize),
            )
        };
        let mut old_v: Vec<Vec<u64>> = Vec::with_capacity(ev_sl.len());
        let mut new_v: Vec<Vec<u64>> = Vec::with_capacity(ev_sl.len());
        for ev in ev_sl {
            // SAFETY: `old_parts` covers `ev.hdr.nold`.
            let ops = unsafe { opt_slice(ev.old_parts, usize::from(ev.hdr.nold)) };
            // SAFETY: `new_parts` covers `ev.hdr.nnew`.
            let nps = unsafe { opt_slice(ev.new_parts, usize::from(ev.hdr.nnew)) };
            old_v.push(ops.iter().map(|p| p.part_gen).collect());
            new_v.push(nps.iter().map(|p| p.part_gen).collect());
        }
        let old_r: Vec<&[u64]> = old_v.iter().map(Vec::as_slice).collect();
        let new_r: Vec<&[u64]> = new_v.iter().map(Vec::as_slice).collect();
        let (keep, kept) = lineage_prune_keep_mask(named_sl, &old_r, &new_r);
        // SAFETY: `kept_out` is writable.
        unsafe { *kept_out = kept as u32 };
        if kept == ev_sl.len() || kept == 0 {
            // SAFETY: outputs writable.
            unsafe {
                *buf_out = ptr::null_mut();
                *len_out = 0;
            }
            return Ok(());
        }
        let mut out = Vec::new();
        out.extend_from_slice(&log_hdr.magic.to_le_bytes());
        out.extend_from_slice(&log_hdr.version.to_le_bytes());
        out.extend_from_slice(&(kept as u16).to_le_bytes());
        out.extend_from_slice(&log_hdr.next_seq.to_le_bytes());
        for (i, ev) in ev_sl.iter().enumerate() {
            if !keep[i] {
                continue;
            }
            let h = &ev.hdr;
            out.extend_from_slice(&h.seq.to_le_bytes());
            out.extend_from_slice(&h.pad_hi.to_le_bytes());
            out.extend_from_slice(&h.part_id.to_le_bytes());
            out.extend_from_slice(&h.flags.to_le_bytes());
            out.extend_from_slice(&h.nold.to_le_bytes());
            out.extend_from_slice(&h.nnew.to_le_bytes());
            out.extend_from_slice(&h.nmap.to_le_bytes());
            out.extend_from_slice(&h.nfolded_del.to_le_bytes());
            out.extend_from_slice(&h.nfolded_upd.to_le_bytes());
            out.extend_from_slice(&h.pad.to_le_bytes());
            for &(ptr_u8, nbytes) in &[
                (ev.old_parts.cast::<u8>(), usize::from(h.nold) * 32),
                (ev.new_parts.cast::<u8>(), usize::from(h.nnew) * 32),
                (ev.gran_map.cast::<u8>(), usize::from(h.nmap) * 32),
                (
                    ev.folded.cast::<u8>(),
                    (usize::from(h.nfolded_del) + usize::from(h.nfolded_upd)) * 24,
                ),
            ] {
                if nbytes > 0 {
                    // SAFETY: each typed pointer covers `nbytes` readable bytes.
                    out.extend_from_slice(unsafe { opt_slice(ptr_u8, nbytes) });
                }
            }
        }
        let ptr_out = alloc_copy_host(&out)?;
        // SAFETY: outputs writable.
        unsafe {
            *buf_out = ptr_out;
            *len_out = out.len() as u32;
        }
        Ok(())
    })
}

/// Plans `f2b_flip_fill` copy/pad/read operations (`f2b_pg_hooks12_ext.c`).
/// Returns `false` if `off` exceeds stream end (setting `*bad_off_out`).
///
/// # Safety
/// `spans` covers `nspans`; `ops_out` covers `max_ops`; scalar pointers valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_fast_flip_fill_plan(
    mlen: u64,
    hlen: u64,
    spans: *const CF2bFlipSpan,
    nspans: u32,
    cur_io: *mut i32,
    off: u64,
    len: u64,
    ops_out: *mut FlipFillOpC,
    max_ops: u32,
    nops_out: *mut u32,
    bad_off_out: *mut u64,
) -> bool {
    // SAFETY: slices valid for caller counts.
    let sp_sl = unsafe { opt_slice(spans, nspans as usize) };
    let tuples: Vec<(u64, u64, u64)> = sp_sl.iter().map(|s| (s.dst, s.src, s.len)).collect();
    // SAFETY: `cur_io` is valid.
    let mut cur = unsafe { (*cur_io).max(0) as usize };
    match fast_flip_plan_fill(mlen, hlen, &tuples, &mut cur, off, len) {
        Ok(ops) => {
            if ops.len() > max_ops as usize {
                // SAFETY: `bad_off_out` writable.
                unsafe { *bad_off_out = off };
                return false;
            }
            // SAFETY: `ops_out`, `cur_io`, `nops_out` writable.
            unsafe {
                let dst = opt_slice_mut(ops_out, max_ops as usize);
                for (i, op) in ops.iter().enumerate() {
                    dst[i] = FlipFillOpC {
                        kind: op.kind,
                        pad: [0u8; 7],
                        src_off: op.src_off,
                        dst_off: op.dst_off,
                        len: op.len,
                    };
                }
                *cur_io = cur as i32;
                *nops_out = ops.len() as u32;
            }
            true
        }
        Err(bad) => {
            // SAFETY: `bad_off_out` writable.
            unsafe { *bad_off_out = bad };
            false
        }
    }
}

const _: () = assert!(size_of::<CSiftP1ScopeCol>() == 312);
