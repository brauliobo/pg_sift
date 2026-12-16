/*
 * col/f2/del/pend_xlog.c - compact custom-RMGR WAL for pending-delete appends and new pages (SIFT_XLOG_PD_APPEND).
 */
#include "core/host.h"

#include "access/xlog.h"
#include "access/xloginsert.h"
#include "access/xlogutils.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"

#include "col/f2/del/pend.h"
#include "core/damage.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/vm_xlog.h"
#include "core/page_io.h"

#define PD(p)	((SiftPendDelPageData *) SiftPageGetData(p))

#define PD_MAX_RECS	(PG_UINT16_MAX - 1)

static bool
is_pair(const SiftPendDelRec *recs, int n)
{
	return n > 1 && (recs[0].tid & SIFT_PD_TID_UPDATED) != 0 && (recs[1].tid & SIFT_PD_TID_SUCC) != 0;
}

/* The pairs from recs on, at most max, whose old and new addresses follow those of the first by one each, of its deleter and command */
static int
run_pairs(const SiftPendDelRec *recs, int n, int max)
{
	int			k = 1;

	while (k < max && is_pair(recs + 2 * k, n - 2 * k) && recs[2 * k].xmax == recs[0].xmax && recs[2 * k].cmax == recs[0].cmax &&
		   recs[2 * k].tid == recs[0].tid + k && recs[2 * k + 1].tid == recs[1].tid + k)
		k++;
	return k;
}

/* The records of recs that fit room held records and the most a page stands for past have, whole pairs, runs made of the pairs that follow by one: how many (out, when not NULL, gets */
int
sift_pd_encode(const SiftPendDelRec *recs, int n, int room, int have, SiftPendDelRec *out, int *held)
{
	int			done = 0;

	*held = 0;
	while (done < n && *held < room)
	{
		bool		pair = is_pair(recs + done, n - done);
		int			pairs = pair ? run_pairs(recs + done, n - done, (PD_MAX_RECS - have - done) / 2) : 0;
		int			width = pair ? 2 : 1;

		if (*held + width > room || have + done + Max(2 * pairs, 1) > PD_MAX_RECS)
			break;
		if (out != NULL)
		{
			memcpy(out + *held, recs + done, width * sizeof(SiftPendDelRec));
			if (pairs > 1)
			{
				out[*held].tid |= SIFT_PD_TID_RUN;
				out[*held + 1].xmax = (TransactionId) pairs;
			}
		}
		*held += width;
		done += Max(2 * pairs, 1);
	}
	return done;
}

void
sift_pd_range_meta(const SiftPendDelRec *recs, SiftXlPdAppend *rec)
{
	rec->min_xid = rec->max_xid = InvalidFullTransactionId;
	for (int i = 0; i < rec->take; i++)
	{
		FullTransactionId f = sift_xid_to_fxid(recs[i].xmax);

		if ((recs[i].tid & SIFT_PD_TID_SUCC) != 0)
			continue;
		if ((recs[i].tid & SIFT_PD_TID_UPDATED) == 0)
			rec->add_flags |= SIFT_PEND_DEL_PLAIN;
		if (!FullTransactionIdIsValid(rec->min_xid) || FullTransactionIdPrecedes(f, rec->min_xid))
			rec->min_xid = f;
		if (!FullTransactionIdIsValid(rec->max_xid) || FullTransactionIdFollows(f, rec->max_xid))
			rec->max_xid = f;
	}
}

void
sift_pd_apply(Page page, const SiftXlPdAppend *rec, const SiftPendDelRec *enc)
{
	int			have;

	if (rec->is_new)
	{
		sift_page_init_part(page, SIFT_PT_PEND_DEL, rec->gen, rec->part_id);
		PD(page)->magic = SIFT_PEND_DEL_MAGIC;
		PD(page)->flags = rec->add_flags;
		PD(page)->prev_blk = rec->prev_blk;
		PD(page)->min_xid = PD(page)->max_xid = InvalidFullTransactionId;
		SiftPageSetUsed(page, offsetof(SiftPendDelPageData, recs));
	}
	have = (int) ((SiftPageGetUsed(page) - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec));
	SIFT_INVARIANT(have + rec->held <= (int) SIFT_PEND_DEL_CAP, "pend_del append %u overflows page (have %d)", rec->held, have);
	if (rec->held > 0)
		memcpy(PD(page)->recs + have, enc, (Size) rec->held * sizeof(SiftPendDelRec));
	PD(page)->nrecs += rec->take;
	PD(page)->flags |= rec->add_flags;
	if (FullTransactionIdIsValid(rec->min_xid) && (!FullTransactionIdIsValid(PD(page)->min_xid) || FullTransactionIdPrecedes(rec->min_xid, PD(page)->min_xid)))
		PD(page)->min_xid = rec->min_xid;
	if (FullTransactionIdIsValid(rec->max_xid) && (!FullTransactionIdIsValid(PD(page)->max_xid) || FullTransactionIdFollows(rec->max_xid, PD(page)->max_xid)))
		PD(page)->max_xid = rec->max_xid;
	SiftPageSetUsed(page, offsetof(SiftPendDelPageData, recs) + (have + rec->held) * sizeof(SiftPendDelRec));
	sift_page_seal(page);
}

