/*
 * agg/par/twostage.c - SAGG_P_TWO_STAGE of agg/par/par.h: few groups, so the partial states are small and one participant merges them.
 *
 * Phase 0: every participant folds the morsels it claims into a table of its own. The first to finish keeps its table (the leader's own groups never cross the shared memory when the leader is first, and a
 * run of one process hands nothing to anyone); the others hand their groups to the partitions as records and take no further part. A table that passes its share of the hash memory is handed over at once, and
 * a chunk pool that ran out (the partitions went to files) is noted: both mean the groups are many, and the flag escalated says so. Barrier: the records are all written. Phase 1: with the flag clear the
 * keeper merges the partitions into its table and emits it, and the others return no tuple; with it set every participant (the keeper hands its table over first, a second barrier) finishes whole
 * partitions and emits them itself, as the radix strategy does. The keeper keeps its writer open through the first barrier so the final export appends to any earlier spills.
 *
 * A participant that comes after the barrier has nothing to scan, nothing to hand over and no table: it leaves and returns no tuple.
 */
#include "core/host.h"

#include "agg/par/par.h"

static void
relief(void *arg)
{
	SiftAggParRun *r = arg;

	if (r->eng->local_load(r->local) < sift_agg_par_local_cap(r->eng->env, r->export_cap) &&
		r->eng->local_groups(r->local) < sift_agg_par_two_stage_cap(r->hdr->nworkers_planned))
		return;
	pg_atomic_write_u32(&r->hdr->escalated, 1);
	sift_agg_par_export(r);
}

/* Phase 0 and the hand-over: returns after the first barrier */
static bool
scan_and_hand_over(SiftAggParRun *r)
{
	bool		keeper;

	r->local = r->eng->local_new(r->eng->env, true);
	r->rl = sift_radix_local_new_raw(r->coord);
	sift_agg_par_scan(r, relief);
	if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
		return false;
	keeper = pg_atomic_exchange_u32(&r->hdr->keeper, 1) == 0;
	if (!keeper)
	{
		sift_agg_par_export(r);
		r->eng->local_free(r->local);
		r->local = NULL;
		sift_agg_par_finish_stages(r);
	}
	BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event());
	return keeper;
}

static void
merge_all_parts(SiftAggParRun *r)
{
	for (uint32 p = 0; p < r->coord->n_parts; p++)
		sift_agg_par_merge_part(r, r->local, p);
}

static void
hand_over_keeper(SiftAggParRun *r)
{
	sift_agg_par_export(r);
	r->eng->local_free(r->local);
	r->local = NULL;
	sift_agg_par_finish_stages(r);
}

static void
run_body(SiftAggParRun *r)
{
	const bool	keeper = scan_and_hand_over(r);

	if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
	{
		sift_agg_par_leave(r);
		r->stage = SAGG_S_DONE;
		return;
	}
	if (pg_atomic_read_u32(&r->hdr->escalated) == 0)
	{
		sift_agg_par_leave(r);
		if (keeper)
		{
			sift_agg_par_finish_stages(r);
			r->eng->local_bound(r->local);
			merge_all_parts(r);
			r->eng->local_finish(r->local);
		}
		r->stage = keeper ? SAGG_S_LOCAL : SAGG_S_DONE;
	}
	else
	{
		if (keeper)
			hand_over_keeper(r);
		BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event());
		if (pg_atomic_read_u32(&r->hdr->overflow_risk) != 0)
		{
			sift_agg_par_check_overflow(r);
			BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event());
		}
		sift_agg_par_leave(r);
		r->stage = pg_atomic_read_u32(&r->hdr->aborted) == 0 ? SAGG_S_PARTS : SAGG_S_DONE;
	}
}

static void
run(SiftAggParRun *r)
{
	if (sift_agg_par_attach(r) != 0)
	{
		sift_agg_par_leave(r);
		r->stage = SAGG_S_DONE;
		return;
	}
	sift_agg_par_guarded(r, run_body);
}

bool
sift_agg_par_two_stage_next(SiftAggParRun *r, Datum *values, bool *isnull)
{
	if (r->stage == SAGG_S_NEW)
		run(r);
	switch (r->stage)
	{
		case SAGG_S_LOCAL:
			if (sift_agg_par_local_next(r, r->local, values, isnull))
			{
				r->stats.groups_emitted++;
				return true;
			}
			r->stage = SAGG_S_DONE;
			return false;
		case SAGG_S_PARTS:
			return sift_agg_par_emit_parts(r, values, isnull);
		default:
			return false;
	}
}
