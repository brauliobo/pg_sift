#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
#include "table/f1/ffi.h"
#include "catalog/pg_class.h"
#include "col/ffi.h"
#include "commands/comment.h"
#include "commands/defrem.h"
#include "commands/matview.h"
#include "commands/tablecmds.h"
#include "core/ffi.h"
#include "core/span.h"
#include "parser/analyze.h"
#include "parser/parser.h"
#include "rewrite/rewriteDefine.h"
#include "utils/syscache.h"

static inline bool sift_agg_guc_independent_in_type(Oid t) { return sift_agg_guc_independent_io_type(t) || t == FLOAT4OID || t == FLOAT8OID; }

static struct
{
	Oid			opf;
	uint64		gen;
	bool		user;
} ile_fam_memo[16];
static SiftCatMemo ile_fam_ring = SIFT_CATMEMO_SYSCACHES(AMOPSTRATEGY, AMPROCNUM, OPFAMILYOID, OPEROID);

static bool
ile_family_of_user_cached(Oid opf, bool *out)
{
	const uint64 gen = sift_catmemo_begin(&ile_fam_ring);
	int			slot = (int) (opf & 15);

	if (ile_fam_memo[slot].opf == opf && ile_fam_memo[slot].gen == gen)
	{
		*out = ile_fam_memo[slot].user;
		return true;
	}
	return false;
}

static bool
ile_family_of_user(Oid opf)
{
	const uint64 gen = sift_catmemo_begin(&ile_fam_ring);
	HeapTuple ft;
	bool bt, user = false;
	for (int i = 0; i < 16; i++)
		if (ile_fam_memo[i].opf == opf && ile_fam_memo[i].gen == gen)
			return ile_fam_memo[i].user;
	ft = SearchSysCache1(OPFAMILYOID, ObjectIdGetDatum(opf)),
	bt = HeapTupleIsValid(ft) && ((Form_pg_opfamily)GETSTRUCT(ft))->opfmethod == BTREE_AM_OID;
	if (HeapTupleIsValid(ft))
		ReleaseSysCache(ft);
	if (bt) {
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
	if (sift_catmemo_valid(&ile_fam_ring, gen))
		ile_fam_memo[opf & 15] = (typeof(ile_fam_memo[0])){opf, gen, user};
	return user;
}
static List * ile_sql_body_queries(FuncExpr *call) {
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
	if (!isnull) {
		Node *n = stringToNode(TextDatumGetCString(sb));
		foreach_node (Query, q, IsA(n, List) ? linitial_node(List, (List *)n) : list_make1(n))
			AcquireRewriteLocks(q, true, false), qs = list_concat(qs, pg_rewrite_query(q));
	}
	else {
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
SiftStatus sift_ile_opname(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(get_opname((Oid)arg0)))); }
SiftStatus sift_ile_family(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (get_opclass_family(GetDefaultOpClass((Oid)arg0, BTREE_AM_OID)))); }
SiftStatus sift_ile_family_contains(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (op_in_opfamily((Oid)arg0, (Oid)arg1))); }
SiftStatus sift_ile_relkind(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (get_rel_relkind((Oid)arg0))); }
SiftStatus sift_ile_width(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = ((uint64)(int64)get_attavgwidth((Oid)arg0, (AttrNumber)arg1))); }
SiftStatus
sift_ile_catalog(uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;

	if (sift_catalog_state != SIFT_CATALOG_UNKNOWN)
	{
		const SiftCatalog *cat = sift_catalog();

		out[0] = p3(out, cat->am, cat->col_am, cat->json_build_object_func);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = p3(out, sift_catalog()->am, sift_catalog()->col_am, sift_catalog()->json_build_object_func);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ile_store(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;

	if (arg0 != 1)
	{
		out[0] = (arg0 == 0 ? sift_store_ops_any()
				  : arg0 == 2 ? U(sift_store_ops_for_oid((Oid) arg1, arg2 != 0))
							  : U(sift_store_order_ops((Oid) arg1, arg2 != 0)));
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = sift_db_has_extension();
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus sift_ile_guc(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((arg0 == 0   ? sift_agg_guc_independent_io_type((Oid)arg1)
				   : arg0 == 1 ? sift_agg_guc_independent_in_type((Oid)arg1)
				   : arg0 == 2 ? agg_coll_det((Oid)arg1)
							   : sift_agg_type_native((Oid)arg1)));
	); }

SiftStatus sift_ile_funcname(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(get_func_name((Oid)arg0)))); }
SiftStatus sift_ile_atttype(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid a = InvalidOid, b = InvalidOid;
		int32 m = -1;
		out[0] =
			(get_atttypetypmodcoll((Oid)arg0, (AttrNumber)arg1, &a, &m, &b), p3(out, a, (uint64)(int64)m, b));
	); }

