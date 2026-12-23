/*
 * agg/scope/union_semi_probe.c - narrow-driven semi-probe for JOIN_SEMI /
 * JOIN_INNER against a 2-leg SETOP_UNION subquery matching a sift_scope's
 * pairs definition.
 *
 * PostgreSQL cannot push outer join keys through SetOperationStmt(SETOP_UNION),
 * so `outer.id IN (leg1 UNION leg2)` materializes the entire UNION even when
 * the outer side has only a handful of surviving rows. When the UNION matches a
 * registered 2-leg sift_scope with a constant key filter, offer a CustomPath
 * that streams the outer child and probes membership only for its surviving
 * keys.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_am.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_opclass.h"
#include "catalog/pg_opfamily.h"
#include "executor/executor.h"
#include "executor/nodeCustom.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "agg/settings.h"
#include "agg/scope/scope.h"
#include "col/api/rel.h"
#include "col/scope/scope.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/dispatch.h"

typedef struct UnionSemiProbePath
{
	CustomPath	cpath;
	Oid			scope_ix;
	int32		scope_ord;
	int64		target_key;
	Oid			key_type;
	Var		   *inner_var;
	Expr	   *outer_expr;
} UnionSemiProbePath;

typedef struct UnionSemiProbeState
{
	CustomScanState css;
	PlanState  *outer_ps;
	ExprState  *outer_expr_state;
	SiftScopeUnionProbe probe;
	int			outer_natts;
	bool		has_inner_col;
} UnionSemiProbeState;

static Plan *plan_union_semi_probe(PlannerInfo *root, RelOptInfo *rel,
								   CustomPath *best_path, List *tlist,
								   List *clauses, List *custom_plans);
static Node *create_union_semi_probe_state(CustomScan *cscan);
static void begin_union_semi_probe(CustomScanState *node, EState *estate, int eflags);
static TupleTableSlot *exec_union_semi_probe(CustomScanState *node);
static void end_union_semi_probe(CustomScanState *node);
static void rescan_union_semi_probe(CustomScanState *node);

static const CustomPathMethods union_semi_probe_path_methods = {
	.CustomName = "Sift Scope Union Semi-Probe",
	.PlanCustomPath = plan_union_semi_probe,
};

const CustomScanMethods sift_agg_scope_union_semi_probe_methods = {
	.CustomName = "Sift Scope Union Semi-Probe",
	.CreateCustomScanState = create_union_semi_probe_state,
};

static const CustomExecMethods union_semi_probe_exec_methods = {
	.CustomName = "Sift Scope Union Semi-Probe",
	.BeginCustomScan = begin_union_semi_probe,
	.ExecCustomScan = exec_union_semi_probe,
	.EndCustomScan = end_union_semi_probe,
	.ReScanCustomScan = rescan_union_semi_probe,
};

static bool
datum_to_i64(Datum val, Oid typid, int64 *out)
{
	if (typid == INT2OID)
		*out = (int64) DatumGetInt16(val);
	else if (typid == INT4OID)
		*out = (int64) DatumGetInt32(val);
	else if (typid == INT8OID)
		*out = DatumGetInt64(val);
	else
		return false;
	return true;
}

static Oid
i64_eq_func(Oid typid)
{
	return typid == INT2OID ? F_INT2EQ : typid == INT4OID ? F_INT4EQ : typid == INT8OID ? F_INT8EQ : InvalidOid;
}

static Datum
i64_to_datum(int64 v, Oid typid)
{
	return typid == INT2OID ? Int16GetDatum((int16) v) : typid == INT4OID ? Int32GetDatum((int32) v) :
		typid == INT8OID ? Int64GetDatum(v) : (Datum) 0;
}

static bool
i64_fits_type(int64 v, Oid typid)
{
	return typid == INT8OID || (typid == INT4OID && v >= PG_INT32_MIN && v <= PG_INT32_MAX) ||
		(typid == INT2OID && v >= PG_INT16_MIN && v <= PG_INT16_MAX);
}

static AttrNumber
index_col_attno(Relation idx, AttrNumber heap_attno)
{
	if (idx == NULL || idx->rd_index == NULL)
		return InvalidAttrNumber;
	for (int i = 0; i < idx->rd_index->indnkeyatts; i++)
		if (idx->rd_index->indkey.values[i] == heap_attno)
			return (AttrNumber) (i + 1);
	return InvalidAttrNumber;
}

static int
scankey_attno_cmp(const void *a, const void *b)
{
	const ScanKeyData *ka = (const ScanKeyData *) a;
	const ScanKeyData *kb = (const ScanKeyData *) b;

	return (ka->sk_attno > kb->sk_attno) - (ka->sk_attno < kb->sk_attno);
}

static bool
probe_pair_index(Relation heap, Relation idx, AttrNumber a1, int64 v1, Oid t1,
				 AttrNumber a2, int64 v2, Oid t2, Snapshot snap)
{
	AttrNumber	ia1 = index_col_attno(idx, a1);
	AttrNumber	ia2 = index_col_attno(idx, a2);
	ScanKeyData skey[2];
	IndexScanDesc scandesc;
	TupleTableSlot *slot;
	bool		found = false;

	if (ia1 == InvalidAttrNumber || ia2 == InvalidAttrNumber)
		return false;
	if (!OidIsValid(i64_eq_func(t1)) || !OidIsValid(i64_eq_func(t2)) ||
		!i64_fits_type(v1, t1) || !i64_fits_type(v2, t2))
		return false;
	ScanKeyInit(&skey[0], ia1, BTEqualStrategyNumber, i64_eq_func(t1),
				i64_to_datum(v1, t1));
	ScanKeyInit(&skey[1], ia2, BTEqualStrategyNumber, i64_eq_func(t2),
				i64_to_datum(v2, t2));
	qsort(skey, 2, sizeof(ScanKeyData), scankey_attno_cmp);
	scandesc = sift_index_beginscan(heap, idx, snap, 2);
	index_rescan(scandesc, skey, 2, NULL, 0);
	slot = table_slot_create(heap, NULL);
	if (index_getnext_slot(scandesc, ForwardScanDirection, slot))
		found = true;
	ExecDropSingleTupleTableSlot(slot);
	index_endscan(scandesc);
	return found;
}

static bool
probe_twohop(const SiftScopeUnionProbe *pr, int64 member, ExprContext *econtext, Snapshot snap)
{
	const SiftScopeLeg *leg = &pr->legs[1];
	AttrNumber	imem = index_col_attno(pr->via_idx, leg->via_member);
	ScanKeyData skey[1];
	IndexScanDesc scandesc;
	TupleTableSlot *slot;
	bool		found = false;

	if (imem != 1 || !OidIsValid(i64_eq_func(pr->via_mtype)) || !i64_fits_type(member, pr->via_mtype))
		return false;
	ScanKeyInit(&skey[0], imem, BTEqualStrategyNumber, i64_eq_func(pr->via_mtype),
				i64_to_datum(member, pr->via_mtype));
	scandesc = sift_index_beginscan(pr->via_rel, pr->via_idx, snap, 1);
	index_rescan(scandesc, skey, 1, NULL, 0);
	slot = table_slot_create(pr->via_rel, NULL);
	while (index_getnext_slot(scandesc, ForwardScanDirection, slot))
	{
		bool		isnull;
		Datum		d;
		int64		via_val;

		if (pr->via_pred_state != NULL && econtext != NULL)
		{
			TupleTableSlot *saved = econtext->ecxt_scantuple;
			bool		ok;

			econtext->ecxt_scantuple = slot;
			ok = ExecQual(pr->via_pred_state, econtext);
			econtext->ecxt_scantuple = saved;
			if (!ok)
				continue;
		}
		d = slot_getattr(slot, leg->via_join, &isnull);
		if (isnull || !datum_to_i64(d, pr->via_vtype, &via_val))
			continue;
		if (probe_pair_index(pr->leg1_rel, pr->leg1_idx, leg->member, via_val,
							 pr->l1_vtype, leg->key, pr->target_key, pr->l1_ktype, snap))
		{
			found = true;
			break;
		}
	}
	ExecDropSingleTupleTableSlot(slot);
	index_endscan(scandesc);
	return found;
}

static Oid
find_reverse_index(Oid relid, AttrNumber lead_attno, List *via_pred)
{
	Relation	rel = relation_open(relid, AccessShareLock);
	List	   *idxlist = RelationGetIndexList(rel);
	Oid			best = InvalidOid;

	foreach_oid(ixoid, idxlist)
	{
		Relation	ix = index_open(ixoid, AccessShareLock);

		if (ix->rd_rel->relam == BTREE_AM_OID &&
			ix->rd_indam->amgettuple != NULL &&
			ix->rd_index->indisvalid && ix->rd_index->indislive &&
			ix->rd_index->indnkeyatts >= 1 &&
			ix->rd_index->indkey.values[0] == lead_attno)
		{
			List	   *pred = RelationGetIndexPredicate(ix);

			if (pred != NIL && via_pred != NIL && equal(pred, via_pred))
			{
				best = ixoid;
				index_close(ix, AccessShareLock);
				break;
			}
			if (pred == NIL && !OidIsValid(best))
				best = ixoid;
		}
		index_close(ix, AccessShareLock);
	}
	list_free(idxlist);
	relation_close(rel, AccessShareLock);
	return best;
}

static bool
extract_union_key_const(const Query *matched, const SiftScopeLeg *leg,
						int64 *key_out, Oid *type_out)
{
	List	   *quals = sift_agg_scope_quals(matched->jointree->quals);
	Expr	   *kexpr = NULL;
	bool		found = false;

	foreach_ptr(Node, c, quals)
	{
		Expr	   *k;

		if (!sift_agg_scope_key_clause(c, 1, leg->key, &k))
			continue;
		if (found)
			return false;
		kexpr = k;
		found = true;
	}
	if (!found || kexpr == NULL || !IsA(kexpr, Const))
		return false;
	if (((Const *) kexpr)->constisnull)
		return false;
	*type_out = ((Const *) kexpr)->consttype;
	return datum_to_i64(((Const *) kexpr)->constvalue, *type_out, key_out);
}

typedef struct ScopeIndexCache
{
	MemoryContext cx;
	Oid		   *oids;
	int			n;
	Oid			scope_am;
	bool		valid;
	bool		registered;
} ScopeIndexCache;

typedef struct UnionScopeMatchMemo
{
	const Query *subq;
	uint64		inval;
	CommandId	cid;
	bool		matched;
	Oid			scope_ix;
	int32		scope_ord;
	int64		target_key;
	Oid			key_type;
	Oid			via_rel;
} UnionScopeMatchMemo;

static ScopeIndexCache scope_ix_cache;

static void
scope_ix_cache_inval(Datum arg pg_attribute_unused(),
					 int cacheid pg_attribute_unused(),
					 uint32 hashvalue pg_attribute_unused())
{
	scope_ix_cache.valid = false;
}

static void
collect_dependents(Relation drel, Oid refclassid, Oid refobjid, Oid want_classid,
				   List **out)
{
	ScanKeyData key[2];
	SysScanDesc scan;
	HeapTuple	tup;

	ScanKeyInit(&key[0], Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ,
				ObjectIdGetDatum(refclassid));
	ScanKeyInit(&key[1], Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ,
				ObjectIdGetDatum(refobjid));
	scan = systable_beginscan(drel, DependReferenceIndexId, true, NULL, 2, key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

		if (d->classid == want_classid)
			*out = list_append_unique_oid(*out, d->objid);
	}
	systable_endscan(scan);
}

/*
 * Return the backend-cached OIDs of all sift_scope indexes in this database,
 * populated via indexed pg_depend lookups (pg_am -> pg_opfamily -> pg_opclass
 * -> pg_class) so planning never sequentially scans pg_class.
 */
