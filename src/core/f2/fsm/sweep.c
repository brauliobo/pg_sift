/*
 * core/f2/fsm/sweep.c - the orphan sweep of format major 2 (core/f2/fsm/fsm.h): the extents that a crash, or a failure after the write of a part and before the commit that names it, left allocated
 * and named by nothing go back to the allocator.
 *
 * The sweep names everything the relation holds from the metapage down (the directory of the partitions with its lists, the parts with their extent lists and deletion vectors, the micro-slab and
 * the pending deletes of each partition, the wide values of a sift_table that its granules and its micro-slabs refer to, the column delta chains, the scope directory and its summaries, the projections, the key journal, the lists and the queue of the allocator), takes what is
 * free or queued and the free blocks of the slabs, and what is left below the high-water mark is an orphan. It runs only when no writer has the relation (ExclusiveLock without waiting, the load
 * lock, no VACUUM reading the manifest): no writer is between the allocation of an extent and the commit that names it. Readers allocate nothing and are not excluded, and the lock, unlike
 * AccessExclusiveLock, is not replayed by a standby, so the sweep cancels no query there. It frees nothing, and says why at DEBUG1, when the relation
 * holds a page that is not what its reference says, when
 * two names or a name and a free list overlap, or when the orphans are over half of the index and either no restart since the last sweep or hint of a failed writer explains them, or a second walk under the same hold does not name the same metapage, allocator root, extents and orphan ranges. A page of the extents a part keeps under its generation when its pieces are moved below a cut (col/f2/tail.c) is an orphan like any other when the crash came before the commit that names it: the generation of a page says nothing of whether the live part names it. While a physical standby streams, the
 * orphans enter the quarantine of the allocator as the extents of a compaction do, and the horizon of the standby holds them back.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "common/hashfn.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"
#include "utils/timestamp.h"
#include "utils/hsearch.h"

#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "col/f2/meta.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/f2/block_walk.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/sort.h"
#include "core/spool.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"

#define SIFT_FSM_SWEEP_MAX_PCT	50		/* the share of the index the orphans may be before their cause must be known and a second walk confirm them */

typedef struct Sweep
{
	Relation	rel;
	RelFileLocator file;
	BlockNumber nblocks;
	SiftColMetaPageData meta;
	SiftF2BlockWalk walk;		/* the walker state: root and slabs live here */
	Tuplesortstate *held;
	SiftExtent	last;
	SiftSpool  *gaps;
	Size		nheld;
	uint32		slab;
	uint64		blocks;
	uint32		named[SIFT_NBLK_KINDS];	/* how many of each kind of block the sweep named, for DEBUG1 */
	const char *why;			/* why the sweep gave up */
} Sweep;

static void
hold(Sweep *s, SiftF2BlockKind kind, BlockNumber start, uint32 nblocks)
{
	SiftExtent *last = &s->last;

	s->named[kind] += nblocks;
	if (s->nheld && nblocks && last->nblocks && last->nblocks <= PG_UINT32_MAX - nblocks &&
		((uint64) last->start + last->nblocks == start || (uint64) start + nblocks == last->start))
	{
		last->start = Min(last->start, start);
		last->nblocks += nblocks;
		return;
	}
	if (s->nheld)
		fsm_sort_put(s->held, last->start, last->nblocks);
	*last = (SiftExtent) {.start = start, .nblocks = nblocks};
	s->nheld++;
}

static bool
give_up(Sweep *s, const char *why)
{
	s->why = why;
	return false;
}

