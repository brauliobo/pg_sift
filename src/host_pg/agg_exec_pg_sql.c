/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#include "access/detoast.h"
#include "access/hash.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_authid.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "executor/nodeIndexscan.h"
#include "funcapi.h"
#include "libpq/pqformat.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "storage/proc.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/exec/int.h"
#include "agg/expr/pg.h"
#include "agg/first/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/group/ffi.h"
#include "agg/join/ffi.h"
#include "agg/order/ffi.h"
#include "agg/osa/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#ifdef SIFT_VULKAN
#include "agg/vk/spv.h"
#endif
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/maint/pacer.h"
#include "core/shm/ffi.h"
#include "host_pg/plan_bridge.h"
typedef struct FirstWrapState
{
	CustomScanState css;
	void *rs;
} FirstWrapState;
extern Datum sift_approx_trans(PG_FUNCTION_ARGS);
extern const CustomScanMethods sift_agg_stream_plan_methods;
extern const CustomPathMethods sift_agg_stream_path_methods;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) StatsShard
{
	pg_atomic_uint64 stat[SIFT_STAT_COUNT], refused[AGG_REFUSE_COUNT], limit[SIFT_LIM_COUNT];
} StatsShard;
typedef struct SharedStats
{
	StatsShard shard[32];
} SharedStats;
typedef struct ApproxHash
{
	int kind;
	Oid collid;
	FmgrInfo fn;
} ApproxHash;
int64 sift_stat_v[SIFT_STAT_COUNT];
static SharedStats *shared_stats;
static bool stats_unavail;
static char stats_unavail_why[256];
static const char *const stat_name[] = {
#define SIFT_STAT_NAME(id, name, text) name,
	SIFT_STATS(SIFT_STAT_NAME)
#undef SIFT_STAT_NAME
};
static void
stats_init(SIFT_DSM_INIT_ARGS)
{
	memset(ptr, 0, sizeof(SharedStats));
}
static SharedStats *
stats_table(void)
{
	if (!shared_stats && !stats_unavail &&
		!(shared_stats = sift_dsm_try("sift_stats_3", sizeof(SharedStats), stats_init)))
		{
            stats_unavail = true;
            strlcpy(stats_unavail_why, sift_dsm_why(), sizeof(stats_unavail_why));
        }
	return shared_stats;
}
static int64
shard_sum(SharedStats *t, int kind, int idx)
{
	uint64 sum = 0;
	for (int s = 0; s < 32; s++)
		sum += pg_atomic_read_u64(kind == 0	  ? &t->shard[s].stat[idx]
								  : kind == 1 ? &t->shard[s].refused[idx]
											  : &t->shard[s].limit[idx]);
	return (int64)sum;
}

extern void sift_sql_pg_share(int64 index, int64 amount);
void
sift_sql_pg_share(int64 index, int64 amount)
{
	SharedStats *t = stats_table();
	if (t)
		pg_atomic_fetch_add_u64(&t->shard[MyProcNumber & 31].stat[index], amount);
}

extern void sift_sql_pg_refusal(int64 index, int64 limit);
void
sift_sql_pg_refusal(int64 index, int64 limit)
{
	SharedStats *t = stats_table();
	if (t)
	{
		StatsShard *shard = &t->shard[MyProcNumber & 31];
		pg_atomic_fetch_add_u64(&shard->refused[index], 1);
		if (limit >= 0)
			pg_atomic_fetch_add_u64(&shard->limit[limit], 1);
	}
}

extern void sift_sql_pg_reset(void);
void
sift_sql_pg_reset(void)
{
	memset(sift_stat_v, 0, sizeof(sift_stat_v));
}

extern void sift_sql_pg_prepare(FunctionCallInfo fcinfo, bool local, bool *allowed, SharedStats **stats,
								char **reason, int64 *count, int64 *refused, uint64 *limits);
void
sift_sql_pg_prepare(FunctionCallInfo fcinfo, bool local, bool *allowed, SharedStats **stats, char **reason,
					int64 *count, int64 *refused, uint64 *limits)
{
	*stats = local ? NULL : stats_table();
	*allowed = local || has_privs_of_role(GetUserId(), ROLE_PG_READ_ALL_STATS);
	if (*allowed && (local || *stats))
		InitMaterializedSRF(fcinfo, 0);
	*reason = stats_unavail_why;
	*count = SIFT_STAT_COUNT;
	*refused = AGG_REFUSE_COUNT;
	*limits = SIFT_LIM_COUNT;
}

