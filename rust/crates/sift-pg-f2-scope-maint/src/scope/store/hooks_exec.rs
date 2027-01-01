use super::ctree_flip::CF2bFlipSpan;
use super::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use super::prebuilt_lineage::{CSiftLineageEvent, CSiftLineageLog};
use crate::f2::scope::common::{SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS};
use crate::guard::opt_slice;
use crate::scope::store::dims::p1::DimCandidate;
use crate::scope::store::dims::slot_ent::DimColMetaFfi;
use crate::shared::CSiftLineagePartRef;
use core::ffi::c_char;
use core::mem::size_of;
use sift_f2_scope_store::ctree_flip_exec::{P1DimCandidate, P1DimColStats, select_p1_dim_candidates};
use sift_f2_scope_store::dims_slot_ent_exec::DimColMeta;
use sift_f2_scope_store::hooks_exec::{
    MapKeyCount, MapMeasureEntry, SIFT_SCOPE_MAP_KEY_BYTES, SIFT_SCOPE_MEAS_CAP, fast_flip_plan_fill,
    handoff_remap_l0_slices_bytes, lineage_check_has_folded, lineage_eval_retired_lossless, lineage_prune_keep_mask,
    map_key_try_append, rank_and_finalize_map_measures, validate_map_key,
};
/// Exact C ABI mirror of `SiftP1ScopeCol` (`src/col/f2/l0/shard_dir.h`).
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
pub(crate) fn sift_rs_f2b_mm_rank_finalize(
    items_m: &[CSiftScopeMapMeasure],
    items_cnt: &[u64],
    pre_inexact: &[u16],
    base_nmeas: u16,
    allow_spare: bool,
    leaf_has_cut: &[bool],
    leaf_cuts: &[[f64; 2]],
    out_entries: &mut [CSiftScopeMapMeasure],
    out_n: &mut u16,
    out_built_n: &mut u16,
) {
    let (ms, cnts, pre, hcut, cuts) = (items_m, items_cnt, pre_inexact, leaf_has_cut, leaf_cuts);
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
    let (entries, built_n) = rank_and_finalize_map_measures(&cands, pre, base_nmeas, allow_spare, |vl| {
        let idx = usize::from(vl);
        if idx < hcut.len() && hcut[idx] { Some(cuts[idx]) } else { None }
    });
    let dst = &mut *out_entries;
    for (i, e) in entries.iter().enumerate() {
        dst[i] = map_entry_to_c(*e);
    }
    *out_n = entries.len() as u16;
    *out_built_n = built_n;
}
pub(crate) unsafe fn sift_rs_f2b_mm_raw_add_granule(
    keys: &mut [[u8; SIFT_SCOPE_MAP_KEY_BYTES]],
    lens: &mut [u32],
    cnts: &mut [u64],
    n_io: &mut u32,
    cells: &[CSiftStrCell],
) -> bool {
    unsafe {
        let (ks, ls, cs, cell_sl) = (&mut *keys, &mut *lens, &mut *cnts, cells);
        let mut n = *n_io as usize;
        for cell in cell_sl {
            if cell.isnull {
                return false;
            }
            let s = opt_slice(cell.p.cast::<u8>(), cell.len as usize);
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
        *n_io = n as u32;
        true
    }
}
pub(crate) fn sift_rs_f2b_mm_key_known(
    entries: &[CSiftScopeMapMeasure],
    rep: &CSiftScopeMapMeasure,
    key: &[u8],
) -> bool {
    let mut vec: Vec<MapMeasureEntry> = entries.iter().copied().map(c_to_map_entry).collect();
    let mut cuts = [[0.0f64; 2]; SIFT_SCOPE_MEAS_CAP];
    map_key_try_append(&mut vec, &mut cuts, &c_to_map_entry(*rep), key, false)
}
pub(crate) fn sift_rs_f2b_mm_key_append(
    entries: &mut [CSiftScopeMapMeasure],
    n_io: &mut u16,
    slot_cuts: &mut [[f64; 2]],
    rep: &CSiftScopeMapMeasure,
    key: &[u8],
) -> bool {
    let n = usize::from(*n_io).min(SIFT_SCOPE_MEAS_CAP);
    let mut vec: Vec<MapMeasureEntry> = entries[..n].iter().copied().map(c_to_map_entry).collect();
    let mut cuts = [[0.0f64; 2]; SIFT_SCOPE_MEAS_CAP];
    cuts.copy_from_slice(slot_cuts);
    let ok = map_key_try_append(&mut vec, &mut cuts, &c_to_map_entry(*rep), key, true);
    if ok {
        for (i, e) in vec.iter().enumerate() {
            entries[i] = map_entry_to_c(*e);
        }
        slot_cuts.copy_from_slice(&cuts);
        *n_io = vec.len() as u16;
    }
    ok
}
pub(crate) fn sift_rs_f2b_handoff_remap_l0_slices(entries: &mut [u8], remap: &[u32]) {
    let (ent_sl, rm_sl) = (entries, remap);
    handoff_remap_l0_slices_bytes(ent_sl, rm_sl);
}
pub(crate) unsafe fn select_dimensions(
    cols: &[DimColMetaFfi],
    p1_sl: &[CSiftP1ScopeCol],
    nn_sl: &[u64],
    total_rows: u64,
    member_leaf: i32,
    time_leaf: i32,
    excl_leaf: i32,
) -> Vec<DimCandidate> {
    unsafe {
        let nc = cols.len();
        let meta_vec: Vec<DimColMeta> = cols.iter().map(super::dims::slot_ent::to_dim_meta).collect();
        let mut p1_vec = Vec::with_capacity(nc);
        for i in 0..nc {
            let sc = &p1_sl[i];
            let dn = sc.dict_n as usize;
            let mut dict_vals = Vec::with_capacity(dn);
            if dn > 0 && !sc.dict_str.is_null() && !sc.dict_len.is_null() && !sc.dict_freq.is_null() {
                let (strs, lens, freqs) =
                    (opt_slice(sc.dict_str, dn), opt_slice(sc.dict_len, dn), opt_slice(sc.dict_freq, dn));
                for k in 0..dn {
                    let bytes = if lens[k] > 0 && !strs[k].is_null() {
                        opt_slice(strs[k].cast::<u8>(), lens[k] as usize)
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
        let cands = select_p1_dim_candidates(&meta_vec, &p1_vec, total_rows, member_leaf, time_leaf, excl_leaf);
        cands
            .into_iter()
            .map(|c| match c {
                P1DimCandidate::Int { leaf, card } => DimCandidate::new(leaf, SIFT_SDIM_INT, card),
                P1DimCandidate::KeyExists { leaf } => DimCandidate::new(leaf, SIFT_SDIM_KEY_EXISTS, 2),
                P1DimCandidate::Dict { leaf, items } => DimCandidate::dictionary(leaf, items),
                P1DimCandidate::ArrFlags { leaf, top } => DimCandidate::flags(leaf, top),
            })
            .collect()
    }
}
fn gens(parts: &[CSiftLineagePartRef]) -> Vec<u64> {
    parts.iter().map(|part| part.part_gen).collect()
}
fn old_gens(events: &[CSiftLineageEvent<'_>]) -> Vec<Vec<u64>> {
    events.iter().map(|event| gens(event.old_parts())).collect()
}
fn new_gens(events: &[CSiftLineageEvent<'_>]) -> Vec<Vec<u64>> {
    events.iter().map(|event| gens(event.new_parts())).collect()
}
fn slices(lists: &[Vec<u64>]) -> Vec<&[u64]> {
    lists.iter().map(Vec::as_slice).collect()
}
/// Whether an event with one of the flags retired one of the parts, and how many rows such events folded.
pub(crate) fn sift_rs_f2b_lineage_eval_folded(
    retired: &[u64],
    events: &[CSiftLineageEvent<'_>],
    flag_mask: u32,
    count_rows: bool,
) -> (bool, u64) {
    let flags: Vec<u32> = events.iter().map(|event| event.header().flags).collect();
    let folded: Vec<u64> = events.iter().map(|event| event.folded().len() as u64).collect();
    lineage_check_has_folded(retired, &flags, &slices(&old_gens(events)), &folded, flag_mask, count_rows)
}
pub(crate) fn sift_rs_f2b_lineage_eval_lossless(
    retired: &[u64],
    added: &[u64],
    xform_flags: &[u32],
    xform_src_offs: &[u32],
    xform_src_lens: &[u32],
    xform_srcs: &[u64],
    xform_bad_mask: u32,
    legacy_events: &[CSiftLineageEvent<'_>],
    legacy_bad_mask: u32,
) -> bool {
    let sources = |(&at, &len): (&u32, &u32)| {
        let start = at as usize;
        &xform_srcs[start..(start + len as usize).min(xform_srcs.len())]
    };
    let xform_slices: Vec<&[u64]> = xform_src_offs.iter().zip(xform_src_lens).map(sources).collect();
    let legacy_flags: Vec<u32> = legacy_events.iter().map(|event| event.header().flags).collect();
    lineage_eval_retired_lossless(
        retired,
        added,
        xform_flags,
        &xform_slices,
        xform_bad_mask,
        &legacy_flags,
        &slices(&old_gens(legacy_events)),
        &slices(&new_gens(legacy_events)),
        legacy_bad_mask,
    )
}
fn encode_event(event: &CSiftLineageEvent<'_>, out: &mut Vec<u8>) {
    let put_u32s = |out: &mut Vec<u8>, vals: &[u32]| vals.iter().for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    let header = event.header();
    for field in [header.seq, header.base_manifest_version, header.part_id] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    out.extend_from_slice(&header.flags.to_le_bytes());
    let counts = [header.nold, header.nnew, header.nmap, header.nfolded_del, header.nfolded_upd, header.pad];
    counts.iter().for_each(|count| out.extend_from_slice(&count.to_le_bytes()));
    for part in event.old_parts().iter().chain(event.new_parts()) {
        out.extend_from_slice(&part.part_gen.to_le_bytes());
        put_u32s(out, &[part.ngranules, part.pad]);
        out.extend_from_slice(&part.nrows.to_le_bytes());
        out.extend_from_slice(&part.ndead.to_le_bytes());
    }
    for map in event.gran_map() {
        out.extend_from_slice(&map.old_gen.to_le_bytes());
        put_u32s(out, &[map.old_granule, map.ngranules]);
        out.extend_from_slice(&map.new_gen.to_le_bytes());
        put_u32s(out, &[map.new_granule, map.flags]);
    }
    for row in event.folded() {
        out.extend_from_slice(&row.old_gen.to_le_bytes());
        out.extend_from_slice(&row.tid.to_le_bytes());
        out.extend_from_slice(&row.old_granule.to_le_bytes());
        [row.old_row, row.flags].iter().for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    }
}
/// The log with only the events that name one of the parts, and how many they are. No bytes when that is all or none.
pub(crate) fn sift_rs_f2b_lineage_prune_encode(named: &[u64], log: &CSiftLineageLog<'_>) -> (Vec<u8>, usize) {
    let events = log.events();
    let (keep, kept) = lineage_prune_keep_mask(named, &slices(&old_gens(events)), &slices(&new_gens(events)));
    let mut out = Vec::new();
    if kept == events.len() || kept == 0 {
        return (out, kept);
    }
    out.extend_from_slice(&log.hdr.magic.to_le_bytes());
    out.extend_from_slice(&log.hdr.version.to_le_bytes());
    out.extend_from_slice(&(kept as u16).to_le_bytes());
    out.extend_from_slice(&log.hdr.next_seq.to_le_bytes());
    events.iter().zip(keep).filter(|(_, keep)| *keep).for_each(|(event, _)| encode_event(event, &mut out));
    (out, kept)
}
pub(crate) fn sift_rs_f2b_fast_flip_fill_plan(
    mlen: u64,
    hlen: u64,
    spans: &[CF2bFlipSpan],
    cur_io: &mut i32,
    off: u64,
    len: u64,
    ops_out: &mut [FlipFillOpC],
    nops_out: &mut u32,
    bad_off_out: &mut u64,
) -> bool {
    let max_ops = ops_out.len() as u32;

    let sp_sl = spans;
    let tuples: Vec<(u64, u64, u64)> = sp_sl.iter().map(|s| (s.dst, s.src, s.len)).collect();
    let mut cur = (*cur_io).max(0) as usize;
    match fast_flip_plan_fill(mlen, hlen, &tuples, &mut cur, off, len) {
        Ok(ops) => {
            if ops.len() > max_ops as usize {
                *bad_off_out = off;
                return false;
            }
            {
                let dst = &mut *ops_out;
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
            *bad_off_out = bad;
            false
        }
    }
}
const _: () = assert!(size_of::<CSiftP1ScopeCol>() == 312);
