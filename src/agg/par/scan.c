/*
 * agg/par/scan.c - what the two strategies of agg/par/par.h share: the participant's place at the barrier, the loop that claims morsels, the hand-over of a table to the partitions, and the
 * merge of a partition into an engine state. The morsels are those of core/par/morsel.h over the parts of the scan (the shared block holds the parts, one ref each); the engine decides
 * what a morsel is (group.c: the granules of a part of a sift_col index or of a sift_table, col/f2/sink/sink.h).
 */
#include "core/shm/budget.h"
#include "core/host.h"

#include "access/parallel.h"
#include "executor/nodeAgg.h"
#include "optimizer/optimizer.h"

#include "agg/par/par.h"
#include "agg/topn/topk_run.h"
#include "agg/test_gucs.h"
#include "core/dispatch.h"

uint32
sift_agg_par_barrier_event(void)
{
	static uint32 ev;
	uint32		e = __atomic_load_n(&ev, __ATOMIC_RELAXED);

	if (e == 0)
	{
		e = WaitEventExtensionNew("SiftAggParBarrier");
		__atomic_store_n(&ev, e, __ATOMIC_RELAXED);
	}
	return e;
}

uint64
sift_agg_par_worker_budget(const SiftAggParDsmHdr *hdr)
{
	const uint64 hash_lim = (uint64) get_hash_memory_limit();
	const uint64 dsm_bytes = (uint64) hdr->radix_max_chunks * SIFT_RADIX_CHUNK_SIZE;
	const uint64 avail = hash_lim > dsm_bytes ? hash_lim - dsm_bytes : hash_lim / 2;
	const uint64 npart = (uint64) hdr->nworkers_planned + 1;
	const uint64 floor = Min(hash_lim / npart, SIFT_PAR_MIN_SHARE_BYTES);

	return Max(avail / npart, Max(floor, (uint64) 64 * 1024));
}

uint64
sift_agg_par_share(const SiftAggParDsmHdr *hdr)
{
	const uint32 planned = Max((uint32) hdr->nworkers_planned + (parallel_leader_participation ? 1U : 0U), 1U);
	const uint64 slice = sift_par_budget_worker_limit(&hdr->mem_budget, planned, SIFT_PAR_MIN_SHARE_BYTES);

	return Min(slice, SIFT_PAR_LOCAL_BYTES);
}

SiftAggParRun *
sift_agg_par_run_new(SiftAggParDsmHdr *hdr, const SiftAggParEngine *eng, SiftAggTopKRun *topk)
{
	SiftAggParRun *r = palloc0(sizeof(SiftAggParRun));

	SIFT_INVARIANT(hdr->magic == SIFT_AGG_PAR_DSM_MAGIC, "the shared block of the parallel aggregate is initialized");
	r->hdr = hdr;
	r->coord = sift_agg_par_coord(hdr);
	r->eng = eng;
	r->topk = topk;
	r->stage = SAGG_S_NEW;
	r->export_cap = sift_agg_par_share(hdr);
	return r;
}

bool
sift_agg_par_local_next(SiftAggParRun *r, void *local, Datum *values, bool *isnull)
{
	if (r->topk == NULL)
		return r->eng->local_next(local, values, isnull);
	r->eng->local_offer(local, r->topk);
	return false;
}

/* The place at the barrier: the phase it was in when this participant came, 0 when there is a scan to do */
int
sift_agg_par_attach(SiftAggParRun *r)
{
	int			phase;

	r->pid = (int) pg_atomic_fetch_add_u32(&r->hdr->next_pid, 1);
	SIFT_INVARIANT((uint32) r->pid <= r->hdr->nworkers_planned, "parallel aggregate participant index fits the shared block");
	sift_par_budget_join(&r->hdr->mem_budget);
	phase = BarrierAttach(&r->hdr->phase_barrier);
	r->attached = true;
	r->export_cap = sift_agg_par_share(r->hdr);
	return phase;
}

void
sift_agg_par_leave(SiftAggParRun *r)
{
	if (!r->attached)
		return;
	r->attached = false;
	sift_par_budget_leave(&r->hdr->mem_budget);
	BarrierDetach(&r->hdr->phase_barrier);
}

/* A guarded run on the stack of the process, and the run it is inside of */
typedef struct Guarded
{
	SiftAggParRun *run;
	struct Guarded *outer;
} Guarded;

static Guarded *guarded;

