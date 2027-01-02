use crate::common::call_eb;
use crate::common::host_free_ptr;
use crate::preagg::elem_month::CSiftF2GranOffer;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::col::{SIFT_COLD_LOSSY, SIFT_COLS_INT, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggCall;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_agg_exec::group::cells::sift_rs_cells_update;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_col::host::types::CVariantExcSummary;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::part::agg_totals::{
    sift_agg_totals_col_sums, sift_agg_totals_find, sift_agg_totals_validate,
};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
const SIFT_AGGTOT_INT: u8 = 1;
const SIFT_AGGTOT_NUM64: u8 = 2;
use crate::consts::SIFT_GVIS_HEAP;
pub use sift_f2_agg::source_totals_abi_types::{CSiftAggTotalsCol, CSiftGranSum};
use sift_f2_part::agg_totals::SIFT_AGGTOT_F_OVERFLOW;
use sift_pg_f2_storage::consts::{SIFT_GVIS_SETTLED, SIFT_PART_DESC_VARIANT_EXC};
use sift_pg_f2_storage::storage::abi::consts::SIFT_PART_DESC_AGG_TOTALS;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct TotalsLeafBind {
    col: *const CSiftAggTotalsCol,
    sums: *const CSiftGranSum,
    zones: *mut SiftZone,
    phys: i16,
}
/// Opaque C struct `SiftAggTotals` (`src/col/f2/agg/totals.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggTotals {
    spec: *const c_void,
    group: *mut c_void,
    first: *const c_int,
    vet: *mut c_void,
    vis: *mut c_void,
    stats: *mut c_void,
    naggs: c_int,
    constant_groups: bool,
    agg_kinds: *mut u32,
    nleaf: c_int,
    leaf: *mut c_int,
    at: *mut c_int,
    want_kind: *mut u8,
    want_scale: *mut i32,
    accs: *mut Acc,
    pcx: *mut HostMemCtx,
    bound_gen: u64,
    bound: bool,
    usable: bool,
    bind: *mut TotalsLeafBind,
    exc: *mut c_void,
    nexc: c_int,
}
const _: () = {
    assert!(size_of::<Acc>() == 32);
    assert!(size_of::<CSiftAggTotalsCol>() == 64);
    assert!(size_of::<CSiftGranSum>() == 16);
};
unsafe extern "C" {
    pub(crate) fn sift_agg_preagg_rows_known(
        vet: *const sift_abi::handles::SiftAggVet,
        vis: *mut sift_abi::handles::AggVisMap,
        o: *const CSiftF2GranOffer,
    ) -> bool;
}
use crate::common::sift_f2agg_mcxt_create;
use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;
pub(crate) use crate::map_helpers::sift_f2e_pg_read_sec_in_cx;
#[cfg(feature = "testing")]
use crate::proj::merge::proj_phase_visit as totals_phase_visit;
#[cfg(not(feature = "testing"))]
#[inline]
fn totals_phase_visit(_which: c_int) {}
fn agg_eligible(a: &CSiftAggCall) -> Option<(u8, i32)> {
    if a.fclause != 0 || a.nxcols != 0 {
        return None;
    }
    if a.kind == SAGG_COUNT_STAR {
        return Some((0, 0));
    }
    if a.arg.derive != 0 || a.arg.jleaf != 0 || (a.arg.attno as i16) <= 0 {
        return None;
    }
    if matches!(a.kind, SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX) {
        if matches!(a.arg.typid, INT2OID | INT4OID | INT8OID) && a.arg.scale == 0 {
            return Some((SIFT_AGGTOT_INT, 0));
        }
        if a.arg.typid == NUMERICOID && a.arg.scale >= 0 {
            return Some((SIFT_AGGTOT_NUM64, a.arg.scale));
        }
    }
    if matches!(a.kind, SAGG_COUNT | SAGG_MIN | SAGG_MAX)
        && matches!(a.arg.typid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
        && a.arg.scale == 0
    {
        return Some((SIFT_AGGTOT_INT, 0));
    }
    None
}
pub(crate) fn sift_agg_totals_begin(
    par: &crate::preagg::core::abi::CSiftAggPreagg,
) -> Result<*mut SiftAggTotals, SiftError> {
    let (spec, g, first, vet, vis, stats) = (par.spec, par.group, par.first, par.vet, par.vis, par.stats);
    unsafe {
        totals_phase_visit(1);
        totals_phase_visit(2);
        if spec.is_null() || first.is_null() {
            return Ok(ptr::null_mut());
        }
        let plan = &*spec;
        if !crate::abi_readers::plain_aggregate(plan) || !plan.scope_weights.is_null() {
            return Ok(ptr::null_mut());
        }
        let na = plan.calls.len();
        let mut infos = Vec::with_capacity(na);
        for info in &*plan.calls {
            let Some((kind, scale)) = agg_eligible(info) else {
                return Ok(ptr::null_mut());
            };
            infos.push((info, kind, scale));
        }
        let t = alloc_typed::<SiftAggTotals>(1, true)?;
        let result = (|| {
            let tr = &mut *t;
            tr.spec = spec.cast();
            tr.group = g;
            tr.first = first;
            tr.vet = vet.cast();
            tr.vis = vis.cast();
            tr.stats = stats.cast();
            tr.naggs = plan.calls.count();
            tr.constant_groups = plan.constant_groups;
            tr.agg_kinds = alloc_typed(na, false)?;
            tr.leaf = alloc_typed(na, false)?;
            tr.at = alloc_typed(na, false)?;
            tr.want_kind = alloc_typed(na, false)?;
            tr.want_scale = alloc_typed(na, false)?;
            tr.accs = alloc_typed(na, false)?;
            let (agg_kinds, leaf, at, want_kind, want_scale) = (
                opt_slice_mut(tr.agg_kinds, na),
                opt_slice_mut(tr.leaf, na),
                opt_slice_mut(tr.at, na),
                opt_slice_mut(tr.want_kind, na),
                opt_slice_mut(tr.want_scale, na),
            );
            for (j, (info, kind, scale)) in infos.iter().enumerate() {
                agg_kinds[j] = info.kind;
                if info.kind == SAGG_COUNT_STAR {
                    at[j] = -1;
                    continue;
                }
                let att = info.arg.attno as i16 as usize;
                let lf = opt_slice(first, att + 1)[att];
                if lf < 0 {
                    return Ok(false);
                }
                let nleaf = tr.nleaf.max(0) as usize;
                let k = leaf[..nleaf].iter().position(|&x| x == lf).unwrap_or(nleaf);
                if k == nleaf {
                    leaf[k] = lf;
                    want_kind[k] = *kind;
                    want_scale[k] = *scale;
                    tr.nleaf += 1;
                } else if want_kind[k] != *kind || want_scale[k] != *scale {
                    return Ok(false);
                }
                at[j] = k as c_int;
            }
            let nbind = tr.nleaf.max(1) as usize;
            tr.bind = alloc_typed::<TotalsLeafBind>(nbind, true)?;
            tr.pcx = crate::common::call_eb(|eb| {
                sift_f2agg_mcxt_create(ptr::null_mut(), c"sift agg totals part".as_ptr(), eb)
            })?;
            Ok(!tr.pcx.is_null())
        })();
        if matches!(result, Ok(true)) {
            return Ok(t);
        }
        sift_agg_totals_end(t.as_mut())?;
        result.map(|_| ptr::null_mut())
    }
}
pub(crate) fn sift_agg_totals_set_group(t: Option<&mut SiftAggTotals>, g: *mut c_void) {
    if let Some(tr) = t {
        tr.group = g;
    }
}
fn bind_part(t: &mut SiftAggTotals, or: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        totals_phase_visit(3);
        host_mcxt_reset(t.pcx)?;
        t.bound = true;
        t.bound_gen = or.read_gen();
        t.usable = false;
        t.exc = ptr::null_mut();
        t.nexc = 0;
        let sec_flags = or.section_flags();
        if (sec_flags & SIFT_PART_DESC_AGG_TOTALS) == 0 {
            return Ok(false);
        }
        let (part_ncols, ng) = crate::abi_readers::part_hdr_dims(&*or.record().part.cast());
        if ng == 0 {
            return Ok(false);
        }
        use sift_pg_f2_storage::consts::{SEC_AGG_TOTALS, SEC_VARIANT_EXC, SEC_ZONES};
        let cx = t.pcx;
        let read_section = |tag| {
            let mut len = 0u64;
            crate::common::call_eb(|eb| {
                sift_f2e_pg_read_sec_in_cx(or.record().rel, or.record().part.cast(), tag, cx, &mut len, eb)
            })
            .map(|section| (section, len))
        };
        let (sec, sec_len_v) = read_section(SEC_AGG_TOTALS)?;
        let sec_bytes = opt_slice(sec.cast::<u8>(), sec_len_v as usize);
        let Some((hdr, cols)) = (!sec.is_null()).then(|| sift_agg_totals_validate(sec_bytes, ng)).flatten() else {
            return Ok(false);
        };
        let nl = t.nleaf.max(0) as usize;
        let zs = if nl > 0 {
            sift_pg_f2_storage::storage::part::base::api::sift_part_section(or.record().part, SEC_ZONES)
        } else {
            ptr::null()
        };
        let zsz = size_of::<SiftZone>() as u64;
        if nl > 0
            && (zs.is_null()
                || (*zs.cast::<sift_abi::ffi::CSiftSecDirEntry>()).len != u64::from(part_ncols) * u64::from(ng) * zsz)
        {
            return Ok(false);
        }
        let (leaves, want_kinds, want_scales) =
            (opt_slice(t.leaf, nl), opt_slice(t.want_kind, nl), opt_slice(t.want_scale, nl));
        let binds = opt_slice_mut(t.bind, nl);
        for k in 0..nl {
            let (today, wk, ws) = (leaves[k], want_kinds[k], want_scales[k]);
            let phys = or.leaf(today);
            if phys < 0 || (phys as u32) >= part_ncols || today < 0 || today as usize >= or.columns().len() {
                return Ok(false);
            }
            let def = &or.columns()[today as usize];
            let is_wide = def.lanes > 1;
            let has_path = !def.path_bytes().is_empty();
            let plain = def.parent < 0
                && def.lane == 0
                && !is_wide
                && (def.flags & SIFT_COLD_LOSSY) == 0
                && !has_path
                && def.store == SIFT_COLS_INT
                && if wk == SIFT_AGGTOT_NUM64 {
                    def.col_type == SIFT_COLT_NUMERIC && i32::from(def.scale) == ws
                } else {
                    def.col_type != SIFT_COLT_NUMERIC && def.scale == 0
                };
            if !plain {
                return Ok(false);
            }
            let Some(cr) = sift_agg_totals_find(cols, phys as u16) else {
                return Ok(false);
            };
            if cr.kind != wk || cr.scale != ws || (cr.flags & SIFT_AGGTOT_F_OVERFLOW) != 0 {
                return Ok(false);
            }
            let Some(sums_sl) = sift_agg_totals_col_sums(sec_bytes, hdr, cr) else {
                return Ok(false);
            };
            let col = ptr::from_ref(cr);
            let sums = sums_sl.as_ptr();
            let zlen = u64::from(ng) * zsz;
            let zoff = u64::from(phys as u32) * zlen;
            let zbuf = sift_pg_base::pg::guard(|| {
                let ctx = if t.pcx.is_null() { sift_pg_base::pg::mcxt_current() } else { t.pcx };
                sift_pg_sys::pg::MemoryContextAllocExtended(ctx.cast(), zlen as usize, sift_pg_sys::pg::MCXT_ALLOC_HUGE)
            })?
            .cast::<SiftZone>();
            if !crate::common::call_eb(|eb| {
                sift_f2e_pg_part_read_sec(
                    or.record().rel,
                    or.record().part.cast(),
                    zs.cast(),
                    zoff,
                    zlen,
                    zbuf.cast(),
                    eb,
                )
            })? {
                return Ok(false);
            }
            binds[k] = TotalsLeafBind { col: col.cast(), sums: sums.cast(), zones: zbuf, phys: phys as i16 };
        }
        if nl > 0 && (sec_flags & SIFT_PART_DESC_VARIANT_EXC) != 0 {
            let (ep, elen) = read_section(SEC_VARIANT_EXC)?;
            let stride = size_of::<CVariantExcSummary>() as u64;
            if !ep.is_null() && elen % stride == 0 {
                t.exc = ep;
                t.nexc = (elen / stride) as c_int;
            }
        }
        t.usable = true;
        Ok(true)
    }
}
pub fn sift_agg_totals_try_granule(t: Option<&mut SiftAggTotals>, o: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        totals_phase_visit(4);
        let Some(tr) = t else {
            return Ok(false);
        };
        let or = o;
        if tr.group.is_null() || or.gd().is_none() {
            return Ok(false);
        }
        if !sift_agg_group_takes_cells(tr.group.cast()) {
            return Ok(false);
        }
        if (or.section_flags() & SIFT_PART_DESC_AGG_TOTALS) == 0 {
            return Ok(false);
        }
        if or.has_dead() || or.pend_hit() {
            return Ok(false);
        }
        if or.has_patch() && tr.nleaf > 0 {
            let patch_bloom = or.patch_attnum_bloom();
            let mut agg_bloom = 0u64;
            for &lf in opt_slice(tr.leaf, tr.nleaf as usize) {
                if lf < 0 {
                    return Ok(false);
                }
                let Some(attno) = or.attno(lf).filter(|&a| a > 0) else {
                    return Ok(false);
                };
                agg_bloom |= 1u64 << ((attno as u32) & 63);
            }
            if (patch_bloom & agg_bloom) != 0 {
                return Ok(false);
            }
        }
        for k in 0..or.preds().len() {
            if !or.is_decided(k) {
                return Ok(false);
            }
        }
        let visible = if or.vis() == SIFT_GVIS_HEAP as u32 {
            !tr.vet.is_null()
                && !tr.vis.is_null()
                && sift_agg_preagg_rows_known(tr.vet.cast(), tr.vis.cast(), core::ptr::from_ref(o.record()))
        } else {
            or.vis() == SIFT_GVIS_SETTLED
        };
        if !visible {
            return Ok(false);
        }
        let pgen = or.read_gen();
        if !tr.bound || tr.bound_gen != pgen {
            bind_part(tr, o)?;
        }
        if !tr.usable {
            return Ok(false);
        }
        let nrows = or.granule_rows();
        let gu = or.g() as usize;
        let binds = opt_slice(tr.bind, tr.nleaf.max(0) as usize);
        for b in binds {
            let z = &opt_slice(b.zones, gu + 1)[gu];
            if tr.nexc > 0 && sift_f2_exc_has(tr.exc.cast(), tr.nexc, or.g(), c_int::from(b.phys)) {
                return Ok(false);
            }
            if z.nnull > nrows || (z.nnull < nrows && (z.flags & SIFT_ZONE_NONE) != 0) {
                return Ok(false);
            }
        }
        let na = tr.naggs.max(0) as usize;
        let at_sl = opt_slice(tr.at, na);
        let accs = opt_slice_mut(tr.accs, na);
        for (j, &kind) in opt_slice(tr.agg_kinds, na).iter().enumerate() {
            let mut acc = Acc::default();
            if kind == SAGG_COUNT_STAR {
                acc.n = i64::from(nrows);
            } else {
                let b = &binds[at_sl[j] as usize];
                let z = &opt_slice(b.zones, gu + 1)[gu];
                acc.n = i64::from(nrows - z.nnull);
                if kind == SAGG_SUM || kind == SAGG_AVG {
                    let sm = opt_slice(b.sums, gu + 1)[gu];
                    acc.v0 = sm.lo;
                    acc.v1 = sm.hi;
                } else if kind == SAGG_MIN {
                    acc.v0 = z.min_bits;
                } else if kind == SAGG_MAX {
                    acc.v0 = z.max_bits;
                }
            }
            accs[j] = acc;
        }
        if nrows > 0 || !tr.constant_groups {
            let group = tr.group.cast();
            call_eb(|eb| {
                sift_rs_cells_update(
                    &mut *group,
                    ptr::null(),
                    1,
                    true,
                    ptr::null(),
                    ptr::null(),
                    tr.accs,
                    0,
                    ptr::null(),
                    eb,
                )
            })?;
        }
        if let Some(stats) = tr.stats.cast::<CSiftAggScanStats>().as_mut() {
            stats.rows += u64::from(nrows);
        }
        Ok(true)
    }
}
pub(crate) fn sift_agg_totals_end(t: Option<&mut SiftAggTotals>) -> Result<(), SiftError> {
    let Some(tr) = t else {
        return Ok(());
    };
    unsafe {
        let deleted = if tr.pcx.is_null() { Ok(()) } else { host_mcxt_delete(tr.pcx) };
        host_free_ptr(tr.agg_kinds);
        host_free_ptr(tr.leaf);
        host_free_ptr(tr.at);
        host_free_ptr(tr.want_kind);
        host_free_ptr(tr.want_scale);
        host_free_ptr(tr.accs);
        host_free_ptr(tr.bind);
        host_free_ptr(ptr::from_mut(tr));
        deleted
    }
}