static int
scope_index_oids(Oid scope_am, const Oid **oids_out)
{
	Relation	drel;
	List	   *opfamilies = NIL;
	List	   *opclasses = NIL;
	List	   *candidates = NIL;
	List	   *verified = NIL;
	int			n;

	if (!scope_ix_cache.registered)
	{
		sift_syscache_register(RELOID, scope_ix_cache_inval, (Datum) 0);
		sift_syscache_register(AMOID, scope_ix_cache_inval, (Datum) 0);
		sift_syscache_register(CLAOID, scope_ix_cache_inval, (Datum) 0);
		scope_ix_cache.registered = true;
	}
	if (scope_ix_cache.valid && scope_ix_cache.scope_am == scope_am)
	{
		*oids_out = scope_ix_cache.oids;
		return scope_ix_cache.n;
	}
	if (scope_ix_cache.cx == NULL)
		scope_ix_cache.cx = sift_cache_create_context("sift cache scope union indexes");
	else
		MemoryContextReset(scope_ix_cache.cx);
	scope_ix_cache.oids = NULL;
	scope_ix_cache.n = 0;

	drel = table_open(DependRelationId, AccessShareLock);
	collect_dependents(drel, AccessMethodRelationId, scope_am,
					   OperatorFamilyRelationId, &opfamilies);
	foreach_oid(opfam, opfamilies)
		collect_dependents(drel, OperatorFamilyRelationId, opfam,
						   OperatorClassRelationId, &opclasses);
	foreach_oid(opcls, opclasses)
		collect_dependents(drel, OperatorClassRelationId, opcls,
						   RelationRelationId, &candidates);
	table_close(drel, AccessShareLock);

	foreach_oid(oid, candidates)
	{
		HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));

		if (HeapTupleIsValid(tup))
		{
			Form_pg_class cls = (Form_pg_class) GETSTRUCT(tup);

			if (cls->relkind == RELKIND_INDEX && cls->relam == scope_am)
				verified = lappend_oid(verified, oid);
			ReleaseSysCache(tup);
		}
	}
	list_free(opfamilies);
	list_free(opclasses);
	list_free(candidates);

	n = list_length(verified);
	if (n > 0)
	{
		int			i = 0;

		scope_ix_cache.oids = (Oid *) MemoryContextAlloc(scope_ix_cache.cx,
														 (Size) n * sizeof(Oid));
		foreach_oid(oid, verified)
			scope_ix_cache.oids[i++] = oid;
	}
	list_free(verified);
	scope_ix_cache.n = n;
	scope_ix_cache.scope_am = scope_am;
	scope_ix_cache.valid = true;
	*oids_out = scope_ix_cache.oids;
	return n;
}

