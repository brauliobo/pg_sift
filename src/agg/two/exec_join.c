#include "postgres.h"

#include "commands/explain.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "miscadmin.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/scope/route.h"
#include "agg/two/exec_int.h"
#include "core/cpu.h"

/* a pair of a cell and a spine row (NULL: no spine) the WHERE above the join holds for, into the groups */
void
sift_two_fold_pair(TwoState *st, TwoFold *fold, TupleTableSlot *cell, TupleTableSlot *sp)
{
	if (st->post != NULL)
	{
		ResetExprContext(st->post_cx);
		st->post_cx->ecxt_scantuple = cell;
		st->post_cx->ecxt_outertuple = sp;
		if (!ExecQual(st->post, st->post_cx))
			return;
	}
	sift_two_fold_cell(fold, cell, sp);
}

typedef struct TwoSpillEmit
{
	TwoState   *st;
	TwoFold    *fold;
} TwoSpillEmit;

static void
fold_spilled_pair(void *arg, TupleTableSlot *cell, TupleTableSlot *sp)
{
	const TwoSpillEmit *se = arg;

	sift_two_fold_pair(se->st, se->fold, cell, sp);
}

/* the spine rows of a LEFT JOIN no cell matched, each with a cell of nulls */
void
sift_two_fold_unmatched(TwoState *st, TwoFold *fold, TwoHash *hash)
{
	TupleTableSlot *none = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(ExecGetResultType(linitial(st->arms)), &TTSOpsVirtual));
	TupleTableSlot *sp;

	PG_TRY();
	{
		while ((sp = sift_two_hash_unmatched(hash)) != NULL)
			sift_two_fold_pair(st, fold, none, sp);
	}
	PG_FINALLY();
	{
		ExecDropSingleTupleTableSlot(none);
	}
	PG_END_TRY();
}

/* every pair of a cell of the arms and a spine row it matches, then the spine rows of a LEFT JOIN no cell matched */
void
sift_two_fold_hashed(TwoState *st, TwoFold *fold, TwoHash *hash)
{
	TupleTableSlot *sp;

	if (sift_two_hash_spilled(hash))
	{
		TwoSpillEmit se = {st, fold};
		TupleDesc	cell_desc = st->arms != NIL ? ExecGetResultType(linitial(st->arms)) : NULL;

		foreach_ptr(PlanState, arm, st->arms)
			for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
				sift_two_hash_put_cell(hash, cell);
		sift_two_hash_join_spilled(hash, cell_desc, fold_spilled_pair, &se);
		return;
	}
	foreach_ptr(PlanState, arm, st->arms)
		for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
		{
			sift_two_hash_probe(hash, cell);
			while ((sp = sift_two_hash_next(hash)) != NULL)
				sift_two_fold_pair(st, fold, cell, sp);
		}
	if (sift_two_hash_left(hash))
		sift_two_fold_unmatched(st, fold, hash);
}

static void
store_dim(TwoState *st, int d, TupleTableSlot *sp)
{
	const int	off = st->dim_off[d];
	const int	nc = st->dim_ncols[d];

	if (sp != NULL)
		slot_getallattrs(sp);
	for (int c = 0; c < nc; c++)
	{
		st->dim_slot->tts_values[off + c] = sp != NULL ? sp->tts_values[c] : (Datum) 0;
		st->dim_slot->tts_isnull[off + c] = sp == NULL || sp->tts_isnull[c];
	}
}

