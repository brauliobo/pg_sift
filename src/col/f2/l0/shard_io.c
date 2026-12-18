/*
 * col/f2/l0/shard_io.c - the hot partitions of the micro-slab (col/f2/l0/shard_dir.h): the shared table of the directories that writers go to without a lock of the partition, the
 * group commit of their appends, the promotion of a partition whose lock the writers contend for, and the flush of a directory.
 */
#include "core/errctx.h"
#include "core/shm/budget.h"
#include "core/host.h"

#include "access/transam.h"
#include "storage/ipc.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "core/shm/dsmreg.h"
#include "col/f2/compact/compact.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/store/store.h"
#include "col/f2/l0/shard_dir.h"
#include "core/derived.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"
#include "core/part_lock.h"

#define TABLE_NAME		"sift_l0_gc"
#define TRANCHE_NAME	"sift_l0_claim"
#define NO_BLOCK		InvalidBlockNumber

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0Table
{
	SiftL0GroupCommit gc;
	SiftL0HotTable hot;
} SiftL0Table;

#define HELD_MAX		8

static SiftL0Table *table;

/* The entries this backend holds (nested: a writer that holds one flushes the directory, which holds it again): an exit that no PG_FINALLY sees (FATAL) gives them back, or no other partition gets them */
static SiftL0ShardShm *held[HELD_MAX];
static int	nheld;

static void
release_held(int code, Datum arg)
{
	while (nheld > 0)
		sift_l0_hot_unpin(held[--nheld]);
}

static SiftL0ShardShm *
hold(SiftL0ShardShm *e)
{
	if (e != NULL)
	{
		SIFT_INVARIANT(nheld < HELD_MAX, "sift: a backend holds at most %d entries of the hot partitions", HELD_MAX);
		held[nheld++] = e;
	}
	return e;
}

static void
unhold(SiftL0ShardShm *e)
{
	int			i = nheld - 1;

	while (held[i] != e)
		i--;
	held[i] = held[--nheld];
	sift_l0_hot_unpin(e);
}

static SiftL0ShardShm *
find_held(SiftL0Table *t, Relation rel, uint64 part_id)
{
	return hold(t != NULL ? sift_l0_hot_find(&t->hot, &rel->rd_locator, part_id) : NULL);
}

static SiftL0ShardShm *
claim_held(SiftL0Table *t, Relation rel, uint64 part_id)
{
	return hold(sift_l0_hot_claim(&t->hot, &rel->rd_locator, part_id));
}

static SiftL0Table *
table_base(void *raw)
{
	return (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
table_init(SIFT_DSM_INIT_ARGS)
{
	SiftL0Table *t = table_base(ptr);

	memset(t, 0, sizeof(*t));
	sift_l0_gc_init(&t->gc);
	sift_l0_hot_init(&t->hot, sift_tranche_new(TRANCHE_NAME));
}

/* NULL where the system has no memory for the table: no partition is hot then, and writers keep to the lock of the partition */
static SiftL0Table *
table_try(void)
{
	if (table == NULL)
	{
		void	   *raw = sift_dsm_try(TABLE_NAME, sizeof(SiftL0Table) + PG_CACHE_LINE_SIZE, table_init);

		if (raw == NULL)
			return NULL;
		sift_shm_register_before_exit(release_held, 0);
		table = table_base(raw);
		sift_tranche_register(table->hot.claim_lock.tranche, TRANCHE_NAME);
	}
	return table;
}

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
	SiftL0ShardShm *shm = find_held(t, rel, part_id);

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
			unhold(shm);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (matches)
			return shm;
		*miss = SIFT_L0_HOT_MOVED;
	}
	if (shm != NULL)
		unhold(shm);
	return NULL;
}

