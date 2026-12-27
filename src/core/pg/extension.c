#include "postgres.h"
#include "core/host.h"
#include "storage/lmgr.h"
#include "core/maint/pacer.h"
#include "core/pg/extension.h"

Buffer
sift_pg_extend_to(Relation rel, BufferAccessStrategy strategy, BlockNumber block)
{
	return ExtendBufferedRelTo(BMR_REL(rel), MAIN_FORKNUM, strategy, 0, block, RBM_ZERO_AND_LOCK);
}

void
sift_pg_lock_extension(Relation rel)
{
	LockRelationForExtension(rel, ExclusiveLock);
}

uint32
sift_pg_extend_by(Relation rel, uint32 count)
{
	Buffer bufs[64];
	uint32 got = 0;

	SIFT_INVARIANT(count <= lengthof(bufs), "extension batch exceeds buffer capacity");
	ExtendBufferedRelBy(BMR_REL(rel), MAIN_FORKNUM, sift_maint_ring, EB_SKIP_EXTENSION_LOCK, count, bufs, &got);
	for (uint32 i = 0; i < got; i++)
		ReleaseBuffer(bufs[i]);
	return got;
}
