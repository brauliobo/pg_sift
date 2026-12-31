use crate::f2::scope::common::{
    DIST_FALLBACK_MAX_MEMBERS, Datum, SIFT_SCOPE_LAYOUT_MEAS, ScopeAggAccC, ScopeSpecInfo, SpecView, apply_merge_view,
    check_interrupts_rs, leaf_to_merge_view, read_spec_info,
};
use crate::f2::scope::exec::dimension_filter::sift_f2_scope_ext_filter_matches;
use crate::f2::scope::exec::dimensions::{sift_f2_scope_ext_bin_ok, sift_f2_scope_select_dim};
use crate::scope::exec::run::abi::ScopeViewBorrowed;
use crate::scope::exec::run::core::scope_key_code;
use crate::scope::exec::run::pg::{css_meta, eval_expr, f2s_pg_live_key_members, pg_pfree, state_tail};
use crate::shared::{
    CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC,
    SiftScopeGroupMC, SiftScopeLeafAggC, SiftScopeShapeC,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{HostScope, PgCustomScanState};
use sift_f2_agg::scope::exec_ext::{map_dim_dist_days, map_dim_dist_months};
use sift_f2_agg::scope::merge_lookup::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, ScopeAggAccState, ScopeAggregate, ScopeDimMeasure, check_dim_slots_present,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP};
/// Member ceiling for clean entity-month presence/cursor distinct scans.
pub(crate) const EM_DIST_MAX_MEMBERS: u32 = 65_536;
pub(crate) enum DistMemberIds {
    Borrowed(*const i64, u32),
    Owned(Vec<i64>),
}
impl DistMemberIds {
    #[inline]
    pub(crate) unsafe fn as_slice(&self) -> &[i64] {
        match self {
            Self::Borrowed(p, n) => unsafe { crate::guard::opt_slice(*p, *n as usize) },
            Self::Owned(v) => v.as_slice(),
        }
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct EntMonthInfo {
    pub has_entity: bool,
    pub has_em: bool,
    pub has_em_days: bool,
    pub need_summary_excl: bool,
    pub has_live_changes: bool,
}
pub(crate) use crate::f2::scope::exec::run::execution::*;
pub unsafe fn sift_f2_scope_build_slot_groups(
    sp: *const sift_abi::handles::SiftAggSpec,
    slot_grp: *mut i32,
    grp_rep: *mut i32,
) -> i32 {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), ptr::null(), &mut info);
        let mut ng = 0i32;
        for i in 0..info.nmap_active {
            let mut found = -1i32;
            for g in 0..ng {
                let rep = *grp_rep.add(g as usize);
                let eq = if info.nmap_groups == 0 {
                    true
                } else {
                    pg_scope_map_slot_lists_equal(&*sp.cast::<CScopeSpec>(), i, rep)
                };
                if eq {
                    found = g;
                    break;
                }
            }
            if found < 0 {
                found = ng;
                *grp_rep.add(ng as usize) = i;
                ng += 1;
            }
            *slot_grp.add(i as usize) = found;
        }
        ng
    }
}
pub unsafe fn sift_f2_scope_ent_dim_view(
    sp: *const sift_abi::handles::SiftAggSpec,
    ec: *const SiftScopeCubeAccC,
) -> *const SiftScopeDimC {
    unsafe {
        if sp.is_null() || ec.is_null() {
            return ptr::null();
        }
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), ptr::null(), &mut info);
        let Some((esd, _, _, _)) = sift_f2_scope_select_dim(ec, info.use_rollup, info.dim_mask) else {
            return ptr::null();
        };
        if esd.is_null() || (*esd).overflow { ptr::null() } else { esd }
    }
}
pub unsafe fn sift_f2_scope_dim_setup(
    sp: *const sift_abi::handles::SiftAggSpec,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
) -> Option<(*const SiftScopeDimC, u32, [i32; SIFT_SCOPE_DIMS_CAP], bool)> {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), ptr::null(), &mut info);
        let c = &*cube;
        if info.map_each {
            let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
            for &slot in &info.map_slots[..nmap] {
                let att = usize::from(slot);
                if att >= usize::from(c.shape.nmeas) || c.leaf.is_null() {
                    return None;
                }
                if ((*c.leaf.add(att)).zflags & SIFT_SLA_SKIP) != 0 {
                    return None;
                }
            }
        }
        let spec_v = SpecView::from_opaque(sp)?;
        let mut needs_mm = false;
        let mut has_dist = false;
        let agg_descs = spec_v.agg_descs();
        let mut agg_fclauses = Vec::with_capacity(agg_descs.len());
        for ad in &agg_descs {
            agg_fclauses.push(ad.fclause);
            if ad.kind == 4 || ad.kind == 5 {
                needs_mm = true;
            }
            if ad.kind == SAGG_COUNT_DISTINCT {
                has_dist = true;
            }
            if !ad.is_map && ad.kind != SAGG_COUNT_STAR && ad.kind != SAGG_COUNT_DISTINCT {
                let att = ad.attno;
                if att < 0 || (att as u16) >= c.shape.nmeas || c.leaf.is_null() {
                    return None;
                }
                if ((*c.leaf.add(att as usize)).zflags & SIFT_SLA_SKIP) != 0 {
                    return None;
                }
            }
            if (1..=63).contains(&ad.fclause) {
                if ad.is_map {
                    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
                    for &slot in &info.map_slots[..nmap] {
                        if !sift_f2_scope_ext_bin_ok(cube.as_ref(), i32::from(slot)) {
                            return None;
                        }
                    }
                } else if !sift_f2_scope_ext_bin_ok(cube.as_ref(), ad.attno) {
                    return None;
                }
            }
        }
        if needs_mm && !c.shape.minmax {
            return None;
        }
        let (sd, nk, _, ds) = sift_f2_scope_select_dim(cube, info.use_rollup, info.dim_mask)?;
        if sd.is_null() {
            return None;
        }
        let mut fdims = vec![0i32; info.ndim_filters.max(0) as usize];
        let mut gdims = vec![0i32; info.ngroup_dims.max(0) as usize];
        pg_scope_dim_filter_and_group_dims(sp.cast(), crate::nullable_mut(&mut fdims), crate::nullable_mut(&mut gdims));
        if !check_dim_slots_present(&ds, &fdims, &gdims, &agg_fclauses, !ext.is_null()) {
            return None;
        }
        Some((sd, nk, ds, has_dist))
    }
}
pub unsafe fn sift_f2_scope_map_dim_acc(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    shape: SiftScopeShapeC,
    keys: *const i64,
    dim_slot: *const i32,
    cnt: u64,
    gm: *const SiftScopeGroupMC,
    ge: *const SiftScopeGroupExtC,
    gb: *const SiftScopeGroupBinsC,
    attno: i32,
    aggs: *mut ScopeAggAccC,
    has_rows: &mut bool,
    inexact: &mut bool,
) {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        *has_rows = true;
        let slot_nn = if info.map_each && attno >= 0 { (*gm.add(attno as usize)).nn } else { 0 };
        let Some(spec_v) = SpecView::from_opaque(sp) else {
            return;
        };
        for (j, ad) in spec_v.agg_descs().into_iter().enumerate() {
            if ad.kind == SAGG_COUNT_DISTINCT {
                continue;
            }
            if ad.fclause != 0 {
                let matched =
                    sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j as i32, ad.fclause, keys, dim_slot, inexact);
                if *inexact {
                    return;
                }
                if !matched {
                    continue;
                }
            }
            let use_att = if ad.is_map { attno } else { ad.attno };
            let (m_nn, m_sum, m_sum_f, is_flt, ext_mm, bin_cnt) =
                crate::f2::scope::exec::map_dim::extract_dim_group_meas(
                    shape, gm, ge, gb, use_att, cnt, ad.kind, ad.fclause, !ad.is_map,
                );
            let mut st: ScopeAggAccState = (*aggs.add(j as usize)).to_state();
            let agg = ScopeAggregate { kind: ad.kind, fclause: ad.fclause, is_map: ad.is_map, map_each: info.map_each };
            let measure = ScopeDimMeasure {
                non_null: m_nn,
                sum: m_sum,
                sum_f: m_sum_f,
                is_float: is_flt,
                minmax: ext_mm,
                bin_count: bin_cnt,
            };
            if !st.accumulate_dim_group_exact(&agg, &measure, cnt, slot_nn) {
                *inexact = true;
                return;
            }
            *aggs.add(j as usize) = ScopeAggAccC::from_state(st);
        }
    }
}
fn read_exact_dset_count(
    c: &SiftScopeCubeAccC,
    slot: u32,
    inexact: &mut bool,
) -> Result<Option<u64>, sift_host::SiftError> {
    unsafe {
        let idx = slot as usize;
        let ovf = !c.dset[idx].is_null() && (*c.dset[idx]).overflow;
        if c.shape.ndsets <= slot as u8 || ovf {
            *inexact = true;
            return Ok(None);
        }
        let (mut n, mut ids) = (0u32, ptr::null());
        pg_scope_dset_ids(c, slot, &mut n, &mut ids)?;
        Ok(Some(u64::from(n)))
    }
}
fn dset_exact_available(c: &SiftScopeCubeAccC, slot: u32) -> bool {
    let idx = slot as usize;
    c.shape.ndsets > slot as u8 && (c.dset[idx].is_null() || !unsafe { (*c.dset[idx]).overflow })
}
pub(crate) unsafe fn fetch_scope_live_members(
    sc: *mut HostScope,
    sp: &CScopeSpec,
    key: i64,
    km: *mut u8,
) -> Result<Option<Vec<i64>>, sift_host::SiftError> {
    unsafe {
        if sc.is_null() {
            return Ok(None);
        }
        if km.is_null() && sp.key_type != INT2OID && sp.key_type != INT4OID && sp.key_type != INT8OID {
            return Ok(None);
        }
        let sv = ScopeViewBorrowed::from_scope(sc);
        let base = sv.raw().rel.cast::<u8>();
        if base.is_null() {
            return Ok(None);
        }
        let owner = if !sv.raw().summary.is_null() { sv.raw().summary.cast::<u8>() } else { base };
        let Some((live_ptr, nlive)) =
            f2s_pg_live_key_members(base, owner, sp.is_table, sp.ord, sv.raw().snap, km, key)?
        else {
            return Ok(None);
        };
        let out = crate::guard::opt_slice(live_ptr, nlive.max(0) as usize).to_vec();
        if !live_ptr.is_null() {
            pg_pfree(live_ptr);
        }
        Ok(Some(out))
    }
}
pub(crate) unsafe fn resolve_dist_member_ids(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    cube: *const SiftScopeCubeAccC,
    arg: *mut PgCustomScanState,
    max_members: u32,
) -> Result<Option<DistMemberIds>, sift_host::SiftError> {
    unsafe {
        let c = &*cube;
        if c.shape.ndsets > 0 && !c.dset[0].is_null() {
            let d = &*c.dset[0];
            if !d.overflow {
                if d.n > max_members {
                    return Ok(None);
                }
                let (mut nent, mut ids) = (0u32, ptr::null());
                pg_scope_dset_ids(cube, 0, &mut nent, &mut ids)?;
                return Ok(Some(DistMemberIds::Borrowed(ids, nent)));
            }
        }
        if arg.is_null() {
            return Ok(None);
        }
        let sp_ref = &*sp.cast::<CScopeSpec>();
        if !sp_ref.key_given || sp_ref.key_rel {
            return Ok(None);
        }
        let st = state_tail(arg);
        if st.key.is_null() {
            return Ok(None);
        }
        let cm = css_meta(arg);
        if sp_ref.key_array {
            return crate::f2::scope::exec::map_dim::resolve_array_dist_members(sc, sp_ref, arg, max_members);
        }
        let (kd, isnull) = eval_expr(st.key.cast(), cm.ec)?;
        if isnull {
            return Ok(None);
        }
        let key = scope_key_code(st.key_type, st.km.cast(), kd)?;
        let Some(live) = fetch_scope_live_members(sc, sp_ref, key, st.km.cast())? else {
            return Ok(None);
        };
        if live.len() > max_members as usize {
            return Ok(None);
        }
        Ok(Some(DistMemberIds::Owned(live)))
    }
}
pub(crate) fn accumulate_presence_dist(
    ids: &[i64],
    need_mask: SiftMeasMaskC,
    grp_masks: &[SiftMeasMaskC],
    grp_idx: &[usize],
    ngrps: usize,
    grp_dist: &mut [u64],
    inexact: &mut bool,
    mut probe: impl FnMut(
        i64,
        &mut SiftMeasMaskC,
        &mut SiftMeasMaskC,
        &mut bool,
        &mut bool,
    ) -> Result<(), sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    for &id in ids {
        check_interrupts_rs()?;
        let (mut present, mut skip) = (SiftMeasMaskC::default(), SiftMeasMaskC::default());
        let (mut unknown, mut hit) = (false, false);
        probe(id, &mut present, &mut skip, &mut unknown, &mut hit)?;
        if !hit {
            if unknown {
                *inexact = true;
                return Ok(false);
            }
            continue;
        }
        if unknown || mm_any(mm_and(skip, need_mask)) {
            *inexact = true;
            return Ok(false);
        }
        for i in 0..ngrps {
            if mm_any(mm_and(present, grp_masks[i])) {
                grp_dist[grp_idx[i]] += 1;
            }
        }
    }
    Ok(true)
}
pub(crate) unsafe fn resolve_ent_month_dist_ids(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    w: *const ScopeMonthWindowC,
    grain: u32,
    bucket: i32,
    cube: *const SiftScopeCubeAccC,
    arg: *mut PgCustomScanState,
) -> Result<Option<(i32, i32, DistMemberIds)>, sift_host::SiftError> {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let mut em = EntMonthInfo::default();
        pg_scope_ent_month_info(sc, &mut em);
        let w_ref = w.as_ref();
        let Some((lo, hi)) = map_dim_dist_months(info.by_month, w_ref, grain, bucket) else {
            return Ok(None);
        };
        if !em.has_entity || !em.has_em || em.need_summary_excl {
            return Ok(None);
        }
        let cap = if em.has_live_changes { DIST_FALLBACK_MAX_MEMBERS } else { EM_DIST_MAX_MEMBERS };
        let Some(ids) = resolve_dist_member_ids(sp, sc, cube, arg, cap)? else {
            return Ok(None);
        };
        Ok(Some((lo, hi, ids)))
    }
}
pub(crate) unsafe fn run_em_presence_dist(
    sc: *mut HostScope,
    ids: &[i64],
    mrange: Option<(i32, i32)>,
    drange: Option<(i32, i32)>,
    excl_zero: bool,
    need_mask: SiftMeasMaskC,
    grp_masks: &[SiftMeasMaskC],
    grp_idx: &[usize],
    ngrps: usize,
    grp_dist: &mut [u64],
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if let Some((mo_lo, mo_hi)) = mrange {
            accumulate_presence_dist(
                ids,
                need_mask,
                grp_masks,
                grp_idx,
                ngrps,
                grp_dist,
                inexact,
                |id, present, skip, _unknown, hit| {
                    pg_scope_em_month_presence(
                        sc,
                        id,
                        mo_lo,
                        mo_hi,
                        excl_zero,
                        need_mask,
                        grp_masks.as_ptr(),
                        ngrps as i32,
                        present,
                        skip,
                        hit,
                    )
                },
            )
        } else {
            let (d_lo, d_hi) = drange.unwrap_or((0, 0));
            accumulate_presence_dist(
                ids,
                need_mask,
                grp_masks,
                grp_idx,
                ngrps,
                grp_dist,
                inexact,
                |id, present, skip, unknown, hit| {
                    pg_scope_em_day_presence(
                        sc,
                        id,
                        d_lo,
                        d_hi,
                        excl_zero,
                        need_mask,
                        grp_masks.as_ptr(),
                        ngrps as i32,
                        present,
                        skip,
                        unknown,
                        hit,
                    )
                },
            )
        }
    }
}
#[inline]
pub(crate) fn mm_any(m: SiftMeasMaskC) -> bool {
    m.to_wire().any()
}
#[inline]
pub(crate) fn mm_and(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().and(b.to_wire()))
}
#[inline]
pub(crate) fn mm_or(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().or(b.to_wire()))
}
#[inline]
pub(crate) fn to_cube_need(
    n: crate::f2::scope::store::hot_cache::CSiftScopeNeedMask,
) -> crate::f2::cube::abi::SiftScopeNeedMaskC {
    crate::f2::cube::abi::SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC { w: n.meas_mask },
        dim_mask: n.dim_mask,
        map_mask: SiftMeasMaskC { w: n.map_mask },
        rollup_mask: n.rollup_mask,
        dset_mask: n.dset_mask,
        distinct: n.distinct,
        dim_bins: n.dim_bins,
    }
}
/// Reusable entity-month reader: opens the section header once, tracks a sorted
/// entity cursor, and decodes only `need`.
pub(crate) struct EmCubeReader {
    meta: *const crate::f2::cube::abi::SiftScopeMetaC,
    hdr: crate::f2::cube::abi::SiftScopeEntityMonthHeaderC,
    opened: bool,
    need: crate::f2::cube::abi::SiftScopeNeedMaskC,
    last_eid: i64,
    last_at: u32,
    has_cursor: bool,
}
impl EmCubeReader {
    pub(crate) unsafe fn open(
        meta: *const crate::f2::cube::abi::SiftScopeMetaC,
        need: crate::f2::cube::abi::SiftScopeNeedMaskC,
    ) -> Result<Self, sift_host::SiftError> {
        let (mut hdr, mut opened) = (crate::f2::cube::abi::SiftScopeEntityMonthHeaderC::default(), false);
        if !meta.is_null() {
            unsafe {
                crate::f2::cube::ent_month_read::sift_rs_f2a_em_open_sec_hdr(
                    &(*meta).entity_month,
                    &mut hdr,
                    &mut opened,
                )?;
            }
        }
        Ok(Self { meta, hdr, opened, need, last_eid: 0, last_at: 0, has_cursor: false })
    }
    pub(crate) unsafe fn read_cube(
        &mut self,
        sc: *mut HostScope,
        eid: i64,
        mo_lo: i32,
        mo_hi: i32,
        incl_excl: bool,
        span: Option<sift_f2_agg::scope::exec_ext::ScopeSpanC>,
        out: *mut SiftScopeCubeAccC,
        inexact: &mut bool,
    ) -> Result<bool, sift_host::SiftError> {
        if !self.opened {
            return Ok(false);
        }
        unsafe {
            let em_sec = &(*self.meta).entity_month;
            let esz = core::mem::size_of::<crate::f2::cube::abi::SiftScopeEntityMonthEntryC>() as u64;
            let (mut at, mut positioned) = (self.last_at, false);
            let mut e = crate::f2::cube::abi::SiftScopeEntityMonthEntryC::default();
            if self.has_cursor && eid > self.last_eid && at < self.hdr.nentries {
                for _ in 0..8 {
                    if at >= self.hdr.nentries {
                        positioned = true;
                        break;
                    }
                    crate::f2::cube::abi::sift_f2a_bytes_read(
                        em_sec,
                        self.hdr.entries_off + u64::from(at) * esz,
                        esz,
                        ptr::from_mut(&mut e).cast(),
                    )?;
                    if e.entity_id >= eid {
                        positioned = true;
                        break;
                    }
                    at += 1;
                }
            }
            if !positioned {
                crate::f2::cube::ent_month_read::sift_rs_f2a_em_find_entity(em_sec, &self.hdr, eid, &mut at)?;
            }
            let (mut any, mut decode_failed) = (false, false);
            for cur in at..self.hdr.nentries {
                crate::f2::cube::abi::sift_f2a_bytes_read(
                    em_sec,
                    self.hdr.entries_off + u64::from(cur) * esz,
                    esz,
                    ptr::from_mut(&mut e).cast(),
                )?;
                if e.entity_id != eid {
                    break;
                }
                at = cur + 1;
                if (e.is_excl != 0 && !incl_excl)
                    || (mo_lo != sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH && (e.month_id < mo_lo || e.month_id > mo_hi))
                {
                    continue;
                }
                let (off, len) = (self.hdr.cubes_off + e.cube_off, u64::from(e.cube_len));
                if off > em_sec.len || len > em_sec.len - off {
                    decode_failed = true;
                    break;
                }
                let (mut c, mut rok) = (SiftScopeCubeAccC::default(), false);
                if let Err(err) = crate::f2::cube::cubewire::sift_rs_f2a_scube_read_ext(
                    self.meta, em_sec, off, e.cube_len, self.need, &raw mut c, &mut rok,
                ) {
                    if any {
                        crate::scope::exec::run::pg::scube_free(out);
                    }
                    return Err(err);
                }
                if !rok {
                    decode_failed = true;
                    break;
                }
                if !any {
                    *out = c;
                    any = true;
                } else {
                    let r = crate::scope::exec::run::pg::scube_merge(out, &c);
                    crate::scope::exec::run::pg::scube_free(&mut c);
                    if let Err(err) = r {
                        crate::scope::exec::run::pg::scube_free(out);
                        return Err(err);
                    }
                }
            }
            (self.last_eid, self.last_at, self.has_cursor) = (eid, at, true);
            if decode_failed {
                if any {
                    crate::scope::exec::run::pg::scube_free(out);
                }
                let sv = ScopeViewBorrowed::from_scope(sc);
                let use_span = span.unwrap_or_else(|| {
                    if mo_lo == sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH {
                        sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL
                    } else {
                        sift_f2_agg::scope::exec_ext::ScopeSpanC {
                            all: false,
                            hi_open: false,
                            lo: sift_f2_cube::shape::scope_month_first(mo_lo),
                            hi: sift_f2_cube::shape::scope_month_end(mo_hi),
                        }
                    }
                });
                if sv.any_dirty() || sv.has_added() || !sv.has_members_cubes() || use_span.all {
                    *inexact = true;
                    return Ok(false);
                }
                let (mut cube, mut has) = (SiftScopeCubeAccC::default(), [false; 1]);
                fetch_edge_cubes(sc, &[eid], use_span, core::slice::from_mut(&mut cube), &mut has)?;
                if !has[0] {
                    return Ok(false);
                }
                if !self.meta.is_null() {
                    if let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(self.meta, &mut cube) {
                        crate::scope::exec::run::pg::scube_free(&mut cube);
                        return Err(err);
                    }
                }
                *out = cube;
                return Ok(true);
            }
            if any {
                if let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(self.meta, out) {
                    crate::scope::exec::run::pg::scube_free(out);
                    return Err(err);
                }
            }
            Ok(any)
        }
    }
}
pub(crate) unsafe fn scope_has_members_cubes(sc: *mut HostScope) -> bool {
    !sc.is_null() && unsafe { crate::scope::exec::run::abi::ScopeViewBorrowed::from_scope(sc) }.has_members_cubes()
}
pub(crate) unsafe fn open_ent_dist_reader(sc: *mut HostScope) -> Result<EmCubeReader, sift_host::SiftError> {
    unsafe {
        let sv = crate::scope::exec::run::abi::ScopeViewBorrowed::from_scope(sc);
        let mut need = to_cube_need(crate::scope::exec::run::pg::scope_need(sc));
        (need.distinct, need.dset_mask, need.dim_bins) = (false, 0, false);
        EmCubeReader::open(sv.meta_ptr(), need)
    }
}
pub(crate) unsafe fn fetch_edge_cubes(
    sc: *mut HostScope,
    members: &[i64],
    span: sift_f2_agg::scope::exec_ext::ScopeSpanC,
    out: &mut [SiftScopeCubeAccC],
    has: &mut [bool],
) -> Result<(), sift_host::SiftError> {
    let nb = members.len();
    has[..nb].fill(false);
    crate::call_host_ptr(|err| unsafe {
        crate::scope::exec::run::pg::f2s_pg_entity_op(
            sc,
            crate::scope::exec::run::pg::EntityOp::KeyCubes,
            0,
            nb as u32,
            span,
            members.as_ptr() as *mut _,
            out.as_mut_ptr().cast(),
            has.as_mut_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    })
}
fn compute_map_each_dist(
    sc: *mut HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    info: &ScopeSpecInfo,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    c: &SiftScopeCubeAccC,
    d1m: i32,
    slot_grp: &[i32],
    ngroups: usize,
    grp_dist: &mut [u64],
    arg: *mut PgCustomScanState,
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut grp_masks = [SiftMeasMaskC::default(); SIFT_SCOPE_LAYOUT_MEAS];
        let mut grp_idx = [0usize; SIFT_SCOPE_LAYOUT_MEAS];
        let (mut ngrps, mut need_mask) = (0usize, SiftMeasMaskC::default());
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        for (g, gdist_slot) in grp_dist.iter_mut().enumerate().take(ngroups) {
            let mut gm = SiftMeasMaskC::default();
            let (mut any_zero_nnull, mut nslots_in_g, mut only_attno) = (false, 0usize, -1i32);
            for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                let attno = usize::from(info.map_slots[s]);
                let nnull = (*c.leaf.add(attno)).nnull;
                if sg != g as i32 || c.row_count <= nnull {
                    continue;
                }
                gm.w[attno / 64] |= 1u64 << (attno & 63);
                nslots_in_g += 1;
                only_attno = attno as i32;
                if nnull == 0 {
                    any_zero_nnull = true;
                }
            }
            if !mm_any(gm) {
                continue;
            }
            if info.by_member {
                *gdist_slot = 1;
            } else if any_zero_nnull && dset_exact_available(c, 0) {
                let Some(n) = read_exact_dset_count(c, 0, inexact)? else {
                    return Ok(false);
                };
                *gdist_slot = n;
            } else if nslots_in_g == 1 && c.shape.ndsets >= 2 && only_attno == d1m && dset_exact_available(c, 1) {
                let Some(n) = read_exact_dset_count(c, 1, inexact)? else {
                    return Ok(false);
                };
                *gdist_slot = n;
            } else {
                if ngrps >= SIFT_SCOPE_LAYOUT_MEAS {
                    *inexact = true;
                    return Ok(false);
                }
                grp_masks[ngrps] = gm;
                grp_idx[ngrps] = g;
                ngrps += 1;
                need_mask = mm_or(need_mask, gm);
            }
        }
        if ngrps == 0 {
            return Ok(true);
        }
        let prep = crate::f2::scope::exec::map_dim::query_ent_month_dist(sp, sc, w, grain, month, c, arg)?;
        let whole_prep = prep.as_ref().filter(|p| p.dp.nedges == 0);
        let Some(prep) = whole_prep else {
            let mut em = EntMonthInfo::default();
            pg_scope_ent_month_info(sc, &mut em);
            let drange = map_dim_dist_days(info.by_month, w.as_ref(), grain, month);
            if !em.has_entity
                || !em.has_em_days
                || !em.has_em
                || em.need_summary_excl
                || em.has_live_changes
                || drange.is_none()
            {
                *inexact = true;
                return Ok(false);
            }
            let Some(mids) = resolve_dist_member_ids(sp, sc, c, arg, EM_DIST_MAX_MEMBERS)? else {
                *inexact = true;
                return Ok(false);
            };
            return run_em_presence_dist(
                sc,
                mids.as_slice(),
                None,
                drange,
                info.excl_col == 0,
                need_mask,
                &grp_masks,
                &grp_idx,
                ngrps,
                grp_dist,
                inexact,
            );
        };
        let mut em = EntMonthInfo::default();
        pg_scope_ent_month_info(sc, &mut em);
        if em.has_live_changes {
            if !crate::f2::scope::exec::map_dim::prepare_gone_checked(sc, prep.span, inexact)? {
                return Ok(false);
            }
            let nmeas = usize::from(c.shape.nmeas);
            return crate::f2::scope::exec::map_dim::for_each_ent_month_cube(
                sc,
                sp,
                prep,
                c,
                c"sift map each distinct entity",
                inexact,
                |_ei, ec, inexact| {
                    let mut present = SiftMeasMaskC::default();
                    for wi in 0..2 {
                        let mut bits = need_mask.w[wi];
                        while bits != 0 {
                            let b = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let attno = wi * 64 + b;
                            if attno >= nmeas {
                                continue;
                            }
                            if crate::f2::scope::exec::map_dim::leaf_is_skipped(ec, attno) {
                                *inexact = true;
                                return Ok(());
                            }
                            if ec.row_count > (*ec.leaf.add(attno)).nnull {
                                present.w[wi] |= 1u64 << b;
                            }
                        }
                    }
                    for k in 0..ngrps {
                        if mm_any(mm_and(present, grp_masks[k])) {
                            grp_dist[grp_idx[k]] = grp_dist[grp_idx[k]].wrapping_add(1);
                        }
                    }
                    Ok(())
                },
            );
        }
        run_em_presence_dist(
            sc,
            prep.ids.as_slice(),
            Some((prep.mo_lo, prep.mo_hi)),
            None,
            info.excl_col == 0,
            need_mask,
            &grp_masks,
            &grp_idx,
            ngrps,
            grp_dist,
            inexact,
        )
    }
}
pub unsafe fn sift_rs_scope_map_each_emit(
    sc: *mut HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    w: *const ScopeMonthWindowC,
    grain: u32,
    d1m: i32,
    key: Datum,
    month: i32,
    cube: *const SiftScopeCubeAccC,
    kr_vals: *const Datum,
    kr_nulls: *const bool,
    merged_keys: i64,
    member_key_datum: Datum,
    emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let c = &*cube;
        if info.nmap_active == 0 || c.row_count == 0 {
            return emit_empty_map(sp.cast(), key, emit_fn, arg);
        }
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        for &slot in &info.map_slots[..nmap] {
            let att = usize::from(slot);
            let bad = att >= usize::from(c.shape.nmeas) || c.leaf.is_null() || {
                ((*c.leaf.add(att)).zflags & SIFT_SLA_SKIP) != 0
            };
            if bad {
                *inexact = true;
                return Ok(());
            }
        }
        let spec_v = SpecView::from_opaque(sp);
        let has_dist = spec_v.is_some_and(|v| v.agg_descs().iter().any(|ad| ad.kind == SAGG_COUNT_DISTINCT));
        let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
        let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
        let ngroups = sift_f2_scope_build_slot_groups(sp, slot_grp.as_mut_ptr(), grp_rep.as_mut_ptr()) as usize;
        let mut grp_dist = [0u64; SIFT_SCOPE_LAYOUT_MEAS];
        let mut inex = false;
        if has_dist
            && !compute_map_each_dist(
                sc,
                sp,
                &info,
                w,
                grain,
                month,
                c,
                d1m,
                &slot_grp,
                ngroups,
                &mut grp_dist,
                arg,
                &mut inex,
            )?
        {
            *inexact = inex;
            return Ok(());
        }
        let mut emitted = false;
        for g in 0..ngroups {
            let mut syn_leaf = SiftScopeLeafAggC::default();
            let mut syn = SiftScopeCubeAccC::default();
            syn.leaf = &raw mut syn_leaf;
            let mut use_attno = i32::from(info.map_slots[grp_rep[g] as usize]);
            let (mut nslots_in_g, mut have_rows) = (0i32, false);
            let mut dst_view = leaf_to_merge_view(&syn_leaf);
            for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                let attno = usize::from(info.map_slots[s]);
                let src_leaf = &*c.leaf.add(attno);
                if sg != g as i32 || c.row_count <= src_leaf.nnull {
                    continue;
                }
                nslots_in_g += 1;
                use_attno = attno as i32;
                if ngroups != nmap {
                    let src_view = leaf_to_merge_view(src_leaf);
                    let mut tnn = syn.row_count;
                    crate::f2::scope::common::merge_slot_leaf_exact(
                        &mut dst_view,
                        &mut tnn,
                        &src_view,
                        c.row_count,
                        !have_rows,
                    );
                    syn.row_count = tnn;
                }
                have_rows = true;
            }
            if !have_rows {
                continue;
            }
            apply_merge_view(&mut syn_leaf, &dst_view);
            if (syn_leaf.zflags & SIFT_SLA_SKIP) != 0 {
                *inexact = true;
                return Ok(());
            }
            let use_c: *const SiftScopeCubeAccC = if ngroups != nmap {
                syn.shape = c.shape;
                syn.shape.nmeas = 1;
                syn.shape.float_meas =
                    SiftMeasMaskC { w: [if (syn_leaf.zflags & SIFT_SLA_FLOAT) != 0 { 1 } else { 0 }, 0] };
                syn.shape.bin_meas =
                    SiftMeasMaskC { w: [if (syn_leaf.zflags & SIFT_SLA_BINS) != 0 { 1 } else { 0 }, 0] };
                &raw const syn
            } else {
                cube
            };
            let mut grp_emitted = false;
            pg_scope_emit_map_each_group(
                sc,
                &*sp.cast::<CScopeSpec>(),
                w,
                grain,
                d1m,
                key,
                month,
                &*cube,
                &*use_c,
                ngroups as i32,
                grp_rep[g],
                use_attno,
                nslots_in_g,
                grp_dist[g],
                kr_vals,
                kr_nulls,
                merged_keys,
                member_key_datum,
                emit_fn,
                arg,
                inexact,
                &mut grp_emitted,
            )?;
            if *inexact {
                return Ok(());
            }
            emitted |= grp_emitted;
        }
        if !emitted && spec_v.is_some_and(|v| v.is_scalar()) {
            return pg_scope_emit_zero_map(&*sp.cast::<CScopeSpec>(), key, emit_fn, arg);
        }
        Ok(())
    }
}
