/*
 * table/f2/vm/recycle.c - DSM-backed free virtual block recycling pool for sift_table.
 *
 * When VACUUM completes dead-TID index cleanup and compacts/drops dead parts, any closed
 * vblock below plan->floor that holds zero rows across all parts, slabs, pending deletes,
 * and column deltas can be safely recycled. Recycling reuses vblocks before bumping
 * Block-0 next_vblock, preventing monotonic visibility map (VM) bloat under sustained DML.
 */
#include "postgres.h"

#include "storage/lwlock.h"
#include "utils/rel.h"

#include "col/dsmreg.h"
#include "core/hash.h"
#include "table/f2/vm/vm.h"

#define SIFT_VBLK_DSM_NAME		"sift_vblk_recycle_1"
#define SIFT_VBLK_TRANCHE		"SiftVblkRecycle"
#define SIFT_VBLK_REL_SLOTS		64
#define SIFT_VBLK_RUNS_PER_REL	128

typedef struct SiftVblkRun
{
	BlockNumber lo;
	uint32		count;
} SiftVblkRun;

typedef struct SiftVblkRelPool
{
	LWLock		lock;
	RelFileLocator loc;
	uint16		nruns;
	uint16		pad;
	SiftVblkRun runs[SIFT_VBLK_RUNS_PER_REL];
} SiftVblkRelPool;

typedef struct SiftVblkRecycleShm
{
	int			tranche;
	SiftVblkRelPool slot[SIFT_VBLK_REL_SLOTS];
} SiftVblkRecycleShm;

static void
recycle_shm_init(SIFT_DSM_INIT_ARGS)
{
	SiftVblkRecycleShm *s = (SiftVblkRecycleShm *) ptr;

	memset(s, 0, sizeof(*s));
	s->tranche = sift_tranche_new(SIFT_VBLK_TRANCHE);
	for (int i = 0; i < SIFT_VBLK_REL_SLOTS; i++)
		LWLockInitialize(&s->slot[i].lock, s->tranche);
}

static SiftVblkRecycleShm *
recycle_shm(void)
{
	static SiftVblkRecycleShm *s;

	if (s == NULL)
	{
		/* MEM[MEM-SHM-12]: DSM vblock recycle ring sift_vblk_recycle_1 (fixed) */
		s = sift_dsm_try(SIFT_VBLK_DSM_NAME, sizeof(SiftVblkRecycleShm), recycle_shm_init);
		if (s != NULL)
			sift_tranche_register(s->tranche, SIFT_VBLK_TRANCHE);
	}
	return s;
}

static SiftVblkRelPool *
pool_for(SiftVblkRecycleShm *s, const RelFileLocator *loc)
{
	uint64		h = ((uint64) loc->dbOid << 32) ^ ((uint64) loc->relNumber * UINT64CONST(0x9E3779B97F4A7C15));

	return &s->slot[sift_fmix64(h) % SIFT_VBLK_REL_SLOTS];
}

