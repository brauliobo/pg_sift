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
#include "core/f2/vm_xlog.h"
#include "core/page_io.h"

#define PD(p)	((SiftPendDelPageData *) SiftPageGetData(p))

typedef struct SiftXlPdAppend
{
	uint64		gen;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	BlockNumber prev_blk;
	uint32		part_id;
	uint16		take;
	uint16		held;
	uint16		add_flags;
	uint16		is_new;
} SiftXlPdAppend;

StaticAssertDecl(sizeof(SiftXlPdAppend) == 40, "SiftXlPdAppend must be 40 bytes");

static void
pd_apply(Page page, const SiftXlPdAppend *rec, const SiftPendDelRec *enc)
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
sift_pd_xlog_append(Relation rel, Buffer buf, uint64 gen, uint32 part_id, BlockNumber prev_blk,
					uint16 take, uint16 held, uint16 add_flags, bool is_new,
					FullTransactionId min_xid, FullTransactionId max_xid, const SiftPendDelRec *enc)
{
	Page		page = BufferGetPage(buf);
	SiftXlPdAppend rec = {
		.gen = gen,
		.min_xid = min_xid,
		.max_xid = max_xid,
		.prev_blk = prev_blk,
		.part_id = part_id,
		.take = take,
		.held = held,
		.add_flags = add_flags,
		.is_new = is_new ? 1 : 0,
	};

	START_CRIT_SECTION();
	pd_apply(page, &rec, enc);
	MarkBufferDirty(buf);
	if (RelationNeedsWAL(rel))
	{
		XLogBeginInsert();
		XLogRegisterData((char *) &rec, sizeof(rec));
		if (held > 0)
			XLogRegisterData((char *) enc, (Size) held * sizeof(SiftPendDelRec));
		XLogRegisterBuffer(0, buf, is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
		PageSetLSN(page, XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PD_APPEND));
	}
	END_CRIT_SECTION();
}

void
sift_pd_xlog_append_batch(Relation rel, const SiftPdBatchPage *pages, int npages)
{
	SiftXlPdAppend recs[MAX_GENERIC_XLOG_PAGES];

	Assert(npages >= 1 && npages <= MAX_GENERIC_XLOG_PAGES);
	for (int i = 0; i < npages; i++)
	{
		recs[i] = (SiftXlPdAppend) {
			.gen = pages[i].gen,
			.min_xid = pages[i].min_xid,
			.max_xid = pages[i].max_xid,
			.prev_blk = pages[i].prev_blk,
			.part_id = pages[i].part_id,
			.take = pages[i].take,
			.held = pages[i].held,
			.add_flags = pages[i].add_flags,
			/* is_new == 1..MAX_GENERIC_XLOG_PAGES on rec[0] encodes the page count in this record. */
			.is_new = (uint16) (i == 0 ? npages : 1),
		};
	}

	START_CRIT_SECTION();
	for (int i = 0; i < npages; i++)
	{
		pd_apply(BufferGetPage(pages[i].buf), &recs[i], pages[i].enc);
		MarkBufferDirty(pages[i].buf);
	}
	if (RelationNeedsWAL(rel))
	{
		XLogRecPtr	lsn;

		XLogBeginInsert();
		XLogRegisterData((char *) recs, (Size) npages * sizeof(SiftXlPdAppend));
		for (int i = 0; i < npages; i++)
			if (pages[i].held > 0)
				XLogRegisterData((char *) pages[i].enc, (Size) pages[i].held * sizeof(SiftPendDelRec));
		for (int i = 0; i < npages; i++)
			XLogRegisterBuffer((uint8) i, pages[i].buf, REGBUF_WILL_INIT);
		lsn = XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PD_APPEND);
		for (int i = 0; i < npages; i++)
			PageSetLSN(BufferGetPage(pages[i].buf), lsn);
	}
	END_CRIT_SECTION();
}

void
sift_pd_xlog_redo(XLogReaderState *r)
{
	const SiftXlPdAppend *recs;
	uint32		len = XLogRecGetDataLen(r);
	uint16		npages;
	Size		hdr_bytes,
				total_held = 0;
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
	if (len != hdr_bytes + total_held * sizeof(SiftPendDelRec))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record length %u mismatches held %zu", len, total_held));
	enc = (const SiftPendDelRec *) ((const char *) recs + hdr_bytes);
	for (uint16 i = 0; i < npages; i++)
	{
		Buffer		buf;
		XLogRedoAction act;

		act = recs[i].is_new ? XLogReadBufferForRedoExtended(r, (uint8) i, RBM_ZERO_AND_LOCK, false, &buf)
			: XLogReadBufferForRedo(r, (uint8) i, &buf);
		if (act == BLK_NEEDS_REDO)
		{
			Page		page = BufferGetPage(buf);

			pd_apply(page, &recs[i], enc);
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
