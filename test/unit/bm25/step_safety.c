/*
 * test/unit/bm25/step_safety.c - busy claims during merge selection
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
static Size reader_budget = (Size) 64 * 1024 * 1024;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return reader_budget;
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

uint32
sift_dir_version(Relation index)
{
	return dir_read_calls;
}

SiftDirSnapshot *
sift_dir_read(Relation index)
{
	int			nsegs = 16;
	SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + nsegs * sizeof(SiftSegEntry));

	snap->version = ++dir_read_calls;
	snap->nsegs = nsegs;
	for (int i = 0; i < nsegs; i++)
	{
		snap->segs[i].gen = i + 1;
		snap->segs[i].kind = SIFT_SEG_IMMUTABLE;
		snap->segs[i].bytes = 4096;
	}
	return snap;
}

void
sift_dir_free(SiftDirSnapshot *snap)
{
	if (snap->chain != NULL)
		pfree(snap->chain);
	pfree(snap);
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
check_merge_busy(void *arg)
{
	RelationData fake = {0};
	uint64		busy = 0;
	SiftStepResult r;

	fake.rd_id = 42;
	dir_read_calls = 0;
	claim_calls = 0;
	r = merge_next(&fake, false, SIFT_GOAL_ANY, false, &busy);
	SIFT_CHECKF(r == SIFT_STEP_IDLE, "expected SIFT_STEP_IDLE, got %d", (int) r);
	SIFT_CHECKF(busy == 1, "expected first busy gen 1, got %llu", (unsigned long long) busy);
	SIFT_CHECKF(dir_read_calls == 1, "expected one load, got %d", dir_read_calls);
	SIFT_CHECKF(claim_calls == 13, "expected 13 busy generations before fewer than four remain, got %d", claim_calls);
}

static void
pick_with_budget(void *arg)
{
	SiftDirSnapshot *snap = sift_dir_read(NULL);
	MergeSel	sel = {.seg = palloc(snap->nsegs * sizeof(SiftSegEntry))};

	*(int *) arg = pick_merge(NULL, snap, false, SIFT_GOAL_ANY, &sel);
}

static void
check_reader_pair(void)
{
	SiftSegReadPlan plan = {0};
	SiftSegEntry e = {0};
	Size		lo = 0,
				hi = reader_budget,
				saved = reader_budget;
	int			n = 0;

	sift_seg_read_plan_add(&plan, &e);
	sift_seg_read_plan_add(&plan, &e);
	while (lo + 1 < hi)
	{
		Size		mid = lo + (hi - lo) / 2;

		if (sift_seg_read_plan_fits(&plan, mid))
			hi = mid;
		else
			lo = mid;
	}
	reader_budget = 64 * 1024;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 2, "minimum pair admitted at 64kB: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
	reader_budget = lo;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 2, "minimum pair admitted below reader plan budget: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
	reader_budget = hi;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 2, "pair at its budget: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
	reader_budget = saved;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 8, "full tier admitted with room: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
}

static void
check_merge_sequence(void *arg)
{
	SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + 6 * sizeof(SiftSegEntry));
	SiftDirSnapshot *fresh = palloc0(sizeof(SiftDirSnapshot) + 6 * sizeof(SiftSegEntry));
	SiftMergePolicy policy = {.tier_base = 1,.fanin = 2,.max_merge_bytes = 12};
	SiftSegEntry inputs[6],
				expected[6];

	for (unsigned shape = 0; shape < (1U << 12); shape++)
	{
		SiftMergeQueue q = {0};
		SiftMergePolicy retained = policy;
		uint64		gen = 7;

		retained.queue = &q;
		snap->nsegs = fresh->nsegs = 6;
		for (int i = 0; i < 6; i++)
			snap->segs[i] = fresh->segs[i] = (SiftSegEntry) {
				.kind = SIFT_SEG_IMMUTABLE,.gen = i + 1,.bytes = 1U << ((shape >> (2 * i)) & 3)
			};
		for (;;)
		{
			int			n = sift_merge_pick(NULL, &retained, snap, false, inputs);
			int			want = sift_merge_pick(NULL, &policy, fresh, false, expected);
			int			k = 0;
			bool		written = shape % 3 != 0,
						placed = false;
			SiftSegEntry out = {.kind = SIFT_SEG_IMMUTABLE,.gen = gen++};

			SIFT_CHECKF(n == want && !memcmp(inputs, expected, n * sizeof(*inputs)), "stale pick for shape %u", shape);
			if (!n)
				break;
			n = Min(n, 2 + (int) (shape % 3));
			for (int i = 0; i < n; i++)
				out.bytes += inputs[i].bytes;
			for (int i = 0; i < fresh->nsegs; i++)
			{
				int			j = 0;

				while (j < n && inputs[j].gen != fresh->segs[i].gen)
					j++;
				if (j == n)
					fresh->segs[k++] = fresh->segs[i];
				else if (written && !placed)
				{
					fresh->segs[k++] = out;
					placed = true;
				}
			}
			fresh->nsegs = k;
			sift_merge_replace(&q, snap, n, written ? &out : NULL);
		}
		pfree(q.order);
	}
	pfree(fresh);
	pfree(snap);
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
	SIFT_CHECKF(pgshim_try(check_merge_sequence, NULL), "merge sequence test failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_pack_doc_huge, NULL), "pack_doc huge test failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_merge_busy, NULL), "merge claims test failed: %s", pgshim_errmsg);
	pgshim_reset();
	check_reader_pair();
	return sift_check_summary();
}
