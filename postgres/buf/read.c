#include "postgres/ffi.h"
#include "utils/rel.h"

SiftStatus sift_host_pg_blk_read_copy(Relation rel, BlockNumber blk, BufferAccessStrategy bas, void *dst, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Buffer		buf;
		if (!BlockNumberIsValid(blk))
			SIFT_CORRUPT(rel, "A link names the invalid block number %u.", blk);
		buf = ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, bas);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		memcpy(dst, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
	); }

void sift_pg_lock_buffer(Buffer buffer, int mode) {
	if (mode == SIFT_BUF_LOCK_NONE)
		LockBuffer(buffer, BUFFER_LOCK_UNLOCK);
	else if (mode == SIFT_BUF_LOCK_SHARE)
		LockBuffer(buffer, BUFFER_LOCK_SHARE);
	else
		LockBuffer(buffer, BUFFER_LOCK_EXCLUSIVE);
}
