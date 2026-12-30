use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;

pub(crate) unsafe fn zones_init_input(
    host: *mut c_void,
    spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    in_out: *mut c_void,
    estate_out: Option<&mut *mut sift_abi::PgExecutorState>,
    params_out: Option<&mut *mut c_void>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut rm = leaf::primitives::RelationGetDescr::new(host.cast());
        pg_try(|eb| rm.call(eb))?;
        let tbl = rm.index1 as u8 != b'i';
        let mut init =
            leaf::custom_scan::AggInputInitRel::new(!tbl, in_out.cast(), host.cast());
        pg_try(|eb| init.call(eb))?;
        let es = if !spec.is_null() {
            let sp = &*spec;
            if !sp.exec.is_null() {
                let ps = *sp.exec.cast::<*mut c_void>();
                if !ps.is_null() {
                    *ps.cast::<*mut c_void>().add(2)
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            }
        } else {
            ptr::null_mut()
        };
        if !es.is_null() {
            let mut bind = leaf::preaggregate::AggInputBind::new(in_out.cast(), es.cast());
            pg_try(|eb| bind.call(eb))?;
        }
        if let Some(eo) = estate_out {
            *eo = es.cast();
        }
        if let Some(po) = params_out {
            *po = if !es.is_null() {
                let mut ec = leaf::preaggregate::EsQueryCxt::new(es.cast());
                let _ = pg_try(|eb| ec.call(eb));
                ec.arg2.cast()
            } else {
                ptr::null_mut()
            };
        }
        Ok(tbl)
    }
}

pub(crate) unsafe fn sift_pg_zones_or_and_ranges(
    host: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    schema: *const sift_abi::handles::SiftColSchema,
    first: *const c_int,
    estate: *mut sift_abi::PgExecutorState,
    params: *mut c_void,
    in_p: *mut c_void,
    clause: *const sift_abi::PgNode,
    z_out: *mut c_void,
    set_out: *mut c_void,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        let mut has_or = false;
        let mut io = leaf::primitives::IsOrclause404::new(clause.cast_mut());
        let _ = pg_try(|eb| io.call(eb));
        if io.flag0 {
            pg_try(|eb| {
                sift_pg_f2_scope::scope::unnest::where_eval::sift_rs_agg_or_zone_test(
                    sift_pg_f2_scope::scope::unnest::where_eval::SiftRsAggOrZoneTestArgs {
                        host,
                        store,
                        schema: schema.cast(),
                        first,
                        estate,
                        or_expr: clause.cast(),
                        out: z_out.cast(),
                        ok_out: &mut has_or,
                        err: eb,
                    },
                )
            })?;
        }
        let mut ro = leaf::preaggregate::AggRangesOf::new(
            clause.cast_mut().cast(),
            params.cast(),
            in_p.cast(),
            set_out.cast(),
        );
        pg_try(|eb| ro.call(eb))?;
        Ok((ro.flag0, has_or))
    }
}

pub(crate) unsafe fn src_index_par_plan(
    irel: *mut HostRel,
    heap: *mut HostRel,
    out: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(|eb| leaf::preaggregate::struct_epoch_hold(irel.cast(), estate.cast(), eb))?;
        let mut ei = leaf::preaggregate::EsQueryCxt::new(estate.cast());
        let _ = pg_try(|eb| ei.call(eb));
        let mut is = leaf::custom_scan::IndexBeginscan {
            arg0: heap.cast(),
            arg1: irel.cast(),
            arg2: ei.arg1.cast(),
            ..Default::default()
        };
        pg_try(|eb| is.call(eb))?;
        let scan = is.arg0;
        let mut rs = leaf::preaggregate::IndexRescan::new(scan.cast());
        let _ = pg_try(|eb| rs.call(eb));
        let mut sr = leaf::custom_scan::F2ScanSetScopeRouter::new(
            scan.cast(),
            ptr::null_mut::<u8>().cast(),
            out.cast(),
        );
        let _ = pg_try(|eb| sr.call(eb));
        let mut es = leaf::custom_scan::IndexEndscan::new(scan.cast());
        let _ = pg_try(|eb| es.call(eb));
        Ok(())
    }
}

pub(crate) unsafe fn src_fetch_tid_attrs(
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    tag: u64,
    atts: *const i16,
    vals: *mut usize,
    nulls: *mut bool,
    n: usize,
) -> Result<bool, SiftError> {
    unsafe {
        let mut a = leaf::preaggregate::F2TidSet {
            value0: tag,
            arg0: heap.cast(),
            arg1: snap.cast(),
            arg2: slot.cast(),
            ..Default::default()
        };
        pg_try(|eb| a.call(eb))?;
        if !a.flag0 {
            return Ok(false);
        }
        let att_sl = opt_slice(atts, n);
        let val_sl = opt_slice_mut(vals, n);
        let null_sl = opt_slice_mut(nulls, n);
        for ((&att, v), nl) in att_sl.iter().zip(val_sl.iter_mut()).zip(null_sl.iter_mut()) {
            let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(att), slot.cast());
            pg_try(|eb| ga.call(eb))?;
            *v = ga.value0 as usize;
            *nl = ga.flag0;
        }
        Ok(true)
    }
}

pub(crate) fn sift_pg_topn_phase_and_cap(which: c_int) -> u32 {
    if which == 0 || which == 4 {
        let mut cap = 6;
        unsafe {
            if which == 0 {
                leaf::primitives::phase_inputs(&mut cap, ptr::null_mut());
            } else {
                leaf::primitives::value(&mut cap, ptr::null_mut());
            }
        }
        return cap;
    }
    if (1..=3).contains(&which) {
        let mut a = leaf::primitives::LeafAPhaseVisit {
            index0: 64 + which,
        };
        unsafe { a.call(ptr::null_mut()) };
    }
    0
}
