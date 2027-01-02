use crate::two::core::abi::{
    CSiftTwoExtPlan, CTwoPsStep, CTwoUnRun, TWO_SAGG_SRC_DIM, TWO_SAGG_SRC_ELEM, TWO_STAR_MAX_KEYS,
};
use crate::two::core::pg::{sift_f2pg_two_list_nth_ptr, sift_f2pg_two_ps_inspect};
use sift_f2_agg::two_preagg::derived_keys::{
    ConstEqPred, DerivedKeySlotInput, const_entity_pred_matches, match_derived_key_slots, plan_entity_key_match,
};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListHdr;
use sift_pg_f2_storage::host::GranuleOffer;
fn entity_scan_pk_eq(
    mut ps: Option<core::ptr::NonNull<sift_pg_sys::pg::PlanState>>,
    mut pslot: i16,
    h: &SiftDerivedListHdr,
    paramno: i32,
    val_out: Option<&mut i64>,
) -> Result<bool, SiftError> {
    unsafe {
        for _depth in 0..16 {
            let mut step = CTwoPsStep::default();
            sift_f2pg_two_ps_inspect(
                ps.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr),
                pslot,
                pslot,
                h,
                true,
                paramno,
                &mut step,
            )?;
            match step.kind {
                2 => {
                    ps = core::ptr::NonNull::new(step.child.cast());
                    pslot = step.next_p;
                }
                4 => {
                    if let Some(v) = val_out {
                        *v = step.pk_val;
                    }
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }
        let mut step = CTwoPsStep::default();
        sift_f2pg_two_ps_inspect(
            ps.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr),
            pslot,
            pslot,
            h,
            true,
            paramno,
            &mut step,
        )?;
        if step.kind == 4 {
            if let Some(v) = val_out {
                *v = step.pk_val;
            }
            return Ok(true);
        }
        Ok(false)
    }
}
fn base_pair_matches(
    ps: Option<core::ptr::NonNull<sift_pg_sys::pg::PlanState>>,
    kslot: i16,
    pslot: i16,
    h: &SiftDerivedListHdr,
) -> Result<bool, SiftError> {
    unsafe {
        let mut step = CTwoPsStep::default();
        sift_f2pg_two_ps_inspect(
            ps.map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr),
            kslot,
            pslot,
            h,
            false,
            -1,
            &mut step,
        )?;
        match step.kind {
            1 => {
                if step.nplans <= 0 || step.plans.is_null() {
                    return Ok(false);
                }
                for &child in sift_pg_base::guard::opt_slice(step.plans, step.nplans as usize) {
                    if !base_pair_matches(core::ptr::NonNull::new(child.cast()), kslot, pslot, h)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            2 => base_pair_matches(core::ptr::NonNull::new(step.child.cast()), step.next_k, step.next_p, h),
            3 => {
                for i in 0..(step.nparams.clamp(0, 16) as usize) {
                    if entity_scan_pk_eq(
                        core::ptr::NonNull::new(step.child.cast()),
                        step.next_p,
                        h,
                        step.paramnos[i],
                        None,
                    )? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            4 => Ok(true),
            _ => Ok(false),
        }
    }
}
fn entity_key_matches(
    u: &CTwoUnRun,
    ext: &CSiftTwoExtPlan,
    o: &GranuleOffer<'_>,
    h: &SiftDerivedListHdr,
    key: &CSiftAggCol,
) -> Result<bool, SiftError> {
    unsafe {
        let dim = if key.src == TWO_SAGG_SRC_DIM { Some(&(*u.x).dim[key.dim as usize]) } else { None };
        let fk_leaf = match dim {
            Some(d) if d.nkeys > 0 => {
                let fslot = (*u.pipe).fslot[key.dim as usize][0] as usize;
                sift_pg_base::guard::opt_slice(u.cols, fslot + 1)[fslot].leaf
            }
            _ => -1,
        };
        let fk_phys = if fk_leaf >= 0 { o.leaf(fk_leaf) } else { -1 };
        let plan = plan_entity_key_match(
            ext.mapping_entity_dim,
            ext.lookup_dims,
            key.src as u8,
            key.dim,
            dim.map_or(0, |d| d.mode),
            dim.map_or(0, |d| d.null_safe),
            dim.map_or(0, |d| d.nkeys),
            fk_leaf,
            fk_phys,
            i32::from(h.fk_leaf),
        ) as u8;
        if plan == 0 {
            return Ok(false);
        }
        let Some(dr) = dim else {
            return Ok(false);
        };
        let ps = sift_f2pg_two_list_nth_ptr(ext.dead_lookup.dim_states.cast::<sift_abi::PgList>().as_ref(), key.dim);
        if plan == 1 {
            let mut pk_val = 0i64;
            if !entity_scan_pk_eq(
                core::ptr::NonNull::new(ps.cast()),
                dr.pcol[key.slot as usize],
                h,
                -1,
                Some(&mut pk_val),
            )? || u.ps.npred <= 0
            {
                return Ok(false);
            }
            let np = u.ps.npred as usize;
            let mut preds = Vec::with_capacity(np);
            for p in sift_pg_base::guard::opt_slice(u.ps.pred, np) {
                let (isnull, overflow, val_i64) = if p.nvals > 0 && !p.vals.is_null() {
                    let v0 = &*p.vals;
                    (v0.isnull, v0.overflow, v0.v.i)
                } else {
                    (false, false, 0)
                };
                preds.push(ConstEqPred {
                    op: p.op,
                    nvals: p.nvals,
                    isnull,
                    overflow,
                    phys_leaf: o.leaf(p.col),
                    val_i64,
                });
            }
            return Ok(const_entity_pred_matches(&preds, i32::from(h.fk_leaf), pk_val));
        }
        for k in 0..(dr.nkeys.max(0) as usize) {
            if dr.kres[k] == 0
                && base_pair_matches(core::ptr::NonNull::new(ps.cast()), dr.kcol[k], dr.pcol[key.slot as usize], h)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_derived_keys_match(u: &CTwoUnRun, ext: &CSiftTwoExtPlan, o: &GranuleOffer<'_>, h: &SiftDerivedListHdr,) -> Result<bool, SiftError> => {
    {
        let dl = &ext.dead_lookup;
        let e = &(*u.x).elem;
        let dim = &(*u.x).dim[ext.dead_left_dim as usize];
        let nk = dim.nkeys.clamp(0, TWO_STAR_MAX_KEYS as i32) as usize;
        let mut slots = [DerivedKeySlotInput { att: 0, src: 0, typid: 0, phys_leaf: -1 }; TWO_STAR_MAX_KEYS];
        for k in 0..nk {
            let key = &dl.key[k];
            let raw = if key.src == TWO_SAGG_SRC_ELEM { e.col_leaf[key.slot as usize] } else { -1 };
            slots[k] = DerivedKeySlotInput {
                att: dl.plan.key_attnum[k],
                src: key.src as u8,
                typid: key.typid,
                phys_leaf: if raw >= 0 { o.leaf(raw) } else { -1 },
            };
        }
        let Some(entity_idx) = match_derived_key_slots(
            dim.null_safe,
            h.lk_attr_attnum,
            h.lk_key_attnum,
            h.raw_key_leaf.map(i32::from),
            &slots[..nk],
        ) else {
            return Ok(false);
        };
        entity_key_matches(u, ext, o, h, &dl.key[entity_idx])
    }
    };
}