extern void sift_sql_pg_stat(SharedStats *t, int64 index, bool local, const char **name, int64 *value);
void
sift_sql_pg_stat(SharedStats *t, int64 index, bool local, const char **name, int64 *value)
{
	*name = stat_name[index];
	*value = local ? sift_stat_v[index] : shard_sum(t, 0, index);
}

extern void sift_sql_pg_refused(SharedStats *t, int64 index, int64 *value);
void
sift_sql_pg_refused(SharedStats *t, int64 index, int64 *value)
{
	*value = shard_sum(t, 1, index);
}

extern void sift_sql_pg_limit(SharedStats *t, int64 index, bool local, const char **name, int64 *value);
void
sift_sql_pg_limit(SharedStats *t, int64 index, bool local, const char **name, int64 *value)
{
	*name = sift_agg_limit_name(index);
	*value = local ? 0 : shard_sum(t, 2, index);
}

extern void sift_sql_pg_row(FunctionCallInfo fcinfo, const char *name, int64 count);
void
sift_sql_pg_row(FunctionCallInfo fcinfo, const char *name, int64 count)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
	tuplestore_putvalues(rsi->setResult, rsi->setDesc,
						 (Datum[2]){CStringGetTextDatum(name), Int64GetDatum(count)}, (bool[2]){0});
}

extern void sift_sql_pg_suggest(FunctionCallInfo fcinfo, const char *name, int64 count, uint64 index,
								uint64 rel, int64 bytes, const char *ddl);
void
sift_sql_pg_suggest(FunctionCallInfo fcinfo, const char *name, int64 count, uint64 index, uint64 rel,
					int64 bytes, const char *ddl)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
	if (!get_rel_name(index) || !get_rel_name(rel) ||
		pg_class_aclcheck(rel, GetUserId(), ACL_MAINTAIN) != ACLCHECK_OK)
		return;
	tuplestore_putvalues(rsi->setResult, rsi->setDesc,
						 (Datum[5]){ObjectIdGetDatum(rel), CStringGetTextDatum(name), Int64GetDatum(count),
									Int64GetDatum(bytes), CStringGetTextDatum(ddl)},
						 (bool[5]){0});
}

extern void sift_sql_pg_miss(FunctionCallInfo fcinfo, const char *name, int64 count, uint64 rel, bool exact,
							 int64 bytes);
void
sift_sql_pg_miss(FunctionCallInfo fcinfo, const char *name, int64 count, uint64 rel, bool exact, int64 bytes)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
	tuplestore_putvalues(rsi->setResult, rsi->setDesc,
						 (Datum[5]){ObjectIdGetDatum(rel), CStringGetTextDatum(name), BoolGetDatum(exact),
									Int64GetDatum(count), Int64GetDatum(bytes)},
						 (bool[5]){0});
}

extern void sift_sql_pg_context(FunctionCallInfo fcinfo, MemoryContext *ctx, bool *aggregate);
void
sift_sql_pg_context(FunctionCallInfo fcinfo, MemoryContext *ctx, bool *aggregate)
{
	*aggregate = AggCheckCallContext(fcinfo, ctx);
}

extern void sift_sql_pg_hash_init(FunctionCallInfo fcinfo, int64 kind, uint64 typid, uint64 collid,
								  ApproxHash **result, char **reason, bool *ok);
void
sift_sql_pg_hash_init(FunctionCallInfo fcinfo, int64 kind, uint64 typid, uint64 collid, ApproxHash **result,
					  char **reason, bool *ok)
{
	ApproxHash *ah = MemoryContextAllocZero(fcinfo->flinfo->fn_mcxt, sizeof(ApproxHash));
	ah->kind = kind;
	ah->collid = collid;
	if (!kind)
	{
		TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_HASH_EXTENDED_PROC_FINFO);
		if (!OidIsValid(tc->hash_extended_proc))
		{
			*ok = false;
			*reason = format_type_be(typid);
			return;
		}
		fmgr_info_copy(&ah->fn, &tc->hash_extended_proc_finfo, fcinfo->flinfo->fn_mcxt);
	}
	fcinfo->flinfo->fn_extra = ah;
	*result = ah;
}

