/*
 * core/fsm.c - the allocator of format major 2 (core/fsm.h).
 *
 * Every public function takes the lock of block 0 first and keeps it to the end (the order of the locks is block 0, block 1, a page of a list): exclusively, so that the
 * lists only ever have one writer, except for an allocation from the lists, which holds it shared beside other allocations and does each of its steps in one record under block 1, taking
 * block 0 exclusively (after letting the shared hold go) only to move the high-water mark, reclaim or claim a slab; a record of generic WAL here registers at most block 0, block 1 and two pages of a list. A step that moves an extent between lists is one
 * record per list: a crash between two of them leaves blocks that belong to no list and no part, which the orphan sweep of the index finds, never a block with two owners.
 */
#include "core/host.h"

#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "postmaster/bgworker.h"
#include "storage/latch.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/smgr.h"
#include "utils/timestamp.h"
#include "common/hashfn.h"
#include "utils/wait_event.h"

#include "col/f2/meta.h"
#include "core/damage.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/f2/fsm/int.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "core/shm/lease.h"
#include "core/wal_conflict.h"

void
sift_fsm_extvec_add(ExtVec *e, BlockNumber start, uint32 nblocks, FullTransactionId safexid)
{
	if (e->n == e->max)
	{
		e->max = Max((Size) 64, e->max * 2);
		/* check-memory: allow one huge vector of allocator extents per sweep or reclaim pass */
		e->v = e->v ? repalloc_huge(e->v, e->max * sizeof(SiftFsmExtent)) : MemoryContextAllocHuge(CurrentMemoryContext, e->max * sizeof(SiftFsmExtent));
	}
	e->v[e->n++] = (SiftFsmExtent) {.start = start,.nblocks = nblocks,.safexid = safexid};
}

int
sift_fsm_ext_cmp(const void *a, const void *b)
{
	BlockNumber x = ((const SiftFsmExtent *) a)->start, y = ((const SiftFsmExtent *) b)->start;

	return x < y ? -1 : x > y;
}

void
sift_fsm_root_seal(Page page)
{
	Size		used = SIFT_FSM_SLABS_OFF + offsetof(SiftFsmSlabTable, slab) + SLABS(page)->nslabs * sizeof(SiftFsmSlab);

	if (*sift_fsm_chain_stamp(page) != 0)
		used = SIFT_PAGE_PAYLOAD;
	SiftPageSetUsed(page, used);
	sift_page_seal(page);
}

void
sift_fsm_list_seal(Page page) { SiftPageSetUsed(page, offsetof(SiftFsmPageData, ext) + FSMP(page)->nentries * sizeof(SiftFsmExtent)); sift_page_seal(page); }

/* The smallest class that holds nblocks */
static int
class_ceil(uint32 nblocks)
{
	for (int c = 0; c < SIFT_FSM_NCLASSES; c++)
		if (nblocks <= SIFT_FSM_CLASS_BLOCKS(c))
			return c;
	ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: an extent of %u blocks is more than the %u of the largest size class", nblocks, SIFT_FSM_MAX_EXTENT),
					errhint("Ask for several extents (sift_fsm_alloc_stream).")));
	pg_unreachable();
}

/* The largest class that fits in nblocks (at least 1) */
int
sift_fsm_class_floor(uint64 nblocks)
{
	int			c = SIFT_FSM_NCLASSES - 1;

	while (SIFT_FSM_CLASS_BLOCKS(c) > nblocks)
		c--;
	return c;
}

void
sift_fsm_build_root(Page page, BlockNumber slab_start)
{
	SiftFsmMetaPageData *m;
	SiftFsmSlab *slab;

	sift_page_init_part(page, SIFT_PT_FSM_META, 0, 0);
	m = FSMM(page);
	m->magic = SIFT_FSM_MAGIC;
	m->version = SIFT_FSM_VERSION;
	for (int c = 0; c < SIFT_FSM_NCLASSES; c++)
		m->class_head[c] = InvalidBlockNumber;
	m->quarantine_head = m->quarantine_tail = InvalidBlockNumber;
	m->meta_free_count = SIFT_FSM_SLAB_FIRST - 1;
	SLABS(page)->nslabs = 1;
	slab = &SLABS(page)->slab[0];
	sift_fsm_slab_init(slab, slab_start, SIFT_FSM_SLAB_FIRST);
	slab->free[0] &= ~UINT64CONST(1);
	sift_fsm_root_seal(page);
}

void
sift_fsm_check_root(Relation rel, Buffer buf)
{
	Page		page = BufferGetPage(buf);

	sift_page_expect(rel, page, BufferGetBlockNumber(buf), SIFT_PT_FSM_META, 0, 0);
	if (FSMM(page)->magic != SIFT_FSM_MAGIC || !sift_page_sum_ok(page) || !sift_fsm_slabs_ok(SLABS(page), SIFT_FSM_ROOT_SLABS))
		SIFT_CORRUPT(rel, "The allocator root (block %u) is damaged.", BufferGetBlockNumber(buf));
}

