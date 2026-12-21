/*
 * agg/par/dsm.c - the shared block of the parallel Sift Aggregate: its layout in the DSM chunk of the node, and (PostgreSQL only) the five callbacks of a parallel custom scan that make it, attach to it,
 * reset it for a rescan and read its counters back before the segment is unmapped.
 *
 * The block is one allocation with offsets and no pointer (agg/par/par.h): the header with the barrier and the cache-line-isolated words, the parts of the scan, the staged deletes of the transaction, the morsel
 * queue, the coordinator of the partitions, a slot for the state each participant leaves (the distinct strategy) and the counters of every participant. The chunk the executor gives is aligned
 * to less than the two cache lines the morsel queue asks for, so the block is at the first such boundary of it; the size has the alignment to spare.
 */
#include "core/host.h"

#ifdef SIFT_TESTING
#include "miscadmin.h"
#include "core/test_phase.h"
#endif

#include "agg/par/par.h"
#include "core/memtrack.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"

#define BLOCK_ALIGN	SIFT_PAR_SHM_ALIGN
#define LINE(n)		TYPEALIGN(BLOCK_ALIGN, (n))

uint32
sift_agg_par_radix_parts(SiftAggParStrategy strategy, int nworkers)
{
	uint32		desired;
	uint64		hash_lim = get_hash_memory_limit();
	uint64		pool_bytes = Min(hash_lim / 2, (uint64) SIFT_RADIX_DSM_POOL_MAX_BYTES);
	uint32		pool_chunks = (uint32) Max(1, pool_bytes / SIFT_RADIX_CHUNK_SIZE);
	uint32		participants = (uint32) Max(1, nworkers + parallel_leader_participation);
	uint64		stage_budget = hash_lim / 2 / participants / 16;
	uint32		stage_parts = (uint32) Max(1, stage_budget / SIFT_RADIX_STAGE_MIN);
	uint32		cap = Min(pool_chunks, stage_parts);

	if (strategy == SAGG_P_RADIX_UNGROUPED_DIST)
		desired = pg_nextpower2_32(Min(Max((nworkers + 1) * 4, SIFT_MIN_RADIX_PARTS), SIFT_MAX_RADIX_PARTS));
	else
		desired = nworkers >= SIFT_PAR_WIDE_WORKERS ? SIFT_PAR_RADIX_PARTS_WIDE : SIFT_PAR_RADIX_PARTS;
	if (cap < desired)
		desired = pg_prevpower2_32(Max(cap, SIFT_MIN_RADIX_PARTS));
	return Max(desired, SIFT_MIN_RADIX_PARTS);
}

static uint32
dsm_chunks(uint32 max_chunks)
{
	return Min(Max(max_chunks, 1U), SIFT_RADIX_DSM_POOL_MAX_CHUNKS);
}

/* MEM[MEM-AGG-18]: parallel DSM chunk pool (coordinated against hash memory and capped at SIFT_RADIX_DSM_POOL_MAX_BYTES; overflow goes to temporary files) */
uint32
sift_agg_par_chunks(SiftAggParStrategy strategy, double expected_bytes)
{
	const double share = strategy == SAGG_P_TWO_STAGE ? 0.5 : 1.0;
	const double pool_cap = Min((double) get_hash_memory_limit(), (double) SIFT_RADIX_DSM_POOL_MAX_BYTES);
	const double capped = Min(expected_bytes * share, pool_cap);

	return dsm_chunks((uint32) Max(1.0, capped / SIFT_RADIX_CHUNK_SIZE));
}