/* The exit of the process or abort of its transaction in guarded runs: the barrier of the others is not left waiting for it, before transaction cleanup frees run */
static void
guarded_abort(void)
{
	for (Guarded *g = guarded; g != NULL; g = g->outer)
		if (g->run != NULL)
		{
			SiftAggParRun *r = g->run;

			g->run = NULL;
			pg_atomic_write_u32(&r->hdr->aborted, 1);
			sift_agg_par_leave(r);
		}
}

static void
guarded_xact_end(XactEvent ev, void *arg pg_attribute_unused())
{
	if (sift_xact_is_end(ev))
		guarded_abort();
}

static void
guarded_exit(int code, Datum arg)
{
	guarded_abort();
}

/* The hook is made once and never cancelled: a callback another part of the process registers inside the run (the first pin of a shared dictionary) cannot get between it and its cancel */
void
sift_agg_par_guarded(SiftAggParRun *r, void (*body) (SiftAggParRun *r))
{
	static bool hooked;
	Guarded		g = {r, guarded};

	if (!hooked)
	{
		sift_shm_register_before_exit(guarded_exit, 0);
		sift_xact_callback(guarded_xact_end, NULL);
		hooked = true;
	}
	sift_xact_touch();
	guarded = &g;
	PG_TRY();
	{
		body(r);
	}
	PG_CATCH();
	{
		guarded = g.outer;
		pg_atomic_write_u32(&r->hdr->aborted, 1);
		sift_agg_par_leave(r);
		PG_RE_THROW();
	}
	PG_END_TRY();
	guarded = g.outer;
}

static void put_record(void *arg, const uint8 *rec, uint32 len);

void
sift_agg_par_scan(SiftAggParRun *r, void (*relief) (void *r))
{
	SiftMorselQueue *mq = sift_agg_par_morsels(r->hdr);
	SiftMorsel	m;

	r->eng->scan_hook(r->eng->env, relief, put_record, r);
	while (sift_morsel_claim(mq, (uint32) r->pid, &m))
	{
		CHECK_FOR_INTERRUPTS();
		if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
			return;
		sift_agg_test_item_gate();
		if (pg_atomic_read_u32(&r->hdr->aborted) != 0)
			return;
		r->eng->scan_morsel(r->local, &m, &r->stats);
		r->stats.morsels_stolen++;
		relief(r);
	}
	if (r->eng->scan_unmatched != NULL &&
		pg_atomic_read_u32(&r->hdr->aborted) == 0 &&
		BarrierArriveAndWait(&r->hdr->phase_barrier, sift_agg_par_barrier_event()) &&
		pg_atomic_read_u32(&r->hdr->aborted) == 0)
		r->eng->scan_unmatched(r->local);
}

static void
put_record(void *arg, const uint8 *rec, uint32 len)
{
	SiftAggParRun *r = arg;
	const SiftAggRecHdr *h = (const SiftAggRecHdr *) rec;

	Assert(len == h->len && len % 8 == 0);
	if (r->hdr->strategy == SAGG_P_RADIX_UNGROUPED_DIST && (h->flags & AGGREC_PLAIN))
	{
		r->eng->local_merge(r->plocal, rec);
		return;
	}
	sift_radix_put(r->rl, h->hash64, rec, len);
	r->ring_recs++;
	r->ring_bytes += len;
}

static uint8 *
room_record(void *arg, uint64 hash, uint32 len)
{
	SiftAggParRun *r = arg;
	uint8	   *rec = sift_radix_stage_slot(r->rl, hash, len);

	if (rec != NULL)
	{
		r->ring_recs++;
		r->ring_bytes += len;
	}
	return rec;
}

/* Hands every group of the participant's table to the partitions (the table is empty afterwards) */
void
sift_agg_par_export(SiftAggParRun *r)
{
	const SiftAggRecSink sink = {put_record, room_record, r};

	r->eng->local_export(r->local, &sink);
	if (r->hdr->strategy == SAGG_P_TWO_STAGE && sift_par_coord_spilled(r->coord))
		pg_atomic_write_u32(&r->hdr->escalated, 1);
}

