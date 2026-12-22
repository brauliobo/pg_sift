/*
 * col/f2/journal_trim.c - the vacuum, maintenance and check of the key journal of a parent index of format major 2 (col/f2/journal.h).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/xlog.h"
#ifndef SIFT_S49_STANDALONE
#include "common/hashfn.h"
#include "port/atomics.h"
#endif
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/journal.h"
#include "core/page_io.h"
#ifndef SIFT_S49_STANDALONE
#include "core/shm/dsmreg.h"
#include "core/shm/port.h"
#endif
#include "col/f2/journal_int.h"

#ifndef SIFT_S49_STANDALONE

#define SIFT_KJ_SHM_SLOTS	256
#define SIFT_KJ_SHM_NAME	"sift_kj_summary_1"

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftJrnlShmSlot
{
	pg_atomic_uint64 seq;
	RelFileLocator locator;
	uint64		lineage;
	TransactionId max_xid;
	TransactionId max_trim;
	uint64		attrs;
} SiftJrnlShmSlot;

StaticAssertDecl(sizeof(SiftJrnlShmSlot) == PG_CACHE_LINE_SIZE, "journal summary cache slot is one cache line");

typedef struct SiftJrnlShmTable
{
	SiftJrnlShmSlot slots[SIFT_KJ_SHM_SLOTS];
} SiftJrnlShmTable;

static SiftJrnlShmTable *jrnl_shm;
static bool jrnl_shm_tried;

static SiftJrnlShmTable *
jrnl_shm_base(void *raw)
{
	return (SiftJrnlShmTable *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
jrnl_shm_init(SIFT_DSM_INIT_ARGS)
{
	sift_phase_visit(sift_resource_id(col_journal_update, jrnl_shm_init_visits, count));
	SiftJrnlShmTable *t = jrnl_shm_base(ptr);

	memset(t, 0, sizeof(*t));
	for (int i = 0; i < SIFT_KJ_SHM_SLOTS; i++)
		pg_atomic_init_u64(&t->slots[i].seq, 0);
}

static SiftJrnlShmSlot *
jrnl_shm_slot(const RelFileLocator *loc)
{
	if (!jrnl_shm_tried && !sift_shm_is_exiting())
	{
		/* MEM[MEM-SHM-30]: DSM key journal slot summary cache sift_kj_summary_1 (16 kB fixed) */
		void	   *raw = sift_dsm_try(SIFT_KJ_SHM_NAME, sizeof(SiftJrnlShmTable) + PG_CACHE_LINE_SIZE, jrnl_shm_init);

		jrnl_shm_tried = true;
		if (raw != NULL)
			jrnl_shm = jrnl_shm_base(raw);
	}
	if (jrnl_shm == NULL)
		return NULL;
	return &jrnl_shm->slots[hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator)) & (SIFT_KJ_SHM_SLOTS - 1)];
}

bool
sift_f2_journal_shm_lookup(Relation index, uint64 lineage, SiftJrnlSummaryCache *out,
						   uint64 *seq_out, bool *can_publish)
{
	SiftJrnlShmSlot *slot;
	uint64		s1, s2, lin;
	RelFileLocator loc;
	SiftJrnlSummaryCache val;

	*seq_out = 0;
	*can_publish = false;
	if (RecoveryInProgress())
		return false;
	slot = jrnl_shm_slot(&index->rd_locator);
	if (slot == NULL)
		return false;
	s1 = pg_atomic_read_u64(&slot->seq);
	if ((s1 & 1) != 0)
		return false;
	pg_read_barrier();
	loc = slot->locator;
	lin = slot->lineage;
	val.max_xid = slot->max_xid;
	val.max_trim = slot->max_trim;
	val.attrs = slot->attrs;
	pg_read_barrier();
	s2 = pg_atomic_read_u64(&slot->seq);
	if (s1 != s2)
		return false;
	*seq_out = s1;
	*can_publish = true;
	if (lin == lineage && RelFileLocatorEquals(loc, index->rd_locator))
	{
		*out = val;
		return true;
	}
	return false;
}

