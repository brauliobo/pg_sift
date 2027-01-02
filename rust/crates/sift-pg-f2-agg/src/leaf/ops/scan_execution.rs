use crate::consts::{F_LOWER_TEXT, NOT_EXPR};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::CF2ZoneClauseInfo;
use core::ffi::{c_int, c_void};
use sift_abi::PgNode;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;

pub(crate) fn scan_tid_mask<V, B>(
    vet: &mut V,
    tid_lo: u64,
    tid_hi: u64,
    tid: &[u64],
    off: c_int,
    n: c_int,
    bs: &mut B,
) -> Result<u16, SiftError> {
    let mut a = leaf::preaggregate::AggTidMask {
        arg0: core::ptr::from_mut(vet).cast(),
        value0: tid_lo,
        value1: tid_hi,
        arg1: tid.as_ptr().cast_mut(),
        index1: off,
        index2: n,
        arg2: core::ptr::from_mut(bs).cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.value0 as u16)
}

pub(crate) fn sift_pg_scan_prefetch_open(
    s: &mut CAggScan<'_>,
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    snap: Option<&HostSnap>,
    nkeys: c_int,
) -> Result<(*const c_void, *mut c_void), SiftError> {
    let mut a = leaf::preaggregate::StageHasPending::new(
        nkeys,
        (&raw mut s.vis).cast(),
        (&raw mut s.vet).cast(),
        heap.map_or(core::ptr::null_mut(), HostRel::as_ptr).cast(),
        index.map_or(core::ptr::null_mut(), HostRel::as_ptr).cast(),
        snap.map_or(core::ptr::null_mut(), HostSnap::as_ptr).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok((a.arg4.cast(), a.arg5.cast()))
}

fn fill_zvar(n: Option<&PgNode>, out: &mut CF2ZoneClauseInfo, idx: usize) {
    let a = node_view(n, true);
    if a.kind == 1 {
        out.v_is[idx] = true;
        out.v_no[idx] = a.varno as u32;
        out.v_att[idx] = a.attno as i16;
        out.v_sup[idx] = a.levels_up as u32;
        out.v_ty[idx] = a.type_id;
    }
}

pub(crate) fn sift_pg_zones_unpack_clause(clause: Option<&PgNode>) -> Result<CF2ZoneClauseInfo, SiftError> {
    unsafe {
        let mut out = CF2ZoneClauseInfo::default();
        if clause.is_none() {
            return Ok(out);
        }
        let ov = &mut out;
        let a = node_view(clause, false);
        if a.kind == 3 || a.kind == 7 {
            let arr = a.kind == 7;
            if a.count == 2 {
                let (a0, a1) = (a.first, a.second);
                ov.kind = if arr { 2 } else { 1 };
                ov.opno = a.operator_id;
                ov.collid = a.collation;
                ov.use_or = !arr || a.use_or;
                if !arr {
                    let mut gc = leaf::primitives::GetCommutator::new(8, ov.opno);
                    pg_try(|eb| gc.call(eb))?;
                    ov.comm_opno = gc.oid0;
                }
                let strip = |n| -> Result<_, SiftError> {
                    let mut sr = leaf::primitives::LeafAStripRelabel::new(n);
                    pg_try(|eb| sr.call(eb))?;
                    Ok(sr.arg0)
                };
                let etype = |n| -> Result<_, SiftError> {
                    let mut et = leaf::primitives::ExprType::new(3, n);
                    pg_try(|eb| et.call(eb))?;
                    Ok(et.oid0)
                };
                ov.lhs = strip(a0.cast())?.cast();
                ov.rhs = strip(a1.cast())?.cast();
                ov.lhs_type = etype(a0.cast())?;
                ov.rhs_type = etype(a1.cast())?;
                if arr {
                    let mut ge = leaf::primitives::GetElementType::new(1, ov.rhs_type);
                    pg_try(|eb| ge.call(eb))?;
                    ov.rhs_elem_type = ge.oid0;
                }
                fill_zvar(ov.lhs.cast::<PgNode>().as_ref(), ov, 0);
                fill_zvar(ov.rhs.cast::<PgNode>().as_ref(), ov, 1);
                for s in 0..if arr { 1 } else { 2 } {
                    let side = if s == 0 { ov.lhs } else { ov.rhs };
                    let fu = node_view(side.cast::<PgNode>().as_ref(), false);
                    if fu.kind == 4 && fu.function_id == F_LOWER_TEXT && fu.count == 1 {
                        ov.lower_side = s + 1;
                        ov.lower_collid = fu.collation;
                        fill_zvar(fu.first.cast::<PgNode>().as_ref(), ov, 0);
                        break;
                    }
                }
            }
        } else if a.kind == 5 && !a.row_test {
            ov.kind = 3;
            ov.is_not_null = a.test_kind == 1;
            fill_zvar(a.args.cast::<PgNode>().as_ref(), ov, 0);
        } else if a.kind == 6 && a.bool_op == NOT_EXPR && a.count == 1 {
            ov.kind = 4;
            fill_zvar(a.first.cast::<PgNode>().as_ref(), ov, 0);
        } else {
            fill_zvar(clause, ov, 0);
            if ov.v_is[0] {
                ov.kind = 5;
            }
        }
        Ok(out)
    }
}
