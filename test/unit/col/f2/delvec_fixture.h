/*
 * test/unit/col/f2/delvec_fixture.h - shared page layout, GenericXLog lifecycle,
 * and XID horizon/visibility stand-ins for col/f2/delvec_preagg_keystore.c and
 * col/f2/del/delvec_big.c.
 */
#ifndef SIFT_TEST_UNIT_COL_F2_DELVEC_FIXTURE_H
#define SIFT_TEST_UNIT_COL_F2_DELVEC_FIXTURE_H

#include "access/generic_xlog.h"
#include "col/f2/del/delvec.h"
#include "core/f2/meta.h"

void
sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id)
{
	PageHeaderData *ph = (PageHeaderData *) page;
	SiftPageOpaque o;

	memset(page, 0, BLCKSZ);
	ph->pd_lower = SIFT_PAGE_DATA_OFFSET;
	ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	ph->pd_special = ph->pd_upper;
	o = SiftPageGetOpaque(page);
	o->type = type;
	o->gen = gen;
	o->part_id = part_id;
}

void
sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id)
{
	const SiftPageOpaqueData *o = SiftPageGetOpaque(page);

	if (!sift_page_layout_ok(page) || o->type != type || (gen != 0 && o->gen != gen) ||
		(part_id != SIFT_PART_ID_ANY && o->part_id != part_id))
		ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("unexpected page %u", blk)));
}

void
UnlockReleaseBuffer(Buffer buf)
{
}

GenericXLogState *
GenericXLogStart(Relation relation)
{
	return (GenericXLogState *) 1;
}

XLogRecPtr
GenericXLogFinish(GenericXLogState *state)
{
	return 1;
}

void
GenericXLogAbort(GenericXLogState *state)
{
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromU64(1000);
}

void
sift_xid_horizon_init(SiftXidHorizonCache *c, FullTransactionId horizon)
{
	memset(c, 0, sizeof(*c));
	c->next = FullTransactionIdFromU64(1000);
}

SiftHorizonStatus
sift_xid_horizon_status(SiftXidHorizonCache *c, TransactionId xid)
{
	return SIFT_H_COMMITTED_NEW;
}

void
sift_xid_cache_init(SiftXidCache *c, Snapshot snap)
{
	memset(c, 0, sizeof(*c));
}

bool
sift_vis_deleted_cached(SiftXidCache *c, TransactionId xmax, CommandId cmax)
{
	return true;
}

void
CheckForSerializableConflictOut(Relation relation, TransactionId xid, Snapshot snapshot)
{
}

#endif
