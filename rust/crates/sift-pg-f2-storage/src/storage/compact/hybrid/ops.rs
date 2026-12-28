/// C-ABI mirror of `SiftChunkRef` (16 bytes).
pub use crate::abi::sift_types::SiftChunkRef as CSiftChunkRef;
use crate::f2::storage::abi::base::{
    CColIn, CDictEnc, CGranuleDesc, CRowVer, SIFT_CELL_F8, SIFT_CELL_INT, pg_alloc,
};
use crate::f2::storage::abi::structs::{CSiftHybClassItem, CSiftHybridOutGran, CSiftPartDesc};
use crate::f2::storage::common::{invalid_err, oom_err};
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_char, c_int};
use core::ptr;
pub use sift_abi::ffi::CSiftTimeStride;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid_ops::{
    EmitGranSummary, HybLineageItem, SIFT_KEY_BYTES_MAX, choose_subrange_splits,
    classify_granule_xids, compute_emit_dir_layout, compute_time_strides, compute_zone_f8,
    compute_zone_int, hybrid_parts_disjoint, match_interleave_rew_lineage, pack_str_dict_flat,
    plan_hyb_fill_chunks,
};
pub use sift_pg_table::types::CSiftZone;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybFillStep {
    pub gran_idx: u32,
    pub _pad: u32,
    pub out_off: usize,
    pub in_rec_off: usize,
    pub copy_len: usize,
    pub zero_len: usize,
}
/// C-ABI mirror of `SiftDerivedListHdr` (prefix + full 64 bytes? Wait — check via opaque bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybXidOut {
    pub all_frozen: bool,
    pub single_xact: bool,
    pub _pad: [u8; 2],
    pub lo_xid: u32,
    pub hi_xid: u32,
    pub single_cmin: u32,
}
const _: () = assert!(core::mem::size_of::<CSiftTimeStride>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftChunkRef>() == 16);
pub(crate) unsafe fn sift_rs_hyb_choose_splits(
    nkey_cols: u8,
    lead_kind: u8,
    key_bytes: u8,
    grans: &[CSiftHybridOutGran],

    cuts_out: *mut u32,
    max_cuts: c_int,
    ncuts_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gs = grans;
        let lens: Vec<u32> = gs.iter().map(|g| g.gd.data_len).collect();
        let los: Vec<[u8; SIFT_KEY_BYTES_MAX]> = gs.iter().map(|g| g.key_lo).collect();
        let his: Vec<[u8; SIFT_KEY_BYTES_MAX]> = gs.iter().map(|g| g.key_hi).collect();
        let cuts = choose_subrange_splits(
            nkey_cols,
            lead_kind,
            key_bytes,
            &lens,
            &los,
            &his,
            max_cuts.max(0) as usize,
        );
        let dst = opt_slice_mut(cuts_out, max_cuts.max(0) as usize);
        let n = cuts.len().min(dst.len());
        dst[..n].copy_from_slice(&cuts[..n]);
        *ncuts_out = n as i32;
        Ok(())
    }
}
pub unsafe fn sift_compact_hybrid_parts_disjoint(
    at: *const *const CSiftPartDesc,
    ngens: c_int,
) -> bool {
    unsafe {
        let n = ngens.max(0) as usize;
        if n <= 1 || at.is_null() {
            return true;
        }
        let ptrs = opt_slice(at, n);
        let mut flags = Vec::with_capacity(n);
        let mut los = Vec::with_capacity(n);
        let mut his = Vec::with_capacity(n);
        for &p in ptrs {
            if p.is_null() {
                return false;
            }
            let d = &*p;
            flags.push(d.flags);
            los.push(d.key_lo);
            his.push(d.key_hi);
        }
        hybrid_parts_disjoint(&flags, &los, &his)
    }
}
pub(crate) struct SiftRsHybFillPlanArgs<'a0, 'a1> {
    pub(crate) dir: *const CGranuleDesc,
    pub(crate) ng: u32,
    pub(crate) cur_at_inout: *mut u32,
    pub(crate) off: u64,
    pub(crate) n: u64,
    pub(crate) reset_out: *mut bool,
    pub(crate) steps_out: &'a0 mut *mut CHybFillStep,
    pub(crate) nsteps_out: &'a1 mut u32,
}
pub(crate) unsafe fn sift_rs_hyb_fill_plan(
    SiftRsHybFillPlanArgs {
        dir,
        ng,
        cur_at_inout,
        off,
        n,
        reset_out,
        steps_out,
        nsteps_out,
    }: SiftRsHybFillPlanArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if cur_at_inout.is_null() || reset_out.is_null() {
            return Err(invalid_err("null hyb_fill_plan arg"));
        }
        let ds = opt_slice(dir, ng as usize);
        let offs: Vec<u64> = ds.iter().map(|d| d.data_off).collect();
        let lens: Vec<u32> = ds.iter().map(|d| d.data_len).collect();
        let mut at = *cur_at_inout;
        let (reset, steps) = plan_hyb_fill_chunks(&offs, &lens, &mut at, off, n);
        let c_steps: Vec<CHybFillStep> = steps
            .into_iter()
            .map(|s| CHybFillStep {
                gran_idx: s.gran_idx,
                _pad: 0,
                out_off: s.out_off,
                in_rec_off: s.in_rec_off,
                copy_len: s.copy_len,
                zero_len: s.zero_len,
            })
            .collect();
        *cur_at_inout = at;
        *reset_out = reset;
        *steps_out = pg_dup_slice(&c_steps)?;
        *nsteps_out = c_steps.len() as u32;
        Ok(())
    }
}
pub(crate) fn sift_rs_hyb_match_rew_lineage(
    items: &[CSiftHybClassItem],

    epoch_id: i64,
    key_bytes: u8,
    out: &mut [CSiftHybridOutGran],

    aborted_dropped: u64,
    cross_granule: bool,
) -> Result<(), sift_host::SiftError> {
    let (c_items, outs) = (items, out);
    let mut li = Vec::with_capacity(c_items.len());
    for it in c_items {
        li.push(HybLineageItem {
            p: it.p,
            g: it.g,
            rewrite: it.rewrite,
            epoch_ok: it.epoch_ok,
            rows_in_epoch: it.rows_in_epoch,
            live_rows: it.live_rows,
            epoch_id: it.epoch_id,
            lo: it.lo,
            hi: it.hi,
        });
    }
    let is_pass: Vec<bool> = outs.iter().map(|o| o.is_pass).collect();
    let nrows: Vec<u32> = outs.iter().map(|o| u32::from(o.gd.nrows)).collect();
    let matched = match_interleave_rew_lineage(
        &li,
        epoch_id,
        key_bytes,
        &is_pass,
        &nrows,
        aborted_dropped,
        cross_granule,
    );
    for (gi, src_part, src_g) in matched {
        let og = &mut outs[gi as usize];
        og.has_lineage_src = true;
        og.src_part = src_part;
        og.src_g = src_g;
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_hyb_classify_xids(
    xmin: *const u32,
    cmin: *const u32,
    cnt: c_int,
    out: *mut CHybXidOut,
    vers_out: *mut *mut CRowVer,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out.is_null() {
            return Err(invalid_err("null xid out"));
        }
        let n = cnt.max(0) as usize;
        let (xs, cs) = (opt_slice(xmin, n), opt_slice(cmin, n));
        let s = classify_granule_xids(xs, cs);
        *out = CHybXidOut {
            all_frozen: s.all_frozen,
            single_xact: s.single_xact,
            _pad: [0; 2],
            lo_xid: s.lo_xid,
            hi_xid: s.hi_xid,
            single_cmin: s.single_cmin,
        };
        if !vers_out.is_null() {
            if !s.all_frozen && !s.single_xact && n > 0 {
                let vers: Vec<CRowVer> = (0..n)
                    .map(|r| CRowVer {
                        xmin: xs[r],
                        cmin: cs[r],
                    })
                    .collect();
                *vers_out = pg_dup_slice(&vers)?;
            } else {
                *vers_out = ptr::null_mut();
            }
        }
        Ok(())
    }
}
pub(crate) struct SiftRsHybEncodeZonesAndStridesArgs<'a0, 'a1> {
    pub(crate) gcols: &'a0 [CColIn],
    pub(crate) nc: c_int,
    pub(crate) cnt: c_int,
    pub(crate) chunk_encs: &'a1 [u16],
    pub(crate) sort_cols: *const u16,
    pub(crate) nsort_km: c_int,
    pub(crate) time_col: c_int,
    pub(crate) zones_out: *mut *mut CSiftZone,
    pub(crate) km_broken_out: *mut bool,
    pub(crate) tstrides_out: *mut *mut CSiftTimeStride,
    pub(crate) ntstrides_out: *mut u32,
}
pub(crate) unsafe fn sift_rs_hyb_encode_zones_and_strides(
    SiftRsHybEncodeZonesAndStridesArgs {
        gcols,
        nc,
        cnt,
        chunk_encs,
        sort_cols,
        nsort_km,
        time_col,
        zones_out,
        km_broken_out,
        tstrides_out,
        ntstrides_out,
    }: SiftRsHybEncodeZonesAndStridesArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if zones_out.is_null() || km_broken_out.is_null() {
            return Err(invalid_err("null zones/km_broken out"));
        }
        let ncols = nc.max(0) as usize;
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
            let null_mask = if col.isnull.is_null() {
                None
            } else {
                Some(opt_slice(col.isnull.cast::<u8>(), nv))
            };
            if col.kind == (SIFT_CELL_INT as i32) {
                let vals = opt_slice(col.i, nv);
                let z = compute_zone_int(vals, null_mask, encs[c]);
                zones[c] = CSiftZone {
                    lo_bits: z.min as u64,
                    hi_bits: z.max as u64,
                    nnull: z.nnull,
                    flags: z.flags,
                };
            } else if col.kind == (SIFT_CELL_F8 as i32) {
                let vals = opt_slice(col.f, nv);
                let z = compute_zone_f8(vals, null_mask, encs[c]);
                zones[c] = CSiftZone {
                    lo_bits: z.fmin.to_bits(),
                    hi_bits: z.fmax.to_bits(),
                    nnull: z.nnull,
                    flags: z.flags,
                };
            } else {
                let mut z = compute_zone_int(&[], None, encs[c]);
                if let Some(m) = null_mask {
                    z.nnull = m.iter().filter(|&&b| b != 0).count() as u32;
                }
                zones[c] = CSiftZone {
                    lo_bits: 0,
                    hi_bits: 0,
                    nnull: z.nnull,
                    flags: z.flags,
                };
            }
        }
        let nsk = nsort_km.max(0) as usize;
        let scols = opt_slice(sort_cols, nsk);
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
                let ns = if col.isnull.is_null() {
                    None
                } else {
                    Some(opt_slice(col.isnull.cast::<u8>(), nrows))
                };
                if (0..nrows).any(|r| ns.is_none_or(|m| m[r] == 0) && fs[r].is_nan()) {
                    broken = true;
                    break;
                }
            }
        }
        *zones_out = pg_dup_slice(&zones)?;
        *km_broken_out = broken;
        if time_col > 0 && !tstrides_out.is_null() && !ntstrides_out.is_null() {
            let tc = &cols[(time_col - 1) as usize];
            let vals = opt_slice(tc.i, nrows);
            let ns = if tc.isnull.is_null() {
                None
            } else {
                Some(opt_slice(tc.isnull.cast::<u8>(), nrows))
            };
            let ts: Vec<CSiftTimeStride> = compute_time_strides(vals, ns)
                .into_iter()
                .map(|(time_min, time_max)| CSiftTimeStride { time_min, time_max })
                .collect();
            *tstrides_out = pg_dup_slice(&ts)?;
            *ntstrides_out = ts.len() as u32;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_hyb_pack_str_dict_flat(
    enc: *const CDictEnc,
    off_out: *mut *mut u32,
    bytes_out: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if enc.is_null() || off_out.is_null() || bytes_out.is_null() {
            return Err(invalid_err("null pack_str_dict_flat arg"));
        }
        let d = &*enc;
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
        let o_ptr = pg_dup_slice(&offs)?;
        let b_ptr = pg_alloc(ptr::null_mut(), bytes.len(), false);
        if b_ptr.is_null() {
            return Err(oom_err());
        }
        sift_pg_base::guard::write_slice(b_ptr, bytes.as_ref());
        *off_out = o_ptr;
        *bytes_out = b_ptr.cast();
        Ok(())
    }
}
pub(crate) struct SiftRsHybEmitDirLayoutArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) in_ngranules: *const u32,
    pub(crate) ngens: c_int,
    pub(crate) dir_out: *mut CGranuleDesc,
    pub(crate) tix_out: *mut [u64; 3],
    pub(crate) tid_end_out: *mut u32,
    pub(crate) gtotal_out: &'a0 mut u64,
    pub(crate) nrows_out: &'a1 mut u64,
    pub(crate) pmin_out: &'a2 mut u64,
    pub(crate) pmax_out: &'a3 mut u64,
    pub(crate) unfrozen_out: &'a4 mut bool,
    pub(crate) all_concat_out: &'a5 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_hyb_emit_dir_layout(
    SiftRsHybEmitDirLayoutArgs {
        grans,
        ng,
        in_ngranules,
        ngens,
        dir_out,
        tix_out,
        tid_end_out,
        gtotal_out,
        nrows_out,
        pmin_out,
        pmax_out,
        unfrozen_out,
        all_concat_out,
        err,
    }: SiftRsHybEmitDirLayoutArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let n = ng as usize;
            let (gs, ing) = (
                opt_slice(grans, n),
                opt_slice(in_ngranules, ngens.max(0) as usize),
            );
            let summaries: Vec<EmitGranSummary> = gs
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
            let lay = compute_emit_dir_layout(&summaries, ing);
            let (d_dst, t_dst, e_dst) = (
                opt_slice_mut(dir_out, n),
                opt_slice_mut(tix_out, n),
                opt_slice_mut(tid_end_out, n),
            );
            for i in 0..n {
                let mut gd = gs[i].gd;
                gd.data_off = lay.data_offs[i];
                gd.row_base = lay.row_bases[i];
                d_dst[i] = gd;
                t_dst[i] = gs[i].tix;
                e_dst[i] = gs[i].tid_end;
            }
            *gtotal_out = lay.gtotal;
            *nrows_out = lay.nrows;
            *pmin_out = lay.pmin;
            *pmax_out = lay.pmax;
            *unfrozen_out = lay.unfrozen;
            *all_concat_out = lay.all_concat;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
