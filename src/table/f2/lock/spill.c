/*
 * table/f2/lock/spill.c - Adaptive partition-local row-lock thresholds and BufFile-backed
 * sorted-TID spill for large tier-1 transactions.
 *
 * When a transaction touches more tier-1 rows than its in-memory touched-row budget, sorted
 * SiftTouched runs are spilled to temporary BufFiles (owned by a dedicated ResourceOwner so
 * they remain readable through XACT_EVENT_COMMIT / XACT_EVENT_ABORT) and k-way merged on
 * release/settle/prepare before closing every BufFile cleanly.
 */
#include "postgres.h"

#include "storage/buffile.h"
#include "storage/fd.h"
#include "storage/ipc.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/cachebudget.h"
#include "core/limits.h"
#include "core/shm/budget.h"
#include "table/f2/lock/esc.h"
#include "table/f2/lock/int.h"

#define SIFT_ROWLOCK_SPILL_CAP		524288U		/* 512K tier-1 rows per partition/relation before coarse escalation */
#define SIFT_SPILL_MAX_RUNS			64
#define SIFT_SPILL_READ_BUF			64
#define SIFT_SPILL_BATCH			4096U

typedef struct SiftSpillRun
{
	BufFile    *file;
	uint32		nrecs;
} SiftSpillRun;

typedef struct SpillCursor
{
	SiftTouched buf[SIFT_SPILL_READ_BUF];
	uint32		pos;
	uint32		len;
	uint32		rem;
	bool		eof;
} SpillCursor;

static SiftSpillRun spill_runs[SIFT_SPILL_MAX_RUNS];
static int	spill_nruns = 0;
static uint64 spill_total_recs = 0;
static ResourceOwner spill_resowner = NULL;
static MemoryContext spill_cx = NULL;
static bool spill_exit_hooked = false;

/*
 * Effective per-partition and per-relation tier-1 row caps:
 *   - When sift.test_limits lowers rowlock_escalate_at below SIFT_ROWLOCK_ESCALATE_AT (32768),
 *     when sift.backend_cache_kb is tightened below 4 MB, or when temp_file_limit is active
 *     (so a BufFile spill could abort the statement), honor base_rel_cap strictly.
 *   - For exclusive row locks (SELECT ... FOR UPDATE / DELETE / key UPDATE), keep the
 *     documented 32,768-row partition escalation threshold so coarse partition waits &
 *     deadlock detection remain intact.
 *   - For bulk non-key updates (LockTupleNoKeyExclusive) under normal memory/temp budgets,
 *     allow up to SIFT_ROWLOCK_SPILL_CAP (512K) fine-grained tier-1 row locks backed by
 *     sorted-TID BufFile spill without coarse escalation.
 */
void
sift_esc_eff_caps(uint32 base_rel_cap, LockTupleMode mode, uint32 *part_cap, uint32 *rel_cap)
{
	uint32		lim = (uint32) sift_limit(rowlock_escalate_at, SIFT_ROWLOCK_ESCALATE_AT);

	if (lim < SIFT_ROWLOCK_ESCALATE_AT || sift_backend_cache_kb < 4096 || temp_file_limit >= 0)
	{
		*part_cap = lim;
		*rel_cap = base_rel_cap;
	}
	else if (mode >= LockTupleExclusive)
	{
		*part_cap = SIFT_ROWLOCK_ESCALATE_AT;
		*rel_cap = Max(base_rel_cap, (uint32) SIFT_ROWLOCK_ESCALATE_AT);
	}
	else
	{
		*part_cap = SIFT_ROWLOCK_SPILL_CAP;
		*rel_cap = SIFT_ROWLOCK_SPILL_CAP;
	}
}

bool
sift_esc_allow_rel_whole(uint32 nparts, bool stripe_full, bool pglm)
{
	if (stripe_full || pglm)
		return true;
	if (sift_limit(rowlock_escalate_at, SIFT_ROWLOCK_ESCALATE_AT) < SIFT_ROWLOCK_ESCALATE_AT)
		return nparts <= 1;
	/* Never escalate a single partition to whole-relation lock unless forced by OOM/PGLM/limit */
	return false;
}

static int
spill_rec_cmp(const void *a, const void *b)
{
	const SiftTouched *x = a;
	const SiftTouched *y = b;

	if (x->key.locator.spcOid != y->key.locator.spcOid)
		return x->key.locator.spcOid < y->key.locator.spcOid ? -1 : 1;
	if (x->key.locator.dbOid != y->key.locator.dbOid)
		return x->key.locator.dbOid < y->key.locator.dbOid ? -1 : 1;
	if (x->key.locator.relNumber != y->key.locator.relNumber)
		return x->key.locator.relNumber < y->key.locator.relNumber ? -1 : 1;
	if (x->key.tid != y->key.tid)
		return x->key.tid < y->key.tid ? -1 : 1;
	if (x->xid != y->xid)
		return x->xid < y->xid ? -1 : 1;
	if (x->subxid != y->subxid)
		return x->subxid < y->subxid ? -1 : 1;
	return 0;
}

