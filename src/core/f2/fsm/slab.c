/*
 * core/f2/fsm/slab.c - the metadata slabs of the allocator of format major 2 (core/f2/fsm/fsm.h): the slabs of the root, the claim of a slab, and the way back: pages of the queue that matured are
 * reclaimed before a slab is claimed, and a slab whose every block is free goes back to the data zone (core/f2/fsm/chain.c, which keeps the bitmaps of the root and of its chain), so that the number
 * of slabs follows the live metadata and not the history of the writes.
 */
#include "core/host.h"

#include "miscadmin.h"

#include "core/damage.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"
#include "core/page_io.h"
#include "core/shm/lease.h"

void
sift_fsm_slab_init(SiftFsmSlab *s, BlockNumber start, uint32 nblocks)
{
	s->start = start;
	s->nblocks = nblocks;
	memset(s->free, 0, sizeof(s->free));
	for (uint32 b = 0; b < nblocks; b++)
		s->free[b / 64] |= UINT64CONST(1) << (b % 64);
}

bool
sift_fsm_slabs_ok(const SiftFsmSlabTable *t, uint32 cap)
{
	if (t->nslabs > cap)
		return false;
	for (uint32 i = 0; i < t->nslabs; i++)
		if (t->slab[i].nblocks == 0 || t->slab[i].nblocks > SIFT_FSM_META_SLAB || (uint64) t->slab[i].start + t->slab[i].nblocks > MaxBlockNumber)
			return false;
	return true;
}

/* In address order after the first slab, so that the slabs a quiet relation keeps are the lowest ones and the empty slab given back first is the highest */
SiftFsmSlab *
sift_fsm_slab_insert(SiftFsmSlabTable *t, BlockNumber start, uint32 nblocks)
{
	uint32		at = t->nslabs;

	while (at > 1 && t->slab[at - 1].start > start)
		at--;
	memmove(&t->slab[at + 1], &t->slab[at], (t->nslabs - at) * sizeof(SiftFsmSlab));
	sift_fsm_slab_init(&t->slab[at], start, nblocks);
	t->nslabs++;
	return &t->slab[at];
}

void
sift_fsm_slab_add(Page root, BlockNumber start, uint32 nblocks)
{
	sift_fsm_slab_insert(SLABS(root), start, nblocks);
	FSMM(root)->meta_free_count += nblocks;
}

const SiftFsmSlab *
sift_fsm_slab_ending_at(const SiftFsmSlabTable *t, BlockNumber end)
{
	for (uint32 i = 1; i < t->nslabs; i++)
		if (t->slab[i].start + t->slab[i].nblocks == end)
			return &t->slab[i];
	return NULL;
}

uint32
sift_fsm_slab_used(const SiftFsmSlab *s)
{
	uint32		free = 0;

	for (int w = 0; w < SIFT_FSM_META_SLAB / 64; w++)
		free += pg_popcount64(s->free[w]);
	return s->nblocks - free;
}

/* The blocks of the slab up to and with its last page in use: what the slab cannot be cut below */
uint32
sift_fsm_slab_used_prefix(const SiftFsmSlab *s)
{
	uint32		end = 0;

	for (uint32 b = 0; b < s->nblocks; b++)
		if ((s->free[b / 64] & (UINT64CONST(1) << (b % 64))) == 0)
			end = b + 1;
	return end;
}

static int
slab_start_desc(const void *a, const void *b)
{
	BlockNumber x = (*(const SiftFsmSlab *const *) a)->start,
				y = (*(const SiftFsmSlab *const *) b)->start;

	return x < y ? 1 : x > y ? -1 : 0;
}

/*
 * The blocks of the slabs that are free space of the file, the highest slab first: a slab with no page in use goes whole when the others keep the reserve free, and any slab gives up the
 * blocks behind the pages it holds and the reserve. An empty interior index slab can make room for relocation, which can then trim populated interior slabs to their exact size.
 * The first slab holds the root of the partition directory and stays whole.
 */
