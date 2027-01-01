use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_sys::pg::{ArrayIteratorData, Const, Jsonb};
mod catalog;
use catalog::*;
pub(super) mod relations;
use relations::*;
mod tuples;
use tuples::*;
leaf_request!(AggJsonTextUnambiguous(oid0, value0, flag0), ffi sift_pg_f2agg_agg_json_text_unambiguous, out arg0: *mut core::ffi::c_char, out value0: u64, out oid0: u32, out flag0: bool, out flag1: bool);
leaf_request!(AggQualPrivateStrategy(oid0, oid1, oid2, flag1), ffi sift_pg_f2agg_agg_qual_private_strategy, out oid0: u32, in oid1: u32, in oid2: u32, out index0: i32, in flag0: bool, in flag1: bool, in flag2: bool);
leaf_request!(AggQualPrivateStrategy3011(oid0, oid1, oid2, flag1), ffi sift_pg_f2agg_agg_qual_private_strategy_30_11, out oid0: u32, out oid1: u32, in oid2: u32, out index0: i32, out flag0: bool, in flag1: bool);
leaf_request!(AllocSetContextCreateInternal(arg0, arg1), ffi sift_pg_f2agg_alloc_set_context_create_internal, out arg0: *mut sift_abi::HostMemCtx, in arg1: *mut core::ffi::c_char);
leaf_request!(ArrayCreateIterator(oid1, index0, index1, flag0, value0), ffi sift_pg_f2agg_array_create_iterator, out arg0: *mut sift_pg_sys::pg::ArrayIteratorData, in value0: u64, in oid1: u32, in index0: i32, in index1: i32, in flag0: bool);
leaf_request!(ArrayGetNitems(value0), ffi sift_pg_f2agg_array_get_nitems, in value0: u64, out index0: i32, out flag0: bool);
leaf_request!(ArrayIterate(arg0), ffi sift_pg_f2agg_array_iterate, in arg0: *mut ArrayIteratorData, out value0: u64, out flag0: bool, out flag1: bool);
leaf_request!(BmsCopy(arg0), ffi sift_pg_f2agg_bms_copy, out arg0: *mut sift_abi::PgBitmapset);
leaf_request!(BmsDelMember(index0, arg0), ffi sift_pg_f2agg_bms_del_member, out arg0: *mut sift_abi::PgBitmapset, in index0: i32);
leaf_request!(CacheCreateContext(arg0, arg1), rust, out arg0: *mut sift_abi::HostMemCtx, in arg1: *mut core::ffi::c_char);
leaf_request!(CalendarUnitName(index0, index1, number0), ffi sift_pg_f2agg_calendar_unit_name, in number0: i64, in index0: i32, in index1: i32, out flag0: bool);
leaf_request!(Catalog(arg0), ffi sift_pg_f2agg_catalog, out arg0: *mut sift_abi::HostRel, out arg1: *mut sift_abi::PgList, out arg2: *mut core::ffi::c_char, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(Catalog231(oid0), ffi sift_pg_f2agg_catalog_23_1, out oid0: u32, out flag0: bool, out flag1: bool);
leaf_request!(CheckForInterrupts, shared sift_pg_f2agg_check_for_interrupts,);
leaf_request!(CstringToText(index0, arg0), ffi sift_pg_f2agg_cstring_to_text, in arg0: *mut core::ffi::c_char, out value0: u64, in index0: i32, in flag0: bool);
leaf_request!(DatumGetInt32(oid1, arg0, value0, value1), ffi sift_pg_f2agg_datum_get_int32, in arg0: *mut sift_pg_sys::pg::FmgrInfo, in value0: u64, in value1: u64, in oid1: u32, out index0: i32);
leaf_request!(DatumGetJsonbP(oid0, value0), ffi sift_pg_f2agg_datum_get_jsonb_p, out arg0: *mut sift_pg_sys::pg::Jsonb, out value0: u64, out oid0: u32);
leaf_request!(DatumGetSize(value0, flag0, index0), ffi sift_pg_f2agg_datum_get_size, out value0: u64, out value1: u64, in index0: i32, in flag0: bool);
leaf_request!(DatumGetUint32(oid1, arg0, value0), ffi sift_pg_f2agg_datum_get_uint32, in arg0: *mut sift_pg_sys::pg::FmgrInfo, in value0: u64, out oid0: u32, in oid1: u32);
leaf_request!(DatumImageEq(index0, value0, value1, flag0), ffi sift_pg_f2agg_datum_image_eq, in value0: u64, in value1: u64, in index0: i32, out flag0: bool);
leaf_request!(DefaultBtreeOpfamily(oid0, oid1, flag0), ffi sift_pg_f2agg_default_btree_opfamily, out oid0: u32, in oid1: u32, in flag0: bool);
leaf_request!(ErrRethrow(arg0, arg1), ffi sift_pg_f2agg_err_rethrow, in arg0: *mut sift_abi::HostRel, in arg1: *mut c_void);
leaf_request!(EvalConstExpressions(flag0, arg0), ffi sift_pg_f2agg_eval_const_expressions, out arg0: *mut sift_abi::PgList, in flag0: bool);
leaf_request!(ExprType(oid0, arg0), rust, in arg0: *mut sift_abi::PgNode, out oid0: u32);
leaf_request!(F2StoreAttrLeaves(index0, arg0), ffi sift_pg_f2agg_f2_store_attr_leaves, in arg0: *mut sift_abi::handles::SiftF2Store, out index0: i32);
leaf_request!(F2StoreOpen(arg0, flag0), ffi sift_pg_f2agg_f2_store_open, out arg0: *mut sift_abi::HostRel, out arg1: *mut sift_abi::handles::SiftColSchema, out arg2: *mut i32, out arg3: *mut c_void, out arg4: *mut bool, out arg5: *mut u16, out arg6: *mut sift_abi::handles::SiftColRel, out oid0: u32, out index0: i32, out index1: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(F2StoreOpen223(arg0), rust, out arg0: *mut sift_abi::HostRel);
leaf_request!(FixOpfuncids(arg0), ffi sift_pg_f2agg_fix_opfuncids, in arg0: *mut sift_abi::PgNode);
leaf_request!(FloatOverflowError, shared sift_pg_f2agg_float_overflow_error,);
leaf_request!(GetArrayType(oid0, oid1), ffi sift_pg_f2agg_get_array_type, out oid0: u32, in oid1: u32);
leaf_request!(GetAtttype(oid0, oid1, index0), rust, out oid0: u32, in oid1: u32, in index0: i32);
leaf_request!(GetBaseType(oid1), ffi sift_pg_f2agg_get_base_type, out oid0: u32, in oid1: u32);
leaf_request!(GetCommutator(oid0, oid1), rust, out oid0: u32, in oid1: u32);
leaf_request!(GetOpcode(oid0, oid1), ffi sift_pg_f2agg_get_opcode, out oid0: u32, in oid1: u32);
leaf_request!(GetRelName(oid1), rust, out arg0: *mut c_void, in oid1: u32);
leaf_request!(GetTleByResno(index0, arg0), ffi sift_pg_f2agg_get_tle_by_resno, out arg0: *mut sift_abi::PgList, in index0: i32, in flag0: bool);
leaf_request!(GetTyplenbyval(oid1), rust, out oid1: u32, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(GetTyplenbyvalalign(oid1), ffi sift_pg_f2agg_get_typlenbyvalalign, out oid1: u32, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(IndexClose(index0, arg0), shared sift_pg_f2agg_index_close, in arg0: *mut sift_abi::HostRel, in index0: i32);
leaf_request!(IntVal(arg0), rust, in arg0: *mut sift_abi::PgNode, out index0: i32);
leaf_request!(IsOrclause404(arg0), ffi sift_pg_f2agg_is_orclause_40_4, out arg0: *mut sift_abi::PgNode, out flag0: bool);
leaf_request!(Lappend(arg0, arg1), rust, out arg0: *mut sift_abi::PgList, in arg1: *mut c_void);
leaf_request!(LappendInt(index0, arg0), rust, out arg0: *mut sift_abi::PgList, in index0: i32);
leaf_request!(LeafAStripRelabel(arg0), ffi sift_pg_f2agg_leaf_a_strip_relabel, out arg0: *mut sift_abi::PgNode);
leaf_request!(ListConcatCopy(arg0, arg1), rust, out arg0: *mut sift_abi::PgList, in arg1: *mut sift_abi::PgList);
leaf_request!(ListMake1(index0, arg0, arg1), ffi sift_pg_f2agg_list_make1, out arg0: *mut sift_abi::PgList, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index0: i32);
leaf_request!(ListMember(arg0, arg1), rust, in arg0: *mut sift_abi::PgList, in arg1: *mut c_void, out flag0: bool);
leaf_request!(LookupTypeCache306(oid0, oid1), ffi sift_pg_f2agg_lookup_type_cache_30_6, out arg0: *mut sift_pg_sys::pg::FmgrInfo, out oid0: u32, out oid1: u32);
leaf_request!(MakeAndsImplicit(arg0), ffi sift_pg_f2agg_make_ands_implicit, out arg0: *mut sift_pg_sys::pg::Expr);
leaf_request!(MakeBoolConst(flag0), ffi sift_pg_f2agg_make_bool_const, out arg0: *mut sift_abi::PgNode, in flag0: bool, in flag1: bool);
leaf_request!(MakeConst(oid1, oid2, index0, index1, value0, flag1), rust, out arg0: *mut sift_pg_sys::pg::Const, in value0: u64, in oid1: u32, in oid2: u32, in index0: i32, in index1: i32, in flag0: bool, in flag1: bool);
leaf_request!(MakeFuncExpr(oid1, oid2, arg0), rust, out arg0: *mut sift_abi::PgList, in oid1: u32, in oid2: u32);
leaf_request!(MakeNullConst(oid1), rust, out arg0: *mut Const, in oid1: u32);
leaf_request!(MakeRelabelType(arg0, arg1), rust, out arg0: *mut sift_pg_sys::pg::Expr, in arg1: *mut sift_pg_sys::pg::RelabelType);
leaf_request!(MakeString(flag0, arg0), ffi sift_pg_f2agg_make_string, out arg0: *mut core::ffi::c_char, in flag0: bool);
leaf_request!(MemAlloc(arg0, value0), ffi sift_pg_f2agg_mem_alloc, out arg0: *mut sift_abi::HostMemTracker, in value0: u64);
leaf_request!(MemAllocsetCreate(arg0, arg1), rust, out arg0: *mut sift_abi::HostMemCtx, in arg1: *mut core::ffi::c_char);
leaf_request!(MemBudgetBytes(index0, index1, index2), ffi sift_pg_f2agg_mem_budget_bytes, out value0: u64, in index0: i32, in index1: i32, in index2: i32);
leaf_request!(MemInit(arg0, arg1, flag0, index0, index1, index2), ffi sift_pg_f2agg_mem_init, in arg0: *mut sift_abi::HostMemTracker, in arg1: *mut core::ffi::c_char, in arg2: *mut sift_abi::HostMemCtx, in index0: i32, in index1: i32, in index2: i32, in flag0: bool);
leaf_request!(MemInit38, ffi sift_pg_f2agg_mem_init_3_8, out arg0: *mut sift_abi::HostMemTracker);
leaf_request!(MemUsed(arg0), ffi sift_pg_f2agg_mem_used, in arg0: *mut sift_abi::HostMemTracker, out value0: u64);
leaf_request!(MemWouldExceed(arg0, value0), ffi sift_pg_f2agg_mem_would_exceed, in arg0: *mut sift_abi::HostMemTracker, in value0: u64, out flag0: bool);
leaf_request!(OidIsValid(oid1, arg0), ffi sift_pg_f2agg_oid_is_valid, out arg0: *mut sift_abi::PgList, in oid1: u32);
leaf_request!(OidIsValid216(oid0, arg0, arg1), ffi sift_pg_f2agg_oid_is_valid_21_6, in arg0: *mut core::ffi::c_char, in arg1: *mut core::ffi::c_char, out oid0: u32);
leaf_request!(OidIsValid3013(oid0, oid1, index0, arg0), ffi sift_pg_f2agg_oid_is_valid_30_13, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::handles::SiftF2Store, out oid0: u32, in oid1: u32, in index0: i32, out index1: i32);
leaf_request!(PgDetoastDatumPacked(oid0, value0), ffi sift_pg_f2agg_pg_detoast_datum_packed, out arg0: *mut core::ffi::c_char, out value0: u64, out oid0: u32);
leaf_request!(PredicateImpliedBy(flag0, arg0, arg1), ffi sift_pg_f2agg_predicate_implied_by, in arg0: *mut sift_abi::PgList, in arg1: *mut sift_abi::PgList, out flag0: bool);
leaf_request!(PullVarClause(arg0), rust, out arg0: *mut sift_abi::PgNode);
leaf_request!(PullVarattnos(oid1, arg0, arg1), ffi sift_pg_f2agg_pull_varattnos, out arg0: *mut sift_abi::PgBitmapset, in arg1: *mut sift_abi::PgNode, in oid1: u32);
leaf_request!(RdIndex(index0, arg0), ffi sift_pg_f2agg_rd_index, in arg0: *mut sift_abi::HostRel, in index0: i32, out index1: i32);
leaf_request!(RelationClose(arg0), shared sift_pg_f2agg_relation_close, in arg0: *mut sift_abi::HostRel, in index0: i32);
leaf_request!(RelationGetDescr(arg0), ffi sift_pg_f2agg_relation_get_descr, out arg0: *mut sift_abi::HostRel, out arg1: *mut sift_abi::PgTupleDesc, out arg2: *mut core::ffi::c_char, out arg3: *mut i16, out value0: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out oid5: u32, out index0: i32, out index1: i32, out index2: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out cost0: f64);
leaf_request!(RelationGetDescr212(index0, arg0), ffi sift_pg_f2agg_relation_get_descr_21_2, in arg0: *mut sift_abi::HostRel, in index0: i32, out index1: i32);
leaf_request!(RelationOpen(oid1, index0), rust, out arg0: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(SearchSysCache3(oid1, index0), ffi sift_pg_f2agg_search_sys_cache3, in oid1: u32, in index0: i32, out cost0: f64);
leaf_request!(SiftInvariant, ffi sift_pg_f2agg_sift_invariant, in arg0: *mut core::ffi::c_char);
leaf_request!(StatAdd(index0, value0), shared sift_pg_f2agg_stat_add, in value0: u64, in index0: i32);
leaf_request!(StoreDeconstructArray(oid1, value0), ffi sift_pg_f2agg_store_deconstruct_array, out arg0: *mut u64, out arg1: *mut bool, in value0: u64, in oid1: u32, out index0: i32);
leaf_request!(StrVal(arg0), rust, out arg0: *mut sift_abi::PgNode);
leaf_request!(TableOpen(oid1, index0), rust, out arg0: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(TupleDescAttr(oid0, index0, arg0), ffi sift_pg_f2agg_tuple_desc_attr, out arg0: *mut sift_abi::PgTupleDesc, out oid0: u32, out index0: i32, out index1: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(AggDateInRange(arg0, number0, number1), ffi sift_pg_f2agg_agg_date_in_range, in arg0: *mut sift_abi::PgNode, in number0: i64, in number1: i64, out flag0: bool);
leaf_request!(BmsEqual(arg0, arg1), ffi sift_pg_f2agg_bms_equal, in arg0: *mut sift_abi::PgBitmapset, in arg1: *mut sift_abi::PgBitmapset, out flag0: bool);
leaf_request!(BmsNextMember(index0, arg0), rust, in arg0: *mut sift_abi::PgBitmapset, out index0: i32);
leaf_request!(Catalog230, ffi sift_pg_f2agg_catalog_23_0, out value0: u64, out value1: u64, out value2: u64, out value3: u64, out value4: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out oid5: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out flag5: bool);
leaf_request!(F2RelHasEmbeddedPreagg(arg0), ffi sift_pg_f2agg_f2_rel_has_embedded_preagg, in arg0: *mut sift_abi::HostRel, out flag0: bool);
leaf_request!(GetElementType(oid0, oid1), rust, out oid0: u32, in oid1: u32);
leaf_request!(GetOpcode3014(oid0, arg0), ffi sift_pg_f2agg_get_opcode_30_14, in arg0: *mut sift_abi::HostRel, out oid0: u32, out oid1: u32);
leaf_request!(IndexOpen(oid1, index0), rust, out arg0: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(LeafAPhaseVisit(index0), ffi sift_pg_f2agg_leaf_a_phase_visit, in index0: i32);
leaf_request!(Lengthof(index0, value0), ffi sift_pg_f2agg_lengthof, in value0: u64, in index0: i32);
leaf_request!(ListNthOid(oid0, index0, arg0), rust, in arg0: *mut sift_abi::PgList, out oid0: u32, in index0: i32);
leaf_request!(LookupTypeCache(oid0, oid1), ffi sift_pg_f2agg_lookup_type_cache, out arg0: *mut sift_pg_sys::pg::FmgrInfo, out arg1: *mut sift_pg_sys::pg::FmgrInfo, out oid0: u32, out oid1: u32, out flag0: bool);
leaf_request!(MemEnd(arg0), ffi sift_pg_f2agg_mem_end, in arg0: *mut sift_abi::HostMemTracker);
leaf_request!(MemEnd39(arg0), ffi sift_pg_f2agg_mem_end_3_9, in arg0: *mut sift_abi::HostMemTracker);
leaf_request!(MemPressure(oid0, arg0, flag0), ffi sift_pg_f2agg_mem_pressure, in arg0: *mut sift_abi::HostMemTracker, out oid0: u32, in flag0: bool);
leaf_request!(SiftPreaggStatAdd(value0), ffi sift_pg_f2agg_sift_preagg_stat_add, in value0: u64);
leaf_request!(TableClose(arg0), shared sift_pg_f2agg_table_close, in arg0: *mut sift_abi::HostRel, in index0: i32);
leaf_request!(ConstructArray(arg0, oid1, index0), ffi sift_pg_f2agg_get_typlenbyvalalign_32_2, in arg0: *mut u64, out value0: u64, in oid1: u32, in index0: i32);
leaf_request!(TryIndexOpenNowait, shared sift_pg_f2agg_try_index_open_nowait, out arg0: *mut c_void, in oid1: u32, in index0: i32, out flag0: bool);
leaf_request!(DatumGetArrayTypeP, ffi sift_pg_f2agg_datum_get_array_type_p, out arg0: *mut u64, out arg1: *mut bool, in value0: u64, out oid0: u32, out index0: i32);
leaf_request!(TextBytesEqual, ffi sift_pg_f2agg_text_bytes_equal, in oid1: u32, out flag0: bool);
leaf_request!(CacheCreateContextIn, rust, out arg0: *mut sift_abi::HostMemCtx, in arg1: *mut core::ffi::c_char);
leaf_request!(Ereport, shared sift_pg_f2agg_ereport, in arg0: *mut core::ffi::c_char);
leaf_request!(OpStrategies, ffi sift_pg_f2agg_op_strategies, out arg0: *mut sift_abi::PgList, in oid1: u32);
leaf_request!(LappendInt1014, ffi sift_pg_f2agg_lappend_int_10_14, out arg0: *mut sift_abi::PgList, in number0: i64, in number1: i64, in index0: i32, in index1: i32, in index2: i32, in index3: i32);
leaf_request!(RelationGetIndexList, rust, out arg0: *mut sift_abi::HostRel);
leaf_request!(DatumGetBool337, ffi sift_pg_f2agg_datum_get_bool_33_7, in arg0: *mut Jsonb, in arg1: *mut c_void, out flag0: bool);
leaf_request!(NumericInt8, ffi sift_pg_f2agg_numeric_int8, in arg0: *mut Jsonb, in arg1: *mut core::ffi::c_char, out number0: i64, in oid1: u32, out flag0: bool);
leaf_request!(DatumGetJsonbP337, ffi sift_pg_f2agg_datum_get_jsonb_p_33_7, out arg0: *mut Jsonb, out oid0: u32, in flag0: bool);
leaf_request!(EqualDatums(function, collation, left, right), ffi sift_pg_f2agg_datum_get_bool, in function: *mut sift_pg_sys::pg::FmgrInfo, in left: u64, in right: u64, in collation: u32, out equal: bool);
leaf_request!(TransformText(text, function, collation, bytes), ffi sift_pg_f2agg_cstring_to_text_with_len, out text: *mut core::ffi::c_char, out length: u64, in function: u32, in collation: u32, in bytes: i32, out is_null: bool);
leaf_request!(ReadInterval(datum), ffi sift_pg_f2agg_datum_get_interval_p, out time: i64, out datum: u64, out months: i32, out days: i32, out finite: bool);
leaf_request!(NodesEqual(left, right), rust, in left: *mut c_void, in right: *mut c_void, out result: bool);
leaf_request!(QuietNode(node), ffi sift_pg_f2agg_agg_node_quiet, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(RaisingNode(node), ffi sift_pg_f2agg_agg_node_may_raise, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(HasExecParam(node), ffi sift_pg_f2agg_agg_node_has_exec_param, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(StandaloneNode(node), ffi sift_pg_f2agg_agg_node_alone, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(CellExprAllowed(node), ffi sift_pg_f2agg_agg_cells_pgexpr_ok, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(ContainsSubplans(node), rust, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(ContainsVolatile(node), rust, in node: *mut sift_abi::PgNode, out result: bool);
leaf_request!(DeterministicCollation(collation), ffi sift_pg_f2agg_agg_coll_det, in collation: u32, out result: bool);
leaf_request!(ContainsVariable(node), ffi sift_pg_f2agg_contain_var_clause, in node: *mut sift_abi::PgNode, out result: bool);
pub unsafe fn f2s_pg_datum_op(
    op: i32,
    fval: f64,
    lo: u64,
    hi: i64,
    i0: i32,
    i1: i32,
    k0: i64,
) -> Result<usize, sift_host::SiftError> {
    let mut datum = lo;
    sift_pg_base::guard::call_host(|err| unsafe {
        match op {
            6 => sift_pg_f2agg_ereport_25_5(err),
            0 => sift_pg_f2agg_direct_function_call1(&mut datum, fval, err),
            1 => sift_pg_f2agg_f4_datum(&mut datum, fval, err),
            2 => sift_pg_f2agg_direct_function_call1_33_4(&mut datum, fval, err),
            3 => sift_pg_f2agg_direct_function_call2(k0, &mut datum, fval, err),
            4 => sift_pg_f2agg_agg_scaled_numeric(hi, &mut datum, i0, err),
            5 => sift_pg_f2agg_agg_scaled_numeric_33_4(hi, k0, &mut datum, i0, err),
            8 => sift_pg_f2agg_direct_function_call1_33_4_2(hi, &mut datum, err),
            9 => sift_pg_f2agg_direct_function_call1_33_4_3(hi, k0, &mut datum, i0, i1, err),
            10 => sift_pg_f2agg_direct_function_call1_33_4_4(hi, k0, &mut datum, i0, i1, err),
            11 => sift_pg_f2agg_direct_function_call2_33_4(hi, k0, &mut datum, i0, i1, err),
            12 => sift_pg_f2agg_direct_function_call2_33_4_2(hi, k0, &mut datum, i0, i1, err),
            13 => sift_pg_f2agg_direct_function_call1_33_4_5(&mut datum, err),
            _ => sift_pg_f2agg_direct_function_call2_33_4_3(hi, k0, &mut datum, i0, i1, err),
        }
    })?;
    Ok(datum as usize)
}
pub unsafe fn f2s_pg_tz_op(op: i32, mut value: i64) -> Result<(i64, i64, i64, i32), sift_host::SiftError> {
    let (mut offset, mut shifted, mut result) = (0, 0, op);
    sift_pg_base::guard::call_host(|err| unsafe {
        match op {
            0 => sift_pg_f2agg_date_to_tz(&mut value, &mut result, err),
            1 => sift_pg_f2agg_date_to_ts(&mut value, &mut result, err),
            2 => sift_pg_f2agg_ts_to_tz(&mut value, &mut result, err),
            3 => sift_pg_f2agg_datum_get_date_adt(&mut value, &mut result, err),
            _ => sift_pg_f2agg_zone_open(&mut value, &mut offset, &mut shifted, &mut result, err),
        }
    })?;
    Ok((value, offset, shifted, result))
}
pub use catalog::sift_pg_f2agg_index_close as index_close;
pub use catalog::sift_pg_f2agg_list_append_unique_ptr as list_append_unique_ptr;
pub use catalog::sift_pg_f2agg_mem_allocset_exact_create as mem_allocset_exact_create;
pub use catalog::sift_pg_f2agg_pstrdup as pstrdup;
pub use catalog::sift_pg_f2agg_relation_close as relation_close;
pub use catalog::sift_pg_f2agg_relid_relam as relid_relam;
pub use catalog::sift_pg_f2agg_table_close as table_close;
pub use catalog::sift_pg_f2agg_try_index_open_nowait as try_index_open_nowait;
pub use relations::sift_pg_f2agg_check_for_interrupts as check_for_interrupts;
pub use relations::sift_pg_f2agg_ereport as ereport;
pub use relations::sift_pg_f2agg_float_overflow_error as float_overflow_error;
pub use relations::sift_pg_f2agg_pg_pp_note_stat_impl as pg_pp_note_stat_impl;
pub use relations::sift_pg_f2agg_pg_pp_note_stat_impl_24_7 as pg_pp_note_stat_impl_24_7;
pub use relations::sift_pg_f2agg_phase_inputs as phase_inputs;
pub use relations::sift_pg_f2agg_sift_el_add as sift_el_add;
pub use relations::sift_pg_f2agg_sift_fail_corrupt as sift_fail_corrupt;
pub use relations::sift_pg_f2agg_sift_testing as sift_testing;
pub use relations::sift_pg_f2agg_stat_add as stat_add;
pub use relations::sift_pg_f2agg_value as value;
pub use tuples::sift_pg_f2agg_tuple_desc_attr_42_1 as tuple_desc_attr_42_1;