bool
sift_agg_scope_match_union_probe(const Query *subq, Oid *scope_ix_out, int32 *scope_ord_out,
								 int64 *key_out, Oid *key_type_out, Oid *via_rel_out)
{
	static HTAB *memo_ht;
	static uint64 memo_epoch;
	uint64		plan = 0;
	MemoryContext cx;
	HTAB	   *ht = NULL;
	Oid			scope_am = sift_catalog()->scope_am;
	const Oid  *oids = NULL;
	int			noids;
	Oid			matched_ix = InvalidOid;
	int32		matched_ord = 0;
	int64		matched_key = 0;
	Oid			matched_key_type = InvalidOid;
	Oid			matched_via = InvalidOid;
	bool		matched_ok = false;

	if (subq == NULL || subq->setOperations == NULL || !IsA(subq->setOperations, SetOperationStmt) ||
		((const SetOperationStmt *) subq->setOperations)->op != SETOP_UNION ||
		list_length(subq->targetList) != 1 || !OidIsValid(scope_am))
		return false;
	cx = sift_col_plan_memo(&plan);
	if (cx != NULL)
	{
		const uint64 inval = SharedInvalidMessageCounter;
		const CommandId cid = GetCurrentCommandId(false);
		UnionScopeMatchMemo *entry;

		ht = sift_col_plan_memo_htab(&memo_ht, &memo_epoch, cx, plan,
									 "sift planning union scope match",
									 sizeof(const Query *),
									 sizeof(UnionScopeMatchMemo));
		entry = (UnionScopeMatchMemo *) hash_search(ht, &subq, HASH_FIND, NULL);
		if (entry != NULL && entry->inval == inval && entry->cid == cid)
		{
			if (!entry->matched)
				return false;
			*scope_ix_out = entry->scope_ix;
			*scope_ord_out = entry->scope_ord;
			*key_out = entry->target_key;
			*key_type_out = entry->key_type;
			if (via_rel_out != NULL)
				*via_rel_out = entry->via_rel;
			return true;
		}
	}

	noids = scope_index_oids(scope_am, &oids);
	for (int i = 0; i < noids; i++)
	{
		Relation	ix = try_relation_open(oids[i], AccessShareLock);
		const SiftScopeSpecs *specs;

		if (ix == NULL)
			continue;
		if (ix->rd_rel->relkind != RELKIND_INDEX ||
			ix->rd_rel->relam != scope_am ||
			ix->rd_index == NULL ||
			!ix->rd_index->indisvalid || !ix->rd_index->indislive)
		{
			relation_close(ix, AccessShareLock);
			continue;
		}
		specs = sift_scope_specs(ix);
		for (int ord = 0; specs != NULL && ord < specs->n; ord++)
		{
			SiftScopeLeg legs[2];
			int			nlegs = sift_scope_legs(ix, ord, legs);
			const char *why = NULL;
			Query	   *matched;

			if (nlegs != 2)
				continue;
			matched = sift_agg_scope_match_two_paths(subq, legs, true, &why);
			if (matched == NULL)
				continue;
			if (!extract_union_key_const(matched, &legs[0], &matched_key, &matched_key_type))
				continue;
			if (!OidIsValid(legs[0].btree) || !OidIsValid(legs[1].btree) ||
				!OidIsValid(legs[1].via_rel))
				continue;
			if (!OidIsValid(find_reverse_index(legs[1].via_rel, legs[1].via_member,
											   legs[1].via_pred)))
				continue;
			matched_ix = oids[i];
			matched_ord = ord;
			matched_via = legs[1].via_rel;
			matched_ok = true;
			break;
		}
		relation_close(ix, AccessShareLock);
		if (matched_ok)
			break;
	}

	if (ht != NULL)
	{
		bool		found;
		UnionScopeMatchMemo *entry = (UnionScopeMatchMemo *) hash_search(ht, &subq, HASH_ENTER, &found);

		entry->inval = SharedInvalidMessageCounter;
		entry->cid = GetCurrentCommandId(false);
		entry->matched = matched_ok;
		entry->scope_ix = matched_ix;
		entry->scope_ord = matched_ord;
		entry->target_key = matched_key;
		entry->key_type = matched_key_type;
		entry->via_rel = matched_via;
	}
	if (!matched_ok)
		return false;
	*scope_ix_out = matched_ix;
	*scope_ord_out = matched_ord;
	*key_out = matched_key;
	*key_type_out = matched_key_type;
	if (via_rel_out != NULL)
		*via_rel_out = matched_via;
	return true;
}

