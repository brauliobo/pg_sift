use crate::consts::{F_LOWER_TEXT, NOT_EXPR, SAGG_STAGE_UNCAST_WHERE, SAGG_STAGE_WHERE};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::CF2ZoneClauseInfo;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;

pub(crate) unsafe fn scan_open_bq(
    sr: &mut CAggScan,
    cb: *mut c_void,
    ctx: *mut c_void,
    stage_out: &mut u8,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mut inp = [0u64; 1400];
        #[allow(unused_unsafe)]
        let Some(_) = super::ok_opt(unsafe {
            (leaf::custom_scan::AggInputInitRel::new(
                !sr.is_table,
                inp.as_mut_ptr().cast(),
                sr.host.cast(),
            ))
            .with_status(err)
        }) else {
            return;
        };
        let sp = &*sr.spec;
        use leaf::preaggregate::{agg_bq_open, agg_bq_open_uncast};
        for (stage, open, output) in [
            (
                SAGG_STAGE_WHERE,
                agg_bq_open as unsafe extern "C" fn(_, _, _, _, _, _, _) -> _,
                &mut sr.bq,
            ),
            (
                SAGG_STAGE_UNCAST_WHERE,
                agg_bq_open_uncast,
                &mut sr.bq_uncast,
            ),
        ] {
            *stage_out = stage;
            let mut query = sp.vqual;
            if open(
                (&raw mut query).cast(),
                inp.as_mut_ptr().cast(),
                cb,
                ctx,
                sp.exec.cast(),
                sp.vqual_ordered,
                err,
            ) != SiftStatus::Ok
            {
                return;
            }
            *output = query;
        }
    }
}

pub(crate) unsafe fn scan_tid_mask(
    vet: *mut c_void,
    tid_lo: u64,
    tid_hi: u64,
    tid: *const u64,
    off: c_int,
    n: c_int,
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> u16 {
    let mut a = leaf::preaggregate::AggTidMask::new(vet.cast());
    a.value0 = tid_lo;
    a.value1 = tid_hi;
    a.arg1 = tid.cast_mut().cast();
    a.index1 = off;
    a.index2 = n;
    a.arg2 = bs.cast();
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0;
    }
    a.value0 as u16
}

pub(crate) unsafe fn sift_pg_scan_prefetch_open(
    s: *mut CAggScan,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    nkeys: c_int,
    plan_out: &mut *const c_void,
    scan_out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate::StageHasPending::new(
        nkeys,
        s.cast(),
        heap.cast(),
        index.cast(),
        snap.cast(),
    );
    if unsafe { a.call(err) } == SiftStatus::Ok {
        *plan_out = a.arg4.cast();
        *scan_out = a.arg5.cast();
    }
}

unsafe fn fill_zvar(n: *const c_void, out: &mut CF2ZoneClauseInfo, idx: usize) {
    let a = unsafe { node_view(n.cast_mut().cast(), true) };
    if a.kind == 1 {
        out.v_is[idx] = true;
        out.v_no[idx] = a.varno as u32;
        out.v_att[idx] = a.attno as i16;
        out.v_sup[idx] = a.levels_up as u32;
        out.v_ty[idx] = a.type_id;
    }
}

pub(crate) unsafe fn sift_pg_zones_unpack_clause(
    clause: *const sift_abi::PgNode,
    out: &mut CF2ZoneClauseInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *out = CF2ZoneClauseInfo::default();
        if clause.is_null() {
            return;
        }
        let ov = &mut *out;
        let a = node_view(clause.cast_mut().cast(), false);
        if a.kind == 3 || a.kind == 7 {
            let arr = a.kind == 7;
            if a.count == 2 {
                let (a0, a1) = (a.first, a.second);
                ov.kind = if arr { 2 } else { 1 };
                ov.opno = a.operator_id;
                ov.collid = a.collation;
                ov.use_or = !arr || a.use_or;
                if !arr {
                    ov.comm_opno = {
                        #[allow(unused_unsafe)]
                        let (_, __r) = unsafe {
                            (leaf::primitives::GetCommutator::new(8, ov.opno)).with_status(err)
                        };
                        __r
                    }
                    .oid0;
                }
                let strip = |n| {
                    leaf::primitives::LeafAStripRelabel::new(n)
                        .with_status(err)
                        .1
                        .arg0
                };
                let etype = |n| {
                    leaf::primitives::ExprType::new(3, n)
                        .with_status(err)
                        .1
                        .oid0
                };
                ov.lhs = strip(a0.cast()).cast();
                ov.rhs = strip(a1.cast()).cast();
                ov.lhs_type = etype(a0.cast());
                ov.rhs_type = etype(a1.cast());
                if arr {
                    ov.rhs_elem_type = leaf::primitives::GetElementType::new(1, ov.rhs_type)
                        .with_status(err)
                        .1
                        .oid0;
                }
                fill_zvar(ov.lhs, ov, 0);
                fill_zvar(ov.rhs, ov, 1);
                for s in 0..if arr { 1 } else { 2 } {
                    let side = if s == 0 { ov.lhs } else { ov.rhs };
                    let fu = node_view(side.cast_mut().cast(), false);
                    if fu.kind == 4 && fu.function_id == F_LOWER_TEXT && fu.count == 1 {
                        ov.lower_side = s + 1;
                        ov.lower_collid = fu.collation;
                        fill_zvar(fu.first, ov, 0);
                        break;
                    }
                }
            }
        } else if a.kind == 5 && !a.row_test {
            ov.kind = 3;
            ov.is_not_null = a.test_kind == 1;
            fill_zvar(a.args, ov, 0);
        } else if a.kind == 6 && a.bool_op == NOT_EXPR && a.count == 1 {
            ov.kind = 4;
            fill_zvar(a.first, ov, 0);
        } else {
            fill_zvar(clause.cast(), ov, 0);
            if ov.v_is[0] {
                ov.kind = 5;
            }
        }
    }
}
