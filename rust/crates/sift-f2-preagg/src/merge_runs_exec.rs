#![forbid(unsafe_code)]

//! Safe granule relink-run planner backing `sift_merge_build_gran_runs`
//! in `src/col/f2/preagg/merge_runs.c`.

use sift_host::SiftError;

use crate::merge_plan::{
    eval_merge_run_rewrite, is_gran_dv_clean, validate_relink_runs_contiguous,
};

pub const SIFT_CLNG_GRAN_EXACT: u32 = 1 << 0;
pub const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1 << 1;
pub const SIFT_CLNG_GRAN_FOLDED: u32 = 1 << 2;
pub const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1 << 3;

pub const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1 << 4;
pub const SIFT_DERIVED_BASE_DICT_REF: u32 = 1 << 3;
pub const SIFT_DERIVED_SRC_PATCHED: u32 = 1 << 5;
pub const SIFT_DERIVED_UNSETTLED_DV: u32 = 1 << 6;
pub const SIFT_DERIVED_BATCH_CD: u32 = 1 << 12;

pub const SIFT_MLU_CLEAN: i32 = 0;
pub const SIFT_MLU_ROUTE_ONLY: i32 = 1;
pub const SIFT_MLU_DIRTY: i32 = 2;
pub const SIFT_MLU_UNUSABLE: i32 = 3;

/// Compact source metadata (`SiftCompactLineageSrc` fields needed for run planning).
#[derive(Copy, Clone, Debug, Default)]
pub struct LineageSrcMeta {
    pub src_gen: u64,
    pub dv_gen: u64,
    pub ndead: u32,
    pub ngranules: u32,
}

/// Compact per-granule lineage entry (`SiftCompactLineageGran`).
#[derive(Copy, Clone, Debug, Default)]
pub struct LineageGranMeta {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
}

/// Extracted fields from a `SiftDerivedRecord` + its `SiftDerivedPayloadRange`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedRecMeta {
    pub flags: u32,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub part_ngranules: u32,
    pub is_slice: bool,
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub range_len: u32,
}

impl DerivedRecMeta {
    #[inline]
    pub fn contains(&self, sg: u32) -> bool {
        self.range_len > 0
            && sg >= self.logical_start
            && u64::from(sg) < u64::from(self.logical_start) + u64::from(self.range_len)
    }

    #[inline]
    pub fn slot(&self, sg: u32) -> u32 {
        self.physical_start + (sg - self.logical_start)
    }
}

/// Planned output run (opaque record index `rec_slot` identifies the fetched record).
#[derive(Copy, Clone, Debug, Default)]
pub struct PlannedGranRun {
    pub rec_slot: Option<usize>,
    pub src_gen: u64,
    pub src_idx: u32,
    pub src_gran: u32,
    pub out_gran: u32,
    pub slot_off: u32,
    pub span: u32,
    pub needs_rewrite: bool,
    pub needs_corr: bool,
    pub apply_dv: bool,
    pub apply_cd: bool,
    pub route_changed: bool,
    pub dirty: bool,
}

/// Host probe callbacks for `build_gran_runs`.
pub trait MergeRunHost {
    fn find_record(
        &mut self,
        src_gen: u64,
        sg: u32,
    ) -> Result<Option<(usize, DerivedRecMeta)>, SiftError>;
    fn check_dv_aligned(&mut self, si: u32) -> Result<bool, SiftError>;
    fn check_lookup_slot(&mut self, rec_slot: usize, phys_off: u32) -> Result<i32, SiftError>;
    #[allow(clippy::too_many_arguments)]
    fn check_cd_folded(
        &mut self,
        rec_slot: usize,
        si: u32,
        src_base: u32,
        sg: u32,
        span: u32,
        dv_aligned: bool,
    ) -> Result<bool, SiftError>;
    fn check_dict_remap(&mut self, si: u32) -> Result<Option<bool>, SiftError>;
}

/// Options for [`build_gran_runs`].
#[derive(Copy, Clone, Debug)]
pub struct MergeRunPlanOpts {
    pub has_lookup: bool,
    pub has_corrs_complete: bool,
    pub relevant_fold: bool,
    pub spec_att_bloom: u64,
    pub write_ceiling: i32,
}

#[allow(clippy::too_many_arguments)]
fn gran_clean<H: MergeRunHost>(
    host: &mut H,
    rec_slot: usize,
    rec: &DerivedRecMeta,
    si: u32,
    gmap: &[LineageGranMeta],
    out_gran: u32,
    src_base: u32,
    sg: u32,
    folded_flags: Option<&[u16]>,
    dv_miss: bool,
) -> Result<bool, SiftError> {
    if dv_miss {
        let f = folded_flags.and_then(|s| s.get((src_base + sg) as usize).copied());
        if !is_gran_dv_clean(
            rec.src_dv_gen,
            rec.src_ndead,
            gmap[out_gran as usize].flags,
            f,
        ) {
            return Ok(false);
        }
    }
    host.check_cd_folded(rec_slot, si, src_base, sg, 1, true)
}