static void
probe_dims(TwoState *st, TwoFold *fold, TwoHash **hashes, TupleTableSlot *cell, int d)
{
	TupleTableSlot *sp;
	bool		matched = false;
	int			kind;

	if (d == st->ndims)
	{
		sift_two_fold_pair(st, fold, cell, st->dim_slot);
		return;
	}
	check_stack_depth();
	kind = st->dim_kind[d];
	st->hash_cx->ecxt_outertuple = st->dim_slot;
	st->hash_cx->ecxt_innertuple = st->dim_slot;
	sift_two_hash_probe(hashes[d], cell);
	if (kind == TWO_DIM_SEMI)
	{
		if ((sp = sift_two_hash_next(hashes[d])) != NULL)
		{
			store_dim(st, d, sp);
			probe_dims(st, fold, hashes, cell, d + 1);
		}
		return;
	}
	if (kind == TWO_DIM_ANTI)
	{
		if (sift_two_hash_next(hashes[d]) == NULL)
		{
			store_dim(st, d, NULL);
			probe_dims(st, fold, hashes, cell, d + 1);
		}
		return;
	}
	while ((sp = sift_two_hash_next(hashes[d])) != NULL)
	{
		matched = true;
		store_dim(st, d, sp);
		probe_dims(st, fold, hashes, cell, d + 1);
	}
	if (!matched && kind == TWO_DIM_LEFT)
	{
		store_dim(st, d, NULL);
		probe_dims(st, fold, hashes, cell, d + 1);
	}
}

static void
fold_dim_arms(TwoState *st, TwoFold *fold, TwoHash **hashes)
{
	foreach_ptr(PlanState, arm, st->arms)
	{
		const bool	disjoint = bms_is_member(foreach_current_index(arm), st->disjoint_arms);
		TwoFold    *afold = disjoint
			? sift_two_fold_new(st->spec, st->inputs, st->fold_cx, st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor)
			: fold;

		ExecStoreAllNullTuple(st->dim_slot);
		for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
			probe_dims(st, afold, hashes, cell, 0);
		if (disjoint)
		{
			st->arm_groups[st->n_arm_groups++] = sift_two_fold_finish(afold);
			st->cells += sift_two_fold_cells(afold);
			st->disjoint_folds++;
		}
	}
}
/* every cell of the arms, and with outer dims every pair of a cell and matched dim rows; the hashes and their spill files go whichever way the fold ends */
void
sift_two_fold_arms(TwoState *st, TwoFold *fold)
{
	TwoHash   **hashes;
	TupleTableSlot *volatile none = NULL;

	if (st->ndims == 0)
	{
		foreach_ptr(PlanState, arm, st->arms)
			for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
				sift_two_fold_pair(st, fold, cell, NULL);
		return;
	}
	if (st->ndims == 1 && (st->dim_kind[0] == TWO_DIM_INNER || st->dim_kind[0] == TWO_DIM_SPINE_LEFT))
	{
		TwoHash    *hash = sift_two_hash_new(linitial(st->dims), linitial(st->css.custom_ps), st->hash_cx, st->gcx, true);

		PG_TRY();
		{
			sift_two_fold_hashed(st, fold, hash);
		}
		PG_FINALLY();
		{
			sift_two_hash_close(hash);
		}
		PG_END_TRY();
		return;
	}
	hashes = palloc0_array(TwoHash *, st->ndims);
	PG_TRY();
	{
		for (int d = 0; d < st->ndims; d++)
			hashes[d] = sift_two_hash_new(list_nth(st->dims, d), list_nth(st->css.custom_ps, d), st->hash_cx, st->gcx, false);
		fold_dim_arms(st, fold, hashes);
		if (sift_two_hash_left(hashes[0]))
		{
			TupleTableSlot *sp;

			none = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(ExecGetResultType(linitial(st->arms)), &TTSOpsVirtual));
			ExecStoreAllNullTuple(st->dim_slot);
			while ((sp = sift_two_hash_unmatched(hashes[0])) != NULL)
			{
				store_dim(st, 0, sp);
				probe_dims(st, fold, hashes, none, 1);
			}
		}
	}
	PG_FINALLY();
	{
		if (none != NULL)
			ExecDropSingleTupleTableSlot(none);
		for (int d = 0; d < st->ndims; d++)
			if (hashes[d] != NULL)
				sift_two_hash_close(hashes[d]);
	}
	PG_END_TRY();
}