extern void sift_sql_pg_hash_info(FunctionCallInfo fcinfo, ApproxHash **result, int64 *kind, uint64 *typid,
								  uint64 *collid, bool *missing, bool *deterministic);
void
sift_sql_pg_hash_info(FunctionCallInfo fcinfo, ApproxHash **result, int64 *kind, uint64 *typid,
					  uint64 *collid, bool *missing, bool *deterministic)
{
	ApproxHash *ah = fcinfo->flinfo->fn_extra;
	*missing = !ah;
	if (ah)
	{
		*result = ah;
		*kind = ah->kind;
		return;
	}
	*typid = get_fn_expr_argtype(fcinfo->flinfo, 1);
	*collid = PG_GET_COLLATION();
	*deterministic = !OidIsValid(*collid) || get_collation_isdeterministic(*collid);
}

extern void sift_sql_pg_text(Datum value, char **bytes, uint64 *size);
void
sift_sql_pg_text(Datum value, char **bytes, uint64 *size)
{
	text *v = DatumGetTextPP(value);
	*bytes = VARDATA_ANY(v);
	*size = VARSIZE_ANY_EXHDR(v);
}

extern void sift_sql_pg_uuid(Datum value, uint8 **bytes);
void
sift_sql_pg_uuid(Datum value, uint8 **bytes)
{
	*bytes = DatumGetUUIDP(value)->data;
}

extern void sift_sql_pg_encode(FunctionCallInfo fcinfo, Datum *value);
void
sift_sql_pg_encode(FunctionCallInfo fcinfo, Datum *value)
{
	StringInfoData out;
	initStringInfo(&out);
	(void)sift_hll_encode((SiftHll *)PG_GETARG_POINTER(0), &out);
	*value = PointerGetDatum(cstring_to_text_with_len(out.data, out.len));
}

extern void sift_sql_pg_decode(FunctionCallInfo fcinfo, char **bytes, uint64 *size);
void
sift_sql_pg_decode(FunctionCallInfo fcinfo, char **bytes, uint64 *size)
{
	bytea *v = DatumGetByteaPP(fcinfo->args[0].value);
	*bytes = VARDATA_ANY(v);
	*size = VARSIZE_ANY_EXHDR(v);
}

extern void sift_sql_pg_reference(List *refs, int64 index, int64 *count, uint64 *flags);
void
sift_sql_pg_reference(List *refs, int64 index, int64 *count, uint64 *flags)
{
	const Aggref *ref = list_nth_node(Aggref, refs, index);
	HeapTuple tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(ref->aggfnoid));
	FmgrInfo fi;
	SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", ref->aggfnoid);
	fmgr_info(((Form_pg_aggregate)GETSTRUCT(tup))->aggtransfn, &fi);
	ReleaseSysCache(tup);
	*count = list_length(ref->args);
	*flags =
		(uint64)(ref->aggdistinct != NIL) | ((uint64)(ref->aggorder != NIL) << 1) |
		((uint64)(*count == 1 && IsA(linitial_node(TargetEntry, ref->args)->expr, Var)) << 2) |
		((uint64)(!OidIsValid(ref->inputcollid) || get_collation_isdeterministic(ref->inputcollid)) << 3) |
		((uint64)(fi.fn_addr == sift_approx_trans) << 4);
}

extern void sift_sql_pg_vector(const AggGenAgg *agg, int64 *count, uint64 *typid, uint64 *flags);
void
sift_sql_pg_vector(const AggGenAgg *agg, int64 *count, uint64 *typid, uint64 *flags)
{
	*count = agg->nargs;
	*typid = *count == 1 ? agg->col[agg->arg[0].col].typid : InvalidOid;
	*flags =
		(uint64)(agg->transfn.fn_addr == sift_approx_trans) | ((uint64)agg->sorted << 1) |
		((uint64)(*count == 1 && agg->arg[0].varies) << 2) |
		((uint64)(*count == 1 && agg->arg[0].expr) << 3) |
		((uint64)(!OidIsValid(agg->ref->inputcollid) || get_collation_isdeterministic(agg->ref->inputcollid))
		 << 4);
}

