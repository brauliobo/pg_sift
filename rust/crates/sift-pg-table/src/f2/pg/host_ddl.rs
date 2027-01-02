//! Table DDL, upgrade, catalog, and attribute inspection host operations ported from `postgres/am/table/leaf.c`.

use super::SiftError;
use super::host::{AfterDdl, AlterCmd, AlterType, DefAttr, MissingCell, OptionVisit, TablePathVisit};
use super::host_exec::{attr_bare_bytes, attr_has_leaf};
use crate::leaf::CSiftTblF2ExtraPrefix;
use crate::types::CSiftF2Store;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftColShredAdapter;
use sift_pg_base::abi::sift_types::CSiftCell;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::shred::jsonb_values::sift_col_shred_create_for;
use sift_pg_col::shred::pg::sift_shred_array_elem_ok;
use sift_pg_sys::pg::{self as pg_sys, AlterTableStmt, NodeTag};

const TBL_AM_SCOPE: i32 = 7;
const TBL_FORMAT2_MAJOR: i32 = 2;
const ALTER_CMD_SUBTYPE_OFF: usize = 4;
const ALTER_CMD_NAME_OFF: usize = 8;
const ALTER_CMD_DEF_OFF: usize = 32;
const ALTER_OBJ_SCHEMA_OBJTYPE_OFF: usize = 4;
const COLDEF_TYPENAME_OFF: usize = 16;
const COLDEF_RAW_DEFAULT_OFF: usize = 48;

#[inline]
fn relid_relam(relid: pg_sys::Oid) -> pg_sys::Oid {
    unsafe {
        let rel = pg_sys::RelationIdGetRelation(relid);
        if rel.is_null() {
            return 0;
        }
        let am = (*(*rel).rd_rel).relam;
        pg_sys::RelationClose(rel);
        am
    }
}

fn f2_ddl_idx_exprs(idx: pg_sys::Relation, attnum: pg_sys::AttrNumber, bs: &mut *mut pg_sys::Bitmapset) {
    unsafe {
        let mut isnull = false;
        let e =
            pg_sys::SysCacheGetAttr(pg_sys::SysCacheIdentifier::INDEXRELID, (*idx).rd_indextuple, attnum, &mut isnull);
        if !isnull {
            let s = pg_sys::text_to_cstring(e as *const pg_sys::varlena);
            let node = pg_sys::stringToNode(s).cast::<pg_sys::Node>();
            pg_sys::pull_varattnos(node, 1, bs);
        }
    }
}

fn f2_ddl_tc_rewrites(
    rel: pg_sys::Relation,
    an: pg_sys::AttrNumber,
    uexpr: *mut pg_sys::Node,
    tid: pg_sys::Oid,
    tm: i32,
) -> bool {
    unsafe {
        let at = pg_sys::TupleDescAttr((*rel).rd_att, (an - 1) as usize);
        let ps = pg_sys::make_parsestate(ptr::null_mut());
        let nsitem = pg_sys::addRangeTableEntryForRelation(
            ps,
            rel,
            pg_sys::AccessShareLock as i32,
            ptr::null_mut(),
            false,
            true,
        );
        pg_sys::addNSItemToQuery(ps, nsitem, false, true, true);
        let mut e = if !uexpr.is_null() {
            pg_sys::transformExpr(
                ps,
                pg_sys::copyObjectImpl(uexpr.cast()).cast(),
                pg_sys::EXPR_KIND_ALTER_COL_TRANSFORM,
            )
        } else {
            pg_sys::makeVar(1, an, (*at).atttypid, (*at).atttypmod, (*at).attcollation, 0).cast()
        };
        e = pg_sys::coerce_to_target_type(
            ps,
            e,
            pg_sys::exprType(e),
            tid,
            tm,
            pg_sys::COERCION_ASSIGNMENT,
            pg_sys::COERCE_IMPLICIT_CAST,
            -1,
        );
        if !e.is_null() {
            e = pg_sys::expression_planner(e.cast()).cast();
        }
        loop {
            if !e.is_null() && (*e).type_ == NodeTag::T_Var && (*e.cast::<pg_sys::Var>()).varattno == an {
                return false;
            }
            if !e.is_null() && (*e).type_ == NodeTag::T_RelabelType {
                e = (*e.cast::<pg_sys::RelabelType>()).arg.cast();
            } else if !e.is_null()
                && (*e).type_ == NodeTag::T_CoerceToDomain
                && !sift_pg_sys::version::domain_has_constraints((*e.cast::<pg_sys::CoerceToDomain>()).resulttype)
            {
                e = (*e.cast::<pg_sys::CoerceToDomain>()).arg.cast();
            } else {
                return true;
            }
        }
    }
}