static void
two_add_group_stats(const SiftAggGroup *g, SiftAggExplainStats *ex, bool sum_peak)
{
	uint64		puts = 0,
				bytes = 0;
	uint64		peak;

	if (g == NULL)
		return;
	sift_agg_group_spill_stats(g, &puts, &bytes);
	ex->spill_count += puts;
	ex->spill_bytes += bytes;
	ex->spill_partitions += sift_agg_group_spill_parts(g);
	peak = sift_agg_group_bytes(g);
	ex->peak_mem_bytes = sum_peak ? ex->peak_mem_bytes + peak : Max(ex->peak_mem_bytes, peak);
	ex->budget_mem_bytes = Max(ex->budget_mem_bytes, sift_agg_group_budget(g));
}

static const SiftAggState *
two_arm_agg_state(PlanState *arm)
{
	PlanState  *p = arm;
	CustomScanState *css;

	while (p != NULL)
	{
		if (IsA(p, SubqueryScanState))
			p = ((SubqueryScanState *) p)->subplan;
		else if (IsA(p, LimitState) || IsA(p, SortState) || IsA(p, IncrementalSortState))
			p = outerPlanState(p);
		else
			break;
	}
	if (p == NULL || !IsA(p, CustomScanState))
		return NULL;
	css = (CustomScanState *) p;
	if (css->methods == NULL || css->methods->CustomName == NULL ||
		strcmp(css->methods->CustomName, "Sift Aggregate") != 0)
		return NULL;
	return (const SiftAggState *) css;
}

static bool
same_explain_route(const SiftAggScopeRoute *a, Oid a_rel, const SiftAggScopeRoute *b, Oid b_rel, bool analyze)
{
	const Oid	a_oid = OidIsValid(a->summary_oid) ? a->summary_oid : a_rel;
	const Oid	b_oid = OidIsValid(b->summary_oid) ? b->summary_oid : b_rel;

	if (a_oid != b_oid || a->ord != b->ord || a->once != b->once)
		return false;
	if (!analyze)
		return true;
	return (a->router != NULL) == (b->router != NULL) && a->kept == b->kept && a->total == b->total;
}

void
sift_two_explain_routes(const TwoState *st, ExplainState *es)
{
	const SiftAggScopeRoute *routes[16];
	Oid			relids[16];
	int			nroutes = 0;

	foreach_ptr(PlanState, arm, st->arms)
	{
		const SiftAggState *ist = two_arm_agg_state(arm);
		const SiftAggScopeRoute *r;
		bool		dup = false;

		if (ist == NULL || ist->spec == NULL || ist->spec->route == NULL)
			continue;
		r = ist->spec->route;
		if (r->keys == NULL && (!es->analyze || r->router == NULL))
			continue;
		for (int i = 0; i < nroutes; i++)
			if (same_explain_route(routes[i], relids[i], r, ist->spec->relid, es->analyze))
			{
				dup = true;
				break;
			}
		if (!dup && nroutes < (int) lengthof(routes))
		{
			routes[nroutes] = r;
			relids[nroutes] = ist->spec->relid;
			nroutes++;
		}
	}
	if (nroutes == 0)
		return;
	if (es->analyze && routes[0]->router == NULL)
		for (int i = 1; i < nroutes; i++)
			if (routes[i]->router != NULL)
			{
				const SiftAggScopeRoute *tr = routes[0];
				Oid			to = relids[0];

				routes[0] = routes[i];
				relids[0] = relids[i];
				routes[i] = tr;
				relids[i] = to;
				break;
			}
	sift_agg_scope_route_explain(routes[0], relids[0], es);
	if (nroutes > 1)
	{
		ExplainOpenGroup("Scope Routes", "Scope Routes", false, es);
		for (int i = 0; i < nroutes; i++)
		{
			ExplainOpenGroup("Route", NULL, true, es);
			sift_agg_scope_route_explain(routes[i], relids[i], es);
			ExplainCloseGroup("Route", NULL, true, es);
		}
		ExplainCloseGroup("Scope Routes", "Scope Routes", false, es);
	}
}

