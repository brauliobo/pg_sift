//! Rust port of `ap_d_scope_cat` (`op 304`) from `postgres/plan/path/hybrid.c`.

use crate::plan::host::inlines::sift_agg_tlist_add;
use crate::plan::host::operations::requests::ApScopeCatalog;
use crate::plan::host::pg::try_pg;
use crate::plan::pb::exports::{sift_agg_arm_candidate_priced, sift_agg_arm_candidate_refused};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID, NAMEOID, NUMERICOID, TEXTOID, VARCHAROID,
};
use sift_f2_agg::map_preagg::contract_emit::AGG_REFUSE_DERIVED_SHAPE;
use sift_f2_agg::preagg_abi_types::CSiftRefusalCandidate;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{self as sys, NodeTag};

const TYPECACHE_EQ_OPR_FINFO: c_int = 0x00020;
const F_OIDEQ: u32 = 184;
const CONSTRAINT_FOREIGN: c_char = b'f' as c_char;

#[repr(C)]
struct SiftCatalog {
    am: u32,
    col_am: u32,
    proj_am: u32,
    preagg_am: u32,
    scope_am: u32,
    tbl_am: u32,
}

#[repr(C)]
struct SiftScopeRtiPool {
    data: *mut u32,
    len: c_int,
    cap: c_int,
}

static UNION_INVAL_REG: AtomicBool = AtomicBool::new(false);

unsafe extern "C-unwind" {
    fn sift_syscache_register(
        cacheid: c_int,
        func: unsafe extern "C-unwind" fn(sys::Datum, c_int, u32),
        arg: sys::Datum,
    );
    fn sift_catalog() -> *const SiftCatalog;
}

pub(crate) unsafe fn sift_catalog_ptr() -> *const core::ffi::c_void {
    unsafe { sift_catalog().cast() }
}

unsafe fn rel_missing(relid: u32) -> ! {
    let msg = std::ffi::CString::new(format!("relation {relid} does not exist")).unwrap_or_default();
    unsafe { super::pg_ereport_err(sys::ERRCODE_UNDEFINED_TABLE as c_int, &msg, None, None) }
}

unsafe extern "C-unwind" fn union_ix_inval_cb(_a: sys::Datum, _cid: c_int, _hv: u32) {
    crate::plan::scope::union::sift_rs_union_ix_cache_inval_cb();
}

#[inline]
unsafe fn agg_coll_det(coll: u32) -> bool {
    coll == 0 || coll == 950 || coll == 951 || unsafe { sys::get_collation_isdeterministic(coll) }
}

unsafe fn agg_node_colls_det(n: *const sys::Node) -> bool {
    unsafe {
        let tag = (*n).type_;
        if tag != NodeTag::T_List
            && tag != NodeTag::T_CaseWhen
            && tag != NodeTag::T_TargetEntry
            && !agg_coll_det(sys::exprCollation(n))
        {
            return false;
        }
        match tag {
            NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr => {
                agg_coll_det((*n.cast::<sys::OpExpr>()).inputcollid)
            }
            NodeTag::T_FuncExpr => agg_coll_det((*n.cast::<sys::FuncExpr>()).inputcollid),
            NodeTag::T_ScalarArrayOpExpr => agg_coll_det((*n.cast::<sys::ScalarArrayOpExpr>()).inputcollid),
            NodeTag::T_CaseExpr => agg_coll_det((*n.cast::<sys::CaseExpr>()).casecollid),
            _ => true,
        }
    }
}

#[inline]
fn guc_independent_io_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID | BOOLOID | TEXTOID | VARCHAROID | BPCHAROID | NAMEOID | NUMERICOID)
}