/* `sift_ile_type_info` lives in `postgres/ast/fast.c`. */
SiftStatus sift_ile_type_cache(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TypeCacheEntry *tc =
			lookup_type_cache((Oid)arg0, TYPECACHE_BTREE_OPFAMILY | TYPECACHE_CMP_PROC | TYPECACHE_HASH_PROC |
											 TYPECACHE_HASH_EXTENDED_PROC | TYPECACHE_EQ_OPR |
											 TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
		out[0] = (p8(out, tc->btree_opf, tc->btree_opintype, tc->cmp_proc, tc->hash_proc,
					 tc->hash_extended_proc, tc->eq_opr, tc->lt_opr, tc->gt_opr));
	); }

SiftStatus
sift_ile_record_types(uint64 arg0, Oid *arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TupleDesc td = lookup_rowtype_tupdesc((Oid)arg0, -1);
		int n = 0;
		for (int i = 0; i < td->natts; i++)
			if (!TupleDescAttr(td, i)->attisdropped && n < (int)arg2)
				arg1[n++] = TupleDescAttr(td, i)->atttypid;
		ReleaseTupleDesc(td);
		out[0] = ((uint64)n);
	); }

SiftStatus sift_ile_operators(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid a = InvalidOid, b = InvalidOid;
		uint64 rv = 0;
		out[0] = ((arg0 == 0   ? ((rv = get_op_hash_functions((Oid)arg1, &a, &b)), p3(out, rv, a, b))
				   : arg0 == 1 ? ((rv = get_compatible_hash_operators((Oid)arg1, NULL, &b)), p2(out, rv, b))
				   : arg0 == 2 ? (op_input_types((Oid)arg1, &a, &b), p2(out, a, b))
				   : arg0 == 3 ? U(get_mergejoin_opfamilies((Oid)arg1))
							   : get_opfamily_proc((Oid)arg1, (Oid)arg2, (Oid)arg3, (int16)arg4)));
	); }

SiftStatus sift_ile_populated(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }

SiftStatus sift_ile_notnull(uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple t = SearchSysCache2(ATTNUM, ObjectIdGetDatum((Oid)arg1), Int16GetDatum((int)arg2));
		bool res = HeapTupleIsValid(t) && ((Form_pg_attribute)GETSTRUCT(t))->attnotnull;
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		out[0] = (res);
	); }

SiftStatus sift_ile_indexes(uint64 arg1, uint64 arg2, void *arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }

SiftStatus
sift_ile_regex(const Const *arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		{
			text *t = DatumGetTextPP(arg1->constvalue);
			pg_wchar *wide;
			regex_t re;
			int rc;
			if (VARSIZE_ANY_EXHDR(t) > sift_limit(agg_pattern_bytes, 4096)) {
				out[0] = (0);
				goto done;
			}
			wide = palloc_array(pg_wchar, VARSIZE_ANY_EXHDR(t) + 1);
			rc = pg_regcomp(&re, wide, pg_mb2wchar_with_len(VARDATA_ANY(t), wide, VARSIZE_ANY_EXHDR(t)),
							REG_ADVANCED | REG_NOSUB | (arg2 != 0 ? REG_ICASE : 0), (Oid)arg3);
			pfree(wide);
			if (rc != REG_OKAY) {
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
	); }

SiftStatus sift_ile_subtransaction(uint64 arg1, void *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ErrorData *e = sift_run_in_subxact((void (*)(void *))(uintptr_t)arg1, arg2, NULL, NULL, 0);
		out[0] = (e ? (FreeErrorData(e), 1) : 0);
	); }

SiftStatus
sift_ile_relation(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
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
	); }

typedef struct IleProcCache
{
	Oid			oid;
	uint8		vol;
	uint8		retset;
	Oid			rettype;
} IleProcCache;
static IleProcCache ile_proc_cache[256];