void
sift_two_explain_arms(const TwoState *st, ExplainState *es)
{
	SiftAggExplainStats ex = {0};
	uint32		star_passes = 0;

	two_add_group_stats(st->group, &ex, true);
	for (int i = 0; i < st->n_arm_groups; i++)
		two_add_group_stats(st->arm_groups[i], &ex, true);
	ex.spill_count += st->inner_spill_count;
	ex.spill_bytes += st->inner_spill_bytes;
	ex.spill_partitions += st->inner_spill_parts;
	ex.peak_mem_bytes = Max(ex.peak_mem_bytes, st->inner_peak_bytes);
	ex.budget_mem_bytes = Max(ex.budget_mem_bytes, st->inner_budget_bytes);
	foreach_ptr(PlanState, arm, st->arms)
	{
		const SiftAggState *ist = two_arm_agg_state(arm);

		if (ist == NULL)
			continue;
		ex.grans_scanned += ist->stats.grans;
		ex.grans_threaded += ist->stats.grans_threaded;
		ex.grans_replayed += ist->stats.grans_replayed;
		ex.grans_pruned_zone += ist->stats.grans_pruned_zone;
		ex.grans_pruned_skip += ist->stats.grans_pruned_skip;
		ex.grans_pruned_dict += ist->stats.grans_pruned_dict;
		ex.grans_pruned_search += ist->stats.grans_pruned_search;
		ex.grans_pruned_router += ist->stats.grans_pruned_router;
		ex.grans_preagg += ist->stats.grans_preagg;
		ex.grans_preagg_delta += ist->stats.grans_preagg_delta;
		ex.grans_preagg_super += ist->stats.grans_preagg_super;
		ex.grans_preagg_net += ist->stats.grans_preagg_net;
		ex.grans_except_read += ist->stats.grans_except_read;
		ex.grans_reread += ist->stats.grans_reread;
		ex.sparse_decodes += ist->stats.sparse_decodes;
		star_passes = Max(star_passes, ist->star_passes);
		two_add_group_stats(ist->group, &ex, false);
	}
	if (es->format == EXPLAIN_FORMAT_TEXT)
	{
		if (star_passes > 1)
			ExplainPropertyInteger("Lookup Passes", NULL, star_passes, es);
		if (ex.spill_count > 0 || es->verbose)
		{
			StringInfoData buf;

			initStringInfo(&buf);
			appendStringInfo(&buf, "peak %.1f MB of %.1f MB, " UINT64_FORMAT " %s (%.1f MB)",
							 (double) ex.peak_mem_bytes / (1024 * 1024),
							 (double) ex.budget_mem_bytes / (1024 * 1024),
							 ex.spill_count, ex.spill_count == 1 ? "spill" : "spills",
							 (double) ex.spill_bytes / (1024 * 1024));
			if (ex.spill_partitions > 0)
				appendStringInfo(&buf, ", " UINT64_FORMAT " %s", ex.spill_partitions,
								 ex.spill_partitions == 1 ? "partition" : "partitions");
			ExplainPropertyText("I/O and Memory", buf.data, es);
			pfree(buf.data);
		}
		return;
	}
	if (ex.grans_scanned + ex.grans_pruned_zone + ex.grans_pruned_skip + ex.grans_pruned_search +
		ex.grans_pruned_dict + ex.grans_pruned_router + ex.grans_preagg + ex.spill_count + ex.peak_mem_bytes + ex.budget_mem_bytes > 0)
		sift_agg_explain(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0);
}

static bool
scan_keys_equal(const ScanKeyData *a, int na, const ScanKeyData *b, int nb)
{
	if (na != nb)
		return false;
	for (int i = 0; i < na; i++)
	{
		if (a[i].sk_flags != b[i].sk_flags || a[i].sk_attno != b[i].sk_attno ||
			a[i].sk_strategy != b[i].sk_strategy || a[i].sk_subtype != b[i].sk_subtype ||
			a[i].sk_collation != b[i].sk_collation || a[i].sk_func.fn_oid != b[i].sk_func.fn_oid)
			return false;
		if (a[i].sk_flags & SK_ISNULL)
			continue;
		if (a[i].sk_flags & SK_SEARCHARRAY)
		{
			if (!datumIsEqual(a[i].sk_argument, b[i].sk_argument, false, -1))
				return false;
		}
		else if (OidIsValid(a[i].sk_subtype))
		{
			int16		typlen;
			bool		typbyval;

			get_typlenbyval(a[i].sk_subtype, &typlen, &typbyval);
			if (!datumIsEqual(a[i].sk_argument, b[i].sk_argument, typbyval, typlen))
				return false;
		}
		else if (a[i].sk_argument != b[i].sk_argument)
			return false;
	}
	return true;
}