static bool
find_join_eq_outer(RelOptInfo *outerrel, RelOptInfo *innerrel,
				   List *restrictlist, Expr **outer_expr_out)
{
	foreach_node(RestrictInfo, rinfo, restrictlist)
	{
		OpExpr	   *op;
		Node	   *l,
				   *r;
		Var		   *iv;
		Expr	   *oe;

		if (!IsA(rinfo->clause, OpExpr))
			continue;
		op = (OpExpr *) rinfo->clause;
		if (list_length(op->args) != 2)
			continue;
		l = linitial(op->args);
		r = lsecond(op->args);
		if (IsA(l, Var) && ((Var *) l)->varno == innerrel->relid &&
			((Var *) l)->varattno == 1 &&
			bms_is_subset(rinfo->right_relids, outerrel->relids))
		{
			iv = (Var *) l;
			oe = (Expr *) r;
		}
		else if (IsA(r, Var) && ((Var *) r)->varno == innerrel->relid &&
				 ((Var *) r)->varattno == 1 &&
				 bms_is_subset(rinfo->left_relids, outerrel->relids))
		{
			iv = (Var *) r;
			oe = (Expr *) l;
		}
		else
			continue;
		if (!OidIsValid(i64_eq_func(iv->vartype)))
			continue;
		if (exprType((Node *) oe) != iv->vartype)
			continue;
		if (get_opcode(op->opno) != i64_eq_func(iv->vartype))
			continue;
		*outer_expr_out = oe;
		return true;
	}
	return false;
}