static inline bool
spill_same_key(const SiftTouched *a, const SiftTouched *b)
{
	return a->xid == b->xid && a->key.tid == b->key.tid &&
		RelFileLocatorEquals(a->key.locator, b->key.locator);
}

static void
spill_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	sift_rowlock_spill_reset();
}

bool
sift_rowlock_spill_can_write(void)
{
	return spill_nruns < SIFT_SPILL_MAX_RUNS;
}

bool
sift_rowlock_spill_has_runs(void)
{
	return spill_nruns > 0;
}

uint64
sift_rowlock_spill_count(void)
{
	return spill_total_recs;
}

static void
spill_ensure_env(void)
{
	if (!spill_exit_hooked)
	{
		before_shmem_exit(spill_exit_cb, (Datum) 0);
		spill_exit_hooked = true;
	}
	if (spill_cx == NULL)
		spill_cx = sift_shm_create_context("sift rowlock spill");
	if (spill_resowner == NULL)
		spill_resowner = ResourceOwnerCreate(NULL, "sift rowlock spill");
}

static inline bool
spill_rec_matches(const SiftTouched *rec, const RelFileLocator *loc, uint64 part_id, SubTransactionId subxid)
{
	return loc == NULL ||
		(RelFileLocatorEquals(rec->key.locator, *loc) &&
		 (part_id == SIFT_ESC_PART_ALL || rec->part_id == part_id) &&
		 rec->subxid == subxid);
}

static void
spill_flush_keep(BufFile **keep_bf, const SiftTouched *buf, uint32 n)
{
	ResourceOwner old_owner = CurrentResourceOwner;
	MemoryContext old_cx = MemoryContextSwitchTo(spill_cx);

	CurrentResourceOwner = spill_resowner;
	PG_TRY();
	{
		if (*keep_bf == NULL)
			*keep_bf = BufFileCreateTemp(false);
		BufFileWrite(*keep_bf, buf, (Size) n * sizeof(SiftTouched));
	}
	PG_CATCH();
	{
		CurrentResourceOwner = old_owner;
		MemoryContextSwitchTo(old_cx);
		PG_RE_THROW();
	}
	PG_END_TRY();
	CurrentResourceOwner = old_owner;
	MemoryContextSwitchTo(old_cx);
}

void
sift_rowlock_spill_write_run(const SiftTouched *recs, uint32 n)
{
	SiftTouched *sorted;
	uint32		uniq = 0;
	ResourceOwner old_owner;
	MemoryContext old_cx;
	BufFile    *bf = NULL;

	if (n == 0 || spill_nruns >= SIFT_SPILL_MAX_RUNS)
		return;
	/* check-memory: allow temporary sort copy bounded by SIFT_TOUCHED_SPILL_AT */
	sorted = palloc((Size) n * sizeof(SiftTouched));
	memcpy(sorted, recs, (Size) n * sizeof(SiftTouched));
	if (n > 1)
		qsort(sorted, n, sizeof(SiftTouched), spill_rec_cmp);
	for (uint32 i = 0; i < n; i++)
		if (uniq == 0 || !spill_same_key(&sorted[i], &sorted[uniq - 1]))
			sorted[uniq++] = sorted[i];

	spill_ensure_env();
	old_owner = CurrentResourceOwner;
	old_cx = MemoryContextSwitchTo(spill_cx);
	CurrentResourceOwner = spill_resowner;
	PG_TRY();
	{
		bf = BufFileCreateTemp(false);
		BufFileWrite(bf, sorted, (Size) uniq * sizeof(SiftTouched));
	}
	PG_CATCH();
	{
		if (bf != NULL)
			BufFileClose(bf);
		CurrentResourceOwner = old_owner;
		MemoryContextSwitchTo(old_cx);
		pfree(sorted);
		PG_RE_THROW();
	}
	PG_END_TRY();
	CurrentResourceOwner = old_owner;
	MemoryContextSwitchTo(old_cx);
	pfree(sorted);

	if (spill_nruns < SIFT_SPILL_MAX_RUNS)
	{
		spill_runs[spill_nruns++] = (SiftSpillRun) {.file = bf,.nrecs = uniq};
		spill_total_recs += uniq;
	}
	else if (bf != NULL)
	{
		old_owner = CurrentResourceOwner;
		CurrentResourceOwner = spill_resowner;
		BufFileClose(bf);
		CurrentResourceOwner = old_owner;
	}
}

