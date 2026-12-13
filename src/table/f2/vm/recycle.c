/*
 * table/f2/vm/recycle.c - DSM/DSA-backed free virtual block recycling pool for sift_table.
 *
 * When VACUUM completes dead-TID index cleanup and compacts/drops dead parts, any closed
 * vblock below plan->floor that holds zero rows across all parts, slabs, pending deletes,
 * and column deltas can be safely recycled. Recycling reuses vblocks before bumping
 * Block-0 next_vblock, preventing monotonic visibility map (VM) bloat under sustained DML.
 *
 * Concurrency invariants:
 *   1. Pools are stored in a RelFileLocator-keyed dynamic SiftShmDHash (no 64-slot collision
 *      eviction across relations) and dropped on DROP / TRUNCATE / REINDEX / DROP DATABASE.
 *   2. recycle_sweep clears stale VM bits strictly BEFORE pushing free vblocks into the pool.
 *   3. recycle_pop records an in-flight checkout reservation atomically under the dhash shard
 *      lock BEFORE returning; callers clear the reservation via recycle_confirm ONLY AFTER
 *      sift_tbl_vm_lease_set() publishes the active lease. recycle_push and recycle_sweep
 *      exclude all reserved ranges and abort stale sweeps when pop_gen advances concurrently.
 */
#include "postgres.h"

#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "utils/rel.h"

#include "core/shm/dsmreg.h"
#include "core/hash.h"
#include "core/shm/budget.h"
#include "core/shm/dhash.h"
#include "core/shm/manifest.h"
#include "table/f2/vm/vm.h"

#define SIFT_VBLK_DSM_NAME		"sift_vblk_recycle_2"
#define SIFT_VBLK_TRANCHE		"SiftVblkRecycle"
#define SIFT_VBLK_RUNS_PER_REL	128
#define SIFT_VBLK_MAX_RESV		64

typedef struct SiftVblkRun
{
	BlockNumber lo;
	uint32		count;
} SiftVblkRun;

typedef struct SiftVblkResv
{
	BlockNumber lo;
	uint32		count;
	uint64		token;
} SiftVblkResv;

typedef struct SiftVblkRelPool
{
	uint64		pop_gen;		/* monotonic per-relation pop counter to detect stale sweeps */
	uint64		next_token;		/* monotonic per-relation reservation token generator */
	uint16		nruns;
	uint16		nresv;
	uint32		pad;
	SiftVblkRun runs[SIFT_VBLK_RUNS_PER_REL];
	SiftVblkResv resv[SIFT_VBLK_MAX_RESV];
} SiftVblkRelPool;

typedef struct SiftVblkRecycleShm
{
	int			tranche;
	SiftShmDHashCtrl pools;
} SiftVblkRecycleShm;

static SiftVblkRecycleShm *recycle_ctrl;
static bool recycle_tried;
static SiftShmDHashLocal recycle_loc;

/* Backend-local active checkout so before_shmem_exit never leaks a reservation on FATAL */
static bool active_resv;
static RelFileLocator active_resv_loc;
static uint64 active_resv_token;
static bool exit_hooked;

static inline uint64
recycle_hash64(const RelFileLocator *loc)
{
	uint64		k = ((uint64) loc->dbOid << 32) | loc->spcOid;

	return sift_fmix64(sift_fold64(k, loc->relNumber));
}

static void
recycle_shm_init(SIFT_DSM_INIT_ARGS)
{
	SiftVblkRecycleShm *s = (SiftVblkRecycleShm *) ptr;

	memset(s, 0, sizeof(*s));
	s->tranche = sift_tranche_new(SIFT_VBLK_TRANCHE);
	sift_shm_dhash_ctrl_init(&s->pools, s->tranche, sizeof(RelFileLocator), sizeof(SiftVblkRelPool));
}

static SiftVblkRecycleShm *
recycle_shm(bool create)
{
	if (recycle_ctrl == NULL && (create || !recycle_tried))
	{
		void	   *raw;

		if (create)
		{
			/* MEM[MEM-SHM-12]: DSM/DSA vblock recycle registry sift_vblk_recycle_2 */
			raw = sift_dsm_try(SIFT_VBLK_DSM_NAME, sizeof(SiftVblkRecycleShm), recycle_shm_init);
			recycle_tried = true;
		}
		else
			raw = sift_dsm_find(SIFT_VBLK_DSM_NAME, NULL);
		if (raw != NULL)
		{
			recycle_ctrl = (SiftVblkRecycleShm *) raw;
			sift_tranche_register(recycle_ctrl->tranche, SIFT_VBLK_TRANCHE);
		}
	}
	return recycle_ctrl;
}