static bool
is_union_subquery_rel(const RelOptInfo *rel)
{
	return rel->reloptkind == RELOPT_BASEREL && rel->rtekind == RTE_SUBQUERY &&
		rel->subroot != NULL && rel->subroot->parse != NULL &&
		rel->subroot->parse->setOperations != NULL;
}

typedef struct InnerVarCheckCtx
{
	Index		inner_relid;
	Var		   *inner_var;
} InnerVarCheckCtx;

static bool
inner_var_bad_walker(Node *node, InnerVarCheckCtx *ctx)
{
	if (node == NULL)
		return false;
	if (IsA(node, Var))
	{
		Var		   *v = (Var *) node;

		if (v->varno == ctx->inner_relid)
		{
			if (v->varattno != 1 || v->varlevelsup != 0 || v->varnullingrels != NULL)
				return true;
			if (ctx->inner_var == NULL)
				ctx->inner_var = v;
		}
		return false;
	}
	if (IsA(node, PlaceHolderVar))
	{
		const PlaceHolderVar *phv = (const PlaceHolderVar *) node;

		if (bms_is_member(ctx->inner_relid, phv->phrels))
			return true;
	}
	return expression_tree_walker(node, inner_var_bad_walker, ctx);
}

void
sift_agg_union_semi_probe_paths(PlannerInfo *root, RelOptInfo *joinrel,
								RelOptInfo *outerrel, RelOptInfo *innerrel,
								JoinType jointype, JoinPathExtraData *extra)
{
	RelOptInfo *probe_outer = outerrel;
	RelOptInfo *probe_inner = innerrel;
	bool		need_unique_outer = false;
	Query	   *subq;
	SetOperationStmt *so;
	Expr	   *outer_expr = NULL;
	InnerVarCheckCtx ivctx = {0};
	Oid			scope_ix = InvalidOid,
				key_type = InvalidOid,
				via_rel = InvalidOid;
	int32		scope_ord = 0;
	int64		target_key = 0;
	UnionSemiProbePath *path;
	Path	   *opath;
	double		probe_cost,
				est_rows,
				cap;
	bool		outer_is_via;

	if (!sift_enable_agg || root->parse->commandType != CMD_SELECT ||
		root->rowMarks != NIL)
		return;
	if (jointype == JOIN_INNER || jointype == JOIN_UNIQUE_INNER ||
		jointype == JOIN_UNIQUE_OUTER)
	{
		if (is_union_subquery_rel(innerrel))
		{
			probe_outer = outerrel;
			probe_inner = innerrel;
			need_unique_outer = (jointype == JOIN_UNIQUE_OUTER);
		}
		else if (is_union_subquery_rel(outerrel))
		{
			probe_outer = innerrel;
			probe_inner = outerrel;
			need_unique_outer = (jointype == JOIN_UNIQUE_INNER);
		}
		else
			return;
	}
	else if (jointype != JOIN_SEMI)
		return;

	if (need_unique_outer && extra->sjinfo == NULL)
		return;
	if (probe_inner->reloptkind != RELOPT_BASEREL || probe_inner->rtekind != RTE_SUBQUERY ||
		probe_inner->subroot == NULL)
		return;
	if (probe_outer->cheapest_total_path == NULL ||
		probe_outer->cheapest_total_path->param_info != NULL)
		return;
	if (probe_inner->cheapest_total_path == NULL)
		return;
	subq = probe_inner->subroot->parse;
	if (subq == NULL || subq->setOperations == NULL || !IsA(subq->setOperations, SetOperationStmt))
		return;
	so = (SetOperationStmt *) subq->setOperations;
	if (so->op != SETOP_UNION || so->all || list_length(subq->targetList) != 1)
		return;
	if (list_length(extra->restrictlist) != 1)
		return;
	if (!find_join_eq_outer(probe_outer, probe_inner, extra->restrictlist, &outer_expr))
		return;
	ivctx.inner_relid = probe_inner->relid;
	if (inner_var_bad_walker((Node *) joinrel->reltarget->exprs, &ivctx))
		return;

	opath = probe_outer->cheapest_total_path;
#if PG_VERSION_NUM >= 190000
	if (need_unique_outer)
		return;
#else
	if (need_unique_outer)
		opath = (Path *) create_unique_path(root, probe_outer, opath, extra->sjinfo);
#endif
	/*
	 * Per-row btree probing only wins for genuinely selective outer inputs:
	 * each outer row descends leg0's btree plus (on a miss) via_idx and leg1's
	 * btree. Cap outer_rows, require meaningful selectivity against the UNION
	 * for non-tiny outers, and include page-access cost per outer row so broad
	 * (e.g. 20k-row) outer inputs use Hash Join instead of per-row probes.
	 */
	if (opath->rows > 2000.0 ||
		(opath->rows > 256.0 && opath->rows >= probe_inner->cheapest_total_path->rows * 0.5))
		return;
	probe_cost = opath->rows * (0.5 * seq_page_cost + 3.0 * (cpu_index_tuple_cost + cpu_operator_cost));
	if (probe_cost >= probe_inner->cheapest_total_path->total_cost)
		return;
	if (!sift_agg_scope_match_union_probe(subq, &scope_ix, &scope_ord, &target_key, &key_type, &via_rel))
		return;

	/*
	 * PG has no stats on SETOP_UNION output and assumes independence, which
	 * collapses joinrel->rows when a selective outer is a subset of the UNION.
	 */
	cap = Min(Max(opath->rows, 1.0), Max(probe_inner->cheapest_total_path->rows, 1.0));
	outer_is_via = probe_outer->reloptkind == RELOPT_BASEREL &&
		probe_outer->rtekind == RTE_RELATION && OidIsValid(via_rel) &&
		planner_rt_fetch(probe_outer->relid, root)->relid == via_rel;
	est_rows = clamp_row_est(Max(joinrel->rows, outer_is_via ? cap : cap * 0.5));
	if (est_rows > joinrel->rows)
		joinrel->rows = est_rows;

	path = (UnionSemiProbePath *) palloc0(sizeof(*path));
	path->cpath.path.type = T_CustomPath;
	path->cpath.path.pathtype = T_CustomScan;
	path->cpath.path.parent = joinrel;
	path->cpath.path.pathtarget = joinrel->reltarget;
	path->cpath.path.rows = est_rows;
	path->cpath.path.startup_cost = opath->startup_cost;
	path->cpath.path.total_cost = opath->total_cost + probe_cost;
	path->cpath.custom_paths = list_make1(opath);
	path->cpath.methods = &union_semi_probe_path_methods;
	path->scope_ix = scope_ix;
	path->scope_ord = scope_ord;
	path->target_key = target_key;
	path->key_type = key_type;
	path->inner_var = ivctx.inner_var != NULL ? copyObject(ivctx.inner_var) : NULL;
	path->outer_expr = copyObject(outer_expr);
	add_path(joinrel, &path->cpath.path);
}