extern void sift_sql_pg_argument(FunctionCallInfo fcinfo, int64 index, bool *isnull, Datum *value);
void
sift_sql_pg_argument(FunctionCallInfo fcinfo, int64 index, bool *isnull, Datum *value)
{
	*isnull = fcinfo->args[index].isnull;
	*value = *isnull ? 0 : fcinfo->args[index].value;
}

extern void sift_sql_pg_owned(RelOptInfo *rel, bool *owned);
void
sift_sql_pg_owned(RelOptInfo *rel, bool *owned)
{
	*owned = false;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
		*owned |= sift_agg_rel_owned(ix->indexoid, false);
}

extern void sift_sql_pg_sort(PlannerInfo *root, SortGroupClause *key, Node **expr, uint64 *eq, bool *desc,
							 bool *nulls);
void
sift_sql_pg_sort(PlannerInfo *root, SortGroupClause *key, Node **expr, uint64 *eq, bool *desc, bool *nulls)
{
	*expr = get_sortgroupclause_expr(key, root->parse->targetList);
	*eq = get_equality_op_for_ordering_op(key->sortop, desc);
	*nulls = key->nulls_first;
}

extern void sift_sql_pg_groups(PlannerInfo *root, List **groups, bool *enabled);
void
sift_sql_pg_groups(PlannerInfo *root, List **groups, bool *enabled)
{
	*groups = root->processed_groupClause;
	*enabled = sift_enable_agg && !root->parse->hasTargetSRFs && !root->parse->groupingSets && *groups &&
			   root->parse->hasAggs;
}

extern void sift_sql_pg_bin(SiftAggInput *input, const FuncExpr *f, int64 *kind, int64 *slot, uint64 *time,
							uint64 *calendar, uint64 *origin, bool *stride_null, bool *origin_null,
							void **detail);
void
sift_sql_pg_bin(SiftAggInput *input, const FuncExpr *f, int64 *kind, int64 *slot, uint64 *time,
				uint64 *calendar, uint64 *origin, bool *stride_null, bool *origin_null, void **detail)
{
	const char *nm;
	int sl = -1;
	*kind = 0;
	if (IsA(f, FuncExpr) && get_func_namespace(f->funcid) == PG_CATALOG_NAMESPACE &&
		(nm = get_func_name(f->funcid)) != NULL)
	{
		if (!strcmp(nm, "date_bin") && list_length(f->args) == 3 && IsA(lsecond(f->args), Var) &&
			IsA(linitial(f->args), Const) && IsA(lthird(f->args), Const) &&
			(sl = sift_agg_input_add_var(input, lsecond(f->args))) >= 0)
		{
			const Const *sd = linitial(f->args);
			const Const *og = lthird(f->args);
			const Interval *iv = sd->constisnull ? NULL : DatumGetIntervalP(sd->constvalue);
			*kind = 1;
			*slot = sl;
			*stride_null = sd->constisnull;
			*origin_null = og->constisnull;
			*time = iv ? (uint64)iv->time : 0;
			*calendar = iv ? (((uint64)(uint32)iv->day << 32) | (uint32)iv->month) : 0;
			*origin = og->constisnull ? 0 : (uint64)DatumGetInt64(og->constvalue);
			*detail = ((((const Var *)lsecond(f->args))->vartype == TIMESTAMPOID ||
						((const Var *)lsecond(f->args))->vartype == TIMESTAMPTZOID) &&
					   og->consttype == ((const Var *)lsecond(f->args))->vartype)
						  ? (void *)1
						  : NULL;
		}
		else if (!strcmp(nm, "date_trunc") && list_length(f->args) == 2 && IsA(linitial(f->args), Const) &&
				 IsA(lsecond(f->args), Var) && !((const Const *)linitial(f->args))->constisnull &&
				 ((const Var *)lsecond(f->args))->vartype == TIMESTAMPOID &&
				 (sl = sift_agg_input_add_var(input, lsecond(f->args))) >= 0)
		{
			*kind = 2;
			*slot = sl;
			*detail = TextDatumGetCString(((const Const *)linitial(f->args))->constvalue);
		}
	}
}