bool
sift_l0_hot_active(Relation rel, uint64 part_id)
{
	SiftL0ShardShm *shm = find_held(table_try(), rel, part_id);
	bool		active;

	if (shm == NULL)
		return false;
	active = pg_atomic_read_u32(&shm->dir_blk) != NO_BLOCK;
	unhold(shm);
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
	unhold(shm);
	sift_href_io_spare_abort(h, holdoff);
	sift_fsm_note_orphans(&h->rel->rd_locator);
	return err;
}

static pg_noinline uint32
hot_refs(SiftHrefIo *h, Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftL0Bounds *bounds, uint32 *applied)
{
	SiftL0Table *t = table_try();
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
		return unhold(shm), SIFT_L0_GC_STALE;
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
	unhold(shm);
	return result;
}

static pg_noinline uint32
hot_batches(SiftHrefIo *h, Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0BatchHeader *const *recs, uint32 nrecs, const SiftL0Bounds *bounds, uint32 *applied, volatile bool *committed)
{
	SiftL0Table *t = table_try();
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
		return unhold(shm), SIFT_L0_GC_STALE;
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
	unhold(shm);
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
static bool
partition_is_hot(Relation rel, uint64 part_id, bool busy)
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

/* ---- promotion ---- */

/* The oldest transaction that can write to a directory made now: the horizon of the table reads it from the entry's anchor; the shared horizon, as the relation may be an index */
static FullTransactionId
xid_floor(void)
{
	return sift_xid_fxid_at(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL));
}

static void
commit_anchor(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const uint8 *key_lo, BlockNumber anchor, SiftL0Totals totals, const SiftL0Bounds *bounds, volatile bool *committed)
{
	SiftManifestEdit edit = {.part_id = entry->part_id,.key_lo = key_lo,.set_l0_slab = true,
		.new_l0_slab_blk = anchor,.new_l0_pages = totals.pages,.new_l0_rows = totals.rows,
		.set_l0_bounds = bounds != NULL,.committed = committed};

	if (committed != NULL)
		*committed = false;
	if (bounds != NULL)
		edit.new_l0_bounds = *bounds;
	sift_part_tail_commit_heads(rel, entry, tv, &edit);
}

static void
shm_load_sync(SiftL0Table *t, const SiftL0PageIO *io, SiftL0ShardShm *shm, Relation rel, uint64 part_id, BlockNumber dir_blk)
{
	if (pg_atomic_read_u32(&shm->dir_blk) == dir_blk)
		return;
	if (pg_atomic_read_u32(&shm->dir_blk) != NO_BLOCK)
	{
		uint32		held[SIFT_L0_SHARD_ABS_MAX],
					nheld;
		uint32		nshards;
		uint32		holdoff;

		pg_read_barrier();
		nshards = pg_atomic_read_u32(&shm->nshards);
		nheld = sift_l0_gc_lock_shards(&t->gc, &rel->rd_locator, part_id, nshards, held);
		holdoff = InterruptHoldoffCount;
		PG_TRY();
		{
			if (pg_atomic_read_u32(&shm->dir_blk) != dir_blk)
				sift_l0_shm_load(io, shm, dir_blk);
		}
		PG_FINALLY();
		{
			InterruptHoldoffCount = holdoff;
			sift_l0_gc_unlock_shards(&t->gc, held, nheld);
		}
		PG_END_TRY();
	}
	else
		sift_l0_shm_load(io, shm, dir_blk);
}

