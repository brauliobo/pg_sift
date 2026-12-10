/*
 * col/f2/tail.c - the part that holds the end of the file in place. A free run that ends at the high-water mark is cut off the file (sift_fsm_tail_shrink), but a live holder of blocks there
 * pins the mark above the space the ones below it left: a base part, a scope's summary, a projection part, or the pages of a projection directory. When that space is at least
 * SIFT_TAIL_RELOCATE_PCT of the file and the free extents hold the holder (f2_tail_plan.h), it is moved into free extents below it that sift_fsm_alloc_below reserves (a clean base part
 * by copying its stream, a projection part by copying its granules, a directory by rewriting its pages). The old blocks are released, and the free run that is left
 * at the end goes with the next cut. A pass starts with a cut, which matures what a compaction just freed (under the lock of the cut no reader of an older manifest can be there), then
 * moves the holders of a plan one after the other, and plans again for as long as the file ends shorter. The metadata slab that ends the file is a holder too: its pages in use (part headers, the
 * manifest, the lists of the allocator) are taken down into the slabs below (rehome_run) before each plan, so that the slab goes with the next cut.
 */
#include "core/host.h"

#include "commands/vacuum.h"
#include "storage/lmgr.h"

#include "core/shm/dsmreg.h"
#include "col/f2/compact/compact.h"
#include "col/f2/f2.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_int.h"
#include "col/f2/part/format.h"
#include "core/compat.h"
#include "core/f2/chain_io.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "core/wal_conflict.h"
#include "core/worker.h"

/* A slab goes back to the file when no page of it is in use, so a holder with a page in the slabs that end the file holds the end of the file, whatever block of them its page is */
static BlockNumber
slab_run_start(Relation rel, BlockNumber high_water)
{
	BlockNumber lo = high_water;

	while (lo > 0 && sift_fsm_is_meta_block(rel, lo - 1))
		lo--;
	return lo;
}

static bool
rewrite(Relation rel, const SiftF2Store *store, SiftTailKind kind, const TailItem *it, FullTransactionId horizon, int64 hot_cut, bool keep_dead)
{
	SiftCompactResult res;
	uint64		gen = it->gen;

	switch (kind)
	{
		case TAIL_PART:
			{
				SiftCompactCut cut = sift_f2_store_cut(store);
				const bool	scoped = sift_f2s_bridge_needed(rel);
				SiftManifestRead mr = {0};
				SiftPartDesc *before = NULL;
				int			nbefore = 0,
							at = 0,
							bslot = -1;
				bool		ok = false;

				(void) hot_cut;
				if (scoped)
				{
					SiftPartitionEntry fresh;

					if (sift_manifest_find_entry(rel, it->entry->part_id, it->entry->key_lo, &fresh))
					{
						before = sift_manifest_read_parts(rel, &fresh, &nbefore);
						for (at = 0; at < nbefore && before[at].part_gen != gen; at++)
							;
						if (at < nbefore)
							bslot = sift_f2s_bridge_begin(rel, it->entry->part_id, &before[at], 1);
					}
					(void) mr;
				}
				PG_TRY();
				{
					ok = sift_partition_compact_opts(rel, it->entry->part_id, it->entry->key_lo, &gen, 1, &store->spec, cut, horizon, false, false, keep_dead, &res);
				}
				PG_CATCH();
				{
					sift_f2s_bridge_abort(bslot);
					if (before != NULL)
						pfree(before);
					PG_RE_THROW();
				}
				PG_END_TRY();
				if (ok)
					sift_f2s_bridge_finish(bslot, rel, it->entry->part_id, it->entry->key_lo, &res, before, nbefore);
				else
					sift_f2s_bridge_abort(bslot);
				if (before != NULL)
					pfree(before);
				return ok;
			}
		case TAIL_SCOPE_CHUNK:
			return false;
		case TAIL_SCOPE:
			sift_f2_scope_move(rel, it->scope_ord);
			break;
	}
	return false;
}