static Plan *
plan_union_semi_probe(PlannerInfo *root, RelOptInfo *rel,
					  CustomPath *best_path, List *tlist,
					  List *clauses, List *custom_plans)
{
	UnionSemiProbePath *p = (UnionSemiProbePath *) best_path;
	CustomScan *cscan = makeNode(CustomScan);
	Plan	   *outer_plan = (Plan *) linitial(custom_plans);
	List	   *scan_tlist = copyObject(outer_plan->targetlist);

	if (p->inner_var != NULL)
		scan_tlist = lappend(scan_tlist,
							 makeTargetEntry((Expr *) copyObject(p->inner_var),
											 list_length(scan_tlist) + 1, NULL, false));
	cscan->scan.plan.targetlist = tlist;
	cscan->scan.plan.lefttree = outer_plan;
	cscan->flags = best_path->flags;
	cscan->custom_scan_tlist = scan_tlist;
	cscan->custom_exprs = list_make1(copyObject(p->outer_expr));
	cscan->methods = &sift_agg_scope_union_semi_probe_methods;
	cscan->custom_private = list_make4(
		makeConst(OIDOID, -1, InvalidOid, sizeof(Oid), ObjectIdGetDatum(p->scope_ix), false, true),
		makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(p->scope_ord), false, true),
		makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(p->target_key), false, true),
		makeConst(OIDOID, -1, InvalidOid, sizeof(Oid), ObjectIdGetDatum(p->key_type), false, true));
	return &cscan->scan.plan;
}

