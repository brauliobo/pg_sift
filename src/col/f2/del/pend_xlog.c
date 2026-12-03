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
sift_pd_xlog_redo(XLogReaderState *r)
{
	const SiftXlPdAppend *rec;
	uint32		len = XLogRecGetDataLen(r);
	Buffer		buf;
	XLogRedoAction act;

	if (len < sizeof(SiftXlPdAppend))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record of %u bytes", len));
	rec = (const SiftXlPdAppend *) XLogRecGetData(r);
	if (rec->held > SIFT_PEND_DEL_CAP || len != sizeof(SiftXlPdAppend) + (Size) rec->held * sizeof(SiftPendDelRec))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record length %u mismatches held %u", len, rec->held));
	act = rec->is_new ? XLogReadBufferForRedoExtended(r, 0, RBM_ZERO_AND_LOCK, false, &buf) : XLogReadBufferForRedo(r, 0, &buf);
	if (act == BLK_NEEDS_REDO)
	{
		Page		page = BufferGetPage(buf);

		pd_apply(page, rec, (const SiftPendDelRec *) (rec + 1));
		PageSetLSN(page, r->EndRecPtr);
		MarkBufferDirty(buf);
	}
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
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