/* The blocks a rewrite took of the preferred extents are named by no manifest when it fails: the orphan sweep is told before the rest goes back (a release that fails leaves it to the sweep too) */
static void
preferred_failed(Relation rel)
{
	sift_fsm_note_orphans(&rel->rd_locator);
	sift_part_release_preferred(rel);
}

/* The holder is rewritten into blocks below max_blk, which the allocator reserves first: when the free space under it does not hold it, the file would be no shorter and nothing is rewritten */
static bool
move_below(Relation rel, const SiftF2Store *store, const SiftTailSpan *span, const TailItem *it, const SiftTailPick *pick, FullTransactionId horizon, int64 hot_cut, bool keep_dead, bool *any_rewritten)
{
	int			max = (int) (span->blocks / SIFT_FSM_MAX_EXTENT + SIFT_FSM_NCLASSES + 1);
	SiftExtent *ext = palloc(max * sizeof(SiftExtent));
	int			n = sift_fsm_alloc_below(rel, span->blocks, pick->below_part, false, ext, max);
	bool		rewritten = false;
	MemoryContext old_cx;

	if (n == 0)
		n = sift_fsm_alloc_below(rel, span->blocks, pick->below_cut, false, ext, max);
	if (n == 0)
		return false;
	old_cx = CurrentMemoryContext;
	PG_TRY();
	{
		sift_part_prefer_extents(rel, ext, n);
		rewritten = rewrite(rel, store, span->kind, it, horizon, hot_cut, keep_dead);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		preferred_failed(rel);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	sift_part_release_preferred(rel);
	if (rewritten)
		*any_rewritten = true;
	return true;
}

/* The part as the manifest holds it now (NULL when it is gone), with the entry it is in */
static SiftPartDesc *
find_part(Relation rel, const TailItem *it, SiftManifestRead *mr, int *at)
{
	int			np;
	SiftPartDesc *parts;

	*mr = sift_manifest_read_range(rel, it->entry->key_lo, it->entry->key_hi);
	if (mr->n == 0 || mr->entries[0].part_id != it->entry->part_id)
		return NULL;
	parts = sift_manifest_read_parts(rel, &mr->entries[0], &np);
	for (*at = 0; *at < np; (*at)++)
		if (parts[*at].part_gen == it->gen)
			return parts;
	return NULL;
}

typedef struct TailDvMove
{
	SiftExtent *from;
	SiftExtent *to;
	int			n;
	SiftChainStamp stamp;
} TailDvMove;

typedef struct TailDvPage
{
	Relation	rel;
	TailDvMove *move;
	BlockNumber from;
	uint64		gen;
	bool		directory;
} TailDvPage;

static void
copy_dv_page(char *img, int p, const BlockNumber *blks, int n, void *arg)
{
	const TailDvPage *a = arg;
	BlockNumber	blk = (BlockNumber) ((uint64) a->from + p);
	Buffer		buf = sift_blk_read(a->rel, blk, BUFFER_LOCK_SHARE);

	memcpy(img, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(a->rel, img, blk, SIFT_PT_DELVEC, a->gen, SIFT_PART_ID_ANY);
	if (a->directory)
		memcpy(SiftPageGetData(img) + sizeof(SiftDvHeaderData), a->move->to + 1, (a->move->n - 1) * sizeof(SiftExtent));
}

static bool
move_dv(Relation rel, const SiftPartDesc *planned, BlockNumber cut, TailDvMove *move)
{
	move->n = sift_dv_extents(rel, planned, &move->from);
	move->to = palloc_array(SiftExtent, move->n);
	move->stamp = sift_dv_stamp(rel, planned->dv_blk);
	for (int i = 0; i < move->n; i++)
		if (sift_fsm_alloc_below(rel, move->from[i].nblocks, cut, true, &move->to[i], 1) != 1)
		{
			sift_fsm_release(rel, move->to, i, InvalidFullTransactionId);
			return false;
		}
	for (int i = move->n - 1; i >= 0; i--)
	{
		int			n = move->to[i].nblocks;
		BlockNumber *blocks = palloc_array(BlockNumber, n);
		TailDvPage page = {.rel = rel,.move = move,.from = move->from[i].start,.gen = planned->dv_gen,.directory = i == 0 && move->n > 1};

		for (int j = 0; j < n; j++)
			blocks[j] = move->to[i].start + j;
		sift_f2_pages_write(rel, blocks, n, copy_dv_page, &page);
		pfree(blocks);
	}
	return true;
}

static bool
same_dv_stamp(Relation rel, BlockNumber blk, const TailDvMove *dv)
{
	SiftChainStamp stamp = sift_dv_stamp(rel, blk);

	return stamp.lsn == dv->stamp.lsn && stamp.pages == dv->stamp.pages && stamp.count == dv->stamp.count;
}

/* The new header takes the place of the old in the descriptor of the part, unless the part was compacted, dropped or given a new deletion vector since the move was planned: then the blocks written go back */
static bool
publish_move(Relation rel, const TailItem *it, const SiftPartDesc *planned, const SiftPartMove *mv, const TailDvMove *dv)
{
	uint64		part_id = it->entry->part_id;
	SiftManifestRead mr;
	SiftPartDesc *parts,
				upd;
	SiftManifestEdit e;
	int			at;
	bool		matches;
	SiftExtent *freed = palloc_array(SiftExtent, mv->nfreed + dv->n);

	memcpy(freed, mv->freed, mv->nfreed * sizeof(*freed));
	if (dv->n > 0)
		memcpy(freed + mv->nfreed, dv->from, dv->n * sizeof(*freed));
	LockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	PG_TRY();
	{
		parts = find_part(rel, it, &mr, &at);
		matches = parts != NULL && parts[at].header_blk == planned->header_blk && parts[at].dv_blk == planned->dv_blk &&
			parts[at].dv_gen == planned->dv_gen && (dv->n == 0 || same_dv_stamp(rel, planned->dv_blk, dv));
		if (matches)
		{
			upd = parts[at];
			upd.header_blk = mv->header_blk;
			if (dv->n > 0)
				upd.dv_blk = dv->to[0].start;
			e = (SiftManifestEdit) {.part_id = part_id,.key_lo = mr.entries[0].key_lo,.update_parts = &upd,.expect_parts = &parts[at],.nupdate = 1,.release = freed,.nrelease = mv->nfreed + dv->n};
			sift_manifest_commit(rel, &e);
		}
	}
	PG_FINALLY();
	{
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	}
	PG_END_TRY();
	if (!matches)
	{
		sift_fsm_release(rel, mv->made, mv->nmade, InvalidFullTransactionId);
		sift_fsm_release(rel, dv->to, dv->n, InvalidFullTransactionId);
		return false;
	}
	sift_f2_invalidate_now(rel);
	return true;
}

#define HEADER_ONLY		MaxBlockNumber	/* a cut that no piece of a stream reaches: the move gives the part a new header and extent list and nothing else */

typedef enum PiecesMove
{
	PIECES_MOVED,
	PIECES_NO_ROOM,				/* the free space below the cut is not in extents that take the pieces */
	PIECES_SKIPPED				/* the part is busy, gone or not one to move */
} PiecesMove;

static int
alloc_pieces(Relation rel, uint64 want, BlockNumber cut, const SiftTailPick *whole, SiftExtent *to, int max)
{
	int			n = sift_fsm_alloc_below(rel, want, whole != NULL ? whole->below_part : cut, whole == NULL, to, max);

	if (n == 0 && whole != NULL && whole->below_cut > whole->below_part)
		n = sift_fsm_alloc_below(rel, want, whole->below_cut, false, to, max);
	return n;
}

/* Under the lock of the compaction of the partition, which would free the blocks of the part meanwhile */
static PiecesMove
move_pieces_locked(Relation rel, const TailItem *it, BlockNumber cut, const SiftTailPick *whole)
{
	SiftManifestRead mr;
	int			at,
				nto = 0;
	SiftPartDesc *parts = find_part(rel, it, &mr, &at),
				planned;
	SiftPart   *part;
	SiftExtent *to = NULL;
	SiftPartMove mv;
	TailDvMove dv = {0};
	uint64		want;

	if (parts == NULL || (parts[at].flags & SIFT_PART_FLAG_PACKED_SLOT) || (parts[at].ext_flags & SIFT_PART_EXT_REMOTE))
		return PIECES_SKIPPED;
	planned = parts[at];
	part = sift_part_open_desc(rel, &planned, (uint32) it->entry->part_id);
	want = sift_tail_blocks_from(part->extents, part->hdr.total_extents, cut);
	if (want == 0 && cut != HEADER_ONLY && planned.dv_blk == InvalidBlockNumber)
		return PIECES_SKIPPED;
	if (want > 0)
	{
		const int	max = (int) Min(want, (uint64) SIFT_TAIL_MAX_PIECES);

		to = palloc(max * sizeof(SiftExtent));
		nto = alloc_pieces(rel, want, cut, whole, to, max);
		if (nto == 0)
			return PIECES_NO_ROOM;
	}
	if (cut != HEADER_ONLY)
	{
		const BlockNumber below = whole != NULL ? Max(whole->below_part, whole->below_cut) : cut;
		const uint32 extents = 2 * part->hdr.total_extents + nto;
		const uint32 inline_extents = (SIFT_PAGE_PAYLOAD - part->hdr.extents_off - part->hdr.inline_meta_len) / sizeof(SiftExtent);
		const uint32 extra = extents > inline_extents ? extents - inline_extents : 0;
		const uint32 pages = 3 + sift_col_meta_read(rel).partdir_level +
			(mr.entries[0].nparts + SIFT_PARTLIST_CAP - 1) / SIFT_PARTLIST_CAP + (extra + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP;

		if (!sift_fsm_move_meta_below(rel, below, pages) &&
			(sift_fsm_meta_used_from(rel, below) > 0 || sift_fsm_stats_fast(rel).meta_free < pages))
		{
			sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
			return PIECES_NO_ROOM;
		}
		if (planned.dv_blk != InvalidBlockNumber)
		{
			SiftExtent *ext;
			int			n = sift_dv_extents(rel, &planned, &ext);

			if (sift_tail_blocks_from(ext, n, below) > 0 && !move_dv(rel, &planned, below, &dv))
			{
				sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
				return PIECES_NO_ROOM;
			}
		}
	}
	if (want == 0 && dv.n == 0 && cut != HEADER_ONLY)
		return PIECES_SKIPPED;
	mv = sift_part_move_tail(rel, part, cut, to, nto);
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "tail_move") != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the pieces were written below the cut and their move failed (tail_move)")));	/* check-errors: allow */
#endif
	return publish_move(rel, it, &planned, &mv, &dv) ? PIECES_MOVED : PIECES_SKIPPED;
}

static bool
is_scope(SiftTailKind kind)
{
	return kind == TAIL_SCOPE || kind == TAIL_SCOPE_CHUNK;
}

static PiecesMove
move_scope(Relation rel, SiftTailKind kind, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole)
{
	const uint64 want = sift_tail_blocks_from(part->stream, part->nstream, cut);
	const int	max = (int) Min(want, (uint64) SIFT_TAIL_MAX_PIECES);
	SiftExtent *to = want > 0 ? palloc(max * sizeof(SiftExtent)) : NULL;
	int			n = want > 0 ? alloc_pieces(rel, want, cut, whole, to, max) : 0;

	if (n == 0 && cut != HEADER_ONLY)
		return want > 0 ? PIECES_NO_ROOM : PIECES_SKIPPED;
	if (cut != HEADER_ONLY)
	{
		const SiftColMetaPageData meta = sift_col_meta_read(rel);
		const BlockNumber below = whole != NULL ? Max(whole->below_part, whole->below_cut) : cut;
		const uint32 extents = 2 * part->nstream + n;
		const uint32 extra = extents > it->inline_extents ? extents - it->inline_extents : 0;
		const uint32 sdir = (meta.nscopes + SIFT_SCOPEDIR_CAP - 1) / SIFT_SCOPEDIR_CAP;
		const uint32 pages = 2 + meta.partdir_level + sdir + (extra + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP;

		if (!sift_fsm_move_meta_below(rel, below, pages) &&
			(sift_fsm_meta_used_from(rel, below) > 0 || sift_fsm_stats_fast(rel).meta_free < pages))
		{
			sift_fsm_release(rel, to, n, InvalidFullTransactionId);
			return PIECES_NO_ROOM;
		}
	}
	if (kind == TAIL_SCOPE_CHUNK)
	{
		const uint64 root_blocks = it->scope_root_blocks;
		const int	root_max = (int) Min(root_blocks, (uint64) SIFT_TAIL_MAX_PIECES);
		SiftExtent *root_to = root_max > 0 ? palloc(root_max * sizeof(SiftExtent)) : NULL;
		int			nroot_to = root_max > 0 ? alloc_pieces(rel, root_blocks, cut, whole, root_to, root_max) : 0;

		if (root_max > 0 && nroot_to == 0)
		{
			if (n > 0)
				sift_fsm_release(rel, to, n, InvalidFullTransactionId);
			return PIECES_NO_ROOM;
		}
		if (!sift_f2_scope_move_chunk(rel, it->scope_ord, it->scope_slot, it->gen, it->scope_header, cut, to, n, root_to, nroot_to))
			return PIECES_SKIPPED;
	}
	else if (!sift_f2_scope_move_tail(rel, it->scope_ord, it->gen, it->scope_header, cut, to, n))
		return PIECES_SKIPPED;
	sift_f2_invalidate_now(rel);
	return PIECES_MOVED;
}

/*
 * The pieces of the stream of a part that lie at or above the cut are copied into the free blocks below it, as they are, under the generation they have (no page is decoded or encoded, the
 * descriptor keeps its generation and takes a new header): the part is not rewritten whole, which a part larger than the free space below it, or a free space in many pieces, could not be.
 * Runs 100% online under per-partition locks without acquiring AccessExclusiveLock on the relation.
 */
static PiecesMove
move_pieces_of(Relation rel, SiftTailKind kind, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole)
{
	PiecesMove	moved;
	uint64		part_id;

	if (is_scope(kind))
		return move_scope(rel, kind, it, part, cut, whole);
	part_id = it->entry->part_id;
	if (!ConditionalLockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock))
		return PIECES_SKIPPED;
	PG_TRY();
	{
		moved = move_pieces_locked(rel, it, cut, whole);
	}
	PG_FINALLY();
	{
		UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
	}
	PG_END_TRY();
	return moved;
}

/* The blocks a move took below the cut are named by no manifest when it fails: the orphan sweep is told to look for them */
static PiecesMove
move_pieces(Relation rel, SiftTailKind kind, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole)
{
	PiecesMove volatile moved = PIECES_SKIPPED;

	PG_TRY();
	{
		moved = move_pieces_of(rel, kind, it, part, cut, whole);
	}
	PG_CATCH();
	{
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return moved;
}

#define SIFT_TAIL_MOVE_HOLDERS	32
#define SIFT_TAIL_MOVE_BLOCKS	((UINT64_C(64) << 20) / BLCKSZ)

static int
top_above(const Tail *t, BlockNumber cut)
{
	int			top = -1;
	BlockNumber hi = cut;

	for (int i = 0; i < t->n; i++)
	{
		BlockNumber end = Max(sift_tail_stream_hi(&t->part[i]), t->part[i].dv_hi);

		if (end > hi && sift_tail_move_blocks(&t->part[i], cut) > 0)
		{
			top = i;
			hi = end;
		}
	}
	return top;
}

static bool
relocate_pieces(Relation rel, Tail *t, BlockNumber hw, uint64 free_blocks, bool skip_scope, MemoryContext move)
{
	BlockNumber cut,
				from = hw - Min(free_blocks, hw);
	const BlockNumber min_gap = Min(SIFT_TAIL_SHRINK_MIN_BLOCKS, free_blocks);

	while (sift_tail_pick_cut(t->span, t->part, t->n, hw, t->slab_pins, Min(free_blocks, SIFT_TAIL_MOVE_BLOCKS), min_gap, from, &cut))
	{
		int			moved = 0;
		PiecesMove	result = PIECES_SKIPPED;

		for (; moved < SIFT_TAIL_MOVE_HOLDERS; moved++)
		{
			int			top = top_above(t, cut);

			if (top < 0 || (skip_scope && is_scope(t->span[top].kind) && free_blocks * 2 < hw))
				break;
			result = move_pieces(rel, t->span[top].kind, &t->item[top], &t->part[top], cut, NULL);
			MemoryContextReset(move);
			if (result != PIECES_MOVED)
				break;
			t->part[top].nstream = 0;
			t->part[top].dv_hi = 0;
			sift_vacuum_delay_point();
			sift_f2_pace_pay();
		}
		if (moved > 0 || result != PIECES_NO_ROOM)
			return moved > 0;
		from = cut + (hw - cut + 1) / 2;
	}
	return false;
}

static bool
relocate_run(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, MemoryContext pass, bool skip_scope, bool keep_dead)
{
	SiftColMetaPageData meta;
	Tail		t;
	MemoryContext move, old;
	int			left = -1;
	uint64		budget = SIFT_TAIL_MOVE_BLOCKS;
	volatile bool pieces = false;
	volatile bool changed = false;
	volatile bool any_rewritten = false;

	(void) sift_fsm_reclaim(rel);
	if (sift_fsm_reusable_blocks(rel) == 0)
		return false;
	move = sift_mem_allocset_create(pass, "sift tail move");
	old = MemoryContextSwitchTo(move);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		meta = sift_col_meta_read(rel);
		MemoryContextSwitchTo(pass);
		t = sift_tail_collect(rel, &meta, slab_run_start(rel, meta.high_water));
		MemoryContextSwitchTo(move);
		while (!sift_maint_standby_blocks_tail() && !sift_maint_step_spent(sift_f2_step_budget()))
		{
			uint64		free_blocks = sift_fsm_reusable_blocks(rel);
			SiftTailPick pick;
			bool		moved;

			if (left < 0)
			{
				pieces = relocate_pieces(rel, &t, meta.high_water, free_blocks, skip_scope, move);
				if (pieces)
					break;
			}
			if (!sift_tail_pick(t.span, t.n, meta.high_water, free_blocks, SIFT_TAIL_SHRINK_MIN_BLOCKS, &pick))
				break;
			if (left < 0)
				left = Min(pick.run, SIFT_TAIL_MOVE_HOLDERS);
			if (skip_scope && is_scope(t.span[pick.top].kind) && free_blocks * 2 < meta.high_water)
				break;
			const SiftTailPart *part = &t.part[pick.top];
			const TailItem *it = &t.item[pick.top];

			if (t.span[pick.top].blocks > budget)
				break;
			if (part->nstream > 0 || part->dv_blocks > 0 || t.span[pick.top].kind == TAIL_SCOPE_CHUNK)
				moved = move_pieces(rel, t.span[pick.top].kind, it, part, part->nstream > 0 || part->dv_blocks > 0 ? 0 : HEADER_ONLY, &pick) == PIECES_MOVED;
			else
			{
				bool		rewritten = any_rewritten;

				moved = move_below(rel, store, &t.span[pick.top], it, &pick, horizon, hot_cut, keep_dead, &rewritten);
				any_rewritten = rewritten;
			}
			if (!moved)
				break;
			changed = true;
			budget -= t.span[pick.top].blocks;
			t.span[pick.top].hi = 0;
			t.part[pick.top].nstream = 0;
			t.part[pick.top].dv_hi = 0;
			MemoryContextReset(move);
			if (--left == 0)
				break;
			for (int i = 0; i < t.n; i++)
				meta.high_water = i == 0 ? t.span[i].hi : Max(meta.high_water, t.span[i].hi);
			sift_vacuum_delay_point();
			sift_f2_pace_pay();
		}
		if (any_rewritten && sift_f2_scoped(rel) && !sift_maint_standby_blocks_tail())
			(void) sift_f2_scope_request_refresh(rel);
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(move);
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	(void) sift_fsm_tail_shrink(rel, changed || pieces);
	return changed || pieces;
}

/* The parts whose header or extent list lies in the slabs that end the file are given new ones, which the commit puts in the lowest free pages of the slabs; the pages it replaced are reclaimed at once, so that the next commit finds them free */
static void
rehome_headers(Relation rel, const Tail *t)
{
	MemoryContext move = sift_mem_allocset_create(CurrentMemoryContext, "sift tail header move");
	MemoryContext old = MemoryContextSwitchTo(move);

	for (int i = 0; i < t->n; i++)
	{
		if (t->part[i].meta_hi == t->high_water &&
			move_pieces(rel, t->span[i].kind, &t->item[i], &t->part[i], HEADER_ONLY, NULL) == PIECES_MOVED)
			(void) sift_fsm_reclaim_exclusive(rel, true);
		MemoryContextReset(move);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(move);
}

static void
rehome_manifest(Relation rel, BlockNumber lo)
{
	SiftManifestRead mr = sift_manifest_pages_from(rel, lo);

	for (int i = 0; i < mr.n; i++)
	{
		(void) sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = mr.entries[i].part_id,.key_lo = mr.entries[i].key_lo,.relist = true});
		(void) sift_fsm_reclaim_exclusive(rel, true);
	}
	if (sift_manifest_scopedir_from(rel, lo))
	{
		uint8		first_key[SIFT_BOUND_BYTES] = {0};
		SiftPartitionEntry ent;

		sift_manifest_find_key(rel, first_key, &ent);
		(void) sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = ent.part_id,.key_lo = ent.key_lo,.relist_scopes = true});
		(void) sift_fsm_reclaim_exclusive(rel, true);
	}
}

