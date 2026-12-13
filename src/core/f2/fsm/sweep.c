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
 * two names or a name and a free list overlap, or when the orphans are over half of the index. A page of the extents a part keeps under its generation when its pieces are moved below a cut (col/f2/tail.c) is an orphan like any other when the crash came before the commit that names it: the generation of a page says nothing of whether the live part names it. While a physical standby streams, the
 * orphans enter the quarantine of the allocator as the extents of a compaction do, and the horizon of the standby holds them back.
 */
#include "core/host.h"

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
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"

#define SIFT_FSM_SWEEP_MAX_PCT	50		/* the share of the index the orphans may be: more is a reference the sweep missed, not a leak */

typedef struct Sweep
{
	Relation	rel;
	SiftColMetaPageData meta;
	SiftF2BlockWalk walk;		/* the walker state: root and slabs live here */
	ExtVec		held;			/* the extents something names, the free lists and the queue included */
	uint32		named[SIFT_NBLK_KINDS];	/* how many of each kind of block the sweep named, for DEBUG1 */
	const char *why;			/* why the sweep gave up */
	MemoryContext cx;			/* what the sweep keeps */
} Sweep;

static void
hold(Sweep *s, SiftF2BlockKind kind, BlockNumber start, uint32 nblocks)
{
	if (nblocks > 0 && s->held.n > 0)
	{
		SiftFsmExtent *last = &s->held.v[s->held.n - 1];

		if ((uint64) last->start + last->nblocks == start &&
			last->nblocks <= PG_UINT32_MAX - nblocks)
		{
			last->nblocks += nblocks;
			s->named[kind] += nblocks;
			return;
		}
		if ((uint64) start + nblocks == last->start &&
			last->nblocks <= PG_UINT32_MAX - nblocks)
		{
			last->start = start;
			last->nblocks += nblocks;
			s->named[kind] += nblocks;
			return;
		}
	}
	sift_fsm_extvec_add(&s->held, start, nblocks, InvalidFullTransactionId);
	s->named[kind] += nblocks;
}

static bool
give_up(Sweep *s, const char *why)
{
	s->why = why;
	return false;
}

/* Cuts [start, end) at the edges of the slabs: a metadata page goes back to its bitmap, a block of the data zone to a list, and one extent is never both */
static void
add_orphans(Sweep *s, ExtVec *out, uint64 start, uint64 end)
{
	while (start < end)
	{
		uint64		stop = end;

		for (uint32 k = 0; k < s->walk.slabs.n; k++)
		{
			uint64		lo = s->walk.slabs.slab[k]->start,
						hi = lo + s->walk.slabs.slab[k]->nblocks;

			if (start >= lo && start < hi)
				stop = Min(stop, hi);
			else if (lo > start)
				stop = Min(stop, lo);
		}
		sift_fsm_extvec_add(out, (BlockNumber) start, (uint32) (stop - start), InvalidFullTransactionId);
		start = stop;
	}
}

/* The runs of blocks below the high-water mark that nothing names, in order; false when two names overlap or one lies past the mark */
static bool
orphan_runs(Sweep *s, ExtVec *out, uint64 *blocks)
{
	uint64		cur = 0;

	sift_fsm_ext_sort(&s->held);
	for (Size i = 0; i < s->held.n; i++)
	{
		const SiftFsmExtent *e = &s->held.v[i];

		if (e->nblocks == 0 || e->start < cur)
			return give_up(s, "two names, or a name and a free list, overlap");
		if (e->start > cur)
			add_orphans(s, out, cur, e->start);
		cur = (uint64) e->start + e->nblocks;
	}
	if (cur > s->meta.high_water)
		return give_up(s, "a name lies past the high-water mark");
	if (cur < s->meta.high_water)
		add_orphans(s, out, cur, s->meta.high_water);
	*blocks = 0;
	for (Size i = 0; i < out->n; i++)
		*blocks += out->v[i].nblocks;
	return true;
}