static Buffer
read_root(Relation rel, int mode)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer volatile buf = sift_blk_read(rel, SIFT_FSM_BLKNO, mode);

	PG_TRY();
	{
		sift_fsm_check_root(rel, buf);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return buf;
}

Buffer sift_fsm_lock_root(Relation rel) { return read_root(rel, BUFFER_LOCK_EXCLUSIVE); }
Buffer sift_fsm_share_root(Relation rel) { return read_root(rel, BUFFER_LOCK_SHARE); }

static Buffer
read_list_page(Relation rel, BlockNumber blk, uint16 size_class, int mode)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer volatile buf = sift_blk_read(rel, blk, mode);

	PG_TRY();
	{
		Page		page = BufferGetPage(buf);

		sift_page_expect(rel, page, blk, SIFT_PT_FSM_PAGE, 0, 0);
		if (!sift_fsm_list_page_ok(page, size_class))
			SIFT_CORRUPT(rel, "The allocator page at block %u is damaged.", blk);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return buf;
}

Buffer
sift_fsm_lock_list_page(Relation rel, BlockNumber blk, uint16 size_class) { return read_list_page(rel, blk, size_class, BUFFER_LOCK_EXCLUSIVE); }

Buffer
sift_fsm_share_list_page(Relation rel, BlockNumber blk, uint16 size_class) { return read_list_page(rel, blk, size_class, BUFFER_LOCK_SHARE); }

void
sift_fsm_init_list_page(Page page, uint16 size_class, uint16 flags, BlockNumber next)
{
	sift_page_init_part(page, SIFT_PT_FSM_PAGE, 0, 0);
	FSMP(page)->magic = SIFT_FSM_MAGIC;
	FSMP(page)->flags = flags;
	FSMP(page)->size_class = size_class;
	FSMP(page)->next_blk = next;
}

void
sift_fsm_set_high_water(FsmCtx *c, SiftXlog *x, BlockNumber high_water)
{
	Page		p0;

	Assert(!c->shared);
	p0 = sift_xlog_register(x, c->buf0, 0);
	SiftColMetaPageData *m = SIFT_COL_META(p0);

	m->high_water = high_water;
	sift_meta_seal(p0, m->common.struct_size);
}

void
sift_fsm_set_chain_flag(FsmCtx *c, SiftXlog *x, bool on)
{
	Page		p0;
	SiftColMetaPageData *m;

	Assert(!c->shared);
	p0 = sift_xlog_register(x, c->buf0, 0);
	m = SIFT_COL_META(p0);
	m->common.ro_compat_flags = on ? m->common.ro_compat_flags | SIFT_ROCOMPAT_FSM_CHAIN : m->common.ro_compat_flags & ~SIFT_ROCOMPAT_FSM_CHAIN;
	sift_meta_seal(p0, m->common.struct_size);
}

/* Logs the record and lets go of every page it holds but block 0, which the call keeps */
/* The pages of x but block 0, which stays the ctx's */
static void
xlog_release_own(FsmCtx *c, SiftXlog *x)
{
	for (int i = 0; i < x->n; i++)
		if (x->buf[i] != c->buf0)
			UnlockReleaseBuffer(x->buf[i]);
	x->n = 0;
}

void
sift_fsm_xlog_done(FsmCtx *c, SiftXlog *x) { sift_xlog_finish(x); xlog_release_own(c, x); }

void
sift_fsm_xlog_abort_own(FsmCtx *c, SiftXlog *x) { sift_xlog_abort(x); xlog_release_own(c, x); }

void
sift_fsm_xlog_catch(FsmCtx *c, SiftXlog *x, uint32 holdoff)
{
	uint32		nown = 0;

	for (int i = 0; i < x->n; i++)
		nown += x->buf[i] != c->buf0;
	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + nown);
	sift_xlog_abort(x);
	xlog_release_own(c, x);
}

BlockNumber
sift_fsm_high_water(FsmCtx *c)
{
	return SIFT_COL_META(BufferGetPage(c->buf0))->high_water;
}

/* Moves high_water over n blocks, in a record of its own (P3): the first block of them */
void
sift_fsm_high_water_check(Relation rel, BlockNumber start, uint32 n)
{
	if ((uint64) start + n >= SIFT_F2_LOCK_FLOOR)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift index \"%s\" cannot grow past %u blocks", RelationGetRelationName(rel), SIFT_F2_LOCK_FLOOR),
						errhint("Split the table, or partition it, so that each index is smaller.")));
}

static BlockNumber
extend_high_water(FsmCtx *c, uint32 n)
{
	SiftXlog	x = {0};
	BlockNumber start;

	sift_fsm_ctx_exclusive(c);
	start = sift_fsm_high_water(c);
	sift_fsm_high_water_check(c->rel, start, n);
	sift_fsm_extend_high_water_try(c, &x, start, n, InterruptHoldoffCount);
	return start;
}