#define SIFT_TAIL_RELOC_MIN_PCT		5
#define SIFT_TAIL_RELOC_MIN_BLOCKS	((uint64) 256 * 1024 * 1024 / BLCKSZ)

static bool
reclaimable_significant(Relation rel, const SiftColMetaPageData *meta)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	SiftFsmStats fs = sift_fsm_stats_fast(rel);
	uint64		reclaimable = sift_fsm_reusable_blocks(rel) + fs.quarantine_blocks + fs.struct_pending_blocks +
					(nblocks > meta->high_water ? nblocks - meta->high_water : 0);

	if (reclaimable == 0 || meta->high_water == 0)
		return false;
	return reclaimable >= SIFT_TAIL_RELOC_MIN_BLOCKS || reclaimable * 100 >= (uint64) meta->high_water * SIFT_TAIL_RELOC_MIN_PCT;
}

/*
 * The highest slab can hold the tail up directly or leave a hole pinned by metadata below the tail. Move the part headers, manifest and
 * allocator lists down. When the slab ends the file, free extents below it can also supply room for metadata and the reserve. The relation is held, so that no reader keeps the pages replaced.
 */
static void
rehome_run(Relation rel)
{
	SiftColMetaPageData meta;
	BlockNumber	top;
	Tail		t;

	if (sift_maint_standby_streams() || sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel))
		return;
	meta = sift_col_meta_read(rel);
	top = sift_fsm_slab_rehome_start(rel, meta.high_water);
	if (top == InvalidBlockNumber || !reclaimable_significant(rel, &meta))
		return;
	if (!ConditionalLockRelation(rel, AccessExclusiveLock))
	{
		if (sift_worker_paced())
			sift_pacer_note_lock_yield(RelationGetRelid(rel));
		return;
	}
	if (sift_maint_standby_streams() || sift_horizon_vacuum_reading(rel))
	{
		UnlockRelation(rel, AccessExclusiveLock);
		return;
	}
	PG_TRY();
	{
		sift_fsm_meta_pool_drain(rel);
		(void) sift_fsm_reclaim_exclusive(rel, true);
		meta = sift_col_meta_read(rel);
		top = sift_fsm_slab_rehome_start(rel, meta.high_water);
		if (top != InvalidBlockNumber && (sift_fsm_meta_used_from(rel, top) > 0 || sift_fsm_meta_short_below(rel, top, true) > 0) &&
			sift_fsm_slab_room_below(rel, top))
		{
			t = sift_tail_collect(rel, &meta, top);
			sift_fsm_meta_move_set(rel);
			rehome_headers(rel, &t);
			sift_compact_rehome_packed(rel, top);
			rehome_manifest(rel, top);
			(void) sift_fsm_rehome_lists(rel, top);
			sift_fsm_meta_move_set(NULL);
			(void) sift_fsm_tail_shrink(rel, false);
			(void) sift_fsm_tail_shrink(rel, false);
		}
	}
	PG_FINALLY();
	{
		sift_fsm_meta_move_set(NULL);
		UnlockRelation(rel, AccessExclusiveLock);
	}
	PG_END_TRY();
}