static void
lay_out(const SiftAggParShape *sh, SiftAggParDsmHdr *h)
{
	const Size	participants = (Size) sh->nworkers + 1;
	Size		at = LINE(sizeof(SiftAggParDsmHdr));

	h->part_ref_bytes = sh->part_ref_bytes;
	h->parts_off = at;
	at = LINE(at + mul_size(sh->n_parts, sh->part_ref_bytes));
	h->staged_dead_off = at;
	at = LINE(at + mul_size((Size) sh->n_children + 1 + sh->n_staged_dead, sizeof(uint64)));
	h->morsel_off = at;
	at = LINE(at + sift_morsel_size(sh->n_parts));
	h->coord_off = at;
	if (sh->strategy != SAGG_P_ROWS)
		at = LINE(at + sift_par_coord_size_custom(dsm_chunks(sh->max_chunks)));
	h->plain_off = at;
	at = LINE(at + mul_size(participants, sh->plain_slot_bytes));
	h->dist_off = at;
	if (sh->strategy == SAGG_P_RADIX_UNGROUPED_DIST)
		at = LINE(at + mul_size(sh->n_dist, sizeof(SiftAggParDistTotal)));
	h->stats_off = at;
	at = LINE(at + mul_size(participants, sizeof(SiftAggParWorkerStats)));
	h->lookup_off = at;
	h->lookup_bytes = sh->lookup_bytes;
	h->total_bytes = LINE(at + sh->lookup_bytes);
}

Size
sift_agg_par_dsm_size(const SiftAggParShape *sh)
{
	SiftAggParDsmHdr h;

	lay_out(sh, &h);
	return h.total_bytes + BLOCK_ALIGN;
}

static uint64
window_bytes(bool rows, bool distinct)
{
	/* A distinct fold keeps a second plain state or a group-value cache. */
	const uint64 states = distinct ? 2 : 1;
	const uint64 input = SIFT_PAR_SCAN_BYTES + states * 2 * SIFT_PAR_MIN_SHARE_BYTES;

	/* One sixteenth of a slot is the radix writer's staging area. */
	return rows ? SIFT_PAR_MIN_SHARE_BYTES : input + (input + 14) / 15;
}

int
sift_agg_par_fit_workers(int workers, bool rows, bool distinct)
{
	const Size	budget = sift_mem_raw_bytes(rows ? SIFT_BUDGET_WORK_MEM : SIFT_BUDGET_HASH_MEM);
	const SiftAggParShape sh = {.strategy = rows ? SAGG_P_ROWS : SAGG_P_RADIX_GROUPED};
	const Size	fixed = sift_agg_par_dsm_size(&sh);
	const uint64 slots = budget > fixed ? (budget - fixed) / window_bytes(rows, distinct) : 0;

	if (slots <= parallel_leader_participation)
		return 0;
	return (int) Min((uint64) workers, slots - parallel_leader_participation);
}

static void
admit_bounds(const SiftAggParShape *sh, Size plan_window, Size *bytes_out, Size *pool_out,
			 Size *fixed_out, Size *min_pool_out, Size *priv_out, uint32 *consumers_out)
{
	const bool	rows = sh->strategy == SAGG_P_ROWS;
	const Size	bytes = add_size(sh->prefix_bytes, sift_agg_par_dsm_size(sh));
	const Size	pool = rows ? 0 : (Size) dsm_chunks(sh->max_chunks) * SIFT_RADIX_CHUNK_SIZE;
	const Size	fixed = add_size(bytes - pool, add_size(sh->shared_bytes, sh->leader_bytes));
	const uint32 consumers = sh->nworkers + parallel_leader_participation;
	const Size	priv = Max(mul_size(consumers, window_bytes(rows, sh->n_dist != 0)), plan_window);

	*bytes_out = bytes;
	*pool_out = pool;
	*fixed_out = fixed;
	*min_pool_out = rows ? 0 : SIFT_RADIX_CHUNK_SIZE;
	*priv_out = priv;
	*consumers_out = consumers;
}

bool
sift_agg_par_admit_fits(const SiftAggParShape *sh, Size plan_window)
{
	Size		bytes,
				pool,
				fixed,
				min_pool,
				priv;
	uint32		consumers;
	Size		available;

	if (sh->nworkers <= 0)
		return false;
	admit_bounds(sh, plan_window, &bytes, &pool, &fixed, &min_pool, &priv, &consumers);
	available = sh->mem_budget > fixed ? sh->mem_budget - fixed : 0;
	return available >= min_pool && available - min_pool >= priv;
}

