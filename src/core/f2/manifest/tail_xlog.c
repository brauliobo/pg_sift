/*
 * core/f2/manifest/tail_xlog.c - custom-RMGR WAL (SIFT_XLOG_PART_TAIL_SET) and GenericXLog fallback for SIFT_PT_PART_TAIL.
 */
#include "core/host.h"

#include "access/xlog.h"
#include "access/xloginsert.h"
#include "access/xlogutils.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"

#include "core/damage.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/tail.h"
#include "core/f2/vm_xlog.h"
#include "core/page_io.h"
#include "core/part_lock.h"

#define PT(p)	((SiftPartTailPageData *) SiftPageGetData(p))

void
sift_part_tail_apply(Page page, const SiftXlPartTailSet *rec)
{
	SiftPartTailPageData *pt;

	if (rec->is_new)
	{
		sift_page_init_part(page, SIFT_PT_PART_TAIL, rec->gen, rec->part_id);
		pt = PT(page);
		memset(pt, 0, sizeof(*pt));
		pt->magic = SIFT_PART_TAIL_MAGIC;
		pt->version = SIFT_PART_TAIL_VER;
	}
	else
		pt = PT(page);
	pt->tail_seq = rec->tail_seq;
	pt->l0_head = rec->l0_head;
	pt->l0_pages = rec->l0_pages;
	pt->l0_rows = rec->l0_rows;
	pt->pd_head = rec->pd_head;
	pt->pd_pages = rec->pd_pages;
	pt->pd_recs = rec->pd_recs;
	pt->col_delta = rec->col_delta;
	if (pt->version >= SIFT_PART_TAIL_VER)
	{
		pt->l0_bounds = rec->l0_bounds;
		SiftPageSetUsed(page, sizeof(*pt));
	}
	else
		SiftPageSetUsed(page, SIFT_PART_TAIL_LEGACY_SIZE);
	sift_page_seal(page);
}

void
sift_part_tail_format_image(char *img, uint64 gen, uint32 part_id, const SiftPartTailView *v)
{
	SiftXlPartTailSet rec = {
		.gen = gen,
		.tail_seq = v->tail_seq > 0 ? v->tail_seq : 1,
		.part_id = part_id,
		.is_new = 1,
		.l0_head = v->l0_head,
		.l0_pages = v->l0_pages,
		.l0_rows = v->l0_rows,
		.pd_head = v->pd_head,
		.pd_pages = v->pd_pages,
		.pd_recs = v->pd_recs,
		.col_delta = v->col_delta,
		.l0_bounds = v->l0_bounds,
	};

	sift_part_tail_apply((Page) img, &rec);
	if (v->tail_ver == SIFT_PART_TAIL_VER_LEGACY)
	{
		SiftPartTailPageData *pt = PT(img);

		pt->version = SIFT_PART_TAIL_VER_LEGACY;
		memset(&pt->l0_bounds, 0, sizeof(pt->l0_bounds));
		SiftPageSetUsed((Page) img, SIFT_PART_TAIL_LEGACY_SIZE);
		sift_page_seal((Page) img);
	}
}

void
sift_part_tail_write_xlog(Relation rel, Buffer buf, const SiftXlPartTailSet *rec)
{
	Page		page = BufferGetPage(buf);
	pg_atomic_uint64 *appends = sift_part_append_counter(&rel->rd_locator, rec->part_id);

	if (RelationNeedsWAL(rel) && !sift_vm_rmgr_active())
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		pg = sift_xlog_register(&x, buf, rec->is_new ? GENERIC_XLOG_FULL_IMAGE : 0);

		sift_part_tail_apply(pg, rec);
		sift_xlog_finish(&x);
	}
	else
	{
		START_CRIT_SECTION();
		sift_part_tail_apply(page, rec);
		MarkBufferDirty(buf);
		sift_xlog_pages_written++;
		if (RelationNeedsWAL(rel))
		{
			XLogBeginInsert();
			XLogRegisterData((char *) rec, sizeof(*rec));
			XLogRegisterBuffer(0, buf, rec->is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
			PageSetLSN(page, XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PART_TAIL_SET));
		}
		END_CRIT_SECTION();
	}
	(void) pg_atomic_fetch_add_u64(appends, 1);
	UnlockReleaseBuffer(buf);
}

void
sift_part_tail_xlog_redo(XLogReaderState *r)
{
	SiftXlPartTailSet rec = {0};
	uint32		len = XLogRecGetDataLen(r);
	Buffer		buf;
	XLogRedoAction act;

	if (len != sizeof(SiftXlPartTailSet) && len != SIFT_XL_PART_TAIL_LEGACY_SIZE)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift part tail record of %u bytes (expected %zu or %zu)",
									  len, sizeof(SiftXlPartTailSet), SIFT_XL_PART_TAIL_LEGACY_SIZE));
	memcpy(&rec, XLogRecGetData(r), len);
	if (rec.tail_seq == 0 || (rec.is_new && rec.gen == 0) || !sift_col_delta_anchor_sane(&rec.col_delta) ||
		(rec.l0_bounds.flags & ~SIFT_L0B_FLAGS_KNOWN) != 0)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift part tail record has invalid payload (part %u seq %llu)",
									  rec.part_id, (unsigned long long) rec.tail_seq));
	act = rec.is_new ? XLogReadBufferForRedoExtended(r, 0, RBM_ZERO_AND_LOCK, false, &buf)
		: XLogReadBufferForRedo(r, 0, &buf);
	if (act == BLK_NEEDS_REDO)
	{
		Page		page = BufferGetPage(buf);

		if (!rec.is_new)
		{
			const SiftPartTailPageData *pt = PT(page);

			if (!sift_page_layout_ok((const char *) page) ||
				SiftPageGetOpaque(page)->type != SIFT_PT_PART_TAIL ||
				SiftPageGetOpaque(page)->part_id != rec.part_id ||
				pt->magic != SIFT_PART_TAIL_MAGIC ||
				(pt->version != SIFT_PART_TAIL_VER && pt->version != SIFT_PART_TAIL_VER_LEGACY))
				SIFT_DAMAGE_OTHER_DATA(errmsg("sift part tail redo target page is invalid (part %u)", rec.part_id));
		}
		sift_part_tail_apply(page, &rec);
		PageSetLSN(page, r->EndRecPtr);
		MarkBufferDirty(buf);
	}
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
}

void
sift_part_tail_xlog_desc(StringInfo buf, XLogReaderState *r)
{
	const SiftXlPartTailSet *rec = (const SiftXlPartTailSet *) XLogRecGetData(r);
	uint32		len = XLogRecGetDataLen(r);

	if (len < SIFT_XL_PART_TAIL_LEGACY_SIZE)
		appendStringInfo(buf, "short record of %u bytes", len);
	else
		appendStringInfo(buf, "part %u new %u seq %llu l0 %u (%u/%llu) pd %u (%u/%llu) cd %u (%u) l0b 0x%x",
						 rec->part_id, rec->is_new, (unsigned long long) rec->tail_seq,
						 rec->l0_head, rec->l0_pages, (unsigned long long) rec->l0_rows,
						 rec->pd_head, rec->pd_pages, (unsigned long long) rec->pd_recs,
						 rec->col_delta.delta_head_blkno, rec->col_delta.npages,
						 len >= sizeof(SiftXlPartTailSet) ? rec->l0_bounds.flags : 0U);
}
