use crate::abi::agg::CSiftAggBin;
use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::CSiftBatchSel;
use crate::common::{agg_class_of_oid, int_width_of_oid, vec_int_at, vec_is_valid};
use crate::consts::{
    SAGG_AVG, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SIFT_PACK_MAX_KEYS,
};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
pub use crate::shared::plan::consts::SDB_OK;
use crate::win::tseries::sift_datebin_row;
use core::ffi::c_int;
use core::ptr;
use sift_agg_exec::par::exec::UnitZoneEntry;
pub use sift_agg_exec::sweep_plan::SweepPlan as RsSweepPlan;
use sift_agg_exec::sweep_plan::{SIFT_PACK_MAX_BYTES, SWEEP_FAR, SweepPlace, SweepUnit, places_of};

/// C-ABI mirror of `SiftAggSweepLead` (`src/agg/ffi.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSweepLead {
    pub key: c_int,
    pub agg: c_int,
    pub attno: i16,
    pub _pad0: [u8; 6],
    pub bin: *const u8,
    pub desc: bool,
    pub nulls_first: bool,
    pub _pad1: [u8; 6],
    pub value_rows: f64,
}
sift_pg_base::from_zeros!(CSiftAggSweepLead);

unsafe fn lead_value(bin: *const u8, v: i64) -> Option<i64> {
    unsafe {
        if bin.is_null() {
            return Some(v);
        }
        let b = &*bin.cast::<CSiftAggBin>();
        let mut out = v;
        if sift_datebin_row(v, b.origin, b.stride_us, &mut out) == SDB_OK { Some(out) } else { None }
    }
}

fn wide_sweep_key(spec: &CSiftAggSpec) -> bool {
    if spec.keys.count() > SIFT_PACK_MAX_KEYS as i32 {
        return true;
    }
    let mut bytes = 0u32;
    for key in spec.keys.iter() {
        let width = int_width_of_oid(key.typid);
        if width == 0 {
            return true;
        }
        bytes += u32::from(width);
    }
    bytes > SIFT_PACK_MAX_BYTES
}

pub(crate) unsafe fn sift_rs_sweep_plan_new(
    spec: &CSiftAggSpec,
    lead: &CSiftAggSweepLead,
    zones: &[UnitZoneEntry],
    unit_refs: &[u32],
    unit_gs: &[u32],
    hash_budget: u64,
) -> Option<RsSweepPlan> {
    unsafe {
        let n = zones.len() as u32;
        let mut units = Vec::with_capacity(zones.len());
        let (mut total_rows, mut most, mut inexact_units) = (0.0f64, 0u32, 0u32);
        let mut inexact_rows = 0u64;
        let null_p = SweepPlace { tier: if lead.nulls_first { 0 } else { 2 }, u: 0 };
        for (i, z) in zones.iter().enumerate() {
            let (r, g) = (unit_refs[i], unit_gs[i]);
            let nnull = z.nnull.min(z.rows - z.loose.min(z.rows));
            let mut u = SweepUnit {
                ref_idx: r,
                g,
                rows: z.rows,
                lrows: 0,
                exact: false,
                lo: SweepPlace { tier: 0, u: 0 },
                dlo: -SWEEP_FAR,
                dhi: SWEEP_FAR,
                llo: 0.0,
                lhi: 0.0,
            };
            if z.exact {
                let ab =
                    if !z.vals { Some((0, 0)) } else { lead_value(lead.bin, z.min).zip(lead_value(lead.bin, z.max)) };
                let lab = if z.loose == 0 {
                    Some((0, 0))
                } else {
                    lead_value(lead.bin, z.lmin).zip(lead_value(lead.bin, z.lmax))
                };
                if let (Some((a, b)), Some((la, lb))) = (ab, lab) {
                    u.exact = true;
                    u.rows = z.rows - nnull - z.loose;
                    u.lrows = z.loose;
                    u.lo = null_p;
                    u.dlo = null_p.as_f64();
                    u.dhi = u.dlo;
                    if z.vals {
                        let (lo, dlo, dhi) = places_of(lead.desc, a, b);
                        u.lo = lo;
                        u.dlo = dlo;
                        u.dhi = dhi;
                    }
                    if z.loose > 0 {
                        let (llo_p, llo, lhi) = places_of(lead.desc, la, lb);
                        u.llo = llo;
                        u.lhi = lhi;
                        if !z.vals || llo_p.cmp_place(u.lo) == core::cmp::Ordering::Less {
                            u.lo = llo_p;
                        }
                    }
                    if nnull > 0 && lead.nulls_first {
                        u.lo = null_p;
                    }
                }
            }
            total_rows += f64::from(z.rows);
            most = most.max(z.rows);
            if !u.exact {
                inexact_units += 1;
                inexact_rows += u64::from(u.rows) + u64::from(u.lrows);
            }
            units.push(u);
        }
        if lead.value_rows > f64::from(most) {
            return None;
        }
        let inexact_clamped = inexact_rows.min(u64::from(u32::MAX)) as u32;
        let min_band = if wide_sweep_key(spec) { 16_384u64 } else { 4_096u64 };
        if inexact_units > 0 && u64::from(n.min(inexact_clamped)) * min_band > hash_budget {
            return None;
        }
        RsSweepPlan::build(lead.desc, lead.nulls_first, units, total_rows, inexact_clamped)
    }
}
pub(crate) unsafe fn route_batch(
    plan: &mut RsSweepPlan,
    sel: &CSiftBatchSel,
    v: &CSiftVec,
    bands: &mut [u32],
    masks: &mut [u64],
    counts: &mut [u16],
) -> u32 {
    plan.route_batch_with(
        sel.n_raw,
        &sel.mask,
        |r| unsafe { vec_is_valid(v, r).then(|| vec_int_at(v, r)) },
        bands,
        masks,
        counts,
    )
}

