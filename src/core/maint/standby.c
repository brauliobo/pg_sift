#include "postgres.h"

#include "access/xlog.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"

#include "core/maint/maint.h"
#include "core/wal_conflict.h"

#ifdef SIFT_TESTING
bool		sift_test_cut_with_standby;
#endif

bool
sift_maint_standby_lag(uint64 *lag_bytes)
{
	XLogRecPtr insert = lag_bytes != NULL ? GetXLogInsertRecPtr() : InvalidXLogRecPtr;
	bool		any = false;

	if (lag_bytes != NULL)
		*lag_bytes = 0;
#ifdef SIFT_TESTING
	if (sift_test_cut_with_standby)
		return false;
#endif
	for (int i = 0; i < max_wal_senders; i++)
	{
		WalSnd	   *w = &WalSndCtl->walsnds[i];
		bool		streams;
		XLogRecPtr replay;

		SpinLockAcquire(&w->mutex);
		streams = w->pid != 0 && w->kind == REPLICATION_KIND_PHYSICAL && w->state != WALSNDSTATE_BACKUP;
		replay = w->apply;
		SpinLockRelease(&w->mutex);
		if (!streams)
			continue;
		if (lag_bytes == NULL)
			return true;
		any = true;
		if (!XLogRecPtrIsInvalid(replay) && replay < insert)
			*lag_bytes = Max(*lag_bytes, insert - replay);
	}
	return any;
}

bool
sift_maint_standby_blocks_tail(void)
{
	return sift_standby_conflicts && sift_maint_standby_streams();
}