unsafe fn rti_pool_add(pool: *mut SiftScopeRtiPool, bms: *const sys::Bitmapset) -> (u32, u32) {
    unsafe {
        let off = (*pool).len as u32;
        let mut len = 0u32;
        let mut r = -1;
        loop {
            r = sys::bms_next_member(bms, r);
            if r < 0 {
                break;
            }
            if (*pool).len == (*pool).cap {
                (*pool).cap = if (*pool).cap == 0 { 32 } else { (*pool).cap * 2 };
                let bytes = ((*pool).cap as usize) * size_of::<u32>();
                (*pool).data = if (*pool).data.is_null() {
                    sys::palloc(bytes).cast()
                } else {
                    sys::repalloc((*pool).data.cast(), bytes).cast()
                };
            }
            *(*pool).data.add((*pool).len as usize) = r as u32;
            (*pool).len += 1;
            len += 1;
        }
        (off, len)
    }
}

unsafe fn rel_has_placeholder(root: *const sys::PlannerInfo, relid: u32) -> bool {
    unsafe {
        let list = (*root).placeholder_list;
        if list.is_null() {
            return false;
        }
        let n = (*list).length;
        for i in 0..n {
            let ph = (*(*list).elements.add(i as usize)).ptr_value.cast::<sys::PlaceHolderInfo>();
            if sys::bms_is_member(relid as c_int, (*ph).ph_eval_at)
                || sys::bms_is_member(relid as c_int, (*(*ph).ph_var).phrels)
            {
                return true;
            }
        }
        false
    }
}

unsafe fn base_expr_varnos(root: *mut sys::PlannerInfo, n: *mut sys::Node) -> *mut sys::Bitmapset {
    unsafe {
        let vnos = sys::pull_varnos(root, n);
        let base = if !root.is_null() { sys::bms_intersect(vnos, (*root).all_baserels) } else { sys::bms_copy(vnos) };
        sys::bms_free(vnos);
        base
    }
}

unsafe fn check_enforced(cc: *const sift_pg_sys::ConstrCheck) -> bool {
    let off = sift_pg_sys::pg_layout().sift_cc_enforced as usize;
    if off == 0 { true } else { unsafe { *cc.cast::<u8>().add(off).cast::<bool>() } }
}

