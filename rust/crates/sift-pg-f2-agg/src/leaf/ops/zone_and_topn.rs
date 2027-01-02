use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;

pub(crate) fn zones_init_input<I>(
    host: &HostRel,
    spec: Option<&sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec>,
    in_out: &mut I,
    estate_out: Option<&mut *mut sift_abi::PgExecutorState>,
    params_out: Option<&mut *mut c_void>,
) -> Result<bool, SiftError> {
    let host = host.as_ptr();
    let in_out = ptr::from_mut(in_out);
    unsafe {
        let mut rm = leaf::primitives::RelationGetDescr::new(host.cast());
        pg_try(|eb| rm.call(eb))?;
        let tbl = rm.index1 as u8 != b'i';
        let mut init = leaf::custom_scan::AggInputInitRel::new(!tbl, in_out.cast(), host.cast());
        pg_try(|eb| init.call(eb))?;
        let es = spec
            .filter(|sp| !sp.exec.is_null())
            .map(|sp| *sp.exec.cast::<*mut c_void>())
            .filter(|ps| !ps.is_null())
            .map_or(ptr::null_mut(), |ps| sift_pg_base::guard::opt_slice(ps.cast::<*mut c_void>(), 3)[2]);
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
                pg_try(|eb| ec.call(eb))?;
                ec.arg2.cast()
            } else {
                ptr::null_mut()
            };
        }
        Ok(tbl)
    }
}

pub(crate) fn sift_pg_zones_or_and_ranges<I, Z, S>(
    host: &HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    schema: &sift_abi::handles::SiftColSchema,
    first: Option<&c_int>,
    estate: Option<&sift_abi::PgExecutorState>,
    params: Option<&mut c_void>,
    in_p: &mut I,
    clause: &sift_abi::PgNode,
    z_out: &mut Z,
    set_out: &mut S,
) -> Result<(bool, bool), SiftError> {
    let clause_p = ptr::from_ref(clause).cast_mut();
    unsafe {
        let mut has_or = false;
        let mut io = leaf::primitives::IsOrclause404::new(clause_p);
        pg_try(|eb| io.call(eb))?;
        if io.flag0 {
            pg_try(|eb| {
                sift_pg_f2_scope::scope::unnest::where_eval::sift_rs_agg_or_zone_test(
                    sift_pg_f2_scope::scope::unnest::where_eval::SiftRsAggOrZoneTestArgs {
                        host: host.as_ptr().cast(),
                        store: store.map_or(ptr::null(), ptr::from_ref),
                        schema: ptr::from_ref(schema).cast(),
                        first: first.map_or(ptr::null(), ptr::from_ref),
                        estate,
                        or_expr: clause_p.cast(),
                        out: ptr::from_mut(z_out).cast(),
                        ok_out: &mut has_or,
                        err: eb,
                    },
                )
            })?;
        }
        let mut ro = leaf::preaggregate::AggRangesOf::new(
            clause_p,
            params.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            ptr::from_mut(in_p).cast(),
            ptr::from_mut(set_out).cast(),
        );
        pg_try(|eb| ro.call(eb))?;
        Ok((ro.flag0, has_or))
    }
}

pub(crate) fn src_index_par_plan<O>(
    irel: &HostRel,
    heap: &HostRel,
    out: &mut O,
    estate: &sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    let (irel, heap, estate) = (irel.as_ptr(), heap.as_ptr(), ptr::from_ref(estate).cast_mut());
    unsafe {
        pg_try(|eb| leaf::preaggregate::struct_epoch_hold(irel.cast(), estate.cast(), eb))?;
        let mut ei = leaf::preaggregate::EsQueryCxt::new(estate.cast());
        pg_try(|eb| ei.call(eb))?;
        let mut is = leaf::custom_scan::IndexBeginscan {
            arg0: heap.cast(),
            arg1: irel.cast(),
            arg2: ei.arg1.cast(),
            ..Default::default()
        };
        pg_try(|eb| is.call(eb))?;
        let scan = is.arg0;
        let mut rs = leaf::preaggregate::IndexRescan::new(scan.cast());
        pg_try(|eb| rs.call(eb))?;
        sift_pg_base::pg::pg_try_call(|| {
            crate::scan::fetch_part::sift_f2_scan_set_scope_router(scan.cast(), ptr::null());
            sift_pg_f2_storage::storage::root::scan::par::sift_f2_par_plan_build(
                scan.cast(),
                ptr::from_mut(out).cast(),
            );
        })?;
        let mut es = leaf::custom_scan::IndexEndscan::new(scan.cast());
        pg_try(|eb| es.call(eb))?;
        Ok(())
    }
}

pub(crate) fn src_fetch_tid_attrs(
    heap: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    slot: &sift_abi::HostSlot,
    tag: u64,
    atts: &[i16],
    vals: &mut [usize],
    nulls: &mut [bool],
) -> Result<bool, SiftError> {
    unsafe {
        let mut a = leaf::preaggregate::F2TidSet {
            value0: tag,
            arg0: heap.as_ptr().cast(),
            arg1: snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr).cast(),
            arg2: slot.as_ptr().cast(),
            ..Default::default()
        };
        pg_try(|eb| a.call(eb))?;
        if !a.flag0 {
            return Ok(false);
        }
        for ((&att, v), nl) in atts.iter().zip(vals.iter_mut()).zip(nulls.iter_mut()) {
            let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(att), slot.as_ptr().cast());
            pg_try(|eb| ga.call(eb))?;
            *v = ga.value0 as usize;
            *nl = ga.flag0;
        }
        Ok(true)
    }
}

pub(crate) fn sift_pg_topn_phase_and_cap(which: c_int) -> u32 {
    unsafe {
        if which == 0 || which == 4 {
            let mut cap = 6;

            if which == 0 {
                leaf::primitives::phase_inputs(&mut cap, ptr::null_mut());
            } else {
                leaf::primitives::value(&mut cap, ptr::null_mut());
            }

            return cap;
        }
        if (1..=3).contains(&which) {
            let mut a = leaf::primitives::LeafAPhaseVisit { index0: 64 + which };
            a.invoke(None);
        }
        0
    }
}
