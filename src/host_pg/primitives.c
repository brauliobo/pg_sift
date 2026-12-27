/*
 * host_pg/primitives.c - Canonical format-independent PostgreSQL host primitives.
 *
 * Shared memory-context, BufFile, and single-block read-copy helpers wrapped in
 * SIFT_HOST_TRY / SIFT_HOST_CATCH so Rust FFI bridges and PG host modules reuse
 * one implementation without duplicating PG_TRY trampolines.
 */
#include "host_pg/ffi_pg.h"
#include "core/sift.h"
#include "utils/rel.h"

#include "access/multixact.h"
#include "access/transam.h"
#include "storage/bufmgr.h"
#include "storage/buffile.h"
#include "storage/bufpage.h"
#include "storage/lwlock.h"
#include "utils/memutils.h"

SiftStatus
sift_host_pg_mcxt_reset(MemoryContext cx, SiftErrBuf *err)
{
	SiftStatus	st;

	if (cx == NULL)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextReset(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_pg_mcxt_delete(MemoryContext cx, SiftErrBuf *err)
{
	SiftStatus	st;

	if (cx == NULL)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextDelete(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_pg_mcxt_create_small(MemoryContext parent, const char *name,
							   MemoryContext *out, SiftErrBuf *err)
{
	SiftStatus	st;

	*out = NULL;
	SIFT_HOST_TRY(err, st)
	{
		*out = AllocSetContextCreateInternal(parent ? parent : CurrentMemoryContext, name, ALLOCSET_SMALL_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_pg_buffile_write(BufFile *f, const void *data, Size len, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		BufFileWrite(f, data, len);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_pg_buffile_read(BufFile *f, void *dst, Size len, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		BufFileReadExact(f, dst, len);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_host_pg_blk_read_copy(Relation rel, BlockNumber blk, BufferAccessStrategy bas,
						   void *dst, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		Buffer		buf;

		if (!BlockNumberIsValid(blk))
			SIFT_CORRUPT(rel, "A link names the invalid block number %u.", blk);
		buf = ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, bas);

		LockBuffer(buf, BUFFER_LOCK_SHARE);
		memcpy(dst, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
	}
	SIFT_HOST_CATCH();
	return st;
}

bool
sift_pg_xid_precedes(TransactionId a, TransactionId b)
{
	return TransactionIdPrecedes(a, b);
}

bool
sift_pg_xid_follows(TransactionId a, TransactionId b)
{
	return TransactionIdFollows(a, b);
}

bool
sift_pg_xid_precedes_or_equals(TransactionId a, TransactionId b)
{
	return TransactionIdPrecedesOrEquals(a, b);
}

bool
sift_pg_mxid_precedes(MultiXactId a, MultiXactId b)
{
	return MultiXactIdPrecedes(a, b);
}

void
sift_pg_lock_buffer(Buffer buffer, int mode)
{
	if (mode == SIFT_BUF_LOCK_NONE)
		LockBuffer(buffer, BUFFER_LOCK_UNLOCK);
	else if (mode == SIFT_BUF_LOCK_SHARE)
		LockBuffer(buffer, BUFFER_LOCK_SHARE);
	else
		LockBuffer(buffer, BUFFER_LOCK_EXCLUSIVE);
}

int
sift_pg_tranche_new(const char *name)
{
	return sift_tranche_new(name);
}

void
sift_pg_tranche_register(int tranche, const char *name)
{
	sift_tranche_register(tranche, name);
}