static Node *
create_union_semi_probe_state(CustomScan *cscan)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) palloc0(sizeof(*st));

	NodeSetTag(st, T_CustomScanState);
	st->css.flags = cscan->flags;
	st->css.methods = &union_semi_probe_exec_methods;
	return (Node *) st;
}

bool
sift_agg_scope_union_probe_open(SiftScopeUnionProbe *pr, Oid scope_ix, int32 scope_ord, int64 target_key)
{
	Relation	ix;
	Oid			via_idx_oid;

	memset(pr, 0, sizeof(*pr));
	pr->scope_ix = scope_ix;
	pr->scope_ord = scope_ord;
	pr->target_key = target_key;
	ix = try_index_open(scope_ix, AccessShareLock);
	if (ix == NULL)
		return false;
	if (!ix->rd_index->indisvalid || !ix->rd_index->indislive ||
		sift_scope_legs(ix, scope_ord, pr->legs) != 2 ||
		!OidIsValid(pr->legs[0].btree) || !OidIsValid(pr->legs[1].btree) ||
		!OidIsValid(pr->legs[1].via_rel))
	{
		index_close(ix, AccessShareLock);
		return false;
	}
	index_close(ix, AccessShareLock);

	pr->leg0_rel = table_open(pr->legs[0].rel, AccessShareLock);
	pr->leg0_idx = index_open(pr->legs[0].btree, AccessShareLock);
	pr->leg1_rel = table_open(pr->legs[1].rel, AccessShareLock);
	pr->leg1_idx = index_open(pr->legs[1].btree, AccessShareLock);
	pr->via_rel = table_open(pr->legs[1].via_rel, AccessShareLock);
	via_idx_oid = find_reverse_index(pr->legs[1].via_rel, pr->legs[1].via_member, pr->legs[1].via_pred);
	pr->via_idx = OidIsValid(via_idx_oid) ? index_open(via_idx_oid, AccessShareLock) : NULL;
	pr->via_pred_state = pr->legs[1].via_pred != NIL ? ExecInitQual(pr->legs[1].via_pred, NULL) : NULL;
	pr->l0_mtype = get_atttype(pr->legs[0].rel, pr->legs[0].member);
	pr->l0_ktype = get_atttype(pr->legs[0].rel, pr->legs[0].key);
	pr->l1_vtype = get_atttype(pr->legs[1].rel, pr->legs[1].member);
	pr->l1_ktype = get_atttype(pr->legs[1].rel, pr->legs[1].key);
	pr->via_mtype = get_atttype(pr->legs[1].via_rel, pr->legs[1].via_member);
	pr->via_vtype = get_atttype(pr->legs[1].via_rel, pr->legs[1].via_join);
	pr->leg0_ok = (pr->leg0_idx != NULL);
	pr->leg1_ok = (pr->leg1_idx != NULL && pr->via_idx != NULL);
	if (!pr->leg0_ok || !pr->leg1_ok)
	{
		sift_agg_scope_union_probe_close(pr);
		return false;
	}
	return true;
}

bool
sift_agg_scope_union_probe_has_via_key(const SiftScopeUnionProbe *pr, int64 via_key, Snapshot snap)
{
	if (!pr->leg1_ok)
		return false;
	return probe_pair_index(pr->leg1_rel, pr->leg1_idx,
							pr->legs[1].member, via_key, pr->l1_vtype,
							pr->legs[1].key, pr->target_key, pr->l1_ktype, snap);
}

bool
sift_agg_scope_union_probe_has_member(const SiftScopeUnionProbe *pr, int64 member,
									  ExprContext *econtext, Snapshot snap)
{
	if (pr->leg0_ok &&
		probe_pair_index(pr->leg0_rel, pr->leg0_idx,
						 pr->legs[0].member, member, pr->l0_mtype,
						 pr->legs[0].key, pr->target_key, pr->l0_ktype, snap))
		return true;
	if (pr->leg1_ok)
		return probe_twohop(pr, member, econtext, snap);
	return false;
}