unsafe fn scope_cat_inner(a: &mut ApScopeCatalog) {
    unsafe {
        let sub = a.action;
        let inp = a.context.cast::<u64>();
        let (x0, x1) = (a.lookup, a.flags);
        let (p0, p1) = (a.object, a.descriptor);
        let layout = sift_pg_sys::pg_layout();

        if sub == 1 {
            let r = p0.cast::<sys::RelationData>();
            if a.kind == 0 {
                let cs = (*(*r).rd_att).constr.cast::<sift_pg_sys::TupleConstr>();
                let mut l: *mut sys::List = ptr::null_mut();
                if !cs.is_null() {
                    let n = sift_pg_sys::pg_tuple_constr_num_check(cs) as usize;
                    let checks = sift_pg_sys::pg_tuple_constr_check(cs).cast::<u8>();
                    let stride = layout.sift_size_constr_check as usize;
                    for i in 0..n {
                        let cc = checks.add(i * stride).cast::<sift_pg_sys::ConstrCheck>();
                        if sift_pg_sys::pg_constr_check_ccvalid(cc) && check_enforced(cc) {
                            let node = sys::stringToNode(sift_pg_sys::pg_constr_check_ccbin(cc));
                            l = sys::list_concat(l, sys::make_ands_implicit(node.cast()));
                        }
                    }
                }
                a.object = l.cast();
            } else if a.kind == 1 {
                let idx = (*r).rd_index;
                let indam = (*r).rd_indam;
                let rel = (*r).rd_rel;
                let flags = u64::from(!idx.is_null() && (*idx).indisvalid && (*idx).indislive)
                    | (u64::from(!indam.is_null() && (*indam).amgettuple.is_some()) << 1)
                    | if !idx.is_null() { u64::from((*idx).indnkeyatts as u16) << 8 } else { 0 };
                *a = ApScopeCatalog {
                    object: if idx.is_null() {
                        ptr::null_mut()
                    } else {
                        (*idx).indkey.values.as_ptr().cast_mut().cast()
                    },
                    action: u64::from((*rel).relam),
                    lookup: u64::from((*rel).relkind as u8),
                    flags,
                    type_id: if idx.is_null() { 0 } else { u64::from((*idx).indrelid) },
                    rows: f64::from((*rel).reltuples),
                    ..Default::default()
                };
            } else if a.kind == 5 {
                let tp = sys::SearchSysCache1(
                    sys::SysCacheIdentifier(layout.constroid as _),
                    sys::ObjectIdGetDatum(x0 as u32),
                );
                let ok = if !tp.is_null() {
                    let con = sys::GETSTRUCT::<sys::FormData_pg_constraint>(tp);
                    let ok = (*con).contype == CONSTRAINT_FOREIGN
                        && (*con).convalidated
                        && !(*con).condeferrable
                        && sift_pg_sys::version::constraint_enforced(con);
                    sys::ReleaseSysCache(tp);
                    ok
                } else {
                    false
                };
                a.action = u64::from(ok);
            } else {
                let tc = sys::lookup_type_cache(x0 as u32, x1 as c_int);
                let fptr = if (x1 as c_int & TYPECACHE_EQ_OPR_FINFO) != 0 {
                    ptr::addr_of_mut!((*tc).eq_opr_finfo)
                } else {
                    ptr::addr_of_mut!((*tc).cmp_proc_finfo)
                };
                *a = ApScopeCatalog {
                    object: fptr.cast(),
                    descriptor: ptr::addr_of_mut!((*tc).hash_proc_finfo).cast(),
                    action: u64::from((*tc).btree_opf),
                    lookup: u64::from((*tc).eq_opr) | (u64::from((*tc).hash_proc) << 32),
                    ..Default::default()
                };
            }
            return;
        }
        if sub == 2 {
            if p0.is_null() || x1 == 102 {
                if x1 == 101 && !UNION_INVAL_REG.swap(true, Ordering::Relaxed) {
                    sift_syscache_register(sys::SysCacheIdentifier::RELOID.0 as c_int, union_ix_inval_cb, 0);
                    sift_syscache_register(layout.sift_syscache_amoid, union_ix_inval_cb, 0);
                    sift_syscache_register(layout.claoid, union_ix_inval_cb, 0);
                }
                if x1 == 101 {
                    a.object = if sys::ActiveSnapshotSet() { sys::GetActiveSnapshot().cast() } else { ptr::null_mut() };
                } else if x1 == 102 {
                    a.action = u64::from(
                        !p0.is_null()
                            && (*p0.cast::<sys::SnapshotData>()).snapshot_type == sys::SnapshotType::SNAPSHOT_MVCC,
                    );
                } else {
                    let cat = &*sift_catalog();
                    let iso = sys::XactIsoLevel == layout.xact_serializable;
                    let tid = u64::from(sys::GetCurrentCommandId(false))
                        | (u64::from(sys::ActiveSnapshotSet()) << 32)
                        | (u64::from(sys::GetTopTransactionIdIfAny() != 0) << 33)
                        | (u64::from(iso) << 34);
                    *a = ApScopeCatalog {
                        action: u64::from(cat.scope_am),
                        lookup: u64::from(cat.col_am),
                        flags: sys::SharedInvalidMessageCounter,
                        type_id: tid,
                        ..Default::default()
                    };
                }
                return;
            }
            let mut key: [sys::ScanKeyData; 2] = core::mem::zeroed();
            let mut res = (*inp.add(2)) as usize as *mut sys::List;
            sys::ScanKeyInit(
                &mut key[0],
                layout.anum_pg_depend_refclassid as i16,
                BTEQUAL_STRATEGY_NUMBER as u16,
                F_OIDEQ,
                sys::ObjectIdGetDatum(x1 as u32),
            );
            sys::ScanKeyInit(
                &mut key[1],
                layout.anum_pg_depend_refobjid as i16,
                BTEQUAL_STRATEGY_NUMBER as u16,
                F_OIDEQ,
                sys::ObjectIdGetDatum(*inp as u32),
            );
            let sc = sys::systable_beginscan(
                p0.cast(),
                layout.dependreferenceindexid,
                true,
                ptr::null_mut(),
                2,
                key.as_mut_ptr(),
            );
            loop {
                let tp = sys::systable_getnext(sc);
                if tp.is_null() {
                    break;
                }
                let dep = sys::GETSTRUCT::<sift_pg_sys::FormData_pg_depend>(tp);
                if sift_pg_sys::pg_pg_depend_classid(dep) == (*inp.add(1)) as u32 {
                    res = sys::list_append_unique_oid(res, sift_pg_sys::pg_pg_depend_objid(dep));
                }
            }
            sys::systable_endscan(sc);
            a.object = res.cast();
            return;
        }
        if sub == 3 {
            a.action = if a.kind == 5 {
                crate::plan::host::inlines::sift_int_key(x0, *inp) as u64
            } else {
                u64::from(
                    sys::DirectFunctionCall2Coll(Some(sys::jsonb_eq), 0, *inp as sys::Datum, *inp.add(1) as sys::Datum)
                        != 0,
                )
            };
            return;
        }
        if sub == 6 {
            if a.kind == 1 {
                let (off, len) = rti_pool_add(p0.cast(), (*inp) as usize as *const sys::Bitmapset);
                a.action = u64::from(off);
                a.lookup = u64::from(len);
            } else if a.kind == 3 {
                let cd = CSiftRefusalCandidate {
                    indexoid: x0 as u32,
                    amoid: *inp as u32,
                    cube_ordinal: -1,
                    _pad0: 0,
                    coverage: -1.0,
                    linked_ratio: -1.0,
                };
                if *inp.add(1) == 0 {
                    sift_agg_arm_candidate_priced(
                        PgRef::from_raw(c"sift_scope".as_ptr().cast_mut()),
                        Some(&cd),
                        f64::from_bits(*inp.add(2)),
                        f64::from_bits(*inp.add(3)),
                    );
                } else {
                    sift_agg_arm_candidate_refused(
                        PgRef::from_raw(c"sift_scope".as_ptr().cast_mut()),
                        Some(&cd),
                        AGG_REFUSE_DERIVED_SHAPE,
                        PgRef::from_raw((*inp.add(2)) as usize as *mut c_char),
                        true,
                    );
                }
            } else if a.kind == 5 {
                a.action = match x1 {
                    2 => {
                        let _ = sift_agg_tlist_add(&mut *p0.cast(), PgRef::from_raw((*inp) as usize as *mut _));
                        0
                    }
                    24 => {
                        let name = sys::get_rel_name(x0 as u32);
                        if name.is_null() {
                            rel_missing(x0 as u32);
                        }
                        name as usize as u64
                    }
                    25 => {
                        let name = sys::get_func_name(x0 as u32);
                        if name.is_null() {
                            let msg = std::ffi::CString::new(format!("function with OID {} does not exist", x0 as u32))
                                .unwrap_or_default();
                            super::pg_ereport_err(sys::ERRCODE_UNDEFINED_FUNCTION as c_int, &msg, None, None);
                        }
                        name as usize as u64
                    }
                    26 => {
                        if !sys::SearchSysCacheExists(
                            sys::SysCacheIdentifier::RELOID.0 as c_int,
                            sys::ObjectIdGetDatum(x0 as u32),
                            0,
                            0,
                            0,
                        ) {
                            rel_missing(x0 as u32);
                        }
                        x0 as u32 as u64
                    }
                    _ => (*(*p0.cast::<sys::RelationData>()).rd_rel).relname.data.as_ptr() as usize as u64,
                };
            } else if a.kind == 6 {
                a.action = match x1 as c_int {
                    13 => u64::from(agg_coll_det(x0 as u32)),
                    14 => u64::from(agg_node_colls_det(p0.cast())),
                    31 => u64::from(guc_independent_io_type(x0 as u32)),
                    54 => u64::from(rel_has_placeholder(p0.cast(), x0 as u32)),
                    _ => base_expr_varnos(p0.cast(), p1.cast()) as usize as u64,
                };
            }
        }
    }
}

pub(crate) fn scope_catalog(a: &mut ApScopeCatalog) -> Result<(), SiftError> {
    try_pg(|| unsafe { scope_cat_inner(a) })
}