SiftStatus
sift_ile_catalog_check(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;
	Oid			oid = (Oid) arg1;

	if (arg0 == 3)
	{
		bool		hit = false;

		if (ile_family_of_user_cached(oid, &hit))
		{
			out[0] = hit;
			return SIFT_STATUS_OK;
		}
	}
	if (arg0 >= 4 && oid != InvalidOid && oid < FirstNormalObjectId)
	{
		IleProcCache *c = &ile_proc_cache[oid & 255];

		if (c->oid == oid)
		{
			out[0] = arg0 == 4 ? c->vol : arg0 == 5 ? c->retset : c->rettype;
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, status)
		{
			char		v = func_volatile(oid);

			c->vol = v == PROVOLATILE_IMMUTABLE ? 0 : v == PROVOLATILE_STABLE ? 1 : 2;
			c->retset = (uint8) get_func_retset(oid);
			c->rettype = get_func_rettype(oid);
			c->oid = oid;
			out[0] = arg0 == 4 ? c->vol : arg0 == 5 ? c->retset : c->rettype;
		}
		SIFT_HOST_CATCH();
		return status;
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 3   ? ile_family_of_user(oid)
				   : arg0 == 4 ? (func_volatile(oid) == PROVOLATILE_IMMUTABLE ? 0
								  : func_volatile(oid) == PROVOLATILE_STABLE ? 1 : 2)
				   : arg0 == 5 ? get_func_retset(oid)
							   : get_func_rettype(oid)));
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_ile_children(uint64 arg1, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(has_subclass((Oid)arg1) ? find_all_inheritors((Oid)arg1, AccessShareLock, NULL) : NIL))); }
SiftStatus
sift_ile_rls(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;

	if (arg0 == 1)
	{
		out[0] = getRTEPermissionInfo(P(List, arg1), P(RangeTblEntry, arg2))->checkAsUser;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (arg0 == 0 ? (uint64) check_enable_rls((Oid) arg1, (Oid) arg2, true)
							: ExecCheckPermissions(P(List, arg1), P(List, arg2), false));
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus sift_ile_setting(uint64 arg0, uint64 arg1, List *arg2, const Query *arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((arg0 == 0   ? (GetConfigOption(P(const char, arg1), true, false) != NULL &&
								  (GetConfigOptionFlags(P(const char, arg1), true) &
								   (GUC_SUPERUSER_ONLY | GUC_NO_SHOW_ALL | GUC_CUSTOM_PLACEHOLDER)) == 0)
				   : arg0 == 1 ? (sift_agg_resolve_tz(P(const char, arg1)) != NULL)
							   : sift_bm25_call_quiet((Oid)arg1, arg2, arg3)));
	); }

SiftStatus sift_ile_body(FuncExpr *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(ile_sql_body_queries(arg0)))); }
SiftStatus sift_ile_predicate(uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (DatumGetBool(OidFunctionCall1Coll((Oid)arg1, (Oid)arg2, ObjectIdGetDatum((Oid)arg3))))); }
SiftStatus sift_ile_opcode(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (get_opcode((Oid)arg0))); }
SiftStatus sift_ile_opfamily_member(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (get_opfamily_member((Oid)arg0, (Oid)arg1, (Oid)arg2, (int16)arg3))); }

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "postgres.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#ifdef __linux__
#include <sched.h>
#endif
#include <signal.h>
#include <sys/resource.h>
#include <unistd.h>
#include "access/heapam.h"
#include "access/multixact.h"
#include "catalog/namespace.h"
#include "catalog/pg_database.h"
#include "commands/dbcommands.h"
#include "commands/defrem.h"
#include "commands/extension.h"
#include "commands/vacuum.h"
#include "funcapi.h"
#include "postmaster/autovacuum.h"
#include "postmaster/interrupt.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"
#include "storage/procarray.h"
#include "tcop/utility.h"
#include "utils/guc_tables.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/f1/page.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/span.h"
#include "postgres/ffi.h"

static inline int
sift_maint_worker_by_pid(const SiftMaintShmem *m, int pid)
{
	for (int w = 0; w < SIFT_MAINT_MAX_WORKERS; w++)
		if (m->worker[w].state == 2 && m->worker[w].pid == pid)
			return w;
	return -1;
}
typedef struct CWalSenderSample {
	int32		pid;
	bool		is_physical, is_catchup_or_streaming;
	int32		sync_priority;
	uint64		apply_lsn, write_lsn, flush_lsn;
} CWalSenderSample;
#ifdef SIFT_TESTING
extern char *sift_test_maint_crash;
#endif
SiftStatus sift_pg_maint_api_check_desc(void *p_0, void *p_1, int64 i_1, int64 i_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		{
			InitMaterializedSRF(fc, 0);
			sift_api_check_desc(((ReturnSetInfo *) fc->resultinfo)->setDesc, p_1, (int) i_1, (int) i_2);
		}
	); }
SiftStatus sift_pg_maint_tuplestore_putvalues(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		tuplestore_putvalues(((ReturnSetInfo *) fc->resultinfo)->setResult, ((ReturnSetInfo *) fc->resultinfo)->setDesc, p_1, p_2);
	); }
SiftStatus sift_pg_maint_api_check_desc_5_2(void *p_0, void *p_1, void *p_2, int64 i_1, uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		{
			TupleDesc	desc;
			SIFT_INVARIANT(get_call_result_type(fc, NULL, &desc) == TYPEFUNC_COMPOSITE, "%s must return a row", (const char *) p_2);
			sift_api_check_desc(desc, p_1, (int) i_1, (int) i_1);
			(*u_0) = u_1 != 0 ? sift_may_read_stats() : sift_may_inspect_rel((Oid) u_2);
		}
	); }
SiftStatus sift_pg_maint_api_am_by_oid(int64 *i_1, uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			SiftApiAm	am = 0;
			(*u_0) = (u_1 != 0 || IsTransactionState()) && sift_api_am_by_oid(sift_relid_relam((Oid) u_2), &am);
			(*i_1) = (int) am;
		}
	); }
SiftStatus sift_pg_maint_result_row(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FunctionCallInfo fc = p_0;
		(*u_0) = (uint64) sift_result_row(fc, p_1, p_2);
	); }
