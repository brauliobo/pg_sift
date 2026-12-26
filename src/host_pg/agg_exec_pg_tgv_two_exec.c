/*
 * host_pg/agg_exec_pg_tgv_two_exec.c - thin PG C-API leaf primitives & CustomScan
 * tables for Wave-32 Slice 4 Two-Level Aggregate.
 */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include "utils/tuplesort.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeIndexscan.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/planmain.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/gen/gen.h"
#include "agg/ht/generic.h"
#include "agg/join/join.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/rescan.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/two/exec_int.h"
#include "agg/two/plan_int.h"
#include "agg/two/two.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/jsonb.h"
#include "core/compat.h"
#include "core/cpu.h"
#include "core/memtrack.h"
#include "host_pg/ffi_pg.h"

typedef struct TgvIo
{
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		f[2];
	bool		b[6];
} TgvIo;



typedef struct TgvPairElemMap
{
	int			ncols, map[SIFT_AGG_XELEM_COLS];
	bool		ok;
} TgvPairElemMap;

extern void sift_tgv_two_plan_dispatch(uint32 op, int s, TgvIo *io);
extern TupleTableSlot *sift_tgv_two_exec(CustomScanState *node);
extern void sift_tgv_two_end(CustomScanState *node);
extern void sift_tgv_two_rescan(CustomScanState *node);
extern void sift_tgv_two_explain(CustomScanState *node, List *ancestors, ExplainState *es);
extern void sift_tgv_two_shutdown(CustomScanState *node);
extern void *sift_tgv_two_state_tail(void *st);

void *
sift_tgv_two_state_tail(void *st)
{
	return (void *) &((TwoState *) st)->spec;
}


extern void *sift_tgv_two_state_tail(void *st);
extern SiftStatus sift_tgv_two_op(uint32 op, TgvIo *io, SiftErrBuf *err);
extern Plan *sift_tgv_two_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);
extern void sift_tgv_two_begin(CustomScanState *node, EState *estate, int eflags);
extern TupleTableSlot *sift_tgv_two_next(ScanState *ss);
static const SiftAggState *
tgv_arm_agg_st(PlanState *p)
{
	while (p)
		if (IsA(p, SubqueryScanState))
			p = ((SubqueryScanState *) p)->subplan;
		else if (IsA(p, LimitState) || IsA(p, SortState) || IsA(p, IncrementalSortState))
			p = outerPlanState(p);
		else
			break;
	return p && IsA(p, CustomScanState) && ((CustomScanState *) p)->methods && ((CustomScanState *) p)->methods->CustomName &&
		!strcmp(((CustomScanState *) p)->methods->CustomName, "Sift Aggregate") ? (const SiftAggState *) p : NULL;
}

static bool
tgv_same_pe(const Node *a, Index ra, const Node *b, Index rb)
{
	Node	   *m;

	if (a == b)
		return true;
	if (!a || !b)
		return false;
	if (ra == rb)
		return equal(a, b);
	m = copyObject(unconstify(Node *, a));
	ChangeVarNodes(m, ra, rb, 0);
	return equal(m, b);
}

static bool
tgv_same_dim_plan(EState *es, const Plan *a, const Plan *b)
{
	if (a == b)
		return true;
	if (!a || !b || nodeTag(a) != nodeTag(b))
		return false;
	if (IsA(a, CteScan))
		return ((const CteScan *) a)->ctePlanId == ((const CteScan *) b)->ctePlanId && tgv_same_pe((const Node *) a->qual, ((const Scan *) a)->scanrelid, (const Node *) b->qual, ((const Scan *) b)->scanrelid);
	if (IsA(a, SeqScan) || IsA(a, IndexScan) || IsA(a, IndexOnlyScan) || IsA(a, BitmapHeapScan) || IsA(a, BitmapIndexScan))
	{
		const Scan *sa = (const Scan *) a, *sb = (const Scan *) b;

		if (rt_fetch(sa->scanrelid, es->es_range_table)->relid != rt_fetch(sb->scanrelid, es->es_range_table)->relid)
			return false;
		if (!IsA(a, BitmapIndexScan) && !tgv_same_pe((const Node *) a->qual, sa->scanrelid, (const Node *) b->qual, sb->scanrelid))
			return false;
		if (IsA(a, IndexScan))
			return ((const IndexScan *) a)->indexid == ((const IndexScan *) b)->indexid && tgv_same_pe((const Node *) ((const IndexScan *) a)->indexqual, sa->scanrelid, (const Node *) ((const IndexScan *) b)->indexqual, sb->scanrelid);
		if (IsA(a, IndexOnlyScan))
			return ((const IndexOnlyScan *) a)->indexid == ((const IndexOnlyScan *) b)->indexid && tgv_same_pe((const Node *) ((const IndexOnlyScan *) a)->indexqual, sa->scanrelid, (const Node *) ((const IndexOnlyScan *) b)->indexqual, sb->scanrelid);
		if (IsA(a, BitmapHeapScan))
			return tgv_same_pe((const Node *) ((const BitmapHeapScan *) a)->bitmapqualorig, sa->scanrelid, (const Node *) ((const BitmapHeapScan *) b)->bitmapqualorig, sb->scanrelid) && tgv_same_dim_plan(es, a->lefttree, b->lefttree);
		if (IsA(a, BitmapIndexScan))
			return ((const BitmapIndexScan *) a)->indexid == ((const BitmapIndexScan *) b)->indexid && tgv_same_pe((const Node *) ((const BitmapIndexScan *) a)->indexqual, sa->scanrelid, (const Node *) ((const BitmapIndexScan *) b)->indexqual, sb->scanrelid);
		return true;
	}
	if (IsA(a, SubqueryScan))
		return tgv_same_pe((const Node *) a->qual, ((const Scan *) a)->scanrelid, (const Node *) b->qual, ((const Scan *) b)->scanrelid) && tgv_same_dim_plan(es, ((const SubqueryScan *) a)->subplan, ((const SubqueryScan *) b)->subplan);
	if (IsA(a, ValuesScan))
		return tgv_same_pe((const Node *) ((const ValuesScan *) a)->values_lists, ((const Scan *) a)->scanrelid, (const Node *) ((const ValuesScan *) b)->values_lists, ((const Scan *) b)->scanrelid) && tgv_same_pe((const Node *) a->qual, ((const Scan *) a)->scanrelid, (const Node *) b->qual, ((const Scan *) b)->scanrelid);
	if (IsA(a, Result))
		return !a->qual && !b->qual && equal(((const Result *) a)->resconstantqual, ((const Result *) b)->resconstantqual) && tgv_same_dim_plan(es, a->lefttree, b->lefttree);
	if (IsA(a, Agg) || IsA(a, Sort) || IsA(a, Unique) || IsA(a, Material) || IsA(a, Limit) || IsA(a, Hash))
		return !a->qual && !b->qual && tgv_same_dim_plan(es, a->lefttree, b->lefttree);
	if (IsA(a, HashJoin) || IsA(a, NestLoop) || IsA(a, MergeJoin))
		return !a->qual && !b->qual && tgv_same_dim_plan(es, a->lefttree, b->lefttree) && tgv_same_dim_plan(es, a->righttree, b->righttree);
	if (IsA(a, Append))
	{
		const Append *aa = (const Append *) a, *ab = (const Append *) b;

		if (a->qual || b->qual || list_length(aa->appendplans) != list_length(ab->appendplans))
			return false;
		for (int i = 0; i < list_length(aa->appendplans); i++)
			if (!tgv_same_dim_plan(es, list_nth(aa->appendplans, i), list_nth(ab->appendplans, i)))
				return false;
		return true;
	}
	return false;
}