void
sift_agg_scope_union_probe_close(SiftScopeUnionProbe *pr)
{
	if (pr->via_idx != NULL) index_close(pr->via_idx, AccessShareLock);
	if (pr->via_rel != NULL) table_close(pr->via_rel, AccessShareLock);
	if (pr->leg1_idx != NULL) index_close(pr->leg1_idx, AccessShareLock);
	if (pr->leg1_rel != NULL) table_close(pr->leg1_rel, AccessShareLock);
	if (pr->leg0_idx != NULL) index_close(pr->leg0_idx, AccessShareLock);
	if (pr->leg0_rel != NULL) table_close(pr->leg0_rel, AccessShareLock);
	pr->via_idx = pr->via_rel = pr->leg1_idx = pr->leg1_rel = pr->leg0_idx = pr->leg0_rel = NULL;
	pr->leg0_ok = pr->leg1_ok = false;
}

static void
begin_union_semi_probe(CustomScanState *node, EState *estate, int eflags)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;
	CustomScan *cscan = (CustomScan *) node->ss.ps.plan;
	List	   *priv = cscan->custom_private;
	Oid			scope_ix = DatumGetObjectId(((Const *) list_nth(priv, 0))->constvalue);
	int32		scope_ord = DatumGetInt32(((Const *) list_nth(priv, 1))->constvalue);
	int64		target_key = DatumGetInt64(((Const *) list_nth(priv, 2))->constvalue);

	st->outer_ps = ExecInitNode(outerPlan(cscan), estate, eflags);
	outerPlanState(node) = st->outer_ps;
	st->outer_natts = ExecGetResultType(st->outer_ps)->natts;
	st->has_inner_col = (node->ss.ss_ScanTupleSlot->tts_tupleDescriptor->natts == st->outer_natts + 1);
	st->outer_expr_state = ExecInitExpr((Expr *) linitial(cscan->custom_exprs), &node->ss.ps);
	sift_agg_scope_union_probe_open(&st->probe, scope_ix, scope_ord, target_key);
}

static TupleTableSlot *
exec_union_semi_probe(CustomScanState *node)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;
	Snapshot	snap = node->ss.ps.state->es_snapshot;
	ExprContext *econtext = node->ss.ps.ps_ExprContext;
	TupleTableSlot *scan_slot = node->ss.ss_ScanTupleSlot;

	for (;;)
	{
		TupleTableSlot *slot = ExecProcNode(st->outer_ps);
		Datum		d;
		bool		isnull;
		int64		member;
		Oid			mtype;

		if (TupIsNull(slot))
			return NULL;
		/*
		 * ExecInitCustomScan fixes scanops (and resultops when ps_ProjInfo == NULL)
		 * to TTSOpsVirtual because custom_scan_tlist is set; copy the outer child's
		 * slot into ss_ScanTupleSlot so all attributes are deformed and callers see
		 * the virtual slot they were compiled against.
		 */
		if (st->has_inner_col)
		{
			slot_getallattrs(slot);
			ExecClearTuple(scan_slot);
			if (st->outer_natts > 0)
			{
				memcpy(scan_slot->tts_values, slot->tts_values,
					   (Size) st->outer_natts * sizeof(Datum));
				memcpy(scan_slot->tts_isnull, slot->tts_isnull,
					   (Size) st->outer_natts * sizeof(bool));
			}
			scan_slot->tts_values[st->outer_natts] = (Datum) 0;
			scan_slot->tts_isnull[st->outer_natts] = true;
			ExecStoreVirtualTuple(scan_slot);
		}
		else
			ExecCopySlot(scan_slot, slot);
		econtext->ecxt_scantuple = scan_slot;
		econtext->ecxt_outertuple = slot;
		d = ExecEvalExprSwitchContext(st->outer_expr_state, econtext, &isnull);
		if (isnull)
			continue;
		mtype = exprType((Node *) st->outer_expr_state->expr);
		if (!datum_to_i64(d, mtype, &member))
			continue;
		if (!sift_agg_scope_union_probe_has_member(&st->probe, member, econtext, snap))
			continue;
		if (st->has_inner_col)
		{
			scan_slot->tts_values[st->outer_natts] = d;
			scan_slot->tts_isnull[st->outer_natts] = false;
		}
		if (node->ss.ps.ps_ProjInfo != NULL)
			return ExecProject(node->ss.ps.ps_ProjInfo);
		return scan_slot;
	}
}

static void
end_union_semi_probe(CustomScanState *node)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;

	if (st->outer_ps != NULL)
		ExecEndNode(st->outer_ps);
	sift_agg_scope_union_probe_close(&st->probe);
}

static void
rescan_union_semi_probe(CustomScanState *node)
{
	UnionSemiProbeState *st = (UnionSemiProbeState *) node;

	if (st->outer_ps != NULL)
		ExecReScan(st->outer_ps);
}
