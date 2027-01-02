use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{externs, list_nth_oid, server};
use sift_pg_base::sys;

sift_pg_base::pg_status! {
    pub fn sift_pg_f2agg_mem_allocset_exact_create(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_list_append_unique_ptr(p_0: *mut *mut PgList, p_1: *mut c_void);
    pub fn sift_pg_f2agg_pstrdup(p_0: *mut *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_try_index_open_nowait(p_0: *mut *mut c_void, w_1: u32, s_0: i32, b_0: *mut bool);
    pub fn sift_pg_f2agg_relid_relam(w_0: *mut u32, w_1: u32);
}
sift_pg_base::pg_try_status_fns! {
    pub sift_pg_f2agg_table_close(p_0: *mut HostRel, s_0: i32) => externs::table_close(p_0, s_0);
    pub sift_pg_f2agg_index_close(p_0: *mut HostRel, s_0: i32) => externs::index_close(p_0, s_0);
    pub sift_pg_f2agg_relation_close(p_0: *mut HostRel, s_0: i32) => externs::relation_close(p_0, s_0);
}

use sift_pg_sys::pg::makeNullConst;

use sift_pg_base::pg::{McxtOps, McxtRef};

leaf_try!(Lappend, |r| r.arg0 = server::lappend(r.arg0, r.arg1));
leaf_try!(TableOpen, |r| r.arg0 = server::table_open(r.oid1, r.index0).cast());
leaf_try!(IndexOpen, |r| r.arg0 = server::index_open(r.oid1, r.index0).cast());
leaf_try!(RelationOpen, |r| r.arg0 = server::relation_open(r.oid1, r.index0).cast());
leaf_try!(GetRelName, |r| r.arg0 = sift_pg_sys::pg::get_rel_name(r.oid1).cast());

leaf_plain!(StrVal, |r| {
    r.arg0 = sys::pg_str_value(r.arg0.cast()).cast();
    SiftStatus::Ok
});
leaf_try!(CacheCreateContext, |r| r.arg0 = (crate::host::bindings().crt.sift_cache_create_context)(r.arg1));
leaf_try!(GetAtttype, |r| r.oid0 = externs::get_atttype(r.oid1, r.index0 as i16));
leaf_plain!(IntVal, |r| {
    r.index0 = sys::pg_int_value(r.arg0.cast());
    SiftStatus::Ok
});
leaf_try!(LappendInt, |r| r.arg0 = server::lappend_int(r.arg0, r.index0));
leaf_try!(ListConcatCopy, |r| r.arg0 = server::list_concat_copy(r.arg0, r.arg1));
leaf_try!(ListMember, |r| r.flag0 = server::list_member(r.arg0, r.arg1));
leaf_try!(MakeConst, |r| r.arg0 = server::makeConst(r.oid1, r.index0, r.oid2, r.index1, r.value0, r.flag0, r.flag1));
leaf_try!(MakeFuncExpr, |r| r.arg0 = server::makeFuncExpr(r.oid1, r.oid2, r.arg0, 0, 0, 0).cast());
leaf_try!(MakeNullConst, |r| r.arg0 = makeNullConst(r.oid1, -1, 0));
leaf_try!(MakeRelabelType, |r| {
    let relabel = r.arg1.cast::<sys::RelabelType>();
    r.arg0 = externs::makeRelabelType(
        r.arg0.cast(),
        sys::pg_relabel_resulttype(relabel),
        sys::pg_relabel_resulttypmod(relabel),
        sys::pg_relabel_resultcollid(relabel),
        sys::pg_relabel_format(relabel),
    )
    .cast();
});
leaf_try!(MemAllocsetCreate, |r| r.arg0 =
    (crate::host::bindings().crt.sift_mem_allocset_create)(McxtRef::from_raw(r.arg0).as_ptr(), r.arg1));
leaf_try!(PullVarClause, |r| r.arg0 =
    server::pull_var_clause(r.arg0, sys::pg_layout().pvc_recurse_placeholders).cast());
leaf_plain!(BmsNextMember, |r| {
    r.index0 = sift_pg_base::pg::ast::bms_iter(r.arg0.cast()).find(|&x| x > r.index0).unwrap_or(-1);
    SiftStatus::Ok
});
leaf_plain!(ListNthOid, |r| {
    r.oid0 = list_nth_oid(r.arg0, r.index0 as usize).unwrap_or(0);
    SiftStatus::Ok
});
leaf_try!(CacheCreateContextIn, |r| r.arg0 =
    (crate::host::bindings().crt.sift_cache_create_context_in)(McxtRef::from_raw(r.arg0).as_ptr(), r.arg1));
leaf_try!(RelationGetIndexList, |r| {
    let rel = r.arg0;
    r.arg0 = externs::RelationGetIndexList(rel).cast();
});

use crate::host::bindings;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_sys::pg;

leaf_try!(AllocSetContextCreateInternal, |r| {
    r.arg0 = pg::AllocSetContextCreateInternal(
        McxtRef::from_raw(r.arg0).as_ptr().cast(),
        r.arg1,
        pg::ALLOCSET_SMALL_MINSIZE as usize,
        pg::ALLOCSET_SMALL_INITSIZE as usize,
        pg::ALLOCSET_SMALL_MAXSIZE as usize,
    )
    .cast();
});
leaf_try!(MemInit, |r| (bindings().crt.sift_mem_init)(
    r.arg0.cast(),
    r.arg1,
    McxtRef::from_raw(r.arg2).as_ptr(),
    r.flag0,
    r.index0,
    r.index1,
    r.index2,
));
leaf_try!(MemEnd, |r| (bindings().crt.sift_mem_end)(r.arg0.cast()));
leaf_try!(MemWouldExceed, |r| r.flag0 = (bindings().crt.sift_mem_would_exceed)(r.arg0.cast(), r.value0 as usize));
leaf_try!(MemAlloc, |r| {
    let t = r.arg0.cast::<sift_pg_base::abi::engine::CMemTracker>();
    r.arg0 = (bindings().crt.sift_mem_alloc)(t, (*t).root_cx, r.value0 as usize).cast();
});
leaf_try!(MemPressure, |r| r.oid0 = (bindings().crt.sift_mem_pressure)(r.arg0.cast(), r.flag0) as u32);
leaf_try!(MemUsed, |r| r.value0 = (bindings().crt.sift_mem_used)(r.arg0.cast()) as u64);
leaf_try!(MemBudgetBytes, |r| r.value0 = (bindings().crt.sift_mem_budget_bytes)(r.index0, r.index1, r.index2) as u64);
leaf_try!(MemInit38, |r| {
    let t = pg::palloc0(size_of::<sift_pg_base::abi::engine::CMemTracker>())
        .cast::<sift_pg_base::abi::engine::CMemTracker>();
    (bindings().crt.sift_mem_init)(t, c"proj_sort_rest".as_ptr(), sift_pg_base::pg::mcxt_current(), true, 0, 1, 2);
    r.arg0 = t.cast();
});
leaf_try!(MemEnd39, |r| {
    (bindings().crt.sift_mem_end)(r.arg0.cast());
    pg::pfree(r.arg0.cast());
});
leaf_try!(ListMake1, |r| {
    let mut l = pg::lappend(ptr::null_mut(), r.arg0.cast());
    if r.index0 >= 2 {
        l = pg::lappend(l, r.arg1);
    }
    if r.index0 > 2 {
        for p in [r.arg2, r.arg3, r.arg4] {
            l = pg::lappend(l, p);
        }
    }
    r.arg0 = l.cast();
});
leaf_try!(LappendInt1014, |r| {
    let mut l = ptr::null_mut();
    for v in [r.index0, r.index1, r.index2, r.index3, r.number0 as i32, r.number1 as i32] {
        l = pg::lappend_int(l, v);
    }
    r.arg0 = l.cast();
});
leaf_try!(BmsCopy, |r| r.arg0 = pg::bms_copy(r.arg0.cast()).cast());
leaf_try!(BmsDelMember, |r| r.arg0 = pg::bms_del_member(r.arg0.cast(), r.index0).cast());
leaf_plain!(BmsEqual, |r| {
    r.flag0 = pg::bms_equal(r.arg0.cast(), r.arg1.cast());
    SiftStatus::Ok
});
leaf_try!(PullVarattnos, |r| pg::pull_varattnos(r.arg1.cast(), r.oid1, (&raw mut r.arg0).cast()));
leaf_try!(MakeString, |r| {
    let s = if r.flag0 { pg::pstrdup(r.arg0) } else { r.arg0 };
    r.arg0 = pg::makeString(s).cast();
});
leaf_try!(MakeBoolConst, |r| r.arg0 = pg::makeBoolConst(r.flag0, r.flag1).cast());
leaf_try!(RelationGetDescr, |r| {
    let rel = r.arg0.cast::<pg::RelationData>();
    let nblocks = if r.flag0 { u64::from(pg::RelationGetNumberOfBlocks(rel)) } else { 0 };
    let rd_rel = &*(*rel).rd_rel;
    let rd_idx = (*rel).rd_index;
    r.arg1 = (*rel).rd_att.cast();
    r.arg2 = rd_rel.relname.data.as_ptr().cast_mut();
    r.arg3 = if rd_idx.is_null() { ptr::null_mut() } else { (*rd_idx).indkey.values.as_ptr().cast_mut() };
    r.value0 = nblocks;
    r.oid0 = (*rel).rd_id;
    r.oid1 = rd_rel.relam;
    r.oid2 = if rd_idx.is_null() { 0 } else { (*rd_idx).indrelid };
    r.oid3 = (*rel).rd_locator.spcOid;
    r.oid4 = (*rel).rd_locator.dbOid;
    r.oid5 = (*rel).rd_locator.relNumber;
    r.index0 = i32::from(rd_rel.relnatts);
    r.index1 = i32::from(rd_rel.relkind);
    r.index2 = if rd_idx.is_null() { i32::from(rd_rel.relnatts) } else { i32::from((*rd_idx).indnkeyatts) };
    r.cost0 = f64::from(rd_rel.reltuples);
    r.flag1 = !rd_idx.is_null();
    r.flag2 = !rd_idx.is_null() && (*rd_idx).indisvalid;
    r.flag3 = !rd_idx.is_null() && (*rd_idx).indisready;
    r.flag4 = (*rel).rd_islocaltemp;
});
leaf_plain!(RelationGetDescr212, |r| {
    let rel = r.arg0.cast::<pg::RelationData>();
    let rd_idx = (*rel).rd_index;
    r.index1 = if rd_idx.is_null() && r.index0 <= (*(*rel).rd_att).natts { r.index0 } else { -1 };
    if !rd_idx.is_null() {
        let vals = (*rd_idx).indkey.values.as_ptr();
        for i in 0..((*rd_idx).indnatts as usize) {
            if i32::from(*vals.add(i)) == r.index0 {
                r.index1 = (i + 1) as i32;
            }
        }
    }
    SiftStatus::Ok
});
leaf_plain!(RdIndex, |r| {
    let rd_idx = (*r.arg0.cast::<pg::RelationData>()).rd_index;
    r.index1 = if rd_idx.is_null() {
        r.index0
    } else {
        i32::from(*(*rd_idx).indkey.values.as_ptr().add((r.index0 - 1) as usize))
    };
    SiftStatus::Ok
});
leaf_plain!(TupleDescAttr, |r| {
    let attr = &*pg::TupleDescAttr(r.arg0.cast(), (r.index0 - 1) as usize);
    (r.oid0, r.index1, r.flag0, r.flag1, r.flag2, r.arg0) =
        (attr.atttypid, i32::from(attr.attlen), attr.attbyval, attr.attnotnull, attr.attisdropped, ptr::null_mut());
    SiftStatus::Ok
});
leaf_try!(F2StoreOpen, |r| {
    let rel = r.arg0;
    if r.flag0 {
        let st = crate::storage::store::sift_f2_store_open(rel);
        r.arg1 = (*st).schema.cast();
        r.arg2 = (*st).att_first;
        r.arg3 = st.cast();
        r.arg4 = crate::storage::store::sift_f2_path_key_leaves(st);
        r.oid0 = (*(*st).schema).hash;
        r.index0 = (*st).ncols;
        r.flag0 = true;
        r.flag1 = (*st).spec.time_cols[0] > 0;
        r.flag2 = (*st).headerless;
        (r.arg5, r.arg6, r.index1) = (ptr::null_mut(), ptr::null_mut(), 0);
    } else {
        let cr = if r.flag1 {
            sift_pg_col::am::index_api::sift_col_rel_private(rel, sift_pg_base::pg::mcxt_current())
        } else {
            sift_pg_col::am::index_api::sift_col_rel(rel)
        }
        .cast::<sift_pg_col::am::index_options::CSiftColRel>();
        let fr = crate::storage::root::rel::rel::sift_f2_rel(rel);
        r.arg1 = (*cr).schema.cast();
        r.arg2 = (*cr).first;
        r.arg3 = fr.cast();
        r.arg4 = (*fr).key_leaf().as_ptr().cast_mut();
        r.arg5 = (*fr).key_cols().as_ptr().cast_mut();
        r.arg6 = cr.cast();
        r.oid0 = (*(*cr).schema).hash;
        r.index0 = (*fr).ncols() as i32;
        r.index1 = (*fr).nkey() as i32;
        r.flag0 = false;
        r.flag1 = (*fr).spec.time_cols[0] > 0;
        r.flag2 = (*cr).stale;
    }
});
leaf_try!(F2RelHasEmbeddedPreagg, |r| {
    r.flag0 = !r.arg0.is_null()
        && (*(*r.arg0.cast::<pg::RelationData>()).rd_rel).relkind == crate::consts::RELKIND_INDEX as c_char
        && (*crate::storage::root::rel::rel::sift_f2_rel(r.arg0)).spec.preagg;
});
leaf_try!(GetBaseType, |r| r.oid0 = pg::getBaseType(r.oid1));
leaf_try!(GetArrayType, |r| r.oid0 = pg::get_array_type(r.oid1));
leaf_try!(GetTyplenbyvalalign, |r| {
    let (mut len, mut align): (i16, c_char) = (0, 0);
    pg::get_typlenbyvalalign(r.oid1, &mut len, &mut r.flag0, &mut align);
    (r.index0, r.index1, r.oid1) = (i32::from(len), i32::from(align), 0);
});
leaf_try!(LookupTypeCache, |r| {
    let tc = pg::lookup_type_cache(
        r.oid1,
        pg::TYPECACHE_EQ_OPR_FINFO | pg::TYPECACHE_HASH_PROC_FINFO | pg::TYPECACHE_EQ_OPR,
    );
    r.arg0 = &raw mut (*tc).eq_opr_finfo;
    r.arg1 = &raw mut (*tc).hash_proc_finfo;
    r.oid0 = (*tc).eq_opr;
    r.flag0 = (*tc).eq_opr_finfo.fn_oid != 0 && (*tc).hash_proc_finfo.fn_oid != 0;
    r.oid1 = 0;
});
leaf_try!(LookupTypeCache306, |r| {
    let tc = pg::lookup_type_cache(r.oid1, pg::TYPECACHE_CMP_PROC_FINFO | pg::TYPECACHE_LT_OPR);
    r.arg0 = &raw mut (*tc).cmp_proc_finfo;
    r.oid0 = (*tc).lt_opr;
    r.oid1 = 0;
});
leaf_try!(DefaultBtreeOpfamily, |r| {
    r.oid0 = if r.flag0 {
        (bindings().crt.sift_default_btree_opfamily)(r.oid1)
    } else {
        (*pg::lookup_type_cache(r.oid1, pg::TYPECACHE_BTREE_OPFAMILY)).btree_opf
    };
});
leaf_try!(GetOpcode, |r| r.oid0 = pg::get_opcode(r.oid1));
leaf_plain!(LeafAStripRelabel, |r| {
    let mut n = r.arg0.cast::<pg::Node>();
    while !n.is_null() && (*n).type_ == pg::NodeTag::T_RelabelType {
        n = (*n.cast::<pg::RelabelType>()).arg.cast();
    }
    r.arg0 = n.cast();
    SiftStatus::Ok
});
leaf_plain!(GetTleByResno, |r| {
    let tle = pg::get_tle_by_resno(r.arg0.cast(), r.index0 as i16);
    let mut n = if tle.is_null() { ptr::null_mut() } else { (*tle).expr.cast::<pg::Node>() };
    if r.flag0 {
        while !n.is_null() && (*n).type_ == pg::NodeTag::T_RelabelType {
            n = (*n.cast::<pg::RelabelType>()).arg.cast();
        }
    }
    r.arg0 = n.cast();
    SiftStatus::Ok
});

pub fn leaf_a_phase_visit(which: c_int) {
    #[cfg(feature = "testing")]
    {
        const LEAF_A_DOMS: &str = "col.agg.totals col.pred.membership agg.hybrid.arrays agg.projection.merge col.preagg.overlay agg.scope.map agg.scope.buffer agg.summary.stage col.unnest.schedule agg.two.stream_specs agg.topn.frontier col.journal.lookup_mvcc col.lookup.raw_copy col.lookup.validation";
        const LEAF_A_SPEC: &str = "1:0:totals_begin 2:0:spec_eligible 3:0:bind_part 4:0:try_granule \
            10:1:pred_hash_fill 11:1:pred_set_build 12:1:pred_i64_set 13:1:pred_sets_alloc 14:1:unique_ints \
            20:2:query_insert 21:2:query_grow 22:3:proj_merge_new 23:3:proj_merge_add 24:3:proj_topk_add 25:3:kept_copy \
            30:4:adjust_part 31:4:append_row 32:4:changed_rows 33:4:correction_view 34:4:fold_global 35:4:live_parts \
            36:4:part_baseline 37:4:preagg_live 38:4:predicate_rows 39:4:prepare_live 40:4:live_apply \
            50:5:scope_map_dim_emit 51:6:merge_sort_begin 52:7:agg_two_scope_level 53:7:two_scope_collect_period \
            54:7:collect_span_cube 55:7:collect_dim_groups 56:7:collect_flat_group 57:7:stage_members \
            58:7:two_scope_emit_groups 59:7:emit_one_target 60:8:par_plan_stream 61:8:par_morsel_stream \
            62:9:stream_specs 63:9:stream_spec_ok 64:9:stream_arm 65:10:part_of 66:10:expand_partition \
            67:10:f2_agg_topn_open 68:11:preagg_read_zones 69:12:source_view 70:13:validation_cache";
        static MAP: std::sync::OnceLock<[usize; 71]> = std::sync::OnceLock::new();
        let map = MAP.get_or_init(|| {
            let doms: Vec<&[u8]> = LEAF_A_DOMS.split(' ').map(str::as_bytes).collect();
            let mut tbl = [usize::MAX; 71];
            for tok in LEAF_A_SPEC.split_whitespace() {
                let mut it = tok.split(':');
                if let (Some(id), Some(d), Some(name)) = (
                    it.next().and_then(|s| s.parse::<usize>().ok()),
                    it.next().and_then(|s| s.parse::<usize>().ok()),
                    it.next(),
                ) && let Some(slot) = tbl.get_mut(id)
                    && let Some(&dom) = doms.get(d)
                {
                    *slot = (bindings().crt.sift_resolve_resource_id)(dom, format!("{name}.visits").as_bytes())
                        .unwrap_or(usize::MAX);
                }
            }
            tbl
        });
        if let Some(&rid) = usize::try_from(which).ok().and_then(|i| map.get(i)).filter(|&&r| r != usize::MAX) {
            (bindings().crt.sift_inc_resource_visit)(rid);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = which;
}
leaf_plain!(LeafAPhaseVisit, |r| {
    leaf_a_phase_visit(r.index0);
    SiftStatus::Ok
});