fn merge_dirty_span<H: MergeRunHost>(
    host: &mut H,
    sources: &[LineageSrcMeta],
    gmap: &[LineageGranMeta],
    g: u32,
    ng: u32,
    check_lookup: bool,
) -> Result<Option<u32>, SiftError> {
    let mut span = 1u32;
    while g + span < ng {
        let next = gmap[(g + span) as usize];
        if (next.flags & SIFT_CLNG_GRAN_EXACT) != 0 {
            let nsi = next.src_idx;
            let nsg = next.src_granule;
            if let Some((slot, nr)) = host.find_record(sources[nsi as usize].src_gen, nsg)? {
                if !check_lookup {
                    break;
                }
                if !nr.contains(nsg) {
                    return Ok(None);
                }
                let nst = host.check_lookup_slot(slot, nr.slot(nsg))?;
                if nst == SIFT_MLU_UNUSABLE {
                    return Ok(None);
                }
                if nst != SIFT_MLU_DIRTY {
                    break;
                }
            }
        }
        span += 1;
    }
    Ok(Some(span))
}

/// Plans contiguous dirty and exact pass-through runs across `[0, ng)`
/// (`sift_merge_build_gran_runs` in `src/col/f2/preagg/merge_runs.c`).
pub fn build_gran_runs<H: MergeRunHost>(
    host: &mut H,
    sources: &[LineageSrcMeta],
    gmap: &[LineageGranMeta],
    gran_att_bloom: Option<&[u64]>,
    folded_flags: Option<&[u16]>,
    opts: MergeRunPlanOpts,
) -> Result<Option<(Vec<PlannedGranRun>, bool)>, SiftError> {
    let ng = gmap.len() as u32;
    let ns = sources.len();
    let mut src_gran_base = Vec::with_capacity(ns);
    let mut base_g = 0u32;
    for s in sources {
        src_gran_base.push(base_g);
        base_g = base_g.wrapping_add(s.ngranules);
    }
    let mut dv_ok = vec![0i8; ns];
    let mut runs: Vec<PlannedGranRun> = Vec::new();
    let mut any_rewrite = false;
    let mut any_clean = false;

    let mut g = 0u32;
    while g < ng {
        let gm = gmap[g as usize];
        if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
            let mut span = 1u32;
            while g + span < ng && (gmap[(g + span) as usize].flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                span += 1;
            }
            runs.push(PlannedGranRun {
                out_gran: g,
                span,
                dirty: true,
                ..PlannedGranRun::default()
            });
            g += span;
            continue;
        }
        let si = gm.src_idx;
        let sg = gm.src_granule;
        let src = sources[si as usize];
        let Some((rec_slot, r)) = host.find_record(src.src_gen, sg)? else {
            let Some(dspan) = merge_dirty_span(host, sources, gmap, g, ng, false)? else {
                return Ok(None);
            };
            if let Some(last) = runs.last_mut()
                && last.dirty
                && !last.needs_corr
            {
                last.span += dspan;
            } else {
                runs.push(PlannedGranRun {
                    out_gran: g,
                    span: dspan,
                    dirty: true,
                    ..PlannedGranRun::default()
                });
            }
            g += dspan;
            continue;
        };
        if !r.contains(sg) {
            return Ok(None);
        }
        let rel_off = sg - r.logical_start;
        let phys_off = r.slot(sg);
        let max_sub = (r.range_len - rel_off).min(ng - g);
        if (r.src_dv_gen != src.dv_gen || r.src_ndead != src.ndead) && dv_ok[si as usize] == 0 {
            dv_ok[si as usize] = if host.check_dv_aligned(si)? { 1 } else { -1 };
        }

        let mut span = 1u32;
        let mut route_changed = false;
        if opts.has_lookup {
            let st = host.check_lookup_slot(rec_slot, phys_off)?;
            if st == SIFT_MLU_UNUSABLE {
                return Ok(None);
            }
            if st == SIFT_MLU_DIRTY {
                let Some(dspan) = merge_dirty_span(host, sources, gmap, g, ng, true)? else {
                    return Ok(None);
                };
                runs.push(PlannedGranRun {
                    out_gran: g,
                    span: dspan,
                    dirty: true,
                    ..PlannedGranRun::default()
                });
                g += dspan;
                continue;
            }
            route_changed = st == SIFT_MLU_ROUTE_ONLY;
            while span < max_sub {
                let nxt = gmap[(g + span) as usize];
                if (nxt.flags & SIFT_CLNG_GRAN_EXACT) == 0
                    || nxt.src_idx != si
                    || nxt.src_granule != sg + span
                {
                    break;
                }
                let nst = host.check_lookup_slot(rec_slot, phys_off + span)?;
                if nst == SIFT_MLU_UNUSABLE {
                    return Ok(None);
                }
                if nst == SIFT_MLU_DIRTY {
                    break;
                }
                route_changed |= nst == SIFT_MLU_ROUTE_ONLY;
                span += 1;
            }
        } else {
            while span < max_sub {
                let nxt = gmap[(g + span) as usize];
                if (nxt.flags & SIFT_CLNG_GRAN_EXACT) == 0
                    || nxt.src_idx != si
                    || nxt.src_granule != sg + span
                {
                    break;
                }
                span += 1;
            }
        }

        let mut needs_corr = false;
        let mut apply_dv = false;
        let mut apply_cd = false;

        if (gm.flags & SIFT_CLNG_GRAN_COL_LINEAGE) != 0
            && gran_att_bloom.is_some_and(|b| (b[g as usize] & opts.spec_att_bloom) == 0)
            && r.src_dv_gen == 0
            && r.src_ndead == 0
            && (r.flags
                & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_BATCH_CD))
                == 0
        {
            span = 1;
        } else if (gm.flags & SIFT_CLNG_GRAN_COL_LINEAGE) != 0
            && (gm.flags & (SIFT_CLNG_GRAN_DV_EXCISED | SIFT_CLNG_GRAN_FOLDED)) == 0
        {
            runs.push(PlannedGranRun {
                out_gran: g,
                span: 1,
                dirty: true,
                ..PlannedGranRun::default()
            });
            g += 1;
            continue;
        } else if !host.check_cd_folded(
            rec_slot,
            si,
            src_gran_base[si as usize],
            sg,
            span,
            dv_ok[si as usize] > 0,
        )? {
            let dv_miss =
                (r.src_dv_gen != src.dv_gen || r.src_ndead != src.ndead) && dv_ok[si as usize] <= 0;
            let cd_miss = opts.relevant_fold
                && !host.check_cd_folded(
                    rec_slot,
                    si,
                    src_gran_base[si as usize],
                    sg,
                    span,
                    true,
                )?;
            if (cd_miss || dv_miss)
                && (r.flags
                    & (SIFT_DERIVED_GRANULE_PAYLOAD
                        | SIFT_DERIVED_SRC_PATCHED
                        | SIFT_DERIVED_UNSETTLED_DV))
                    == 0
            {
                let first_ok = gran_clean(
                    host,
                    rec_slot,
                    &r,
                    si,
                    gmap,
                    g,
                    src_gran_base[si as usize],
                    sg,
                    folded_flags,
                    dv_miss,
                )?;
                let mut sub = 1u32;
                while sub < span
                    && gran_clean(
                        host,
                        rec_slot,
                        &r,
                        si,
                        gmap,
                        g + sub,
                        src_gran_base[si as usize],
                        sg + sub,
                        folded_flags,
                        dv_miss,
                    )? == first_ok
                {
                    sub += 1;
                }
                span = sub;
                if !first_ok {
                    if opts.has_corrs_complete
                        && (!dv_miss || (r.src_dv_gen == 0 && r.src_ndead == 0))
                        && (!cd_miss || (r.flags & SIFT_DERIVED_BATCH_CD) == 0)
                    {
                        needs_corr = true;
                        apply_dv = dv_miss;
                        apply_cd = cd_miss;
                    } else {
                        runs.push(PlannedGranRun {
                            out_gran: g,
                            span: sub,
                            dirty: true,
                            ..PlannedGranRun::default()
                        });
                        g += sub;
                        continue;
                    }
                }
            } else if !opts.has_corrs_complete
                || (r.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) != 0
                || (dv_miss && (r.src_dv_gen != 0 || r.src_ndead != 0))
                || (cd_miss && (r.flags & SIFT_DERIVED_BATCH_CD) != 0)
                || (!dv_miss && !cd_miss)
            {
                return Ok(None);
            } else {
                needs_corr = true;
                apply_dv = dv_miss;
                apply_cd = cd_miss;
            }
        }

        let mut needs_remap = false;
        if (r.flags & SIFT_DERIVED_BASE_DICT_REF) != 0 {
            let Some(nr) = host.check_dict_remap(si)? else {
                return Ok(None);
            };
            needs_remap = nr;
        }

        let Some(rw_plan) = eval_merge_run_rewrite(
            r.flags,
            r.src_dv_gen,
            r.src_ndead,
            r.part_ngranules,
            r.is_slice,
            r.payload_id,
            rel_off,
            phys_off,
            span,
            r.range_len,
            g,
            ng,
            opts.write_ceiling,
            needs_remap,
            needs_corr,
            route_changed,
        ) else {
            return Ok(None);
        };
        let needs_rewrite = rw_plan.needs_rewrite;
        any_rewrite |= needs_rewrite;
        any_clean = true;
        runs.push(PlannedGranRun {
            rec_slot: Some(rec_slot),
            src_gen: src.src_gen,
            src_idx: si,
            src_gran: sg,
            out_gran: g,
            slot_off: phys_off,
            span,
            needs_rewrite,
            needs_corr,
            apply_dv,
            apply_cd,
            route_changed,
            dirty: false,
        });
        g += span;
    }

    if !any_clean {
        return Ok(None);
    }
    let pairs: Vec<(u32, u32)> = runs.iter().map(|r| (r.out_gran, r.span)).collect();
    if !validate_relink_runs_contiguous(&pairs, ng) {
        return Ok(None);
    }
    Ok(Some((runs, any_rewrite)))
}