void
sift_fsm_slabs_idle(Relation rel, const SiftFsmSlabTable *t, uint32 meta_free, BlockNumber end, bool trim_inner, ExtVec *out)
{
	const SiftFsmSlab *order[SIFT_FSM_ROOT_SLABS_V3];
	int			n = 0;
	uint32		left = t->nslabs;

	for (uint32 i = 1; i < t->nslabs; i++)
		order[n++] = &t->slab[i];
	qsort(order, n, sizeof(order[0]), slab_start_desc);
	for (int i = 0; i < n; i++)
	{
		const SiftFsmSlab *s = order[i];
		uint32		used = sift_fsm_slab_used(s),
					elsewhere = meta_free - (s->nblocks - used),
					need = sift_fsm_meta_reserve(left) > elsewhere ? sift_fsm_meta_reserve(left) - elsewhere : 0,
					keep;

		if (used == 0 && elsewhere >= sift_fsm_meta_reserve(left - 1))
		{
			sift_fsm_extvec_add(out, s->start, s->nblocks, InvalidFullTransactionId);
			meta_free -= s->nblocks;
			left--;
			continue;
		}
		keep = Max(sift_fsm_slab_used_prefix(s), used + need);
		const bool at_end = s->start + s->nblocks == end;
		const bool trim_tail = at_end && used > 0 && s->nblocks >= Max(keep, SIFT_FSM_SLAB_FIRST) + SIFT_TAIL_SHRINK_MIN_BLOCKS;
		const bool trim_reserve = used == 0 && !at_end && rel->rd_rel->relkind == RELKIND_INDEX &&
			s->nblocks >= keep + SIFT_TAIL_SHRINK_MIN_BLOCKS;

		if (trim_tail)
			keep = Max(keep, SIFT_FSM_SLAB_FIRST);
		else if (!trim_reserve && (!trim_inner || used == 0 || at_end))
		{
			keep = pg_nextpower2_32(keep);
			if ((used > 0 && (at_end || s->nblocks < keep + SIFT_TAIL_SHRINK_MIN_BLOCKS)) ||
				(used == 0 && (!at_end || rel->rd_rel->relkind != RELKIND_RELATION)))
				keep = Max(keep, SIFT_FSM_SLAB_FIRST);
		}
		if (keep < s->nblocks)
		{
			sift_fsm_extvec_add(out, s->start + keep, s->nblocks - keep, InvalidFullTransactionId);
			meta_free -= s->nblocks - keep;
		}
	}
}

/* Takes the blocks that idle names from the slabs of the root page: a slab that idle names from its first block leaves the table, one that it names the end of is cut to what is before it */
void
sift_fsm_slabs_drop(Page root, const ExtVec *idle)
{
	SiftFsmSlabTable *t = SLABS(root);
	uint32		kept = 0;

	if (idle->n == 0)
		return;
	for (uint32 i = 0; i < t->nslabs; i++)
	{
		SiftFsmSlab *s = &t->slab[i];
		const SiftFsmExtent *cut = NULL;

		for (Size k = 0; k < idle->n && cut == NULL; k++)
			if (idle->v[k].start >= s->start && idle->v[k].start < s->start + s->nblocks)
				cut = &idle->v[k];
		if (cut == NULL)
			t->slab[kept++] = *s;
		else
		{
			FSMM(root)->meta_free_count -= cut->nblocks;
			if (cut->start > s->start)
			{
				s->nblocks = cut->start - s->start;
				for (uint32 b = s->nblocks; b < SIFT_FSM_META_SLAB; b++)
					s->free[b / 64] &= ~(UINT64CONST(1) << (b % 64));
				t->slab[kept++] = *s;
			}
		}
	}
	memset(&t->slab[kept], 0, (t->nslabs - kept) * sizeof(SiftFsmSlab));
	t->nslabs = kept;
}

static bool
queued(FsmCtx *c)
{
	Buffer		rootbuf = sift_fsm_lock_root(c->rel);
	bool		q = FSMM(BufferGetPage(rootbuf))->quarantine_extents > 0;

	UnlockReleaseBuffer(rootbuf);
	return q;
}