/*
 * Takes the last entry of the head page of the list of class cls into *e, in the record x that holds the root: a head page it empties is unlinked, and its block is *emptied (else InvalidBlockNumber) for
 * the caller to give back. False when the list is empty, which an allocation that holds block 0 shared finds when another one took the last extent since it looked
 */
bool
sift_fsm_pop_class_in(FsmCtx *c, SiftXlog *x, Page root, int cls, SiftFsmExtent *e, BlockNumber *emptied)
{
	SiftFsmMetaPageData *m = FSMM(root);
	BlockNumber head = m->class_head[cls];
	Page		hp;

	*emptied = InvalidBlockNumber;
	if (head == InvalidBlockNumber && m->class_free_extents[cls] == 0)
		return false;
	if (head == InvalidBlockNumber || m->class_free_extents[cls] == 0)
		SIFT_CORRUPT(c->rel, "The allocator has no free extent of class %d.", cls);
	hp = sift_xlog_register(x, sift_fsm_lock_list_page(c->rel, head, cls), 0);
	*e = FSMP(hp)->ext[--FSMP(hp)->nentries];
	memset(&FSMP(hp)->ext[FSMP(hp)->nentries], 0, sizeof(SiftFsmExtent));
	if (FSMP(hp)->nentries == 0)
	{
		m->class_head[cls] = FSMP(hp)->next_blk;
		*emptied = head;
	}
	m->class_free_extents[cls]--;
	sift_fsm_list_seal(hp);
	return true;
}

static bool
sift_fsm_pop_class(FsmCtx *c, int cls, SiftFsmExtent *e)
{
	SiftXlog	x = {0};

	return sift_fsm_pop_class_try(c, &x, cls, e, InterruptHoldoffCount);
}

/* The block of the lowest free extent of class cls (the head page of its list is popped from its end), false when there is none; the caller holds the root */
static bool
peek_lowest(FsmCtx *c, const SiftFsmMetaPageData *m, int cls, BlockNumber *start)
{
	Buffer		hbuf;
	Page		hp;

	if (m->class_head[cls] == InvalidBlockNumber || m->class_free_extents[cls] == 0)
		return false;
	hbuf = read_list_page(c->rel, m->class_head[cls], cls, BUFFER_LOCK_SHARE);
	hp = BufferGetPage(hbuf);
	*start = FSMP(hp)->ext[FSMP(hp)->nentries - 1].start;
	UnlockReleaseBuffer(hbuf);
	return true;
}

/* The class, from `cls` up, of the free extent that starts lowest, in one look at the root; SIFT_FSM_NCLASSES when there is none */
typedef struct FsmBestClass
{
	int			id;
	bool		queued;
	uint64		reusable;
} FsmBestClass;

static FsmBestClass
lowest_class(FsmCtx *c, int cls)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_share_root(c->rel);
	FsmBestClass found = {.id = SIFT_FSM_NCLASSES};

	PG_TRY();
	{
		const SiftFsmMetaPageData *m = FSMM(BufferGetPage(rootbuf));
		BlockNumber lowest = InvalidBlockNumber;

		found.queued = m->quarantine_extents > 0;
		found.reusable = sift_fsm_root_reusable(m);
		for (int k = cls; k < SIFT_FSM_NCLASSES; k++)
		{
			BlockNumber start;

			if (peek_lowest(c, m, k, &start) && (found.id == SIFT_FSM_NCLASSES || start < lowest))
			{
				found.id = k;
				lowest = start;
			}
		}
	}
	PG_CATCH(); { sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf); PG_RE_THROW(); }
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	return found;
}

/*
 * The class, from `cls` up, of the free extent that starts lowest, reclaiming the queue once when there is none and coalescing the lists once when their blocks hold the request but no
 * extent does; SIFT_FSM_NCLASSES when the file must grow. Allocating at the lowest address keeps the end of the file free to be cut
 */
static int
find_class(FsmCtx *c, int cls)
{
	FsmBestClass found = lowest_class(c, cls);

	if (found.id == SIFT_FSM_NCLASSES && found.queued)
	{
		sift_fsm_reclaim_batch(c);
		found = lowest_class(c, cls);
	}
	if (found.id == SIFT_FSM_NCLASSES && found.reusable >= SIFT_FSM_CLASS_BLOCKS(cls) && sift_fsm_coalesce_lists(c))
		found = lowest_class(c, cls);
	return found.id;
}

void
sift_fsm_push_free_run(FsmCtx *c, BlockNumber start, uint32 n)
{
	while (n > 0)
	{
		SiftXlog	x = {0};
		uint32		done;

		CHECK_FOR_INTERRUPTS();
		done = sift_fsm_push_free_run_step(c, &x, start, n, InterruptHoldoffCount);
		if (done == 0)
		{
			sift_fsm_grow_meta(c);
			done = sift_fsm_push_free_run_step(c, &x, start, n, InterruptHoldoffCount);
			if (done == 0)
				SIFT_CORRUPT(c->rel, "The allocator could not enqueue a free run after growing its reserve.");
		}
		start += done;
		n -= done;
	}
}