static void
cursor_refill(int idx, SpillCursor *c)
{
	uint32		want;
	size_t		got;

	if (c->rem == 0)
	{
		c->eof = true;
		c->pos = c->len = 0;
		return;
	}
	want = Min(c->rem, (uint32) SIFT_SPILL_READ_BUF);
	got = BufFileReadMaybeEOF(spill_runs[idx].file, c->buf, (Size) want * sizeof(SiftTouched), true);
	c->len = (uint32) (got / sizeof(SiftTouched));
	c->pos = 0;
	if (c->len == 0)
	{
		c->eof = true;
		c->rem = 0;
	}
	else
		c->rem -= c->len;
}

bool
sift_rowlock_spill_merge_batches(const RelFileLocator *loc, uint64 part_id, SubTransactionId subxid,
								 bool aborting, SiftSpillBatchFn fn, void *arg)
{
	SpillCursor *cur;
	SiftTouched *batch;
	uint32		nbatch = 0;
	int			k = spill_nruns;
	bool		have_prev = false;
	SiftTouched prev = {0};
	MemoryContext volatile caller_cx = CurrentMemoryContext;
	volatile bool ok = true;

	if (k == 0)
		return true;
	if (aborting)
	{
		/* check-memory: allow bounded k-way merge buffers (at most SIFT_SPILL_MAX_RUNS * 64 recs + one settle batch) */
		cur = MemoryContextAllocExtended(caller_cx, (Size) k * sizeof(SpillCursor),
										 MCXT_ALLOC_NO_OOM | MCXT_ALLOC_ZERO);
		/* check-memory: allow bounded settle batch of SIFT_SPILL_BATCH records */
		batch = cur != NULL ? MemoryContextAllocExtended(caller_cx, (Size) SIFT_SPILL_BATCH * sizeof(SiftTouched),
														 MCXT_ALLOC_NO_OOM) : NULL;
		if (cur == NULL || batch == NULL)
		{
			if (cur != NULL)
				pfree(cur);
			elog(LOG, "sift: rowlock spill merge OOM during abort; falling back to stripe sweep");
			return false;
		}
	}
	else
	{
		/* check-memory: allow bounded k-way merge buffers (at most SIFT_SPILL_MAX_RUNS * 64 recs + one settle batch) */
		cur = palloc0((Size) k * sizeof(SpillCursor));
		/* check-memory: allow bounded settle batch of SIFT_SPILL_BATCH records */
		batch = palloc((Size) SIFT_SPILL_BATCH * sizeof(SiftTouched));
	}
	PG_TRY();
	{
		for (int i = 0; i < k; i++)
		{
			if (BufFileSeek(spill_runs[i].file, 0, 0, SEEK_SET) != 0)
			{
				if (aborting)
				{
					elog(LOG, "sift: could not rewind rowlock spill run during abort; falling back to stripe sweep");
					ok = false;
					break;
				}
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind rowlock spill run")));
			}
			cur[i].rem = spill_runs[i].nrecs;
			cursor_refill(i, &cur[i]);
		}
		while (ok)
		{
			int			best = -1;

			for (int i = 0; i < k; i++)
			{
				if (cur[i].eof)
					continue;
				if (best < 0 || spill_rec_cmp(&cur[i].buf[cur[i].pos], &cur[best].buf[cur[best].pos]) < 0)
					best = i;
			}
			if (best < 0)
				break;
			{
				SiftTouched rec = cur[best].buf[cur[best].pos++];

				if (cur[best].pos >= cur[best].len)
					cursor_refill(best, &cur[best]);
				if (!have_prev || !spill_same_key(&rec, &prev))
				{
					prev = rec;
					have_prev = true;
					if (!spill_rec_matches(&rec, loc, part_id, subxid))
						continue;
					if (nbatch >= SIFT_SPILL_BATCH)
					{
						fn(batch, nbatch, arg);
						nbatch = 0;
					}
					if (nbatch < SIFT_SPILL_BATCH)
						batch[nbatch++] = rec;
				}
			}
		}
		if (ok && nbatch > 0)
			fn(batch, nbatch, arg);
	}
	PG_CATCH();
	{
		if (aborting)
		{
			MemoryContextSwitchTo(caller_cx);
			FlushErrorState();
			elog(LOG, "sift: rowlock spill read failed during abort; falling back to stripe sweep");
			ok = false;
		}
		else
		{
			pfree(batch);
			pfree(cur);
			PG_RE_THROW();
		}
	}
	PG_END_TRY();
	pfree(batch);
	pfree(cur);
	return ok;
}