extern void sift_sql_pg_variable(SiftAggInput *input, Node *node, bool *valid, int64 *slot);
void
sift_sql_pg_variable(SiftAggInput *input, Node *node, bool *valid, int64 *slot)
{
	*valid = IsA(node, Var);
	*slot = *valid ? sift_agg_input_add_var(input, (Var *)node) : -1;
}

extern void sift_sql_pg_aggregate(const Aggref *agg, SiftAggInput *input, char **name, Expr **filter,
								  bool *valid, bool *star, uint64 *typid, int64 *count, int64 *slot);
void
sift_sql_pg_aggregate(const Aggref *agg, SiftAggInput *input, char **name, Expr **filter, bool *valid,
					  bool *star, uint64 *typid, int64 *count, int64 *slot)
{
	*name = get_func_name(agg->aggfnoid);
	*valid = *name && get_func_namespace(agg->aggfnoid) == PG_CATALOG_NAMESPACE && !agg->aggorder &&
			 !agg->aggdistinct && agg->aggkind == AGGKIND_NORMAL && !agg->aggvariadic &&
			 agg->agglevelsup == 0;
	*star = agg->aggstar;
	*typid = agg->aggtype;
	*count = list_length(agg->args);
	*slot = -1;
	if (*valid && !*star && *count == 1)
	{
		Expr *e = linitial_node(TargetEntry, agg->args)->expr;
		if (IsA(e, Var))
			*slot = sift_agg_input_add_var(input, (Var *)e);
	}
	*filter = agg->aggfilter;
}

extern void sift_sql_pg_targets(RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *ex, List *keys,
								uint64 oid, bool is_tbl, bool *valid, List **result, List **clauses,
								List **target);
void
sift_sql_pg_targets(RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *ex, List *keys, uint64 oid,
					bool is_tbl, bool *valid, List **result, List **clauses, List **target)
{
	List *aggs = NIL, *tl = NIL, *quals = NIL,
		 *hav = ex->havingQual ? sift_agg_scan_tlist(list_make1(ex->havingQual), rel->relid, T_Aggref) : NIL;
	bool ok = true;
	foreach_ptr(Expr, e, out->reltarget->exprs)
	{
		bool seen = false;
		ok &= IsA(e, Aggref) || list_member(keys, e);
		foreach_node(TargetEntry, te, tl)
			seen |= equal(te->expr, e);
		if (ok && !seen)
			sift_agg_tlist_add(&tl, e, NULL, false);
	}
	foreach_node(TargetEntry, te, hav)
	{
		bool seen = false;
		ok &= IsA(te->expr, Aggref) || list_member(keys, te->expr);
		foreach_node(TargetEntry, cur, tl)
			seen |= equal(cur->expr, te->expr);
		if (ok && !seen)
			sift_agg_tlist_add(&tl, te->expr, NULL, false);
	}
	foreach_node(TargetEntry, te, tl)
		if (IsA(te->expr, Aggref))
			aggs = lappend(aggs, te->expr);
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		ok &= !ri->pseudoconstant;
		quals = lappend(quals, ri->clause);
	}
	*valid = ok && aggs != NIL;
	if (*valid)
	{
		*result = lappend(list_make5(list_make3_int((int)oid, (int)rel->relid, is_tbl), tl, keys, aggs,
									 (List *)ex->havingQual),
						  quals);
		*clauses = quals;
		*target = tl;
	}
}

extern void sift_sql_pg_cost(PlannerInfo *r, RelOptInfo *rel, const SiftAggRelSource *src,
							 SiftAggStreamSpec *sp, SiftAggInput *input, List *ql, List *tl, double *c,
							 const SiftCardStatsView *view, GroupPathExtraData *ex, List *keys, bool *valid,
							 bool *parallel, double *exact);