static bool
same_plan_expr(const Node *a, Index ra, const Node *b, Index rb)
{
	Node	   *mapped;

	if (a == b)
		return true;
	if (a == NULL || b == NULL)
		return false;
	if (ra == rb)
		return equal(a, b);
	mapped = copyObject(unconstify(Node *, a));
	ChangeVarNodes(mapped, ra, rb, 0);
	return equal(mapped, b);
}

static bool
same_scan_base(EState *estate, const Scan *sa, const Scan *sb, bool check_qual)
{
	if (rt_fetch(sa->scanrelid, estate->es_range_table)->relid !=
		rt_fetch(sb->scanrelid, estate->es_range_table)->relid)
		return false;
	return !check_qual ||
		same_plan_expr((const Node *) sa->plan.qual, sa->scanrelid,
					   (const Node *) sb->plan.qual, sb->scanrelid);
}

static bool
same_star_dim_plan(EState *estate, const Plan *a, const Plan *b)
{
	if (a == b)
		return true;
	if (a == NULL || b == NULL || nodeTag(a) != nodeTag(b))
		return false;
	switch (nodeTag(a))
	{
		case T_CteScan:
			return ((const CteScan *) a)->ctePlanId == ((const CteScan *) b)->ctePlanId &&
				same_plan_expr((const Node *) a->qual, ((const Scan *) a)->scanrelid,
							   (const Node *) b->qual, ((const Scan *) b)->scanrelid);
		case T_SeqScan:
			return same_scan_base(estate, (const Scan *) a, (const Scan *) b, true);
		case T_IndexScan:
			return ((const IndexScan *) a)->indexid == ((const IndexScan *) b)->indexid &&
				same_scan_base(estate, (const Scan *) a, (const Scan *) b, true) &&
				same_plan_expr((const Node *) ((const IndexScan *) a)->indexqual, ((const Scan *) a)->scanrelid,
							   (const Node *) ((const IndexScan *) b)->indexqual, ((const Scan *) b)->scanrelid);
		case T_IndexOnlyScan:
			return ((const IndexOnlyScan *) a)->indexid == ((const IndexOnlyScan *) b)->indexid &&
				same_scan_base(estate, (const Scan *) a, (const Scan *) b, true) &&
				same_plan_expr((const Node *) ((const IndexOnlyScan *) a)->indexqual, ((const Scan *) a)->scanrelid,
							   (const Node *) ((const IndexOnlyScan *) b)->indexqual, ((const Scan *) b)->scanrelid);
		case T_BitmapHeapScan:
			return same_scan_base(estate, (const Scan *) a, (const Scan *) b, true) &&
				same_plan_expr((const Node *) ((const BitmapHeapScan *) a)->bitmapqualorig, ((const Scan *) a)->scanrelid,
							   (const Node *) ((const BitmapHeapScan *) b)->bitmapqualorig, ((const Scan *) b)->scanrelid) &&
				same_star_dim_plan(estate, a->lefttree, b->lefttree);
		case T_BitmapIndexScan:
			return ((const BitmapIndexScan *) a)->indexid == ((const BitmapIndexScan *) b)->indexid &&
				same_scan_base(estate, (const Scan *) a, (const Scan *) b, false) &&
				same_plan_expr((const Node *) ((const BitmapIndexScan *) a)->indexqual, ((const Scan *) a)->scanrelid,
							   (const Node *) ((const BitmapIndexScan *) b)->indexqual, ((const Scan *) b)->scanrelid);
		case T_SubqueryScan:
			return same_plan_expr((const Node *) a->qual, ((const Scan *) a)->scanrelid,
								  (const Node *) b->qual, ((const Scan *) b)->scanrelid) &&
				same_star_dim_plan(estate, ((const SubqueryScan *) a)->subplan, ((const SubqueryScan *) b)->subplan);
		case T_ValuesScan:
			return same_plan_expr((const Node *) ((const ValuesScan *) a)->values_lists, ((const Scan *) a)->scanrelid,
								  (const Node *) ((const ValuesScan *) b)->values_lists, ((const Scan *) b)->scanrelid) &&
				same_plan_expr((const Node *) a->qual, ((const Scan *) a)->scanrelid,
							   (const Node *) b->qual, ((const Scan *) b)->scanrelid);
		case T_Result:
			return a->qual == NIL && b->qual == NIL &&
				equal(((const Result *) a)->resconstantqual, ((const Result *) b)->resconstantqual) &&
				same_star_dim_plan(estate, a->lefttree, b->lefttree);
		case T_Agg:
		case T_Sort:
		case T_Unique:
		case T_Material:
		case T_Limit:
		case T_Hash:
			return a->qual == NIL && b->qual == NIL &&
				same_star_dim_plan(estate, a->lefttree, b->lefttree);
		case T_HashJoin:
		case T_NestLoop:
		case T_MergeJoin:
			return a->qual == NIL && b->qual == NIL &&
				same_star_dim_plan(estate, a->lefttree, b->lefttree) &&
				same_star_dim_plan(estate, a->righttree, b->righttree);
		case T_Append:
			{
				const Append *aa = (const Append *) a,
						   *ab = (const Append *) b;

				if (a->qual != NIL || b->qual != NIL ||
					list_length(aa->appendplans) != list_length(ab->appendplans))
					return false;
				for (int i = 0; i < list_length(aa->appendplans); i++)
					if (!same_star_dim_plan(estate, list_nth(aa->appendplans, i), list_nth(ab->appendplans, i)))
						return false;
				return true;
			}
		default:
			return false;
	}
}

