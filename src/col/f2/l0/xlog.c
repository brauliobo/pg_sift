/*
 * col/f2/l0/xlog.c - compact custom-RMGR WAL for L0 micro-slab appends and new pages (SIFT_XLOG_L0_APPEND).
 */
#include "core/host.h"

#include "access/xlog.h"
#include "access/xloginsert.h"
#include "access/xlogutils.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"

#include "col/f2/l0/slab.h"
#include "core/damage.h"
#include "core/f2/vm_xlog.h"
#include "core/page_io.h"

#define SL(p)	((SiftL0SlabPageData *) SiftPageGetData(p))

typedef struct SiftXlL0Append
{
	uint64		gen;
	FullTransactionId fxid;
	BlockNumber prev_blk;
	uint32		part_id;
	uint32		chain_rows;
	uint16		chain_pages;
	uint16		page_flags;
	uint16		batch_bytes;
	uint8		is_new;
	uint8		seal;
	uint32		pad;
} SiftXlL0Append;

StaticAssertDecl(sizeof(SiftXlL0Append) == 40, "SiftXlL0Append must be 40 bytes");

static void
l0_apply(Page page, const SiftXlL0Append *rec, const char *batch)
{
	const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) batch;
	uint32		used;

	if (rec->is_new)
	{
		sift_page_init_part(page, SIFT_PT_L0_SLAB, rec->gen, rec->part_id);
		SL(page)->magic = SIFT_L0_SLAB_MAGIC;
		SL(page)->flags = rec->page_flags;
		SL(page)->prev_blk = rec->prev_blk;
		SL(page)->chain_pages = rec->chain_pages;
		SL(page)->min_xid = SL(page)->max_xid = InvalidFullTransactionId;
		SiftPageSetUsed(page, sizeof(SiftL0SlabPageData));
	}
	used = SiftPageGetUsed(page);
	SIFT_INVARIANT(used + rec->batch_bytes <= SIFT_PAGE_PAYLOAD, "L0 slab batch %u does not fit page (used %u)", rec->batch_bytes, used);
	memcpy(SiftPageGetData(page) + used, batch, rec->batch_bytes);
	SL(page)->nbatches++;
	SL(page)->page_rows += b->nrows;
	if (!FullTransactionIdIsValid(SL(page)->min_xid) || FullTransactionIdPrecedes(rec->fxid, SL(page)->min_xid))
		SL(page)->min_xid = rec->fxid;
	if (!FullTransactionIdIsValid(SL(page)->max_xid) || FullTransactionIdFollows(rec->fxid, SL(page)->max_xid))
		SL(page)->max_xid = rec->fxid;
	if ((SL(page)->flags & SIFT_L0_SLAB_REV) != 0)
		SL(page)->chain_rows = rec->chain_rows;
	if (rec->seal)
		SL(page)->flags |= SIFT_L0_SLAB_SEALED;
	SiftPageSetUsed(page, used + rec->batch_bytes);
	sift_page_seal(page);
}

void
sift_l0_xlog_append(Relation rel, Buffer buf, uint64 gen, uint32 part_id, BlockNumber prev_blk,
					uint16 chain_pages, uint32 chain_rows, uint16 page_flags, bool is_new, bool seal, const char *batch)
{
	const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) batch;
	Page		page = BufferGetPage(buf);
	SiftXlL0Append rec = {
		.gen = gen,
		.fxid = sift_xid_to_fxid(b->xmin),
		.prev_blk = prev_blk,
		.part_id = part_id,
		.chain_rows = chain_rows,
		.chain_pages = chain_pages,
		.page_flags = page_flags,
		.batch_bytes = (uint16) b->bytes,
		.is_new = is_new ? 1 : 0,
		.seal = seal ? 1 : 0,
	};

	START_CRIT_SECTION();
	l0_apply(page, &rec, batch);
	MarkBufferDirty(buf);
	if (RelationNeedsWAL(rel))
	{
		XLogBeginInsert();
		XLogRegisterData((char *) &rec, sizeof(rec));
		XLogRegisterBuffer(0, buf, is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
		XLogRegisterBufData(0, (char *) batch, rec.batch_bytes);
		PageSetLSN(page, XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_L0_APPEND));
	}
	END_CRIT_SECTION();
}

void
sift_l0_xlog_redo(XLogReaderState *r)
{
	const SiftXlL0Append *rec;
	uint32		len = XLogRecGetDataLen(r);
	bool		legacy;
	Buffer		buf;
	XLogRedoAction act;

	if (len < sizeof(SiftXlL0Append))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift L0 append record of %u bytes", len));
	rec = (const SiftXlL0Append *) XLogRecGetData(r);
	if (rec->batch_bytes < SIFT_L0_COMPACT_HDR)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift L0 append record length %u mismatches batch %u", len, rec->batch_bytes));
	legacy = len != sizeof(SiftXlL0Append);
	if (legacy && len != sizeof(SiftXlL0Append) + rec->batch_bytes)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift L0 append record length %u mismatches batch %u", len, rec->batch_bytes));
	if (!legacy && !XLogRecHasBlockRef(r, 0))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift L0 append record missing block reference"));
	act = rec->is_new ? XLogReadBufferForRedoExtended(r, 0, RBM_ZERO_AND_LOCK, false, &buf) : XLogReadBufferForRedo(r, 0, &buf);
	if (act == BLK_NEEDS_REDO)
	{
		Page		page = BufferGetPage(buf);
		const char *batch;

		if (legacy)
			batch = (const char *) (rec + 1);
		else
		{
			Size		blen = 0;

			batch = XLogRecGetBlockData(r, 0, &blen);
			if (batch == NULL || blen != rec->batch_bytes)
				SIFT_DAMAGE_OTHER_DATA(errmsg("sift L0 append block data length %zu mismatches batch %u", blen, rec->batch_bytes));
		}
		l0_apply(page, rec, batch);
		PageSetLSN(page, r->EndRecPtr);
		MarkBufferDirty(buf);
	}
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
}

void
sift_l0_xlog_desc(StringInfo buf, XLogReaderState *r)
{
	const SiftXlL0Append *rec = (const SiftXlL0Append *) XLogRecGetData(r);

	if (XLogRecGetDataLen(r) < sizeof(SiftXlL0Append))
		appendStringInfo(buf, "short record of %u bytes", XLogRecGetDataLen(r));
	else
		appendStringInfo(buf, "part %u new %u seal %u bytes %u chain_rows %u",
						 rec->part_id, rec->is_new, rec->seal, rec->batch_bytes, rec->chain_rows);
}