static void
reclaim_before_claim(FsmCtx *c)
{
	if (!c->in_reclaim && queued(c))
		sift_fsm_reclaim_batch(c);
}

static int
slab_free_class(Page root, int want, bool split)
{
	const SiftFsmMetaPageData *m = FSMM(root);

	if (split)
		for (int k = want; k < SIFT_FSM_NCLASSES; k++)
			if (m->class_free_extents[k] > 0)
				return k;
	for (int k = want; k >= 1; k--)
		if (m->class_free_extents[k] > 0)
			return k;
	return -1;
}

static BlockNumber
claim_slab_record(FsmCtx *c, SiftXlog *x, bool split)
{
	Buffer		rootbuf;
	Page		root;
	uint32		nblocks;
	int			cls;
	SiftFsmExtent e = {.start = InvalidBlockNumber};
	BlockNumber emptied = InvalidBlockNumber;
	SiftFsmSlabDir d;

	*x = sift_xlog_start(c->rel);
	rootbuf = sift_fsm_lock_root(c->rel);
	root = BufferGetPage(rootbuf);
	nblocks = sift_fsm_next_slab_blocks(SLABS(root));
	cls = slab_free_class(root, pg_ceil_log2_32(nblocks), split);
	if (SLABS(root)->chain == 0 || cls < 0)
		(void) sift_xlog_register(x, c->buf0, 0);
	root = sift_xlog_register(x, rootbuf, 0);
	if (cls >= 0)
	{
		bool		popped = sift_fsm_pop_class_in(c, x, root, cls, &e, &emptied);

		SIFT_INVARIANT(popped, "the free slab extent exists under the allocator lock");
		nblocks = Min(nblocks, e.nblocks);
	}
	else
	{
		e.start = sift_fsm_high_water(c);
		sift_fsm_high_water_check(c->rel, e.start, nblocks);
		sift_fsm_set_high_water(c, x, e.start + nblocks);
	}
	SIFT_POINT("sift-fsm-claim-slab");
	d = sift_fsm_dir_read(c->rel, root, x);
	sift_fsm_dir_add(&d, c, e.start, nblocks);
	if (e.nblocks > nblocks)
	{
		const SiftExtent rest = {e.start + nblocks, e.nblocks - nblocks};

		if (x->n == MAX_GENERIC_XLOG_PAGES)
		{
			sift_fsm_dir_free(&d);
			sift_fsm_xlog_abort_own(c, x);
			return claim_slab_record(c, x, false);
		}
		sift_fsm_release_mvcc_in(c->rel, x, root, &rest, 1, InvalidFullTransactionId);
	}
	if (emptied != InvalidBlockNumber && sift_fsm_dir_fits(&d, emptied))
	{
		sift_fsm_dir_put(&d, emptied);
		emptied = InvalidBlockNumber;
	}
	sift_fsm_root_seal(root);
	sift_fsm_dir_free(&d);
	sift_fsm_xlog_done(c, x);
	return emptied;
}

static bool
prepare_slab_split(FsmCtx *c)
{
	Buffer		rootbuf = sift_fsm_lock_root(c->rel);
	Page		root = BufferGetPage(rootbuf);
	const int	want = pg_ceil_log2_32(sift_fsm_next_slab_blocks(SLABS(root)));
	bool		split = FSMM(root)->meta_free_count > 0 && slab_free_class(root, want, true) > want;

	UnlockReleaseBuffer(rootbuf);
	if (split && !sift_fsm_release_room(c->rel, 1))
		sift_fsm_queue_new_head(c);
	return split;
}