pg_try! {
    hot_index(
        in_store: *mut CSiftF2Store,
        in_index: u32,
        in_attrs: *mut sift_abi::PgBitmapset,
    ) -> *mut sift_abi::PgBitmapset => {
        let x = &mut *(*in_store).host_data.cast::<CSiftTblF2ExtraPrefix>();
        let mut hb: *mut pg_sys::Bitmapset = in_attrs.cast();
        let idx = pg_sys::index_open(in_index, pg_sys::AccessShareLock as i32);
        let t2 = pg_sys::SearchSysCache1(pg_sys::SysCacheIdentifier::INDEXRELID, pg_sys::ObjectIdGetDatum(in_index));
        if !(*(*idx).rd_indam).amsummarizing && !crate::host::sift_am_oid_is_derived((*(*idx).rd_rel).relam) {
            let ind = &*(*idx).rd_index;
            for &att in opt_slice(ind.indkey.values.as_ptr(), ind.indnatts.max(0) as usize) {
                if att != 0 {
                    hb = pg_sys::bms_add_member(hb, i32::from(att) - pg_sys::FirstLowInvalidHeapAttributeNumber);
                }
            }
            f2_ddl_idx_exprs(idx, pg_sys::Anum_pg_index_indexprs as i16, &mut hb);
            f2_ddl_idx_exprs(idx, pg_sys::Anum_pg_index_indpred as i16, &mut hb);
        }
        pg_sys::index_close(idx, pg_sys::AccessShareLock as i32);
        if !t2.is_null() {
            let fi = &*pg_sys::GETSTRUCT::<pg_sys::FormData_pg_index>(t2);
            x.has_unique |= fi.indisunique || fi.indisexclusion;
            x.has_exclusion |= fi.indisexclusion;
            pg_sys::ReleaseSysCache(t2);
        }
        hb.cast()
    };
    store_index_attrs(in_relation: *mut sift_abi::HostRel, in_store: *mut CSiftF2Store) => {
        let x = &mut *(*in_store).host_data.cast::<CSiftTblF2ExtraPrefix>();
        let rel: pg_sys::Relation = in_relation.cast();
        x.key_attrs = pg_sys::bms_copy(pg_sys::RelationGetIndexAttrBitmap(rel, pg_sys::IndexAttrBitmapKind(pg_sys::INDEX_ATTR_BITMAP_KEY as u32))).cast();
        x.summarized_attrs = pg_sys::bms_copy(pg_sys::RelationGetIndexAttrBitmap(rel, pg_sys::IndexAttrBitmapKind(pg_sys::INDEX_ATTR_BITMAP_SUMMARIZED as u32))).cast();
    };
    drop_derived(in_index: u32) -> bool => {
        let is_d = crate::host::sift_am_oid_is_derived(relid_relam(in_index));
        if is_d {
            let obj = pg_sys::ObjectAddress {
                classId: pg_sys::RelationRelationId,
                objectId: in_index,
                objectSubId: 0,
            };
            crate::host::sift_drop_object((&raw const obj).cast());
        }
        is_d
    };
    scope_attrs(
        in_relation: *mut sift_abi::HostRel,
        in_store: *const CSiftF2Store,
        in_index: u32,
        in_attrs: *mut sift_abi::PgBitmapset,
    ) -> *mut sift_abi::PgBitmapset => {
        let mut out = in_attrs;
        if crate::host::sift_derived_kind(relid_relam(in_index)) == TBL_AM_SCOPE {
            let i = pg_sys::try_index_open(in_index, pg_sys::AccessShareLock as i32);
            if !i.is_null() {
                out = crate::host::sift_f2s_scope_attrs_for(in_relation, in_store, i.cast(), in_attrs);
                pg_sys::index_close(i, pg_sys::AccessShareLock as i32);
            }
        }
        out
    };
    test_open_inner(in_oid: u32, in_mode: i32, in_require: bool) -> *mut sift_abi::HostRel => {
        let tup = pg_sys::SearchSysCache1(pg_sys::SysCacheIdentifier::RELOID, pg_sys::ObjectIdGetDatum(in_oid));
        if tup.is_null() {
            ptr::null_mut()
        } else {
            pg_sys::ReleaseSysCache(tup);
            let rel = pg_sys::relation_open(in_oid, in_mode);
            if in_require {
                crate::am::router::sift_tbl_require(rel.cast::<sift_abi::HostRel>().as_ref());
            }
            rel.cast()
        }
    };
    alter_cmd(in_stmt: *mut AlterTableStmt, in_index: i32) -> AlterCmd => {
        let Some(cmd) = PgListRef::<u8>::from_raw((*in_stmt).cmds).get(in_index as usize) else {
            return AlterCmd::default();
        };
        let c = opt_slice(cmd.as_ptr(), ALTER_CMD_DEF_OFF + size_of::<*mut sift_abi::PgNode>());
        let subtype = ptr::read_unaligned(c[ALTER_CMD_SUBTYPE_OFF..].as_ptr().cast::<c_int>());
        let kind = match subtype {
            pg_sys::AT_AddColumn => 1,
            pg_sys::AT_DropNotNull => 2,
            pg_sys::AT_DropColumn => 3,
            pg_sys::AT_DropConstraint => 4,
            pg_sys::AT_AlterColumnType => 5,
            pg_sys::AT_SetTableSpace => 6,
            pg_sys::AT_SetLogged => 7,
            pg_sys::AT_SetUnLogged => 8,
            pg_sys::AT_SetAccessMethod => 9,
            _ => 0,
        };
        let name = ptr::read_unaligned(c[ALTER_CMD_NAME_OFF..].as_ptr().cast::<*const c_char>());
        let def = ptr::read_unaligned(c[ALTER_CMD_DEF_OFF..].as_ptr().cast::<*mut sift_abi::PgNode>());
        AlterCmd { ok: true, kind, name, def, default_am: pg_sys::default_table_access_method }
    };
    not_null_name(in_relation: *mut sift_abi::HostRel, in_column: *const c_char) -> *const c_char => {
        let rel: pg_sys::Relation = in_relation.cast();
        sift_pg_sys::version::find_not_null_constraint_name((*(*rel).rd_rel).oid, in_column)
    };
    alter_type(
        in_relation: *mut sift_abi::HostRel,
        in_def: *mut sift_abi::PgNode,
        in_column: *const c_char,
    ) -> AlterType => {
        let rel: pg_sys::Relation = in_relation.cast();
        let an = pg_sys::get_attnum((*(*rel).rd_rel).oid, in_column);
        let def_b = opt_slice(in_def.cast::<u8>(), COLDEF_RAW_DEFAULT_OFF + size_of::<*mut pg_sys::Node>());
        let type_name = ptr::read_unaligned(def_b[COLDEF_TYPENAME_OFF..].as_ptr().cast::<*const pg_sys::TypeName>());
        let raw_default = ptr::read_unaligned(def_b[COLDEF_RAW_DEFAULT_OFF..].as_ptr().cast::<*mut pg_sys::Node>());
        let base = pg_sys::getBaseType(pg_sys::typenameTypeId(ptr::null_mut(), type_name));
        if an <= 0 {
            AlterType { base, attnum: an, ..AlterType::default() }
        } else {
            let fr = pg_sys::TupleDescAttr((*rel).rd_att, (an - 1) as usize);
            let mut to = *fr;
            let mut sc = 0u8;
            pg_sys::typenameTypeIdAndMod(ptr::null_mut(), type_name, &mut to.atttypid, &mut to.atttypmod);
            pg_sys::get_typlenbyval(to.atttypid, &mut to.attlen, &mut to.attbyval);
            let flags = (crate::host::sift_f2_kind_of_attribute(fr.cast()) as u32)
                | ((crate::host::sift_f2_kind_of_attribute((&raw const to).cast()) as u32) << 8)
                | (u32::from(attr_bare_bytes(fr)) << 16)
                | (u32::from(attr_bare_bytes(&raw const to)) << 17)
                | (u32::from(crate::host::sift_f2_attr_num64(fr.cast(), &mut sc)) << 18);
            let rewrites = f2_ddl_tc_rewrites(rel, an, raw_default, to.atttypid, to.atttypmod);
            let kind = pg_sys::format_type_be(to.atttypid);
            let quoted = pg_sys::quote_identifier(in_column);
            AlterType { base, attnum: an, flags, rewrites, kind, quoted }
        }
    };
    after_ddl(in_relation: *mut sift_abi::HostRel, in_stmt: *mut sift_abi::PgNode) -> AfterDdl => {
        let table = sift_pg_base::pg::externs::sift_tbl_is_table(in_relation);
        let tag = (*in_stmt.cast::<pg_sys::Node>()).type_;
        let stmt_b = opt_slice(in_stmt.cast::<u8>(), ALTER_OBJ_SCHEMA_OBJTYPE_OFF + size_of::<c_int>());
        let schema = tag == pg_sys::T_AlterObjectSchemaStmt
            && ptr::read_unaligned(stmt_b[ALTER_OBJ_SCHEMA_OBJTYPE_OFF..].as_ptr().cast::<c_int>())
                == pg_sys::OBJECT_TABLE.0 as c_int;
        let alter = tag == NodeTag::T_AlterTableStmt;
        AfterDdl { table, schema, alter }
    };
    upgrade_open(in_oid: u32) -> *mut sift_abi::HostRel => {
        crate::host::sift_require_writable(c"sift.upgrade_table()".as_ptr());
        let rel = crate::host::sift_open_target(in_oid, pg_sys::AccessExclusiveLock as i32, pg_sys::ACL_MAINTAIN as u32)
            .cast::<sift_abi::HostRel>();
        crate::am::router::sift_tbl_require(rel.as_ref());
        rel
    };
    upgrade_peek(in_relation: *mut sift_abi::HostRel) -> u64 => {
        crate::host::sift_meta_peek_format_u64(in_relation)
    };
    upgrade_major(in_relation: *mut sift_abi::HostRel) -> u64 => {
        u64::from(crate::host::sift_meta_resolve_major(in_relation))
    };
    def_attr(in_relation: *mut sift_abi::HostRel, in_number: i32) -> DefAttr => {
        let rel: pg_sys::Relation = in_relation.cast();
        let att = pg_sys::TupleDescAttr((*rel).rd_att, (in_number - 1) as usize);
        let flags = u64::from((*att).attisdropped)
            | (u64::from((*att).atthasmissing) << 1)
            | (u64::from(attr_has_leaf(&*att)) << 2)
            | (u64::from((*att).atttypid == pg_sys::JSONBOID || sift_shred_array_elem_ok(pg_sys::get_element_type((*att).atttypid))) << 3)
            | ((crate::host::sift_f2_kind_of_attribute(att.cast()) as u32 as u64) << 8);
        DefAttr { flags, name: (*att).attname.data.as_ptr() }
    };
    missing_cell(
        in_relation: *mut sift_abi::HostRel,
        in_store: *const CSiftF2Store,
        in_context: *mut sift_abi::HostMemCtx,
        in_number: i32,
        in_copy: bool,
        out_cell: *mut CSiftCell,
    ) -> MissingCell => {
        let desc = (*in_relation.cast::<pg_sys::RelationData>()).rd_att;
        let at = pg_sys::TupleDescAttr(desc, (in_number - 1) as usize);
        let mut is_null = false;
        let mut val = pg_sys::getmissingattr(desc, in_number, &mut is_null);
        if !is_null {
            if in_copy {
                val = pg_sys::datumCopy(val, (*at).attbyval, (*at).attlen.into());
            }
            crate::host::sift_f2_cell_of_datum(in_store, at.cast(), val as u64, in_context, false, out_cell);
        }
        MissingCell { is_null, datum: val }
    };
    table_paths(in_oid: u32, in_visit: TablePathVisit, in_arg: *mut u8) => {
        let nsp = pg_sys::get_namespace_oid(c"sift".as_ptr(), true);
        let roid = if nsp != 0 { pg_sys::get_relname_relid(c"table_paths".as_ptr(), nsp) } else { 0 };
        if roid != 0 {
            let pr = pg_sys::table_open(roid, pg_sys::AccessShareLock as i32);
            let mut key = pg_sys::ScanKeyData::new_zeroed();
            pg_sys::ScanKeyInit(&mut key, 1, pg_sys::BTEqualStrategyNumber as u16, pg_sys::F_OIDEQ, pg_sys::ObjectIdGetDatum(in_oid));
            let scan = pg_sys::systable_beginscan(pr, 0, false, ptr::null_mut(), 1, &mut key);
            loop {
                let tup = pg_sys::systable_getnext(scan);
                if tup.is_null() { break; }
                let mut isn = false;
                let nm = pg_sys::heap_getattr(tup, 2, (*pr).rd_att, &mut isn) as *const pg_sys::NameData;
                let path_d = pg_sys::heap_getattr(tup, 3, (*pr).rd_att, &mut isn);
                let path_s = pg_sys::text_to_cstring(path_d as *const pg_sys::varlena);
                in_visit(in_arg, (*nm).data.as_ptr(), path_s);
            }
            pg_sys::systable_endscan(scan);
            pg_sys::table_close(pr, pg_sys::AccessShareLock as i32);
        }
    };
    read_options(in_oid: u32, in_visit: OptionVisit, in_arg: *mut u8) => {
        struct VisitCtx {
            visit: OptionVisit,
            arg: *mut u8,
        }
        unsafe extern "C" fn tramp(k: *const c_char, v: *const c_char, ctx: *mut core::ffi::c_void) {
            unsafe {
                let c = &*ctx.cast::<VisitCtx>();
                (c.visit)(k, v, c.arg);
            }
        }
        let mut ctx = VisitCtx { visit: in_visit, arg: in_arg };
        crate::am::leaf::sift_tbl_read_rows(in_oid, true, tramp, (&raw mut ctx).cast());
    };
    shred_create_host(
        in_relation: *mut sift_abi::HostRel,
        in_context: *mut sift_abi::HostMemCtx,
        in_paths: *const c_char,
        in_keep: bool,
    ) -> *mut SiftColShredAdapter => {
        let d = (*in_relation.cast::<pg_sys::RelationData>()).rd_att;
        let sh = sift_col_shred_create_for(in_context, d.cast(), (*d).natts, in_paths);
        if in_keep {
            crate::host::sift_col_shred_keep_payloads(sh.cast());
        }
        sh.cast()
    };
}

