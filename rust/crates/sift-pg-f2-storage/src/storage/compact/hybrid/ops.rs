/// C-ABI mirror of `SiftChunkRef` (16 bytes).
use crate::f2::storage::abi::base::{CColIn, CDictEnc, CGranuleDesc, CPartDict, CRowVer, SIFT_CELL_F8, SIFT_CELL_INT};
use crate::f2::storage::abi::structs::CSiftHybridOutGran;
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::guard::opt_slice;
use core::ffi::c_int;
use core::mem::MaybeUninit;
pub use sift_abi::ffi::CSiftTimeStride;
use sift_f2_compact::hybrid::HybClassItem;
use sift_f2_compact::hybrid_ops::{
    EmitDirLayout, EmitGranSummary, HybFillChunk, SIFT_KEY_BYTES_MAX, choose_subrange_splits, classify_granule_xids,
    compute_emit_dir_layout, compute_time_strides, compute_zone_f8, compute_zone_int, hybrid_parts_disjoint,
    match_interleave_rew_lineage, pack_str_dict_flat, plan_hyb_fill_chunks,
};
pub use sift_pg_table::types::CSiftZone;
const _: () = assert!(core::mem::size_of::<CSiftTimeStride>() == 16);
pub(crate) fn sift_rs_hyb_choose_splits(
    nkey_cols: u8,
    lead_kind: u8,
    key_bytes: u8,
    grans: &[CSiftHybridOutGran],
    cuts: &mut [u32],
) -> usize {
    let lens: Vec<u32> = grans.iter().map(|g| g.gd.data_len).collect();
    let los: Vec<[u8; SIFT_KEY_BYTES_MAX]> = grans.iter().map(|g| g.key_lo).collect();
    let his: Vec<[u8; SIFT_KEY_BYTES_MAX]> = grans.iter().map(|g| g.key_hi).collect();
    let result = choose_subrange_splits(nkey_cols, lead_kind, key_bytes, &lens, &los, &his, cuts.len());
    cuts[..result.len()].copy_from_slice(&result);
    result.len()
}
pub(crate) fn sift_compact_hybrid_parts_disjoint(inputs: &crate::storage::compact::job::Inputs<'_>) -> bool {
    let flags: Vec<_> = inputs.descs().map(|d| d.flags).collect();
    let los: Vec<_> = inputs.descs().map(|d| d.key_lo).collect();
    let his: Vec<_> = inputs.descs().map(|d| d.key_hi).collect();
    hybrid_parts_disjoint(&flags, &los, &his)
}