SiftStatus sift_pg_maint_cstring_to_text(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) PointerGetDatum(cstring_to_text(p_0))); }
SiftStatus sift_pg_maint_may_inspect_rel(uint64 *u_0, uint64 u_1, uint64 u_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (sift_may_inspect_rel((Oid) u_1) && (u_2 == 0 || SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) u_1))))); }
SiftStatus sift_pg_maint_pstrdup(void *p_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) pstrdup(p_0)); }
SiftStatus sift_pg_maint_unpack_sql_state(int64 i_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uintptr_t) unpack_sql_state((int) i_1)); }
uint64 sift_pg_maint_read_my_database_id(void) { return (uint64) MyDatabaseId; }
uint64 sift_pg_maint_read_my_proc_pid(void) { return (uint64) (int64) MyProcPid; }
uint64 sift_pg_maint_read_my_proc_number(void) { return (uint64) (int64) MyProcNumber; }
uint64 sift_pg_maint_read_my_backend_type(void) { return (uint64) (int64) MyBackendType; }
uint64 sift_pg_maint_read_is_under_postmaster(void) { return (uint64) IsUnderPostmaster; }
uint64 sift_pg_maint_read_am_auto_vacuum_worker_process(void) { return (uint64) AmAutoVacuumWorkerProcess(); }
uint64 sift_pg_maint_read_active_snapshot_set(void) { return (uint64) ActiveSnapshotSet(); }
uint64 sift_pg_maint_read_max_worker_processes(void) { return (uint64) (int64) max_worker_processes; }
uint64 sift_pg_maint_read_max_wal_senders(void) { return (uint64) (int64) max_wal_senders; }
uint64 sift_pg_maint_read_sync_rep_requested(void) { return (uint64) SyncRepRequested(); }
uint64 sift_pg_maint_read_xlog_standby_info_active(void) { return (uint64) XLogStandbyInfoActive(); }
uint64 sift_pg_maint_read_pg_wal_usage(void) { return (uint64) pgWalUsage.wal_bytes; }
uint64 sift_pg_maint_read_uintptr_t(void) { return (uint64) (uintptr_t) DataDir; }
uint64 sift_pg_maint_read_config_reload_pending(void) { return (uint64) ConfigReloadPending; }
uint64 sift_pg_maint_read_proc_exit_inprogress(void) { return (uint64) proc_exit_inprogress; }
uint64 sift_pg_maint_read_my_beentry(void) { return (uint64) (MyBEEntry != NULL); }
uint64 sift_pg_maint_read_my_proc(void) { return (uint64) (MyProc != NULL); }
uint64 sift_pg_maint_read_max_backends(void) { return (uint64) (int64) MaxBackends; }
uint64 sift_pg_maint_read_async_maintenance(void) { return (uint64) sift_async_maintenance; }
uint64 sift_pg_maint_read_maintenance_naptime(void) { return (uint64) (int64) sift_maintenance_naptime; }
uint64 sift_pg_maint_read_maintenance_cost_delay(void) { return (uint64) (int64) sift_maintenance_cost_delay; }
uint64 sift_pg_maint_read_maintenance_wal_rate(void) { return (uint64) (int64) sift_maintenance_wal_rate; }
uint64 sift_pg_maint_read_standby_conflicts(void) { return (uint64) sift_standby_conflicts; }
uint64 sift_pg_maint_read_vacuum_rewrite_limit(void) { return (uint64) (int64) sift_vacuum_rewrite_limit; }
uint64 sift_pg_maint_read_limit_or(void) { return (uint64) sift_limit_or(maint_backoff_ms, 3600000); }
uint64 sift_pg_maint_read_limit(void) { return (uint64) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS); }
uint64 sift_pg_maint_read_uintptr_t_2_8(void) { return ((uint64) (uintptr_t) &sift_maint_server_host); }
uint64 sift_pg_maint_read_pg_cache_line_size(void) { return (uint64) PG_CACHE_LINE_SIZE; }
uint64 sift_pg_maint_read_max_derived_workers(void) { return (uint64) sift_max_derived_workers; }
uint64 sift_pg_maint_read_bgw_extra(void) { return (uint64) (uintptr_t) (MyBgworkerEntry ? MyBgworkerEntry->bgw_extra : NULL); }
uint64 sift_pg_maint_read_blcksz(void) { return (uint64) (BLCKSZ + SizeOfXLogRecord + MaxSizeOfXLogRecordBlockHeader); }
uint64 sift_pg_maint_read_get_xlog_insert_rec_ptr(void) { return (uint64) GetXLogInsertRecPtr(); }
uint64 sift_pg_maint_read_relation_get_relid(const void *p0) { return (uint64) RelationGetRelid((Relation) p0); }
uint64 sift_pg_maint_read_rd_index(const void *p0) { return (uint64) ((Relation) p0)->rd_index->indrelid; }
uint64 sift_pg_maint_read_rd_rel(const void *p0) { return (uint64) ((Relation) p0)->rd_rel->relpersistence; }
uint64 sift_pg_maint_read_relation_get_relation_name(const void *p0) { return (uint64) (uintptr_t) RelationGetRelationName((Relation) p0); }
uint64 sift_pg_maint_read_rd_rel_2_18(const void *p0) { return (uint64) ((Relation) p0)->rd_rel->relam; }
uint64 sift_pg_maint_read_get_top_transaction_id(void) { return (uint64) GetTopTransactionId(); }
uint64 sift_pg_maint_read_get_background_worker_type_by_pid(const void *p0) { return (uint64) (uintptr_t) GetBackgroundWorkerTypeByPid((int) (uintptr_t) p0); }
uint64 sift_pg_maint_read_transaction_id_is_valid(const void *p0) { return (uint64) (TransactionIdIsValid((TransactionId) (uintptr_t) p0) && TransactionIdIsInProgress((TransactionId) (uintptr_t) p0)); }
uint64 sift_pg_maint_read_transaction_id_is_valid_2_22(const void *p0) { return (uint64) (TransactionIdIsValid((TransactionId) (uintptr_t) p0) && TransactionIdDidAbort((TransactionId) (uintptr_t) p0)); }
uint64 sift_pg_maint_read_unlock_page(const void *p0, const void *p1) {
	LOCKMODE	lm = (LOCKMODE) (uintptr_t) p1;
	UnlockPage((Relation) p0, SIFT_MAINT_LOCK_BLKNO, lm);
	return 1;
}
uint64 sift_pg_maint_read_relation_needs_wal(const void *p0) {
	Relation	relation = (Relation) p0;
	return (uint64) RelationNeedsWAL(relation);
}
uint64 sift_pg_maint_read_find_option(void) {
	struct config_generic *g = find_option("sift.async_maintenance", false, true, LOG);
	return g != NULL ? (uint64) g->source : (uint64) PGC_S_DEFAULT;
}
uint64 sift_pg_maint_read_instr_time_set_current(void) {
	instr_time	now;
	INSTR_TIME_SET_CURRENT(now);
	return INSTR_TIME_GET_MICROSEC(now);
}
uint64 sift_pg_maint_read_sched_getaffinity(void) {
#ifdef __linux__
	cpu_set_t	allowed;
	if (sched_getaffinity(0, sizeof(allowed), &allowed) == 0)
		return (uint64) CPU_COUNT(&allowed);
#endif
	return (uint64) Max((int) sysconf(_SC_NPROCESSORS_ONLN), 1);
}
uint64 sift_pg_maint_read_sched_setscheduler(void) {
#ifdef SCHED_BATCH
	struct sched_param sp = {0};
	(void) sched_setscheduler(0, SCHED_BATCH, &sp);
#endif
	errno = 0;
	int			prio = getpriority(PRIO_PROCESS, 0);
	(void) setpriority(PRIO_PROCESS, 0, (prio != -1 || errno == 0) ? Min(19, prio + 10) : 10);
	return 1;
}
uint64 sift_pg_maint_read_proc_exit(const void *p0) {
	proc_exit((int) (uintptr_t) p0);
	return 1;
}
uint64 sift_pg_maint_read_reset_latch(void) {
	ResetLatch(MyLatch);
	return 1;
}
uint64 sift_pg_maint_read_kill(const void *p0) {
	(void) kill((pid_t) (uintptr_t) p0, SIGTERM);
	return 1;
}
uint64 sift_pg_maint_read_pgstat_begin_read_activity(const void *p0, const void *p1) {
	const PgBackendStatus *s = &MyBEEntry[(int) (uintptr_t) p0 - MyProcNumber];
	SiftBackendActivity *act = (SiftBackendActivity *) p1;
	int			before, after;
	do {
		pgstat_begin_read_activity(s, before);
		*act = (SiftBackendActivity) {s->st_backendType, s->st_state == STATE_RUNNING, s->st_databaseid, s->st_procpid, s->st_activity_start_timestamp};
		pgstat_end_read_activity(s, after);
	} while (!pgstat_read_activity_complete(before, after));
	return act->pid > 0;
}
uint64 sift_pg_maint_read_spin_lock_acquire(const void *p0, const void *p1) {
	WalSnd	   *w = &WalSndCtl->walsnds[(int) (uintptr_t) p0];
	SpinLockAcquire(&w->mutex);
	*(CWalSenderSample *) p1 = (CWalSenderSample){.pid = w->pid,
												  .is_physical = w->kind == REPLICATION_KIND_PHYSICAL,
												  .is_catchup_or_streaming = w->state == WALSNDSTATE_CATCHUP ||
																			 w->state == WALSNDSTATE_STREAMING,
												  .sync_priority = w->sync_standby_priority,
												  .apply_lsn = w->apply,
												  .write_lsn = w->write,
												  .flush_lsn = w->flush};
	SpinLockRelease(&w->mutex);
	return 1;
}
uint64 sift_pg_maint_read_oid_is_valid(const void *p0, const void *p1) {
	LOCKTAG		tag;
	uint32		hc;
	int			part;
	LWLock	   *plock;
	dlist_iter	it;
	bool		waiting = false;
	if (!OidIsValid((Oid) (uintptr_t) p1) || MyProc == NULL)
		return 0;
	SET_LOCKTAG_RELATION(tag, (Oid) (uintptr_t) p0, (Oid) (uintptr_t) p1);
	hc = LockTagHashCode(&tag);
	part = LockHashPartition(hc);
	plock = LockHashPartitionLock(hc);
	LWLockAcquire(plock, LW_SHARED);
	dlist_foreach(it, &MyProc->myProcLocks[part]) {
		PROCLOCK   *pl = dlist_container(PROCLOCK, procLink, it.cur);
		LOCK	   *lk = pl->tag.myLock;
		if (lk->tag.locktag_type == LOCKTAG_RELATION && lk->tag.locktag_field1 == tag.locktag_field1 && lk->tag.locktag_field2 == tag.locktag_field2) {
			if (lk->waitMask != 0) {
				LockMethod	mt = GetLocksMethodTable(lk);
				for (LOCKMODE md = 1; md <= mt->numLockModes; md++)
					if ((pl->holdMask & LOCKBIT_ON(md)) != 0 && (mt->conflictTab[md] & lk->waitMask) != 0) {
						waiting = true;
						break;
					}
			}
			break;
		}
	}
	LWLockRelease(plock);
	return waiting;
}
uint64 sift_pg_maint_read_pg_nargs(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	FunctionCallInfo fcinfo = (FunctionCallInfo) p0;
	memcpy(o, (uint64[4]) {PG_NARGS(), PG_NARGS() > 0 ? PG_ARGISNULL(0) : 1, PG_NARGS() > 0 && !PG_ARGISNULL(0) ? PG_GETARG_OID(0) : 0, PG_NARGS() > 1 && !PG_ARGISNULL(1) ? PG_GETARG_BOOL(1) : 0}, 32);
	return 1;
}
uint64 sift_pg_maint_read_sqlerrcode(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	memcpy(o, (uint64[3]) {(uint32) ((const ErrorData *) p0)->sqlerrcode, (uintptr_t) ((const ErrorData *) p0)->message, (uintptr_t) ((const ErrorData *) p0)->detail}, 24);
	return 1;
}
uint64 sift_pg_maint_read_strstr(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
	    uint64 *o = (uint64 *) p1;
		memcpy(o,
			   (uint64[6]){(uint64) (int64) sift_test_room_segments, sift_test_cut_with_standby,
						   (uintptr_t) sift_test_maint_crash, (uintptr_t) &sift_maint_wait_max_us,
						   sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "bm25_short_dead") != NULL,
						   (uintptr_t) (p0 ? &((SiftMaintShmem *) p0)->test_watch : NULL)},
			   48);
