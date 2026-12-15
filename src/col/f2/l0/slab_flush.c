#include "core/host.h"

#include "access/xlog.h"
#include "storage/lmgr.h"

#include "col/f2/del/pend.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "col/f2/meta.h"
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
	sift_col_meta_maybe_upgrade_24(rel);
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

void
sift_l0_bounds_set_keys(SiftL0Bounds *b, uint32 key_sig, const uint8 *lo, const uint8 *hi)
{
	SiftBound	sb;

	b->flags |= SIFT_L0B_HAS_KEYS;
	b->key_sig = key_sig;
	memcpy(b->key_lo, lo, SIFT_BOUND_BYTES);
	memcpy(b->key_hi, hi, SIFT_BOUND_BYTES);
	if (sift_bound_unpack(b->key_lo, &sb) && sift_bound_set_tid(&sb, 0))
		sift_bound_pack(&sb, b->key_lo);
	if (sift_bound_unpack(b->key_hi, &sb) && sift_bound_set_tid(&sb, SIFT_BOUND_TID_MAX))
		sift_bound_pack(&sb, b->key_hi);
}

static inline void
l0_bounds_set_empty_time(SiftL0Bounds *b, const SiftPartSpec *spec, int s, uint32 bit)
{
	if (spec->time_cols[s] > 0)
	{
		b->flags |= bit;
		b->time_min[s] = PG_INT64_MAX;
		b->time_max[s] = PG_INT64_MIN;
	}
}

SiftL0Bounds
sift_l0_bounds_empty_known(const SiftPartSpec *spec)
{
	SiftL0Bounds b = {{0}};

	if (spec == NULL)
		return b;
	if (spec->nsort > 0)
	{
		b.flags |= SIFT_L0B_HAS_KEYS;
		b.key_sig = sift_f2_spec_key_sig(spec);
	}
	l0_bounds_set_empty_time(&b, spec, 0, SIFT_L0B_HAS_TIME0);
	l0_bounds_set_empty_time(&b, spec, 1, SIFT_L0B_HAS_TIME1);
	return b;
}

static inline void
l0_bounds_set_cell_time(SiftL0Bounds *b, const SiftPartSpec *spec, const SiftCell *cells, int s, uint32 bit)
{
	int			c = spec->time_cols[s] - 1;

	if (c < 0 || c >= spec->ncols || spec->kinds[c] != SIFT_CELL_INT || cells[c].tag != 0)
		return;
	b->flags |= bit;
	b->time_min[s] = cells[c].isnull ? PG_INT64_MAX : cells[c].i;
	b->time_max[s] = cells[c].isnull ? PG_INT64_MIN : cells[c].i;
}

SiftL0Bounds
sift_l0_bounds_from_cells(const SiftPartSpec *spec, const uint8 *key, const SiftCell *cells)
{
	SiftL0Bounds b = {{0}};

	if (spec == NULL || cells == NULL)
		return b;
	b.flags = SIFT_L0B_NONEMPTY;
	if (spec->nsort > 0 && key != NULL)
		sift_l0_bounds_set_keys(&b, sift_f2_spec_key_sig(spec), key, key);
	l0_bounds_set_cell_time(&b, spec, cells, 0, SIFT_L0B_HAS_TIME0);
	l0_bounds_set_cell_time(&b, spec, cells, 1, SIFT_L0B_HAS_TIME1);
	return b;
}

bool
sift_l0_hot_widen_bounds(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, BlockNumber dir, const SiftL0Bounds *bounds)
{
	SiftPartitionEntry e;
	SiftPartTailView tv = {0};

	if (bounds == NULL)
		return true;
	if (sift_manifest_route_check(rel, part_id, key_lo, key_hi, &e))
	{
		sift_part_tail_read(rel, &e, &tv);
		if (tv.l0_head == dir && sift_l0_bounds_contains(&tv.l0_bounds, bounds))
			return true;
	}
	if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
		return false;
	PG_TRY();
	{
		sift_part_tail_read(rel, &e, &tv);
		if (tv.l0_head == dir)
			sift_part_tail_widen_l0_bounds(rel, &e, &tv, bounds);
	}
	PG_FINALLY();
	{
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	}
	PG_END_TRY();
	return tv.l0_head == dir;
}
