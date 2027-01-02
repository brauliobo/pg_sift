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
#include "agg/ext.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/accumulator.h"
#include "agg/gen/gen.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "col/hll.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/ffi.h"
#include "postgres/pg_exec_group.h"
#include "postgres/callbacks/exec.h"
extern Datum sift_approx_trans(PG_FUNCTION_ARGS);
extern const CustomScanMethods sift_agg_stream_plan_methods;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) StatsShard {
	pg_atomic_uint64 stat[SIFT_STAT_COUNT], refused[AGG_REFUSE_COUNT], limit[SIFT_LIM_COUNT];
} StatsShard;
typedef struct SharedStats {
	StatsShard shard[32];
} SharedStats;
int64 sift_stat_v[SIFT_STAT_COUNT];
static SharedStats *shared_stats;
static bool stats_unavail;
static char stats_unavail_why[256];
static const char *const stat_name[] = {
#define SIFT_STAT_NAME(id, name, text) name,
	SIFT_STATS(SIFT_STAT_NAME)
#undef SIFT_STAT_NAME
};
static void stats_init(SIFT_DSM_INIT_ARGS) { memset(ptr, 0, sizeof(SharedStats)); }
static SharedStats * stats_table(void) {
	if (!shared_stats && !stats_unavail && !(shared_stats = sift_dsm_try("sift_stats_3", sizeof(SharedStats), stats_init))) {
            stats_unavail = true;
            strlcpy(stats_unavail_why, sift_dsm_why(), sizeof(stats_unavail_why));
        }
	return shared_stats;
}
static int64 shard_sum(SharedStats *t, int kind, int idx)
{
	uint64 sum = 0;
	for (int s = 0; s < 32; s++)
		sum += pg_atomic_read_u64(kind == 0	  ? &t->shard[s].stat[idx]
								  : kind == 1 ? &t->shard[s].refused[idx]
											  : &t->shard[s].limit[idx]);
	return (int64)sum;
}
void sift_sql_pg_share(int64 index, int64 amount) {
	SharedStats *t = stats_table();
	if (t)
		pg_atomic_fetch_add_u64(&t->shard[MyProcNumber & 31].stat[index], amount);
}
void sift_sql_pg_refusal(int64 index, int64 limit) {
	SharedStats *t = stats_table();
	if (t) {
		StatsShard *shard = &t->shard[MyProcNumber & 31];
		pg_atomic_fetch_add_u64(&shard->refused[index], 1);
		if (limit >= 0)
			pg_atomic_fetch_add_u64(&shard->limit[limit], 1);
	}
}
void sift_sql_pg_reset(void) { memset(sift_stat_v, 0, sizeof(sift_stat_v)); }
void sift_sql_pg_prepare(FunctionCallInfo fcinfo, bool local, bool *allowed, SharedStats **stats, char **reason, int64 *count, int64 *refused, uint64 *limits) {
	*stats = local ? NULL : stats_table();
	*allowed = local || has_privs_of_role(GetUserId(), ROLE_PG_READ_ALL_STATS);
	if (*allowed && (local || *stats))
		InitMaterializedSRF(fcinfo, 0);
	*reason = stats_unavail_why;
	*count = SIFT_STAT_COUNT;
	*refused = AGG_REFUSE_COUNT;
	*limits = SIFT_LIM_COUNT;
}
void sift_sql_pg_stat(SharedStats *t, int64 index, bool local, const char **name, int64 *value) {
	*name = stat_name[index];
	*value = local ? sift_stat_v[index] : shard_sum(t, 0, index);
}
void sift_sql_pg_refused(SharedStats *t, int64 index, int64 *value) { *value = shard_sum(t, 1, index); }
void sift_sql_pg_limit(SharedStats *t, int64 index, bool local, const char **name, int64 *value) {
	*name = sift_agg_limit_name(index);
	*value = local ? 0 : shard_sum(t, 2, index);
}
SiftStatus sift_sql_pg_reference(List *refs, int64 index, int64 *count, uint64 *flags, SiftErrBuf *err) {
	SIFT_LEAF_TRY({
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
	});
}
void sift_sql_pg_vector(const AggGenAgg *agg, int64 *count, uint64 *typid, uint64 *flags) {
	*count = agg->nargs;
	*typid = *count == 1 ? agg->col[agg->arg[0].col].typid : InvalidOid;
	*flags =
		(uint64)(agg->transfn.fn_addr == sift_approx_trans) | ((uint64)agg->sorted << 1) |
		((uint64)(*count == 1 && agg->arg[0].varies) << 2) |
		((uint64)(*count == 1 && agg->arg[0].expr) << 3) |
		((uint64)(!OidIsValid(agg->ref->inputcollid) || get_collation_isdeterministic(agg->ref->inputcollid))
		 << 4);
}
void sift_sql_pg_targets(RelOptInfo *rel, RelOptInfo *out, GroupPathExtraData *ex, List *keys, uint64 oid, bool is_tbl, bool *valid, List **result, List **clauses, List **target) {
	List *aggs = NIL, *tl = NIL, *quals = NIL,
		 *hav = ex->havingQual ? sift_agg_scan_tlist(list_make1(ex->havingQual), rel->relid, T_Aggref) : NIL;
	bool ok = true;
	foreach_ptr(Expr, e, out->reltarget->exprs) {
		bool seen = false;
		ok &= IsA(e, Aggref) || list_member(keys, e);
		foreach_node(TargetEntry, te, tl)
			seen |= equal(te->expr, e);
		if (ok && !seen)
			sift_agg_tlist_add(&tl, e, NULL, false);
	}
	foreach_node(TargetEntry, te, hav) {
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
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo) {
		ok &= !ri->pseudoconstant;
		quals = lappend(quals, ri->clause);
	}
	*valid = ok && aggs != NIL;
	if (*valid) {
		*result = lappend(list_make5(list_make3_int((int)oid, (int)rel->relid, is_tbl), tl, keys, aggs,
									 (List *)ex->havingQual),
						  quals);
		*clauses = quals;
		*target = tl;
	}
}
void sift_sql_pg_cost(PlannerInfo *r, RelOptInfo *rel, const SiftAggRelSource *src, SiftAggStreamSpec *sp,
				 SiftAggInput *input, List *ql, List *tl, double *c, const SiftCardStatsView *view,
				 GroupPathExtraData *ex, List *keys, bool *valid, bool *parallel, double *exact)
{
	SiftAggVexpr pr, *fl = palloc_array(SiftAggVexpr, sp->nfilters);
	bool ok = true;
	for (int i = 0; i < sp->nfilters && ok; i++)
		ok = sift_agg_vexpr_compile(CurrentMemoryContext, (const Node *)sp->filter[i], sp->rti, NULL, input,
									&fl[i]);
	if ((*valid = ok && sift_agg_vexpr_quals(CurrentMemoryContext, ql, rel->relid, NULL, input, &pr))) {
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
void sift_sql_pg_plan(PlannerInfo *root, CustomPath *best, List *target, Plan **plan) {
	List *list = best->custom_private;
	*plan = (Plan *)sift_agg_plan_scan(
		root, best, target, &sift_agg_stream_plan_methods, (Oid)linitial_int(linitial(list)),
		(Node *)list_make3(list_nth(list, 2), list_nth(list, 3), list_nth(list, 5)));
	sift_agg_arm_used(root->query_level, SIFT_AGG_ARM_SINGLE);
	(*plan)->qual = list_nth(list, 4);
}
void sift_sql_pg_fifo(FirstWrapState *cs, void *rs, SiftAggFifo *fifo, MemoryContext ctx) {
	cs->rs = rs;
	sift_agg_fifo_open(fifo, ctx);
}
void sift_sql_pg_open(MemoryContext cx, EState *estate, SiftAggStreamSpec *sp, SiftAggInput *input, List *quals, MemoryContext old, SiftAggSource **source, SiftAggVexpr **filters)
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
void sift_sql_pg_get(FirstWrapState *cs, SiftAggFifo *fifo, TupleTableSlot **slot) { *slot = sift_agg_fifo_get(fifo, cs->css.ss.ss_ScanTupleSlot); }
void sift_sql_pg_rescan(CustomScanState *cs, SiftAggFifo *fifo) {
	sift_agg_fifo_clear(fifo);
	sift_cscan_rescan(cs);
}
#define sift_agg_explain_stream_keys ((void (*)(const List *h, const List *k, ExplainState *es)) sift_vtbl_agg_plan_host_pg[76])
void sift_sql_pg_explain(List *list, ExplainState *es, bool analyze, uint64 groups) {
	sift_agg_explain_index(es, (Oid)linitial_int(linitial(list)), list_nth_int(linitial(list), 2));
	sift_agg_explain_stream_keys(linitial(list), list_nth(list, 2), es);
	if (analyze)
		sift_agg_explain_count(es, "Groups", (int64)groups);
}
void sift_sql_pg_put(FirstWrapState *cs, MemoryContext ctx, SiftAggFifo *fifo, const Datum *values, const bool *nulls, bool emit) {
	MemoryContextSwitchTo(ctx);
	if (emit)
		sift_agg_fifo_put(fifo, cs->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, values, nulls);
}

