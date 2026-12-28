use super::ctree_flip::CF2bFlipSpan;
use super::host_palloc;
use super::map_cells::{CSiftScopeMapMeasure, CSiftStrCell};
use super::prebuilt_lineage::{CSiftLineageEvent, CSiftLineageLogHdr};
use super::state::alloc_copy_host;
use crate::f2::cube::abi::SiftScopeL1NodeC;
use crate::f2::scope::common::{SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::scope::store::dims::p1::{
    CSiftDimCand, CSiftDimStrItem, CSiftScopeDimDesc, dim_cand_arr_flags, dim_cand_dict,
};
use crate::scope::store::dims::slot_ent::DimColMetaFfi;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::ctree_flip_exec::{
    P1DimCandidate, P1DimColStats, select_p1_dim_candidates,
};
use sift_f2_scope_store::dims_slot_ent_exec::DimColMeta;
use sift_f2_scope_store::hooks_exec::{
    L1NodeShift, LineageEvalRetiredLosslessArgs, MapKeyCount, MapMeasureEntry,
    SIFT_SCOPE_MAP_KEY_BYTES, SIFT_SCOPE_MEAS_CAP, fast_flip_plan_fill, handoff_patch_l1_node,
    handoff_remap_l0_slices_bytes, lineage_check_has_folded, lineage_eval_retired_lossless,
    lineage_prune_keep_mask, map_key_try_append, rank_and_finalize_map_measures, validate_map_key,
};
use sift_host::SiftError;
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
pub(crate) struct SiftRsF2bMmRankFinalizeArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) items_m: &'a0 [CSiftScopeMapMeasure],
    pub(crate) items_cnt: &'a1 [u64],
    pub(crate) pre_inexact: &'a2 [u16],
    pub(crate) base_nmeas: u16,
    pub(crate) allow_spare: bool,
    pub(crate) leaf_has_cut: &'a3 [bool],
    pub(crate) leaf_cuts: &'a4 [[f64; 2]],
    pub(crate) out_entries: *mut CSiftScopeMapMeasure,
    pub(crate) out_n: &'a5 mut u16,
    pub(crate) out_built_n: &'a6 mut u16,
}
pub(crate) unsafe fn sift_rs_f2b_mm_rank_finalize(
    SiftRsF2bMmRankFinalizeArgs {
        items_m,
        items_cnt,
        pre_inexact,
        base_nmeas,
        allow_spare,
        leaf_has_cut,
        leaf_cuts,
        out_entries,
        out_n,
        out_built_n,
    }: SiftRsF2bMmRankFinalizeArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let (ms, cnts, pre, hcut, cuts) =
            (items_m, items_cnt, pre_inexact, leaf_has_cut, leaf_cuts);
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
        let dst = opt_slice_mut(out_entries, SIFT_SCOPE_MEAS_CAP);
        for (i, e) in entries.iter().enumerate() {
            dst[i] = map_entry_to_c(*e);
        }
        *out_n = entries.len() as u16;
        *out_built_n = built_n;
    }
}
pub(crate) unsafe fn sift_rs_f2b_mm_raw_add_granule(
    keys: *mut [u8; SIFT_SCOPE_MAP_KEY_BYTES],
    lens: *mut u32,
    cnts: *mut u64,
    n_io: &mut u32,
    cells: &[CSiftStrCell],
) -> bool {
    unsafe {
        let (ks, ls, cs, cell_sl) = (
            opt_slice_mut(keys, SIFT_SCOPE_MEAS_CAP),
            opt_slice_mut(lens, SIFT_SCOPE_MEAS_CAP),
            opt_slice_mut(cnts, SIFT_SCOPE_MEAS_CAP),
            cells,
        );
        let mut n = *n_io as usize;
        for cell in cell_sl {
            if cell.isnull {
                return false;
            }
            let s = opt_slice(cell.p.cast::<u8>(), cell.len as usize);
            if let Some(pos) = (0..n).find(|&i| ls[i] as usize == s.len() && &ks[i][..s.len()] == s)
            {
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
pub(crate) unsafe fn sift_rs_f2b_mm_key_append(
    entries: *mut CSiftScopeMapMeasure,
    n_io: &mut u16,
    slot_cuts: *mut [f64; 2],
    rep: *const CSiftScopeMapMeasure,
    key_ptr: &[u8],

    allow_append: bool,
) -> bool {
    let (ent_sl, n_cur, cuts_sl, rep_val, kb) = unsafe {
        let nc = usize::from(*n_io).min(SIFT_SCOPE_MEAS_CAP);
        (
            opt_slice_mut(entries, SIFT_SCOPE_MEAS_CAP),
            nc,
            opt_slice_mut(slot_cuts, SIFT_SCOPE_MEAS_CAP),
            c_to_map_entry(*rep),
            key_ptr,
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
        *n_io = vec.len() as u16;
    }
    ok
}
pub(crate) fn sift_rs_f2b_handoff_patch_l1_node(
    node: &mut SiftScopeL1NodeC,
    blk: &mut [u8],
    orig_slen: u32,
    orig_ref_len: u32,
    at: u64,
    hi_out: &mut u32,
    is64_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (nd, blk_sl) = (&mut *node, blk);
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
    let (hi, is64) =
        handoff_patch_l1_node(&mut sh, blk_sl, orig_slen, orig_ref_len, at).map_err(|what| {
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
    *hi_out = hi;
    *is64_out = is64;
    Ok(())
}
pub(crate) fn sift_rs_f2b_handoff_remap_l0_slices(entries: &mut [u8], remap: &[u32]) {
    let (ent_sl, rm_sl) = (entries, remap);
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
        unsafe {
            sift_pg_base::guard::write_slice(buf, s.as_ref());
            *buf.add(s.len()) = 0;
        }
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
pub(crate) struct SiftRsF2bDimsFromP1SelectArgs<'a0, 'a1> {
    pub(crate) cols: *const DimColMetaFfi,
    pub(crate) p1_cols: *const CSiftP1ScopeCol,
    pub(crate) non_null: *const u64,
    pub(crate) ncols: u32,
    pub(crate) total_rows: u64,
    pub(crate) member_leaf: i32,
    pub(crate) time_leaf: i32,
    pub(crate) excl_leaf: i32,
    pub(crate) out_cands: *mut CSiftDimCand,
    pub(crate) out_n: &'a0 mut u32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2b_dims_from_p1_select(
    SiftRsF2bDimsFromP1SelectArgs {
        cols,
        p1_cols,
        non_null,
        ncols,
        total_rows,
        member_leaf,
        time_leaf,
        excl_leaf,
        out_cands,
        out_n,
        err,
    }: SiftRsF2bDimsFromP1SelectArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let nc = ncols as usize;
            let (col_sl, p1_sl, nn_sl) = (
                opt_slice(cols, nc),
                opt_slice(p1_cols, nc),
                opt_slice(non_null, nc),
            );
            let meta_vec: Vec<DimColMeta> = col_sl.iter().copied().map(ffi_to_dim_col).collect();
            let mut p1_vec = Vec::with_capacity(nc);
            for i in 0..nc {
                let sc = &p1_sl[i];
                let dn = sc.dict_n as usize;
                let mut dict_vals = Vec::with_capacity(dn);
                if dn > 0
                    && !sc.dict_str.is_null()
                    && !sc.dict_len.is_null()
                    && !sc.dict_freq.is_null()
                {
                    let (strs, lens, freqs) = (
                        opt_slice(sc.dict_str, dn),
                        opt_slice(sc.dict_len, dn),
                        opt_slice(sc.dict_freq, dn),
                    );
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
            let cands = select_p1_dim_candidates(
                &meta_vec,
                &p1_vec,
                total_rows,
                member_leaf,
                time_leaf,
                excl_leaf,
            );
            let dst = opt_slice_mut(out_cands, 16);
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
            *out_n = cands.len() as u32;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(crate) unsafe fn sift_rs_f2b_lineage_eval_folded(
    retired: &[u64],

    events: &[CSiftLineageEvent],

    flag_mask: u32,
    count_rows: bool,
    rows_out: *mut u64,
) -> bool {
    unsafe {
        let (ret_sl, ev_sl) = (retired, events);
        let mut flags = Vec::with_capacity(ev_sl.len());
        let mut old_vecs: Vec<Vec<u64>> = Vec::with_capacity(ev_sl.len());
        let mut frows = Vec::with_capacity(ev_sl.len());
        for ev in ev_sl {
            flags.push(ev.hdr.flags);
            frows.push(u64::from(ev.hdr.nfolded_del) + u64::from(ev.hdr.nfolded_upd));
            let ops = opt_slice(ev.old_parts, usize::from(ev.hdr.nold));
            old_vecs.push(ops.iter().map(|p| p.part_gen).collect());
        }
        let old_refs: Vec<&[u64]> = old_vecs.iter().map(Vec::as_slice).collect();
        let (found, rows) =
            lineage_check_has_folded(ret_sl, &flags, &old_refs, &frows, flag_mask, count_rows);
        if !rows_out.is_null() {
            *rows_out += rows;
        }
        found
    }
}
pub(crate) struct SiftRsF2bLineageEvalLosslessArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) retired: &'a0 [u64],
    pub(crate) added: &'a1 [u64],
    pub(crate) xform_flags: &'a2 [u32],
    pub(crate) xform_src_offs: &'a3 [u32],
    pub(crate) xform_src_lens: &'a4 [u32],
    pub(crate) xform_srcs: &'a5 [u64],
    pub(crate) xform_bad_mask: u32,
    pub(crate) legacy_events: &'a6 [CSiftLineageEvent],
    pub(crate) legacy_bad_mask: u32,
}
pub(crate) unsafe fn sift_rs_f2b_lineage_eval_lossless(
    SiftRsF2bLineageEvalLosslessArgs {
        retired,
        added,
        xform_flags,
        xform_src_offs,
        xform_src_lens,
        xform_srcs,
        xform_bad_mask,
        legacy_events,
        legacy_bad_mask,
    }: SiftRsF2bLineageEvalLosslessArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let (ret_sl, add_sl, xf_fl, xf_off, xf_len, xf_sr, leg_sl) = (
            retired,
            added,
            xform_flags,
            xform_src_offs,
            xform_src_lens,
            xform_srcs,
            legacy_events,
        );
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
            let ops = opt_slice(ev.old_parts, usize::from(ev.hdr.nold));
            let nps = opt_slice(ev.new_parts, usize::from(ev.hdr.nnew));
            leg_old_v.push(ops.iter().map(|p| p.part_gen).collect());
            leg_new_v.push(nps.iter().map(|p| p.part_gen).collect());
        }
        let leg_old_r: Vec<&[u64]> = leg_old_v.iter().map(Vec::as_slice).collect();
        let leg_new_r: Vec<&[u64]> = leg_new_v.iter().map(Vec::as_slice).collect();
        lineage_eval_retired_lossless(LineageEvalRetiredLosslessArgs {
            retired: ret_sl,
            added: add_sl,
            xform_flags: xf_fl,
            xform_srcs: &xf_slices,
            xform_bad_mask,
            legacy_flags: &leg_fl,
            legacy_olds: &leg_old_r,
            legacy_news: &leg_new_r,
            legacy_bad_mask,
        })
    }
}
pub(crate) struct SiftRsF2bLineagePruneEncodeArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) named: &'a0 [u64],
    pub(crate) hdr: &'a1 CSiftLineageLogHdr,
    pub(crate) events: *const CSiftLineageEvent,
    pub(crate) nev: u32,
    pub(crate) buf_out: &'a2 mut *mut u8,
    pub(crate) len_out: &'a3 mut u32,
    pub(crate) kept_out: &'a4 mut u32,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2b_lineage_prune_encode(
    SiftRsF2bLineagePruneEncodeArgs {
        named,
        hdr,
        events,
        nev,
        buf_out,
        len_out,
        kept_out,
        err,
    }: SiftRsF2bLineagePruneEncodeArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let (named_sl, log_hdr, ev_sl) = (named, *hdr, opt_slice(events, nev as usize));
            let mut old_v: Vec<Vec<u64>> = Vec::with_capacity(ev_sl.len());
            let mut new_v: Vec<Vec<u64>> = Vec::with_capacity(ev_sl.len());
            for ev in ev_sl {
                let ops = opt_slice(ev.old_parts, usize::from(ev.hdr.nold));
                let nps = opt_slice(ev.new_parts, usize::from(ev.hdr.nnew));
                old_v.push(ops.iter().map(|p| p.part_gen).collect());
                new_v.push(nps.iter().map(|p| p.part_gen).collect());
            }
            let old_r: Vec<&[u64]> = old_v.iter().map(Vec::as_slice).collect();
            let new_r: Vec<&[u64]> = new_v.iter().map(Vec::as_slice).collect();
            let (keep, kept) = lineage_prune_keep_mask(named_sl, &old_r, &new_r);
            *kept_out = kept as u32;
            if kept == ev_sl.len() || kept == 0 {
                *buf_out = ptr::null_mut();
                *len_out = 0;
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
                out.extend_from_slice(&h.base_manifest_version.to_le_bytes());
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
                        out.extend_from_slice(opt_slice(ptr_u8, nbytes));
                    }
                }
            }
            let ptr_out = alloc_copy_host(&out)?;
            *buf_out = ptr_out;
            *len_out = out.len() as u32;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(crate) struct SiftRsF2bFastFlipFillPlanArgs<'a0, 'a1, 'a2> {
    pub(crate) mlen: u64,
    pub(crate) hlen: u64,
    pub(crate) spans: *const CF2bFlipSpan,
    pub(crate) nspans: u32,
    pub(crate) cur_io: &'a0 mut i32,
    pub(crate) off: u64,
    pub(crate) len: u64,
    pub(crate) ops_out: *mut FlipFillOpC,
    pub(crate) max_ops: u32,
    pub(crate) nops_out: &'a1 mut u32,
    pub(crate) bad_off_out: &'a2 mut u64,
}
pub(crate) unsafe fn sift_rs_f2b_fast_flip_fill_plan(
    SiftRsF2bFastFlipFillPlanArgs {
        mlen,
        hlen,
        spans,
        nspans,
        cur_io,
        off,
        len,
        ops_out,
        max_ops,
        nops_out,
        bad_off_out,
    }: SiftRsF2bFastFlipFillPlanArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let sp_sl = opt_slice(spans, nspans as usize);
        let tuples: Vec<(u64, u64, u64)> = sp_sl.iter().map(|s| (s.dst, s.src, s.len)).collect();
        let mut cur = (*cur_io).max(0) as usize;
        match fast_flip_plan_fill(mlen, hlen, &tuples, &mut cur, off, len) {
            Ok(ops) => {
                if ops.len() > max_ops as usize {
                    *bad_off_out = off;
                    return false;
                }
                {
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
                *bad_off_out = bad;
                false
            }
        }
    }
}
const _: () = assert!(size_of::<CSiftP1ScopeCol>() == 312);
