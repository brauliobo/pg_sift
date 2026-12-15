#include "postgres.h"

#include "commands/explain.h"
#include "executor/executor.h"
#include "miscadmin.h"

#include "agg/exec/int.h"
#include "agg/explain.h"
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
	const int	kind = st->dim_kind[d];

	if (d == st->ndims)
	{
		sift_two_fold_pair(st, fold, cell, st->dim_slot);
		return;
	}
	check_stack_depth();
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

void
sift_two_explain_arms(const TwoState *st, ExplainState *es)
{
	SiftAggExplainStats ex = {0};

	if (es->format == EXPLAIN_FORMAT_TEXT)
		return;
	foreach_ptr(PlanState, arm, st->arms)
	{
		PlanState  *p = arm;

		while (p != NULL)
		{
			if (IsA(p, SubqueryScanState))
				p = ((SubqueryScanState *) p)->subplan;
			else if (IsA(p, LimitState) || IsA(p, SortState) || IsA(p, IncrementalSortState))
				p = outerPlanState(p);
			else
				break;
		}
		CustomScanState *css;
		SiftAggState *ist;

		if (p == NULL || !IsA(p, CustomScanState))
			continue;
		css = (CustomScanState *) p;
		if (css->methods == NULL || css->methods->CustomName == NULL ||
			strcmp(css->methods->CustomName, "Sift Aggregate") != 0)
			continue;
		ist = (SiftAggState *) css;
		ex.grans_scanned += ist->stats.grans;
		ex.grans_threaded += ist->stats.grans_threaded;
		ex.grans_replayed += ist->stats.grans_replayed;
		ex.grans_pruned_zone += ist->stats.grans_pruned_zone;
		ex.grans_pruned_skip += ist->stats.grans_pruned_skip;
		ex.grans_pruned_dict += ist->stats.grans_pruned_dict;
		ex.grans_pruned_search += ist->stats.grans_pruned_search;
		ex.grans_preagg += ist->stats.grans_preagg;
		ex.grans_preagg_delta += ist->stats.grans_preagg_delta;
		ex.grans_preagg_super += ist->stats.grans_preagg_super;
		ex.grans_preagg_net += ist->stats.grans_preagg_net;
		ex.grans_except_read += ist->stats.grans_except_read;
		ex.grans_reread += ist->stats.grans_reread;
	}
	if (ex.grans_scanned + ex.grans_pruned_zone + ex.grans_pruned_skip + ex.grans_pruned_search +
		ex.grans_pruned_dict + ex.grans_preagg > 0)
		sift_agg_explain(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0);
}