static BlockNumber
carve_free(FsmCtx *c, int cls, uint32 n)
{
	SiftFsmExtent extent;

	if (!sift_fsm_pop_class(c, cls, &extent))
		return InvalidBlockNumber;
	sift_fsm_push_free_run(c, extent.start + n, SIFT_FSM_CLASS_BLOCKS(cls) - n);
	return extent.start;
}

/* n blocks in one extent: off a free extent of class k (SIFT_FSM_NCLASSES: there is none that holds them) or the end of the relation; false when another allocation took the extents of class k first */
static bool
take_extent(FsmCtx *c, int k, uint32 n, SiftExtent *out)
{
	out->nblocks = n;
	out->start = k == SIFT_FSM_NCLASSES ? extend_high_water(c, n) : carve_free(c, k, n);
	if (out->start == InvalidBlockNumber)
		return false;
	if (sift_fsm_below_reserve(c))
		sift_fsm_grow_meta(c);
	return true;
}

static SiftExtent
alloc_locked(FsmCtx *c, uint32 nblocks)
{
	SiftExtent	e;

	CHECK_FOR_INTERRUPTS();
	if (!take_extent(c, find_class(c, class_ceil(nblocks)), nblocks, &e))
	{
		sift_fsm_ctx_exclusive(c);
		if (!take_extent(c, find_class(c, class_ceil(nblocks)), nblocks, &e))
			SIFT_CORRUPT(c->rel, "A free run disappeared while the allocator held it exclusively.");
	}
	return e;
}

static void ctx_lock(FsmCtx *c) { sift_fsm_track_alloc(c->rel); sift_fsm_ctx_horizon(c); SIFT_NOTE_BLOCK0_X(SIFT_B0_FSM); c->buf0 = sift_col_meta_lock(c->rel, BUFFER_LOCK_EXCLUSIVE); }
FsmCtx sift_fsm_ctx_open(Relation rel) { FsmCtx c = {.rel = rel}; ctx_lock(&c); return c; }

/*
 * An allocation from the lists holds block 0 shared: it keeps out the steps that plan their changes of the lists in more than one look at the root (reclaim, the sweep, the rehome, a commit that
 * releases inside its record) and lets other allocations and the readers of the metapage in; each of its steps is one record under the root. It takes block 0 exclusively for the rest of the
 * call only where it moves the high-water mark, reclaims the queue or claims a slab
 */
static FsmCtx ctx_open_shared(Relation rel) { sift_fsm_track_alloc(rel); return (FsmCtx) {.rel = rel,.buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE),.shared = true}; }

void
sift_fsm_ctx_exclusive(FsmCtx *c)
{
	if (!c->shared)
		return;
	UnlockReleaseBuffer(c->buf0);
	c->buf0 = InvalidBuffer;
	c->shared = false;
	ctx_lock(c);
}

/* The PG_CATCH of a step under the ctx: block 0 is let go before the error goes on, so that a cleanup of the caller that locks it again (sift_mf_free_created_quiet) does not wait for itself */
void sift_fsm_ctx_catch(FsmCtx *c, uint32 holdoff) { sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, c->buf0); }
void sift_fsm_ctx_close(FsmCtx *c) { UnlockReleaseBuffer(c->buf0); }

typedef struct AllocArg { uint32 nblocks; SiftExtent out; } AllocArg;
static void alloc_cb(FsmCtx *c, void *arg) { AllocArg *a = arg; a->out = alloc_locked(c, a->nblocks); }

SiftExtent
sift_fsm_alloc(Relation rel, uint32 nblocks)
{
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = ctx_open_shared(rel);
	AllocArg	a = {.nblocks = nblocks};

	sift_fsm_ctx_try(&c, alloc_cb, &a, holdoff);
	sift_fsm_ctx_close(&c);
	return a.out;
}

/*
 * The piece of the n blocks still wanted that a free extent starting below max_blk takes: the largest power of two of them that the lowest-class extent holding it gives, or with one_run all
 * of them (up to the largest class) from the lowest extent of the class they round up to when it lies no higher than that piece; its blocks and the class whose list it comes from, false when
 * none does
 */