pub fn sift_agg_sweep_lead_col(spec: &CSiftAggSpec, c: &CSiftAggCol, key: c_int) -> Option<CSiftAggSweepLead> {
    let cls = agg_class_of_oid(c.typid);
    if c.src != SAGG_SRC_ATTR
        || c.attno <= 0
        || c.jleaf != 0
        || c.jmember != 0
        || c.derive != 0
        || c.scale != 0
        || (cls != SAGG_C_I32 && cls != SAGG_C_I64)
    {
        return None;
    }
    let mut lead = CSiftAggSweepLead {
        key,
        agg: -1,
        attno: c.attno as i16,
        _pad0: [0; 6],
        bin: ptr::null(),
        desc: false,
        nulls_first: false,
        _pad1: [0; 6],
        value_rows: 0.0,
    };
    if key >= 0 {
        for b in &spec.bin[..(spec.nbins as usize)] {
            if b.key == key {
                if b.status != SDB_OK || b.date_source {
                    return None;
                }
                lead.bin = ptr::from_ref(b).cast();
            }
        }
    }
    Some(lead)
}

pub fn sift_rs_sweep_dist_agg(spec: &CSiftAggSpec, any_generic_key: bool) -> c_int {
    let ok = spec.sets.count() == 0
        && spec.ext.is_null()
        && spec.parts.is_empty()
        && spec.topk == 0
        && !spec.rows
        && spec.text_indexoid == 0
        && spec.par_strategy == 0
        && !any_generic_key;
    if !ok {
        return -1;
    }
    let nkeys = spec.keys.len();
    for i in 0..nkeys {
        let cls = agg_class_of_oid(spec.keys[i].typid);
        if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
            return -1;
        }
    }
    let naggs = spec.calls.len();
    let mut found = -1i32;
    for (j, a) in (&spec.calls[..naggs]).iter().enumerate() {
        if a.kind == SAGG_COUNT_DISTINCT && a.nxcols == 0 && found < 0 {
            found = j as i32;
        } else {
            let oe = match a.kind {
                SAGG_COUNT_STAR | SAGG_COUNT => true,
                SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX => {
                    let cls = agg_class_of_oid(a.arg.typid);
                    (cls == SAGG_C_I32 || cls == SAGG_C_I64) && a.arg.derive == 0
                }
                _ => false,
            };
            if !oe {
                return -1;
            }
        }
    }
    found
}
