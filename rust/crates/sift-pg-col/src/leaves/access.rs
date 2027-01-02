use super::{ErrorBuf, Handle, Status};
use core::ffi::c_int;
use sift_pg_base::pg::externs as pg_externs;
use sift_pg_base::sys as pg_sys;
use sift_pg_sys::pg::{CheckRelationOidLockedByMe, ReindexIsProcessingIndex};

#[cfg(feature = "host-pg")]
pub use super::fold_leaves::{
    sift_cm_names_am_name, sift_cm_names_append_option, sift_cm_names_before_ddl, sift_cm_names_capture_identity,
    sift_cm_names_change_info, sift_cm_names_check_rename, sift_cm_names_namespace, sift_cm_names_parse_options,
    sift_cm_names_positions, sift_cm_names_rekey, sift_cm_names_rename_attribute, sift_cm_names_set_options,
    sift_cm_names_spi_oids, sift_cm_names_suggest_info, sift_cm_peek_format, sift_cm_refuse_alter,
    sift_cm_reindex_heap, sift_cm_relation_oid, sift_cm_relation_options, sift_cm_root_tuples, sift_cm_sql_callback,
    sift_cm_storage_info,
};
use crate::am::relation_access::ColFormatOpsVtbl as ColOps;
use sift_pg_sys::pg;

unsafe extern "C" {
    fn index_can_return(ix: *mut sift_abi::HostRel, attno: c_int) -> bool;
    fn SPI_getvalue(tuple: *mut pg::HeapTupleData, tupdesc: pg::TupleDesc, fnumber: c_int) -> *mut core::ffi::c_char;
}

unsafe fn names_spi_update(sql: Handle, at: &mut [u32], vs: &mut [usize]) {
    let rc = unsafe {
        pg::SPI_execute_with_args(
            sql.cast(),
            at.len() as c_int,
            at.as_mut_ptr(),
            vs.as_mut_ptr(),
            core::ptr::null(),
            false,
            0,
        )
    };
    if rc < 0 {
        // SAFETY: raises a PostgreSQL error on SPI failure.
        unsafe {
            if pg::errstart(pg::ERROR, core::ptr::null()) {
                pg::errmsg_internal(c"sift: the update of a name failed".as_ptr());
                pg::errfinish(core::ptr::null(), 0, core::ptr::null());
            }
        }
    }
}