#endif
	return 1;
}
uint64 sift_pg_maint_read_resource_id(const void *p0) {
#ifdef SIFT_TESTING
	static const SiftResourceId ids[6] = {
		sift_resource_id(core_maint_inspect, rel_obs_find_locked_visits, count),
		sift_resource_id(core_maint_inspect, maint_obs_read_visits, count),
		sift_resource_id(core_maint_inspect, rel_observability_visits, count),
		sift_resource_id(core_maint_inspect, maint_history_visits, count),
		sift_resource_id(core_maint_inspect, history_rebuild_reasons_visits, count),
		sift_resource_id(core_maint_inspect, history_fill_progress_visits, count),
	};
	int			w = (int) (uintptr_t) p0;
	sift_phase_visit(ids[w >= 0 && w < 6 ? w : 5]);
#endif
	return 1;
}
uint64 sift_pg_maint_read_uintptr_t_4_0(void) { return (uintptr_t) CurrentMemoryContext; }
uint64 sift_pg_maint_read_uintptr_t_4_1(void) { return (uintptr_t) CurrentResourceOwner; }
uint64 sift_pg_maint_read_shm_lock(const void *p0) { return (sift_shm_lock(&((SiftMaintShmem *) p0)->lock), 1); }
uint64 sift_pg_maint_read_shm_lock_shared(const void *p0) { return (sift_shm_lock_shared(&((SiftMaintShmem *) p0)->lock), 1); }
uint64 sift_pg_maint_read_shm_unlock(const void *p0) { return (sift_shm_unlock(&((SiftMaintShmem *) p0)->lock), 1); }
uint64 sift_pg_maint_read_shm_my_procno(void) { return (uint64) sift_shm_my_procno(); }
uint64 sift_pg_maint_read_maint_options(const void *p0) { return (uintptr_t) sift_maint_options((Relation) p0); }
uint64 sift_pg_maint_read_u64set_probe(const void *p0, const void *p1) {
	bool		found = false;
	(void) sift_u64set_probe(p0, (uint64) (uintptr_t) p1, &found);
	return found;
}
uint64 sift_pg_maint_read_test_watch(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
	{
				SiftMaintShmem *m = (SiftMaintShmem *) p0;
				const SiftMaintSlot *sl = p1;
				if (sl->db == m->test_watch.db && sl->rel == m->test_watch.rel && (m->test_watch.kind == SIFT_MK_N || sl->kind == m->test_watch.kind)) {
					m->test_watch.enqueued++;
				}
			}
#endif
	return 1;
}
uint64 sift_pg_maint_read_maint_test_watch_attempt(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
	{
				SiftMaintShmem *m = (SiftMaintShmem *) p0;
				const SiftMaintSlot *sl = p1;
				if (sl->db == m->test_watch.db && sl->rel == m->test_watch.rel && (m->test_watch.kind == SIFT_MK_N || sl->kind == m->test_watch.kind)) {
					sift_maint_test_watch_attempt(&m->test_watch, sl->part_id);
				}
			}
#endif
	return 1;
}
uint64 sift_pg_maint_read_maint_worker_by_pid(const void *p0, const void *p1) {
#ifdef SIFT_TESTING
    uint64 *o = (uint64 *) p1;
	{
				SiftMaintShmem *m = (SiftMaintShmem *) p0;
				int			sw = sift_maint_worker_by_pid(m, (int) (int64) o[0]);
				const int  *wakes = (const int *) (uintptr_t) o[1];
				if (sw >= 0)
					for (int k = 0; k < (int) (int64) o[2]; k++)
						pg_atomic_fetch_add_u64(wakes[k] == m->worker[sw].procno ? &m->test_watch.self_wakes : &m->test_watch.peer_wakes, 1);
			}
#endif
	return 1;
}
uint64 sift_pg_maint_read_pg_atomic_fetch_add_u64(const void *p0) {
#ifdef SIFT_TESTING
	pg_atomic_fetch_add_u64(&((SiftMaintShmem *) p0)->test_watch.idle_rounds, 1);
#endif
	return 1;
}
uint64 sift_pg_maint_read_merge_locked(const void *p0) { return (((const SiftMaintOps *) p0)->merge_locked != NULL); }
uint64 sift_pg_maint_read_isnull(const void *p0) {
	((FunctionCallInfo) p0)->isnull = true;
	return 1;
}
uint64 sift_pg_maint_read_pid(const void *p0) {
	return (((const WalSnd *) p0)->pid != 0 && ((const WalSnd *) p0)->kind == REPLICATION_KIND_PHYSICAL && (((const WalSnd *) p0)->state == WALSNDSTATE_CATCHUP || ((const WalSnd *) p0)->state == WALSNDSTATE_STREAMING));
}
uint64 sift_pg_maint_read_tranche_new(const void *p0) { return (uint64) (int64) sift_tranche_new((const char *) p0); }
uint64 sift_pg_maint_read_tranche_register(const void *p0, const void *p1) {
	sift_tranche_register((int) (int64) (uintptr_t) p0, (const char *) p1);
	return 1;
}

