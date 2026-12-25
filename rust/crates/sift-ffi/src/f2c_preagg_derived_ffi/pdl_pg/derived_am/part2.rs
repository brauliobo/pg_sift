//! Split submodule of `pdl_pg::derived_am`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_check_base_alter(heap: *mut c_void, base: *mut c_void) {
    pg_call(|| {
        let mut cb = |base_rel: *mut c_void, oid: u32| -> Result<(), SiftError> {
            let derived = rel_open_op(2, oid, PDL_ACCESS_SHARE_LOCK, false)?;
            let ops = derived_ops_rs(derived)?;
            let mut cand = derived_bound_rs(heap, derived, base_rel)?;
            let why_str: Option<String> = if cand.rel.is_null() {
                Some("the new base definition no longer covers the derived index".to_owned())
            } else if !(unsafe { (*ops).base_error }).is_null() {
                let p = call_ops_base_error(ops, heap, derived, &cand)?;
                if p.is_null() {
                    None
                } else {
                    Some(unsafe { cstr_to_str(p) }.to_owned())
                }
            } else if unsafe { (*ops).prepare }.is_some() {
                if call_ops_prepare(ops, heap, derived, &cand, false)?.is_null() {
                    Some(
                        "the new base definition does not satisfy the derived index requirements"
                            .to_owned(),
                    )
                } else {
                    None
                }
            } else if !(unsafe { (*ops).validate }).is_null() {
                if !call_ops_validate(ops, derived, &cand, false)? {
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
            bms_free_pg(cand.required)?;
            if let Some(why) = why_str {
                let dname = rel_name(derived);
                let bname = rel_name(base_rel);
                rel_close_op(3, derived, PDL_ACCESS_SHARE_LOCK)?;
                ereport_err(
                    PDL_ERR_INVALID_OBJ_DEF,
                    &format!(
                        "cannot alter index \"{bname}\": dependent index \"{dname}\" is incompatible with the new definition"
                    ),
                    Some(&why),
                    None,
                )?;
            }
            rel_close_op(3, derived, PDL_ACCESS_SHARE_LOCK)
        };
        let _ = visit_derived_deps(base, Some(&mut cb))?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_flush_requests() {
    pg_call(|| {
        f2c_phase_visit(156);
        let mut demand = unsafe { core::mem::zeroed::<SiftDerivedDemand>() };
        if !unsafe { sift_derived_demand_next(0, &mut demand) } {
            return Ok(());
        }
        let push = call_a(6, &[], &[], &[15, 0])?;
        let res = (|| -> Result<(), SiftError> {
            loop {
                let base = rel_open_op(6, demand.base, PDL_ACCESS_SHARE_LOCK, false)?;
                if !base.is_null() {
                    let r = (|| -> Result<(), SiftError> {
                        if demand.journal {
                            preagg_request_lookup_rs(base)?;
                        }
                        if demand.changes != 0 {
                            let mut live = 0u64;
                            let mut have_live = false;
                            let changes = demand.changes;
                            let dirty = demand.dirty;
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
                    let _ = rel_close_op(5, base, PDL_ACCESS_SHARE_LOCK);
                    r?;
                }
                if !unsafe { sift_derived_demand_next(demand.base, &mut demand) } {
                    break;
                }
            }
            Ok(())
        })();
        let _ = call_a(6, &[], &[], &[15, 1]);
        res
    });
}