static bool
find_below(FsmCtx *c, uint64 npages, BlockNumber max_blk, bool one_run, uint32 *take, int *from)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_lock_root(c->rel);
	bool		found = false;

	PG_TRY();
	{
		const SiftFsmMetaPageData *m = FSMM(BufferGetPage(rootbuf));
		const uint32 want = (uint32) Min(npages, SIFT_FSM_MAX_EXTENT);
		const int	whole = class_ceil(want);
		BlockNumber start = InvalidBlockNumber,
					run;

		for (int j = sift_fsm_class_floor(want); j >= 0 && !found; j--)
			for (int k = j; k < SIFT_FSM_NCLASSES && !found; k++)
				if (peek_lowest(c, m, k, &start) && (uint64) start + SIFT_FSM_CLASS_BLOCKS(j) <= max_blk)
				{
					*take = SIFT_FSM_CLASS_BLOCKS(j);
					*from = k;
					found = true;
				}
		if (one_run && want < SIFT_FSM_CLASS_BLOCKS(whole) && peek_lowest(c, m, whole, &run) && (uint64) run + want <= max_blk && (!found || run <= start))
		{
			*take = want;
			*from = whole;
			found = true;
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	return found;
}

typedef struct AllocBelowArg { uint64 npages; BlockNumber max_blk; bool one_run; SiftExtent *out; int max; int n; } AllocBelowArg;

static void
alloc_below_cb(FsmCtx *c, void *arg)
{
	AllocBelowArg *a = arg;

	sift_fsm_reclaim_locked(c, NULL);
	while (a->npages > 0)
	{
		uint32		take = 0;
		int			from = 0;

		if (a->n == a->max || !find_below(c, a->npages, a->max_blk, a->one_run, &take, &from))
		{
			for (int i = 0; i < a->n; i++)
				sift_fsm_push_free_run(c, a->out[i].start, a->out[i].nblocks);
			a->n = 0;
			break;
		}
		a->out[a->n++] = (SiftExtent) {.start = carve_free(c, from, take),.nblocks = take};
		a->npages -= take;
	}
}

int
sift_fsm_alloc_below(Relation rel, uint64 npages, BlockNumber max_blk, bool one_run, SiftExtent *out, int max)
{
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = sift_fsm_ctx_open(rel);
	AllocBelowArg a = {.npages = npages,.max_blk = max_blk,.one_run = one_run,.out = out,.max = max};

	sift_fsm_ctx_try(&c, alloc_below_cb, &a, holdoff);
	sift_fsm_ctx_close(&c);
	return a.n;
}

/* The class of the smaller free extent a stream takes before it extends the file, when none of the class it wants is free: the largest that leaves at most SIFT_FSM_REUSE_PIECES extents of it (SIFT_FSM_SMALL_PIECES below SIFT_FSM_SMALL_CLASS) for the n blocks still wanted and fits the room of the caller; the class of the free extent it is carved from in *from, -1 when there is none */
static int
reuse_class(FsmCtx *c, uint64 nblocks, int cls, int room, int *from)
{
	for (int j = cls - 1; j >= 0; j--)
	{
		uint64		pieces = (nblocks + SIFT_FSM_CLASS_BLOCKS(j) - 1) / SIFT_FSM_CLASS_BLOCKS(j);

		if (pieces > (j < SIFT_FSM_SMALL_CLASS ? SIFT_FSM_SMALL_PIECES : SIFT_FSM_REUSE_PIECES))
			break;
		if (pieces <= (uint64) room && (*from = lowest_class(c, j).id) < SIFT_FSM_NCLASSES)
			return j;
	}
	return -1;
}

/* The extents of the end of the file that the n blocks take: the room a stream keeps to end there */
static uint64 eof_extents(uint64 nblocks) { return (nblocks + SIFT_FSM_MAX_EXTENT - 1) / SIFT_FSM_MAX_EXTENT; }

typedef struct AllocStreamArg { uint64 nblocks; SiftExtent *out; int max; int n; } AllocStreamArg;

static void
alloc_stream_cb(FsmCtx *c, void *arg)
{
	AllocStreamArg *a = arg;

	while (a->nblocks > 0)
	{
		uint32		top = (uint32) Min(a->nblocks, SIFT_FSM_MAX_EXTENT);
		uint64		spare = (uint64) (a->max - a->n) - eof_extents(a->nblocks);
		int			cls = sift_fsm_class_floor(top), k = spare > 0 ? find_class(c, cls) : SIFT_FSM_NCLASSES, small = -1;

		CHECK_FOR_INTERRUPTS();
		if (k == SIFT_FSM_NCLASSES && spare > 0 && (small = reuse_class(c, a->nblocks, cls, a->max - a->n, &k)) >= 0)
			cls = small;
		if (!take_extent(c, k, k == SIFT_FSM_NCLASSES ? top : SIFT_FSM_CLASS_BLOCKS(cls), &a->out[a->n]))
		{
			if (!c->shared)
				SIFT_CORRUPT(c->rel, "A free run disappeared while the allocator held it exclusively.");
			sift_fsm_ctx_exclusive(c);
			continue;
		}
		a->nblocks -= a->out[a->n++].nblocks;
	}
}

/*
 * STOR[STOR-F2-03]: FSM small-index meta reserve and multi-extent fallback (cuts EOF growth). A free extent is taken only while the room left holds the end of the file for what remains, so
 * the stream always ends within max extents
 */
int
sift_fsm_alloc_stream(Relation rel, uint64 nblocks, SiftExtent *out, int max)
{
	uint32		holdoff;
	FsmCtx		c;
	AllocStreamArg a = {.nblocks = nblocks,.out = out,.max = max};

	if (eof_extents(nblocks) > (uint64) max)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a stream of %llu blocks in at most %d extents", (unsigned long long) nblocks, max),
						errhint("Write the stream in several parts.")));
	holdoff = InterruptHoldoffCount;
	c = ctx_open_shared(rel);
	sift_fsm_ctx_try(&c, alloc_stream_cb, &a, holdoff);
	sift_fsm_ctx_close(&c);
	return a.n;
}