#define KEYSTORE_LOCK_CLASS 0x5D1C
typedef struct KsNeed {
	Relation heap;
	Oid relid;
	AttrNumber attno;
} KsNeed;
static Oid *
sift_cm_dep_scan(Oid cid, Oid oid, bool rev, uint8 deptype, bool zsub, bool zrsub, int *n_out)
{
	SiftDependScan sc;
	SiftDependEdge e;
	int n = 0, cap = 0;
	Oid *arr = NULL;
	sift_depend_scan_begin(&sc, cid, oid, rev);
	while (sift_depend_scan_next(&sc, &e))
		if ((deptype == 0 || e.deptype == deptype) && (!zsub || e.subid == 0) &&
		    (!zrsub || e.rel_subid == 0))
		{
			if (n == cap) {
				cap = Max(8, cap * 2);
				SIFT_REGROW(arr, cap * sizeof(Oid));
			}

			arr[n++] = e.rel;
		}

	sift_depend_scan_end(&sc);
	*n_out = n;
	return arr;
}
SiftStatus sift_ks_scan_dependencies(Oid cid, Oid oid, bool rev, uint8 deptype, bool zsub, bool zrsub, Oid **arr, int *n, SiftErrBuf *eb) { CF_TRY(eb, *arr = sift_cm_dep_scan(cid, oid, rev, deptype, zsub, zrsub, n)); }
SiftStatus sift_ks_drop_relation(Oid oid, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		ObjectAddress obj;
		ObjectAddressSet(obj, RelationRelationId, oid);
		sift_drop_object(&obj);
	); }