Size
sift_agg_par_admit(SiftAggParShape *sh, Size plan_window)
{
	Size		bytes,
				pool,
				fixed,
				min_pool,
				private_bytes;
	uint32		consumers;
	Size		available;

	admit_bounds(sh, plan_window, &bytes, &pool, &fixed, &min_pool, &private_bytes, &consumers);
	sh->consumers = consumers;
	available = sh->mem_budget > fixed ? sh->mem_budget - fixed : 0;
	if (available < min_pool || available - min_pool < private_bytes)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("parallel aggregate cannot fit its shared state and %u participants in %zu bytes",
							   sh->consumers, (Size) sh->mem_budget),
						errhint("Raise work_mem or reduce max_parallel_workers_per_gather.")));
	if (sh->strategy == SAGG_P_RADIX_GROUPED)
	{
		/* Give the scan room to keep a full local table through the last
		 * accumulator slab resize when the partitions still fit alongside it;
		 * otherwise split available memory continuously so workers keep enough
		 * local pre-aggregation room instead of collapsing to window_bytes. */
		const Size stride = Max(sh->n_aggs, 1U) * sizeof(AggAcc);
		const Size table = SIFT_PAR_LOCAL_GROUPS * (sizeof(SiftAggSlot64) + 1 + stride + stride / 2);
		const Size local = table + SIFT_PAR_SCAN_BYTES + 2 * SIFT_PAR_MIN_SHARE_BYTES + sh->radix_nparts * SIFT_RADIX_STAGE;
		const Size complete = mul_size(sh->consumers, local);
		const Size output = mul_size(sh->consumers, SIFT_PAR_LOCAL_GROUPS * (stride + sizeof(SiftAggRecHdr)));

		if (complete <= available && available - complete >= Max(min_pool, output))
			private_bytes = Max(private_bytes, complete);
		else
		{
			const Size pool_reserve = Max(min_pool, available / 2);
			const Size share = available > pool_reserve ? available - pool_reserve : 0;

			private_bytes = Max(private_bytes, Min(complete, share));
		}
	}
	sh->max_chunks = Min(pool, available - private_bytes) / SIFT_RADIX_CHUNK_SIZE;
	if (sh->strategy != SAGG_P_ROWS && sh->radix_nparts > sh->max_chunks)
		sh->radix_nparts = pg_prevpower2_32(Max(sh->max_chunks, SIFT_MIN_RADIX_PARTS));
	return bytes - pool + (Size) sh->max_chunks * SIFT_RADIX_CHUNK_SIZE;
}

static void
init_shared_words(SiftAggParDsmHdr *h)
{
	BarrierInit(&h->phase_barrier, 0);
	pg_atomic_init_u32(&h->next_pid, 0);
	pg_atomic_init_u32(&h->keeper, 0);
	pg_atomic_init_u32(&h->final_emitter, 0);
	pg_atomic_init_u32(&h->escalated, 0);
	pg_atomic_init_u32(&h->overflow_risk, 0);
	pg_atomic_init_u32(&h->overflow_next_part, 0);
	pg_atomic_init_u32(&h->aborted, 0);
	pg_atomic_init_u64(&h->ring.total_recs, 0);
	pg_atomic_init_u64(&h->ring.total_bytes, 0);
	if (h->strategy == SAGG_P_RADIX_UNGROUPED_DIST)
		for (uint32 i = 0; i < h->n_dist; i++)
			pg_atomic_init_u64(sift_agg_par_dist_total(h, i), 0);
}

/* The block a worker finds in the chunk the leader initialized */
SiftAggParDsmHdr *
sift_agg_par_dsm_block(void *chunk)
{
	return (SiftAggParDsmHdr *) LINE(chunk);
}

#ifdef SIFT_TESTING
static void
admission_detach(dsm_segment *seg, Datum gate)
{
	elog(LOG, "ADMIT %d %d detach seg=%u", DatumGetInt32(gate), MyProcPid, dsm_segment_handle(seg));
}
#endif

