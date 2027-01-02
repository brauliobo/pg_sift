//! PG node inspection, method-flag classification, and proc lookup ported from `postgres/ast/node.c`.
use crate::ast_pg::pg_try_status;
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use core::ffi::{CStr, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg;
use sift_plan_ir::host_inspect_records::{ApIndexRelation, ApInterval, ApPartKey, ApRelation};

const FIRST_NORMAL_OID: u32 = 16_384;
const PROVOLATILE_IMMUTABLE: i8 = b'i' as i8;
const SQL_LANGUAGE_ID: u32 = 14;
const PG_CATALOG_NAMESPACE: u32 = 11;
const TIDOID: u32 = 27;

unsafe extern "C" {
    static sift_vtbl_runtime_csys: [*const c_void; 16];
    static sift_agg_group_path_methods: c_void;
    static sift_agg_asof_path_methods: c_void;
    static sift_agg_first_path_methods: c_void;
    static sift_agg_batch_agg_path_methods: c_void;
    static sift_agg_join_path_methods: c_void;
    static sift_agg_push_path_methods: c_void;
    static sift_agg_scope_path_methods: c_void;
    static sift_agg_sip_path_methods: c_void;
    static sift_agg_col_scan_path_methods: c_void;
    static sift_agg_stream_path_methods: c_void;
    static sift_agg_topn_path_methods: c_void;
    static sift_agg_two_path_methods: c_void;
    static sift_agg_window_path_methods: c_void;
    static sift_agg_scope_scan_methods: c_void;
    static sift_agg_plan_methods: c_void;
    static sift_agg_ordered_plan_methods: c_void;
    static sift_agg_asof_plan_methods: c_void;
    static sift_agg_first_plan_methods: c_void;
    static sift_agg_batch_agg_plan_methods: c_void;
    static sift_agg_join_plan_methods: c_void;
    static sift_agg_push_plan_methods: c_void;
    static sift_agg_stream_plan_methods: c_void;
    static sift_agg_topn_plan_methods: c_void;
    static sift_agg_two_plan_methods: c_void;
    static sift_agg_window_plan_methods: c_void;
    static sift_agg_sip_plan_methods: c_void;
    static sift_agg_col_scan_plan_methods: c_void;
    static sift_hybrid_agg_plan_methods: c_void;
    static sift_agg_rank_plan_methods: c_void;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_parent_members(
    ec: *const pg::EquivalenceClass,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = sift_pg_sys::version::ec_parent_members(ec) as usize as u64;
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_rel_flags(rel: &pg::RelOptInfo) -> u64 {
    let mut dummy = false;
    unsafe {
        let paths = PgListRef::<pg::Path>::from_raw(rel.pathlist);
        if paths.len() == 1
            && let Some(first) = paths.get(0)
            && (*first.as_ptr()).type_ == pg::NodeTag::T_AppendPath
        {
            let ap = first.as_ptr().cast::<pg::AppendPath>();
            dummy = PgListRef::<pg::Path>::from_raw((*ap).subpaths).is_empty();
        }
    }
    let simple =
        rel.reloptkind == pg::RelOptKind::RELOPT_BASEREL || rel.reloptkind == pg::RelOptKind::RELOPT_OTHER_MEMBER_REL;
    u64::from(dummy) | (u64::from(simple) << 1)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_row_kind(p: *const pg::RowCompareExpr) -> u64 {
    unsafe { sift_pg_sys::version::row_compare_kind(p) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_disabled(p: *const pg::Path) -> u64 {
    unsafe { u64::from(sift_pg_sys::version::path_disabled(p)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_descending(p: *const pg::PathKey) -> u64 {
    unsafe { u64::from(sift_pg_sys::version::pathkey_descending(p)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_scan_flags(p: *const pg::CustomScan) -> u64 {
    unsafe {
        let cs = PgRef::from_raw(p.cast_mut().cast());
        let f0 = crate::plan::pb::misc_plan::sift_is_agg_scan(cs);
        let f1 = crate::plan::pb::misc_plan::sift_is_agg_scan_excl_join_filter(cs);
        let f2 = crate::plan::pb::misc_plan::sift_has_agg_spec(cs);
        let f3 = crate::plan::pb::misc_plan::sift_is_scope_scan(cs);
        let f4 = crate::plan::pb::misc_plan::sift_is_agg_family_scan(cs);
        let f5 = (*p).methods.cast::<c_void>() == &raw const sift_agg_push_plan_methods;
        u64::from(f0)
            | (u64::from(f1) << 1)
            | (u64::from(f2) << 2)
            | (u64::from(f3) << 3)
            | (u64::from(f4) << 4)
            | (u64::from(f5) << 5)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_part_count(rel: &pg::RelOptInfo) -> u64 {
    unsafe { if rel.part_scheme.is_null() { 0 } else { (*rel.part_scheme).partnatts as u64 } }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_part_key(rel: &pg::RelOptInfo, idx: i64) -> ApPartKey {
    let i = idx as usize;
    unsafe {
        let ps = &*rel.part_scheme;
        let n = ps.partnatts as usize;
        ApPartKey {
            exprs: opt_slice(rel.partexprs, n)[i] as usize as u64,
            family: u64::from(opt_slice(ps.partopfamily, n)[i]),
            collation: u64::from(opt_slice(ps.partcollation, n)[i]),
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_index_metadata(r: &pg::RelationData) -> ApIndexRelation {
    unsafe {
        let mut info = ApIndexRelation {
            oid: r.rd_id,
            am: (*r.rd_rel).relam,
            index_relid: 0,
            first_key: 0,
            has_index: false,
            valid_lead: false,
        };
        if !r.rd_index.is_null() {
            let ix = &*r.rd_index;
            info.has_index = true;
            info.index_relid = ix.indrelid;
            if ix.indnatts > 0 {
                let first = *ix.indkey.values.as_ptr();
                info.first_key = first;
                info.valid_lead = ix.indisvalid && info.am < FIRST_NORMAL_OID;
            }
        }
        info
    }
}

#[inline]
fn varsize_any(bytes: &[u8]) -> u64 {
    if (bytes[0] & 0x01) != 0 {
        u64::from(bytes[0] >> 1)
    } else {
        u64::from(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) >> 2)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_relation_info(r: &pg::RelationData) -> ApRelation {
    unsafe {
        let td = &*r.rd_att;
        let has_gen = !td.constr.is_null() && (*td.constr).has_generated_stored;
        let opts_len = if r.rd_options.is_null() {
            0
        } else {
            let ptr = r.rd_options.cast::<u8>();
            let len = if (*ptr & 0x01) != 0 { 1 } else { 4 };
            varsize_any(core::slice::from_raw_parts(ptr, len))
        };
        ApRelation {
            natts: td.natts as u64,
            generated: u64::from(has_gen),
            options: r.rd_options as usize as u64,
            size: opts_len,
            oid: u64::from(r.rd_id),
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_interval(p: &pg::Const) -> ApInterval {
    let iv = unsafe { &*(p.constvalue as *const pg::Interval) };
    let not_finite = (iv.time == i64::MIN && iv.day == i32::MIN && iv.month == i32::MIN)
        || (iv.time == i64::MAX && iv.day == i32::MAX && iv.month == i32::MAX);
    ApInterval {
        infinite: u64::from(not_finite),
        month: i64::from(iv.month) as u64,
        day: i64::from(iv.day) as u64,
        time: iv.time as u64,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_tid(c: &pg::Const) -> u64 {
    if c.constisnull || c.consttype != TIDOID {
        return 0;
    }
    let ip = unsafe { &*(c.constvalue as *const pg::ItemPointerData) };
    let blk = (u32::from(ip.ip_blkid.bi_hi) << 16) | u32::from(ip.ip_blkid.bi_lo);
    (u64::from(blk) << 16) | u64::from(ip.ip_posid)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_group_path(p: &pg::CustomPath) -> u64 {
    u64::from(p.methods.cast::<c_void>() == crate::plan::rewrites::plan::sift_agg_group_methods())
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_agg_path(p: &pg::CustomPath) -> u64 {
    let m = p.methods.cast::<c_void>();
    u64::from(
        m == &raw const sift_agg_group_path_methods
            || m == &raw const sift_agg_asof_path_methods
            || m == &raw const sift_agg_first_path_methods
            || m == &raw const sift_agg_batch_agg_path_methods
            || m == &raw const sift_agg_join_path_methods
            || m == &raw const sift_agg_push_path_methods
            || m == &raw const sift_agg_scope_path_methods
            || m == &raw const sift_agg_sip_path_methods
            || m == &raw const sift_agg_col_scan_path_methods
            || m == &raw const sift_agg_stream_path_methods
            || m == &raw const sift_agg_topn_path_methods
            || m == &raw const sift_agg_two_path_methods
            || m == &raw const sift_agg_window_path_methods,
    )
}

const _: () = assert!(core::mem::offset_of!(CSiftStoreOps, scope) == 112);
const _: () = assert!(core::mem::offset_of!(CSiftScopeOpsPrefix, exec) == 72);

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_method_flags(p: &pg::CustomScan) -> u64 {
    let m = p.methods.cast::<c_void>();
    unsafe {
        let mut sc = m == &raw const sift_agg_scope_scan_methods;
        let count_fn: unsafe extern "C" fn() -> c_int = core::mem::transmute(sift_vtbl_runtime_csys[12]);
        let at_fn: unsafe extern "C" fn(c_int) -> *const CSiftStoreOps =
            core::mem::transmute(sift_vtbl_runtime_csys[11]);
        let count = count_fn();
        let mut i = 0;
        while !sc && i < count {
            let ops = at_fn(i);
            let scope = (*ops).scope.cast::<CSiftScopeOpsPrefix>();
            if !scope.is_null() {
                sc = m == (*scope).exec.cast::<c_void>();
            }
            i += 1;
        }
        let a2 = m == &raw const sift_agg_plan_methods || m == &raw const sift_agg_ordered_plan_methods;
        let a3 = a2
            || m == &raw const sift_agg_asof_plan_methods
            || m == &raw const sift_agg_first_plan_methods
            || m == &raw const sift_agg_batch_agg_plan_methods
            || m == &raw const sift_agg_join_plan_methods
            || m == &raw const sift_agg_push_plan_methods
            || m == &raw const sift_agg_stream_plan_methods
            || m == &raw const sift_agg_topn_plan_methods
            || m == &raw const sift_agg_two_plan_methods
            || m == &raw const sift_agg_window_plan_methods
            || sc;
        let a4 = m == &raw const sift_agg_sip_plan_methods || m == &raw const sift_agg_col_scan_plan_methods || a3;
        (u64::from(sc) << 1)
            | (u64::from(a2) << 2)
            | (u64::from(a3) << 3)
            | (u64::from(a4) << 4)
            | (u64::from(m == &raw const sift_hybrid_agg_plan_methods || a4) << 5)
            | (u64::from(m == &raw const sift_agg_rank_plan_methods) << 7)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_scan_order(p: &pg::CustomScan) -> u64 {
    let m = p.methods.cast::<c_void>();
    if m == &raw const sift_agg_plan_methods || m == &raw const sift_agg_stream_plan_methods {
        1
    } else if m == &raw const sift_agg_ordered_plan_methods || m == &raw const sift_agg_topn_plan_methods {
        2
    } else if m == &raw const sift_agg_two_plan_methods {
        3
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_lookup_proc_row(
    fn_oid: pg::Oid,
    flags: *mut u64,
    ns: *mut u64,
    is_gs: *mut u64,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let tp = pg::SearchSysCache1(pg::SysCacheIdentifier::PROCOID, fn_oid as pg::Datum);
        if tp.is_null() {
            *found = false;
            return;
        }
        let tp_ref = &*tp;
        let tdata = tp_ref.t_data;
        let hoff = (*tdata).t_hoff as usize;
        let bytes = opt_slice(tdata.cast::<u8>(), tp_ref.t_len as usize);
        let pf = &*(bytes[hoff..].as_ptr().cast::<pg::FormData_pg_proc>());
        *flags = u64::from(pf.proisstrict)
            | (u64::from(pf.provolatile == PROVOLATILE_IMMUTABLE) << 1)
            | (u64::from(pf.prolang == SQL_LANGUAGE_ID) << 2)
            | (u64::from(pf.pronamespace == PG_CATALOG_NAMESPACE) << 3)
            | (u64::from(pf.proleakproof) << 4);
        *ns = u64::from(pf.pronamespace);
        let name = CStr::from_ptr(pf.proname.data.as_ptr());
        *is_gs = u64::from(name.to_bytes() == b"generate_series");
        pg::ReleaseSysCache(tp);
        *found = true;
    })
}