#define META_POOL_RETRY_EVERY	8
#define META_DRY_SIZE			128

typedef struct MetaPoolMisses { RelFileLocator locator; uint32 misses; bool dry; } MetaPoolMisses;

static MetaPoolMisses dry_pools[META_DRY_SIZE];

static MetaPoolMisses *
meta_pool_entry(Relation rel)
{
	uint32		slot = hash_bytes((const unsigned char *) &rel->rd_locator, sizeof(RelFileLocator)) % META_DRY_SIZE;
	MetaPoolMisses *entry = &dry_pools[slot];

	if (!RelFileLocatorEquals(entry->locator, rel->rd_locator))
		*entry = (MetaPoolMisses) {.locator = rel->rd_locator};
	return entry;
}

/*
 * The empty pool of the file takes the pages of one batch; what it keeps no room for goes back to the slabs. A batch that the slabs cannot give (they hold no more than their reserve) is not asked for
 * again by this backend until it has grown a slab itself, or has gone META_POOL_RETRY_EVERY pages without
 */
static bool
meta_pool_refill(Relation rel)
{
	BlockNumber pages[SIFT_LEASE_PAGES];
	MetaPoolMisses *miss = meta_pool_entry(rel);
	bool		pool_lost;
	int volatile n = 0;
	int			kept;

	StaticAssertStmt(SIFT_LEASE_PAGES == SIFT_FSM_POOL_SPAN, "a pool is one window of the root");
	if (miss->dry && ++miss->misses % META_POOL_RETRY_EVERY != 0)
		return false;
	if (!sift_lease_page_room(&rel->rd_locator, &pool_lost))
		return false;
	PG_TRY();
	{
		int			nretired = pool_lost ? sift_lease_retired_drain(&rel->rd_locator, pages) : -1;

		if (nretired >= 0)
		{
			sift_fsm_free_meta_batch(rel, pages, nretired);
			sift_lease_page_recovered();
		}
		n = sift_fsm_alloc_meta_batch(rel, pages, pool_lost && nretired < 0);
		if (n < 0)
		{
			sift_fsm_note_orphans(&rel->rd_locator);
			(void) sift_f2_maint_request(rel, SIFT_MK_TAIL_SHRINK, 0);
			n = 0;
		}
	}
	PG_CATCH();
	{
		(void) sift_lease_page_fill(NULL, 0);
		if (n > 0)
			sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	kept = sift_lease_page_fill(pages, n);
	sift_fsm_free_meta_batch(rel, pages + kept, n - kept);
	miss->dry = kept == 0;
	return kept > 0;
}

void
sift_fsm_meta_pool_drain(Relation rel)
{
	BlockNumber pages[SIFT_LEASE_PAGES];
	int			n;

	sift_fsm_track_alloc(rel);
	n = sift_lease_page_drain(&rel->rd_locator, pages);
	sift_fsm_free_meta_batch(rel, pages, n);
	n = sift_lease_retired_drain(&rel->rd_locator, pages);
	if (n > 0)
		sift_fsm_free_meta_batch(rel, pages, n);
}

BlockNumber
sift_fsm_alloc_meta_page(Relation rel)
{
	BlockNumber blk;
	FsmCtx		c;
	bool		grew = false;
	uint32		holdoff;

	sift_fsm_track_alloc(rel);
	if (sift_lease_page_pop(&rel->rd_locator, &blk) || (meta_pool_refill(rel) && sift_lease_page_pop(&rel->rd_locator, &blk)))
		return blk;
	holdoff = InterruptHoldoffCount;
	c = sift_fsm_ctx_open(rel);
	blk = sift_fsm_alloc_meta_page_try(rel, &c, &grew, holdoff);
	sift_fsm_ctx_close(&c);
	if (grew)
		meta_pool_entry(rel)->dry = false;
	return blk;
}

/* Room in the queue for n, made under block 0 shared (a new tail is one record under block 1, which a release under block 0 exclusive waits for): block 0 is exclusive only to grow the slabs */
void
sift_fsm_prepare_release(Relation rel, int n)
{
	FsmCtx		c;
	uint32		holdoff = InterruptHoldoffCount;

	if (sift_fsm_release_room(rel, n))
		return;
	c = ctx_open_shared(rel);
	sift_fsm_prepare_release_try(&c, holdoff);
	sift_fsm_ctx_close(&c);
}

static void
release_loop(FsmCtx *c, SiftXlog *x, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	while (n > 0)
	{
		int			take = Min(n, (int) SIFT_FSM_PAGE_CAP);

		if (!sift_fsm_release_room(c->rel, take))
			sift_fsm_queue_new_tail(c);
		*x = sift_xlog_start(c->rel);
		sift_fsm_release_in(c->rel, x, ext, take, safexid);
		sift_xlog_done(x);
		ext += take;
		n -= take;
	}
}

static pg_noinline void
release_try(FsmCtx *c, SiftXlog *x, const SiftExtent *ext, int n, FullTransactionId safexid, uint32 holdoff)
{
	PG_TRY();
	{
		release_loop(c, x, ext, n, safexid);
	}
	PG_CATCH();
	{
		if (x->n > 0 || x->state != NULL)
			sift_xlog_catch_release(x, holdoff, c->buf0);
		else
			sift_fsm_ctx_catch(c, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	uint32		holdoff;
	FsmCtx		c;
	SiftXlog	x = {0};

	if (n <= 0)
		return;
	holdoff = InterruptHoldoffCount;
	c = sift_fsm_ctx_open(rel);
	release_try(&c, &x, ext, n, safexid, holdoff);
	sift_fsm_ctx_close(&c);
}

/* Every entry of the list that starts at head, with the blocks of its pages; the pages are checked as they are read */
void
sift_fsm_walk_list(Relation rel, BlockNumber head, uint16 size_class, ExtVec *out, ExtVec *pages)
{
	BlockNumber left = RelationGetNumberOfBlocks(rel);

	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf;
		Page		page;

		CHECK_FOR_INTERRUPTS();
		if (left-- == 0)
			SIFT_CORRUPT(rel, "An allocator list loops.");
		buf = sift_fsm_share_list_page(rel, blk, size_class);
		page = BufferGetPage(buf);
		for (uint32 i = 0; i < FSMP(page)->nentries; i++)
			sift_fsm_extvec_add(out, FSMP(page)->ext[i].start, FSMP(page)->ext[i].nblocks, FSMP(page)->ext[i].safexid);
		sift_fsm_extvec_add(pages, blk, 1, InvalidFullTransactionId);
		blk = FSMP(page)->next_blk;
		UnlockReleaseBuffer(buf);
	}
}

typedef struct ReclaimArg { BlockNumber *new_hw; uint64 freed; } ReclaimArg;
static void reclaim_locked_cb(FsmCtx *c, void *arg) { ReclaimArg *a = arg; a->freed = sift_fsm_reclaim_locked(c, a->new_hw); }

static uint64
reclaim_rel(Relation rel, bool exclusive)
{
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = sift_fsm_ctx_open(rel);
	ReclaimArg	a = {0};

	c.exclusive = exclusive;
	c.keep_empty = exclusive;
	sift_fsm_ctx_try(&c, reclaim_locked_cb, &a, holdoff);
	sift_fsm_ctx_close(&c);
	return a.freed;
}

uint64 sift_fsm_reclaim(Relation rel) { return reclaim_rel(rel, false); }
uint64 sift_fsm_reclaim_exclusive(Relation rel) { return reclaim_rel(rel, true); }

/* Marks the file blocked when a shrink could not cut it, once (a cut a streaming standby keeps blocked logs nothing on each idle VACUUM), or clears the mark when the file was cut */
static void
note_shrink(Relation rel, bool done)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = {0};

	if (!done && SIFT_COL_META(BufferGetPage(buf))->shrink_blocked != 0)
	{
		UnlockReleaseBuffer(buf);
		return;
	}
	sift_fsm_note_shrink_try(rel, buf, &x, done, holdoff);
}

bool sift_fsm_scanned_here(Relation rel) { return rel->rd_refcnt > 1; }

/* The lock of the cut is only ever tried, never queued for: a reader that arrives meanwhile never waits behind the cut, which slips into the first gap between the statements of the readers */
static bool
try_lock_truncate(Relation rel, bool foreground)
{
	int			attempts = foreground ? SIFT_TAIL_SHRINK_FOREGROUND_TRIES : (MyBgworkerEntry != NULL && !AmAutoVacuumWorkerProcess()) ? 1 : SIFT_TAIL_SHRINK_BACKGROUND_TRIES;

	if (sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel))
		return false;
	while (!ConditionalLockRelation(rel, AccessExclusiveLock))
	{
		if (--attempts == 0)
			return false;
		CHECK_FOR_INTERRUPTS();
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, SIFT_TAIL_SHRINK_WAIT_MS, WAIT_EVENT_VACUUM_TRUNCATE);
		ResetLatch(MyLatch);
	}
	if (sift_horizon_vacuum_reading(rel))
	{
		UnlockRelation(rel, AccessExclusiveLock);
		return false;
	}
	return true;
}

