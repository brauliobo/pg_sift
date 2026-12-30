use crate::abi::agg::CSiftAggBin;
use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::CSiftBatchSel;
use crate::common::{agg_class_of_oid, int_width_of_oid, vec_int_at, vec_is_valid};
use crate::consts::{
    SAGG_AVG, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX,
    SAGG_MIN, SAGG_SUM, SIFT_PACK_MAX_KEYS,
};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
pub use crate::shared::plan::consts::SDB_OK;
use crate::win::tseries::sift_datebin_row;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_exec::par::exec::UnitZoneEntry;
pub use sift_agg_exec::sweep_plan::SweepPlan as RsSweepPlan;
use sift_agg_exec::sweep_plan::{SIFT_PACK_MAX_BYTES, SWEEP_FAR, SweepPlace, SweepUnit, places_of};
use sift_vec::{VEC_LEN, VEC_WORDS};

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
        if sift_datebin_row(v, b.origin, b.stride_us, &mut out) == SDB_OK {
            Some(out)
        } else {
            None
        }
    }
}

unsafe fn wide_sweep_key(spec: *const u8) -> bool {
    unsafe {
        let sp = &*spec.cast::<CSiftAggSpec>();
        if sp.nkeys > SIFT_PACK_MAX_KEYS as i32 {
            return true;
        }
        let mut bytes = 0u32;
        for i in 0..(sp.nkeys as usize) {
            let t = (*sp.key.add(i)).typid;
            let w = u32::from(int_width_of_oid(t));
            if w == 0 {
                return true;
            }
            bytes += w;
        }
        bytes > SIFT_PACK_MAX_BYTES
    }
}

pub unsafe fn sift_rs_sweep_plan_new(
    spec_raw: *const c_void,
    lead_raw: *const CSiftAggSweepLead,
    zones: &[UnitZoneEntry],
    unit_refs: *const u32,
    unit_gs: *const u32,
    n: u32,
    hash_budget: u64,
) -> *mut c_void {
    unsafe {
        if n < 2 {
            return ptr::null_mut();
        }
        let (lead, n_u) = (&*lead_raw, n as usize);
        let mut units = Vec::with_capacity(n_u);
        let (mut total_rows, mut most, mut inexact_units) = (0.0f64, 0u32, 0u32);
        let mut inexact_rows = 0u64;
        let null_p = SweepPlace {
            tier: if lead.nulls_first { 0 } else { 2 },
            u: 0,
        };
        for (i, z) in zones.iter().enumerate() {
            let (r, g) = (*unit_refs.add(i), *unit_gs.add(i));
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
                let ab = if !z.vals {
                    Some((0, 0))
                } else {
                    lead_value(lead.bin, z.min).zip(lead_value(lead.bin, z.max))
                };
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
            return ptr::null_mut();
        }
        let inexact_clamped = inexact_rows.min(u64::from(u32::MAX)) as u32;
        let min_band = if wide_sweep_key(spec_raw.cast()) {
            16_384u64
        } else {
            4_096u64
        };
        if inexact_units > 0 && u64::from(n.min(inexact_clamped)) * min_band > hash_budget {
            return ptr::null_mut();
        }
        let Some(plan) = RsSweepPlan::build(
            lead.desc,
            lead.nulls_first,
            units,
            total_rows,
            inexact_clamped,
        ) else {
            return ptr::null_mut();
        };
        Box::into_raw(Box::new(plan)).cast()
    }
}

pub unsafe extern "C" fn sift_rs_sweep_plan_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsSweepPlan>()) };
}

pub unsafe fn sift_rs_sweep_route_batch(
    p: *mut RsSweepPlan,
    bs: *const CSiftBatchSel,
    v: &CSiftVec,
    bands_out: *mut u32,
    masks_out: *mut u64,
    counts_out: *mut u16,
) -> u32 {
    unsafe {
        let (plan, sel) = (&mut *p, &*bs);
        let bands = sift_pg_base::guard::opt_slice_mut(bands_out, VEC_LEN);
        let masks = sift_pg_base::guard::opt_slice_mut(masks_out, VEC_LEN * VEC_WORDS);
        let counts = sift_pg_base::guard::opt_slice_mut(counts_out, VEC_LEN);
        plan.route_batch_with(
            sel.n_raw,
            &sel.mask,
            |r| vec_is_valid(v, r).then(|| vec_int_at(v, r)),
            bands,
            masks,
            counts,
        )
    }
}

pub unsafe fn sift_rs_sweep_next_unit(
    p: *mut RsSweepPlan,
    ref_out: *mut u32,
    g_out: *mut u32,
) -> bool {
    let plan = unsafe { &*p };
    let Some((r, g)) = plan.next_unit() else {
        return false;
    };
    unsafe {
        *ref_out = r;
        *g_out = g;
    }
    true
}

pub unsafe fn sift_rs_sweep_advance_read(p: *mut RsSweepPlan) {
    unsafe { (*p).advance_read() };
}

pub unsafe fn sift_rs_sweep_band_meta(
    p: *const RsSweepPlan,
    b: u32,
    emit: u32,
    spec_groups_est: u32,
    est_open_out: *mut u32,
    groups_est_out: *mut u32,
) {
    let (est_open, groups_est) = unsafe { (*p).band_meta(b, emit, spec_groups_est) };
    unsafe {
        *est_open_out = est_open;
        *groups_est_out = groups_est;
    }
}

pub unsafe fn sift_rs_sweep_info(
    p: *const RsSweepPlan,
    n_out: *mut u32,
    read_out: *mut u32,
    rows_out: *mut f64,
) {
    unsafe {
        let plan = &*p;
        if !n_out.is_null() {
            *n_out = plan.units.len() as u32;
        }
        sift_pg_base::guard::write_opt(read_out, plan.read as u32);
        sift_pg_base::guard::write_opt(rows_out, plan.total_rows);
    }
}

pub unsafe fn sift_agg_sweep_lead_col(
    spec_raw: *const CSiftAggSpec,
    c_raw: *const CSiftAggCol,
    key: c_int,
    lead_out: *mut CSiftAggSweepLead,
) -> bool {
    unsafe {
        let (spec, c) = (&*spec_raw, &*c_raw);
        let cls = agg_class_of_oid(c.typid);
        if c.src != SAGG_SRC_ATTR
            || c.attno <= 0
            || c.jleaf != 0
            || c.jmember != 0
            || c.derive != 0
            || c.scale != 0
            || (cls != SAGG_C_I32 && cls != SAGG_C_I64)
        {
            return false;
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
                        return false;
                    }
                    lead.bin = ptr::from_ref(b).cast();
                }
            }
        }
        *lead_out = lead;
        true
    }
}

pub unsafe fn sift_rs_sweep_dist_agg(
    spec_raw: *const CSiftAggSpec,
    has_ext: bool,
    par_strategy: c_int,
    any_generic_key: bool,
) -> c_int {
    let spec = unsafe { &*spec_raw };
    let ok = spec.nsets == 0
        && !has_ext
        && spec.nparts == 0
        && spec.topk == 0
        && !spec.rows
        && spec.text_indexoid == 0
        && par_strategy == 0
        && !any_generic_key;
    if !ok {
        return -1;
    }
    let nkeys = spec.nkeys as usize;
    for i in 0..nkeys {
        let cls = agg_class_of_oid(unsafe { (*spec.key.add(i)).typid });
        if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
            return -1;
        }
    }
    let naggs = spec.naggs as usize;
    let mut found = -1i32;
    for (j, a) in unsafe { sift_pg_base::guard::opt_slice(spec.agg, naggs) }
        .iter()
        .enumerate()
    {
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