/* The start of this server in milliseconds, kept to 32 bits and never 0 (the root of a relation never swept) */
static uint32
server_start(void)
{
	return (uint32) (PgStartTime / 1000) | 1;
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

static bool
swept_clean_here(Relation rel)
{
	if (swept_clean == NULL || hash_search(swept_clean, &rel->rd_locator, HASH_FIND, NULL) == NULL)
		return false;
	swept_tick = sift_cache_tick();
	return true;
}

static void
remember_swept_clean(Relation rel)
{
	if (!sift_cache_room(8192))
		return;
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
		(void) swept_evict(NULL);
}

/*
 * Tagged lock-free hints for relation files that an error path left extents in (sift_fsm_note_orphans): the next VACUUM or check sweeps them without a server restart.
 * Each 64-bit slot pairs a 48-bit RelFileLocator fingerprint tag with a 16-bit count so unrelated relations sharing a 1 kB table do not trigger spurious sweeps across concurrent backends.
 */
#define ORPHAN_HINTS		127
#define ORPHAN_HINT_PROBES	16
#define ORPHAN_TAG_MASK		(~UINT64CONST(0xFFFF))
#define ORPHAN_CNT_MASK		UINT64CONST(0xFFFF)

typedef struct OrphanHints
{
	pg_atomic_uint64 slot[ORPHAN_HINTS];
	pg_atomic_uint64 overflow;
} OrphanHints;

StaticAssertDecl(sizeof(OrphanHints) == 1024, "OrphanHints must stay 1 kB");

static void
orphan_hints_init(SIFT_DSM_INIT_ARGS)
{
	OrphanHints *h = ptr;

	for (int i = 0; i < ORPHAN_HINTS; i++)
		pg_atomic_init_u64(&h->slot[i], 0);
	pg_atomic_init_u64(&h->overflow, 0);
}

static OrphanHints *hints;
static bool hints_tried;

static OrphanHints *
orphan_hints(void)
{
	/* MEM[MEM-SHM-19]: DSM orphan hints sift_orphan_hint_1 (1 kB fixed) */
	if (hints == NULL && !hints_tried && !sift_shm_is_exiting())
	{
		hints_tried = true;
		hints = sift_dsm_try("sift_orphan_hint_1", sizeof(OrphanHints), orphan_hints_init);
	}
	return hints;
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
static MemoryContext alloc_touched_cx;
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
		MemoryContext old;

		if (alloc_touched_cx == NULL)
			alloc_touched_cx = sift_cache_create_context("sift cache fsm allocs");
		old = MemoryContextSwitchTo(alloc_touched_cx);
		alloc_touched = alloc_touched == inline_touched
			? memcpy(palloc((Size) next * sizeof(FsmAllocTouched)), inline_touched, (Size) nalloc_touched * sizeof(FsmAllocTouched))
			: repalloc(alloc_touched, (Size) next * sizeof(FsmAllocTouched));
		MemoryContextSwitchTo(old);
		cap_alloc_touched = next;
	}
	alloc_touched[nalloc_touched++] = (FsmAllocTouched) {.loc = rel->rd_locator, .subid = subid};
}