SiftStatus sift_ks_depend(Oid oid, Oid parent, uint8 kind, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		ObjectAddress obj, ref;
		ObjectAddressSet(obj, RelationRelationId, oid);
		ObjectAddressSet(ref, RelationRelationId, parent);
		sift_depend(&obj, &ref, (DependencyType) kind);
	); }

SiftStatus sift_ks_undepend(Oid oid, Oid parent, uint8 kind, SiftErrBuf *eb) { CF_TRY(eb, sift_undepend(RelationRelationId, oid, (DependencyType) kind, RelationRelationId, parent)); }
SiftStatus sift_ks_change_owner(Oid oid, Oid owner, SiftErrBuf *eb) { CF_TRY(eb, sift_change_owner(oid, owner)); }

SiftStatus
sift_ks_lock_catalog(Oid oid, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		LockDatabaseObject(RelationRelationId, oid, KEYSTORE_LOCK_CLASS, ExclusiveLock);
		AcceptInvalidationMessages();
		InvalidateCatalogSnapshot();
	); }

SiftStatus sift_ks_advance_command(SiftErrBuf *eb) { CF_TRY(eb, CommandCounterIncrement()); }
SiftStatus sift_ks_comment(Oid oid, const char *text, SiftErrBuf *eb) { CF_TRY(eb, CreateComments(oid, RelationRelationId, 0, text)); }
SiftStatus sift_ks_rel_finish_layout_try(Relation rel, uint32 meta_flag, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		if (RelationGetNumberOfBlocks(rel) == 0) {
			sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
			PG_TRY();
			{
				SiftWriteTarget *wt = sift_wt_begin(
				    rel, sift_maint_file_is_new(rel) ? SIFT_WRITE_BULK : SIFT_WRITE_LAYOUT);
				sift_store_init_meta_ex(wt, 0, 0, 0, meta_flag);
				sift_wt_finish(wt);
			}
			PG_FINALLY();
			{
				sift_tbl_pop_new_format();
			}
			PG_END_TRY();
		}
	); }