static bool
ext_preserves_any_dim(const SiftAggExt *x)
{
	for (int d = 0; d < x->ndims; d++)
		if (sift_star_preserves_dim(x->dim[d].mode))
			return true;
	return false;
}

static bool
star_filter_dims_compatible(const SiftAggState *a, const SiftAggState *b)
{
	const SiftAggExt *x = a->spec->ext,
			   *y = b->spec->ext;
	const List *pa = ((const CustomScan *) a->css.ss.ps.plan)->custom_plans;
	const List *pb = ((const CustomScan *) b->css.ss.ps.plan)->custom_plans;
	EState	   *estate = a->css.ss.ps.state;
	uint32		matched = 0;

	if (list_length(pa) < x->ndims || list_length(pb) < y->ndims ||
		ext_preserves_any_dim(x) || ext_preserves_any_dim(y))
		return false;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		bool		found = false;

		if (sift_star_keeps_fact(xd->mode))
			continue;
		if (x->on[d] != NIL)
			return false;
		for (int j = 0; j < y->ndims; j++)
		{
			const SiftAggXDim *yd = &y->dim[j];
			bool		same = true;

			if (((matched >> j) & 1) || yd->mode != xd->mode || yd->nkeys != xd->nkeys ||
				yd->null_safe != xd->null_safe || y->on[j] != NIL ||
				!same_star_dim_plan(estate, list_nth(pa, d), list_nth(pb, j)))
				continue;
			for (int k = 0; k < xd->nkeys; k++)
				if (xd->kx[k] != 0 || yd->kx[k] != 0 ||
					xd->fsrc[k] != SAGG_SRC_ATTR || yd->fsrc[k] != SAGG_SRC_ATTR ||
					xd->fatt[k] != yd->fatt[k] || xd->ftype[k] != yd->ftype[k])
				{
					same = false;
					break;
				}
			if (same)
			{
				matched |= UINT32_C(1) << j;
				found = true;
				break;
			}
		}
		if (!found)
			return false;
	}
	for (int j = 0; j < y->ndims; j++)
		if (!sift_star_keeps_fact(y->dim[j].mode) && !((matched >> j) & 1))
			return false;
	return true;
}

