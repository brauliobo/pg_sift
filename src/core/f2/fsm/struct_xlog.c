#include "core/host.h"

#include "access/xlog.h"
#include "access/xloginsert.h"
#include "access/xlogutils.h"

#include "core/f2/fsm/int.h"
#include "core/f2/fsm/struct_xlog.h"
#include "core/f2/vm_xlog.h"

typedef struct SiftXlStructReuse
{
	RelFileLocator locator;
	BlockNumber blocks[SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES];
} SiftXlStructReuse;

void
sift_fsm_struct_reuse_log(Relation rel, const SiftFsmExtent *ext, uint32 n)
{
	SiftXlStructReuse rec = {.locator = rel->rd_locator};

	if (!sift_vm_rmgr_active() || !RelationNeedsWAL(rel) || !XLogStandbyInfoActive())
		return;
	for (uint32 i = 0; i < n; i++)
		rec.blocks[i] = ext[i].start;
	XLogBeginInsert();
	XLogRegisterData((char *) &rec, offsetof(SiftXlStructReuse, blocks) + n * sizeof(BlockNumber));
	XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_STRUCT_REUSE);
}

void
sift_fsm_struct_reuse_redo(XLogReaderState *r)
{
	const char *data = XLogRecGetData(r);
	uint32 len = XLogRecGetDataLen(r);
	Size header = offsetof(SiftXlStructReuse, blocks);
	SiftXlStructReuse rec;

	if (len <= header || len > sizeof(rec) || (len - header) % sizeof(BlockNumber) != 0)
		elog(PANIC, "sift structural reuse: invalid record length %u", len);
	if (!InHotStandby)
		return;

	memcpy(&rec, data, len);
	for (uint32 i = 0; i < (len - header) / sizeof(BlockNumber); i++)
	{
		Buffer buf = XLogReadBufferExtended(rec.locator, MAIN_FORKNUM, rec.blocks[i], RBM_NORMAL_NO_LOG, InvalidBuffer);

		if (BufferIsValid(buf))
		{
			LockBufferForCleanup(buf);
			UnlockReleaseBuffer(buf);
		}
	}
}