sift_pg_base::pg_plain_fns! {
    pub sift_cm_reindexing(p0: Handle) -> bool => ReindexIsProcessingIndex(pg_sys::pg_relation_id(p0.cast()));
    pub sift_cm_writer_lock(oid: u64) -> bool => CheckRelationOidLockedByMe(oid as u32, 3, false);
    pub sift_cm_lock_held(oid: u32, mode: i32) -> bool => oid != 0 && CheckRelationOidLockedByMe(oid, mode, true);
    pub sift_cm_partial(rel: Handle) -> bool => !pg::heap_attisnull((*rel.cast::<pg::RelationData>()).rd_indextuple, pg::Anum_pg_index_indpred, core::ptr::null_mut());
    pub sift_cm_call_info(fcinfo: Handle, i0: i64) -> CmCallInfo => {
        let fc = fcinfo.cast::<pg::FunctionCallInfoBaseData>();
        let args = sift_pg_base::view::slice_i32((*fc).args.as_ptr(), i32::from((*fc).nargs));
        let arg = usize::try_from(i0).ok().and_then(|i| args.get(i)).map_or(0, |a| a.value as u64);
        CmCallInfo { result_info: (*fc).resultinfo.cast(), argument: arg }
    };
    pub sift_cm_format_flags(p0: Handle) -> CmFormatFlags => {
        let ops = &*p0.cast::<ColOps>();
        let j = ops.journal.as_ref();
        CmFormatFlags {
            phase: ops.first_build_phase,
            major: u64::from(ops.major),
            journal_ready: j.is_some_and(|j| j.ready.is_some()),
            tracks_addresses: ops.tracks_addresses,
            infer_paths: ops.infer_paths,
            auto_key: j.is_some_and(|j| j.accepts_auto_key),
        }
    };
    pub sift_cm_index_statement(parse: Handle) -> CmIndexStatement => {
        let p = parse.cast::<pg::Node>();
        let ok = !p.is_null() && (*p).type_ == pg::NodeTag::T_IndexStmt && {
            let st = &*p.cast::<pg::IndexStmt>();
            !st.concurrent && !st.accessMethod.is_null() && core::ffi::CStr::from_ptr(st.accessMethod) == c"sift_col"
        };
        CmIndexStatement {
            statement: if ok { parse } else { core::ptr::null_mut() },
            name: if ok { (*p.cast::<pg::IndexStmt>()).idxname.cast() } else { core::ptr::null_mut() },
        }
    };
    pub sift_cm_scan_keys(scan: Handle) -> CmScanKeys => {
        let s = &*scan.cast::<pg::IndexScanDescData>();
        CmScanKeys { keys: s.keyData.cast(), count: i64::from(s.numberOfKeys) }
    };
    pub sift_cm_snapshot(p0: Handle) -> CmSnapshot => {
        let snap = if !p0.is_null() { p0.cast::<pg::SnapshotData>() } else if pg::ActiveSnapshotSet() { pg::GetActiveSnapshot() } else { core::ptr::null_mut() };
        let (xmin, xmax, count) = if snap.is_null() { (0, 0, 0) } else { (u64::from((*snap).xmin), u64::from((*snap).xmax), u64::from((*snap).xcnt)) };
        CmSnapshot { invalidation: pg::SharedInvalidMessageCounter, command: u64::from(pg_externs::GetCurrentCommandId(false)), xmin, xmax, count }
    };
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cm_close_relation(oc: Handle) => pg_externs::RelationClose(oc.cast());
    pub sift_cm_is_table(rel: Handle, out: *mut bool) => *out = pg_externs::sift_tbl_is_table(rel.cast());
    pub sift_cm_relation_am(oid: u64, out: *mut u64) => *out = sift_pg_sys::pg::get_rel_relam(oid as u32) as u64;
    pub sift_cm_text_length(p0: Handle, i1: i64, out: *mut i64) => *out = sift_pg_sys::pg::pg_mbstrlen_with_len(p0.cast(), i1 as c_int) as i64;
    pub sift_cm_try_open(relid: u64, lockmode: i64, out: *mut Handle) => *out = pg_externs::try_relation_open(relid as u32, lockmode as c_int).cast();
    pub sift_cm_base_type(aq: u64, out: *mut u64) => { let mut tm = -1; *out = sift_pg_sys::pg::getBaseTypeAndTypmod(aq as u32, &mut tm) as u64; };
    pub sift_cm_invalidate(p0: Handle) => pg_externs::CacheInvalidateRelcache(p0.cast());
    pub sift_cm_ix_att_pos_pg(ix: Handle, i0: i64, out: *mut bool) => *out = index_can_return(ix.cast(), i0 as c_int);
    pub sift_cm_lock_oid(relid: u64, mode: i64) => pg::LockRelationOid(relid as u32, mode as c_int);
    pub sift_cm_alter_check(p0: Handle, p1: Handle, before: u64) => ((*p0.cast::<ColOps>()).alter_check)(p1.cast(), before as usize);
    pub sift_cm_attribute_expr(b0: bool, i1: i64, aq: u64, i2: i64, u1: u64, idx: Handle, out: *mut Handle) => {
        *out = if b0 { pg::makeVar(1, i1 as i16, aq as u32, i2 as i32, u1 as u32, 0).cast() } else {
            let exprs = sift_pg_base::pg::borrow::PgListRef::<pg::Node>::from_raw(pg::RelationGetIndexExpressions(idx.cast()));
            pg::copyObjectImpl(exprs.iter().nth(i1 as usize).flatten().map_or(core::ptr::null(), |n| n.as_ptr().cast())).cast()
        };
    };
    pub sift_cm_derived_leaves(p0: Handle, p1: Handle, r_ptr: Handle, defs: Handle, i1: i64, out: *mut i64) => *out = (*p0.cast::<ColOps>()).derived_leaves.map_or(i1, |f| i64::from(f(p1.cast(), r_ptr.cast(), defs.cast(), i1 as c_int, *out as c_int)));
    pub sift_cm_get_relation(child: u64, out: *mut Handle) => *out = pg::RelationIdGetRelation(child as u32).cast();
    pub sift_cm_has_predicate(p0: Handle, out: *mut bool) => *out = !pg::RelationGetIndexPredicate(p0.cast()).is_null();
    pub sift_cm_init_relation(p0: Handle, p1: Handle, r_ptr: Handle, defs: Handle, names: Handle) => ((*p0.cast::<ColOps>()).init_rel)(p1.cast(), r_ptr.cast(), defs.cast(), names.cast());
    pub sift_cm_journal_changed(p1: Handle, heap: Handle, stamp: Handle, snap: Handle, cap: u64, hr: bool, out_keys: Handle, out: *mut i64) => *out = i64::from(((*(*crate::am::index_api::sift_col_ops(p1.cast::<sift_abi::HostRel>().as_ref()).cast::<ColOps>()).journal).changed)(heap.cast(), p1.cast(), stamp.cast(), snap.cast(), cap as u32, hr, out_keys.cast()));
    pub sift_cm_journal_ready(p0: Handle, parent: Handle, idx: Handle, out: *mut bool) => *out = (*(*p0.cast::<ColOps>()).journal).ready.is_some_and(|f| f(parent.cast(), idx.cast()));
    pub sift_cm_lock(parent: Handle, mode: i64) => pg::LockRelation(parent.cast(), mode as c_int);
    pub sift_cm_max_leaves(p0: Handle, out: *mut i64) => *out = i64::from(((*p0.cast::<ColOps>()).max_leaves)());
    pub sift_cm_or_constant(p0: Handle, out_p2: *mut Handle, out_b0: *mut bool, out_u0: *mut u64, out_u1: *mut u64) => {
        let q = p0.cast::<pg::Node>();
        let (is_op, is_saop) = ((*q).type_ == pg::NodeTag::T_OpExpr, (*q).type_ == pg::NodeTag::T_ScalarArrayOpExpr && (*q.cast::<pg::ScalarArrayOpExpr>()).useOr);
        let raw_args = if is_op { (*q.cast::<pg::OpExpr>()).args } else if is_saop { (*q.cast::<pg::ScalarArrayOpExpr>()).args } else { core::ptr::null_mut() };
        let args = sift_pg_base::pg::borrow::PgListRef::<pg::Node>::from_raw(raw_args);
        let (n0, n1) = (args.iter().next().flatten(), args.iter().nth(1).flatten());
        let flip = is_op && args.len() == 2 && n0.is_some_and(|n| (*n.as_ptr()).type_ == pg::NodeTag::T_Const);
        let (v, cn) = if args.len() != 2 { (None, None) } else if flip { (n1, n0) } else { (n0, n1) };
        let ok = v.is_some_and(|n| (*n.as_ptr()).type_ == pg::NodeTag::T_Var) && cn.is_some_and(|n| (*n.as_ptr()).type_ == pg::NodeTag::T_Const && !(*n.as_ptr().cast::<pg::Const>()).constisnull);
        *out_p2 = if ok { v.map_or(core::ptr::null_mut(), |n| n.as_ptr().cast()) } else { core::ptr::null_mut() };
        if ok {
            *out_b0 = is_op;
            *out_u0 = u64::from(if is_op { let o = (*q.cast::<pg::OpExpr>()).opno; if flip { pg::get_commutator(o) } else { o } } else { (*q.cast::<pg::ScalarArrayOpExpr>()).opno });
            *out_u1 = cn.map_or(0, |n| (*n.as_ptr().cast::<pg::Const>()).constvalue as u64);
        }
    };
    pub sift_cm_payload(u0: u64, out_p0: *mut Handle, out_i1: *mut i64) => {
        let t = pg::pg_detoast_datum_packed(u0 as usize as *mut pg::varlena);
        (*out_p0, *out_i1) = (pg::VARDATA_ANY(t.cast()).cast_mut().cast(), pg::VARSIZE_ANY_EXHDR(t.cast()) as i64);
    };
    pub sift_cm_reconcile(p0: Handle, p1: Handle) => ((*p0.cast::<ColOps>()).track_reconcile)(p1.cast());
    pub sift_cm_rekey_layout(p0: Handle, p1: Handle, s: Handle, h: u64, a: i64, f: Handle, t: Handle, out: *mut bool) => *out = ((*p0.cast::<ColOps>()).rekey_layout)(p1.cast(), s.cast(), h as u32, a as c_int, f.cast(), t.cast());
    pub sift_cm_stored_layout(p0: Handle, p1: Handle, out_b0: *mut bool, out_u0: *mut u32, out_u1: *mut u32) => *out_b0 = ((*p0.cast::<ColOps>()).stored_layout)(p1.cast(), out_u0, out_u1);
    pub sift_cm_take_leaves(p0: Handle, p1: Handle, out: *mut bool) => *out = (*p0.cast::<ColOps>()).take_leaves.is_some_and(|f| f(p1.cast()));
    pub sift_cm_track_trigger(p0: Handle, fcinfo: Handle, out: *mut u64) => *out = ((*p0.cast::<ColOps>()).track_trigger)(fcinfo.cast());
    pub sift_cm_try_lock(parent: Handle, mode: i64, out: *mut bool) => *out = pg::ConditionalLockRelation(parent.cast(), mode as c_int);
    pub sift_cm_unchanged(p1: Handle, heap: Handle, stamp: &sift_abi::ffi::CSiftConnStamp, snap: Handle, out_b1: &mut bool, out_b0: &mut bool) => {
        let f = (*(*crate::am::index_api::sift_col_ops(p1.cast::<sift_abi::HostRel>().as_ref()).cast::<ColOps>()).journal).unchanged;
        *out_b1 = f.is_some();
        *out_b0 = f.is_some_and(|cb| cb(heap.cast(), p1.cast(), core::ptr::from_ref(stamp).cast(), snap.cast()));
    };
    pub sift_cm_names_catalog_exists(p0: Handle, out: *mut bool) => {
        let schema = pg::get_namespace_oid(c"sift".as_ptr(), true);
        *out = schema != 0 && pg::get_relname_relid(p0.cast(), schema) != 0;
    };
    pub sift_cm_names_qualified_names(ch: Handle, p1: Handle, p2: Handle, p3: Handle, out_p4: *mut Handle, out_p5: *mut Handle) => {
        *out_p4 = pg::quote_qualified_identifier(ch.cast(), p1.cast()).cast();
        *out_p5 = pg::quote_qualified_identifier(p2.cast(), p3.cast()).cast();
    };
    pub sift_cm_index_oids(rel: Handle, out_p1: *mut Handle, out_i1: *mut i64) => {
        let lst = pg::RelationGetIndexList(rel.cast());
        let oids = sift_pg_base::pg::borrow::PgOidList::from_raw(lst.cast());
        let n = oids.len();
        let arr = if n > 0 { sift_pg_base::pg::server::MemoryContextAlloc(pg_externs::CurrentMemoryContext, n * 4).cast::<u32>() } else { core::ptr::null_mut() };
        for (slot, o) in sift_pg_base::view::counted_mut(arr.cast::<core::mem::MaybeUninit<u32>>(), n).iter_mut().zip(oids.iter()) { slot.write(o); }
        pg_externs::list_free(lst.cast());
        (*out_p1, *out_i1) = (arr.cast(), n as i64);
    };
    pub sift_cm_names_inheritors(relid: u64, out_p0: *mut Handle, out_i1: *mut i64) => {
        let lst = pg::find_all_inheritors(relid as u32, 0, core::ptr::null_mut());
        let oids = sift_pg_base::pg::borrow::PgOidList::from_raw(lst.cast());
        let n = oids.len();
        let arr = if n > 0 { sift_pg_base::pg::server::MemoryContextAlloc(pg_externs::CurrentMemoryContext, n * 4).cast::<u32>() } else { core::ptr::null_mut() };
        for (slot, o) in sift_pg_base::view::counted_mut(arr.cast::<core::mem::MaybeUninit<u32>>(), n).iter_mut().zip(oids.iter()) { slot.write(o); }
        pg_externs::list_free(lst.cast());
        (*out_p0, *out_i1) = (arr.cast(), n as i64);
    };
    pub sift_cm_names_table_options(out_p0: *mut Handle, out_p1: *mut Handle, out_p2: *mut Handle, out_i0: *mut i64) => {
        let rc = pg::SPI_execute(
            c"SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2".as_ptr(),
            true,
            0,
        );
        if rc != pg::SPI_OK_SELECT && pg::errstart(pg::ERROR, core::ptr::null()) {
            pg::errmsg_internal(c"sift: table options failed".as_ptr());
            pg::errfinish(core::ptr::null(), 0, core::ptr::null());
        }
        let n = pg::SPI_processed as usize;
        let rels = if n > 0 { pg::palloc(n * size_of::<u32>()).cast::<u32>() } else { core::ptr::null_mut() };
        let names = if n > 0 { pg::palloc(n * size_of::<*mut core::ffi::c_char>()).cast::<*mut core::ffi::c_char>() } else { core::ptr::null_mut() };
        let vals = if n > 0 { pg::palloc(n * size_of::<*mut core::ffi::c_char>()).cast::<*mut core::ffi::c_char>() } else { core::ptr::null_mut() };
        let tt = pg::SPI_tuptable;
        for i in 0..n {
            let mut nl = false;
            let tup = *(*tt).vals.add(i);
            *rels.add(i) = pg::SPI_getbinval(tup, (*tt).tupdesc, 1, &mut nl) as u32;
            *names.add(i) = SPI_getvalue(tup, (*tt).tupdesc, 2);
            *vals.add(i) = SPI_getvalue(tup, (*tt).tupdesc, 3);
        }
        (*out_p0, *out_p1, *out_p2, *out_i0) = (rels.cast(), names.cast(), vals.cast(), n as i64);
    };
    pub sift_cm_names_update_oid_text_text(relid: u64, p1: Handle, p2: Handle, sql: Handle) => {
        let mut at = [sift_abi::pg::OIDOID, sift_abi::pg::TEXTOID, sift_abi::pg::TEXTOID];
        let mut vs = [relid as usize, pg::cstring_to_text(p1.cast()).addr(), pg::cstring_to_text(p2.cast()).addr()];
        names_spi_update(sql, &mut at, &mut vs);
    };
    pub sift_cm_names_update_text_oid_text(p1: Handle, relid: u64, p2: Handle, sql: Handle) => {
        let mut at = [sift_abi::pg::TEXTOID, sift_abi::pg::OIDOID, sift_abi::pg::TEXTOID];
        let mut vs = [pg::cstring_to_text(p1.cast()).addr(), relid as usize, pg::cstring_to_text(p2.cast()).addr()];
        names_spi_update(sql, &mut at, &mut vs);
    };
    pub sift_cm_names_update_text_text(p1: Handle, p2: Handle, sql: Handle) => {
        let mut at = [sift_abi::pg::TEXTOID, sift_abi::pg::TEXTOID];
        let mut vs = [pg::cstring_to_text(p1.cast()).addr(), pg::cstring_to_text(p2.cast()).addr()];
        names_spi_update(sql, &mut at, &mut vs);
    };
    pub sift_cm_option_notice(new_name: *const core::ffi::c_char, old_name: *const core::ffi::c_char) => {
        if !new_name.is_null() {
            crate::host::sys::sift_relopt_alias_notice(old_name, new_name);
        } else {
            crate::host::sys::sift_relopt_removed_notice(old_name);
        }
    };
    pub sift_cm_estimate_cost(p1: Handle, st: Handle, tot: Handle, sel: Handle, cor: Handle, u0: u64, root: Handle, lc: f64) => {
        let path = p1.cast::<pg::IndexPath>();
        let idx = pg::index_open((*(*path).indexinfo).indexoid, 1);
        let q = crate::host::agg::sift_quarantine_cost(
            idx.cast(),
            f64::from((*(*path).indexinfo).pages),
            st.cast(),
            tot.cast(),
            sel.cast(),
            cor.cast(),
            u0 as usize as *mut f64,
        );
        let iops = if q { core::ptr::null() } else { crate::am::index_api::sift_col_ops(idx.cast::<sift_abi::HostRel>().as_ref()) };
        pg::index_close(idx, 0);
        if !q {
            ((*iops.cast::<ColOps>()).amcostestimate)(
                root.cast(),
                path,
                lc,
                st.cast(),
                tot.cast(),
                sel.cast(),
                cor.cast(),
                u0 as usize as *mut f64,
            );
            if (*path).path.pathkeys.is_null() {
                *cor.cast::<f64>() = 0.0;
            }
        }
    };
}