static bool
arms_scan_compatible(const SiftAggState *a, const SiftAggState *b)
{
	const SiftAggScanSrc *sa,
			   *sb;

	if (a->nsources != 1 || b->nsources != 1 ||
		(a->star == NULL) != (b->star == NULL) ||
		a->spec->marker != NULL || b->spec->marker != NULL ||
		(a->spec->route == NULL) != (b->spec->route == NULL))
		return false;
	if (a->star != NULL && !star_filter_dims_compatible(a, b))
		return false;
	const bool	star_route = a->spec->route != NULL && a->spec->route->keys == NULL;

	if (a->spec->route != NULL &&
		((a->spec->route->keys == NULL) != (b->spec->route->keys == NULL) ||
		 a->spec->route->summary_oid != b->spec->route->summary_oid ||
		 a->spec->route->ord != b->spec->route->ord ||
		 a->spec->route->once != b->spec->route->once ||
		 (a->spec->route->keys != NULL
		  ? !equal(a->spec->route->keys, b->spec->route->keys)
		  : a->star == NULL)))
		return false;
	sa = &a->sources[0];
	sb = &b->sources[0];
	return sa->ops != NULL && sa->ops->jsonb != NULL && sa->ops->jsonb->unnest_two_level_multi != NULL &&
		(star_route || (sa->router == NULL) == (sb->router == NULL)) && sa->spec->ext != NULL && sb->spec->ext != NULL &&
		(sa->index ? RelationGetRelid(sa->index) : InvalidOid) == (sb->index ? RelationGetRelid(sb->index) : InvalidOid) &&
		RelationGetRelid(sa->heap) == RelationGetRelid(sb->heap) &&
		sa->spec->ext->elem.group_leaf == sb->spec->ext->elem.group_leaf && sa->spec->ext->elem.fn == sb->spec->ext->elem.fn &&
		equal(sa->spec->fact_quals, sb->spec->fact_quals) && equal(sa->spec->ext->where, sb->spec->ext->where) &&
		equal(sa->spec->vqual, sb->spec->vqual) && scan_keys_equal(sa->keys, sa->nkeys, sb->keys, sb->nkeys);
}

int
sift_two_partition_cohorts(const int *order, int nord, int narms, const Bitmapset *eligible,
						   CustomScanState **csss, struct SiftAggState **ists,
						   bool has_pair, int pair_a0, int pair_a1,
						   int *cohort_of, int *cohort_sz)
{
	int		   *cohort_rep = palloc_array(int, narms);
	int			ncohorts = 0;

	for (int i = 0; i < narms; i++)
	{
		cohort_of[i] = -1;
		cohort_sz[i] = 0;
	}
	for (int oi = 0; oi < nord; oi++)
	{
		const int	a = order[oi];
		SiftAggScanSrc *src;
		int			found = -1;

		if (!bms_is_member(a, eligible) || ists[a]->nsources != 1)
			continue;
		src = &ists[a]->sources[0];
		if (src->ops->jsonb->unnest_two_level_multi == NULL)
			continue;
		if (src->nrt > 0)
			ExecIndexEvalRuntimeKeys(csss[a]->ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
		for (int c = 0; c < ncohorts; c++)
			if (arms_scan_compatible(ists[cohort_rep[c]], ists[a]) &&
				(!has_pair || a != pair_a1 || cohort_of[pair_a0] == c))
			{
				found = c;
				break;
			}
		if (found >= 0)
		{
			cohort_of[a] = found;
			cohort_sz[found]++;
		}
		else if (!has_pair || a != pair_a1)
		{
			cohort_rep[ncohorts] = a;
			cohort_of[a] = ncohorts;
			cohort_sz[ncohorts++] = 1;
		}
	}
	pfree(cohort_rep);
	return ncohorts;
}
