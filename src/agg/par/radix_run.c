/*
 * agg/par/radix_run.c - SAGG_P_RADIX_GROUPED and SAGG_P_RADIX_UNGROUPED_DIST of agg/par/par.h: many groups, or a count(DISTINCT) of no keys, so the merge is as parallel as the scan.
 *
 * Phase 0: every participant folds its morsels into a table that stays in its cache; when the table holds its share of the hash memory it hands its groups to the partitions, as records routed by the hash of the key (of
 * the value, for a count(DISTINCT) of no keys), and starts again. A partition holds every record of the groups it owns, the distinct values of a group with it. Barrier: all records are written.
 * Phase 1: every participant claims whole partitions from a shared cursor, merges the records of each into a table of its own (no other participant holds a key of it: no lock), finishes it, and emits its groups through
 * the Gather above: HAVING runs on them in the node, and no group is emitted twice. Nothing waits after the barrier, so a participant that stops (a LIMIT above, an interrupt) holds nobody.
 *
 * The distinct strategy: a partition counts its values exactly and adds the number to a shared word of its aggregate; after a second barrier one participant (the first to take final_emitter) merges the
 * states of the aggregates that the participants left in their slots, sets the counts and emits the one row. A participant that comes after the first barrier leaves: its work is done.
 */
#include "core/host.h"

#include "agg/par/par.h"

static void
relief(void *arg)
{
	SiftAggParRun *r = arg;

	if (r->eng->local_load(r->local) >= sift_agg_par_local_cap(r->eng->env, r->export_cap))
		sift_agg_par_export(r);
}

/* The state for the next partition: this one emptied, or a new one when it spilled (its tables and files are gone) */
static void *
recycled(SiftAggParRun *r, void *local)
{
	if (r->eng->local_reset(local))
		return local;
	r->eng->local_free(local);
	return r->eng->local_new(r->eng->env, false);
}

/* PostgreSQL raises the overflow of a state before its first group, and a LIMIT above may stop before the partition that has it: when a state handed over may overflow, participants
 * cooperatively finish every partition once before leaving the barrier to emit groups */
void
sift_agg_par_check_overflow(SiftAggParRun *r)
{
	void	   *l;
	uint32		part;

	if (pg_atomic_read_u32(&r->hdr->overflow_risk) == 0 ||
		pg_atomic_read_u32(&r->hdr->aborted) != 0)
		return;
	l = r->eng->local_new(r->eng->env, false);
	while (pg_atomic_read_u32(&r->hdr->aborted) == 0 &&
		   (part = pg_atomic_fetch_add_u32(&r->hdr->overflow_next_part, 1)) < r->coord->n_parts)
	{
		CHECK_FOR_INTERRUPTS();
		sift_agg_par_merge_part_keep(r, l, part, true);
		r->eng->local_finish(l);
		l = recycled(r, l);
	}
	r->eng->local_free(l);
}

/* Phase 1 for a participant that takes part in no other: its partitions, one at a time as the Gather asks, all in one state that is emptied between them */
bool
sift_agg_par_emit_parts(SiftAggParRun *r, Datum *values, bool *isnull)
{
	for (;;)
	{
		uint32		part;

		if (r->emitting)
		{
			if (sift_agg_par_local_next(r, r->plocal, values, isnull))
			{
				r->stats.groups_emitted++;
				if ((++r->tick & 1023) == 0)
					CHECK_FOR_INTERRUPTS();
				return true;
			}
			r->emitting = false;
			r->plocal = recycled(r, r->plocal);
		}
		if (!sift_agg_par_claim_part(r, &part))
		{
			if (r->plocal != NULL)
				r->eng->local_free(r->plocal);
			r->plocal = NULL;
			r->stage = SAGG_S_DONE;
			return false;
		}
		if (r->plocal == NULL)
			r->plocal = r->eng->local_new(r->eng->env, false);
		r->eng->local_presize(r->plocal, pg_atomic_read_u64(&r->coord->parts[part].est_rows));
		sift_agg_par_merge_part(r, r->plocal, part);
		r->eng->local_finish(r->plocal);
		r->emitting = true;
	}
}

static void
wait_for_exports(SiftAggParRun *r)
{
	BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event());
}

static void
settle_exports(SiftAggParRun *r)
{
	wait_for_exports(r);
	if (pg_atomic_read_u32(&r->hdr->overflow_risk) != 0)
	{
		sift_agg_par_check_overflow(r);
		wait_for_exports(r);
	}
}

static void
check_overflow_body(SiftAggParRun *r)
{
	sift_agg_par_check_overflow(r);
	wait_for_exports(r);
}

static void
grouped_body(SiftAggParRun *r)
{
	r->local = r->eng->scan_new(r->eng->env);
	r->rl = sift_radix_local_new_raw(r->coord);
	sift_agg_par_scan(r, relief);
	if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
		return;
	sift_agg_par_export(r);
	r->eng->local_free(r->local);
	r->local = NULL;
	sift_agg_par_finish_stages(r);
	settle_exports(r);
}