void
sift_pd_xlog_append(Relation rel, Buffer buf, const SiftXlPdAppend *rec, const SiftPendDelRec *enc)
{
	Page		page = BufferGetPage(buf);

	START_CRIT_SECTION();
	sift_pd_apply(page, rec, enc);
	MarkBufferDirty(buf);
	if (RelationNeedsWAL(rel))
	{
		XLogBeginInsert();
		XLogRegisterData((char *) rec, sizeof(*rec));
		XLogRegisterBuffer(0, buf, rec->is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
		if (rec->held > 0)
			XLogRegisterBufData(0, (char *) enc, (Size) rec->held * sizeof(SiftPendDelRec));
		PageSetLSN(page, XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PD_APPEND));
	}
	END_CRIT_SECTION();
}

static void
pd_xlog_append_batch(Relation rel, const Buffer *buffers, SiftXlPdAppend *recs, const SiftPendDelRec **enc, int npages)
{
	Assert(npages >= 1 && npages <= MAX_GENERIC_XLOG_PAGES);
	recs[0].is_new = npages;

	START_CRIT_SECTION();
	for (int i = 0; i < npages; i++)
	{
		sift_pd_apply(BufferGetPage(buffers[i]), &recs[i], enc[i]);
		MarkBufferDirty(buffers[i]);
	}
	if (RelationNeedsWAL(rel))
	{
		XLogRecPtr	lsn;

		XLogBeginInsert();
		XLogRegisterData((char *) recs, (Size) npages * sizeof(SiftXlPdAppend));
		for (int i = 0; i < npages; i++)
		{
			XLogRegisterBuffer((uint8) i, buffers[i], REGBUF_WILL_INIT);
			if (recs[i].held > 0)
				XLogRegisterBufData((uint8) i, (char *) enc[i], (Size) recs[i].held * sizeof(SiftPendDelRec));
		}
		lsn = XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PD_APPEND);
		for (int i = 0; i < npages; i++)
			PageSetLSN(BufferGetPage(buffers[i]), lsn);
	}
	END_CRIT_SECTION();
}

typedef struct PdWrite
{
	SiftXlog	x;
	Buffer		buf[MAX_GENERIC_XLOG_PAGES];
	int			nlocked;
} PdWrite;

