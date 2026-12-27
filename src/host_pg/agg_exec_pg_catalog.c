#include "postgres.h"
#include "host_pg/agg_exec_pg_ile.h"
static bool
ile_family_of_user(Oid opf)
{
	static struct
	{
		Oid opf;
		uint64 gen;
		bool user;
	} memo[16];
	static SiftCatMemo ring = SIFT_CATMEMO_SYSCACHES(AMOPSTRATEGY, AMPROCNUM, OPFAMILYOID, OPEROID);
	const uint64 gen = sift_catmemo_begin(&ring);
	HeapTuple ft;
	bool bt, user = false;
	for (int i = 0; i < 16; i++)
		if (memo[i].opf == opf && memo[i].gen == gen)
			return memo[i].user;
	ft = SearchSysCache1(OPFAMILYOID, ObjectIdGetDatum(opf)),
	bt = HeapTupleIsValid(ft) && ((Form_pg_opfamily)GETSTRUCT(ft))->opfmethod == BTREE_AM_OID;
	if (HeapTupleIsValid(ft))
		ReleaseSysCache(ft);
	if (bt)
	{
		CatCList *ops = SearchSysCacheList1(AMOPSTRATEGY, ObjectIdGetDatum(opf)),
				 *procs = SearchSysCacheList1(AMPROCNUM, ObjectIdGetDatum(opf));
		for (int i = 0; i < ops->n_members && !user; i++)
			user = ((Form_pg_amop)GETSTRUCT(&ops->members[i]->tuple))->amopopr >= FirstNormalObjectId &&
				   get_opcode(((Form_pg_amop)GETSTRUCT(&ops->members[i]->tuple))->amopopr) >=
					   FirstNormalObjectId;
		for (int i = 0; i < procs->n_members && !user; i++)
			user = ((Form_pg_amproc)GETSTRUCT(&procs->members[i]->tuple))->amproc >= FirstNormalObjectId;
		ReleaseSysCacheList(ops), ReleaseSysCacheList(procs);
	}
	if (sift_catmemo_valid(&ring, gen))
		memo[SIFT_CATMEMO_SLOT(ring, 16)] = (typeof(memo[0])){opf, gen, user};
	return user;
}
static List *
ile_sql_body_queries(FuncExpr *call)
{
	HeapTuple tup = SearchSysCache1(PROCOID, ObjectIdGetDatum(call->funcid));
	bool isnull;
	List *qs = NIL;
	Datum sb;
	SIFT_INVARIANT(HeapTupleIsValid(tup), "function %u of an expression is in pg_proc", call->funcid);
	if (call->funcresulttype == RECORDOID ||
		((Form_pg_proc)GETSTRUCT(tup))->provolatile == PROVOLATILE_VOLATILE ||
		object_aclcheck(ProcedureRelationId, call->funcid, GetUserId(), ACL_EXECUTE) != ACLCHECK_OK)
		return ReleaseSysCache(tup), NIL;
	sb = SysCacheGetAttr(PROCOID, tup, Anum_pg_proc_prosqlbody, &isnull);
	if (!isnull)
	{
		Node *n = stringToNode(TextDatumGetCString(sb));
		foreach_node (Query, q, IsA(n, List) ? linitial_node(List, (List *)n) : list_make1(n))
			AcquireRewriteLocks(q, true, false), qs = list_concat(qs, pg_rewrite_query(q));
	}
	else
	{
		char *src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, tup, Anum_pg_proc_prosrc));
		SQLFunctionParseInfoPtr pinfo = prepare_sql_fn_parse_info(tup, (Node *)call, call->inputcollid);
		foreach_node (RawStmt, raw, pg_parse_query(src))
			qs = list_concat(qs, pg_analyze_and_rewrite_withcb(raw, src, (ParserSetupHook)sql_fn_parser_setup,
															   pinfo, NULL));
	}
	return ReleaseSysCache(tup), qs;
}
static List *
ile_rte_check_conjs(const RangeTblEntry *rte)
{
	Relation heap = table_open(rte->relid, AccessShareLock);
	const TupleConstr *constr = heap->rd_att->constr;
	List *conjs = NIL;
	bool ok =
		!rte->inh || (heap->rd_rel->relkind == RELKIND_PARTITIONED_TABLE || !heap->rd_rel->relhassubclass);
	if (rte->inh && heap->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
		foreach_oid(child, find_all_inheritors(RelationGetRelid(heap), AccessShareLock, NULL)) ok &=
			get_rel_relkind(child) != RELKIND_FOREIGN_TABLE;
	if (constr != NULL && ok)
		for (int i = 0; i < constr->num_check; i++)
			if (constr->check[i].ccvalid && sift_check_enforced(&constr->check[i]) &&
				!(rte->inh && constr->check[i].ccnoinherit))
				conjs = list_concat(conjs, make_ands_implicit((Expr *)stringToNode(constr->check[i].ccbin)));
	return table_close(heap, NoLock), conjs;
}

extern SiftStatus sift_ile_opname(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_opname(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(get_opname((Oid)arg0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_family(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_family(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (get_opclass_family(GetDefaultOpClass((Oid)arg0, BTREE_AM_OID)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_family_contains(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_family_contains(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (op_in_opfamily((Oid)arg0, (Oid)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_relkind(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_relkind(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (get_rel_relkind((Oid)arg0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_relname(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_relname(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(get_rel_name((Oid)arg0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_width(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_width(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((uint64)(int64)get_attavgwidth((Oid)arg0, (AttrNumber)arg1));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_catalog(uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_catalog(uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] =
			(p3(out, sift_catalog()->am, sift_catalog()->col_am, sift_catalog()->json_build_object_func));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_store(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_store(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 0   ? sift_store_ops_any()
				   : arg0 == 1 ? sift_db_has_extension()
				   : arg0 == 2 ? U(sift_store_ops_for_oid((Oid)arg1, arg2 != 0))
							   : U(sift_store_order_ops((Oid)arg1, arg2 != 0))));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_guc(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_guc(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 0   ? sift_agg_guc_independent_io_type((Oid)arg1)
				   : arg0 == 1 ? sift_agg_guc_independent_in_type((Oid)arg1)
				   : arg0 == 2 ? agg_coll_det((Oid)arg1)
							   : sift_agg_type_native((Oid)arg1)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_funcname(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_funcname(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(get_func_name((Oid)arg0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_atttype(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_atttype(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid a = InvalidOid, b = InvalidOid;
		int32 m = -1;
		out[0] =
			(get_atttypetypmodcoll((Oid)arg0, (AttrNumber)arg1, &a, &m, &b), p3(out, a, (uint64)(int64)m, b));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_type_info(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_type_info(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid a = InvalidOid;
		out[0] = ((arg0 == 0   ? (uint64)(uint8)get_typtype((Oid)arg1)
				   : arg0 == 1 ? get_range_subtype((Oid)arg1)
				   : arg0 == 2 ? get_multirange_range((Oid)arg1)
				   : arg0 == 3 ? type_is_range((Oid)arg1)
				   : arg0 == 4 ? type_is_multirange((Oid)arg1)
				   : arg0 == 5 ? type_is_array_domain((Oid)arg1)
				   : arg0 == 6 ? get_typsubscript((Oid)arg1, &a)
				   : arg0 == 7 ? IsPolymorphicType((Oid)arg1)
							   : sift_base_type((Oid)arg1)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_type_cache(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_type_cache(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		TypeCacheEntry *tc =
			lookup_type_cache((Oid)arg0, TYPECACHE_BTREE_OPFAMILY | TYPECACHE_CMP_PROC | TYPECACHE_HASH_PROC |
											 TYPECACHE_HASH_EXTENDED_PROC | TYPECACHE_EQ_OPR |
											 TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
		out[0] = (p8(out, tc->btree_opf, tc->btree_opintype, tc->cmp_proc, tc->hash_proc,
					 tc->hash_extended_proc, tc->eq_opr, tc->lt_opr, tc->gt_opr));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_record_types(uint64 arg0, Oid *arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_record_types(uint64 arg0, Oid *arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		TupleDesc td = lookup_rowtype_tupdesc((Oid)arg0, -1);
		int n = 0;
		for (int i = 0; i < td->natts; i++)
			if (!TupleDescAttr(td, i)->attisdropped && n < (int)arg2)
				arg1[n++] = TupleDescAttr(td, i)->atttypid;
		ReleaseTupleDesc(td);
		out[0] = ((uint64)n);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_operators(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4,
									 uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_operators(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out,
				   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid a = InvalidOid, b = InvalidOid;
		uint64 rv = 0;
		out[0] = ((arg0 == 0   ? ((rv = get_op_hash_functions((Oid)arg1, &a, &b)), p3(out, rv, a, b))
				   : arg0 == 1 ? ((rv = get_compatible_hash_operators((Oid)arg1, NULL, &b)), p2(out, rv, b))
				   : arg0 == 2 ? (op_input_types((Oid)arg1, &a, &b), p2(out, a, b))
				   : arg0 == 3 ? U(get_mergejoin_opfamilies((Oid)arg1))
							   : get_opfamily_proc((Oid)arg1, (Oid)arg2, (Oid)arg3, (int16)arg4)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_populated(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_populated(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		HeapTuple t = SearchSysCache1(arg0 == 0	  ? RELOID
									  : arg0 == 1 ? OPFAMILYOID
												  : PROCOID,
									  ObjectIdGetDatum((Oid)arg1));
		bool res = HeapTupleIsValid(t) &&
				   (arg0 == 0	? ((Form_pg_class)GETSTRUCT(t))->relispopulated
					: arg0 == 1 ? ((Form_pg_opfamily)GETSTRUCT(t))->opfmethod == BTREE_AM_OID
								: (((Form_pg_proc)GETSTRUCT(t))->prolang == SQLlanguageId &&
								   ((Form_pg_proc)GETSTRUCT(t))->prokind == PROKIND_FUNCTION &&
								   !((Form_pg_proc)GETSTRUCT(t))->prosecdef &&
								   !((Form_pg_proc)GETSTRUCT(t))->proretset &&
								   !OidIsValid(((Form_pg_proc)GETSTRUCT(t))->prosupport) &&
								   ((Form_pg_proc)GETSTRUCT(t))->pronargs == (int)arg2 &&
								   heap_attisnull(t, Anum_pg_proc_proconfig, NULL)));
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		out[0] = (res);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_notnull(uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_notnull(uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		HeapTuple t = SearchSysCache2(ATTNUM, ObjectIdGetDatum((Oid)arg1), Int16GetDatum((int)arg2));
		bool res = HeapTupleIsValid(t) && ((Form_pg_attribute)GETSTRUCT(t))->attnotnull;
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		out[0] = (res);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_indexes(uint64 arg1, uint64 arg2, void *arg3, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_indexes(uint64 arg1, uint64 arg2, void *arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Relation rel = table_open((Oid)arg1, AccessShareLock);
		bool inh = arg2 != 0, held = false,
			 ri = !inh || rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE || !rel->rd_rel->relhassubclass;
		if (inh && rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
			foreach_oid(ch, find_all_inheritors(RelationGetRelid(rel), AccessShareLock, NULL)) ri &=
				get_rel_relkind(ch) != RELKIND_FOREIGN_TABLE;
		foreach_oid(ix, ri ? RelationGetIndexList(rel) : NIL)
		{
			Relation ir = index_open(ix, AccessShareLock);
			held |= ir->rd_index->indisvalid &&
					heap_attisnull(ir->rd_indextuple, Anum_pg_index_indpred, NULL) &&
					list_member(RelationGetIndexExpressions(ir), arg3);
			index_close(ir, NoLock);
		}
		out[0] = (table_close(rel, NoLock), held);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_regex(const Const *arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_regex(const Const *arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			text *t = DatumGetTextPP(arg1->constvalue);
			pg_wchar *wide;
			regex_t re;
			int rc;
			if (VARSIZE_ANY_EXHDR(t) > sift_limit(agg_pattern_bytes, 4096))
			{
				out[0] = (0);
				goto done;
			}
			wide = palloc_array(pg_wchar, VARSIZE_ANY_EXHDR(t) + 1);
			rc = pg_regcomp(&re, wide, pg_mb2wchar_with_len(VARDATA_ANY(t), wide, VARSIZE_ANY_EXHDR(t)),
							REG_ADVANCED | REG_NOSUB | (arg2 != 0 ? REG_ICASE : 0), (Oid)arg3);
			pfree(wide);
			if (rc != REG_OKAY)
			{
				out[0] = (0);
				goto done;
			}
			{
				out[0] = ((rc = re.re_info & (REG_UBOUNDS | REG_UBACKREF | REG_ULOOKAROUND)), pg_regfree(&re),
						  rc == 0);
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_subtransaction(uint64 arg1, void *arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_subtransaction(uint64 arg1, void *arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		ErrorData *e = sift_run_in_subxact((void (*)(void *))(uintptr_t)arg1, arg2, NULL, NULL, 0);
		out[0] = (e ? (FreeErrorData(e), 1) : 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_relation(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_relation(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] =
			(arg0 == 1	  ? (RelationClose(P(RelationData, arg1)), 0)
			 : arg0 == 13 ? (relation_close(P(RelationData, arg1), (LOCKMODE)arg2), 0)
			 : arg0 == 14
				 ? p4(out, P(RelationData, arg1)->rd_rel->relhasindex,
					  (uint64)(uint8)P(RelationData, arg1)->rd_rel->relkind,
					  P(RelationData, arg1)->rd_rel->relhassubclass,
					  P(RelationData, arg1)->rd_index != NULL ? P(RelationData, arg1)->rd_index->indrelid : 0)
			 : arg0 == 15
				 ? p8(out,
					  (uint64)P(RelationData, arg1)->rd_index->indisunique |
						  ((uint64)P(RelationData, arg1)->rd_index->indimmediate << 1) |
						  ((uint64)P(RelationData, arg1)->rd_index->indisvalid << 2) |
						  ((uint64)P(RelationData, arg1)->rd_index->indislive << 3) |
						  ((uint64)P(RelationData, arg1)->rd_index->indnullsnotdistinct << 4) |
						  ((uint64)(!P(RelationData, arg1)->rd_index->indcheckxmin ||
									TransactionIdPrecedes(
										HeapTupleHeaderGetXmin(P(RelationData, arg1)->rd_indextuple->t_data),
										TransactionXmin))
						   << 5) |
						  ((uint64)heap_attisnull(P(RelationData, arg1)->rd_indextuple, Anum_pg_index_indpred,
												  NULL)
						   << 6),
					  (uint64)P(RelationData, arg1)->rd_index->indnkeyatts,
					  (uint64)P(RelationData, arg1)->rd_index->indnatts, 0,
					  U(P(RelationData, arg1)->rd_index->indkey.values),
					  U(P(RelationData, arg1)->rd_opfamily), U(P(RelationData, arg1)->rd_indcollation),
					  P(RelationData, arg1)->rd_index->indrelid)
			 : arg0 == 0  ? U(RelationIdGetRelation((Oid)arg1))
			 : arg0 == 2  ? U(RelationGetIndexList(P(RelationData, arg1)))
			 : arg0 == 3  ? U(RelationGetIndexPredicate(P(RelationData, arg1)))
			 : arg0 == 4  ? U(RelationGetIndexExpressions(P(RelationData, arg1)))
			 : arg0 == 5  ? U(find_inheritance_children((Oid)arg1, AccessShareLock))
			 : arg0 == 7  ? IndexGetRelation((Oid)arg1, true)
			 : arg0 == 8  ? sift_relid_is_sift_table((Oid)arg1)
			 : arg0 == 9  ? sift_relid_relam((Oid)arg1)
			 : arg0 == 10 ? sift_scope_journal_managed((Oid)arg1)
			 : arg0 == 11 ? sift_att_notnull_validated((Oid)arg1, (AttrNumber)arg2)
			 : arg0 == 16 ? U(ile_rte_check_conjs(P(const RangeTblEntry, arg1)))
			 : arg0 == 17 ? F64U((double)sift_f4_datum_wide((Datum)arg1))
			 : arg0 == 18 ? sift_cte_float_agg_ok(P(const Aggref, arg1), P(Query, arg2), true)
						  : U(relation_open((Oid)arg1, (LOCKMODE)arg2)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_catalog_check(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_catalog_check(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 3   ? ile_family_of_user((Oid)arg1)
				   : arg0 == 4 ? (func_volatile((Oid)arg1) == PROVOLATILE_IMMUTABLE ? 0
								  : func_volatile((Oid)arg1) == PROVOLATILE_STABLE	? 1
																					: 2)
				   : arg0 == 5 ? get_func_retset((Oid)arg1)
							   : get_func_rettype((Oid)arg1)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_children(uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_children(uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(has_subclass((Oid)arg1) ? find_all_inheritors((Oid)arg1, AccessShareLock, NULL) : NIL));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_rls(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_rls(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 0   ? (uint64)check_enable_rls((Oid)arg1, (Oid)arg2, true)
				   : arg0 == 1 ? getRTEPermissionInfo(P(List, arg1), P(RangeTblEntry, arg2))->checkAsUser
							   : ExecCheckPermissions(P(List, arg1), P(List, arg2), false)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_setting(uint64 arg0, uint64 arg1, List *arg2, const Query *arg3, uint64 *out,
								   SiftErrBuf *err);
SiftStatus
sift_ile_setting(uint64 arg0, uint64 arg1, List *arg2, const Query *arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 0   ? (GetConfigOption(P(const char, arg1), true, false) != NULL &&
								  (GetConfigOptionFlags(P(const char, arg1), true) &
								   (GUC_SUPERUSER_ONLY | GUC_NO_SHOW_ALL | GUC_CUSTOM_PLACEHOLDER)) == 0)
				   : arg0 == 1 ? (sift_agg_resolve_tz(P(const char, arg1)) != NULL)
							   : sift_bm25_call_quiet((Oid)arg1, arg2, arg3)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_body(FuncExpr *arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_body(FuncExpr *arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(ile_sql_body_queries(arg0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_predicate(uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_predicate(uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (DatumGetBool(OidFunctionCall1Coll((Oid)arg1, (Oid)arg2, ObjectIdGetDatum((Oid)arg3))));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_raises(uint64 arg0, List *arg1, uint64 arg2, uint64 arg3, uint64 arg4, Node *arg5,
								  List *arg6, List *arg7, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_raises(uint64 arg0, List *arg1, uint64 arg2, uint64 arg3, uint64 arg4, Node *arg5, List *arg6,
				List *arg7, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (agg_builtin_fid_raises((Oid)arg0, arg1, (Oid)arg2, (Oid)arg3, (arg4 & 1) != 0,
										 (int)(int32)(arg4 >> 32), (arg4 & 2) != 0, (arg4 & 4) != 0, arg5,
										 arg6, arg7, (arg4 & 8) != 0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_opcode(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_opcode(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (get_opcode((Oid)arg0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_opfamily_member(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out,
										   SiftErrBuf *err);
SiftStatus
sift_ile_opfamily_member(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (get_opfamily_member((Oid)arg0, (Oid)arg1, (Oid)arg2, (int16)arg3));
	}
	SIFT_HOST_CATCH();
	return status;
}