static Node *
tgv_remap_elem_m(Node *n, TgvPairElemMap *m)
{
	if (!n)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) copyObject(n);

		if (v->varno == INDEX_VAR && v->varattno >= SIFT_AGG_ELEM_VATT && v->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS)
		{
			const int	c = v->varattno - SIFT_AGG_ELEM_VATT;

			if (c < 0 || c >= m->ncols || m->map[c] < 0)
			{
				m->ok = false;
				return (Node *) v;
			}
			v->varattno = (AttrNumber) (SIFT_AGG_ELEM_VATT + m->map[c]);
		}
		return (Node *) v;
	}
	return expression_tree_mutator(n, tgv_remap_elem_m, m);
}

static bool
tgv_pair_key_eq(const SiftAggSpec *s0, const SiftAggSpec *s1, const SiftTwoExtPlan *p0, const SiftTwoExtPlan *p1, const SiftTwoKeyPlan *k0, const SiftTwoKeyPlan *k1, const TgvPairElemMap *m)
{
	if (k0->kind != k1->kind)
		return false;
	if (k0->kind == STWO_KEY_CONST)
		return equal(p0->consts[k0->idx], p1->consts[k1->idx]);
	if (k0->kind == STWO_KEY_ELEM)
		return k0->idx >= 0 && k0->idx < m->ncols && m->map[k0->idx] == k1->idx;
	if (k0->kind == STWO_KEY_ATTR)
		return k0->idx >= 0 && k0->idx < s0->nkeys && k1->idx >= 0 && k1->idx < s1->nkeys && s0->key[k0->idx].src == s1->key[k1->idx].src && s0->key[k0->idx].attno == s1->key[k1->idx].attno;
	if (k0->kind == STWO_KEY_JEXPR)
		return k0->idx < list_length(s0->ext->jexpr) && k1->idx < list_length(s1->ext->jexpr) && equal(list_nth(s0->ext->jexpr, k0->idx), list_nth(s1->ext->jexpr, k1->idx));
	return k0->idx == k1->idx && k0->dim == k1->dim && k0->pay == k1->pay;
}

