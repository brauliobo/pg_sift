use crate::preagg::pdl::derived_am::*;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_check_base_alter(
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
) {
    unsafe {
        pg_call(|| {
            let mut cb = |base_rel: *mut c_void, oid: u32| -> Result<(), SiftError> {
                let derived = sift_pdl_pg_index_open(
                    u64::from(oid),
                    PDL_ACCESS_SHARE_LOCK,
                    u64::from(false),
                )?;
                let ops = derived_ops_rs(derived)?;
                let mut cand = derived_bound_rs(heap, derived.cast(), base_rel.cast())?;
                let why_str: Option<String> = if cand.rel.is_null() {
                    Some("the new base definition no longer covers the derived index".to_owned())
                } else if !((*ops).base_error).is_null() {
                    let p = call_ops_base_error(ops, heap, derived.cast(), &cand)?;
                    if p.is_null() {
                        None
                    } else {
                        Some(cstr_to_str(p).to_owned())
                    }
                } else if ((*ops).prepare).is_some() {
                    if call_ops_prepare(ops, heap, derived.cast(), &cand, false)?.is_null() {
                        Some(
                        "the new base definition does not satisfy the derived index requirements"
                            .to_owned(),
                    )
                    } else {
                        None
                    }
                } else if !((*ops).validate).is_null() {
                    if !call_ops_validate(ops, derived.cast(), &cand, false)? {
                        Some(
                        "the new base definition does not satisfy the derived index requirements"
                            .to_owned(),
                    )
                    } else {
                        None
                    }
                } else {
                    None
                };
                if !cand.leaf.is_null() {
                    pfree_pg(cand.leaf.cast())?;
                    cand.leaf = ptr::null_mut();
                }
                bms_free_pg(cand.required.cast())?;
                if let Some(why) = why_str {
                    let dname = rel_name(derived);
                    let bname = rel_name(base_rel);
                    sift_pdl_pg_index_close(derived, PDL_ACCESS_SHARE_LOCK)?;
                    ereport_err(
                        PDL_ERR_INVALID_OBJ_DEF,
                        &format!(
                            "cannot alter index \"{bname}\": dependent index \"{dname}\" is incompatible with the new definition"
                        ),
                        Some(&why),
                        None,
                    )?;
                }
                sift_pdl_pg_index_close(derived, PDL_ACCESS_SHARE_LOCK)
            };
            let _ = visit_derived_deps(base, Some(&mut cb))?;
            Ok(())
        });
    }
}
pub unsafe fn sift_derived_flush_requests() {
    pg_call(|| {
        f2c_phase_visit(156);
        let mut demand = SiftDerivedDemand::default();
        if !sift_derived_demand_next(0, &mut demand) {
            return Ok(());
        }
        sift_pdl_pg_push_active_snapshot(core::ptr::null_mut())?;
        let res = (|| -> Result<(), SiftError> {
            loop {
                let base =
                    sift_pdl_pg_try_relation_open(u64::from(demand.base), PDL_ACCESS_SHARE_LOCK)?;
                if !base.is_null() {
                    let r = (|| -> Result<(), SiftError> {
                        if demand.journal {
                            preagg_request_lookup_rs(base)?;
                        }
                        if demand.changes != 0 {
                            let (mut live, mut have_live) = (0u64, false);
                            let (changes, dirty) = (demand.changes, demand.dirty);
                            let mut cb = |b: *mut c_void, oid: u32| {
                                request_derived_index(
                                    b,
                                    oid,
                                    changes,
                                    dirty,
                                    &mut live,
                                    &mut have_live,
                                )
                            };
                            let _ = visit_derived_deps(base, Some(&mut cb))?;
                        }
                        Ok(())
                    })();
                    let _ = sift_pdl_pg_relation_close(base, PDL_ACCESS_SHARE_LOCK);
                    r?;
                }
                if !sift_derived_demand_next(demand.base, &mut demand) {
                    break;
                }
            }
            Ok(())
        })();
        let _ = sift_pdl_pg_pop_active_snapshot();
        res
    });
}
