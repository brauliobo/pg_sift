/*
 * col/f2/journal_trim.c - the vacuum, maintenance and check of the key journal of a parent index of format major 2 (col/f2/journal.h).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/xlog.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/journal.h"
#include "core/page_io.h"
#include "col/f2/journal_int.h"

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