void
sift_sql_pg_cost(PlannerInfo *r, RelOptInfo *rel, const SiftAggRelSource *src, SiftAggStreamSpec *sp,
				 SiftAggInput *input, List *ql, List *tl, double *c, const SiftCardStatsView *view,
				 GroupPathExtraData *ex, List *keys, bool *valid, bool *parallel, double *exact)
{
	SiftAggVexpr pr, *fl = palloc_array(SiftAggVexpr, sp->nfilters);
	bool ok = true;
	for (int i = 0; i < sp->nfilters && ok; i++)
		ok = sift_agg_vexpr_compile(CurrentMemoryContext, (const Node *)sp->filter[i], sp->rti, NULL, input,
									&fl[i]);
	if ((*valid = ok && sift_agg_vexpr_quals(CurrentMemoryContext, ql, rel->relid, NULL, input, &pr)))
	{

		Node *exs = (Node *)list_make3(ql, ex->havingQual, tl);
		c[3] = sift_agg_card_groups(r, rel, src->ix, view, keys, rel->rows);
		if (c[3] < 0)
			c[3] = estimate_num_groups(r, keys, rel->rows, NULL, NULL);
		sift_agg_source_scan_price(r, rel, src, 0, &c[0], &c[1]);
		c[2] = sift_agg_open_cost(r, rel, &(SiftAggSpec){.is_table = src->is_table, .vqual = ql}, src->reloid,
								  src->is_table);
		c[4] = cpu_operator_cost;
		c[5] = cpu_tuple_cost;
		*parallel = r->glob->parallelModeOK && rel->consider_parallel && !agg_query_has_rls(r) &&
					is_parallel_safe(r, exs) && !agg_node_has_exec_param(exs);
		*exact = sift_agg_exact_float ? 1.0 : 0.0;
	}
}

extern void sift_sql_pg_path(PlannerInfo *root, RelOptInfo *rel, List *list, double startup, double total,
							 double groups, bool parallel);
void
sift_sql_pg_path(PlannerInfo *root, RelOptInfo *rel, List *list, double startup, double total, double groups,
				 bool parallel)
{
	Path *path = (Path *)sift_agg_make_path(rel, &sift_agg_stream_path_methods, startup, total, groups,
											root->group_pathkeys, list, NIL);
	path->parallel_safe = parallel;
	add_path(rel, path);
}

extern void sift_sql_pg_plan(PlannerInfo *root, CustomPath *best, List *target, Plan **plan);
void
sift_sql_pg_plan(PlannerInfo *root, CustomPath *best, List *target, Plan **plan)
{
	List *list = best->custom_private;
	*plan = (Plan *)sift_agg_plan_scan(
		root, best, target, &sift_agg_stream_plan_methods, (Oid)linitial_int(linitial(list)),
		(Node *)list_make3(list_nth(list, 2), list_nth(list, 3), list_nth(list, 5)));
	sift_agg_arm_used(root->query_level, SIFT_AGG_ARM_SINGLE);
	(*plan)->qual = list_nth(list, 4);
}

extern void sift_sql_pg_state(FirstWrapState *state, void **rs);
void
sift_sql_pg_state(FirstWrapState *state, void **rs)
{
	*rs = state->rs;
}

extern void sift_sql_pg_private(FirstWrapState *cs, EState *estate, MemoryContext *ctx, List **list);
void
sift_sql_pg_private(FirstWrapState *cs, EState *estate, MemoryContext *ctx, List **list)
{
	*ctx = estate->es_query_cxt;
	*list = ((const CustomScan *)cs->css.ss.ps.plan)->custom_private;
}

extern void sift_sql_pg_fifo(FirstWrapState *cs, void *rs, SiftAggFifo *fifo, MemoryContext ctx);
void
sift_sql_pg_fifo(FirstWrapState *cs, void *rs, SiftAggFifo *fifo, MemoryContext ctx)
{
	cs->rs = rs;
	sift_agg_fifo_open(fifo, ctx);
}

extern void sift_sql_pg_open(MemoryContext cx, EState *estate, SiftAggStreamSpec *sp, SiftAggInput *input,
							 List *quals, MemoryContext old, SiftAggSource **source, SiftAggVexpr **filters);
void
sift_sql_pg_open(MemoryContext cx, EState *estate, SiftAggStreamSpec *sp, SiftAggInput *input, List *quals,
				 MemoryContext old, SiftAggSource **source, SiftAggVexpr **filters)
{
	SiftAggVexpr ql, *fl = palloc_array(SiftAggVexpr, sp->nfilters);
	for (int i = 0; i < sp->nfilters; i++)
		SIFT_INVARIANT(sift_agg_vexpr_compile(cx, (const Node *)sp->filter[i], sp->rti,
											  estate->es_param_list_info, input, &fl[i]),
					   "the stream of groups of relation %u is not compiled", sp->indexoid);
	SIFT_INVARIANT(sift_agg_vexpr_quals(cx, quals, sp->rti, estate->es_param_list_info, input, &ql),
				   "the stream of groups of relation %u is not compiled", sp->indexoid);
	MemoryContextSwitchTo(old);
	*source = sift_agg_rel_open(estate, input, quals ? &ql : NULL, true);
	*filters = fl;
	MemoryContextSwitchTo(cx);
}