/* The record lets its pages but block 0 go before an error goes on: the caller's cleanup may lock the root again */
static pg_noinline BlockNumber
claim_slab_try(FsmCtx *c, SiftXlog *x, uint32 holdoff)
{
	BlockNumber emptied = InvalidBlockNumber;

	PG_TRY();
	{
		emptied = claim_slab_record(c, x, prepare_slab_split(c));
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return emptied;
}

void
sift_fsm_claim_slab(FsmCtx *c)
{
	SiftXlog	x = {0};
	uint32		before = sift_fsm_stats_fast(c->rel).meta_free;
	BlockNumber emptied;

	CHECK_FOR_INTERRUPTS();
	emptied = claim_slab_try(c, &x, InterruptHoldoffCount);
	if (emptied != InvalidBlockNumber)
		sift_fsm_slab_mark(c->rel, &emptied, 1, true);
	if (sift_fsm_stats_fast(c->rel).meta_free <= before)
		SIFT_CORRUPT(c->rel, "Claiming an allocator slab did not make metadata pages available.");
}

static pg_noinline void
adopt_slab_try(FsmCtx *c, SiftXlog *x, const SiftExtent *ext, uint32 holdoff)
{
	PG_TRY();
	{
		SiftFsmSlabDir d;

		*x = sift_xlog_start(c->rel);
		(void) sift_xlog_register(x, c->buf0, 0);
		d = sift_fsm_dir_read(c->rel, sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0), x);
		sift_fsm_dir_add(&d, c, ext->start, ext->nblocks);
		sift_fsm_root_seal(d.page[0]);
		sift_fsm_dir_free(&d);
		sift_fsm_xlog_done(c, x);
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

/* Extents the caller took out of the lists (each at most SIFT_FSM_META_SLAB blocks) become metadata slabs, one record each */
void
sift_fsm_adopt_slabs(FsmCtx *c, const SiftExtent *ext, int n)
{
	for (int i = 0; i < n; i++)
	{
		SiftXlog	x = {0};

		adopt_slab_try(c, &x, &ext[i], InterruptHoldoffCount);
	}
}

static bool
meta_below_grow_reserve(Page root)
{
	return FSMM(root)->meta_free_count < SIFT_FSM_META_GROW_RESERVE;
}

static bool
meta_below_reserve(Page root)
{
	const SiftFsmMetaPageData *m = FSMM(root);

	if (m->meta_free_count < SIFT_FSM_META_GROW_RESERVE)
		return true;
	return m->meta_free_count < sift_fsm_meta_reserve(SLABS(root)->nslabs) &&
		(m->quarantine_extents > 0 || sift_fsm_struct_pending(root) > 0);
}

bool
sift_fsm_meta_has_spare(Relation rel)
{
	Buffer		rootbuf = sift_fsm_share_root(rel);
	Page		root = BufferGetPage(rootbuf);
	bool		spare = FSMM(root)->meta_free_count > sift_fsm_meta_reserve(SLABS(root)->nslabs);

	UnlockReleaseBuffer(rootbuf);
	return spare;
}

/* STOR[STOR-F2-03]: FSM small-index meta reserve and multi-extent fallback (cuts EOF growth) */
bool
sift_fsm_below_reserve(FsmCtx *c)
{
	Buffer		rootbuf = sift_fsm_lock_root(c->rel);
	bool		low = meta_below_reserve(BufferGetPage(rootbuf));

	UnlockReleaseBuffer(rootbuf);
	return low;
}

static void
reclaim_struct_for_alloc(FsmCtx *c, bool recycle)
{
	uint64 reclaimed;

	if (c->in_reclaim)
		return;
	c->in_reclaim = true;
	reclaimed = sift_fsm_reclaim_struct_batch(c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES);
	if (recycle && (reclaimed > 0 || sift_fsm_below_reserve(c)))
		sift_fsm_recycle_empty_slabs(c, SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS);
	c->in_reclaim = false;
}

static bool
below_grow_reserve(FsmCtx *c)
{
	Buffer		rootbuf = sift_fsm_lock_root(c->rel);
	bool		low = meta_below_grow_reserve(BufferGetPage(rootbuf));

	UnlockReleaseBuffer(rootbuf);
	return low;
}

static void
grow_meta_reserve(FsmCtx *c)
{
	reclaim_before_claim(c);
	if (below_grow_reserve(c))
	{
		BlockNumber pages[SIFT_LEASE_PAGES];
		int			n = sift_lease_page_drain(&c->rel->rd_locator, pages);

		sift_fsm_slab_mark(c->rel, pages, n, true);
		if (below_grow_reserve(c))
			sift_fsm_claim_slab(c);
	}
}

void
sift_fsm_grow_meta(FsmCtx *c)
{
	sift_fsm_ctx_exclusive(c);
	reclaim_struct_for_alloc(c, !c->keep_empty && !sift_fsm_meta_move_active(c->rel));
	grow_meta_reserve(c);
}

/* A page of the slabs taken in one record x; InvalidBlockNumber, with nothing locked, when the slabs have none */
static BlockNumber
meta_take_record(FsmCtx *c, SiftXlog *x)
{
	Page		root;
	BlockNumber blk;

	*x = sift_xlog_start(c->rel);
	root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
	blk = c->shared && meta_below_reserve(root) ? InvalidBlockNumber : sift_fsm_slab_take(c->rel, x, root);
	if (blk == InvalidBlockNumber)
	{
		sift_xlog_abort_release(x);
		return blk;
	}
	sift_fsm_root_seal(root);
	sift_xlog_done(x);
	return blk;
}

static pg_noinline BlockNumber
meta_take_try(FsmCtx *c, SiftXlog *x, uint32 holdoff)
{
	BlockNumber blk = InvalidBlockNumber;

	PG_TRY();
	{
		blk = meta_take_record(c, x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return blk;
}

static BlockNumber
alloc_meta_locked(FsmCtx *c)
{
	SiftXlog	x = {0};
	BlockNumber blk;

	CHECK_FOR_INTERRUPTS();
	blk = meta_take_try(c, &x, InterruptHoldoffCount);
	if (blk == InvalidBlockNumber)
	{
		sift_fsm_grow_meta(c);
		blk = meta_take_try(c, &x, InterruptHoldoffCount);
		if (blk == InvalidBlockNumber)
			SIFT_CORRUPT(c->rel, "The allocator could not take a metadata page after growing its reserve.");
	}
	return blk;
}

void
sift_fsm_slab_take_window(Relation rel, SiftXlog *x, Page root, int n, BlockNumber *lo, uint32 *mask)
{
	Page		page;
	SiftFsmSlab *s = sift_fsm_slab_pick(rel, x, root, &page);
	int			got = 0;

	*mask = 0;
	if (s == NULL)
		return;
	for (uint32 b = 0; b < s->nblocks && got < n; b++)
	{
		uint64		bit = UINT64CONST(1) << (b % 64);

		if ((s->free[b / 64] & bit) == 0)
			continue;
		if (got == 0)
			*lo = s->start + b;
		if (s->start + b - *lo >= SIFT_FSM_POOL_SPAN)
			break;
		s->free[b / 64] &= ~bit;
		*mask |= UINT32_C(1) << (s->start + b - *lo);
		got++;
	}
	FSMM(root)->meta_free_count -= got;
	if (page != root)
		sift_fsm_slab_page_seal(page);
}

/*
 * The pages of the slabs for a pool (core/shm/lease.h) in one record of the root: block 0 is held shared, which keeps out every step that plans its changes of the lists and the slabs in
 * more than one look at the root (reclaim, the sweep, the rehome), and the root is held exclusively, so that batches of several backends follow each other. The pages are those of a window of
 * SIFT_FSM_POOL_SPAN blocks of the lowest slab that has a free one, and the root names the window (pool_lo, pool_mask): what a restart or a crash takes from the shared memory of the pool is named
 * there, and the sweep frees it. A pool is filled when it is empty, so the window of the last batch is the only one that can hold pages that nothing uses; a pool that lost its pages (pool_lost)
 * waits for the sweep to free them before it takes the next window (a relation that the sweep cannot name, and the check of the blocks does not judge, takes it at once). The slabs are left with their reserve and one page to spare: a batch never makes the step that holds block 0 exclusively claim a
 * slab, and 0 is returned where it cannot take any page without that.
 */
static int
meta_batch_record(Relation rel, SiftXlog *x, BlockNumber *out, bool pool_lost)
{
	Page		root;
	uint32		spare,
				reserve;
	BlockNumber lo = 0;
	uint32		mask;
	int			got = 0;
	bool		blocked;

	*x = sift_xlog_start(rel);
	root = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
	spare = FSMM(root)->meta_free_count;
	reserve = (FSMM(root)->quarantine_extents > 0 || sift_fsm_struct_pending(root) > 0) ?
		sift_fsm_meta_reserve(SLABS(root)->nslabs) : SIFT_FSM_META_GROW_RESERVE;
	blocked = pool_lost && FSMM(root)->pool_mask != 0 && sift_fsm_names_all_extents(rel);
	if (spare <= reserve + 1 || blocked)
	{
		sift_xlog_abort_release(x);
		return blocked ? -1 : 0;
	}
	sift_fsm_slab_take_window(rel, x, root, (int) Min((uint32) SIFT_FSM_POOL_SPAN, spare - reserve - 1), &lo, &mask);
	FSMM(root)->pool_lo = lo;
	FSMM(root)->pool_mask = mask;
	for (int i = 0; i < SIFT_FSM_POOL_SPAN; i++)
		if (mask & (UINT32_C(1) << i))
			out[got++] = lo + i;
	sift_fsm_root_seal(root);
	sift_xlog_done(x);
	return got;
}

static pg_noinline int
meta_batch_try(Relation rel, SiftXlog *x, BlockNumber *out, bool pool_lost, Buffer buf0, uint32 holdoff)
{
	int			got = 0;

	PG_TRY();
	{
		got = meta_batch_record(rel, x, out, pool_lost);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return got;
}

int
sift_fsm_alloc_meta_batch(Relation rel, BlockNumber *out, bool pool_lost)
{
	uint32		holdoff;
	Buffer		buf0;
	SiftXlog	x = {0};
	int			got;

	sift_fsm_track_alloc(rel);
	holdoff = InterruptHoldoffCount;
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	got = meta_batch_try(rel, &x, out, pool_lost, buf0, holdoff);

	UnlockReleaseBuffer(buf0);
	return got;
}

static pg_noinline void
free_meta_batch_try(Relation rel, const BlockNumber *blks, int n, Buffer buf0, uint32 holdoff)
{
	PG_TRY();
	{
		sift_fsm_slab_mark(rel, blks, n, true);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

/* The pages of a pool back to the bitmaps of the slabs (block 0 shared, as in sift_fsm_alloc_meta_batch) */
void
sift_fsm_free_meta_batch(Relation rel, const BlockNumber *blks, int n)
{
	uint32		holdoff;
	Buffer		buf0;

	if (n <= 0)
		return;
	holdoff = InterruptHoldoffCount;
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	free_meta_batch_try(rel, blks, n, buf0, holdoff);
	UnlockReleaseBuffer(buf0);
}

pg_noinline BlockNumber
sift_fsm_alloc_meta_page_try(FsmCtx *c, bool *grew, uint32 holdoff)
{
	BlockNumber blk = InvalidBlockNumber;

	PG_TRY();
	{
		SiftXlog x = {0};

		blk = meta_take_try(c, &x, holdoff);
		if (blk == InvalidBlockNumber)
		{
			reclaim_struct_for_alloc(c, false);
			blk = meta_take_try(c, &x, holdoff);
		}
		if (blk == InvalidBlockNumber)
		{
			bool moving = sift_fsm_meta_move_active(c->rel);

			sift_fsm_ctx_exclusive(c);
			*grew = !moving && sift_fsm_below_reserve(c);
			if (*grew)
				sift_fsm_grow_meta(c);
			blk = alloc_meta_locked(c);
		}
	}
	PG_CATCH();
	{
		sift_fsm_ctx_catch(c, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return blk;
}