static void
run_grouped(SiftAggParRun *r)
{
	const int	overflow_phase = r->eng->scan_unmatched != NULL ? 2 : 1;
	const int	phase = sift_agg_par_attach(r);

	if (phase == 0)
		sift_agg_par_guarded(r, grouped_body);
	else if (phase == 1 && r->eng->scan_unmatched != NULL)
		sift_agg_par_guarded(r, settle_exports);
	else if (phase == overflow_phase && pg_atomic_read_u32(&r->hdr->overflow_risk) != 0)
		sift_agg_par_guarded(r, check_overflow_body);
	sift_agg_par_leave(r);
	r->stage = pg_atomic_read_u32(&r->hdr->aborted) == 0 ? SAGG_S_PARTS : SAGG_S_DONE;
}

bool
sift_agg_par_radix_next(SiftAggParRun *r, Datum *values, bool *isnull)
{
	if (r->stage == SAGG_S_NEW)
		run_grouped(r);
	return r->stage == SAGG_S_PARTS && sift_agg_par_emit_parts(r, values, isnull);
}

/* Every partition's distinct values of each aggregate, counted and added to the shared words; the sums of a sum or avg of DISTINCT values join the participant's state */
static void
count_parts(SiftAggParRun *r)
{
	void	   *l = r->eng->local_new(r->eng->env, false);
	uint32		part;

	while (pg_atomic_read_u32(&r->hdr->aborted) == 0 && sift_agg_par_claim_part(r, &part))
	{
		sift_agg_par_merge_part(r, l, part);
		for (uint32 s = 0; s < r->hdr->n_dist; s++)
			pg_atomic_fetch_add_u64(sift_agg_par_dist_total(r->hdr, s), (int64) r->eng->local_dist_count(l, s));
		r->eng->local_take_sums(r->plocal, l);
		l = recycled(r, l);
	}
	r->eng->local_free(l);
}

/* The states the participants left in their slots, merged, with the counts of the aggregates: the row of the query */
static void
final_state(SiftAggParRun *r)
{
	r->local = r->eng->local_new(r->eng->env, true);
	for (uint32 i = 0; i < r->hdr->nworkers_planned + 1U; i++)
	{
		const uint8 *slot = (const uint8 *) r->hdr + r->hdr->plain_off + (Size) i * r->hdr->plain_slot_bytes;
		const uint32 slen = ((const SiftAggRecHdr *) slot)->len;

		if (slen == UINT32_MAX)
		{
			char		name[64];
			BufFile    *bf;
			uint32		rlen;
			uint8	   *buf;

			snprintf(name, sizeof(name), "pl%u_w%u", r->coord->rescan_gen, i);
			bf = BufFileOpenFileSet(&r->coord->spill_files.fs, name, O_RDONLY, false);
			BufFileReadExact(bf, &rlen, sizeof(rlen));
			buf = palloc(rlen);
			BufFileReadExact(bf, buf, rlen);
			BufFileClose(bf);
			r->eng->local_merge(r->local, buf);
			pfree(buf);
		}
		else if (slen != 0)
			r->eng->local_merge(r->local, slot);
	}
	for (uint32 s = 0; s < r->hdr->n_dist; s++)
		r->eng->local_set_dist(r->local, s, pg_atomic_read_u64(sift_agg_par_dist_total(r->hdr, s)));
	r->eng->local_finish(r->local);
}

static void
dist_body(SiftAggParRun *r)
{
	r->local = r->eng->scan_new(r->eng->env);
	r->plocal = r->eng->local_new(r->eng->env, false);
	r->rl = sift_radix_local_new_raw(r->coord);
	sift_agg_par_scan(r, relief);
	if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
		return;
	sift_agg_par_export(r);
	sift_agg_par_finish_stages(r);
	r->eng->local_free(r->local);
	r->local = NULL;
	BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event());
	if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
		return;
	count_parts(r);
	if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
		return;
	sift_agg_par_export_plain(r);
	r->eng->local_free(r->plocal);
	r->plocal = NULL;
	BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event());
}

static void
run_dist(SiftAggParRun *r)
{
	if (sift_agg_par_attach(r) != 0)
	{
		sift_agg_par_leave(r);
		r->stage = SAGG_S_DONE;
		return;
	}
	sift_agg_par_guarded(r, dist_body);
	sift_agg_par_leave(r);
	if (pg_atomic_read_u32(&r->hdr->aborted) != 0 ||
		pg_atomic_exchange_u32(&r->hdr->final_emitter, 1) != 0)
	{
		r->stage = SAGG_S_DONE;
		return;
	}
	final_state(r);
	r->stage = SAGG_S_LOCAL;
}

bool
sift_agg_par_dist_next(SiftAggParRun *r, Datum *values, bool *isnull)
{
	if (r->stage == SAGG_S_NEW)
		run_dist(r);
	if (r->stage == SAGG_S_LOCAL && sift_agg_par_local_next(r, r->local, values, isnull))
	{
		r->stats.groups_emitted++;
		return true;
	}
	r->stage = SAGG_S_DONE;
	return false;
}
