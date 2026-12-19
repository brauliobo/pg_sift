/*
 * col/f2/l0/hot/write.c - the writers of a hot directory, and the lock of a partition that is too busy (col/f2/l0/hot/int.h).
 */
#include "col/f2/l0/hot/int.h"

/* ---- the writers ---- */

static uint32
my_shard(void)
{
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_shard_0") != NULL)
		return 0;
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_shard_1") != NULL)
		return 1;
#endif
	return sift_l0_shard_of(sift_shm_my_procno(), SIFT_L0_SHARD_ABS_MAX);
}

static SiftL0ShardShm *
hot_entry(SiftL0Table *t, Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, bool href, BlockNumber *dir, uint32 *miss)
{
	SiftL0ShardShm *shm = hot_find_held(t, rel, part_id);

	*dir = shm != NULL ? pg_atomic_read_u32(&shm->dir_blk) : NO_BLOCK;
	pg_read_barrier();
	if (*dir == NO_BLOCK)
		*miss = SIFT_L0_NOT_HOT;
	else if ((pg_atomic_read_u32(&shm->heapref) != 0) != href)
		*miss = SIFT_L0_OTHER_KIND;
	else
	{
		SiftPartitionEntry entry;
		bool		matches;

		PG_TRY();
		{
			matches = sift_manifest_route_check(rel, part_id, key_lo, key_hi, &entry);
		}
		PG_CATCH();
		{
			hot_unhold(shm);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (matches)
			return shm;
		*miss = SIFT_L0_HOT_MOVED;
	}
	if (shm != NULL)
		hot_unhold(shm);
	return NULL;
}

bool
sift_l0_hot_active(Relation rel, uint64 part_id)
{
	SiftL0ShardShm *shm = hot_find_held(hot_table_try(), rel, part_id);
	bool		active;

	if (shm == NULL)
		return false;
	active = pg_atomic_read_u32(&shm->dir_blk) != NO_BLOCK;
	hot_unhold(shm);
	return active;
}

/* A directory that wants a flush is flushed: queued for the worker, and by the writer itself at the hard cap */
static void
flush_if_wanted(Relation rel, uint64 part_id, const uint8 *key_lo, SiftL0ShardShm *shm)
{
	BlockNumber dir = pg_atomic_read_u32(&shm->dir_blk);
	uint32		want;

	pg_read_barrier();
	want = pg_atomic_read_u32(&shm->flush_wanted);
	if (want == SIFT_L0_FLUSH_ASYNC && pg_atomic_compare_exchange_u32(&shm->flush_wanted, &want, SIFT_L0_FLUSH_QUEUED))
		sift_l0_slab_request_flush_ex(rel, part_id, key_lo, true);
	else if (want == SIFT_L0_FLUSH_NOW && dir != NO_BLOCK && pg_atomic_compare_exchange_u32(&shm->flush_wanted, &want, SIFT_L0_FLUSH_RUNNING))
	{
		volatile bool flushed = false;

		PG_TRY();
		{
			flushed = sift_l0_slab_flush_at(rel, part_id, key_lo, &sift_f2_store_open(rel)->spec, dir);
		}
		PG_FINALLY();
		{
			if (!flushed)
			{
				uint32		cur = SIFT_L0_FLUSH_RUNNING;

				pg_atomic_compare_exchange_u32(&shm->flush_wanted, &cur, SIFT_L0_FLUSH_NOW);
			}
		}
		PG_END_TRY();
	}
	else
		SIFT_L0_NOTE_IF(want == SIFT_L0_FLUSH_RUNNING, SIFT_L0_EV_STORM_DEFER);
}

static ErrorData *
hot_abort(SiftHrefIo *h, SiftL0ShardShm *shm, MemoryContext cx, uint32 holdoff)
{
	ErrorData *err;

	MemoryContextSwitchTo(cx);
	err = CopyErrorData();
	FlushErrorState();
	hot_unhold(shm);
	sift_href_io_spare_abort(h, holdoff);
	sift_fsm_note_orphans(&h->rel->rd_locator);
	return err;
}

static pg_noinline uint32
hot_refs(SiftHrefIo *h, Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftL0Bounds *bounds, uint32 *applied)
{
	SiftL0Table *t = hot_table_try();
	BlockNumber dir;
	uint32		miss;
	SiftL0ShardShm *shm = hot_entry(t, rel, part_id, key_lo, key_hi, true, &dir, &miss);
	MemoryContext cx = CurrentMemoryContext;
	uint32		holdoff = InterruptHoldoffCount;
	SiftL0ShardCtx c;
	uint32		result;

	*applied = 0;
	if (shm == NULL)
		return miss;
	if (!sift_l0_hot_widen_bounds(rel, part_id, key_lo, key_hi, dir, bounds))
		return hot_unhold(shm), SIFT_L0_GC_STALE;
	sift_href_io_init(h, rel, (uint32) part_id);
	c = (SiftL0ShardCtx) {.io = &h->io,.shm = shm,.leader_procno = sift_shm_my_procno(),
		.flush_now_pages = sift_maint_here_available() ? SIFT_L0_SLAB_ADAPT_MAX_PAGES : SIFT_L0_SLAB_WATCHDOG_PAGES};
	PG_TRY();
	{
		uint32		part;

		while ((result = sift_l0_href_submit(&t->gc, &c, &rel->rd_locator, part_id, my_shard(), dir, refs + *applied, n - *applied, &part)) == SIFT_L0_GC_NO_PAGES)
		{
			*applied += part;
			sift_href_io_spare_fill(h);
		}
		*applied += part;
		sift_href_io_spare_release(h);
		if (result == SIFT_L0_GC_APPLIED)
			flush_if_wanted(rel, part_id, key_lo, shm);
	}
	PG_CATCH();
	{
		sift_error_rethrow(hot_abort(h, shm, cx, holdoff));
	}
	PG_END_TRY();
	hot_unhold(shm);
	return result;
}

static pg_noinline uint32
hot_batches(SiftHrefIo *h, Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0BatchHeader *const *recs, uint32 nrecs, const SiftL0Bounds *bounds, uint32 *applied, volatile bool *committed)
{
	SiftL0Table *t = hot_table_try();
	BlockNumber dir;
	uint32		miss;
	SiftL0ShardShm *shm = hot_entry(t, rel, part_id, key_lo, key_hi, false, &dir, &miss);
	MemoryContext cx = CurrentMemoryContext;
	uint32		holdoff = InterruptHoldoffCount;
	SiftL0ShardCtx c;
	uint32		result = SIFT_L0_GC_APPLIED;

	*applied = 0;
	if (shm == NULL)
		return miss;
	if (!sift_l0_hot_widen_bounds(rel, part_id, key_lo, key_hi, dir, bounds))
		return hot_unhold(shm), SIFT_L0_GC_STALE;
	sift_href_io_init(h, rel, (uint32) part_id);
	c = (SiftL0ShardCtx) {.io = &h->io,.shm = shm,.committed = committed,.leader_procno = sift_shm_my_procno(),
		.flush_now_pages = sift_maint_here_available() ? SIFT_L0_SLAB_ADAPT_MAX_PAGES : SIFT_L0_SLAB_WATCHDOG_PAGES};
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL &&
			(strstr(sift_test_dsm_fail, "l0_shard_wait_leader") != NULL ||
			 strstr(sift_test_dsm_fail, "l0_shard_wait_follower") != NULL))
		{
			if (strstr(sift_test_dsm_fail, "l0_shard_wait_leader") != NULL)
				sift_href_io_spare_fill(h);
			SIFT_F2_GATE(SIFT_F2_GATE_L0_SHARD);
			if (strstr(sift_test_dsm_fail, "l0_shard_wait_follower") != NULL)
			{
				SiftCombQueue *q = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, my_shard() & SIFT_L0_GC_SHARD_MASK)];
				bool		second = strstr(sift_test_dsm_fail, "l0_shard_wait_follower_2") != NULL;

				for (int i = 0; i < 5000; i++)
				{
					if (pg_atomic_read_u32(&q->test_gathering) != 0 &&
						(!second || pg_atomic_read_u32(&q->wait_head) != SIFT_COMB_NONE))
						break;
					CHECK_FOR_INTERRUPTS();
					pg_usleep(1000);
				}
			}
		}