static bool
recycle_attach(bool create)
{
	SiftVblkRecycleShm *s = recycle_shm(create);

	if (s == NULL)
		return false;
	if (recycle_loc.area != NULL && recycle_loc.ctrl == &s->pools)
		return true;
	return sift_shm_dhash_attach(&recycle_loc, &s->pools, create, "sift cache vblock recycle");
}

static void
recycle_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	if (active_resv)
	{
		RelFileLocator loc = active_resv_loc;
		uint64		tok = active_resv_token;

		active_resv = false;
		sift_tbl_vm_recycle_confirm(&loc, tok);
	}
}

static void
pool_insert_run_raw(SiftVblkRelPool *p, BlockNumber lo, uint32 count)
{
	uint64		mlo = (uint64) lo;
	uint64		mhi = mlo + count;
	uint32		mcount;

	if (count == 0)
		return;
	/* Coalesce or deduplicate against ALL overlapping or adjacent runs */
	for (int i = 0; i < p->nruns; i++)
	{
		uint64		rlo = p->runs[i].lo;
		uint64		rhi = rlo + p->runs[i].count;

		if (rlo <= mhi && rhi >= mlo)
		{
			mlo = Min(mlo, rlo);
			mhi = Max(mhi, rhi);
			p->runs[i] = p->runs[--p->nruns];
			i--;
		}
	}
	mcount = (uint32) Min(mhi - mlo, (uint64) PG_UINT32_MAX);
	if (p->nruns < SIFT_VBLK_RUNS_PER_REL)
		p->runs[p->nruns++] = (SiftVblkRun) {.lo = (BlockNumber) mlo,.count = mcount};
	else
	{
		int			smallest = 0;

		for (int i = 1; i < p->nruns; i++)
			if (p->runs[i].count < p->runs[smallest].count)
				smallest = i;
		if (mcount > p->runs[smallest].count)
			p->runs[smallest] = (SiftVblkRun) {.lo = (BlockNumber) mlo,.count = mcount};
	}
}

/* Push [lo, lo + count) excluding any sub-ranges currently held in p->resv[] (shard lock held). */
static void
pool_push_excluding_resv(SiftVblkRelPool *p, uint64 lo, uint64 hi)
{
	if (lo >= hi)
		return;
	for (int i = 0; i < p->nresv; i++)
	{
		uint64		rlo = p->resv[i].lo;
		uint64		rhi = rlo + p->resv[i].count;

		if (hi <= rlo || lo >= rhi)
			continue;
		if (lo < rlo)
			pool_push_excluding_resv(p, lo, rlo);
		if (hi > rhi)
			pool_push_excluding_resv(p, rhi, hi);
		return;
	}
	pool_insert_run_raw(p, (BlockNumber) lo, (uint32) Min(hi - lo, (uint64) PG_UINT32_MAX));
}

typedef struct PopArg
{
	uint64		want;
	uint64		min_want;
	BlockNumber out;
	uint32		take;
	uint64		token;
} PopArg;

static void
pop_mutate_cb(void *val, bool created pg_attribute_unused(), void *arg)
{
	SiftVblkRelPool *p = val;
	PopArg	   *a = arg;
	int			best = -1;

	a->out = InvalidBlockNumber;
	a->take = 0;
	a->token = 0;
	if (p->nruns == 0 || p->nresv >= SIFT_VBLK_MAX_RESV)
		return;
	/* Prefer lowest vblock run satisfying min_want to keep VM prefix compact */
	for (int i = 0; i < p->nruns; i++)
		if ((uint64) p->runs[i].count >= a->min_want &&
			(best < 0 || p->runs[i].lo < p->runs[best].lo))
			best = i;
	if (best < 0)
		return;
	a->out = p->runs[best].lo;
	a->take = (uint32) Min(a->want, (uint64) p->runs[best].count);
	if (a->take < p->runs[best].count)
	{
		p->runs[best].lo += a->take;
		p->runs[best].count -= a->take;
	}
	else
	{
		p->runs[best] = p->runs[p->nruns - 1];
		p->nruns--;
	}
	p->pop_gen++;
	a->token = ++p->next_token;
	if (a->token == 0)
		a->token = ++p->next_token;
	if (p->nresv < SIFT_VBLK_MAX_RESV)
		p->resv[p->nresv++] = (SiftVblkResv) {.lo = a->out,.count = a->take,.token = a->token};
}