static void
put_slot(void *arg, const uint8 *rec, uint32 len)
{
	SiftAggParRun *r = arg;
	char	   *slot = (char *) r->hdr + r->hdr->plain_off + (Size) r->pid * r->hdr->plain_slot_bytes;

	SIFT_INVARIANT(((const SiftAggRecHdr *) rec)->len == len, "the state of an ungrouped aggregate matches its header length");
	if (len <= r->hdr->plain_slot_bytes)
	{
		memcpy(slot, rec, len);
		return;
	}
	/* Serialized generic state (e.g. HLL sketch or array_agg) exceeds fixed DSM slot: spill to SharedFileSet */
	{
		char		name[64];
		BufFile    *bf;

		snprintf(name, sizeof(name), "pl%u_w%u", r->coord->rescan_gen, r->pid);
		bf = BufFileCreateFileSet(&r->coord->spill_files.fs, name);
		BufFileWrite(bf, &len, sizeof(len));
		BufFileWrite(bf, rec, len);
		BufFileClose(bf);
		((SiftAggRecHdr *) slot)->len = UINT32_MAX;
	}
}

/* The distinct strategy: the participant's state of the aggregates (what its plain records merged into) goes to the slot of its number, which the final row reads */
void
sift_agg_par_export_plain(SiftAggParRun *r)
{
	const SiftAggRecSink sink = {put_slot, NULL, r};

	r->eng->local_export(r->plocal, &sink);
}

typedef struct MergeArg
{
	const SiftAggParEngine *eng;
	void	   *into;
} MergeArg;

static void
merge_block(void *arg, const uint8 *block, uint32 len)
{
	const MergeArg *m = arg;

	m->eng->local_merge_block(m->into, block, len);
	CHECK_FOR_INTERRUPTS();
}

void
sift_agg_par_merge_part_keep(SiftAggParRun *r, void *into, uint32 part, bool keep)
{
	MergeArg	m = {r->eng, into};

	sift_radix_scan_part(r->coord, part, keep, merge_block, &m);
}

void
sift_agg_par_merge_part(SiftAggParRun *r, void *into, uint32 part)
{
	sift_agg_par_merge_part_keep(r, into, part, false);
}

bool
sift_agg_par_claim_part(SiftAggParRun *r, uint32 *part)
{
	CHECK_FOR_INTERRUPTS();
	if (!sift_par_next_part(r->coord, part))
		return false;
	r->stats.radix_parts_claimed++;
	return true;
}

/* The records of the participant are all in the partitions (or its files), and counted: what the others read after the barrier */
void
sift_agg_par_finish_stages(SiftAggParRun *r)
{
	SiftRadixLocal *rl = r->rl;

	r->rl = NULL;
	sift_radix_local_finish(rl);
	pg_atomic_fetch_add_u64(&r->hdr->ring.total_recs, (int64) r->ring_recs);
	pg_atomic_fetch_add_u64(&r->hdr->ring.total_bytes, (int64) r->ring_bytes);
	r->ring_recs = r->ring_bytes = 0;
}

void
sift_agg_par_run_publish(const SiftAggParRun *r)
{
	if (r->stage != SAGG_S_NEW)
	{
		SiftAggParWorkerStats *st = sift_agg_par_stats(r->hdr, r->pid);

		*st = r->stats;
		st->topk_dropped = r->topk != NULL ? sift_agg_topk_run_dropped(r->topk) : 0;
		st->workers = IsParallelWorker();
	}
}

void
sift_agg_par_run_end(SiftAggParRun *r)
{
	if (r->attached)
		pg_atomic_write_u32(&r->hdr->aborted, 1);
	sift_agg_par_leave(r);
	if (r->local != NULL)
		r->eng->local_free(r->local);
	if (r->plocal != NULL)
		r->eng->local_free(r->plocal);
	if (r->rl != NULL)
		sift_radix_local_abort(r->rl);
	sift_agg_par_run_publish(r);
	pfree(r);
}

bool
sift_agg_par_next(SiftAggParRun *r, Datum *values, bool *isnull)
{
	switch ((SiftAggParStrategy) r->hdr->strategy)
	{
		case SAGG_P_TWO_STAGE:
			return sift_agg_par_two_stage_next(r, values, isnull);
		case SAGG_P_RADIX_GROUPED:
			return sift_agg_par_radix_next(r, values, isnull);
		case SAGG_P_RADIX_UNGROUPED_DIST:
			return sift_agg_par_dist_next(r, values, isnull);
		case SAGG_P_ROWS:
		case SAGG_P_SERIAL:
			break;
	}
	SIFT_INVARIANT(false, "a parallel run has a parallel strategy");
	return false;
}