/* Cuts [start, end) at the edges of the slabs: a metadata page goes back to its bitmap, a block of the data zone to a list, and one extent is never both */
static void
add_orphans(Sweep *s, uint64 start, uint64 end)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, add_orphans_visits, count));
	s->blocks += end - start;
	while (start < end)
	{
		uint64		stop = end;
		SiftExtent	gap;

		while (s->slab < s->walk.slabs.n)
		{
			const SiftFsmSlab *slab = s->walk.slabs.slab[s->slab];
			uint64		hi = (uint64) slab->start + slab->nblocks;

			if (start < hi)
			{
				stop = Min(end, start < slab->start ? slab->start : hi);
				break;
			}
			s->slab++;
		}
		gap = (SiftExtent) {.start = start, .nblocks = stop - start};
		sift_spool_write(s->gaps, &gap, sizeof(gap));
		start = stop;
	}
}

static bool
orphan_runs(Sweep *s)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, orphan_runs_visits, count));
	uint64		cur = 0;
	SiftExtent	e;

	if (s->nheld)
		fsm_sort_put(s->held, s->last.start, s->last.nblocks);
	tuplesort_performsort(s->held);
	while (fsm_sort_next(s->held, &e))
	{
		if (e.nblocks == 0 || e.start < cur)
			return give_up(s, "two names, or a name and a free list, overlap");
		add_orphans(s, cur, e.start);
		cur = (uint64) e.start + e.nblocks;
	}
	if (cur > s->meta.high_water)
		return give_up(s, "a name lies past the high-water mark");
	add_orphans(s, cur, s->meta.high_water);
	return true;
}

static HTAB *swept_clean;
static MemoryContext swept_context;
static uint64 swept_tick;

static uint64
swept_oldest(void *ctx pg_attribute_unused())
{
	return swept_clean != NULL ? swept_tick : PG_UINT64_MAX;
}

static bool
swept_evict(void *ctx pg_attribute_unused())
{
	if (swept_clean == NULL)
		return false;
	sift_cache_delete_context(swept_context);
	swept_clean = NULL;
	return true;
}

static const SiftCacheKind swept_kind = {"clean_orphan_sweeps", swept_oldest, swept_evict, NULL};

void
sift_fsm_swept_clean_forget(const RelFileLocator *loc)
{
	if (swept_clean != NULL)
		(void) hash_search(swept_clean, loc, HASH_REMOVE, NULL);
}

static bool
swept_clean_here(Relation rel)
{
	if (swept_clean == NULL || hash_search(swept_clean, &rel->rd_locator, HASH_FIND, NULL) == NULL)
		return false;
	swept_tick = sift_cache_tick();
	return true;
}