BlockNumber
sift_tbl_vm_recycle_pop(Relation rel, uint64 want, uint64 min_want, uint64 *got, uint64 *resv_token)
{
	PopArg		arg = {.want = want,.min_want = Max(min_want, (uint64) 1),.out = InvalidBlockNumber};

	*got = 0;
	if (resv_token != NULL)
		*resv_token = 0;
	if (want == 0 || rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return InvalidBlockNumber;
	if (!recycle_attach(false))
		return InvalidBlockNumber;
	if (!exit_hooked)
	{
		sift_shm_register_before_exit(recycle_exit_cb, (Datum) 0);
		exit_hooked = true;
	}
	(void) sift_shm_dhash_mutate(&recycle_loc, &rel->rd_locator, recycle_hash64(&rel->rd_locator),
								 false, pop_mutate_cb, &arg, NULL);
	if (arg.out != InvalidBlockNumber && arg.take > 0)
	{
		active_resv = true;
		active_resv_loc = rel->rd_locator;
		active_resv_token = arg.token;
		if (resv_token != NULL)
			*resv_token = arg.token;
		*got = arg.take;
	}
	return arg.out;
}

static void
confirm_mutate_cb(void *val, bool created pg_attribute_unused(), void *arg)
{
	SiftVblkRelPool *p = val;
	uint64		token = *(const uint64 *) arg;

	for (int i = 0; i < p->nresv; i++)
		if (p->resv[i].token == token)
		{
			p->resv[i] = p->resv[p->nresv - 1];
			p->nresv--;
			return;
		}
}

void
sift_tbl_vm_recycle_confirm(const RelFileLocator *loc, uint64 resv_token)
{
	if (resv_token == 0)
		return;
	if (active_resv && active_resv_token == resv_token && RelFileLocatorEquals(active_resv_loc, *loc))
		active_resv = false;
	if (!recycle_attach(false))
		return;
	(void) sift_shm_dhash_mutate(&recycle_loc, loc, recycle_hash64(loc), false, confirm_mutate_cb, &resv_token, NULL);
}

uint64
sift_tbl_vm_recycle_gen(Relation rel)
{
	SiftVblkRelPool snap;

	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !recycle_attach(false))
		return 0;
	if (!sift_shm_dhash_lookup_copy(&recycle_loc, &rel->rd_locator, recycle_hash64(&rel->rd_locator), &snap))
		return 0;
	return snap.pop_gen;
}

static void
drain_runs_mutate_cb(void *val, bool created pg_attribute_unused(), void *arg pg_attribute_unused())
{
	SiftVblkRelPool *p = val;

	p->nruns = 0;
}

/* Drop idle recycled runs before an orphan sweep so no concurrent inserter can pop a vblock below plan.floor during index_bulk_delete. */
void
sift_tbl_vm_recycle_drain_runs(Relation rel)
{
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !recycle_attach(false))
		return;
	(void) sift_shm_dhash_mutate(&recycle_loc, &rel->rd_locator, recycle_hash64(&rel->rd_locator),
								 false, drain_runs_mutate_cb, NULL, NULL);
}

/* Clamp floor below any in-flight recycle checkout whose TID lease has not yet been published. */
void
sift_tbl_vm_recycle_resv_floor(Relation rel, uint64 *floor)
{
	SiftVblkRelPool snap;

	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !recycle_attach(false))
		return;
	if (!sift_shm_dhash_lookup_copy(&recycle_loc, &rel->rd_locator, recycle_hash64(&rel->rd_locator), &snap))
		return;
	for (int i = 0; i < snap.nresv; i++)
		if (snap.resv[i].count > 0 && (uint64) snap.resv[i].lo < *floor)
			*floor = (uint64) snap.resv[i].lo;
}

void
sift_tbl_vm_recycle_drop_rel(const RelFileLocator *loc)
{
	if (active_resv && RelFileLocatorEquals(active_resv_loc, *loc))
		active_resv = false;
	if (!recycle_attach(false))
		return;
	(void) sift_shm_dhash_delete(&recycle_loc, loc, recycle_hash64(loc));
}

static bool
recycle_match_db(const void *key, const void *val pg_attribute_unused(), void *arg)
{
	return ((const RelFileLocator *) key)->dbOid == *(const Oid *) arg;
}

void
sift_tbl_vm_recycle_drop_db(Oid db)
{
	if (active_resv && active_resv_loc.dbOid == db)
		active_resv = false;
	if (!recycle_attach(false))
		return;
	(void) sift_shm_dhash_delete_if(&recycle_loc, recycle_match_db, &db);
}

void
sift_tbl_vm_recycle_init(void)
{
	sift_shm_manifest_register_invalidator(sift_tbl_vm_recycle_drop_rel, sift_tbl_vm_recycle_drop_db);
}

static int
range_cmp(const void *a, const void *b)
{
	const SiftVmClearRange *x = a,
			   *y = b;

	if (x->lo != y->lo)
		return x->lo < y->lo ? -1 : 1;
	return x->hi < y->hi ? -1 : x->hi > y->hi;
}

typedef struct PushBatchArg
{
	uint64		pop_gen_start;
	const SiftVmClearRange *gaps;
	int			ngaps;
} PushBatchArg;