static uint64
orphan_hint_read(Relation rel, bool *overflow)
{
	OrphanHints *t = orphan_hints();
	uint32		idx0;
	uint64		tag,
				ovf;

	if (overflow != NULL)
		*overflow = false;
	if (t == NULL)
		return 0;
	tag = orphan_tag(&rel->rd_locator, &idx0);
	for (int k = 0; k < ORPHAN_HINT_PROBES; k++)
	{
		uint64 cur = pg_atomic_read_u64(&t->slot[(idx0 + k) % ORPHAN_HINTS]);

		if ((cur & ORPHAN_TAG_MASK) == tag)
			return cur;
	}
	ovf = pg_atomic_read_u64(&t->overflow);
	if (ovf != 0 && overflow != NULL)
		*overflow = true;
	return ovf;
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
orphan_hint_clear(Relation rel, uint64 seen, bool overflow)
{
	OrphanHints *t = orphan_hints();
	uint32		idx0;
	uint64		tag;

	if (t == NULL || seen == 0)
		return;
	if (overflow)
	{
		(void) pg_atomic_compare_exchange_u64(&t->overflow, &seen, 0);
		return;
	}
	tag = orphan_tag(&rel->rd_locator, &idx0);
	for (int k = 0; k < ORPHAN_HINT_PROBES; k++)
	{
		pg_atomic_uint64 *s = &t->slot[(idx0 + k) % ORPHAN_HINTS];
		uint64		cur = pg_atomic_read_u64(s);

		if ((cur & ORPHAN_TAG_MASK) == tag)
		{
			uint64 expect = seen;

			(void) pg_atomic_compare_exchange_u64(s, &expect, 0);
			return;
		}
	}
}

bool
sift_fsm_sweep_due(Relation rel)
{
	Buffer		buf;
	bool		due;

	if (orphan_hint_read(rel, NULL) != 0)
		return true;
	if (swept_clean_here(rel))
		return false;
	buf = sift_blk_read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE);
	due = FSMM(BufferGetPage(buf))->swept_start != server_start();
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
		FSMM(root)->swept_start = server_start();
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

static struct
{
	RelFileLocator loc;
	uint64		blocks;
	TimestampTz stmt_ts;
}			gave_up_seen[16];
static uint32 gave_up_next;

static bool
orphans_safe(Sweep *s, uint64 blocks)
{
	TimestampTz now_ts = GetCurrentStatementStartTimestamp();

	if (blocks * 100 <= (uint64) s->meta.high_water * SIFT_FSM_SWEEP_MAX_PCT)
		return true;
	for (int i = 0; i < lengthof(gave_up_seen); i++)
		if (RelFileLocatorEquals(gave_up_seen[i].loc, s->rel->rd_locator) &&
			gave_up_seen[i].blocks == blocks &&
			gave_up_seen[i].stmt_ts != now_ts)
		{
			gave_up_seen[i].blocks = 0;
			return true;
		}
	gave_up_seen[gave_up_next++ % lengthof(gave_up_seen)] =
		(typeof(gave_up_seen[0])) {.loc = s->rel->rd_locator, .blocks = blocks, .stmt_ts = now_ts};
	return give_up(s, "the orphans are over half of the index");
}

static uint64
release_orphans(Sweep *s, const ExtVec *orphans)
{
	/* check-memory: allow one huge extent array for orphan release */
	SiftExtent *ext = palloc_extended(Max(orphans->n, (Size) 1) * sizeof(SiftExtent), MCXT_ALLOC_HUGE);
	uint64		blocks = 0;
	FullTransactionId safexid = sift_maint_standby_streams() ? ReadNextFullTransactionId() : InvalidFullTransactionId;

	for (Size i = 0; i < orphans->n; i++)
	{
		ext[i] = (SiftExtent) {.start = orphans->v[i].start,.nblocks = orphans->v[i].nblocks};
		blocks += ext[i].nblocks;
	}
	for (Size off = 0; off < orphans->n; )
	{
		int			chunk = (int) Min(orphans->n - off, (Size) PG_INT32_MAX);

		sift_fsm_release(s->rel, ext + off, chunk, safexid);
		off += (Size) chunk;
	}
	(void) sift_fsm_reclaim(s->rel);
	pfree(ext);
	return blocks;
}

static void
say_named(const Sweep *s, uint64 orphans)
{
	StringInfoData buf;

	initStringInfo(&buf);
	for (int k = 0; k < SIFT_NBLK_KINDS; k++)
		if (s->named[k] > 0)
			appendStringInfo(&buf, "%s%s %u", buf.len > 0 ? ", " : "", sift_f2_block_label((SiftF2BlockKind) k), s->named[k]);
	ereport(DEBUG1, (errmsg("sift index \"%s\": the orphan sweep named %s; free and queued extents %zu; orphans %llu", RelationGetRelationName(s->rel), buf.data, (size_t) s->held.n, (unsigned long long) orphans)));
	pfree(buf.data);
}

static uint64
sweep_locked(Relation rel)
{
	Sweep		s = {.rel = rel,.meta = sift_col_meta_read(rel),.cx = CurrentMemoryContext};
	ExtVec		orphans = {0};
	uint64		blocks = 0;
	bool		hint_ovf = false;
	uint64		hint = orphan_hint_read(rel, &hint_ovf);
	bool		complete = false;

	if (!collect(&s) || !orphan_runs(&s, &orphans, &blocks) || !orphans_safe(&s, blocks))
	{
		ereport(DEBUG1, (errmsg("sift index \"%s\": the orphan sweep gave up: %s", RelationGetRelationName(rel), s.why)));
		blocks = 0;
	}
	else
	{
		say_named(&s, blocks);
		if (blocks > 0)
			blocks = release_orphans(&s, &orphans);
		complete = true;
	}
	if (blocks > 0)
		ereport(LOG, (errmsg("sift index \"%s\": the orphan sweep freed %llu blocks", RelationGetRelationName(rel), (unsigned long long) blocks)));
	if (!complete)
		return blocks;
	if (blocks == 0 && FSMM(s.walk.root.data)->pool_mask == 0)
		remember_swept_clean(rel);
	else
		mark_swept(rel);
	orphan_hint_clear(rel, hint, hint_ovf);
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
	bool		cur = FSMM(BufferGetPage(buf))->swept_start == server_start();

	UnlockReleaseBuffer(buf);
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(cur);
}
#endif