#endif
		while (*applied < nrecs)
		{
			SiftL0GcReq req = {.locator = rel->rd_locator,.part_id = part_id,.shard_id = (uint16) my_shard(),.expect_slab_blk = dir,
				.expect_pd_blk = NO_BLOCK,.rec = recs[*applied],.rec_bytes = recs[*applied]->bytes};

			result = sift_l0_gc_submit(&t->gc, &req, sift_l0_shard_apply, &c);
			if (result == SIFT_L0_GC_NO_PAGES)
				sift_href_io_spare_fill(h);
			else if (result == SIFT_L0_GC_APPLIED)
			{
				(*applied)++;
				if (committed != NULL)
					*committed = true;
			}
			else
				break;
		}
		sift_href_io_spare_release(h);
		if (result == SIFT_L0_GC_APPLIED)
			flush_if_wanted(rel, part_id, key_lo, shm);
	}
	PG_CATCH();
	{
		sift_error_rethrow(hot_abort(h, shm, cx, holdoff));
	}
	PG_END_TRY();
	hot_unhold(shm);
	return result;
}

uint32
sift_l0_hot_refs(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftL0Bounds *bounds, uint32 *applied)
{
	SiftHrefIo	h;
	return hot_refs(&h, rel, part_id, key_lo, key_hi, refs, n, bounds, applied);
}
uint32
sift_l0_hot_batches(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0BatchHeader *const *recs, uint32 nrecs, const SiftL0Bounds *bounds, uint32 *applied, volatile bool *committed)
{
	SiftHrefIo	h;
	return hot_batches(&h, rel, part_id, key_lo, key_hi, recs, nrecs, bounds, applied, committed);
}

/* ---- the lock of the partition, and when it is too busy ---- */

bool
sift_l0_lock_busy(Relation rel, uint64 part_id)
{
	if (!sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, true))
		return true;
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return false;
}

bool
sift_l0_lock_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, SiftPartitionEntry *e)
{
	sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	if (sift_manifest_route_check(rel, part_id, key_lo, key_hi, e))
		return true;
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return false;
}

/* The lock of the partition was busy (or not): after SIFT_COMB_HOT_STREAK busy ones in a row the partition is one the writers fight for */
bool
hot_partition_is_hot(Relation rel, uint64 part_id, bool busy)
{
	SiftCombQueue *q = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, 0)];

	if (!busy)
	{
		if (pg_atomic_read_u32(&q->contend_streak) != 0)
			pg_atomic_write_u32(&q->contend_streak, 0);
	}
	else if (pg_atomic_add_fetch_u32(&q->contend_streak, 1) >= SIFT_COMB_HOT_STREAK)
		pg_atomic_write_u32(&q->hot_epoch, SIFT_COMB_HOT_EPOCHS);
	return sift_comb_queue_hot(q);
}