SiftAggParDsmHdr *
sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules)
{
	SiftAggParDsmHdr *h = sift_agg_par_dsm_block(raw);

	Assert(sh->strategy != SAGG_P_SERIAL && sh->n_dist <= SIFT_PAR_MAX_DIST);
	memset(h, 0, sizeof(*h));
	lay_out(sh, h);
	memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off);
	h->magic = SIFT_AGG_PAR_DSM_MAGIC;
	h->strategy = (uint16) sh->strategy;
	h->nworkers_planned = (uint16) sh->nworkers;
	h->n_parts = sh->n_parts;
	h->n_staged_dead = sh->n_staged_dead;
	h->n_children = sh->n_children;
	h->n_aggs = sh->n_aggs;
	h->n_dist = sh->n_dist;
	const uint32 max_chunks = sh->strategy != SAGG_P_ROWS ? dsm_chunks(sh->max_chunks) : 0;

	h->radix_nparts = sh->radix_nparts;
	h->radix_max_chunks = max_chunks;
	h->plain_slot_bytes = sh->plain_slot_bytes;
	h->seg_handle = dsm_segment_handle(seg);
	h->ring.max_chunks = max_chunks;
	const Size	shared = h->total_bytes + BLOCK_ALIGN + sh->prefix_bytes + sh->shared_bytes;
	SiftParMemBudget *budget = &h->mem_budget;
	const Size	reserved = shared + sh->leader_bytes;
	const bool	initialized = sift_par_budget_init(budget, sh->nworkers == 0 ? Max(sh->mem_budget, reserved) : sh->mem_budget, reserved);

	SIFT_INVARIANT(initialized, "the admitted aggregate layout fits its budget");
	budget->leader_bytes = sh->leader_bytes;
	budget->slots = sh->nworkers == 0 ? 0 : sh->consumers;
	budget->slot_bytes = sh->nworkers == 0 ? 0 : sh->strategy == SAGG_P_ROWS ?
		sift_par_budget_worker_limit(budget, budget->slots, SIFT_PAR_MIN_SHARE_BYTES) : sift_agg_par_worker_budget(h);
	init_shared_words(h);
	sift_morsel_init(sift_agg_par_morsels(h), sh->n_parts, granules, (uint32) sh->nworkers + 1);
	if (sh->strategy != SAGG_P_ROWS)
	{
		SiftParCoord *coord = sift_par_coord_init_custom((char *) h + h->coord_off, seg, sh->radix_nparts,
														max_chunks, sh->nworkers, SIFT_PAR_LOCAL_GROUPS);

		coord->stage_cap = TYPEALIGN_DOWN(8, Max(SIFT_RADIX_STAGE_MIN,
												 Min(SIFT_RADIX_STAGE, budget->slot_bytes / 16 / sh->radix_nparts)));
	}
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
	{
		on_dsm_detach(seg, admission_detach, Int32GetDatum(sift_test_phase_gate));
		elog(LOG, "ADMIT %d %d layout seg=%u gen=%u plan=%u strategy=%u bound=" UINT64_FORMAT
			 " shared=%zu align=%zu header=%zu refs=%zu dead=%zu queue=%zu coord=%zu pool=" UINT64_FORMAT
			 " plain=%zu dist=%zu stats=%zu lookup=%zu",
			 sift_test_phase_gate, MyProcPid, h->seg_handle, h->rescan_gen, h->nworkers_planned, h->strategy,
			 h->mem_budget.total_budget, h->total_bytes + BLOCK_ALIGN, (Size) BLOCK_ALIGN,
			 h->parts_off, h->staged_dead_off - h->parts_off, h->morsel_off - h->staged_dead_off,
			 h->coord_off - h->morsel_off, h->plain_off - h->coord_off,
			 (uint64) max_chunks * SIFT_RADIX_CHUNK_SIZE, h->dist_off - h->plain_off,
			 h->stats_off - h->dist_off, h->lookup_off - h->stats_off, h->total_bytes - h->lookup_off);
	}
#endif
	return h;
}

/* A rescan: the scan starts again from the same parts. The files of the scan before it are gone and the new ones carry the next generation in their names. */
void
sift_agg_par_dsm_reinit(SiftAggParDsmHdr *h, const uint32 *granules)
{
	SiftParMemBudget *budget = &h->mem_budget;

	const bool	reset = sift_par_budget_reset(budget);

	SIFT_INVARIANT(reset, "the previous scan released its grants");
	budget->slots = h->nworkers_planned + parallel_leader_participation;
	h->rescan_gen = budget->generation;
	memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off);
	init_shared_words(h);
	sift_morsel_init(sift_agg_par_morsels(h), h->n_parts, granules, (uint32) h->nworkers_planned + 1);
	if (h->strategy != SAGG_P_ROWS)
		sift_par_coord_reset(sift_agg_par_coord(h));
}