/*
 * The main fork cut to nblocks as RelationTruncate cuts it, and no other fork: the visibility map of a table is indexed by the virtual block of a row, which the size of the file does not bound, so
 * the cut of RelationTruncate would clear the bits of the vblocks past it (and log a full image of its last page)
 */
static void
truncate_main(Relation rel, BlockNumber nblocks)
{
	SMgrRelation reln = RelationGetSmgr(rel);
	ForkNumber	fork = MAIN_FORKNUM;
	BlockNumber old;

	reln->smgr_targblock = InvalidBlockNumber;
	for (int i = 0; i <= MAX_FORKNUM; i++)
		reln->smgr_cached_nblocks[i] = InvalidBlockNumber;
	old = smgrnblocks(reln, MAIN_FORKNUM);
	RelationPreTruncate(rel);
	Assert((MyProc->delayChkptFlags & (DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE)) == 0);
	MyProc->delayChkptFlags |= DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE;
	START_CRIT_SECTION();
	if (RelationNeedsWAL(rel))
	{
		xl_smgr_truncate xlrec = {.blkno = nblocks,.rlocator = rel->rd_locator,.flags = SMGR_TRUNCATE_HEAP};

		XLogBeginInsert();
		XLogRegisterData((char *) &xlrec, sizeof(xlrec));
		XLogFlush(XLogInsert(RM_SMGR_ID, XLOG_SMGR_TRUNCATE | XLR_SPECIAL_REL_UPDATE));
	}
	sift_smgrtruncate(RelationGetSmgr(rel), &fork, 1, &old, &nblocks);
	END_CRIT_SECTION();
	MyProc->delayChkptFlags &= ~(DELAY_CHKPT_START | DELAY_CHKPT_COMPLETE);
}