static void
shm_load_quiet(SiftL0Table *t, const SiftL0PageIO *io, SiftL0ShardShm *shm, Relation rel, uint64 part_id, BlockNumber dir_blk)
{
	SIFT_PG_TRY_QUIET();
	{
		shm_load_sync(t, io, shm, rel, part_id, dir_blk);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

static bool
tail_is_open_refs(const SiftL0PageIO *io, BlockNumber tail)
{
	const char *pg = io->read_lock(io->ctx, tail, SIFT_PT_L0_SLAB);
	bool		open = (SIFT_L0_SL(pg)->flags & (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_SEALED | SIFT_L0_SLAB_SHARD_DIR)) == SIFT_L0_SLAB_HEAPREF;

	io->read_unlock(io->ctx, tail);
	return open;
}

/* The directory in place of the cold chain at anchor (a chain of references that takes appends becomes shard 0; any other is written out first), committed as the anchor */
static void
promote(Relation rel, SiftL0ShardShm *shm, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 part_id, const uint8 *key_lo, BlockNumber anchor, bool href)
{
	SiftHrefIo	h;
	BlockNumber dir;
	SiftL0ShardDirData d;
	uint16		flags = href ? SIFT_L0_DIR_HEAPREF : 0;
	FullTransactionId floor;
	SiftPartitionEntry cur = *entry;
	SiftPartTailView cur_tv = *tv;

	sift_href_io_init(&h, rel, (uint32) part_id);
	if (anchor != NO_BLOCK && !(href && tail_is_open_refs(&h.io, anchor)))
	{
		sift_l0_slab_flush_cold(rel, part_id, key_lo, &sift_f2_store_open(rel)->spec, anchor, NULL);
		anchor = NO_BLOCK;
		if (sift_manifest_find_entry(rel, part_id, key_lo, &cur))
			sift_part_tail_read(rel, &cur, &cur_tv);
	}
	floor = xid_floor();
	dir = anchor == NO_BLOCK ? sift_l0_dir_create(&h.io, SIFT_L0_SHARD_ABS_MAX, NO_BLOCK, 1, flags, floor) :
		sift_l0_dir_promote(&h.io, anchor, SIFT_L0_SHARD_ABS_MAX, floor);
	d = sift_l0_dir_read(&h.io, dir);
	SiftL0Bounds empty_b = anchor == NO_BLOCK ? sift_l0_bounds_empty_known(&sift_f2_store_open(rel)->spec) : cur_tv.l0_bounds;

	commit_anchor(rel, &cur, &cur_tv, key_lo, dir, sift_l0_dir_totals(&h.io, dir, d, false), anchor == NO_BLOCK ? &empty_b : NULL, NULL);
	pg_atomic_write_u32(&shm->flush_wanted, SIFT_L0_FLUSH_NONE);
	sift_l0_shm_load(&h.io, shm, dir);
}

SiftL0Route
sift_l0_settle(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartitionEntry *e, bool href, bool busy)
{
	SiftL0Table *t = table_try();
	SiftL0ShardShm *shm;
	SiftHrefIo	h;
	SiftPartTailView tv;
	bool		is_dir = false,
				other_kind = false;

	if (t == NULL)
		return SIFT_L0_COLD;
	sift_part_tail_read(rel, e, &tv);
	if (tv.l0_head != NO_BLOCK)
	{
		const char *pg;

		sift_href_io_init(&h, rel, (uint32) part_id);
		pg = h.io.read_lock(&h, tv.l0_head, SIFT_PT_L0_SLAB);
		is_dir = sift_l0_page_is_dir(pg);
		other_kind = is_dir && ((SIFT_L0_DIR(pg)->dir_flags & SIFT_L0_DIR_HEAPREF) != 0) != href;
		h.io.read_unlock(&h, tv.l0_head);
	}
	if (other_kind)
		return SIFT_L0_COLD;
	if (!is_dir && !partition_is_hot(rel, part_id, busy))
		return SIFT_L0_COLD;
	if ((shm = claim_held(t, rel, part_id)) == NULL)
		return is_dir ? SIFT_L0_REFUSED : SIFT_L0_COLD;
	PG_TRY();
	{
		if (!is_dir)
			promote(rel, shm, e, &tv, part_id, key_lo, tv.l0_head, href);
		else
			shm_load_sync(t, &h.io, shm, rel, part_id, tv.l0_head);
	}
	PG_CATCH();
	{
		unhold(shm);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	unhold(shm);
	return SIFT_L0_HOT;
}

/* ---- the flush of a directory ---- */

typedef struct DirFlushStamp
{
	uint64		lsn;
	uint64		used;
	uint64		rows;
	uint64		dels;
	uint64		pages;
} DirFlushStamp;

typedef struct HotFlush
{
	Relation	rel;
	uint64		part_id;
	const uint8 *key_lo;
	SiftPartDesc part;
	bool		has_part;
	volatile bool seal_committed;
	volatile bool committed;
	BlockNumber seal_dir;
	uint32		key_sig;
	SiftL0Flush *shards;
	uint64		epoch;
	uint64		started;
	DirFlushStamp stamp;
} HotFlush;

static void
add_flush_stamp(void *ctx, BlockNumber blk, const char *pg)
{
	DirFlushStamp *st = ctx;
	const PageHeaderData *ph = (const PageHeaderData *) pg;
	uint16		type = SiftPageGetOpaque((Page) pg)->type;

	st->lsn += PageGetLSN((Page) pg);
	st->used += ph->pd_lower;
	st->pages++;
	if (type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg))
		st->rows += SIFT_L0_SL(pg)->page_rows;
	else if (type == SIFT_PT_PEND_DEL)
		st->dels += SIFT_L0_PD(pg)->nrecs;
}

static DirFlushStamp
dir_flush_stamp(Relation rel, uint64 part_id, BlockNumber anchor)
{
	DirFlushStamp st = {0};

	sift_l0_dir_pages(rel, part_id, anchor, add_flush_stamp, &st);
	return st;
}

static void
flush_anchor(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	HotFlush   *hf = ctx;
	SiftPartitionEntry cur;
	SiftPartTailView tv;

	SIFT_F2_GATE(SIFT_F2_GATE_HOT_SEAL);
	hf->seal_dir = anchor;
	if (sift_manifest_find_entry(hf->rel, hf->part_id, hf->key_lo, &cur))
	{
		sift_part_tail_read(hf->rel, &cur, &tv);
		commit_anchor(hf->rel, &cur, &tv, hf->key_lo, anchor, totals, NULL, &hf->seal_committed);
	}
	else
		sift_manifest_commit(hf->rel, &(SiftManifestEdit) {.part_id = hf->part_id,.key_lo = hf->key_lo,.set_l0_slab = true,.new_l0_slab_blk = anchor,
			.new_l0_pages = totals.pages,.new_l0_rows = totals.rows,.committed = &hf->seal_committed});
}

static void
flush_publish(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	HotFlush   *hf = ctx;

	sift_manifest_commit(hf->rel, &(SiftManifestEdit) {.part_id = hf->part_id,.key_lo = hf->key_lo,.set_l0_slab = true,
		.new_l0_slab_blk = anchor,.new_l0_pages = totals.pages,.new_l0_rows = totals.rows,.add_parts = &hf->part,.nadd = hf->has_part,.key_sig = hf->key_sig,.committed = &hf->committed});
}

static void
requeue_draining_flush(Relation rel, uint64 part_id, const uint8 *key_lo, SiftL0ShardShm *shm)
{
	uint32		cur = pg_atomic_read_u32(&shm->flush_wanted);

	while (cur < SIFT_L0_FLUSH_ASYNC && !pg_atomic_compare_exchange_u32(&shm->flush_wanted, &cur, SIFT_L0_FLUSH_ASYNC))
		;
	if (cur == SIFT_L0_FLUSH_QUEUED)
		(void) pg_atomic_compare_exchange_u32(&shm->flush_wanted, &cur, SIFT_L0_FLUSH_ASYNC);
	SIFT_PG_TRY_QUIET();
	{
		sift_l0_slab_request_flush_ex(rel, part_id, key_lo, true);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

/* A directory with no shared entry has no shard writers. */
static bool
flush_whole(HotFlush *hf, const SiftPartSpec *spec, BlockNumber anchor)
{
	SiftHrefIo	h;
	SiftRowBuf * volatile rb = NULL;
	MemoryContext old_cx = CurrentMemoryContext;
	bool		admitted;

	sift_href_io_init(&h, hf->rel, (uint32) hf->part_id);
	PG_TRY();
	{
		/* check-memory: allow bounded to one micro-slab: the rows the directory holds */
		rb = sift_rowbuf_new(spec);
		sift_l0_slab_read(hf->rel, hf->part_id, anchor, rb, spec, NULL, NULL, NULL);
		admitted = sift_l0_slab_write_part(hf->rel, hf->part_id, spec, rb, &hf->part, NULL);
		if (admitted)
		{
			hf->has_part = BlockNumberIsValid(hf->part.header_blk);
			flush_publish(hf, NO_BLOCK, (SiftL0Totals) {0});
			sift_l0_dir_release(&h.io, anchor, true);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (hf->has_part && !hf->committed)
			sift_compact_release_outputs_quiet(hf->rel, hf->part_id, &hf->part, 1);
		if (hf->committed)
			sift_l0_dir_release(&h.io, anchor, true);
		if (rb != NULL)
			sift_rowbuf_free(rb);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&hf->rel->rd_locator);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_rowbuf_free(rb);
	return admitted;
}

static bool
admit_hot_part(Relation rel, uint64 bytes, void *arg)
{
	HotFlush   *hf = arg;
	SiftL0Flush *f = hf->shards;
	SiftPartitionEntry current;
	const uint64 rotation = f->shm != NULL ? sift_maint_page_write_cost(rel, 24 + 4 * SIFT_L0_SHARD_ABS_MAX) : 0;
	bool		matches;

	sift_part_lock_acquire(rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	sift_manifest_find_key(rel, hf->key_lo, &current);
	matches = current.part_id == hf->part_id && sift_part_l0_head(rel, &current) == f->old_dir;
	if (matches)
	{
		if (f->shm != NULL)
			matches = sift_l0_flush_pause(f, f->old_dir, &hf->epoch);
		else if (table_try() != NULL)
			matches = false;
		else
		{
			DirFlushStamp now = dir_flush_stamp(rel, hf->part_id, f->old_dir);

			matches = memcmp(&now, &hf->stamp, sizeof(now)) == 0;
		}
	}
	if (matches)
	{
		if (sift_maint_step_can_write_since(sift_f2_step_budget(), bytes + rotation, true, hf->started))
		{
			if (f->shm != NULL)
			{
				sift_l0_flush_seal(f, flush_anchor, hf);
				sift_part_lock_release(rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
			}
			return true;
		}
		if (f->shm != NULL)
			sift_l0_flush_resume(f, f->old_dir);
	}
	sift_part_lock_release(rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return false;
}

static bool
flush_shared(HotFlush *hf, const SiftPartSpec *spec, SiftL0Table *t, SiftL0ShardShm *shm, BlockNumber anchor, bool budgeted)
{
	SiftHrefIo	h;
	SiftL0Flush *f = palloc(sizeof(*f));
	SiftRowBuf * volatile rb = NULL;
	MemoryContext old_cx = CurrentMemoryContext;
	const SiftPartAdmission admission = {.before_write = admit_hot_part,.arg = hf};
	bool		admitted;

	*f = (SiftL0Flush) {.io = &h.io,.gc = t != NULL ? &t->gc : NULL,.shm = shm,.old_dir = anchor,.active_dir = NO_BLOCK,.replacement = NO_BLOCK};
	hf->shards = f;
	sift_href_io_init(&h, hf->rel, (uint32) hf->part_id);
	PG_TRY();
	{
		f->floor = xid_floor();
		if (shm != NULL)
			shm_load_sync(t, &h.io, shm, hf->rel, hf->part_id, anchor);
		if (budgeted)
		{
			if (shm != NULL)
				hf->epoch = sift_l0_flush_epoch(f);
			else
				hf->stamp = dir_flush_stamp(hf->rel, hf->part_id, anchor);
		}
		else
			sift_l0_flush_seal(f, flush_anchor, hf);
		sift_part_lock_release(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (!budgeted)
			SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH);
		/* check-memory: allow bounded to one micro-slab: the rows of the directory */
		rb = sift_rowbuf_new(spec);
		sift_l0_slab_read(hf->rel, hf->part_id, anchor, rb, spec, NULL, NULL, NULL);
		if (budgeted)
			SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH_PREPARE);
		admitted = sift_l0_slab_write_part(hf->rel, hf->part_id, spec, rb, &hf->part, budgeted ? &admission : NULL);
		if (admitted)
		{
			hf->has_part = BlockNumberIsValid(hf->part.header_blk);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_hot_flush") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the part of a hot flush was written and its publication failed (l0_hot_flush)")));	/* check-errors: allow */
#endif
			if (shm != NULL)
			{
				sift_part_lock_acquire(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
				f->flush_now_pages = sift_maint_here_available() ? SIFT_L0_SLAB_ADAPT_MAX_PAGES : SIFT_L0_SLAB_WATCHDOG_PAGES;
				sift_l0_flush_publish(f, flush_publish, hf);
				sift_part_lock_release(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
				sift_l0_flush_retire(f);
			}
			else
			{
				flush_publish(hf, NO_BLOCK, (SiftL0Totals) {0});
				sift_part_lock_release(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
				sift_l0_dir_release(&h.io, anchor, true);
			}
		}
		sift_rowbuf_free(rb);
		rb = NULL;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (hf->has_part && !hf->committed)
			sift_compact_release_outputs_quiet(hf->rel, hf->part_id, &hf->part, 1);
		if (shm != NULL && !hf->committed && (hf->seal_committed || pg_atomic_read_u32(&shm->dir_blk) == NO_BLOCK))
		{
			shm_load_quiet(t, &h.io, shm, hf->rel, hf->part_id, hf->seal_committed ? hf->seal_dir : anchor);
			if (hf->seal_committed)
				requeue_draining_flush(hf->rel, hf->part_id, hf->key_lo, shm);
		}
		if (rb != NULL)
			sift_rowbuf_free(rb);
		if (shm != NULL)
			unhold(shm);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&hf->rel->rd_locator);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (shm != NULL)
		unhold(shm);
	pfree(f);
	return admitted;
}

bool
sift_l0_hot_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber anchor, const uint64 *started)
{
	SiftL0Table *t;
	SiftL0ShardShm *shm;
	HotFlush hf = {.rel = rel,.part_id = part_id,.key_lo = key_lo,.seal_dir = NO_BLOCK,.key_sig = sift_f2_spec_key_sig(spec),.started = started != NULL ? *started : 0};
	bool		admitted;

	t = table_try();
	shm = t != NULL ? claim_held(t, rel, part_id) : NULL;
	if (shm == NULL && started == NULL)
		admitted = flush_whole(&hf, spec, anchor);
	else if (shm == NULL && t != NULL)
		return false;
	else
		admitted = flush_shared(&hf, spec, t, shm, anchor, started != NULL);
	if (admitted)
	{
		sift_comb_queue_cool(&sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, 0)]);
		sift_derived_request_for_base_part(rel, part_id, hf.has_part && hf.part.level > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED, 0);
	}
	return admitted;
}

/* ---- what a directory holds ---- */

bool
sift_l0_slab_is_dir(Relation rel, uint64 part_id, BlockNumber blk)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	bool		dir = sift_l0_page_is_dir((const char *) BufferGetPage(buf));

	UnlockReleaseBuffer(buf);
	return dir;
}

static void
scan_dir_read(SiftHrefIo *h, BlockNumber anchor, const SiftL0ScanVisitor *v)
{
	uint32		holdoff = InterruptHoldoffCount;

	PG_TRY();
	{
		sift_l0_scan(&h->io, anchor, v, true);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&h->x, holdoff, h->rd);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_l0_dir_pages(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx)
{
	SiftHrefIo	h;
	SiftL0ScanVisitor v = {.page = visit,.ctx = ctx};

	sift_href_io_init(&h, rel, (uint32) part_id);
	scan_dir_read(&h, anchor, &v);
}

void
sift_l0_slab_units(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber head), void *ctx)
{
	SiftHrefIo	h;
	SiftL0ScanVisitor v = {.slab = visit,.ctx = ctx};

	sift_href_io_init(&h, rel, (uint32) part_id);
	scan_dir_read(&h, anchor, &v);
}

static void
count_rows(void *ctx, BlockNumber blk, const char *pg)
{
	if (SiftPageGetOpaque((Page) pg)->type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg))
		*(uint64 *) ctx += SIFT_L0_SL(pg)->page_rows;
}

uint64
sift_l0_dir_rows(Relation rel, uint64 part_id, BlockNumber anchor)
{
	uint64		rows = 0;

	sift_l0_dir_pages(rel, part_id, anchor, count_rows, &rows);
	return rows;
}

static void
add_stamp(void *ctx, BlockNumber blk, const char *pg)
{
	SiftChainStamp *st = ctx;
	const SiftL0SlabPageData *sl = SIFT_L0_SL(pg);

	st->lsn += PageGetLSN((Page) pg);
	st->pages++;
	if (SiftPageGetOpaque((Page) pg)->type != SIFT_PT_L0_SLAB || sift_l0_page_is_dir(pg))
		return;
	st->count += sl->page_rows;
	if (!FullTransactionIdIsValid(st->max_xid) || FullTransactionIdFollows(sl->max_xid, st->max_xid))
		st->max_xid = sl->max_xid;
}

SiftChainStamp
sift_l0_dir_stamp(Relation rel, uint64 part_id, BlockNumber anchor)
{
	SiftChainStamp st = {0};

	sift_l0_dir_pages(rel, part_id, anchor, add_stamp, &st);
	return st;
}

#ifdef SIFT_TESTING
/* The entry of the partition held by this backend, which then exits as a FATAL error does: what a backend terminated in the middle of a flush of the directory leaves */
void
sift_l0_hot_test_hold_fatal(Relation rel, uint64 part_id)
{
	SiftL0Table *t = table_try();

	if (t == NULL || claim_held(t, rel, part_id) == NULL)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift: no entry of the hot partitions for partition %llu", (unsigned long long) part_id),
						errhint("Load pg_sift in shared_preload_libraries and call it while the table of hot partitions has a free entry.")));
	ereport(FATAL, (errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("sift: the backend exits holding the entry of partition %llu (test)", (unsigned long long) part_id)));
}