void
sift_f2_journal_shm_publish(Relation index, uint64 lineage, uint64 seq0,
							const SiftJrnlSummaryCache *val)
{
	SiftJrnlShmSlot *slot;

	if (RecoveryInProgress() || (seq0 & 1) != 0)
		return;
	slot = jrnl_shm_slot(&index->rd_locator);
	if (slot == NULL)
		return;
	if (!pg_atomic_compare_exchange_u64(&slot->seq, &seq0, seq0 + 1))
		return;
	pg_write_barrier();
	slot->locator = index->rd_locator;
	slot->lineage = lineage;
	slot->max_xid = val->max_xid;
	slot->max_trim = val->max_trim;
	slot->attrs = val->attrs;
	pg_write_barrier();
	pg_atomic_write_u64(&slot->seq, seq0 + 2);
}

void
sift_f2_journal_shm_invalidate(const RelFileLocator *loc)
{
	sift_phase_visit(sift_resource_id(col_journal_update, jrnl_shm_invalidate_visits, count));
	SiftJrnlShmSlot *slot = jrnl_shm_slot(loc);
	uint64		seq;
	uint32		spins = 0;

	if (slot == NULL)
		return;
	for (;;)
	{
		seq = pg_atomic_read_u64(&slot->seq);
		if ((seq & 1) != 0)
		{
			sift_spin_backoff_no_cfi(&spins);
			continue;
		}
		if (pg_atomic_compare_exchange_u64(&slot->seq, &seq, seq + 1))
			break;
	}
	pg_write_barrier();
	slot->lineage = 0;
	pg_write_barrier();
	pg_atomic_write_u64(&slot->seq, seq + 2);
}

#else

bool
sift_f2_journal_shm_lookup(Relation index, uint64 lineage, SiftJrnlSummaryCache *out,
						   uint64 *seq_out, bool *can_publish)
{
	*seq_out = 0;
	*can_publish = false;
	return false;
}

void
sift_f2_journal_shm_publish(Relation index, uint64 lineage, uint64 seq0,
							const SiftJrnlSummaryCache *val)
{
}

void
sift_f2_journal_shm_invalidate(const RelFileLocator *loc)
{
}

#endif

static bool
trim_slot(Relation index, const SiftKeyJrnlHeader *h, int slot, TransactionId horizon, bool *slot_empty)
{
	sift_phase_visit(sift_resource_id(col_journal_update, trim_slot_visits, count));
	Buffer		buf = sift_f2_journal_lock_page(index, h->slot_blk[slot], BUFFER_LOCK_EXCLUSIVE);
	Page		page = BufferGetPage(buf);
	SiftKeyJrnlPage *jp = JP(page);
	SiftKeyJrnlSummary stats = slot_stats(page);
	SiftKeyJrnlSummary kept = {0};
	bool		clean = true, aged = false;
	uint16		n = 0;
	XidMemo		memo = {{0}};

	if (jp->lineage != h->lineage || jp->nrec == 0 ||
		((JP(page)->version & SIFT_KJ_CLEAN) && !TransactionIdPrecedes(stats.min_xid, horizon)))
	{
		if (slot_empty != NULL)
			*slot_empty = jp->lineage != h->lineage || jp->nrec == 0;
		UnlockReleaseBuffer(buf);
		return false;
	}
	SiftXlog	x = sift_xlog_start(index);
	Page		pg = sift_xlog_register(&x, buf, 0);

	jp = JP(pg);
	for (int i = 0; i < jp->nrec; i++)
	{
		TransactionId xid = slot_xid_at(jp, i);

		if (TransactionIdPrecedes(xid, horizon))
			aged = true;
		else if (!xid_aborted(&memo, xid))
		{
			clean &= TransactionIdDidCommit(xid);
			summary_add(&kept, xid, stats.attrs);
			slot_copy_at(jp, n++, i);
		}
	}
	if (n > slot_cap(jp) || (n == jp->nrec && !clean && TransactionIdIsValid(stats.min_xid)))
	{
		if (slot_empty != NULL)
			*slot_empty = jp->nrec == 0;
		sift_xlog_abort(&x);
		UnlockReleaseBuffer(buf);
		return false;
	}
	bool		changed = n != jp->nrec;

	jp->nrec = n;
	if (aged)
		jp->trim = later(jp->trim, horizon);
	slot_finish(pg, kept, clean);
	sift_f2_journal_shm_invalidate(&index->rd_locator);
	sift_xlog_done(&x);
	if (slot_empty != NULL)
		*slot_empty = n == 0;
	return changed;
}