static bool
remember_swept_clean(Relation rel)
{
	if (!sift_cache_room(8192))
		return false;
	if (swept_clean == NULL)
	{
		static bool registered_kind;
		HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(RelFileLocator)};

		if (!registered_kind)
		{
			sift_cache_register(&swept_kind);
			registered_kind = true;
		}
		ctl.hcxt = swept_context = sift_cache_create_context("sift cache clean orphan sweeps");
		swept_clean = hash_create("sift clean orphan sweeps", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	hash_search(swept_clean, &rel->rd_locator, HASH_ENTER, NULL);
	swept_tick = sift_cache_tick();
	if (!sift_cache_commit())
	{
		(void) swept_evict(NULL);
		return false;
	}
	return true;
}

/*
 * Tagged lock-free hints for relation files that an error path left extents in (sift_fsm_note_orphans): the next VACUUM or check sweeps them without a server restart.
 * Each 64-bit slot pairs a 48-bit RelFileLocator fingerprint tag with a 16-bit count so unrelated relations sharing a 1 kB table do not trigger spurious sweeps across concurrent backends.
 */
#define ORPHAN_HINTS		126
#define ORPHAN_HINT_PROBES	16
#define ORPHAN_TAG_MASK		(~UINT64CONST(0xFFFF))
#define ORPHAN_CNT_MASK		UINT64CONST(0xFFFF)

typedef struct OrphanHints
{
	pg_atomic_uint64 slot[ORPHAN_HINTS];
	pg_atomic_uint64 overflow;
	uint64		life;			/* when the shared memory of the server was made, in milliseconds kept to 32 bits and never 0: a restart after a crash, which keeps the start of the postmaster, makes it anew */
} OrphanHints;

StaticAssertDecl(sizeof(OrphanHints) == 1024, "OrphanHints must stay 1 kB");

static void
orphan_hints_init(SIFT_DSM_INIT_ARGS)
{
	OrphanHints *h = ptr;

	for (int i = 0; i < ORPHAN_HINTS; i++)
		pg_atomic_init_u64(&h->slot[i], 0);
	pg_atomic_init_u64(&h->overflow, 0);
	h->life = (uint32) (GetCurrentTimestamp() / 1000) | 1;
}

static OrphanHints *hints;
static bool hints_tried;

static OrphanHints *
orphan_hints(void)
{
	/* MEM[MEM-SHM-19]: DSM orphan hints sift_orphan_hint_2 (1 kB fixed) */
	if (hints == NULL && !hints_tried && !sift_shm_is_exiting())
	{
		hints_tried = true;
		hints = sift_dsm_try("sift_orphan_hint_2", sizeof(OrphanHints), orphan_hints_init);
	}
	return hints;
}

/* The life of the shared memory of this server (OrphanHints.life); 0 when the hints are out of reach, a life no sweep counts as its own */
static uint32
shm_life(void)
{
	OrphanHints *h = orphan_hints();

	return h != NULL ? (uint32) h->life : 0;
}

static uint64
orphan_tag(const RelFileLocator *loc, uint32 *start_idx)
{
	uint32		h1 = hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator));
	uint32		h2 = hash_bytes((const unsigned char *) &loc->relNumber, sizeof(loc->relNumber)) ^
					 (uint32) loc->dbOid ^ ((uint32) loc->spcOid * 0x9e3779b1U);
	uint64		tag = ((((uint64) h1 << 32) | h2) & ORPHAN_TAG_MASK);

	*start_idx = h1 % ORPHAN_HINTS;
	return tag != 0 ? tag : UINT64CONST(0x10000);
}

typedef struct FsmAllocTouched
{
	RelFileLocator loc;
	SubTransactionId subid;
} FsmAllocTouched;

#define FSM_ALLOC_INLINE	16

static FsmAllocTouched inline_touched[FSM_ALLOC_INLINE];
static FsmAllocTouched *alloc_touched = inline_touched;
static int	nalloc_touched;
static int	cap_alloc_touched = FSM_ALLOC_INLINE;
static bool alloc_cb_registered;

static void
note_all_alloc_orphans(void)
{
	for (int i = 0; i < nalloc_touched; i++)
		sift_fsm_note_orphans(&alloc_touched[i].loc);
	nalloc_touched = 0;
}

static void
alloc_xact_cb(XactEvent event, void *arg pg_attribute_unused())
{
	if (!sift_xact_is_end(event))
		return;
	if (event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT)
		note_all_alloc_orphans();
	else
		nalloc_touched = 0;
	alloc_touched = inline_touched;
	cap_alloc_touched = FSM_ALLOC_INLINE;
}

static bool
alloc_has_entry(const RelFileLocator *loc, SubTransactionId subid, int limit)
{
	for (int i = limit - 1; i >= 0; i--)
		if (RelFileLocatorEquals(alloc_touched[i].loc, *loc) && alloc_touched[i].subid == subid)
			return true;
	return false;
}

static void
alloc_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	int			kept = 0;

	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	for (int i = 0; i < nalloc_touched; i++)
	{
		FsmAllocTouched t = alloc_touched[i];

		if (t.subid == mySubid && event == SUBXACT_EVENT_ABORT_SUB)
		{
			sift_fsm_note_orphans(&t.loc);
			continue;
		}
		if (t.subid == mySubid)
		{
			if (alloc_has_entry(&t.loc, parentSubid, kept))
				continue;
			t.subid = parentSubid;
		}
		alloc_touched[kept++] = t;
	}
	nalloc_touched = kept;
}