pub(crate) fn sift_rs_hyb_fill_plan(dir: &[CGranuleDesc], at: &mut u32, off: u64, n: u64) -> (bool, Vec<HybFillChunk>) {
    let offs: Vec<u64> = dir.iter().map(|d| d.data_off).collect();
    let lens: Vec<u32> = dir.iter().map(|d| d.data_len).collect();
    plan_hyb_fill_chunks(&offs, &lens, at, off, n)
}
pub(crate) fn sift_rs_hyb_match_rew_lineage(
    items: &[HybClassItem],

    epoch_id: i64,
    key_bytes: u8,
    out: &mut [CSiftHybridOutGran],

    aborted_dropped: u64,
    cross_granule: bool,
) -> Result<(), sift_host::SiftError> {
    let is_pass: Vec<bool> = out.iter().map(|o| o.is_pass).collect();
    let nrows: Vec<u32> = out.iter().map(|o| u32::from(o.gd.nrows)).collect();
    let matched =
        match_interleave_rew_lineage(items, epoch_id, key_bytes, &is_pass, &nrows, aborted_dropped, cross_granule);
    for (gi, src_part, src_g) in matched {
        let og = &mut out[gi as usize];
        og.has_lineage_src = true;
        og.src_part = src_part;
        og.src_g = src_g;
    }
    Ok(())
}
pub(crate) fn sift_rs_hyb_classify_xids(
    xs: &[u32],
    cs: &[u32],
    out: &mut CSiftHybridOutGran,
) -> Result<sift_f2_compact::hybrid_ops::GranuleXidSummary, sift_host::SiftError> {
    let summary = classify_granule_xids(xs, cs);
    if !summary.all_frozen && !summary.single_xact {
        let versions: Vec<_> = xs.iter().zip(cs).map(|(&xmin, &cmin)| CRowVer { xmin, cmin }).collect();
        out.vers = sift_pg_base::pg::mem::alloc_slice_current(&versions)?.cast();
    }
    Ok(summary)
}
pub(crate) unsafe fn sift_rs_hyb_encode_zones_and_strides(
    gcols: &[CColIn],
    cnt: c_int,
    chunk_encs: &[u16],
    scols: &[u16],
    time_col: c_int,
    out: &mut CSiftHybridOutGran,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ncols = gcols.len();
        let nrows = cnt.max(0) as usize;
        let (cols, encs) = (gcols, chunk_encs);
        let mut zones = vec![CSiftZone::default(); ncols.max(1)];
        for c in 0..ncols {
            let col = &cols[c];
            let nv = if col.group1 > 0 {
                let g = (col.group1 - 1) as usize;
                let eoff = opt_slice(cols[g].eoff, nrows + 1);
                (eoff[nrows] - eoff[0]) as usize
            } else {
                nrows
            };
            let null_mask = if col.isnull.is_null() { None } else { Some(opt_slice(col.isnull.cast::<u8>(), nv)) };
            if col.kind == (SIFT_CELL_INT as i32) {
                let vals = opt_slice(col.i, nv);
                let z = compute_zone_int(vals, null_mask, encs[c]);
                zones[c] = CSiftZone { lo_bits: z.min as u64, hi_bits: z.max as u64, nnull: z.nnull, flags: z.flags };
            } else if col.kind == (SIFT_CELL_F8 as i32) {
                let vals = opt_slice(col.f, nv);
                let z = compute_zone_f8(vals, null_mask, encs[c]);
                zones[c] =
                    CSiftZone { lo_bits: z.fmin.to_bits(), hi_bits: z.fmax.to_bits(), nnull: z.nnull, flags: z.flags };
            } else {
                let mut z = compute_zone_int(&[], None, encs[c]);
                if let Some(m) = null_mask {
                    z.nnull = m.iter().filter(|&&b| b != 0).count() as u32;
                }
                zones[c] = CSiftZone { lo_bits: 0, hi_bits: 0, nnull: z.nnull, flags: z.flags };
            }
        }
        let mut broken = false;
        for &sc in scols {
            let idx = sc as usize;
            if idx >= ncols {
                continue;
            }
            let col = &cols[idx];
            if !col.tag.is_null() {
                if opt_slice(col.tag, nrows).iter().any(|&t| t != 0) {
                    broken = true;
                    break;
                }
            }
            if col.kind == (SIFT_CELL_F8 as i32) && !col.f.is_null() {
                let fs = opt_slice(col.f, nrows);
                let ns = if col.isnull.is_null() { None } else { Some(opt_slice(col.isnull.cast::<u8>(), nrows)) };
                if (0..nrows).any(|r| ns.is_none_or(|m| m[r] == 0) && fs[r].is_nan()) {
                    broken = true;
                    break;
                }
            }
        }
        out.zones = sift_pg_base::pg::mem::alloc_slice_current(&zones)?.cast();
        out.km_broken = broken;
        if time_col > 0 {
            let tc = &cols[(time_col - 1) as usize];
            let vals = opt_slice(tc.i, nrows);
            let ns = if tc.isnull.is_null() { None } else { Some(opt_slice(tc.isnull.cast::<u8>(), nrows)) };
            let ts: Vec<CSiftTimeStride> = compute_time_strides(vals, ns)
                .into_iter()
                .map(|(time_min, time_max)| CSiftTimeStride { time_min, time_max })
                .collect();
            out.tstrides = pg_dup_slice(&ts)?.map_or(core::ptr::null_mut(), |data| data.into_raw().cast());
            out.ntstrides = ts.len() as u32;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_hyb_pack_str_dict_flat(
    d: &CDictEnc,
    dict: &mut CPartDict,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = d.n as usize;
        let (ptrs, lens) = (opt_slice(d.p, n), opt_slice(d.len, n));
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            entries.push(opt_slice(ptrs[i].cast::<u8>(), lens[i] as usize));
        }
        let (offs, mut bytes) = pack_str_dict_flat(&entries);
        if bytes.is_empty() {
            bytes.push(0);
        }
        dict.off = sift_pg_base::pg::mem::alloc_slice_current(&offs)?;
        dict.bytes = sift_pg_base::pg::mem::alloc_slice_current(&bytes)?.cast();
        Ok(())
    }
}

pub(crate) fn sift_rs_hyb_emit_dir_layout(
    grans: &[CSiftHybridOutGran],
    inputs: &[super::emit::HybridInput<'_>],
    dir: &mut [MaybeUninit<CGranuleDesc>],
    tix: &mut [MaybeUninit<[u64; 3]>],
    tid_end: &mut [MaybeUninit<u32>],
) -> EmitDirLayout {
    let ing: Vec<_> = inputs.iter().map(|input| input.part.ngranules()).collect();
    let summaries: Vec<EmitGranSummary> = grans
        .iter()
        .map(|g| EmitGranSummary {
            is_pass: g.is_pass,
            src_part: g.src_part,
            src_g: g.src_g,
            data_len: g.gd.data_len,
            nrows: u32::from(g.gd.nrows),
            flags: u32::from(g.gd.flags),
            min_xid: g.gd.min_xid,
            max_xid: g.gd.max_xid,
        })
        .collect();
    let lay = compute_emit_dir_layout(&summaries, &ing);
    for (i, g) in grans.iter().enumerate() {
        let mut gd = g.gd;
        gd.data_off = lay.data_offs[i];
        gd.row_base = lay.row_bases[i];
        dir[i].write(gd);
        tix[i].write(g.tix);
        tid_end[i].write(g.tid_end);
    }
    lay
}