void
sift_f2_journal_raise_trim(Relation index, TransactionId trim)
{
	SiftXlog	x = sift_xlog_start(index);
	Page		pg = sift_xlog_register(&x, sift_f2_journal_lock_page(index, sift_f2_journal_anchor(index), BUFFER_LOCK_EXCLUSIVE), 0);

	if (TransactionIdIsNormal(trim))
		JH(pg)->trim = later(JH(pg)->trim, trim);
	else
		JH(pg)->flags &= ~SIFT_KJ_HDR_EMPTY;
	header_seal(pg);
	sift_f2_journal_shm_invalidate(&index->rd_locator);
	sift_xlog_done(&x);
}

static bool
restore_empty_header(Relation index, const SiftKeyJrnlHeader *h)
{
	sift_phase_visit(sift_resource_id(col_journal_lookup_mvcc, restore_empty_header_visits, count));
	TransactionId max_trim = h->trim;
	bool		all_empty = true;
	bool		restored = false;

	/* ShareLock excludes concurrent RowExclusiveLock journal writers while we re-check all slots. */
	if (!ConditionalLockRelation(index, ShareLock))
		return false;
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
	{
		Buffer		buf = sift_f2_journal_lock_page(index, h->slot_blk[s], BUFFER_LOCK_SHARE);
		const SiftKeyJrnlPage *jp = JP(BufferGetPage(buf));

		if (jp->lineage == h->lineage)
		{
			if (jp->nrec > 0)
				all_empty = false;
			else
				max_trim = later(max_trim, jp->trim);
		}
		UnlockReleaseBuffer(buf);
		if (!all_empty)
			break;
	}
	if (all_empty)
	{
		Buffer		buf = sift_f2_journal_lock_page(index, sift_f2_journal_anchor(index), BUFFER_LOCK_EXCLUSIVE);
		SiftXlog	x = sift_xlog_start(index);
		Page		pg = sift_xlog_register(&x, buf, 0);

		if (JH(pg)->lineage == h->lineage && (JH(pg)->flags & SIFT_KJ_HDR_EMPTY) == 0)
		{
			JH(pg)->trim = later(JH(pg)->trim, max_trim);
			JH(pg)->flags |= SIFT_KJ_HDR_EMPTY;
			header_seal(pg);
			sift_f2_journal_shm_invalidate(&index->rd_locator);
			sift_xlog_done(&x);
			restored = true;
		}
		else
		{
			sift_xlog_abort(&x);
			UnlockReleaseBuffer(buf);
		}
	}
	UnlockRelation(index, ShareLock);
	return restored;
}

bool
sift_f2_journal_trim(Relation index)
{
	SiftKeyJrnlHeader h;
	TransactionId horizon = age_horizon();
	bool		changed = false;
	bool		all_empty = true;

	if (RecoveryInProgress() || !sift_f2_journal_read_header(index, &h) || (h.flags & SIFT_KJ_HDR_EMPTY) != 0)
		return false;
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
	{
		bool		empty = false;

		changed |= trim_slot(index, &h, s, horizon, &empty);
		all_empty &= empty;
	}
	if (all_empty)
		changed |= restore_empty_header(index, &h);
	if (changed)
		sift_col_rel(index)->journal_full_mask = 0;
	return changed;
}

void
sift_f2_journal_check(Relation index)
{
	SiftKeyJrnlHeader h;

	if (!sift_f2_journal_read_header(index, &h))
		return;
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
	{
		SiftKeyJrnlPage *jp = sift_f2_journal_read_slot(index, &h, s);
		if (jp != NULL) pfree(jp);
	}
}