#define SIFT_TAIL_MAX_STALL_PASSES 128

/* Reclamation can make another move possible even when the high-water mark stays put. */
static bool
tail_pass(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, MemoryContext pass, uint32 *stall, bool skip_scope, bool keep_dead)
{
	BlockNumber high_water = sift_col_meta_read(rel).high_water;
	uint64		reusable = sift_fsm_reusable_blocks(rel);
	BlockNumber top = sift_fsm_slab_rehome_start(rel, high_water);
	uint32		pinned = top != InvalidBlockNumber ? sift_fsm_meta_used_from(rel, top) : 0;
	BlockNumber after;

	CHECK_FOR_INTERRUPTS();
	rehome_run(rel);
	MemoryContextReset(pass);
	bool pieces = relocate_run(rel, store, horizon, hot_cut, pass, skip_scope, keep_dead);
	after = sift_col_meta_read(rel).high_water;
	if (after < high_water)
	{
		*stall = 0;
		return true;
	}
	if (++(*stall) >= SIFT_TAIL_MAX_STALL_PASSES)
		return false;
	return pieces || sift_fsm_reusable_blocks(rel) > reusable || (pinned > 0 && sift_fsm_meta_used_from(rel, top) < pinned);
}

static void
tail_relocate(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead, bool repeat)
{
	SiftColMetaPageData meta;
	MemoryContext pass;
	MemoryContext old;
	uint32		stall = 0;

	keep_dead |= sift_worker_paced() && store->host->host_kind != SIFT_F2_HOST_INDEX && rel->rd_rel->relhasindex;
	/* The locks of the pass are WAL-logged for a standby, which takes a transaction id */
	if (sift_xid_unassignable() || sift_maint_standby_blocks_tail())
		return;
	(void) sift_fsm_tail_shrink(rel, false);
	meta = sift_col_meta_read(rel);
	if (sift_fsm_reusable_blocks(rel) == 0 && RelationGetNumberOfBlocks(rel) <= meta.high_water &&
		sift_fsm_slab_rehome_start(rel, meta.high_water) == InvalidBlockNumber)
		return;
	pass = sift_mem_allocset_create(CurrentMemoryContext, "sift tail relocate");
	old = MemoryContextSwitchTo(pass);
	uint64 budget = sift_f2_step_budget();
	uint64 done = 0;

	while (!sift_maint_step_spent(budget) && !sift_maint_standby_blocks_tail())
	{
		sift_maint_stage(SIFT_PHASE_RELOCATE, done++, 0);
		if (!tail_pass(rel, store, horizon, hot_cut, pass, &stall, skip_scope, keep_dead) || !repeat)
			break;
	}
	Size freed = MemoryContextMemAllocated(pass, true);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(pass);
	sift_mem_release_os(freed);
}

void
sift_f2_tail_relocate_ex(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead)
{
	tail_relocate(rel, store, horizon, hot_cut, skip_scope, keep_dead, true);
}

#ifdef SIFT_TESTING
void
sift_f2_tail_relocate_step(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut)
{
	tail_relocate(rel, store, horizon, hot_cut, false, false, false);
}
#endif

void
sift_f2_tail_relocate(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut)
{
	sift_f2_tail_relocate_ex(rel, store, horizon, hot_cut, false, false);
}