static void
alloc_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	if (hints == NULL && hints_tried)
	{
		nalloc_touched = 0;
		return;
	}
	note_all_alloc_orphans();
}

void
sift_fsm_track_alloc(Relation rel)
{
	SubTransactionId subid;

	if (rel == NULL)
		return;
	/* Attach DSM orphan hints before FATAL exit so alloc_exit_cb never touches DSM creation during proc_exit. */
	(void) orphan_hints();
	if (!alloc_cb_registered)
	{
		sift_xact_callback(alloc_xact_cb, NULL);
		sift_subxact_callback(alloc_subxact_cb, NULL);
		sift_shm_register_before_exit(alloc_exit_cb, 0);
		alloc_cb_registered = true;
	}
	if (IsTransactionState())
		sift_xact_touch();
	subid = IsTransactionState() ? GetCurrentSubTransactionId() : InvalidSubTransactionId;
	if (alloc_has_entry(&rel->rd_locator, subid, nalloc_touched))
		return;
	if (nalloc_touched == cap_alloc_touched)
	{
		int			next = cap_alloc_touched * 2;
		Size		bytes = (Size) next * sizeof(FsmAllocTouched);

		alloc_touched = alloc_touched == inline_touched
			? memcpy(MemoryContextAlloc(TopTransactionContext, bytes), inline_touched, sizeof(inline_touched))
			: repalloc(alloc_touched, bytes);
		cap_alloc_touched = next;
	}
	alloc_touched[nalloc_touched++] = (FsmAllocTouched) {.loc = rel->rd_locator, .subid = subid};
}

static void
orphan_hint_read(Relation rel, uint64 *slot_out, uint64 *ovf_out)
{
	OrphanHints *t = orphan_hints();
	uint32		idx0;
	uint64		tag,
				slot = 0;

	if (slot_out != NULL)
		*slot_out = 0;
	if (ovf_out != NULL)
		*ovf_out = 0;
	if (t == NULL)
		return;
	tag = orphan_tag(&rel->rd_locator, &idx0);
	for (int k = 0; k < ORPHAN_HINT_PROBES; k++)
	{
		uint64 cur = pg_atomic_read_u64(&t->slot[(idx0 + k) % ORPHAN_HINTS]);

		if ((cur & ORPHAN_TAG_MASK) == tag)
		{
			slot = cur;
			break;
		}
	}
	if (slot_out != NULL)
		*slot_out = slot;
	if (ovf_out != NULL)
		*ovf_out = pg_atomic_read_u64(&t->overflow);
}

static bool
orphan_hint_pending(Relation rel)
{
	uint64		slot,
				ovf;

	orphan_hint_read(rel, &slot, &ovf);
	return slot != 0 || ovf != 0;
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
	OrphanHints *t = orphan_hints();
	uint32		idx0;
	uint64		tag;

	if (t == NULL)
		return;
	tag = orphan_tag(loc, &idx0);
	for (int k = 0; k < ORPHAN_HINT_PROBES; k++)
	{
		pg_atomic_uint64 *s = &t->slot[(idx0 + k) % ORPHAN_HINTS];
		uint64		cur = pg_atomic_read_u64(s);

		while ((cur & ORPHAN_TAG_MASK) == tag)
		{
			uint64 next = (cur & ORPHAN_CNT_MASK) < ORPHAN_CNT_MASK ? cur + 1 : cur;

			if (next == cur || pg_atomic_compare_exchange_u64(s, &cur, next))
				return;
		}
	}
	for (int k = 0; k < ORPHAN_HINT_PROBES; k++)
	{
		pg_atomic_uint64 *s = &t->slot[(idx0 + k) % ORPHAN_HINTS];
		uint64		cur = pg_atomic_read_u64(s);

		while (cur == 0 || (cur & ORPHAN_TAG_MASK) == tag)
		{
			uint64 next = cur == 0 ? (tag | 1) : ((cur & ORPHAN_CNT_MASK) < ORPHAN_CNT_MASK ? cur + 1 : cur);

			if (next == cur || pg_atomic_compare_exchange_u64(s, &cur, next))
				return;
		}
	}
	pg_atomic_fetch_add_u64(&t->overflow, 1);
}