pub use crate::am::pg_port::{
    sift_cm_am_oid, sift_cm_backend_pid, sift_cm_cache_stats_init, sift_cm_check_relation, sift_cm_children,
    sift_cm_index_flags, sift_cm_memo_context, sift_cm_names_expression_refs, sift_cm_names_lookup_list,
    sift_cm_names_sample, sift_cm_option_fields, sift_cm_option_pairs, sift_cm_option_string,
    sift_cm_proj_filter_served_pg, sift_cm_register_option, sift_cm_register_reset, sift_cm_set_cache,
    sift_cm_th_direct_parents, sift_cm_th_register_swap_xact, sift_cm_track_context, sift_cm_trigger_info,
};
sift_pg_base::pg_extern! {
    pub fn sift_cm_alter_base(p0: Handle, heap: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_auto_parents(u0: u64, stmt: *const sift_pg_sys::pg::IndexStmt, out_p1: *mut Handle, out_i1: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_check_acl(u0: u64, sift_rs_col_sql_requires_maintain: bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_derived_am(indexoid: u64, out_u1: *mut u64, out_b0: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_file_view(idx: Handle, p1: &sift_abi::ffi::CRelFileLocator, out: &mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_foreign_key(heap: Handle, attno: i64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_foreign_probe(eb: ErrorBuf) -> Status;
    pub fn sift_cm_free_view(p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_index_column(idx: Handle, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_journal_state(u0: u64, idx: Handle, b0: bool, heap: Handle, out_u1: *mut u64, out_b1: *mut bool, out_i1: *mut i64, out_u2: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_lock_conflicts(relid: u64, ROW_EXCLUSIVE_LOCK: i64, out_p0: *mut Handle, out_i2: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_diagnostic_major(idx: Handle, major: *mut u16, eb: ErrorBuf) -> Status;
    pub fn sift_cm_major(p0: Handle, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_not_null(u0: u64, key: i64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_proj_quote_ident(b0: bool, source: u64, p0: *const core::ffi::c_char, out: *mut Handle, eb: ErrorBuf) -> Status;
}
pub use sift_col_api::leaves_access_wire_types::{CmFormatFlags, CmIndexFlags, CmSnapshot};
#[repr(C)]
#[derive(Debug)]
pub struct CmTriggerInfo {
    pub event_trigger: bool,
    pub statement: Handle,
    pub trigger: bool,
    pub trigger_oid: u64,
    pub row: bool,
    pub format_one: Handle,
}
#[repr(C)]
pub struct CmIndexStatement {
    pub statement: Handle,
    pub name: Handle,
}
#[repr(C)]
pub struct CmCallInfo {
    pub result_info: Handle,
    pub argument: u64,
}
#[repr(C)]
pub struct CmScanKeys {
    pub keys: Handle,
    pub count: i64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CmOptionFields {
    pub threshold: i64,
    pub scale: f64,
    pub superunit: i64,
    pub order: Handle,
    pub changes: Handle,
}
#[repr(C)]
#[derive(Debug)]
pub struct CmOptionString {
    pub offset: i64,
    pub value: Handle,
}
