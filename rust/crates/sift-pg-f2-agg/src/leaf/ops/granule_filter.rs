use core::ffi::c_void;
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
        let base_idx = if spec_ref.is_table { None } else { Some(&mut *base.as_ptr()) };
        let (mut full_days, mut window_days, mut span_days) = (0.0, 0.0, 0.0);
        let ok = sift_pg_base::pg::pg_try_call(|| {
            crate::map::cohort_kmap::sift_agg_spec_range_days(
                root,
                rel.and_then(|r| r.as_ptr().as_mut()),
                heap.as_ptr().as_mut(),
                base_idx,
                Some(&*ptr::from_ref(spec_ref).cast()),
                Some(&mut full_days),
                Some(&mut window_days),
                Some(&mut span_days),
            )
        })?;
        if !ok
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
            let ix_oid = sift_pg_base::guard::opt_slice(ix.cast::<u32>(), 2)[1];
            ix_a.oid1 = ix_oid;
            ix_a.index0 = 1; // AccessShareLock
            pg_try(|eb| ix_a.call(eb))?;
            let idx_rel = ix_a.arg0;
            let da_res = sift_pg_base::pg::pg_try_call(|| {
                crate::preagg::core::cost_memo::sift_agg_derived_preagg_catalog_def(
                    heap,
                    &*idx_rel.cast::<HostRel>(),
                    base,
                )
            });
            let mut cl = leaf::primitives::IndexClose::new(1, idx_rel.cast());
            let cl_res = pg_try(|eb| cl.call(eb));
            let def = match (da_res, cl_res) {
                (Ok(d), Ok(())) => d,
                (Err(e), _) | (_, Err(e)) => return Err(e),
            };
            if !def.is_null() {
                let def_r = &*def.cast::<crate::preagg::core::abi::CSiftPreaggIndexSpec>();
                if def_r.plan.ncubes > 0 && def_r.lookup_decl.is_null() && def_r.group_leaf == group_leaf {
                    let is_month = crate::map::cohort_kmap::sift_preagg_plan_is_month_only(def.cast());
                    if month_oid == 0 && is_month {
                        month_oid = ix_oid;
                    } else if day_oid == 0 && !is_month {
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
                if super::preagg_direct::veto_reason(vl.as_ref(), check_oid)
                    .is_some_and(|r| r.to_bytes() == b"cube_cost_exceeds_raw")
                {
                    return Ok(());
                }
            }
            let mut kept: *mut sift_abi::PgList = ptr::null_mut();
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