/* A complete sweep took what the error paths counted before it started */
static void
orphan_hint_clear(Relation rel, uint64 slot_seen, uint64 ovf_seen)
{
	OrphanHints *t = orphan_hints();

	if (t == NULL)
		return;
	if (ovf_seen != 0)
		(void) pg_atomic_compare_exchange_u64(&t->overflow, &ovf_seen, 0);
	if (slot_seen != 0)
	{
		uint32		idx0;
		uint64		tag = orphan_tag(&rel->rd_locator, &idx0);

		for (int k = 0; k < ORPHAN_HINT_PROBES; k++)
		{
			pg_atomic_uint64 *s = &t->slot[(idx0 + k) % ORPHAN_HINTS];
			uint64		cur = pg_atomic_read_u64(s);

			if ((cur & ORPHAN_TAG_MASK) == tag)
			{
				uint64 expect = slot_seen;

				(void) pg_atomic_compare_exchange_u64(s, &expect, 0);
				break;
			}
		}
	}
}

bool
sift_fsm_sweep_due(Relation rel)
{
	Buffer		buf;
	bool		due;

	if (orphan_hint_pending(rel))
		return true;
	if (swept_clean_here(rel))
		return false;
	buf = sift_blk_read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE);
	due = shm_life() == 0 || FSMM(BufferGetPage(buf))->swept_start != shm_life();
	UnlockReleaseBuffer(buf);
	return due;
}

/* Records that this server has swept the relation: the sweep named every page and freed what nothing names, so the window of the last batch of a pool has none that it leaves unnamed any more */
static pg_noinline void
mark_swept_try(Relation rel, Buffer buf0, SiftXlog *x, uint32 holdoff)
{
	PG_TRY();
	{
		Page		root;

		*x = sift_xlog_start(rel);
		root = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
		FSMM(root)->swept_start = shm_life();
		FSMM(root)->pool_lo = FSMM(root)->pool_mask = 0;
		sift_fsm_root_seal(root);
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

static void
mark_swept(Relation rel)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = {0};

	mark_swept_try(rel, buf0, &x, holdoff);
	UnlockReleaseBuffer(buf0);
}

void
sift_fsm_mark_clean_init(Relation rel)
{
	if (RecoveryInProgress())
		return;
	mark_swept(rel);
	remember_swept_clean(rel);
}

static void
sweep_emit(void *ctx, SiftF2BlockKind kind, uint64 gen pg_attribute_unused(), BlockNumber start, uint32 nblocks)
{
	hold(ctx, kind, start, nblocks);
}

/* Names everything the relation holds; false (and why) when it holds something the sweep cannot name */
static bool
collect(Sweep *s)
{
	bool		ok;

	s->walk = (SiftF2BlockWalk) {
		.rel = s->rel,
		.meta = s->meta,
		.emit = sweep_emit,
		.ctx = s,
		.strict = false,
		.walk_free = true,
		.emit_pool = false,
		.keep_slabs = true,
	};
	ok = sift_f2_walk_blocks(&s->walk);
	s->why = s->walk.why;
	return ok;
}

static Sweep
sweep_begin(Relation rel)
{
	return (Sweep) {.rel = rel,.file = rel->rd_locator,.nblocks = RelationGetNumberOfBlocks(rel),
		.meta = sift_col_meta_read(rel),.held = fsm_sort_begin(false),
		.gaps = sift_spool_budget(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4))};
}