/* standby: the horizon a cut under the lock reclaims the quarantine at (invalid: all of it); the upper bound counts all of it */
static bool
has_shrink_work(Relation rel, bool upper_bound, bool relocated, FullTransactionId standby)
{
	Buffer		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	BlockNumber hw = SIFT_COL_META(BufferGetPage(buf0))->high_water;
	Buffer		root;
	PGAlignedBlock copy;
	const SiftFsmMetaPageData *m;
	uint64		free;

	UnlockReleaseBuffer(buf0);
	root = sift_fsm_share_root(rel);
	memcpy(copy.data, BufferGetPage(root), BLCKSZ);
	UnlockReleaseBuffer(root);
	m = FSMM(copy.data);
	free = sift_fsm_root_reusable(m);
	if (upper_bound)
		free += m->quarantine_blocks + m->meta_free_count + pg_popcount32(m->pool_mask);
	else
	{
		ExtVec		idle = {0};

		free += sift_fsm_quarantine_cuttable(rel, m, standby);
		sift_fsm_slabs_idle(rel, SLABS(copy.data), m->meta_free_count, hw, relocated && rel->rd_rel->relkind == RELKIND_INDEX, &idle);
		for (Size i = 0; i < idle.n; i++)
			free += idle.v[i].nblocks;
		if (idle.v != NULL)
			pfree(idle.v);
	}
	return (relocated && free > 0) ||
		(free >= SIFT_TAIL_SHRINK_MIN_BLOCKS && free * 100 >= (uint64) hw * SIFT_TAIL_SHRINK_FREE_PCT) ||
		RelationGetNumberOfBlocks(rel) > hw;
}

SiftTailShrinkResult
sift_fsm_tail_shrink(Relation rel, bool relocated)
{
	SiftTailShrinkResult res = {0};
	BlockNumber new_hw, nblocks;
	FullTransactionId standby;
	FsmCtx		c;

	/* The locks of the sweep and of the cut are WAL-logged for a standby, which takes a transaction id */
	if (sift_xid_unassignable())
		return res;
	if (sift_fsm_sweep_due(rel))
		(void) sift_fsm_sweep_orphans(rel);
	if (!has_shrink_work(rel, true, relocated, InvalidFullTransactionId))
		return res;
	sift_fsm_meta_pool_drain(rel);
	(void) sift_fsm_reclaim(rel);
	standby = sift_maint_standby_streams() ? sift_standby_safe_horizon(rel, false) : InvalidFullTransactionId;
	if (!has_shrink_work(rel, false, relocated, standby))
		return res;
	if ((sift_standby_conflicts && sift_maint_standby_streams()) ||
		!try_lock_truncate(rel, !AmAutoVacuumWorkerProcess() && MyBgworkerEntry == NULL))
	{
		res.lock_skipped = true;
		note_shrink(rel, false);
		return res;
	}
	sift_fsm_meta_pool_drain(rel);
	{
		uint32		holdoff = InterruptHoldoffCount;
		ReclaimArg	a = {.new_hw = &new_hw};

		c = sift_fsm_ctx_open(rel);
		c.exclusive = true;
		c.trim_inner_slabs = relocated && rel->rd_rel->relkind == RELKIND_INDEX;
		c.standby_horizon = standby;
		sift_fsm_ctx_try(&c, reclaim_locked_cb, &a, holdoff);
		sift_fsm_ctx_close(&c);
	}
	nblocks = RelationGetNumberOfBlocks(rel);
	if (nblocks > new_hw)
	{
		truncate_main(rel, new_hw);
		res.blocks_truncated = nblocks - new_hw;
		note_shrink(rel, true);
	}
	UnlockRelation(rel, AccessExclusiveLock);
	return res;
}