void
sift_rowlock_spill_consume_batches(const RelFileLocator *loc, uint64 part_id, SubTransactionId subxid,
								   SiftSpillBatchFn fn, void *arg)
{
	SpillCursor *cur;
	SiftTouched *batch;
	SiftTouched keep_buf[SIFT_SPILL_READ_BUF];
	uint32		nbatch = 0;
	uint32		keep_nbuf = 0;
	uint32		keep_nrecs = 0;
	int			k = spill_nruns;
	bool		have_prev = false;
	SiftTouched prev = {0};
	BufFile    *volatile keep_bf = NULL;

	if (k == 0)
		return;
	/* check-memory: allow bounded k-way merge buffers (at most SIFT_SPILL_MAX_RUNS * 64 recs + one settle batch) */
	cur = palloc0((Size) k * sizeof(SpillCursor));
	/* check-memory: allow bounded settle batch of SIFT_SPILL_BATCH records */
	batch = palloc((Size) SIFT_SPILL_BATCH * sizeof(SiftTouched));
	PG_TRY();
	{
		for (int i = 0; i < k; i++)
		{
			if (BufFileSeek(spill_runs[i].file, 0, 0, SEEK_SET) != 0)
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind rowlock spill run")));
			cur[i].rem = spill_runs[i].nrecs;
			cursor_refill(i, &cur[i]);
		}
		for (;;)
		{
			int			best = -1;

			for (int i = 0; i < k; i++)
			{
				if (cur[i].eof)
					continue;
				if (best < 0 || spill_rec_cmp(&cur[i].buf[cur[i].pos], &cur[best].buf[cur[best].pos]) < 0)
					best = i;
			}
			if (best < 0)
				break;
			{
				SiftTouched rec = cur[best].buf[cur[best].pos++];

				if (cur[best].pos >= cur[best].len)
					cursor_refill(best, &cur[best]);
				if (!have_prev || !spill_same_key(&rec, &prev))
				{
					prev = rec;
					have_prev = true;
					if (spill_rec_matches(&rec, loc, part_id, subxid))
					{
						if (nbatch >= SIFT_SPILL_BATCH)
						{
							fn(batch, nbatch, arg);
							nbatch = 0;
						}
						batch[nbatch++] = rec;
					}
					else
					{
						if (keep_nbuf < SIFT_SPILL_READ_BUF)
							keep_buf[keep_nbuf++] = rec;
						if (keep_nbuf == SIFT_SPILL_READ_BUF)
						{
							BufFile    *bf = keep_bf;

							spill_flush_keep(&bf, keep_buf, keep_nbuf);
							keep_bf = bf;
							keep_nrecs += keep_nbuf;
							keep_nbuf = 0;
						}
					}
				}
			}
		}
		if (nbatch > 0)
			fn(batch, nbatch, arg);
		if (keep_nbuf > 0)
		{
			BufFile    *bf = keep_bf;

			spill_flush_keep(&bf, keep_buf, keep_nbuf);
			keep_bf = bf;
			keep_nrecs += keep_nbuf;
			keep_nbuf = 0;
		}
	}
	PG_CATCH();
	{
		if (keep_bf != NULL)
		{
			ResourceOwner old_owner = CurrentResourceOwner;

			CurrentResourceOwner = spill_resowner;
			BufFileClose(keep_bf);
			CurrentResourceOwner = old_owner;
		}
		pfree(batch);
		pfree(cur);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(batch);
	pfree(cur);

	if (keep_nrecs == 0)
		sift_rowlock_spill_reset();
	else
	{
		ResourceOwner old_owner = CurrentResourceOwner;

		CurrentResourceOwner = spill_resowner;
		for (int i = 0; i < k; i++)
			if (spill_runs[i].file != NULL)
			{
				BufFileClose(spill_runs[i].file);
				spill_runs[i].file = NULL;
			}
		CurrentResourceOwner = old_owner;
		spill_runs[0] = (SiftSpillRun) {.file = keep_bf,.nrecs = keep_nrecs};
		spill_nruns = 1;
		spill_total_recs = keep_nrecs;
	}
}

void
sift_rowlock_spill_reset(void)
{
	if (spill_resowner != NULL)
	{
		ResourceOwner old_owner = CurrentResourceOwner;

		CurrentResourceOwner = spill_resowner;
		for (int i = 0; i < spill_nruns; i++)
			if (spill_runs[i].file != NULL)
			{
				BufFileClose(spill_runs[i].file);
				spill_runs[i].file = NULL;
			}
		spill_nruns = 0;
		spill_total_recs = 0;
		CurrentResourceOwner = old_owner;
		ResourceOwnerRelease(spill_resowner, RESOURCE_RELEASE_BEFORE_LOCKS, false, true);
		ResourceOwnerRelease(spill_resowner, RESOURCE_RELEASE_LOCKS, false, true);
		ResourceOwnerRelease(spill_resowner, RESOURCE_RELEASE_AFTER_LOCKS, false, true);
		ResourceOwnerDelete(spill_resowner);
		spill_resowner = NULL;
	}
	else
	{
		spill_nruns = 0;
		spill_total_recs = 0;
	}
	sift_shm_drop_context(&spill_cx);
}