static pg_noinline void
write_pd_batch(Relation rel, PdWrite *volatile w, const SiftMetaNew *meta, SiftXlPdAppend *recs, const SiftPendDelRec **enc, int n)
{
	uint32		holdoff = InterruptHoldoffCount;

	PG_TRY();
	{
		if (sift_vm_rmgr_active())
		{
			for (int i = 0; i < n; i++)
			{
				w->buf[w->nlocked] = sift_blk_new(rel, meta[i].blk);
				w->nlocked++;
			}
			pd_xlog_append_batch(rel, w->buf, recs, enc, n);
			while (w->nlocked > 0)
				UnlockReleaseBuffer(w->buf[--w->nlocked]);
		}
		else
		{
			w->x = sift_xlog_start(rel);
			for (int i = 0; i < n; i++)
			{
				Page		page = sift_xlog_register(&w->x, sift_blk_new(rel, meta[i].blk), GENERIC_XLOG_FULL_IMAGE);

				sift_pd_apply(page, &recs[i], enc[i]);
			}
			sift_xlog_done(&w->x);
		}
	}
	PG_CATCH();
	{
		while (w->nlocked > 0)
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, w->buf[--w->nlocked]);
		sift_xlog_catch_release(&w->x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_pd_write_new_pages(Relation rel, uint32 part_id, BlockNumber *head, int *pages, bool count_pages, uint16 flags,
						const SiftPendDelRec *recs, int n, SiftUncommittedGuard *guard)
{
	SiftPendDelRec *pool = palloc_array(SiftPendDelRec, (Size) MAX_GENERIC_XLOG_PAGES * SIFT_PEND_DEL_CAP);
	PdWrite		write = {0};

	for (int done = 0; done < n;)
	{
		SiftXlPdAppend batch[MAX_GENERIC_XLOG_PAGES];
		SiftMetaNew meta[MAX_GENERIC_XLOG_PAGES];
		const SiftPendDelRec *enc[MAX_GENERIC_XLOG_PAGES];
		int			nb = 0;

		for (; nb < MAX_GENERIC_XLOG_PAGES && done < n; nb++)
		{
			SiftPendDelRec *out = pool + nb * SIFT_PEND_DEL_CAP;
			int			held;
			int			take = sift_pd_encode(recs + done, n - done, SIFT_PEND_DEL_CAP, 0, out, &held);
			int			count = count_pages ? ++*pages : 1;

			meta[nb] = sift_meta_new(rel, guard);
			batch[nb] = (SiftXlPdAppend) {.gen = meta[nb].gen,.part_id = part_id,.prev_blk = *head,
				.take = take,.held = held,.add_flags = sift_pd_set_chain_pages(SIFT_PEND_DEL_REV | flags, count),.is_new = 1};
			sift_pd_range_meta(recs + done, &batch[nb]);
			enc[nb] = out;
			*head = meta[nb].blk;
			done += take;
		}
		write_pd_batch(rel, &write, meta, batch, enc, nb);
	}
	pfree(pool);
}

void
sift_pd_xlog_redo(XLogReaderState *r)
{
	const SiftXlPdAppend *recs;
	uint32		len = XLogRecGetDataLen(r);
	uint16		npages;
	Size		hdr_bytes,
				total_held = 0;
	bool		legacy;
	const SiftPendDelRec *enc;

	if (len < sizeof(SiftXlPdAppend))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record of %u bytes", len));
	recs = (const SiftXlPdAppend *) XLogRecGetData(r);
	npages = recs[0].is_new > 1 ? recs[0].is_new : 1;
	if (npages > MAX_GENERIC_XLOG_PAGES)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append batch of %u pages", npages));
	hdr_bytes = (Size) npages * sizeof(SiftXlPdAppend);
	if (len < hdr_bytes)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append batch short (%u < %zu)", len, hdr_bytes));
	for (uint16 i = 0; i < npages; i++)
	{
		if (recs[i].held > SIFT_PEND_DEL_CAP)
			SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append held %u exceeds cap", recs[i].held));
		total_held += recs[i].held;
	}
	legacy = total_held > 0 && len != hdr_bytes;
	if (legacy ? len != hdr_bytes + total_held * sizeof(SiftPendDelRec) : len != hdr_bytes)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record length %u mismatches held %zu", len, total_held));
	enc = (const SiftPendDelRec *) ((const char *) recs + hdr_bytes);
	for (uint16 i = 0; i < npages; i++)
	{
		Buffer		buf;
		XLogRedoAction act;

		if (!legacy && !XLogRecHasBlockRef(r, (uint8) i))
			SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record missing block %u", i));
		act = recs[i].is_new ? XLogReadBufferForRedoExtended(r, (uint8) i, RBM_ZERO_AND_LOCK, false, &buf)
			: XLogReadBufferForRedo(r, (uint8) i, &buf);
		if (act == BLK_NEEDS_REDO)
		{
			Page		page = BufferGetPage(buf);
			const SiftPendDelRec *page_enc = NULL;

			if (recs[i].held > 0)
			{
				if (legacy)
					page_enc = enc;
				else
				{
					Size		blen = 0;
					const char *bdata = XLogRecGetBlockData(r, (uint8) i, &blen);

					if (bdata == NULL || blen != (Size) recs[i].held * sizeof(SiftPendDelRec))
						SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append block %u data length %zu mismatches held %u",
													  i, blen, recs[i].held));
					page_enc = (const SiftPendDelRec *) bdata;
				}
			}
			sift_pd_apply(page, &recs[i], page_enc);
			PageSetLSN(page, r->EndRecPtr);
			MarkBufferDirty(buf);
		}
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		enc += recs[i].held;
	}
}

void
sift_pd_xlog_desc(StringInfo buf, XLogReaderState *r)
{
	const SiftXlPdAppend *rec = (const SiftXlPdAppend *) XLogRecGetData(r);

	if (XLogRecGetDataLen(r) < sizeof(SiftXlPdAppend))
		appendStringInfo(buf, "short record of %u bytes", XLogRecGetDataLen(r));
	else
		appendStringInfo(buf, "part %u new %u take %u held %u flags 0x%04X",
						 rec->part_id, rec->is_new, rec->take, rec->held, rec->add_flags);
}
