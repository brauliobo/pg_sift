#include "core/host.h"

#include "access/xlog.h"
#include "storage/lmgr.h"

#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/slab.h"
#include "col/f2/proj/proj.h"
#include "col/f2/vacuum/run.h"
#include "core/damage.h"
#include "core/derived.h"
#include "core/f2/gate.h"
#include "core/memtrack.h"
#include "core/part_lock.h"


void
sift_l0_slab_flush_cold(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber head)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift l0 slab flush");
	MemoryContext old = MemoryContextSwitchTo(cx);
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(spec);
	BlockNumber *pages;
	int			npages;
	Size		freed;

	sift_l0_slab_read(rel, part_id, head, rb, spec, NULL, &pages, &npages);
	sift_l0_slab_publish(rel, part_id, key_lo, spec, rb, pages, npages);
	sift_rowbuf_free(rb);
	freed = MemoryContextMemAllocated(cx, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	sift_mem_release_os(freed);
}

bool
sift_l0_slab_flush_at(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber expect_head)
{
	SiftPartitionEntry entry;
	BlockNumber head;
	BlockNumber first_seen = expect_head;
	BlockNumber flush_lock;
	LOCKTAG		tag;
	bool		nested;
	const uint8 *start = key_lo;
	const uint64 requested = part_id;

	SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
	SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_PART_LOCK_BLKNO(part_id));
	nested = LockHeldByMe(&tag, ExclusiveLock, false);
	if (nested)
		return false;
	for (;;)
	{
		sift_manifest_lock_part(rel, &part_id, &key_lo, &entry);
		head = entry.l0_slab_blk;
		flush_lock = SIFT_SLAB_FLUSH_LOCK_BLKNO(part_id);
		if (head != InvalidBlockNumber && (first_seen == InvalidBlockNumber || head == first_seen) &&
			ConditionalLockPage(rel, flush_lock, ExclusiveLock))
			break;
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		if (head == InvalidBlockNumber || (first_seen != InvalidBlockNumber && head != first_seen))
			return false;
		first_seen = head;
		LockPage(rel, flush_lock, ExclusiveLock);
		UnlockPage(rel, flush_lock, ExclusiveLock);
		key_lo = start;
		part_id = requested;
	}
	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_PART_LOCK_BLKNO(part_id));
	PG_TRY();
	{
		SIFT_L0_NOTE(SIFT_L0_EV_SLAB_FLUSH);
		SIFT_L0_NOTE_IF(sift_l0_slab_is_href(rel, part_id, head), SIFT_L0_EV_HREF_FLUSH);
		if (!sift_l0_hot_flush(rel, part_id, key_lo, spec, head))
			sift_l0_slab_flush_cold(rel, part_id, key_lo, spec, head);
		sift_manifest_find_key(rel, key_lo, &entry);
	}
	PG_FINALLY();
	{
		if (LockHeldByMe(&tag, ExclusiveLock, false))
			UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		UnlockPage(rel, flush_lock, ExclusiveLock);
	}
	PG_END_TRY();
	sift_f2_maint_note_flushes(rel, &entry, 1);
	if (sift_proj_relation_has(rel))
		sift_proj_refresh_agg_inline(rel, entry.part_id, entry.key_lo, false);
	sift_derived_request_for_base(rel);
	return true;
}

bool
sift_l0_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec)
{
	return sift_l0_slab_flush_at(rel, part_id, key_lo, spec, InvalidBlockNumber);
}