static bool
same_ranges(SiftSpool *a, SiftSpool *b)
{
	SiftExtent	x,
				y;

	if (sift_spool_len(a) != sift_spool_len(b))
		return false;
	sift_spool_rewind(a);
	sift_spool_rewind(b);
	for (uint64 left = sift_spool_len(a) / sizeof(SiftExtent); left > 0; left--)
	{
		sift_spool_read(a, &x, sizeof(x));
		sift_spool_read(b, &y, sizeof(y));
		if (x.start != y.start || x.nblocks != y.nblocks)
			return false;
	}
	return true;
}

/* A second walk of the relation from its block 0, under the same hold, that names the same file, metapage, allocator root, extents of each kind and orphan ranges */
static bool
orphans_confirmed(Sweep *s)
{
	Sweep		t = sweep_begin(s->rel);
	bool		same;

	same = collect(&t) && orphan_runs(&t) &&
		RelFileLocatorEquals(t.file, s->file) && t.nblocks == s->nblocks &&
		memcmp(&t.meta, &s->meta, sizeof(t.meta)) == 0 &&
		memcmp(t.walk.root.data, s->walk.root.data, BLCKSZ) == 0 &&
		memcmp(t.named, s->named, sizeof(t.named)) == 0 &&
		t.nheld == s->nheld && t.blocks == s->blocks && same_ranges(s->gaps, t.gaps);
	tuplesort_end(t.held);
	sift_spool_close(t.gaps);
	return same || give_up(s, "a second walk named other extents or orphans");
}

/* What made the orphans is known: a writer that ended with extents unnamed left a hint, or the server restarted since the last sweep, so no holder of an extent outlived it */
static bool
orphans_explained(const Sweep *s, bool hinted)
{
	const uint32 last = FSMM(s->walk.root.data)->swept_start;

	return hinted || (last != 0 && shm_life() != 0 && last != shm_life());
}

/* Orphans over half of the index may be a reference the walk missed: they are freed only when what made them is known and a second walk confirms every range */
static bool
orphans_safe(Sweep *s, bool hinted)
{
	if (s->blocks * 100 <= (uint64) s->meta.high_water * SIFT_FSM_SWEEP_MAX_PCT)
		return true;
	if (!orphans_explained(s, hinted))
		return give_up(s, "the orphans are over half of the index and no restart or failed writer explains them");
	return orphans_confirmed(s);
}

static void
release_orphans(Sweep *s)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, release_orphans_visits, count));
	SiftExtent	batch[SIFT_FSM_PAGE_CAP];
	uint64		left = sift_spool_len(s->gaps) / sizeof(SiftExtent);
	FullTransactionId safexid = sift_maint_standby_streams() ? ReadNextFullTransactionId() : InvalidFullTransactionId;

	sift_spool_rewind(s->gaps);
	while (left > 0)
	{
		int			n = Min(left, lengthof(batch));

		sift_spool_read(s->gaps, batch, n * sizeof(SiftExtent));
		sift_fsm_release(s->rel, batch, n, safexid);
		left -= n;
	}
	(void) sift_fsm_reclaim(s->rel);
}

static void
say_named(const Sweep *s, uint64 orphans)
{
	StringInfoData buf;

	initStringInfo(&buf);
	for (int k = 0; k < SIFT_NBLK_KINDS; k++)
		if (s->named[k] > 0)
			appendStringInfo(&buf, "%s%s %u", buf.len > 0 ? ", " : "", sift_f2_block_label((SiftF2BlockKind) k), s->named[k]);
	ereport(DEBUG1, (errmsg("sift index \"%s\": the orphan sweep named %s; named extents %zu; orphans %llu", RelationGetRelationName(s->rel), buf.data, (size_t) s->nheld, (unsigned long long) orphans)));
	pfree(buf.data);
}

