use super::*;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;

use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::{HostF2Scan, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::CSiftPart;
use sift_pg_f2_storage::storage::abi::base::{CGranuleDesc, CSecDirEntry};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_table::col::api::SiftColSchema;
pub fn sift_f2_prune_preload_zones(
    rel: &HostRel,
    zones: &[CSiftColPrune],
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
) -> Result<Option<Vec<Option<NonNull<SiftZone>>>>, SiftError> {
    unsafe {
        let Some(zs) = zs else { return Ok(None) };
        let (ncols, ng) = (usize::from(part.hdr().ncols), part.hdr().ngranules as usize);
        let leaf_bytes = ng * size_of::<SiftZone>();
        if zones.is_empty() || zs.len != (ncols * leaf_bytes) as u64 || ncols == 0 {
            return Ok(None);
        }
        let mut zbl = vec![None; ncols];
        let mut leaves = vec![false; ncols];
        sift_f2_prune_leaves(zones, &mut leaves);
        for (leaf, &want) in leaves.iter().enumerate() {
            if !want {
                continue;
            }
            let buf = palloc_aligned_in_checked(ptr::null_mut(), leaf_bytes, 8, false)?.cast::<SiftZone>();

            let off = (leaf * leaf_bytes) as u64;
            if crate::common::call_eb(|eb| {
                sift_f2e_pg_part_read_sec(
                    rel.as_ptr(),
                    ptr::from_ref(part).cast(),
                    ptr::from_ref(zs).cast(),
                    off,
                    leaf_bytes as u64,
                    buf.cast(),
                    eb,
                )
            })? {
                zbl[leaf] = NonNull::new(buf);
            }
        }
        Ok(Some(zbl))
    }
}
pub fn sift_f2_prune_exclude_part(
    rel: &HostRel,
    zones: &[CSiftColPrune],
    schema: &SiftColSchema,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
    zone_by_leaf: &[Option<NonNull<SiftZone>>],
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
) -> Result<bool, SiftError> {
    let src = ZoneSrc { rel, pin: None, part: Some(part), section: zs.is_some(), zone_by_leaf };
    any_zone_excludes(&src, schema, zones, g, nrows, exc)
}
crate::scan::pg_safe_fns! {
    pub sift_f2_zones_exclude_part(rel: &HostRel, s: &HostF2Scan, schema: &SiftColSchema, part: &CSiftPart, zs: Option<&CSecDirEntry>, zone_by_leaf: &[Option<NonNull<SiftZone>>], g: u32, nrows: u32, exc: &[CVariantExcSummary],) -> Result<bool, SiftError> => {
    {
        let state = ScanState::of(s);
        sift_f2_prune_exclude_part(
            rel,
            opt_slice(state.zones.get(), state.nzones.get().max(0) as usize),
            schema,
            part,
            zs,
            zone_by_leaf,
            g,
            nrows,
            exc,
        )
    }
    };
}
fn zone_pred_int_bounds(p: &SiftColPred) -> Option<(i64, i64, bool)> {
    if p.op == SIFT_COL_CMP_NOTNULL {
        return Some((0, 0, false));
    }
    if p.nvals != 1 || p.vals.is_null() {
        return None;
    }
    // SAFETY: `p.vals` is non-null with `p.nvals == 1` and holds an integer union payload.
    let vi = unsafe {
        let v0 = &*p.vals;
        if v0.isnull || v0.overflow {
            return None;
        }
        v0.v.i
    };
    match p.op {
        SIFT_COL_CMP_EQ => Some((vi, vi, true)),
        SIFT_COL_CMP_GE => Some((vi, i64::MAX, true)),
        SIFT_COL_CMP_GT => {
            if vi == i64::MAX {
                Some((1, 0, true))
            } else {
                Some((vi + 1, i64::MAX, true))
            }
        }
        SIFT_COL_CMP_LE => Some((i64::MIN, vi, true)),
        SIFT_COL_CMP_LT => {
            if vi == i64::MIN {
                Some((1, 0, true))
            } else {
                Some((i64::MIN, vi - 1, true))
            }
        }
        _ => None,
    }
}
pub fn sift_f2_zones_filter_batch(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &SiftColSchema,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
    zbl: &[Option<NonNull<SiftZone>>],
    gids_sl: &[u32],
    gds: &[CGranuleDesc],
    exc: &[CVariantExcSummary],
) -> Result<Vec<bool>, SiftError> {
    unsafe {
        let state = ScanState::of(s);
        let zones_sl = opt_slice(state.zones.get(), state.nzones.get().max(0) as usize);
        let ng = gids_sl.len() as u32;
        let mut excl_sl = vec![false; gids_sl.len()];
        let cols = schema.cols();
        let src = ZoneSrc { rel, pin: None, part: Some(part), section: zs.is_some(), zone_by_leaf: zbl };
        for base in (0..ng).step_by(64) {
            let cnt = (ng - base).min(64);
            let mut alive = if cnt == 64 { u64::MAX } else { (1u64 << cnt) - 1 };
            if cnt >= 8 {
                for z in zones_sl {
                    if alive == 0 {
                        break;
                    }
                    if z.has_safe_guard || z.range_head > 0 || z.nkids > 0 || z.npreds <= 0 {
                        continue;
                    }
                    for p in opt_slice(z.preds, z.npreds as usize) {
                        if alive == 0 {
                            break;
                        }
                        let leaf = p.col;
                        let Some(&Some(zl)) = zbl.get(leaf as usize) else { continue };
                        let dr = &cols[leaf as usize];
                        if dr.store != SIFT_COLS_INT || def_is_range_lane(cols, leaf as usize) || def_has_kinds(dr) {
                            continue;
                        }
                        let p = &*(p as *const _ as *const SiftColPred);
                        let Some((lo, hi, is_range)) = zone_pred_int_bounds(p) else {
                            continue;
                        };
                        let (mut next_alive, mut bits) = (0u64, alive);
                        while bits != 0 {
                            let j = bits.trailing_zeros();
                            bits &= bits - 1;
                            let g = gids_sl[(base + j) as usize];
                            let zv = &opt_slice(zl.as_ptr(), g as usize + 1)[g as usize];
                            let nrows = gds[(base + j) as usize].nrows as u32;
                            if sift_f2_exc_blocks_pred(&src, dr, p, exc, g, leaf)? {
                                next_alive |= 1u64 << j;
                                continue;
                            }
                            if zv.nnull >= nrows {
                                continue;
                            }
                            if is_range {
                                if !zone_has_int_range(zv) {
                                    if (zv.flags & SIFT_ZONE_NONE) == 0 {
                                        next_alive |= 1u64 << j;
                                    }
                                    continue;
                                }
                                if lo <= hi && (zv.max_bits as i64) >= lo && (zv.min_bits as i64) <= hi {
                                    next_alive |= 1u64 << j;
                                }
                            } else {
                                next_alive |= 1u64 << j;
                            }
                        }
                        alive = next_alive;
                    }
                }
            }
            for j in 0..cnt {
                let idx = (base + j) as usize;
                if (alive & (1u64 << j)) == 0 {
                    excl_sl[idx] = true;
                    continue;
                }
                let g = gids_sl[idx];
                let nrows = gds[(base + j) as usize].nrows as u32;
                for z in zones_sl {
                    if !zone_admits(&src, schema, z, g, nrows, exc, &[])? {
                        excl_sl[idx] = true;
                        break;
                    }
                }
            }
        }
        Ok(excl_sl)
    }
}
pub fn sift_f2_sparse_preload_zones(
    rel: &HostRel,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
    schema: &SiftColSchema,
    preds_sl: &[SiftColPred],
    gids_sl: &[u32],
    pz_sl: &mut [SiftZone],
    hpz_sl: &mut [bool],
) -> Result<(), SiftError> {
    if zs.is_none() {
        return Ok(());
    }
    let src = ZoneSrc { rel, pin: None, part: Some(part), section: true, zone_by_leaf: &[] };
    let np = preds_sl.len();
    let cols_sl = schema.cols();
    for (k, pred) in preds_sl.iter().enumerate() {
        let col = pred.col;
        if cols_sl[col as usize].store == SIFT_COLS_STR {
            continue;
        }
        let prev = preds_sl[..k].iter().position(|p| p.col == col);
        for (i, &g) in gids_sl.iter().enumerate() {
            let dst_idx = i * np + k;
            if let Some(p) = prev {
                let src_idx = i * np + p;
                let h = hpz_sl[src_idx];
                hpz_sl[dst_idx] = h;
                if h {
                    pz_sl[dst_idx] = pz_sl[src_idx];
                }
            } else {
                let mut zv = SiftZone::default();
                if read_zone(&src, col, g, &mut zv)? {
                    pz_sl[dst_idx] = zv;
                    hpz_sl[dst_idx] = true;
                }
            }
        }
    }
    Ok(())
}