extern void sift_sql_pg_target(TargetEntry *entry, Expr **expr, bool *agg);
void
sift_sql_pg_target(TargetEntry *entry, Expr **expr, bool *agg)
{
	*expr = entry->expr;
	*agg = IsA(*expr, Aggref);
}

extern void sift_sql_pg_init(SiftStreamExec *stream, void *emit, void *next, void *arg, void *source,
							 int64 keys, int64 values, MemoryContext ctx);
void
sift_sql_pg_init(SiftStreamExec *stream, void *emit, void *next, void *arg, void *source, int64 keys,
				 int64 values, MemoryContext ctx)
{
	sift_stream_init(stream, keys, values, false, false, 0, SIFT_STREAM_NO_LIMIT,
					 (void (*)(void *, const SiftStreamGroup *))emit, NULL, arg);
	sift_stream_add_source(stream, (SiftStreamNext)next, source);
	MemoryContextSwitchTo(ctx);
}

extern void sift_sql_pg_get(FirstWrapState *cs, SiftAggFifo *fifo, TupleTableSlot **slot);
void
sift_sql_pg_get(FirstWrapState *cs, SiftAggFifo *fifo, TupleTableSlot **slot)
{
	*slot = sift_agg_fifo_get(fifo, cs->css.ss.ss_ScanTupleSlot);
}

extern void sift_sql_pg_rescan(CustomScanState *cs, SiftAggFifo *fifo);
void
sift_sql_pg_rescan(CustomScanState *cs, SiftAggFifo *fifo)
{
	sift_agg_fifo_clear(fifo);
	sift_cscan_rescan(cs);
}

extern void sift_agg_explain_stream_keys(const List *h, const List *k, ExplainState *es);
extern void sift_sql_pg_explain(List *list, ExplainState *es, bool analyze, uint64 groups);
void
sift_sql_pg_explain(List *list, ExplainState *es, bool analyze, uint64 groups)
{
	sift_agg_explain_index(es, (Oid)linitial_int(linitial(list)), list_nth_int(linitial(list), 2));
	sift_agg_explain_stream_keys(linitial(list), list_nth(list, 2), es);
	if (analyze)
		sift_agg_explain_count(es, "Groups", (int64)groups);
}

extern void sift_sql_pg_filter(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *batch,
							   uint64 *out, int64 index);
void
sift_sql_pg_filter(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *batch, uint64 *out,
				   int64 index)
{
	sift_agg_vexpr_filter(ctx, &quals[index], batch, out);
}

extern void sift_sql_pg_put(FirstWrapState *cs, MemoryContext ctx, SiftAggFifo *fifo, const Datum *values,
							const bool *nulls, bool emit);
void
sift_sql_pg_put(FirstWrapState *cs, MemoryContext ctx, SiftAggFifo *fifo, const Datum *values,
				const bool *nulls, bool emit)
{
	MemoryContextSwitchTo(ctx);
	if (emit)
		sift_agg_fifo_put(fifo, cs->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, values, nulls);
}

extern void sift_sql_pg_average(uint64 lo, int64 hi, int64 scale, uint64 count, Datum *result);
void
sift_sql_pg_average(uint64 lo, int64 hi, int64 scale, uint64 count, Datum *result)
{
	*result =
		DirectFunctionCall2(numeric_div, sift_agg_numeric_from_i128((SiftI128){.lo = lo, .hi = hi}, scale),
							DirectFunctionCall1(int8_numeric, Int64GetDatum((int64)count)));
}

extern void sift_sql_pg_key(uint64 typid, int64 value, Datum *result);
void
sift_sql_pg_key(uint64 typid, int64 value, Datum *result)
{
	*result = sift_int_key_datum(typid, value);
}
