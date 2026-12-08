/*
 * agg/par/dsm.c - the shared block of the parallel Sift Aggregate: its layout in the DSM chunk of the node, and (PostgreSQL only) the five callbacks of a parallel custom scan that make it, attach to it,
 * reset it for a rescan and read its counters back before the segment is unmapped.
 *
 * The block is one allocation with offsets and no pointer (agg/par/par.h): the header with the barrier and the cache-line-isolated words, the parts of the scan, the staged deletes of the transaction, the morsel
 * queue, the coordinator of the partitions, a slot for the state each participant leaves (the distinct strategy) and the counters of every participant. The chunk the executor gives is aligned
 * to less than the two cache lines the morsel queue asks for, so the block is at the first such boundary of it; the size has the alignment to spare.
 */
#include "core/host.h"

#include "agg/par/par.h"
#include "port/pg_bitutils.h"

#define BLOCK_ALIGN	SIFT_PAR_SHM_ALIGN
#define LINE(n)		TYPEALIGN(BLOCK_ALIGN, (n))

uint32
sift_agg_par_radix_parts(SiftAggParStrategy strategy, int nworkers)
{
	if (strategy == SAGG_P_RADIX_UNGROUPED_DIST)
		return pg_nextpower2_32(Min(Max((nworkers + 1) * 4, SIFT_MIN_RADIX_PARTS), SIFT_MAX_RADIX_PARTS));
	return nworkers >= SIFT_PAR_WIDE_WORKERS ? SIFT_PAR_RADIX_PARTS_WIDE : SIFT_PAR_RADIX_PARTS;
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
	sift_par_budget_init(&h->mem_budget,
						 sh->mem_budget > 0 ? sh->mem_budget : ((uint64) 4 << 20),
						 (uint64) max_chunks * SIFT_RADIX_CHUNK_SIZE);
	init_shared_words(h);
	sift_morsel_init(sift_agg_par_morsels(h), sh->n_parts, granules, (uint32) sh->nworkers + 1);
	if (sh->strategy != SAGG_P_ROWS)
		sift_par_coord_init_custom((char *) h + h->coord_off, seg, sh->radix_nparts, max_chunks, sh->nworkers, SIFT_PAR_LOCAL_GROUPS);
	return h;
}

/* A rescan: the scan starts again from the same parts. The files of the scan before it are gone and the new ones carry the next generation in their names. */
void
sift_agg_par_dsm_reinit(SiftAggParDsmHdr *h, const uint32 *granules)
{
	const uint64 total_budget = h->mem_budget.total_budget;
	const uint64 reserved = (uint64) h->radix_max_chunks * SIFT_RADIX_CHUNK_SIZE;

	memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off);
	sift_par_budget_init(&h->mem_budget, total_budget, reserved);
	init_shared_words(h);
	sift_morsel_init(sift_agg_par_morsels(h), h->n_parts, granules, (uint32) h->nworkers_planned + 1);
	if (h->strategy != SAGG_P_ROWS)
	{
		sift_par_coord_reset(sift_agg_par_coord(h));
		h->rescan_gen = sift_agg_par_coord(h)->rescan_gen;
	}
}
