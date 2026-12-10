/*
 * core/extlock.c - the relation extension lock: see extlock.h
 */
#include "postgres.h"

#include "storage/lmgr.h"
#include "storage/lock.h"

#include "core/errctx.h"
#include "core/extlock.h"
#include "core/maint/pacer.h"
#include "core/sift.h"
#include "core/f1/store/store.h"

static const char extend_owner;
static LockRelId last_extension;

#ifdef SIFT_TESTING
int			sift_test_disk_blocks = 0;

/* A full disk: the file of a relation of sift may not grow past sift.test_disk_blocks blocks */
void
sift_test_check_disk_full(BlockNumber nblocks)
{
	if (sift_test_disk_blocks > 0 && nblocks > (BlockNumber) sift_test_disk_blocks)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: no space left on device")));	/* check-errors: allow */
}
#endif

void
sift_extension_prepare(Relation rel)
{
	sift_errctx_freeze(rel);
	(void) sift_catalog();
}

void
sift_extension_lock(Relation rel)
{
	sift_extension_prepare(rel);
	LockRelationForExtension(rel, ExclusiveLock);
	last_extension = rel->rd_lockInfo.lockRelId;
}

static bool
extension_held(LockRelId id)
{
	LOCKTAG		tag;

	SET_LOCKTAG_RELATION_EXTEND(tag, id.dbId, id.relId);
	return LockHeldByMe(&tag, ExclusiveLock, false);
}

bool
sift_extension_held(Relation rel)
{
	return extension_held(rel->rd_lockInfo.lockRelId);
}

bool
sift_extension_any_held(void)
{
	return OidIsValid(last_extension.relId) && extension_held(last_extension);
}

void
sift_extension_unlock(Relation rel)
{
	UnlockRelationForExtension(rel, ExclusiveLock);
	sift_errctx_thaw(rel);
	SIFT_DIR_TEST_UNLOCKED();
}

void
sift_extension_release(Relation rel)
{
	if (sift_extension_held(rel))
		sift_extension_unlock(rel);
	else
		sift_errctx_thaw(rel);
}

Buffer
sift_extend_zeroed_to_bas(Relation rel, BlockNumber nblocks, BufferAccessStrategy bas)
{
	Buffer		buf;

	sift_test_check_disk_full(nblocks);
	sift_errctx_freeze(&extend_owner);
	PG_TRY();
	{
		buf = ExtendBufferedRelTo(BMR_REL(rel), MAIN_FORKNUM, bas, 0, nblocks, RBM_ZERO_AND_LOCK);
	}
	PG_FINALLY();
	{
		sift_errctx_thaw(&extend_owner);
	}
	PG_END_TRY();
	return buf;
}

Buffer
sift_extend_zeroed_to(Relation rel, BlockNumber nblocks)
{
	return sift_extend_zeroed_to_bas(rel, nblocks, sift_maint_ring);
}

BlockNumber
sift_extend_zeroed_locked_to(Relation rel, BlockNumber eof, BlockNumber nblocks)
{
	sift_test_check_disk_full(nblocks);
	while (eof < nblocks)
	{
		Buffer		bufs[64];
		uint32		want = Min(nblocks - eof, (uint32) lengthof(bufs));
		uint32		got = 0;

		ExtendBufferedRelBy(BMR_REL(rel), MAIN_FORKNUM, sift_maint_ring,
							EB_SKIP_EXTENSION_LOCK, want, bufs, &got);
		for (uint32 i = 0; i < got; i++)
			ReleaseBuffer(bufs[i]);
		eof += got;
	}
	return eof;
}