void
sift_tbl_vm_recycle_push(Relation rel, BlockNumber lo, uint32 count)
{
	SiftVblkRecycleShm *s;
	SiftVblkRelPool *p;
	uint64		end = (uint64) lo + count;

	if (count == 0 || rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return;
	if ((s = recycle_shm()) == NULL)
		return;
	p = pool_for(s, &rel->rd_locator);
	LWLockAcquire(&p->lock, LW_EXCLUSIVE);
	if (!RelFileLocatorEquals(p->loc, rel->rd_locator))
	{
		p->loc = rel->rd_locator;
		p->nruns = 0;
	}
	/* Coalesce or deduplicate against existing runs */
	for (int i = 0; i < p->nruns; i++)
	{
		uint64		rlo = p->runs[i].lo;
		uint64		rhi = rlo + p->runs[i].count;

		if (lo >= rlo && end <= rhi)
		{
			LWLockRelease(&p->lock);
			return;
		}
		if (lo == rhi)
		{
			p->runs[i].count += count;
			LWLockRelease(&p->lock);
			return;
		}
		if (end == rlo)
		{
			p->runs[i].lo = lo;
			p->runs[i].count += count;
			LWLockRelease(&p->lock);
			return;
		}
	}
	if (p->nruns < SIFT_VBLK_RUNS_PER_REL)
		p->runs[p->nruns++] = (SiftVblkRun) {.lo = lo,.count = count};
	else if (count > p->runs[0].count)
		p->runs[0] = (SiftVblkRun) {.lo = lo,.count = count};
	LWLockRelease(&p->lock);
}

BlockNumber
sift_tbl_vm_recycle_pop(Relation rel, uint64 want, uint64 *got)
{
	SiftVblkRecycleShm *s;
	SiftVblkRelPool *p;
	BlockNumber out = InvalidBlockNumber;
	uint32		take = 0;

	*got = 0;
	if (want == 0 || rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return InvalidBlockNumber;
	if ((s = recycle_shm()) == NULL)
		return InvalidBlockNumber;
	p = pool_for(s, &rel->rd_locator);
	LWLockAcquire(&p->lock, LW_EXCLUSIVE);
	if (RelFileLocatorEquals(p->loc, rel->rd_locator) && p->nruns > 0)
	{
		int			best = p->nruns - 1;

		/* Prefer lowest vblock run to keep VM prefix compact */
		for (int i = 0; i < p->nruns; i++)
			if (p->runs[i].lo < p->runs[best].lo)
				best = i;
		out = p->runs[best].lo;
		take = (uint32) Min(want, (uint64) p->runs[best].count);
		if (take < p->runs[best].count)
		{
			p->runs[best].lo += take;
			p->runs[best].count -= take;
		}
		else
		{
			p->runs[best] = p->runs[p->nruns - 1];
			p->nruns--;
		}
	}
	LWLockRelease(&p->lock);
	if (out != InvalidBlockNumber && take > 0)
	{
		if (sift_tbl_vm_active(rel))
		{
			SiftVmClearRange r = {.lo = out,.hi = out + take - 1};

			sift_tbl_vm_clear_ranges(rel, &r, 1);
		}
		*got = take;
	}
	return out;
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

/*
 * Sweeps [0, limit) against occupied vblock intervals (clean + unfit) and pushes empty
 * gaps into the recycle ring, clearing any stale VM bits on those empty vblocks first.
 */
void
sift_tbl_vm_recycle_sweep(Relation rel, uint64 limit, SiftVmClearRange *occ, int nocc)
{
	uint64		cur = 0;
	SiftVmClearRange clears[SIFT_VBLK_RUNS_PER_REL];
	int			nclears = 0;

	if (limit == 0 || rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return;
	if (nocc > 1)
		qsort(occ, nocc, sizeof(SiftVmClearRange), range_cmp);
	for (int i = 0; i < nocc && cur < limit; i++)
	{
		if ((uint64) occ[i].lo > cur)
		{
			uint64		gap_hi = Min((uint64) occ[i].lo, limit) - 1;
			uint32		cnt = (uint32) Min(gap_hi - cur + 1, (uint64) PG_UINT32_MAX);

			if (nclears < SIFT_VBLK_RUNS_PER_REL)
				clears[nclears++] = (SiftVmClearRange) {.lo = (BlockNumber) cur,.hi = (BlockNumber) (cur + cnt - 1)};
			sift_tbl_vm_recycle_push(rel, (BlockNumber) cur, cnt);
		}
		if ((uint64) occ[i].hi + 1 > cur)
			cur = (uint64) occ[i].hi + 1;
	}
	if (cur < limit)
	{
		uint32		cnt = (uint32) Min(limit - cur, (uint64) PG_UINT32_MAX);

		if (nclears < SIFT_VBLK_RUNS_PER_REL)
			clears[nclears++] = (SiftVmClearRange) {.lo = (BlockNumber) cur,.hi = (BlockNumber) (cur + cnt - 1)};
		sift_tbl_vm_recycle_push(rel, (BlockNumber) cur, cnt);
	}
	if (nclears > 0 && sift_tbl_vm_active(rel))
		sift_tbl_vm_clear_ranges(rel, clears, nclears);
}