static bool
tgv_two_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static void
tgv_run_preagg_arm_c(TgvIo *io)
{
	TwoState   *st_p = (TwoState *) io->p[0];
	EState	   *es = (EState *) io->p[1];
	SubqueryScanState *sub = (SubqueryScanState *) io->p[2];
	CustomScanState *css = (CustomScanState *) io->p[3];
	SiftAggState *ist = (SiftAggState *) io->p[4];
	const SiftAggSpec *os = (const SiftAggSpec *) io->p[5];
	const SiftTwoExtPlan *pl = (const SiftTwoExtPlan *) (uintptr_t) io->u[0];
	TwoHash    *hash = (TwoHash *) (uintptr_t) io->u[1];
	TwoFold    *fold = (TwoFold *) (uintptr_t) io->u[2];
	const uint64 gr0 = ist->stats.grans_preagg;

	io->b[1] = true;
	for (int k = 0; k < ist->nsources; k++)
	{
		SiftAggScanSrc *src = &ist->sources[k];
		MemoryContext icx = sift_mem_allocset_create(st_p->gcx, "sift agg two inner fallback"), old = MemoryContextSwitchTo(icx);
		SiftAggGroup *volatile ig = sift_agg_group_new(src->spec, icx, css->ss.ss_ScanTupleSlot->tts_tupleDescriptor);
		bool		uf = false;
		ScanKey		keys = src->keys;
		int			nk = src->nkeys;
		volatile bool bi = false;
		ErrorData *volatile raised = NULL;

		SIFT_PG_TRY_QUIET();
		{
			if (src->nrt > 0)
				ExecIndexEvalRuntimeKeys(css->ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
			if (ist->star && src->index)
				keys = sift_agg_star_scan_keys(ist->star, src->index, src->keys, 0, src->ops->zone->in_keys_max, &nk);
			if (!src->ops->jsonb->unnest_two_level(os, sift_two_fold_group(fold), &pl->base, src->spec, ig, src->heap, src->index, keys, nk, es->es_snapshot, src->router, &ist->stats, ist->star, &uf))
			{
				if (io->b[0] && k == 0 && ist->stats.grans_preagg == gr0 && !uf)
				{
					if (!st_p->fallback_reason)
						st_p->fallback_reason = "single-arm preagg bailed before any granule";
					bi = true;
				}
				else
				{
					if (!st_p->fallback_reason)
						st_p->fallback_reason = "single-arm preagg fell back to raw";
					sift_two_run_raw(ist, src, ig, keys, nk, es->es_snapshot);
					uf = true;
				}
			}
			if (uf)
				sift_two_drain_inner_group(st_p, sub, css, ig, hash, fold);
		}
		SIFT_PG_CATCH_QUIET();
		{
			MemoryContextSwitchTo(old);
			raised = CopyErrorData();
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
		MemoryContextSwitchTo(old);
		sift_two_note_inner_group(st_p, ig);
		sift_agg_group_free(ig);
		MemoryContextDelete(icx);
		if (raised)
			sift_error_rethrow(raised);
		if (bi)
		{
			io->b[1] = false;
			break;
		}
	}
	if (io->b[1])
	{
		sift_agg_fuse_detach(&ist->arm);
		st_p->preagg_grans += ist->stats.grans_preagg - gr0;
		st_p->stored_preagg_arms += ist->stats.derived_preagg_used;
	}
}

static void
tgv_two_exec_dispatch(uint32 op, int s, TgvIo *io)
{
	switch ((op << 6) | (uint32) s)
	{
		case (6 << 6) | 0:
			{
				ExprContext *ec = (ExprContext *) io->p[1];
				ResetExprContext(ec);
				ec->ecxt_scantuple = (TupleTableSlot *) io->p[2];
				ec->ecxt_outertuple = (TupleTableSlot *) io->p[3];
				io->b[0] = ExecQual((ExprState *) io->p[0], ec);
			}
			return;
		case (6 << 6) | 1:
			sift_two_fold_cell((TwoFold *) io->p[0], (TupleTableSlot *) io->p[1], (TupleTableSlot *) io->p[2]);
			return;
		case (6 << 6) | 2:
			io->p[1] = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(ExecGetResultType((PlanState *) io->p[0]), &TTSOpsVirtual));
			return;
		case (6 << 6) | 3:
			ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[0]);
			return;
		case (6 << 6) | 4:
			io->p[1] = ExecProcNode((PlanState *) io->p[0]);
			io->b[0] = !TupIsNull((TupleTableSlot *) io->p[1]);
			return;
		case (6 << 6) | 5:
			sift_two_hash_put_cell((TwoHash *) io->p[0], (TupleTableSlot *) io->p[1]);
			return;
		case (6 << 6) | 6:
			sift_two_hash_join_spilled((TwoHash *) io->p[0], io->p[1] ? ExecGetResultType((PlanState *) io->p[1]) : NULL, (SiftTwoPairFn) io->p[2], io->p[3]);
			return;
		case (6 << 6) | 7:
			sift_two_hash_probe((TwoHash *) io->p[0], (TupleTableSlot *) io->p[1]);
			return;
		case (6 << 6) | 8:
			io->p[1] = sift_two_hash_next((TwoHash *) io->p[0]);
			return;
		case (6 << 6) | 9:
			{
				TupleTableSlot *ds = (TupleTableSlot *) io->p[0], *sp = (TupleTableSlot *) io->p[1];
				if (sp)
					slot_getallattrs(sp);
				for (int c = 0; c < (int) io->i[2]; c++)
				{
					ds->tts_values[(int) io->i[1] + c] = sp ? sp->tts_values[c] : (Datum) 0;
					ds->tts_isnull[(int) io->i[1] + c] = !sp || sp->tts_isnull[c];
				}
			}
			return;
		case (6 << 6) | 10:
			((ExprContext *) io->p[0])->ecxt_outertuple = ((ExprContext *) io->p[0])->ecxt_innertuple = (TupleTableSlot *) io->p[1];
			sift_two_hash_probe((TwoHash *) io->p[2], (TupleTableSlot *) io->p[3]);
			return;
		case (6 << 6) | 11:
			io->p[4] = sift_two_hash_new((List *) io->p[0], (PlanState *) io->p[1], (ExprContext *) io->p[2], (MemoryContext) io->p[3], io->b[0]);
			return;
		case (6 << 6) | 12:
			io->p[5] = sift_two_fold_new((const SiftAggSpec *) io->p[0], (List *) io->p[1], (ExprContext *) io->p[2], (MemoryContext) io->p[3], (TupleDesc) io->p[4]);
			return;
		case (6 << 6) | 13:
			ExecStoreAllNullTuple((TupleTableSlot *) io->p[0]);
			return;
		case (6 << 6) | 14:
			io->p[1] = sift_two_fold_finish((TwoFold *) io->p[0]);
			return;
		case (6 << 6) | 15:
			sift_agg_group_free((SiftAggGroup *) io->p[0]);
			return;
		case (6 << 6) | 16:
			sift_agg_group_finish((SiftAggGroup *) io->p[0]);
			return;
		case (6 << 6) | 17:
			{
				CustomScanState *css = (CustomScanState *) io->p[1];
				SubqueryScanState *sub = (SubqueryScanState *) io->p[2];
				TupleTableSlot *is = css->ss.ss_ScanTupleSlot;
				ExecClearTuple(is);
				io->b[0] = sift_agg_group_next((SiftAggGroup *) io->p[0], is->tts_values, is->tts_isnull);
				if (io->b[0])
				{
					TupleTableSlot *mid = ExecStoreVirtualTuple(is);
					if (css->ss.ps.ps_ProjInfo)
					{
						ResetExprContext(css->ss.ps.ps_ExprContext);
						css->ss.ps.ps_ExprContext->ecxt_scantuple = mid;
						mid = ExecProject(css->ss.ps.ps_ProjInfo);
					}
					if (sub && sub->ss.ps.ps_ProjInfo)
					{
						ResetExprContext(sub->ss.ps.ps_ExprContext);
						sub->ss.ps.ps_ExprContext->ecxt_scantuple = mid;
						mid = ExecProject(sub->ss.ps.ps_ProjInfo);
					}
					io->p[3] = mid;
				}
			}
			return;
		case (6 << 6) | 18:
			io->b[0] = sift_two_hash_unique_for_exprs((TwoHash *) io->p[0], (List *) io->p[1], (const Oid *) io->p[2]);
			return;
		case (6 << 6) | 19:
			tgv_run_preagg_arm_c(io);
			return;
		case (6 << 6) | 20:
			{
				SiftAggState **ists = (SiftAggState **) (uintptr_t) io->u[0];
				const int  *ord = (const int *) io->p[2];
				sift_two_run_preagg_cohorts((TwoState *) io->p[0], (EState *) io->p[1], ord, (int) io->i[1], (int) io->i[2], (const Bitmapset *) io->p[3], (SubqueryScanState **) io->p[4], (CustomScanState **) io->p[5], ists, (SiftTwoExtPlan *) (uintptr_t) io->u[1], io->b[0], (int) io->i[3], (int) io->i[4], (TwoHash *) (uintptr_t) io->u[2], (TwoFold **) (uintptr_t) io->u[3], (Bitmapset **) (uintptr_t) io->u[4], (Bitmapset **) (uintptr_t) io->u[5]);
				io->b[1] = ists[ord[0]]->star_preopened;
			}
			return;
		case (6 << 6) | 21:
			io->b[0] = !sift_two_fold_arm_projection_raises((PlanState *) io->p[2]) && sift_two_stream_can_add((List *) io->p[0], (List *) io->p[1], (PlanState *) io->p[2], (int) io->i[1], (MemoryContext) io->p[3]);
			return;
		case (6 << 6) | 22:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				SiftTwoExtPlan *pl = (SiftTwoExtPlan *) io->p[1];
				SiftAggSpec *os = sift_two_fold_outer_spec(st_p->spec, pl, io->b[0], st_p->gcx);
				pl->bail_no_cube = io->b[1];
				SIFT_OUT2(io->p + 3, os, sift_two_fold_new(os, st_p->inputs, st_p->fold_cx, st_p->gcx, (TupleDesc) io->p[2]));
			}
			return;
		case (6 << 6) | 23:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				SiftAggState *ist = (SiftAggState *) io->p[2];
				CustomScanState *css = (CustomScanState *) io->p[3];
				SiftAggScanSrc *src = ist->nsources == 1 ? &ist->sources[0] : NULL;
				bool		delta = false;
				io->b[0] = false;
				if (src && ist->spec->route && src->ops->jsonb->two_scope_level)
				{
					if (src->nrt > 0)
						ExecIndexEvalRuntimeKeys(css->ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
					if (src->ops->jsonb->two_scope_level((const SiftAggSpec *) io->p[4], (SiftAggGroup *) io->p[5], (const SiftTwoExtPlan *) (uintptr_t) io->u[0], src->spec, &css->ss.ps, src->heap, src->index, src->keys, src->nkeys, ((EState *) io->p[1])->es_snapshot, ist->star, (TwoHash *) (uintptr_t) io->u[1], ExecGetResultType((PlanState *) (uintptr_t) io->u[2]), &delta))
					{
						sift_agg_fuse_detach(&ist->arm);
						st_p->scope_served = true;
						st_p->scope_dirty |= delta;
						io->b[0] = true;
					}
				}
			}
			return;
		case (6 << 6) | 24:
			io->b[0] = sift_two_fold_arm_projection_raises((PlanState *) io->p[0]);
			return;
		case (6 << 6) | 25:
			sift_agg_fuse_detach(&((SiftAggState *) io->p[0])->arm);
			return;
		case (6 << 6) | 26:
			sift_two_fold_arm((TwoFold *) io->p[0], (PlanState *) io->p[1], (TwoHash *) io->p[2]);
			return;
		case (6 << 6) | 27:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				io->p[0] = !io->p[5]
					? sift_two_stream(st_p->spec, st_p->inputs, (List *) io->p[1], (List *) io->p[2], (List *) io->p[3], NULL, st_p->fold_cx, st_p->hash_cx, st_p->gcx, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, (TwoHash *) io->p[4], &st_p->streamed)
					: sift_two_stream_cov(st_p->spec, st_p->inputs, (List *) io->p[1], (List *) io->p[2], (List *) io->p[3], NULL, st_p->fold_cx, st_p->hash_cx, st_p->gcx, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, (TwoHash *) io->p[4], (TwoFold *) io->p[5], NULL, &st_p->streamed);
			}
			return;
		case (6 << 6) | 28:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				EState	   *es = (EState *) io->p[1];
				io->p[2] = MemoryContextSwitchTo(es->es_query_cxt);
				st_p->gcx = sift_mem_allocset_create(es->es_query_cxt, "sift agg two groups");
				st_p->arm_groups = MemoryContextAlloc(st_p->gcx, list_length(st_p->arms) * sizeof(*st_p->arm_groups));
			}
			return;
		case (6 << 6) | 29:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				io->p[1] = sift_two_stream(st_p->spec, st_p->inputs, st_p->arms, st_p->arm_id_attnos, st_p->ndims ? linitial(st_p->dims) : NIL, st_p->ndims ? linitial(st_p->css.custom_ps) : NULL, st_p->fold_cx, st_p->hash_cx, st_p->gcx, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, NULL, &st_p->streamed);
			}
			return;
		case (6 << 6) | 30:
			MemoryContextSwitchTo((MemoryContext) io->p[0]);
			return;
		case (6 << 6) | 31:
			ResetExprContext((ExprContext *) io->p[0]);
			return;
		case (7 << 6) | 0:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				TupleTableSlot *sl = st_p->css.ss.ss_ScanTupleSlot;
				st_p->sorted = tuplesort_begin_heap(sl->tts_tupleDescriptor, (int) io->i[1], (AttrNumber *) io->p[1], (Oid *) io->p[2], (Oid *) io->p[3], (bool *) io->p[4], work_mem, NULL, TUPLESORT_NONE);
				for (int i = 0; i < st_p->n_arm_groups; i++)
					for (ExecClearTuple(sl); sift_agg_group_next(st_p->arm_groups[i], sl->tts_values, sl->tts_isnull); ExecClearTuple(sl))
						tuplesort_puttupleslot(st_p->sorted, ExecStoreVirtualTuple(sl));
				for (ExecClearTuple(sl); sift_agg_group_next(st_p->group, sl->tts_values, sl->tts_isnull); ExecClearTuple(sl))
					tuplesort_puttupleslot(st_p->sorted, ExecStoreVirtualTuple(sl));
				tuplesort_performsort(st_p->sorted);
			}
			return;
		case (7 << 6) | 1:
			tuplesort_end((Tuplesortstate *) io->p[0]);
			return;
		case (9 << 6) | 0:
			{
				const SiftTwoExtPlan *p0 = &((const SiftTwoExtPlan *) io->p[0])[(int) io->i[1]], *p1 = &((const SiftTwoExtPlan *) io->p[0])[(int) io->i[2]];
				const int	k = (int) io->i[3];
				SIFT_OUT2(io->u, p0->keys[k].kind, p1->keys[k].kind);
				SIFT_OUT2(io->i + 4, p0->keys[k].idx, p1->keys[k].idx);
				SIFT_OUT2(io->b, p0->keys[k].kind == STWO_KEY_CONST && p0->consts[p0->keys[k].idx]->constisnull, p1->keys[k].kind == STWO_KEY_CONST && p1->consts[p1->keys[k].idx]->constisnull);
			}
			return;
		case (9 << 6) | 1:
			io->b[0] = tgv_same_dim_plan((EState *) io->p[0], list_nth((const List *) io->p[1], (int) io->i[1]), list_nth((const List *) io->p[2], (int) io->i[2]));
			return;
		case (9 << 6) | 2:
			{
				const SiftAggState *a = (const SiftAggState *) io->p[0], *b = (const SiftAggState *) io->p[1];
				const SiftAggScanSrc *sa = a->nsources == 1 ? &a->sources[0] : NULL, *sb = b->nsources == 1 ? &b->sources[0] : NULL;
				io->b[0] = sa && sb;
				if (io->b[0])
				{
					const SiftAggScopeRoute *ra = a->spec->route, *rb = b->spec->route;
					bool		sk_eq = sa->nkeys == sb->nkeys;
					for (int i = 0; sk_eq && i < sa->nkeys; i++)
					{
						const ScanKeyData *ka = &sa->keys[i], *kb = &sb->keys[i];
						if (ka->sk_flags != kb->sk_flags || ka->sk_attno != kb->sk_attno || ka->sk_strategy != kb->sk_strategy || ka->sk_subtype != kb->sk_subtype || ka->sk_collation != kb->sk_collation || ka->sk_func.fn_oid != kb->sk_func.fn_oid)
							sk_eq = false;
						else if (!(ka->sk_flags & SK_ISNULL))
						{
							if (ka->sk_flags & SK_SEARCHARRAY)
								sk_eq = datumIsEqual(ka->sk_argument, kb->sk_argument, false, -1);
							else if (OidIsValid(ka->sk_subtype))
							{
								int16		tl;
								bool		bv;
								get_typlenbyval(ka->sk_subtype, &tl, &bv);
								sk_eq = datumIsEqual(ka->sk_argument, kb->sk_argument, bv, tl);
							}
							else
								sk_eq = ka->sk_argument == kb->sk_argument;
						}
					}
					SIFT_OUT4(io->i + 1, a->nsources, b->nsources, sa->spec->ext ? sa->spec->ext->elem.group_leaf : -1, sb->spec->ext ? sb->spec->ext->elem.group_leaf : -1);
					io->i[5] = (int64) (uintptr_t) a->css.ss.ps.state;
					SIFT_OUT4(io->u, (a->star ? 1 : 0) | (b->star ? 2 : 0) | (a->spec->marker ? 4 : 0) | (b->spec->marker ? 8 : 0) | (ra ? 16 : 0) | (rb ? 32 : 0) | (ra && !ra->keys ? 64 : 0) | (rb && !rb->keys ? 128 : 0) | (ra && rb && sift_agg_scope_route_same(ra, rb) ? 256 : 0) | (ra && ra->next ? 512 : 0) | (rb && rb->next ? 1024 : 0) | (ra && ra->once ? 2048 : 0) | (rb && rb->once ? 4096 : 0) | (sa->ops && sa->ops->jsonb && sa->ops->jsonb->unnest_two_level_multi ? 8192 : 0) | (sa->router ? 16384 : 0) | (sb->router ? 32768 : 0) | (sa->spec->ext ? 65536 : 0) | (sb->spec->ext ? 131072 : 0),
							  (uint64) (ra ? (uint32) ra->summary_oid : 0) | ((uint64) (rb ? (uint32) rb->summary_oid : 0) << 32), (uint64) (ra ? ra->ord : 0) | ((uint64) (rb ? rb->ord : 0) << 32), (uint64) (sa->index ? (uint32) RelationGetRelid(sa->index) : 0) | ((uint64) (sb->index ? (uint32) RelationGetRelid(sb->index) : 0) << 32));
					SIFT_OUT2(io->u + 4, (uint64) (uint32) RelationGetRelid(sa->heap) | ((uint64) (uint32) RelationGetRelid(sb->heap) << 32), (uint64) (sa->spec->ext ? (uint32) sa->spec->ext->elem.fn : 0) | ((uint64) (sb->spec->ext ? (uint32) sb->spec->ext->elem.fn : 0) << 32));
					SIFT_OUT4(io->p + 2, a->spec->ext, b->spec->ext, ((const CustomScan *) a->css.ss.ps.plan)->custom_plans, ((const CustomScan *) b->css.ss.ps.plan)->custom_plans);
					io->b[1] = sk_eq && equal(sa->spec->fact_quals, sb->spec->fact_quals) && equal(sa->spec->ext->where, sb->spec->ext->where) && equal(sa->spec->vqual, sb->spec->vqual);
				}
			}
			return;
		case (9 << 6) | 3:
			{
				SiftAggState *ist = (SiftAggState *) io->p[1];
				io->b[0] = ist->nsources == 1 && ist->sources[0].ops->jsonb->unnest_two_level_multi;
				if (io->b[0] && ist->sources[0].nrt > 0)
					ExecIndexEvalRuntimeKeys(((CustomScanState *) io->p[0])->ss.ps.ps_ExprContext, ist->sources[0].rtkeys, ist->sources[0].nrt);
			}
			return;
		case (9 << 6) | 4:
			{
				const SiftTwoExtPlan *p0 = (const SiftTwoExtPlan *) io->p[2], *p1 = (const SiftTwoExtPlan *) io->p[3];
				uint64	   *m0 = (uint64 *) io->p[4], *m1 = (uint64 *) io->p[5];
				io->b[0] = p0->base.rewrite_dist_id && p0->base.rewrite_dist_id == p1->base.rewrite_dist_id;
				if (io->b[0])
				{
					const SiftAggExt *x0 = ((const SiftAggState *) io->p[0])->sources[0].spec->ext, *x1 = ((const SiftAggState *) io->p[1])->sources[0].spec->ext;
					SIFT_OUT3(io->u, p0->base.rewrite_dist_id, SIFT_U64_PTR(x0->elem.col_leaf), SIFT_U64_PTR(x1->elem.col_leaf));
					SIFT_OUT2(io->i + 1, x0->elem.ncols, x1->elem.ncols);
					SIFT_OUT4(m0, p0->mapped_elem_where_cols, p0->elem_where_cols, p0->elem_notnull_cols, p0->mapped_notnull_elem_mask);
					m0[4] = p0->mapped_null_elem_mask;
					SIFT_OUT4(m1, p1->mapped_elem_where_cols, p1->elem_where_cols, p1->elem_notnull_cols, p1->mapped_notnull_elem_mask);
					m1[4] = p1->mapped_null_elem_mask;
				}
			}
			return;
		case (9 << 6) | 5:
			{
				static int	meta_buf[13];
				const SiftAggSpec *os = (const SiftAggSpec *) io->p[0], *s0 = ((const SiftAggState *) io->p[1])->sources[0].spec, *s1 = ((const SiftAggState *) io->p[2])->sources[0].spec;
				const SiftTwoExtPlan *p0 = (const SiftTwoExtPlan *) io->p[3], *p1 = (const SiftTwoExtPlan *) io->p[4];
				TgvPairElemMap m = {.ncols = (int) io->i[1]};
				bool		ok;
				int			nsub = 0;
				memcpy(m.map, io->p[5], sizeof(m.map));
				ok = (!s0->ext->elem_where && !s1->ext->elem_where) || (io->b[0] ? equal(s0->ext->elem_where, s1->ext->elem_where) : ((m.ok = true), equal(tgv_remap_elem_m((Node *) s0->ext->elem_where, &m), s1->ext->elem_where) && m.ok));
				ok = ok && ((!p0->mapped_elem_quals && !p1->mapped_elem_quals) || (io->b[0] ? equal(p0->mapped_elem_quals, p1->mapped_elem_quals) : ((m.ok = true), equal(tgv_remap_elem_m((Node *) p0->mapped_elem_quals, &m), p1->mapped_elem_quals) && m.ok)));
				for (int k = 0; ok && k < os->nkeys; k++)
					if (p0->keys[k].kind == STWO_KEY_ELEM && p0->keys[k].idx == (int) io->i[2] && p1->keys[k].kind == STWO_KEY_CONST && p1->consts[p1->keys[k].idx]->constisnull)
						nsub++;
					else if (!tgv_pair_key_eq(s0, s1, p0, p1, &p0->keys[k], &p1->keys[k], &m))
						ok = false;
				ok = ok && nsub == 1;
				for (int k = 0; ok && k < p0->n_spine_keys; k++)
					ok = tgv_pair_key_eq(s0, s1, p0, p1, &p0->spine_keys[k], &p1->spine_keys[k], &m);
				io->b[1] = ok;
				if (ok)
				{
					int			tmp[13] = {p0->mapped_raw_leaf, p1->mapped_raw_leaf, p0->dead_left_dim, p1->dead_left_dim, p0->mapping_entity_dim, p1->mapping_entity_dim, p0->n_spine_keys, p1->n_spine_keys, p0->month_date_rcol, p1->month_date_rcol, p0->month_iv_pay, p1->month_iv_pay, (int) lengthof(p0->lookup_group_pay)};
					memcpy(meta_buf, tmp, sizeof(tmp));
					memcpy((void *) (uintptr_t) io->u[0], p0->lookup_group_pay, sizeof(p0->lookup_group_pay));
					memcpy((void *) (uintptr_t) io->u[1], p1->lookup_group_pay, sizeof(p1->lookup_group_pay));
					io->p[0] = meta_buf;
					SIFT_OUT4(io->u + 2, (uint64) p0->lookup_dims | ((uint64) p1->lookup_dims << 32), p0->elem_where_cols | p0->mapped_elem_where_cols | p0->mapped_null_elem_mask | p0->mapped_notnull_elem_mask, (p0->has_month ? 1 : 0) | (p1->has_month ? 2 : 0) | (p0->month_shifted ? 4 : 0) | (p1->month_shifted ? 8 : 0), (uint64) (uint32) p0->month_unit | ((uint64) (uint32) p1->month_unit << 32));
				}
			}
			return;
		case (9 << 6) | 6:
			{
				const SiftTwoAggMap *a0 = &((const SiftTwoExtPlan *) io->p[0])->base.agg[(int) io->i[1]], *a1 = &((const SiftTwoExtPlan *) io->p[1])->base.agg[(int) io->i[1]];
				SIFT_OUT2(io->u, a0->src, a1->src);
				SIFT_OUT3(io->b, a0->has_bin, a1->has_bin, memcmp(&a0->bin, &a1->bin, sizeof(a0->bin)) == 0);
				SIFT_OUT2(io->i + 2, a0->ecol, a1->ecol);
			}
			return;
		case (9 << 6) | 7:
			{
				PlanState  *arm = (PlanState *) io->p[0];
				SubqueryScanState *sub = IsA(arm, SubqueryScanState) ? (SubqueryScanState *) arm : NULL;
				CustomScanState *css = sub ? (sub->subplan && IsA(sub->subplan, CustomScanState) && !sub->ss.ps.qual ? (CustomScanState *) sub->subplan : NULL) : (IsA(arm, CustomScanState) ? (CustomScanState *) arm : NULL);
				io->b[0] = css && css->methods && css->methods->CustomName && !strcmp(css->methods->CustomName, "Sift Aggregate") && !css->ss.ps.qual;
				if (io->b[0])
				{
					const SiftAggState *ist = (const SiftAggState *) css;
					const SiftAggSpec *sp = ist->spec;
					SIFT_OUT2(io->p + 1, sub, css);
					io->u[0] = (ist->ran ? 1 : 0) | (ist->arm.started ? 2 : 0) | (ist->fallback ? 4 : 0) | (sp ? 8 : 0) | (sp && sp->ext ? 16 : 0) | (sp && sp->ext && sp->ext->unnest ? 32 : 0) | (sp && OidIsValid(sp->text_indexoid) ? 64 : 0) | (sp && sp->rows ? 128 : 0);
					SIFT_OUT3(io->i + 1, sp ? (int) sp->par_strategy : 0, sp ? sp->topk : 0, ist->nsources);
				}
			}
			return;
		case (9 << 6) | 8:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				SubqueryScanState *sub = (SubqueryScanState *) io->p[2];
				CustomScanState *css = (CustomScanState *) io->p[3];
				SiftAggState *ist = (SiftAggState *) css;
				SiftTwoExtPlan *pl = (SiftTwoExtPlan *) (uintptr_t) io->u[0];
				bool		ok = true;
				for (int k = 0; ok && k < ist->nsources; k++)
					ok = ist->sources[k].ops && ist->sources[k].ops->jsonb && ist->sources[k].ops->jsonb->unnest_two_level && ist->sources[k].ops->jsonb->two_lookup_distinct_ok && ist->sources[k].ops->jsonb->two_gran_set_new;
				ok = ok && sift_agg_two_ext_plan_f2(st_p->spec, st_p->inputs, ist->spec, sub ? sub->ss.ps.plan->targetlist : NIL, css->ss.ps.plan->targetlist, (int) io->i[2], sift_two_unused_left_dim(ist->spec->ext, css->custom_ps), true, true, (List *) io->p[4], (List *) io->p[5], pl);
				if (ok)
				{
					pl->dead_lookup.dim_states = css->custom_ps;
					if (pl->mapped_raw_leaf >= 0)
						sift_two_bind_dead_lookup_plan(&ist->spec->ext->dim[pl->dead_left_dim], list_nth(css->custom_ps, pl->dead_left_dim), ist->nsources == 1 ? &ist->sources[0] : NULL, &pl->dead_lookup, st_p->gcx);
					if (pl->njexpr > 0 && !st_p->jexpr_cache[(int) io->i[1]])
						st_p->jexpr_cache[(int) io->i[1]] = MemoryContextAllocZero(((EState *) io->p[1])->es_query_cxt, pl->njexpr * sizeof(*st_p->jexpr_cache[(int) io->i[1]]));
					pl->jexpr_cache = st_p->jexpr_cache[(int) io->i[1]];
				}
				io->b[0] = ok;
			}
			return;
		case (9 << 6) | 9:
			io->u[0] = sizeof(SiftTwoExtPlan);
			return;
		case (9 << 6) | 10:
			io->u[0] = ((const SiftTwoExtPlan *) io->p[0])->base.rewrite_dist_id;
			return;
		case (9 << 6) | 11:
			{
				SiftTwoExtPlan *p0 = (SiftTwoExtPlan *) io->p[1], *p1 = (SiftTwoExtPlan *) io->p[2];
				p0->pair_disjoint_ecol = (int) io->i[1];
				p0->pair_rollup_ok = io->b[0];
				p0->pair_ok_grans = p1->pair_check_grans = ((SiftAggState *) io->p[0])->sources[0].ops->jsonb->two_gran_set_new((MemoryContext) io->p[3]);
			}
			return;
		case (9 << 6) | 12:
			{
				SiftTwoExtPlan *pl = (SiftTwoExtPlan *) io->p[2];
				pl->data_bailed = (bool *) io->p[3];
				io->b[1] = io->b[0] && sift_two_arm_star_open((SiftAggState *) io->p[1], pl);
				if (io->b[1])
					sift_two_bind_plan_hash((const TwoState *) io->p[0], (int) io->i[1], (TwoHash *) io->p[4], pl);
			}
			return;
		case (9 << 6) | 13:
			((SiftTwoExtPlan *) io->p[0])->bail_no_cube = io->b[0];
			return;
		case (9 << 6) | 14:
			if (!io->b[0])
				sift_agg_scope_route_clear_star(((SiftAggState *) io->p[0])->spec, ((SiftAggState *) io->p[0])->sources, ((SiftAggState *) io->p[0])->nsources);
			if (io->b[0] || !((SiftAggState *) io->p[0])->star_preopened)
				sift_two_arm_star_close((SiftAggState *) io->p[0]);
			return;
		case (9 << 6) | 15:
			sift_two_arm_star_close((SiftAggState *) io->p[0]);
			return;
		case (10 << 6) | 0:
			sift_agg_tlist_add((List **) io->p[0], (Expr *) io->p[1], NULL, false);
			return;
		case (10 << 6) | 1:
			{
				const Aggref *a = (const Aggref *) io->p[0];
				Aggref		pl = *a;
				SiftAggKind k = 0;
				pl.aggfilter = NULL;
				io->i[1] = list_length(a->args);
				SIFT_OUT3(io->b, a->agglevelsup == 0, a->agglevelsup == 0 && sift_agg_agg_kind(&pl, &k), io->i[1] == 1 && IsA(linitial_node(TargetEntry, a->args)->expr, RowExpr));
				SIFT_OUT2(io->u, a->aggtype, k);
			}
			return;
		case (10 << 6) | 2:
			{
				const Aggref *a = (const Aggref *) io->p[0];
				SIFT_OUT4(io->b, get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE, a->aggorder != NIL, a->aggkind == AGGKIND_NORMAL, a->aggvariadic);
				io->b[4] = a->aggdistinct != NIL;
				io->p[1] = get_func_name(a->aggfnoid);
			}
			return;
		case (10 << 6) | 3:
			{
				const Aggref *a = (const Aggref *) io->p[0];
				SiftAggKind k = (SiftAggKind) io->u[0];
				Expr	   *arg = k == SAGG_COUNT_STAR ? (Expr *) makeBoolConst(true, false) : linitial_node(TargetEntry, a->args)->expr;
				if (!a->aggfilter)
					io->p[1] = k == SAGG_COUNT_STAR ? NULL : arg;
				else
				{
					if (k == SAGG_COUNT_STAR)
						k = SAGG_COUNT;
					io->p[1] = sift_agg_case_when((Node *) a->aggfilter, (Node *) arg);
				}
				io->u[0] = k;
			}
			return;
		case (10 << 6) | 4:
			SIFT_OUT3(io->b, io->b[0] && sift_agg_kind_takes((SiftAggKind) io->u[0], (Oid) io->u[1]), sift_agg_col_order_ok((Oid) io->u[1], (Oid) io->u[2], io->b[1]), sift_agg_type_native((Oid) io->u[1]));
			return;
		case (10 << 6) | 5:
			{
				TwoPlan    *t = (TwoPlan *) io->p[0];
				Aggref	   *a = (Aggref *) io->p[1];
				SiftAggCall *g = (SiftAggCall *) io->p[2];
				Expr	   *arg = (Expr *) io->p[3];
				io->b[0] = a->aggsplit == AGGSPLIT_SIMPLE && (!a->aggdistinct || list_length(a->aggdistinct) == 1);
				if (io->b[0])
				{
					Aggref	   *ref = copyObject(a);
					g->kind = SAGG_GEN_PG;
					ref->aggfilter = NULL;
					linitial_node(TargetEntry, ref->args)->expr = (Expr *) makeVar(1, g->arg.attno, exprType((Node *) arg), exprTypmod((Node *) arg), exprCollation((Node *) arg), 0);
					t->spec->genref = lappend(t->spec->genref, ref);
					record_plan_function_dependency(t->root, a->aggfnoid);
					t->spec->agg[t->spec->naggs++] = *g;
				}
			}
			return;
		case (10 << 6) | 6:
			io->i[1] = sift_two_dist_fuse_key((TwoPlan *) io->p[0], (const Aggref *) io->p[1], (Oid) io->u[0]);
			return;
		case (10 << 6) | 7:
			{
				SiftAggCol	k = {.typid = (Oid) io->u[0], .collid = (Oid) io->u[1], .scale = (int16) io->i[1]};
				io->b[0] = sift_agg_col_class(&k) == SAGG_C_DATUM ? sift_genkey_supported(k.typid) : sift_agg_col_order_ok(k.typid, k.collid, false);
			}
			return;
		case (10 << 6) | 8:
			io->u[0] = sizeof(SiftAggFunc);
			return;
		case (10 << 6) | 9:
			{
				TwoPlan    *t = (TwoPlan *) io->p[0];
				const GroupingFunc *gf = (const GroupingFunc *) io->p[1];
				SiftAggFunc f = {.nargs = list_length(gf->refs)};
				bool		ok = f.nargs <= SIFT_AGG_MAX_KEYS && gf->agglevelsup == 0;
				if (ok)
					foreach_int(r, gf->refs)
					{
						int			ki = -1;
						foreach_node(SortGroupClause, sgc, t->root->processed_groupClause)
							if (sgc->tleSortGroupRef == (Index) r)
							{
								ki = foreach_current_index(sgc);
								break;
							}
						if (ki < 0)
						{
							ok = false;
							break;
						}
						f.key[foreach_current_index(r)] = ki;
					}
				if (ok)
				{
					t->spec->func[t->spec->nfuncs] = f;
					t->spec->agg[t->spec->naggs++] = (SiftAggCall) {.kind = SAGG_GROUPING, .arg = {.attno = t->spec->nfuncs++}, .restype = INT4OID};
				}
				io->b[0] = ok;
			}
			return;
		case (11 << 6) | 0:
			{
				const SiftAggState *ist = tgv_arm_agg_st((PlanState *) io->p[0]);
				const SiftAggScopeRoute *r = (ist && ist->spec) ? ist->spec->route : NULL;
				io->b[1] = r && (r->keys || (io->b[0] && r->router));
				if (io->b[1])
				{
					io->p[1] = unconstify(SiftAggScopeRoute *, r);
					SIFT_OUT4(io->u, ist->spec->relid, OidIsValid(r->summary_oid) ? r->summary_oid : ist->spec->relid, r->ord, r->kept);
					io->u[4] = r->total;
					SIFT_OUT2(io->b + 2, r->once, r->router != NULL);
				}
			}
			return;
		case (11 << 6) | 1:
			sift_agg_scope_route_explain((const SiftAggScopeRoute *) io->p[0], (Oid) io->u[0], (ExplainState *) io->p[1]);
			return;
		case (11 << 6) | 2:
			{
				const SiftAggState *ist = tgv_arm_agg_st((PlanState *) io->p[0]);
				io->b[0] = ist != NULL;
				if (ist)
				{
					SIFT_OUT2(io->p + 1, unconstify(SiftAggScanStats *, &ist->stats), ist->group);
					io->u[0] = ist->star_passes;
				}
			}
			return;
		case (11 << 6) | 3:
			sift_agg_explain((ExplainState *) io->p[0], (const SiftAggExplainStats *) io->p[1], sift_simd_level_name(sift_cpu.active), 0, 0);
			return;
		case (11 << 6) | 4:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				ExplainState *es = (ExplainState *) io->p[1];
				List	   *keys = NIL, *aggs = NIL;
				const char *cells = strVal(list_nth(st_p->labels, (int) io->i[2]));
				foreach_node(String, k, (List *) list_nth(st_p->labels, (int) io->i[1]))
					keys = lappend(keys, strVal(k));
				sift_agg_explain_grouping(st_p->spec, keys, es);
				if (*cells)
					ExplainPropertyText("Intermediate Group Key", cells, es);
				foreach_node(String, a, (List *) list_nth(st_p->labels, (int) io->i[3]))
					aggs = lappend(aggs, strVal(a));
				if (aggs)
					ExplainPropertyList("Aggregates", aggs, es);
			}
			return;
		case (12 << 6) | 0:
			SIFT_OUT2(io->p + 1, ((TwoState *) io->p[0])->css.custom_ps, ((TwoState *) io->p[0])->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
			return;
		case (12 << 6) | 1:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				EState	   *es = (EState *) io->p[1];
				const CustomScan *cs = (const CustomScan *) st_p->css.ss.ps.plan;
				List	   *dp = (List *) list_nth(cs->custom_private, 4);
				int			narms;
				st_p->spec = sift_agg_spec_unpack(linitial(cs->custom_private), es->es_param_list_info);
				st_p->inputs = copyObject(lsecond(cs->custom_private));
				st_p->labels = lthird(cs->custom_private);
				st_p->sort = lfourth(cs->custom_private);
				st_p->dims = dp ? copyObject(linitial(dp)) : NIL;
				st_p->ndims = list_length(st_p->dims);
				st_p->id_attno = list_length(cs->custom_private) >= 6 ? intVal(list_nth(cs->custom_private, 5)) : 0;
				foreach_int(a, (List *) list_nth(cs->custom_private, 6))
					st_p->disjoint_arms = bms_add_member(st_p->disjoint_arms, a);
				st_p->arm_id_attnos = list_length(cs->custom_private) >= 8 ? (List *) list_nth(cs->custom_private, 7) : NIL;
				if (list_length(cs->custom_private) >= 9)
					foreach_int(a, (List *) list_nth(cs->custom_private, 8))
						st_p->stored_arms = bms_add_member(st_p->stored_arms, a);
				fix_opfuncids((Node *) st_p->inputs);
				if (dp)
				{
					Node	   *post = copyObject(lsecond(dp));
					st_p->dim_kind = palloc_array(int, st_p->ndims);
					foreach_node(List, dm, st_p->dims)
					{
						fix_opfuncids(lsecond(dm));
						fix_opfuncids(lthird(dm));
						fix_opfuncids(lfourth((List *) lfourth(dm)));
						st_p->dim_kind[foreach_current_index(dm)] = intVal(linitial(dm));
					}
					fix_opfuncids(post);
					st_p->post = ExecInitQual((List *) post, NULL);
					st_p->post_cx = CreateExprContext(es);
					st_p->hash_cx = CreateExprContext(es);
				}
				st_p->fold_cx = CreateExprContext(es);
				if (st_p->sort)
					st_p->sorted_slot = ExecInitExtraTupleSlot(es, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
				narms = list_length(cs->custom_plans) - st_p->ndims;
				st_p->jexpr_cache = palloc0_array(struct SiftAggPgExpr **, narms);
				foreach_ptr(Plan, arm, cs->custom_plans)
					if (foreach_current_index(arm) >= narms)
						st_p->css.custom_ps = lappend(st_p->css.custom_ps, ExecInitNode(arm, es, (int) io->i[1]));
					else
						st_p->arms = lappend(st_p->arms, ExecInitNode(arm, es, (int) io->i[1]));
			}
			return;
		case (12 << 6) | 2:
			for (int d = 0; d < ((TwoState *) io->p[0])->ndims; d++)
				((TwoState *) io->p[0])->dim_ncols[d] = ExecGetResultType((PlanState *) list_nth(((TwoState *) io->p[0])->css.custom_ps, d))->natts;
			return;
		case (12 << 6) | 3:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				TupleDesc	td = CreateTemplateTupleDesc(Max((int) io->i[1], 1));
				int			att = 1;
				for (int d = 0; d < st_p->ndims; d++)
				{
					TupleDesc	dt = ExecGetResultType((PlanState *) list_nth(st_p->css.custom_ps, d));
					for (int c = 0; c < dt->natts; c++)
						TupleDescCopyEntry(td, att++, dt, c + 1);
				}
				sift_tupdesc_finalize(td);
				st_p->dim_slot = ExecInitExtraTupleSlot((EState *) io->p[1], td, &TTSOpsVirtual);
			}
			return;
		case (12 << 6) | 4:
			io->p[1] = ((TwoState *) io->p[0])->css.ss.ps.state;
			return;
		case (12 << 6) | 5:
			{
				TwoState   *st_p = (TwoState *) io->p[0];
				TupleTableSlot *sl = st_p->css.ss.ss_ScanTupleSlot;
				ExecClearTuple(sl);
				MemoryContextSwitchTo(st_p->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
				if (st_p->sorted)
					io->p[1] = tuplesort_gettupleslot(st_p->sorted, true, false, st_p->sorted_slot, NULL) ? ExecCopySlot(sl, st_p->sorted_slot) : NULL;
				else
				{
					while (st_p->arm_group_at < st_p->n_arm_groups)
					{
						if (sift_agg_group_next(st_p->arm_groups[st_p->arm_group_at], sl->tts_values, sl->tts_isnull))
						{
							io->p[1] = ExecStoreVirtualTuple(sl);
							return;
						}
						st_p->arm_group_at++;
					}
					io->p[1] = sift_agg_group_next(st_p->group, sl->tts_values, sl->tts_isnull) ? ExecStoreVirtualTuple(sl) : NULL;
				}
			}
			return;
		case (12 << 6) | 6:
			{
				MemoryContext old = CurrentMemoryContext;
				io->p[1] = ExecScan(&((TwoState *) io->p[0])->css.ss, sift_tgv_two_next, tgv_two_recheck);
				MemoryContextSwitchTo(old);
			}
			return;
		case (12 << 6) | 7:
			foreach_ptr(PlanState, arm, list_concat_copy(((TwoState *) io->p[0])->arms, ((TwoState *) io->p[0])->css.custom_ps))
				ExecEndNode(arm);
			return;
		case (12 << 6) | 8:
			foreach_ptr(PlanState, arm, ((TwoState *) io->p[0])->arms)
				ExecShutdownNode(arm);
			return;
		case (12 << 6) | 9:
			foreach_ptr(PlanState, arm, ((TwoState *) io->p[0])->arms)
				sift_agg_rescan_child(&((TwoState *) io->p[0])->css.ss.ps, arm);
			sift_cscan_rescan(&((TwoState *) io->p[0])->css);
			return;
		default:
			sift_tgv_two_plan_dispatch(op, s, io);
			return;
	}
}
SiftStatus
sift_tgv_two_op(uint32 op, TgvIo *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		tgv_two_exec_dispatch(op, (int) io->i[0], io);
	}
	SIFT_HOST_CATCH();
	return st;
}
const CustomPathMethods sift_agg_two_path_methods = {"Sift Two-Level Aggregate", sift_tgv_two_plan_path, NULL};
static const CustomExecMethods two_exec_methods = {
	.CustomName = "Sift Two-Level Aggregate", .BeginCustomScan = sift_tgv_two_begin, .ExecCustomScan = sift_tgv_two_exec,
	.EndCustomScan = sift_tgv_two_end, .ReScanCustomScan = sift_tgv_two_rescan, .ExplainCustomScan = sift_tgv_two_explain,
	.ShutdownCustomScan = sift_tgv_two_shutdown,
};
SIFT_CSCAN_CREATE_STATE(two_create_state, TwoState, two_exec_methods, NULL)
const CustomScanMethods sift_agg_two_plan_methods = {"Sift Two-Level Aggregate", two_create_state};
