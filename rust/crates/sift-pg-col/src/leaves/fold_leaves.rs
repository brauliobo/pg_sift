use super::{ErrorBuf, Handle, Status};
use crate::am::relation_access::ColFormatOpsVtbl as ColOps;
use crate::host::sys;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::pg::TEXTOID;
use sift_abi::{HostPlannerInfo, HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg;

const COL_STRAT_LIKE: u16 = 7;
const SIFT_API_BM25: u32 = 0;
const SIFT_API_PROJ: u32 = 3;
const SIFT_API_SCOPE: u32 = 5;
const ACCESS_SHARE_LOCK: c_int = 1;
const ROW_EXCLUSIVE_LOCK: c_int = 3;
const SHARE_ROW_EXCLUSIVE_LOCK: c_int = 6;
const NO_LOCK: c_int = 0;
const TYPALIGN_INT: c_char = b'i' as c_char;
const DEPENDENCY_NORMAL: c_int = b'n' as c_int;
const TRIGGER_RELATION_ID: u32 = 2620;

unsafe extern "C-unwind" {
    fn sift_col_set_options(index: *mut HostRel, defs: *mut PgList);
}

fn raise_pg(code: c_int, msg: &CStr, hint: Option<&CStr>) -> ! {
    let h = hint.and_then(|s| s.to_str().ok());
    sift_pg_base::pg::error::pg_ereport(pg::ERROR, sift_host::SqlState(code), msg.to_str().unwrap_or(""), h);
    unreachable!()
}

fn lookup_name(oid: u32, is_schema: bool) -> *mut c_char {
    unsafe {
        let name = if is_schema { pg::get_namespace_name(oid) } else { pg::get_rel_name(oid) };
        if name.is_null() {
            let kind = if is_schema { "schema" } else { "relation" };
            let code = if is_schema { pg_layout().errcode_undefined_schema } else { pg::ERRCODE_UNDEFINED_TABLE };
            let msg = format!("{kind} with OID {oid} does not exist");
            let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
            raise_pg(code, &cmsg, None);
        }
        name
    }
}

#[inline]
fn relkind_has_storage(rk: c_char) -> bool {
    matches!(rk as u8, b'r' | b'i' | b'S' | b't' | b'm')
}

#[inline]
fn is_valid_date(d: i32) -> bool {
    (-2_451_545..2_145_031_949).contains(&d)
}

#[inline]
fn attr_is_virtual(att: &pg::FormData_pg_attribute) -> bool {
    att.attgenerated == b'v' as c_char
}

#[inline]
fn tuple_struct_bytes<'a>(tup: &pg::HeapTupleData) -> &'a [u8] {
    unsafe { &opt_slice(tup.t_data.cast::<u8>(), tup.t_len as usize)[usize::from((*tup.t_data).t_hoff)..] }
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cm_peek_format(idx: Handle, out_u0: *mut u64, out_u1: *mut u64, out_u2: *mut u64) => {
        let (st, maj, fl) = sys::sift_meta_peek_format(idx.cast());
        (*out_u0, *out_u1, *out_u2) = (u64::from(st), u64::from(maj), u64::from(fl));
    };
    pub sift_cm_refuse_alter(p0: Handle, p1: Handle) => sys::sift_lane_alter_refuse(p0.cast(), p1.cast());
    pub sift_cm_relation_oid(hoid: u64, schema: *const c_char, name: *const c_char, lockmode: i64, missing_ok: bool, out: *mut u64) => {
        *out = u64::from(sys::sift_conn_relation_oid(hoid as u32, schema, name, lockmode as c_int, missing_ok));
    };
    pub sift_cm_relation_options(p0: Handle, out_b0: *mut bool, out_u0: *mut u64) => {
        let rid = (*p0.cast::<pg::RelationData>()).rd_id;
        let t = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, rid as usize);
        if t.is_null() {
            let msg = format!("sift_col: the pg_class row of index {rid} exists");
            let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
            raise_pg(pg::ERRCODE_INTERNAL_ERROR, &cmsg, None);
        }
        let d = pg::SysCacheGetAttr(pg::SysCacheIdentifier::RELOID, t, pg::Anum_pg_class_reloptions, out_b0);
        *out_u0 = if *out_b0 { 0 } else { pg::pg_detoast_datum_copy(d as *mut pg::varlena).addr() as u64 };
        pg::ReleaseSysCache(t);
    };
    pub sift_cm_root_tuples(p0: Handle, blk: u64, p1: Handle) => {
        let buf = pg::ReadBuffer(p0.cast(), blk as u32);
        pg::LockBuffer(buf, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE));
        pg::heap_get_root_tuples(pg::BufferGetPage(buf), p1.cast());
        pg::UnlockReleaseBuffer(buf);
    };
    pub sift_cm_sql_callback(b2: bool, relid: u64, u1: u64, sql_fn: i64, fcinfo: Handle, out: *mut u64) => {
        let mut ctx = [0u64; 16];
        if b2 {
            sys::sift_errctx_push_diagnostic(ctx.as_mut_ptr().cast(), relid as u32);
        }
        let ops = crate::am::tramps::sift_col_ops_of_major(u1 as u16).cast::<ColOps>();
        let sql_cb: unsafe extern "C-unwind" fn(c_int, Handle) -> u64 =
            core::ptr::read((&raw const (*ops).sql).cast());
        *out = sql_cb(sql_fn as c_int, fcinfo);
        if b2 {
            sys::sift_errctx_pop(ctx.as_mut_ptr().cast());
        }
    };
    pub sift_cm_storage_info(p0: Handle, out_b0: *mut bool, out_b1: *mut bool, out_b2: *mut bool, out_p1: *mut Handle) => {
        let mut am = 0u32;
        let rel = p0.cast::<pg::RelationData>();
        *out_b0 = sys::sift_api_am_of(p0.cast(), &mut am) && am != SIFT_API_BM25;
        *out_b1 = *out_b0 && (SIFT_API_PROJ..=SIFT_API_SCOPE).contains(&am);
        *out_b2 = relkind_has_storage((*(*rel).rd_rel).relkind);
        *out_p1 = if *out_b1 { sys::sift_api_am_name(am).cast_mut().cast() } else { ptr::null_mut() };
    };
    pub sift_cm_reindex_heap(copy: u64, u1: u64, out: *mut u64) => {
        let portal = pg::ActivePortal;
        if !portal.is_null() && (*portal).commandTag.0 == pg_layout().cmdtag_reindex as u32 {
            pg::CommandCounterIncrement();
            let copy_oid = copy as u32;
            if pg::get_rel_relam(copy_oid) == u1 as u32 && pg::get_rel_relkind(copy_oid) == b'i' as c_char {
                let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, copy_oid as usize);
                if tup.is_null() {
                    raise_pg(pg::ERRCODE_INTERNAL_ERROR, c"created index has no pg_index row", None);
                }
                let ix = &*tuple_struct_bytes(&*tup).as_ptr().cast::<pg::FormData_pg_index>();
                *out = u64::from(if ix.indisready { 0 } else { ix.indrelid });
                pg::ReleaseSysCache(tup);
            }
        }
    };
    pub sift_cm_names_am_name(info: u64, out: *mut Handle) => {
        let amoid = pg::SysCacheIdentifier(pg_layout().amoid as u32);
        let amtp = pg::SearchSysCache1(amoid, info as u32 as usize);
        *out = if !amtp.is_null() {
            let am = &*tuple_struct_bytes(&*amtp).as_ptr().cast::<pg::FormData_pg_am>();
            let s = pg::pstrdup(am.amname.data.as_ptr());
            pg::ReleaseSysCache(amtp);
            s.cast()
        } else {
            ptr::null_mut()
        };
    };
    pub sift_cm_names_append_option(p1: Handle, text: Handle, out: *mut Handle) => {
        let def = pg::makeDefElem(pg::pstrdup(p1.cast()), pg::makeString(text.cast()).cast(), -1);
        *out = pg_server::lappend((*out).cast(), def.cast()).cast();
    };
    pub sift_cm_names_before_ddl(fcinfo: Handle, out_u0: *mut u64, out_p1: *mut Handle, out_p2: *mut Handle) => {
        let fc = &*fcinfo.cast::<pg::FunctionCallInfoBaseData>();
        let ctx = fc.context;
        if ctx.is_null() || (*ctx).type_.0 != pg_layout().t_eventtriggerdata as u32 {
            raise_pg(
                pg_layout().errcode_e_r_i_e_event_trigger_protocol_violated,
                c"not fired by the event trigger manager",
                None,
            );
        }
        let stmt = (*ctx.cast::<pg::EventTriggerData>()).parsetree;
        let lay = pg_layout();
        if !stmt.is_null() && (*stmt).type_ == pg::NodeTag::T_AlterTableStmt {
            let at = &*stmt.cast::<pg::AlterTableStmt>();
            if at.objtype.0 == lay.object_table as u32 {
                let rid = pg::RangeVarGetRelidExtended(
                    at.relation,
                    NO_LOCK,
                    pg::RVR_MISSING_OK as u32,
                    None,
                    ptr::null_mut(),
                );
                let lk = pg::AlterTableGetLockLevel(at.cmds);
                sys::sift_check_alter_table_deps(stmt.cast(), rid, lk);
            }
        }
        let rv = if !stmt.is_null() && (*stmt).type_.0 == lay.t_alterobjectschemastmt as u32 {
            let as_st = &*stmt.cast::<pg::AlterObjectSchemaStmt>();
            if as_st.objectType.0 == lay.object_table as u32 || as_st.objectType.0 == lay.object_matview as u32 {
                as_st.relation
            } else {
                ptr::null_mut()
            }
        } else {
            ptr::null_mut()
        };
        let relid = if !rv.is_null() {
            pg::RangeVarGetRelidExtended(rv, NO_LOCK, pg::RVR_MISSING_OK as u32, None, ptr::null_mut())
        } else {
            0
        };
        *out_u0 = u64::from(relid);
        if relid != 0 {
            *out_p1 = lookup_name(pg::get_rel_namespace(relid), true).cast();
            *out_p2 = lookup_name(relid, false).cast();
        }
    };
    pub sift_cm_names_capture_identity(heap: Handle, p1: Handle, out_b0: *mut bool, out_u0: *mut u64, out_u1: *mut u64) => {
        let (mut bh, mut sh) = (0u32, 0u32);
        *out_b0 = sys::sift_derived_capture_identity(heap.cast(), p1.cast(), &mut bh, &mut sh);
        (*out_u0, *out_u1) = (u64::from(bh), u64::from(sh));
    };
    pub sift_cm_names_change_info(
        p0: *const pg::Node,
        u0: u64,
        out_i0: *mut i64,
        out_p1: *mut Handle,
        out_p2: *mut Handle,
        out_p3: *mut Handle,
        out_u1: *mut u64,
    ) => {
        let relid = u0 as u32;
        let lay = pg_layout();
        *out_i0 = 0;
        if relid != 0 {
            *out_p1 = lookup_name(pg::get_rel_namespace(relid), true).cast();
        }
        if !p0.is_null() && (*p0).type_.0 == lay.t_renamestmt as u32 {
            let rs = &*p0.cast::<pg::RenameStmt>();
            let rt = rs.renameType.0;
            if rt == lay.object_schema as u32 || rt == lay.object_column as u32 {
                *out_i0 = if rt == lay.object_schema as u32 { 1 } else { 2 };
                (*out_p2, *out_p3) = (rs.subname.cast(), rs.newname.cast());
            } else if rt == lay.object_table as u32 || rt == lay.object_matview as u32 || rt == lay.object_index as u32 {
                *out_i0 = if rt == lay.object_index as u32 { 4 } else { 3 };
                *out_u1 = if rt == lay.object_index as u32 && relid != 0 {
                    u64::from(pg::IndexGetRelation(relid, false))
                } else {
                    0
                };
                (*out_p2, *out_p3) = ((*rs.relation).relname.cast(), rs.newname.cast());
            }
        } else if !p0.is_null() && (*p0).type_.0 == lay.t_alterobjectschemastmt as u32 {
            let as_st = &*p0.cast::<pg::AlterObjectSchemaStmt>();
            let ot = as_st.objectType.0;
            if ot == lay.object_table as u32 || ot == lay.object_matview as u32 {
                *out_i0 = 5;
                *out_p3 = as_st.newschema.cast();
            }
        }
    };
    pub sift_cm_names_check_rename(
        p0: Handle,
        follow_ddl: unsafe fn(Handle, ErrorBuf) -> Status,
    ) => {
        let stmt = p0.cast::<pg::Node>();
        let lay = pg_layout();
        if !stmt.is_null()
            && ((*stmt).type_.0 == lay.t_renamestmt as u32 || (*stmt).type_.0 == lay.t_alterobjectschemastmt as u32)
        {
            if pg::SPI_connect() != pg::SPI_OK_CONNECT {
                raise_pg(pg::ERRCODE_INTERNAL_ERROR, c"sift: SPI_connect failed", None);
            }
            sys::sift_rs_names_set_following(true);
            let res = sift_pg_base::pg::guard(|| {
                sift_pg_base::guard::call_host(|eb| follow_ddl(p0, eb))
            });
            sys::sift_rs_names_set_following(false);
            sys::sift_rs_names_before_clear();
            let _ = pg::SPI_finish();
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e)),
                Err(e) => sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(sift_host::SiftError::from(e))),
            }
        }
    };
    pub sift_cm_names_namespace(host: u64, out: *mut Handle) => {
        *out = lookup_name(pg::get_rel_namespace(host as u32), true).cast();
    };
    pub sift_cm_names_parse_options(p0: Handle, from: Handle, to: Handle, out: *mut u64) => {
        let fc = &*p0.cast::<pg::FunctionCallInfoBaseData>();
        let arg0 = (*fc.args.as_ptr()).value;
        let a = pg::pg_detoast_datum(arg0 as *mut pg::varlena).cast::<pg::ArrayType>();
        let (mut elems, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), 0 as c_int);
        pg::deconstruct_array_builtin(a, TEXTOID, &mut elems, &mut nulls, &mut n);
        let len = n.max(0) as usize;
        let (elem_s, null_s) = (opt_slice_mut(elems, len), opt_slice(nulls, len));
        for (el, &isn) in elem_s.iter_mut().zip(null_s) {
            if !isn {
                let s = pg::text_to_cstring((*el) as *mut pg::varlena);
                let rw = crate::names::sift_names_rewrite_expr(s, from.cast(), to.cast());
                *el = pg::cstring_to_text(rw) as usize;
            }
        }
        let ndim = (*a).ndim;
        let nd = ndim.max(0) as usize;
        let hdr_sz = size_of::<pg::ArrayType>();
        let arr_b = opt_slice(a.cast::<u8>(), hdr_sz + nd * 2 * size_of::<c_int>());
        let dims = arr_b[hdr_sz..].as_ptr().cast_mut().cast::<c_int>();
        let lbs = arr_b[hdr_sz + nd * size_of::<c_int>()..].as_ptr().cast_mut().cast::<c_int>();
        let res = pg::construct_md_array(elems, nulls, ndim, dims, lbs, TEXTOID, -1, false, TYPALIGN_INT);
        *out = res.addr() as u64;
    };
    pub sift_cm_names_positions(indexoid: u64, attno: i64, p0: Handle, out_p1: *mut Handle, out_i1: *mut i64) => {
        let ioid = indexoid as u32;
        let tp = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, ioid as usize);
        if tp.is_null() {
            let msg = format!("sift: cache lookup failed for index {ioid}");
            let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
            raise_pg(pg::ERRCODE_INTERNAL_ERROR, &cmsg, None);
        }
        let ix = &*tuple_struct_bytes(&*tp).as_ptr().cast::<pg::FormData_pg_index>();
        let natts = ix.indnatts.max(0) as usize;
        let pa = sift_pg_base::pg::server::MemoryContextAlloc(
            pg_externs::CurrentMemoryContext,
            natts.max(1) * core::mem::size_of::<c_int>(),
        )
        .cast::<c_int>();
        let pa_s = opt_slice_mut(pa, natts);
        let mut np = 0usize;
        let target = cstr_lossy(p0.cast());
        for (pos, &key) in opt_slice(ix.indkey.values.as_ptr(), natts).iter().enumerate() {
            if key == attno as i16 && cstr_lossy(pg::get_attname(ioid, (pos + 1) as i16, false)) != target {
                pa_s[np] = pos as c_int;
                np += 1;
            }
        }
        pg::ReleaseSysCache(tp);
        (*out_p1, *out_i1) = (pa.cast(), np as i64);
    };
    pub sift_cm_names_rekey(heap: Handle, p1: Handle, bhash: u64, shash: u64) => {
        sys::sift_derived_rekey(heap.cast(), p1.cast(), bhash as u32, shash as u32);
    };
    pub sift_cm_names_rename_attribute(indexoid: u64, pos: i64, p0: Handle) => {
        let attrel = pg_server::table_open(pg::AttributeRelationId, ROW_EXCLUSIVE_LOCK);
        let tp = pg::SearchSysCacheCopy(
            pg::SysCacheIdentifier::ATTNUM.0 as c_int,
            indexoid as u32 as usize,
            ((pos as i16) + 1) as u16 as usize,
            0,
            0,
        );
        if tp.is_null() {
            let msg = format!("column {} of relation with OID {} does not exist", pos + 1, indexoid as u32);
            let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
            raise_pg(pg_layout().errcode_undefined_column, &cmsg, None);
        }
        let att = &mut *tuple_struct_bytes(&*tp).as_ptr().cast_mut().cast::<pg::FormData_pg_attribute>();
        let bytes = cstr_lossy(p0.cast());
        let bytes = bytes.as_bytes();
        let copy_len = bytes.len().min(att.attname.data.len() - 1);
        att.attname.data.fill(0);
        for (dst, &b) in att.attname.data[..copy_len].iter_mut().zip(bytes) {
            *dst = b as c_char;
        }
        sys::sift_cat_update(attrel.cast(), tp.cast());
        pg::heap_freetuple(tp);
        pg_externs::table_close(attrel, ROW_EXCLUSIVE_LOCK);
        pg::CommandCounterIncrement();
    };
    pub sift_cm_names_set_options(p0: Handle, renamed: Handle) => sift_col_set_options(p0.cast(), renamed.cast());
    pub sift_cm_names_spi_oids(sql: Handle, err_msg: Handle, out_p2: *mut Handle, out_i0: *mut i64) => {
        if pg::SPI_execute(sql.cast(), true, 0) != pg::SPI_OK_SELECT {
            let msg = std::ffi::CString::new(cstr_lossy(err_msg.cast()).as_ref()).unwrap_or_default();
            raise_pg(pg::ERRCODE_INTERNAL_ERROR, &msg, None);
        }
        let n = pg::SPI_processed as usize;
        let rels = if n > 0 {
            sift_pg_base::pg::server::MemoryContextAlloc(
                pg_externs::CurrentMemoryContext,
                n * core::mem::size_of::<u32>(),
            )
            .cast::<u32>()
        } else {
            ptr::null_mut()
        };
        let tuptable = pg::SPI_tuptable;
        for (&val, dst) in opt_slice((*tuptable).vals, n).iter().zip(opt_slice_mut(rels, n)) {
            let mut nl = false;
            *dst = pg::SPI_getbinval(val, (*tuptable).tupdesc, 1, &mut nl) as u32;
        }
        (*out_p2, *out_i0) = (rels.cast(), n as i64);
    };
    pub sift_cm_names_suggest_info(p0: Handle, col: Handle, out_i0: *mut i64, out_u0: *mut u64, out_b0: *mut bool) => {
        let rel = p0.cast::<pg::RelationData>();
        let relid = (*rel).rd_id;
        if pg::pg_class_aclcheck(relid, pg::GetUserId(), pg::ACL_SELECT as u64) != pg::AclResult::ACLCHECK_OK {
            pg::aclcheck_error(
                pg::AclResult(pg_layout().aclcheck_no_priv as u32),
                pg::get_relkind_objtype((*(*rel).rd_rel).relkind),
                (*(*rel).rd_rel).relname.data.as_ptr(),
            );
        }
        if pg::check_enable_rls(relid, 0, false) == pg::RLS_ENABLED as c_int {
            let rname = sift_pg_base::cstr::cstr_lossy((*(*rel).rd_rel).relname.data.as_ptr());
            let msg = format!("\"{rname}\" has row-level security");
            let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
            raise_pg(
                pg::ERRCODE_FEATURE_NOT_SUPPORTED,
                &cmsg,
                Some(c"Declare the paths by hand: the documents are not read past a policy."),
            );
        }
        let attno = pg::get_attnum(relid, col.cast());
        *out_i0 = i64::from(attno);
        if attno > 0 && i32::from(attno) <= (*(*rel).rd_att).natts {
            let a = &*pg::TupleDescAttr((*rel).rd_att, (attno - 1) as usize);
            (*out_u0, *out_b0) = (u64::from(a.atttypid), attr_is_virtual(a));
        }
    };
    pub sift_r3_pred_tz_to_date_try(d: usize, out_day: *mut i32, out_valid_neighbors: *mut bool) => {
        let day = pg::DirectFunctionCall1Coll(Some(pg::timestamptz_date), 0, d) as i32;
        *out_day = day;
        *out_valid_neighbors = is_valid_date(day - 1) && is_valid_date(day + 1);
    };
    pub sift_r3_pred_handed_sel_try(root: *mut HostPlannerInfo, path: *const pg::IndexPath, infix: bool, out_sel: *mut f64) => {
        let mut quals: *mut pg::List = ptr::null_mut();
        for ic in PgListRef::<pg::IndexClause>::from_raw((*path).indexclauses.cast()).iter().flatten() {
            for ri in PgListRef::<pg::RestrictInfo>::from_raw((*ic.as_ptr()).indexquals.cast()).iter().flatten() {
                let oe = (*ri.as_ptr()).clause.cast::<pg::OpExpr>();
                let mut handed: *mut pg::Expr = ptr::null_mut();
                if !oe.is_null() && (*oe).xpr.type_ == pg::NodeTag::T_OpExpr {
                    let args = PgListRef::<pg::Node>::from_raw((*oe).args.cast());
                    if args.len() == 2 {
                        let a0 = args.iter().next().flatten();
                        let a1 = args.iter().nth(1).flatten();
                        if let (Some(a0), Some(a1)) = (a0, a1)
                            && (*a1.as_ptr()).type_ == pg::NodeTag::T_Const
                            && !(*a1.as_ptr().cast::<pg::Const>()).constisnull
                            && pg::get_op_opfamily_strategy(
                                (*oe).opno,
                                opt_slice((*(*path).indexinfo).opfamily, (*(*path).indexinfo).ncolumns.max(0) as usize)
                                    [(*ic.as_ptr()).indexcol as usize],
                            ) == COL_STRAT_LIKE as c_int
                        {
                            let cn = &*a1.as_ptr().cast::<pg::Const>();
                            let cstr = pg::text_to_cstring(cn.constvalue as *mut pg::varlena);
                            let len = cstr_lossy(cstr).len() as c_int;
                            let (mut hpat, mut kind) = (ptr::null_mut(), 0 as c_int);
                            let mut eb = SiftErrBuf::default();
                            let st = sys::sift_rs_col_like_handed_pattern(cstr, len, infix, &mut hpat, &mut kind, &mut eb);
                            if st != SiftStatus::Ok {
                                sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
                                    Err(sift_pg_base::guard::err_from_buf(st, &eb))
                                });
                            }
                            if kind == 1 {
                                let nc = pg::makeConst(
                                    cn.consttype,
                                    cn.consttypmod,
                                    cn.constcollid,
                                    -1,
                                    pg::cstring_to_text(hpat) as usize,
                                    false,
                                    false,
                                );
                                handed = pg::make_opclause(
                                    (*oe).opno,
                                    (*oe).opresulttype,
                                    false,
                                    a0.as_ptr().cast(),
                                    nc.cast(),
                                    (*oe).opcollid,
                                    (*oe).inputcollid,
                                );
                            } else if kind == 2 {
                                let nt = sift_pg_base::pg::server::MemoryContextAllocZero(
                                    pg_externs::CurrentMemoryContext,
                                    core::mem::size_of::<pg::NullTest>(),
                                )
                                .cast::<pg::NullTest>();
                                (*nt).xpr.type_ = pg::NodeTag::T_NullTest;
                                (*nt).arg = a0.as_ptr().cast();
                                (*nt).nulltesttype = pg::NullTestType::IS_NOT_NULL;
                                (*nt).location = -1;
                                handed = nt.cast();
                            }
                        }
                    }
                }
                let item = if !handed.is_null() { handed.cast() } else { ri.as_ptr().cast() };
                quals = pg_server::lappend(quals.cast(), item).cast();
            }
        }
        *out_sel = if quals.is_null() {
            1.0
        } else {
            pg::clauselist_selectivity(
                root.cast(),
                quals,
                (*(*(*path).indexinfo).rel).relid as c_int,
                pg::JoinType::JOIN_INNER,
                ptr::null_mut(),
            )
        };
    };
    pub sift_r3_lock_wait_for_lockers_try(relid: u32, mode: c_int) => {
        let tag = pg::LOCKTAG {
            locktag_field1: pg::MyDatabaseId,
            locktag_field2: relid,
            locktag_field3: 0,
            locktag_field4: 0,
            locktag_type: pg::LOCKTAG_RELATION as u8,
            locktag_lockmethodid: 1,
        };
        pg::WaitForLockers(tag, mode, false);
    };
    pub sift_r3_th_drop_trigger(index: *mut HostRel, trig_oid: u32) => {
        let rid = (*index.cast::<pg::RelationData>()).rd_id;
        sys::sift_undepend(pg::RelationRelationId, rid, DEPENDENCY_NORMAL, TRIGGER_RELATION_ID, trig_oid);
        pg::CommandCounterIncrement();
        sys::sift_col_track_delete_trigger(trig_oid);
    };
    pub sift_r3_th_enable_trigger(heap: *mut HostRel, relid: u32, name: *const c_char) => {
        let h = heap.cast::<pg::RelationData>();
        let rel = if relid == (*h).rd_id { h } else { pg_server::table_open(relid, ACCESS_SHARE_LOCK).cast() };
        pg::EnableDisableTrigger(rel, name, 0, pg::TRIGGER_FIRES_ALWAYS as c_char, false, false, SHARE_ROW_EXCLUSIVE_LOCK);
        if rel != h {
            pg_externs::table_close(rel.cast(), NO_LOCK);
        }
    };
    pub sift_r3_th_lock_to_arm_heap(heap: *mut HostRel, relid: u32) => {
        if !pg::CheckRelationLockedByMe(heap.cast(), SHARE_ROW_EXCLUSIVE_LOCK, true)
            && !pg::ConditionalLockRelationOid(relid, SHARE_ROW_EXCLUSIVE_LOCK)
        {
            crate::am::tramps::sift_col_drain_writers(relid, SHARE_ROW_EXCLUSIVE_LOCK);
            pg::LockRelationOid(relid, SHARE_ROW_EXCLUSIVE_LOCK);
        }
    };
    pub sift_r3_th_open_copy_origin(heap: *mut HostRel, index: *mut HostRel, origin: u32, orig_out: *mut *mut HostRel) => {
        *orig_out = ptr::null_mut();
        let idx = index.cast::<pg::RelationData>();
        let o = if origin != 0 && origin != (*idx).rd_id {
            pg_externs::try_relation_open(origin, ACCESS_SHARE_LOCK).cast::<pg::RelationData>()
        } else {
            ptr::null_mut()
        };
        if !o.is_null() {
            let (a, b) = (&*(*idx).rd_index, &*(*o).rd_index);
            let h_id = (*heap.cast::<pg::RelationData>()).rd_id;
            let natt = a.indnatts.max(0) as usize;
            let nkey = a.indnkeyatts.max(0) as usize;
            let same = (*(*o).rd_rel).relkind == b'i' as c_char
                && (*(*o).rd_rel).relam == (*(*idx).rd_rel).relam
                && b.indrelid == h_id
                && b.indnatts == a.indnatts
                && b.indnkeyatts == a.indnkeyatts
                && b.indisunique == a.indisunique
                && opt_slice(b.indkey.values.as_ptr(), natt) == opt_slice(a.indkey.values.as_ptr(), natt)
                && opt_slice((*o).rd_opfamily, nkey) == opt_slice((*idx).rd_opfamily, nkey)
                && opt_slice((*o).rd_indcollation, nkey) == opt_slice((*idx).rd_indcollation, nkey)
                && pg::equal(pg::RelationGetIndexExpressions(o).cast(), pg::RelationGetIndexExpressions(idx).cast())
                && pg::equal(pg::RelationGetIndexPredicate(o).cast(), pg::RelationGetIndexPredicate(idx).cast());
            if same {
                *orig_out = o.cast();
            } else {
                pg_externs::RelationClose(o.cast());
                pg::UnlockRelationOid(origin, ACCESS_SHARE_LOCK);
            }
        }
    };
    pub sift_r3_th_subscribed(relid: u32, out: *mut bool) => {
        *out = false;
        let rel = pg_server::table_open(pg::SubscriptionRelRelationId, ACCESS_SHARE_LOCK);
        let mut key: pg::ScanKeyData = sift_pg_base::zero::FromZeros::new_zeroed();
        pg::ScanKeyInit(
            &mut key,
            pg::Anum_pg_subscription_rel_srrelid,
            pg::BTEqualStrategyNumber as u16,
            pg::F_OIDEQ,
            relid as usize,
        );
        let scan = pg::systable_beginscan(rel.cast(), 0, false, ptr::null_mut(), 1, &mut key);
        let res = sift_pg_base::pg::guard(|| {
            *out = !pg::systable_getnext(scan).is_null();
        });
        pg::systable_endscan(scan);
        pg_externs::table_close(rel, ACCESS_SHARE_LOCK);
        if let Err(e) = res {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(sift_host::SiftError::from(e)));
        }
    };
}