static uint64
sweep_locked(Relation rel)
{
	Sweep		s = sweep_begin(rel);
	uint64		blocks = 0;
	uint64		hint_slot = 0,
				hint_ovf = 0;
	bool		complete = false;

	orphan_hint_read(rel, &hint_slot, &hint_ovf);

	complete = collect(&s) && orphan_runs(&s) && orphans_safe(&s, hint_slot != 0 || hint_ovf != 0);
	tuplesort_end(s.held);
	if (!complete)
	{
		ereport(DEBUG1, (errmsg("sift index \"%s\": the orphan sweep gave up: %s", RelationGetRelationName(rel), s.why)));
		blocks = 0;
	}
	else
	{
		blocks = s.blocks;
		say_named(&s, blocks);
		if (blocks > 0)
			release_orphans(&s);
	}
	sift_spool_close(s.gaps);
	if (blocks > 0)
		ereport(LOG, (errmsg("sift index \"%s\": the orphan sweep freed %llu blocks", RelationGetRelationName(rel), (unsigned long long) blocks)));
	if (!complete)
		return blocks;
	if (blocks > 0 || FSMM(s.walk.root.data)->pool_mask != 0 || !remember_swept_clean(rel))
		mark_swept(rel);
	orphan_hint_clear(rel, hint_slot, hint_ovf);
	return blocks;
}

/* The relation is its own: no other backend or maintenance worker can write it, so no writer is between an allocation and its commit */
static bool
sweep_allowed(Relation rel)
{
	if (RecoveryInProgress() || rel->rd_createSubid != InvalidSubTransactionId || rel->rd_firstRelfilelocatorSubid != InvalidSubTransactionId)
		return false;
	return rel->rd_rel->relkind != RELKIND_INDEX || rel->rd_index->indisready;
}

static uint64
sweep_in_own_context(Relation rel)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift orphan sweep");
	MemoryContext old = MemoryContextSwitchTo(cx);
	uint64		freed = sweep_locked(rel);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return freed;
}

bool
sift_fsm_names_all_extents(Relation rel)
{
	return true;
}

/* Another VACUUM reads the manifest (this backend's own run, which is the one that sweeps, has finished with what it read) */
static bool
vacuum_read_by_another(Relation rel)
{
	if (!ConditionalLockPage(rel, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock))
		return true;
	UnlockPage(rel, SIFT_F2_VACUUM_READ_LOCK_BLKNO, ExclusiveLock);
	return false;
}

uint64
sift_fsm_sweep_orphans(Relation rel)
{
	bool		had_lock = CheckRelationLockedByMe(rel, ExclusiveLock, true);
	uint64		freed = 0;

	if (!sweep_allowed(rel) || (!had_lock && !ConditionalLockRelation(rel, ExclusiveLock)))
		return 0;
	if (ConditionalLockPage(rel, SIFT_F2_LOAD_LOCK_BLKNO, ExclusiveLock))
	{
		if (!vacuum_read_by_another(rel))
		{
			sift_fsm_meta_pool_drain(rel);
			freed = sweep_in_own_context(rel);
		}
		UnlockPage(rel, SIFT_F2_LOAD_LOCK_BLKNO, ExclusiveLock);
	}
	if (!had_lock)
		UnlockRelation(rel, ExclusiveLock);
	return freed;
}

#ifdef SIFT_TESTING
#include "access/relation.h"
#include "fmgr.h"
#include "core/catname.h"

PG_FUNCTION_INFO_V1(sift_test_f2_note_orphans);
PG_FUNCTION_INFO_V1(sift_test_f2_swept_start);
PG_FUNCTION_INFO_V1(sift_test_f2_swept_current);

Datum
sift_test_f2_note_orphans(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);

	sift_fsm_note_orphans(&rel->rd_locator);
	relation_close(rel, AccessShareLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_swept_start(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer		buf = sift_blk_read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE);
	uint32		st = FSMM(BufferGetPage(buf))->swept_start;

	UnlockReleaseBuffer(buf);
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64((int64) st);
}

Datum
sift_test_f2_swept_current(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer		buf = sift_blk_read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE);
	bool		cur = FSMM(BufferGetPage(buf))->swept_start == shm_life();

	UnlockReleaseBuffer(buf);
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(cur);
}
#endif
