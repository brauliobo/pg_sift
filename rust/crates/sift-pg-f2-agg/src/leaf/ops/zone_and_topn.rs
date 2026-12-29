use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;

pub(crate) unsafe fn zones_init_input(
    host: *mut c_void,
    spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    in_out: *mut c_void,
    estate_out: Option<&mut *mut sift_abi::PgExecutorState>,
    params_out: Option<&mut *mut c_void>,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let rm = lcall!(
            err,
            leaf::primitives::RelationGetDescr::new(host.cast()),
            false
        );
        let tbl = rm.index1 as u8 != b'i';
        let _ = lcall!(
            err,
            leaf::custom_scan::AggInputInitRel::new(!tbl, in_out.cast(), host.cast()),
            false
        );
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
            let _ = lcall!(
                err,
                leaf::preaggregate::AggInputBind::new(in_out.cast(), es.cast()),
                false
            );
        }
        if let Some(eo) = estate_out {
            *eo = es.cast();
        }
        if let Some(po) = params_out {
            *po = if !es.is_null() {
                lcall!(err, ignore => leaf::preaggregate::EsQueryCxt::new(es.cast()))
                    .arg2
                    .cast()
            } else {
                ptr::null_mut()
            };
        }
        tbl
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
    has_or_out: &mut bool,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        *has_or_out = false;
        let io = lcall!(err, ignore => leaf::primitives::IsOrclause404::new(clause.cast_mut()));
        if io.flag0 {
            let mut has_or = false;
            let st = sift_pg_f2_scope::scope::unnest::where_eval::sift_rs_agg_or_zone_test(
                sift_pg_f2_scope::scope::unnest::where_eval::SiftRsAggOrZoneTestArgs {
                    host,
                    store,
                    schema: schema.cast(),
                    first,
                    estate,
                    or_expr: clause.cast(),
                    out: z_out.cast(),
                    ok_out: &mut has_or,
                    err,
                },
            );
            if st != SiftStatus::Ok {
                return false;
            }
            *has_or_out = has_or;
        }
        let mut ro = leaf::preaggregate::AggRangesOf::new(
            clause.cast_mut().cast(),
            params.cast(),
            in_p.cast(),
            set_out.cast(),
        );
        ro.call(err) == SiftStatus::Ok && ro.flag0
    }
}

pub(crate) unsafe fn src_index_par_plan(
    irel: *mut HostRel,
    heap: *mut HostRel,
    out: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    err: &mut SiftErrBuf,
) {
    unsafe {
        if leaf::preaggregate::struct_epoch_hold(irel.cast(), estate.cast(), err) != SiftStatus::Ok
        {
            return;
        }
        let ei = lcall!(err, ignore => leaf::preaggregate::EsQueryCxt::new(estate.cast()));
        let mut is = sift_pg_base::req!(
            leaf::custom_scan::IndexBeginscan;
            arg0: heap.cast(), arg1: irel.cast(), arg2: ei.arg1.cast()
        );
        if is.call(err) != SiftStatus::Ok {
            return;
        }
        let scan = is.arg0;
        let _ = lcall!(err, ignore => leaf::preaggregate::IndexRescan::new(scan.cast()));
        let _ = lcall!(err, ignore => leaf::custom_scan::F2ScanSetScopeRouter::new(
            scan.cast(),
            ptr::null_mut::<u8>().cast(),
            out.cast(),
        ));
        let _ = lcall!(err, ignore => leaf::custom_scan::IndexEndscan::new(scan.cast()));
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
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut a = leaf::preaggregate::F2TidSet {
            value0: tag,
            arg0: heap.cast(),
            arg1: snap.cast(),
            arg2: slot.cast(),
            ..Default::default()
        };
        if a.call(err) != SiftStatus::Ok || !a.flag0 {
            return false;
        }
        for i in 0..n {
            let ga = lcall!(
                err,
                leaf::custom_scan::SlotGetattr::new(i32::from(*atts.add(i)), slot.cast()),
                false
            );
            *vals.add(i) = ga.value0 as usize;
            *nulls.add(i) = ga.flag0;
        }
        true
    }
}

pub(crate) fn sift_pg_topn_phase_and_cap(which: c_int) -> u32 {
    if which == 0 || which == 4 {
        let mut cap = 6;
        unsafe {
            if which == 0 {
                leaf::primitives::phase_inputs(&mut cap, ptr::null_mut())
            } else {
                leaf::primitives::value(&mut cap, ptr::null_mut())
            }
        };
        return cap;
    }
    if (1..=3).contains(&which) {
        let mut a = leaf::primitives::LeafAPhaseVisit::default();
        a.index0 = 64 + which;
        unsafe { a.call(ptr::null_mut()) };
    }
    0
}
