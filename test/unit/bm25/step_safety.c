/*
 * test/unit/bm25/step_safety.c - C7 (MergeSel busycap growth across merge_once retries)
 * and H12b (pack_doc huge allocation past MaxAllocSize).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

Oid			MyDatabaseId = 1;
int			temp_file_limit = -1;

#include "core/sift.h"

/* Stubs for merge_once retry loop (C7) */
static SiftOptions stub_opts = {
	.write_buffer_limit = 1024,
	.merge_fanin = 4,
	.dead_rewrite_pct = 50,
	.vacuum_segments = 2,
};

static const SiftOptions *
test_sift_index_options(Relation index)
{
	return &stub_opts;
}

#define sift_index_options test_sift_index_options
#include "bm25/step.c"
#undef sift_index_options

static int	dir_read_calls;
static int	claim_calls;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) 64 * 1024 * 1024;
}

int
sift_merge_range_workers(void)
{
	return 0;
}

bool
sift_store_meta_has_flag(Relation index, uint32 flag)
{
	return false;
}

SiftDirSnapshot *
sift_dir_read(Relation index)
{
	/*
	 * Always returns 4 immutable segments (so snap->nsegs never exceeds sel->cap == 4),
	 * rotating generations on each read so concurrent workers keep claiming new gens.
	 */
	int			nsegs = 4;
	SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + nsegs * sizeof(SiftSegEntry));
	uint64		base = (uint64) dir_read_calls++ * 10 + 1;

	snap->nsegs = nsegs;
	for (int i = 0; i < nsegs; i++)
	{
		snap->segs[i].gen = base + i;
		snap->segs[i].kind = SIFT_SEG_IMMUTABLE;
		snap->segs[i].bytes = 4096;
	}
	return snap;
}

SiftDirSnapshot *
sift_dir_copy(const SiftDirSnapshot *src)
{
	Size		sz = sizeof(SiftDirSnapshot) + src->nsegs * sizeof(SiftSegEntry);
	SiftDirSnapshot *dst = palloc(sz);

	memcpy(dst, src, sz);
	return dst;
}

void
sift_dir_free(SiftDirSnapshot *snap)
{
	if (snap->chain != NULL)
		pfree(snap->chain);
	pfree(snap);
}

int
sift_merge_pick(Relation index, const SiftMergePolicy *pol, const SiftDirSnapshot *snap, bool force, SiftSegEntry *out)
{
	int			n = 0;

	/* Stop after 4 rounds (16 busy generations > initial sel->cap of 4) */
	if (dir_read_calls > 4)
		return 0;
	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
			out[n++] = snap->segs[i];
	return n >= 2 ? n : 0;
}

LockAcquireResult
LockAcquire(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock, bool dontWait)
{
	claim_calls++;
	return LOCKACQUIRE_NOT_AVAIL;
}

bool
LockRelease(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock)
{
	return true;
}

static void
check_merge_busy_grow(void *arg)
{
	RelationData fake = {0};
	uint64		busy = 0;
	bool		cut = false;
	SiftStepResult r;

	fake.rd_id = 42;
	dir_read_calls = 0;
	claim_calls = 0;
	r = merge_once(&fake, false, SIFT_GOAL_ANY, false, &busy, &cut);
	SIFT_CHECKF(r == SIFT_STEP_IDLE, "expected SIFT_STEP_IDLE, got %d", (int) r);
	SIFT_CHECKF(busy == 1, "expected first busy gen 1, got %llu", (unsigned long long) busy);
	SIFT_CHECKF(claim_calls == 16, "expected 16 claim attempts across 4 retries, got %d", claim_calls);
}

static void
check_merge_overlap(void)
{
	SiftSegEntry segs[10] = {0};
	int			n = 0;

	for (uint32 lo = 0; lo < 4; lo++)
		for (uint32 hi = lo; hi < 4; hi++)
			segs[n++] = (SiftSegEntry) {.sb_lo = lo, .sb_hi = hi};
	for (unsigned mask = 1; mask < (1U << n); mask++)
	{
		SiftSegReadPlan plan = {0};
		int			count[4] = {0},
					depth = 0;

		for (int i = n - 1; i >= 0; i--)
		{
			if ((mask & (1U << i)) == 0)
				continue;
			sift_seg_read_plan_add(&plan, &segs[i]);
			for (uint32 sb = segs[i].sb_lo; sb <= segs[i].sb_hi; sb++)
			{
				count[sb]++;
				depth = Max(depth, count[sb]);
			}
			SIFT_CHECKF(plan.depth == depth, "expected overlap depth %d, got %d (set %u, input %d)", depth, plan.depth, mask, i);
		}
	}
}

static void
check_pack_doc_huge(void *arg)
{
	/* Each term adds PACK_TERM (6) + 255 = 261 bytes; pick nterms so packed size > MaxAllocSize */
	uint32		nterms = (uint32) (MaxAllocSize / (PACK_TERM + 255)) + 16;
	Size		tbytes = (Size) nterms * 255;
	DocPacker	pk = {palloc(1024), 1024};
	SiftWbufDoc d = {0};
	uint8	   *lens = MemoryContextAllocHuge(CurrentMemoryContext, nterms);
	uint8	   *tfs = MemoryContextAllocHuge(CurrentMemoryContext, nterms);
	uint32	   *hashes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nterms * sizeof(uint32));
	char	   *terms = MemoryContextAllocHuge(CurrentMemoryContext, tbytes);
	bytea	   *packed;
	Size		expect = PACK_HEAD + (Size) nterms * PACK_TERM + tbytes;

	memset(lens, 255, nterms);
	memset(tfs, 1, nterms);
	memset(hashes, 0x5A, (Size) nterms * sizeof(uint32));
	memset(terms, 'a', tbytes);
	ItemPointerSet(&d.tid, 1, 1);
	d.dl = 100;
	d.nterms = nterms;
	d.len = lens;
	d.tf = tfs;
	d.hash = hashes;
	d.terms = terms;

	packed = pack_doc(&pk, &d, 7, true);
	SIFT_CHECKF(packed != NULL, "pack_doc returned NULL");
	SIFT_CHECKF(pk.cap >= expect, "pk.cap %zu < expected %zu", pk.cap, expect);
	SIFT_CHECKF(expect > MaxAllocSize, "expected size %zu > MaxAllocSize", expect);
	SIFT_CHECKF(((const char *) packed)[expect - 1] == 'a', "last term byte mismatch");
	pfree(pk.buf);
	pfree(terms);
	pfree(hashes);
	pfree(tfs);
	pfree(lens);
}

int
main(void)
{
	check_merge_overlap();
	SIFT_CHECKF(pgshim_try(check_pack_doc_huge, NULL), "pack_doc huge test failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_merge_busy_grow, NULL), "merge_once busycap test failed: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
