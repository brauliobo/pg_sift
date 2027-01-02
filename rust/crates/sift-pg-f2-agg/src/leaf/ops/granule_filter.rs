use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
pub fn sift_rs_map_month_day_pair(
    root: Option<&mut sift_abi::HostPlannerInfo>,
    rel: Option<&sift_abi::HostRelOptInfo>,
    heap: &HostRel,
    base: &HostRel,
    spec: Option<&sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec>,
    indexes: Option<&sift_abi::PgList>,
    rows: f64,
    veto_io: Option<&mut *mut sift_abi::PgList>,
    cover_share_out: Option<&mut f64>,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        *out = 0;
        let Some(spec_ref) = spec.filter(|_| rows > 0.0) else {
            return Ok(());
        };
        let base_idx = if spec_ref.is_table { ptr::null_mut() } else { base.as_ptr() };
        let mut rd = leaf::preaggregate::AggSpecRangeDays::new(
            root.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            rel.map_or(ptr::null_mut(), sift_abi::HostRelOptInfo::as_ptr).cast(),
            heap.as_ptr().cast(),
            base_idx.cast(),
            ptr::from_ref(spec_ref).cast_mut().cast(),
        );
        pg_try(|eb| rd.call(eb))?;
        let (full_days, window_days) = (rd.cost0, rd.cost1);
        if !rd.flag0
            || window_days <= 0.0
            || full_days <= 0.0
            || full_days >= window_days
            || full_days <= (window_days - full_days)
        {
            return Ok(());
        }
        let group_leaf = (&*spec_ref.ext).elem.group_leaf;
        let mut month_oid = 0u32;
        let mut day_oid = 0u32;
        let indexes_p = indexes.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut());
        for ix in list_iter_ptr::<c_void>(indexes_p.cast()) {
            if month_oid != 0 && day_oid != 0 {
                break;
            }
            let mut ix_a = leaf::primitives::IndexOpen::default();
            let ix_oid = core::ptr::read_unaligned(ix.cast::<u32>().add(1));
            ix_a.oid1 = ix_oid;
            ix_a.index0 = 1; // AccessShareLock
            pg_try(|eb| ix_a.call(eb))?;
            let idx_rel = ix_a.arg0;
            let mut da = leaf::preaggregate::AggDerivedPreaggCatalogDef::new(
                heap.as_ptr().cast(),
                idx_rel.cast(),
                base.as_ptr().cast(),
            );
            let da_res = pg_try(|eb| da.call(eb));
            let def = da.arg0;
            let mut cl = leaf::primitives::IndexClose::new(1, idx_rel.cast());
            let cl_res = pg_try(|eb| cl.call(eb));
            da_res.and(cl_res)?;
            if !def.is_null() {
                let def_r = &*def.cast::<crate::preagg::core::abi::CSiftPreaggIndexSpec>();
                if def_r.plan.ncubes > 0 && def_r.lookup_decl.is_null() && def_r.group_leaf == group_leaf {
                    let mut ma = leaf::preaggregate::PreaggPlanIsMonthOnly::new(def.cast());
                    pg_try(|eb| ma.call(eb))?;
                    if month_oid == 0 && ma.flag0 {
                        month_oid = ix_oid;
                    } else if day_oid == 0 && !ma.flag0 {
                        day_oid = ix_oid;
                    }
                }
            }
        }
        if month_oid == 0 || day_oid == 0 {
            return Ok(());
        }
        if let Some(veto_slot) = veto_io.filter(|v| !(**v).is_null()) {
            let vl = *veto_slot;
            for check_oid in [month_oid, day_oid] {
                let mut va = leaf::preaggregate::PreaggVetoReason::new(check_oid, vl.cast());
                pg_try(|eb| va.call(eb))?;
                if !va.arg0.is_null()
                    && (core::ffi::CStr::from_ptr(va.arg0.cast::<c_char>()).to_bytes()) == b"cube_cost_exceeds_raw"
                {
                    return Ok(());
                }
            }
            let mut kept: *mut c_void = ptr::null_mut();
            for entry in list_iter_ptr::<c_void>(vl.cast()) {
                let mut iv = leaf::primitives::IntVal::new(
                    (list_iter_ptr::<c_void>(entry.cast())).next().unwrap_or(ptr::null_mut()).cast(),
                );
                pg_try(|eb| iv.call(eb))?;
                let oid = iv.index0 as u32;
                if oid == month_oid || oid == day_oid {
                    continue;
                }
                let mut ap = leaf::primitives::Lappend::new(kept.cast(), entry);
                pg_try(|eb| ap.call(eb))?;
                kept = ap.arg0.cast();
            }
            *veto_slot = kept.cast();
        }
        if let Some(cs) = cover_share_out {
            *cs = full_days / window_days;
        }
        *out = month_oid;
        Ok(())
    }
}