/* The directory that the one at anchor drains; NO_BLOCK when it drains none */
BlockNumber
sift_l0_hot_test_draining(Relation rel, uint64 part_id, BlockNumber anchor)
{
	SiftHrefIo	h;
	sift_href_io_init(&h, rel, (uint32) part_id);
	return sift_l0_dir_read(&h.io, anchor).draining_slab_blk;
}
bool
sift_l0_hot_test_promote(Relation rel, const SiftPartitionEntry *part, bool href)
{
	SiftPartitionEntry e;
	SiftL0Route route = SIFT_L0_COLD;
	if (!sift_l0_lock_range(rel, part->part_id, part->key_lo, part->key_hi, &e))
		return false;
	for (int i = 0; i < SIFT_COMB_HOT_STREAK && route != SIFT_L0_HOT; i++)
		route = sift_l0_settle(rel, e.part_id, e.key_lo, &e, href, true);
	sift_part_lock_release(rel, e.part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return route == SIFT_L0_HOT;
}
uint32
sift_l0_hot_test_holders(Relation rel, uint64 part_id)
{
	SiftL0Table *t = table_try();
	SiftL0ShardShm *shm = find_held(t, rel, part_id);
	uint32		n;
	if (shm == NULL)
		return 0;
	n = pg_atomic_read_u32(&shm->active) - 1;
	unhold(shm);
	return n;
}
#endif
