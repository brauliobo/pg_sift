#include "core/host.h"

#include "access/xlog.h"
#include "storage/lmgr.h"

#include "col/f2/del/pend.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "col/f2/vacuum/run.h"
#include "core/damage.h"
#include "core/f2/gate.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#ifdef SIFT_TESTING
#include "core/shm/dsmreg.h"
#endif

bool
sift_l0_slab_flush_available(Relation rel, const SiftPartitionEntry *entry)
{
	SiftPartTailView tv;

	sift_part_tail_read(rel, entry, &tv);
	if (tv.l0_head == InvalidBlockNumber)
		return true;
	if (!sift_part_lock_acquire(rel, entry->part_id, SIFT_PART_FLUSH, ExclusiveLock, true))
		return false;
	sift_part_lock_release(rel, entry->part_id, SIFT_PART_FLUSH, ExclusiveLock);
	return true;
}

bool
sift_l0_slab_flush_cold(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber head, const uint64 *started)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift l0 slab flush");
	MemoryContext old = MemoryContextSwitchTo(cx);
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(spec);
	BlockNumber *pages;
	int			npages;
	Size		freed;
	bool		admitted;

	sift_l0_slab_read(rel, part_id, head, rb, spec, NULL, &pages, &npages);
	admitted = sift_l0_slab_publish(rel, part_id, key_lo, spec, rb, pages, npages, started);
	sift_rowbuf_free(rb);
	freed = MemoryContextMemAllocated(cx, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	sift_mem_release_os(freed);
	return admitted;
}

bool
sift_l0_slab_flush_at(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber expect_head)
{
	SiftPartitionEntry entry;
	BlockNumber head;
	BlockNumber first_seen = expect_head;
	bool		flushed;
	const uint64 started = sift_maint_step_bytes();
	const uint64 *admission = sift_maint_step_active() ? &started : NULL;
	const uint8 *start = key_lo;
	const uint64 requested = part_id;

	SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
	SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
	if (sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock) || sift_maint_step_spent(sift_f2_step_budget()))
		return false;
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_slab_flush_skip") != NULL)
		return false;
#endif
	for (;;)
	{
		SiftPartTailView tv;

		sift_manifest_lock_part(rel, &part_id, &key_lo, &entry);
		sift_part_tail_read(rel, &entry, &tv);
		head = tv.l0_head;
		if (head != InvalidBlockNumber && (first_seen == InvalidBlockNumber || head == first_seen) &&
			sift_part_lock_acquire(rel, part_id, SIFT_PART_FLUSH, ExclusiveLock, true))
			break;
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (head == InvalidBlockNumber || (first_seen != InvalidBlockNumber && head != first_seen))
			return false;
		first_seen = head;
		sift_part_lock_acquire(rel, part_id, SIFT_PART_FLUSH, ExclusiveLock, false);
		sift_part_lock_release(rel, part_id, SIFT_PART_FLUSH, ExclusiveLock);
		key_lo = start;
		part_id = requested;
	}
	PG_TRY();
	{
#ifdef SIFT_TESTING
		const bool href = sift_l0_slab_is_href(rel, part_id, head);
#endif

		flushed = sift_l0_slab_is_dir(rel, part_id, head) ? sift_l0_hot_flush(rel, part_id, key_lo, spec, head, admission) :
			sift_l0_slab_flush_cold(rel, part_id, key_lo, spec, head, admission);
		if (flushed)
		{
			SIFT_L0_NOTE(SIFT_L0_EV_SLAB_FLUSH);
			SIFT_L0_NOTE_IF(href, SIFT_L0_EV_HREF_FLUSH);
			sift_manifest_find_key(rel, key_lo, &entry);
		}
	}
	PG_FINALLY();
	{
		if (sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock))
			sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		sift_part_lock_release(rel, part_id, SIFT_PART_FLUSH, ExclusiveLock);
	}
	PG_END_TRY();
	sift_f2_pace_pay();
	if (!flushed)
		return false;
	sift_pend_del_request_ready(rel, entry.part_id, entry.key_lo);
	sift_f2_maint_note_flushes(rel, &entry, 1);
	return true;
}

bool
sift_l0_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec)
{
	return sift_l0_slab_flush_at(rel, part_id, key_lo, spec, InvalidBlockNumber);
}