static void
push_batch_mutate_cb(void *val, bool created pg_attribute_unused(), void *arg)
{
	SiftVblkRelPool *p = val;
	const PushBatchArg *a = arg;

	/* Recheck pop_gen atomically under shard lock so a concurrent checkout+confirm cannot be re-pushed */
	if (p->pop_gen != a->pop_gen_start)
		return;
	for (int i = 0; i < a->ngaps; i++)
		pool_push_excluding_resv(p, (uint64) a->gaps[i].lo, (uint64) a->gaps[i].hi + 1);
}

static void
flush_sweep_batch(Relation rel, uint64 pop_gen_start, SiftVmClearRange *gaps, int ngaps)
{
	PushBatchArg arg = {.pop_gen_start = pop_gen_start,.gaps = gaps,.ngaps = ngaps};

	if (ngaps <= 0)
		return;
	/* Abort stale sweep if a concurrent inserter popped a recycled vblock since plan_relation began */
	if (sift_tbl_vm_recycle_gen(rel) != pop_gen_start)
		return;
	/* CRITICAL: clear stale VM bits strictly BEFORE pushing gaps into DSM so no concurrent inserter's live VM bits are wiped */
	if (sift_tbl_vm_active(rel))
		sift_tbl_vm_clear_ranges(rel, gaps, ngaps);
	if (!recycle_attach(true))
		return;
	(void) sift_shm_dhash_mutate(&recycle_loc, &rel->rd_locator, recycle_hash64(&rel->rd_locator),
								 true, push_batch_mutate_cb, &arg, NULL);
}

/*
 * Sweeps [0, limit) against occupied vblock intervals (clean + unfit) + active checkout
 * reservations, clears stale VM bits first, and then pushes empty gaps into the recycle pool.
 */
void
sift_tbl_vm_recycle_sweep(Relation rel, uint64 limit, uint64 pop_gen_start, SiftVmClearRange *occ, int nocc)
{
	uint64		now_floor = limit;
	uint64		cur = 0;
	SiftVblkRelPool snap;
	SiftVmClearRange *merged = occ;
	int			nmerged = nocc;
	bool		merged_alloc = false;
	SiftVmClearRange gaps[SIFT_VBLK_RUNS_PER_REL];
	int			ngaps = 0;

	if (limit == 0 || rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return;
	if (sift_shm_tid_lease_floor(&rel->rd_locator, limit, &now_floor))
		limit = Min(limit, now_floor);
	if (limit == 0 || sift_tbl_vm_recycle_gen(rel) != pop_gen_start)
		return;
	/* Exclude any vblocks currently checked out in resv[] before clearing VM bits */
	if (recycle_attach(false) &&
		sift_shm_dhash_lookup_copy(&recycle_loc, &rel->rd_locator, recycle_hash64(&rel->rd_locator), &snap) &&
		snap.nresv > 0)
	{
		if (snap.pop_gen != pop_gen_start)
			return;
		/* check-memory: allow occupied intervals + at most SIFT_VBLK_MAX_RESV active checkout reservations */
		merged = palloc((Size) (nocc + snap.nresv) * sizeof(SiftVmClearRange));
		merged_alloc = true;
		if (nocc > 0)
			memcpy(merged, occ, (Size) nocc * sizeof(SiftVmClearRange));
		for (int i = 0; i < snap.nresv; i++)
			if (snap.resv[i].count > 0)
				merged[nmerged++] = (SiftVmClearRange) {.lo = snap.resv[i].lo,.hi = snap.resv[i].lo + snap.resv[i].count - 1};
	}
	if (nmerged > 1)
		qsort(merged, nmerged, sizeof(SiftVmClearRange), range_cmp);
	for (int i = 0; i < nmerged && cur < limit; i++)
	{
		if ((uint64) merged[i].lo > cur)
		{
			uint64		gap_hi = Min((uint64) merged[i].lo, limit) - 1;
			uint32		cnt = (uint32) Min(gap_hi - cur + 1, (uint64) PG_UINT32_MAX);

			gaps[ngaps++] = (SiftVmClearRange) {.lo = (BlockNumber) cur,.hi = (BlockNumber) (cur + cnt - 1)};
			if (ngaps == SIFT_VBLK_RUNS_PER_REL)
			{
				flush_sweep_batch(rel, pop_gen_start, gaps, ngaps);
				ngaps = 0;
			}
		}
		if ((uint64) merged[i].hi + 1 > cur)
			cur = (uint64) merged[i].hi + 1;
	}
	if (cur < limit)
	{
		uint32		cnt = (uint32) Min(limit - cur, (uint64) PG_UINT32_MAX);

		gaps[ngaps++] = (SiftVmClearRange) {.lo = (BlockNumber) cur,.hi = (BlockNumber) (cur + cnt - 1)};
	}
	flush_sweep_batch(rel, pop_gen_start, gaps, ngaps);
	if (merged_alloc)
		pfree(merged);
}