SiftStatus sift_ks_append_need(List *needs, KsNeed *need, List **out, SiftErrBuf *eb) {
	if (needs != NIL && needs->type == T_List && needs->length < needs->max_length) {
		needs->elements[needs->length++].ptr_value = need;
		*out = needs;
		return SIFT_STATUS_OK;
	}
	CF_TRY(eb, *out = lappend(needs, need));
}

SiftStatus
sift_ks_needs(List *needs, KsNeed **out, int *len, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		int i = 0;
		*len = list_length(needs);
		*out = *len ? palloc_array(KsNeed, *len) : NULL;
		foreach_ptr(KsNeed, n, needs)(*out)[i++] = *n;
	); }

SiftStatus sift_ks_candidate(Relation heap, const char *col, int pass, Oid nsp, char **name, Oid *oid, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		const char *label =
		    pass == 0 ? SIFT_KEYSTORE_LABEL : psprintf("%s%d", SIFT_KEYSTORE_LABEL, pass);
		*name = makeObjectName(RelationGetRelationName(heap), col, label);
		*oid = get_relname_relid(*name, nsp);
	); }

SiftStatus
sift_ks_rename(Oid store, Oid was, Oid nsp, const char *name, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		if (name) {
			RenameRelationInternal(store, name, true, false);
			CommandCounterIncrement();
		}
		if (was != nsp) {
			Relation srel = relation_open(store, AccessExclusiveLock);
			ObjectAddresses *moved = new_object_addresses();
			AlterTableNamespaceInternal(srel, was, nsp, moved);
			free_object_addresses(moved);
			relation_close(srel, NoLock);
		}
	); }

SiftStatus
sift_ks_create(Relation heap, const char *col, Relation index, Oid *out, bool *pending,
               SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		char *name = ChooseRelationName(RelationGetRelationName(heap), col, SIFT_KEYSTORE_LABEL,
		                                RelationGetNamespace(heap), false);
		TupleDesc td = CreateTemplateTupleDesc(1);
		Oid store = InvalidOid;
		TupleDescInitEntry(td, 1, col, TEXTOID, -1, 0);
		sift_tupdesc_finalize(td);
		sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
		PG_TRY();
		{
			store = sift_create_matview(name, RelationGetNamespace(heap), heap->rd_rel->relowner,
			                            get_table_am_oid(SIFT_KEYSTORE_AM_NAME, false), td,
			                            heap->rd_rel->relpersistence);
		}
		PG_FINALLY();
		{
			sift_tbl_pop_new_format();
		}
		PG_END_TRY();
		CommandCounterIncrement();
		const char *sql = psprintf("SELECT NULL::text AS %s", quote_identifier(col));
		Relation mrel = table_open(store, AccessExclusiveLock);
		RawStmt *raw = linitial_node(RawStmt, raw_parser(sql, RAW_PARSE_DEFAULT));
		Query *query = parse_analyze_fixedparams(raw, sql, NULL, 0, NULL);
		DefineQueryRewrite(pstrdup("_RETURN"), store, NULL, CMD_SELECT, true, false,
		                   list_make1(query));
		CommandCounterIncrement();
		SetMatViewPopulatedState(mrel, false);
		table_close(mrel, NoLock);
		*out = store;
		*pending = index->rd_rel->relam == sift_catalog()->scope_am;
	); }

SiftStatus sift_ks_drop_candidates(Oid **stores, int *n, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		sift_require_writable("sift._col_value_store_drop_unused()");
		sift_scope_journal_drop_unused();
		Oid am = get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true);
		*n = 0;
		*stores = OidIsValid(am)
		              ? sift_cm_dep_scan(AccessMethodRelationId, am, true, 0, false, false, n)
		              : NULL;
	); }
#ifdef SIFT_TESTING

SiftStatus sift_ks_wait_lock(SiftErrBuf *eb) { CF_TRY(eb, sift_test_phase_wait(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK)); }
#endif
typedef struct KsRelation {
	Oid owner;
	Oid namespace_oid;
	Oid am;
	uint8 kind;
	bool is_store;
	bool found;
} KsRelation;

SiftStatus sift_ks_relation(Oid oid, KsRelation *out, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
		out->found = HeapTupleIsValid(tp);
		if (out->found) {
			Form_pg_class cls = (Form_pg_class) GETSTRUCT(tp);
			out->owner = cls->relowner;
			out->namespace_oid = cls->relnamespace;
			out->am = cls->relam;
			out->kind = cls->relkind;
			out->is_store = sift_rs_ks_is_store_rel(cls->relkind, cls->relam,
			                                        get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true));
			ReleaseSysCache(tp);
		}
	); }