#[inline]
pub fn test_open(in_oid: u32, in_mode: i32, in_require: bool) -> Result<*mut sift_abi::HostRel, SiftError> {
    let rel = test_open_inner(in_oid, in_mode, in_require)?;
    if rel.is_null() {
        return Err(SiftError::host_sqlstate(
            pg_sys::ERRCODE_UNDEFINED_TABLE as u32,
            format!("relation with OID {in_oid} does not exist"),
        ));
    }
    Ok(rel)
}

#[inline]
pub fn upgrade_rewrite(in_relation: *mut sift_abi::HostRel, in_oid: u32, in_oldest: u32) -> Result<f64, SiftError> {
    // SAFETY: `in_relation` is exclusively locked for the duration of the heap swap.
    unsafe {
        let rel: pg_sys::Relation = in_relation.cast();
        let pers = (*(*rel).rd_rel).relpersistence;
        let tsp = (*(*rel).rd_rel).reltablespace;
        let am = (*(*rel).rd_rel).relam;
        crate::host::sift_tbl_push_new_format(TBL_FORMAT2_MAJOR as u16);
        let res = sift_pg_base::pg::pg_try_call(|| {
            let nid = pg_sys::make_new_heap(in_oid, tsp, am, pers, pg_sys::AccessExclusiveLock as i32);
            let nr = pg_sys::table_open(nid, pg_sys::AccessExclusiveLock as i32);
            let rows = crate::f2::api_dml_scan::sift_tbl_f2_rewrite_rows(
                in_relation.as_ref(),
                nr.cast::<sift_abi::HostRel>().as_ref(),
                in_oldest,
            );
            pg_sys::table_close(nr, pg_sys::NoLock as i32);
            pg_sys::table_close(rel, pg_sys::NoLock as i32);
            sift_pg_sys::version::finish_heap_swap_compat(in_oid, nid, in_oldest, pg_sys::GetOldestMultiXactId(), pers);
            rows
        });
        crate::host::sift_tbl_pop_new_format();
        res
    }
}
