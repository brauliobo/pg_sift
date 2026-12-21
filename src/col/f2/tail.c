/*
 * col/f2/tail.c - the part that holds the end of the file in place. A free run that ends at the high-water mark is cut off the file (sift_fsm_tail_shrink), but a live holder of blocks there
 * pins the mark above the space the ones below it left: a base part, a scope's summary, a projection part, or the pages of a projection directory. When that space is at least
 * SIFT_TAIL_RELOCATE_PCT of the file and the free extents hold the holder (f2_tail_plan.h), it is moved into free extents below it that sift_fsm_alloc_below reserves (a clean base part
 * by copying its stream, a projection part by copying its granules, a directory by rewriting its pages). The old blocks are released, and the free run that is left
 * at the end goes with the next cut. A pass starts with a cut, then surveys a bounded window of the partition directory. The next pass resumes at the key after that window.
 * The metadata slab that ends the file is a holder too: its pages in use are taken down into the slabs below before the next cut.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "storage/lmgr.h"

#include "core/shm/dsmreg.h"
#include "core/derived.h"
#include "col/f2/compact/compact.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/f2.h"
#include "core/f2/manifest/owners.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_int.h"
#include "col/f2/part/format.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/tempfile.h"
#include "core/f2/chain_io.h"
#include "core/f2/gate.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/progress.h"
#include "core/restrict.h"
#include "core/wal_conflict.h"
#include "core/worker.h"

/* A slab goes back to the file when no page of it is in use, so a holder with a page in the slabs that end the file holds the end of the file, whatever block of them its page is */
BlockNumber
sift_tail_slab_run_start(Relation rel, BlockNumber high_water)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, tail_slab_run_start_visits, count));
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

				(void) hot_cut;
				return sift_partition_compact_opts(rel, it->entry->part_id, it->entry->key_lo, &gen, 1, &store->spec, cut,
												   horizon, SIFT_COMPACT_TRY_JOIN, false, keep_dead, sift_f2s_bridge_needed(rel), &res);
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
		ErrorData  *edata = sift_error_take(old_cx);

		HOLD_INTERRUPTS();
		preferred_failed(rel);
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_part_release_preferred(rel);
	if (rewritten)
		*any_rewritten = true;
	return true;
}

/* The part as the manifest holds it now (NULL when it is gone), with the entry it is in */
static SiftPartDesc *
find_part(Relation rel, const TailItem *it, SiftPartitionEntry *entry, int *at)
{
	int			np;
	int			left = SIFT_TAIL_LIST_PAGES;
	SiftPartDesc *parts;

	if (!sift_manifest_find_entry(rel, it->entry->part_id, it->entry->key_lo, entry))
		return NULL;
	parts = sift_manifest_read_parts_bounded(rel, entry, &np, &left, NULL);
	if (parts == NULL)
		return NULL;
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
	SiftPartitionEntry entry;
	SiftPartDesc *parts,
				upd;
	SiftManifestEdit e;
	int			at;
	bool		matches;
	SiftExtent *freed = palloc_array(SiftExtent, mv->nfreed + dv->n);

	memcpy(freed, mv->freed, mv->nfreed * sizeof(*freed));
	if (dv->n > 0)
		memcpy(freed + mv->nfreed, dv->from, dv->n * sizeof(*freed));
	sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	PG_TRY();
	{
		parts = find_part(rel, it, &entry, &at);
		matches = parts != NULL && parts[at].header_blk == planned->header_blk && parts[at].dv_blk == planned->dv_blk &&
			parts[at].dv_gen == planned->dv_gen && (dv->n == 0 || same_dv_stamp(rel, planned->dv_blk, dv));
		if (matches)
		{
			upd = parts[at];
			upd.header_blk = mv->header_blk;
			if (dv->n > 0)
				upd.dv_blk = dv->to[0].start;
			e = (SiftManifestEdit) {.part_id = part_id,.key_lo = entry.key_lo,.update_parts = &upd,.expect_parts = &parts[at],.nupdate = 1,.release = freed,.nrelease = mv->nfreed + dv->n};
			sift_manifest_commit(rel, &e);
		}
	}
	PG_FINALLY();
	{
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	}
	PG_END_TRY();
	if (!matches)
	{
		sift_fsm_release(rel, mv->made, mv->nmade, InvalidFullTransactionId);
		sift_fsm_release(rel, dv->to, dv->n, InvalidFullTransactionId);
		return false;
	}
	sift_f2_invalidate_now(rel);
	sift_derived_request_for_base_part(rel, planned->level > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED, 0);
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
	SiftPartitionEntry entry;
	int			at,
				nto = 0;
	SiftPartDesc *parts = find_part(rel, it, &entry, &at),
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
			(entry.nparts + SIFT_PARTLIST_CAP - 1) / SIFT_PARTLIST_CAP + (extra + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP;

		if (!sift_fsm_move_meta_below(rel, below, pages))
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

		if (!sift_fsm_move_meta_below(rel, below, pages))
		{
			sift_fsm_release(rel, to, n, InvalidFullTransactionId);
			return PIECES_NO_ROOM;
		}
	}
	if (kind == TAIL_SCOPE_CHUNK && it->scope_ord == SIFT_SCOPE_LINEAGE_ORD)
	{
		if (!sift_transform_move_event(rel, it->scope_slot, it->gen, it->scope_header, cut, to, n))
			return PIECES_SKIPPED;
	}
	else if (kind == TAIL_SCOPE_CHUNK)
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
 * Copy pieces at or above cut below it without re-encoding; runs online under per-partition locks.
 * On error, mark orphan sweep for any blocks taken below cut.
 */
static PiecesMove
move_pieces(Relation rel, SiftTailKind kind, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole)
{
	PiecesMove volatile moved = PIECES_SKIPPED;
	Relation	prev = sift_fsm_meta_move_set(rel);

	PG_TRY();
	{
		if (is_scope(kind))
			moved = move_scope(rel, kind, it, part, cut, whole);
		else if (sift_part_lock_acquire(rel, it->entry->part_id, SIFT_PART_COMPACT, ExclusiveLock, true))
		{
			PG_TRY(part);
			{
				moved = move_pieces_locked(rel, it, cut, whole);
			}
			PG_FINALLY(part);
			{
				sift_part_lock_release(rel, it->entry->part_id, SIFT_PART_COMPACT, ExclusiveLock);
			}
			PG_END_TRY(part);
		}
	}
	PG_CATCH();
	{
		sift_fsm_meta_move_set(prev);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_fsm_meta_move_set(prev);
	return moved;
}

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

static BlockNumber
skip_packed(Tail *t, BlockNumber hw)
{
	BlockNumber next_hi = 0;
	bool		skipped_top = false;

	for (int i = 0; i < t->n; i++)
		if (t->item[i].packed)
		{
			skipped_top |= t->span[i].hi == hw;
			t->span[i].hi = 0;
		}
		else
			next_hi = Max(next_hi, t->span[i].hi);
	return skipped_top ? next_hi : hw;
}

static bool
relocate_run(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, MemoryContext pass, bool skip_scope, bool keep_dead, uint8 *key)
{
	SiftColMetaPageData meta;
	Tail		t;
	MemoryContext move, old;
	int			left = -1;
	uint64		budget = SIFT_TAIL_MOVE_BLOCKS;
	volatile bool pieces = false;
	volatile bool changed = false;
	volatile bool any_rewritten = false;

	move = sift_mem_allocset_create(pass, "sift tail move");
	old = MemoryContextSwitchTo(move);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		meta = sift_col_meta_read(rel);
		MemoryContextSwitchTo(pass);
		t = sift_tail_collect(rel, &meta, sift_tail_slab_run_start(rel, meta.high_water), key, NULL);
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
				if (!t.complete)
					meta.high_water = skip_packed(&t, meta.high_water);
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
		sift_tail_sample(t);
		MemoryContextReset(move);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(move);
}

#define SIFT_TAIL_RELOC_MIN_PCT		5
#define SIFT_TAIL_RELOC_MIN_BLOCKS	((uint64) 256 * 1024 * 1024 / BLCKSZ)

static bool
reclaimable_significant(Relation rel, const SiftColMetaPageData *meta, BlockNumber top)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	SiftFsmStats fs = sift_fsm_stats_fast(rel);
	uint64		reusable = sift_fsm_reusable_blocks(rel),
				reclaimable = reusable + fs.quarantine_blocks + fs.struct_pending_blocks +
					(nblocks > meta->high_water ? nblocks - meta->high_water : 0);
	uint32		used;

	if (top != InvalidBlockNumber && meta->high_water > top && (reusable > 0 || sift_fsm_meta_short_below(rel, top, false) == 0) &&
		meta->high_water - top > (used = sift_fsm_meta_used_from(rel, top)))
		reclaimable += Min((uint64) (meta->high_water - top - used), fs.meta_free);
	return reclaimable > 0 && meta->high_water > 0 &&
		(reclaimable >= SIFT_TAIL_RELOC_MIN_BLOCKS || reclaimable * 100 >= (uint64) meta->high_water * SIFT_TAIL_RELOC_MIN_PCT);
}

SiftRehomeStats sift_rehome_stats;

typedef struct Rehome
{
	RelFileLocator locator;
	BlockNumber hw, top, cut;
	uint64		version;
	TailResume resume;
	uint64		owner_cursor;
	bool		owners;
	bool		finish;
	bool		deferred;
} Rehome;

static bool
rehome_begin(Relation rel, Rehome *h, const SiftColMetaPageData *meta)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, rehome_begin_visits, count));
	SiftRehomeStats *s = &sift_rehome_stats;
	uint32		shortage;

	h->top = sift_fsm_slab_rehome_start(rel, meta->high_water);
	if (h->top == InvalidBlockNumber)
		return false;
	h->hw = meta->high_water;
	h->locator = rel->rd_locator;
	h->cut = sift_fsm_rehome_cut(rel, h->top, h->hw);
	shortage = sift_fsm_meta_short_below(rel, h->cut, true);
	if (!shortage && !sift_fsm_meta_used_from(rel, h->cut))
		return false;
	while (!sift_fsm_slab_room_below(rel, h->cut))
	{
		uint32		left = sift_fsm_meta_short_below(rel, h->cut, true);

		if (left >= shortage)
		{
			s->reason = "room";
			return false;
		}
		shortage = left;
	}
	if (!s->windows)
	{
		s->before = h->hw;
		s->cut = h->cut;
		s->used = sift_fsm_meta_used_from(rel, h->cut);
		s->reusable = sift_fsm_reusable_blocks(rel);
	}
	return true;
}

static bool
rehome_window(Relation rel, Rehome *h)
{
	SiftRehomeStats *s = &sift_rehome_stats;
	TailResume *r = &h->resume;
	SiftColMetaPageData meta;
	Tail		t;
	uint64		holders = 0;

	if (sift_maint_standby_blocks_tail() || sift_horizon_vacuum_reading(rel))
	{
		s->reason = "reader";
		h->deferred = h->hw != 0;
		return false;
	}
	sift_fsm_meta_pool_drain(rel);
	(void) sift_fsm_reclaim_exclusive(rel, true);
	meta = sift_col_meta_read(rel);
	if (!h->hw)
	{
		if (!rehome_begin(rel, h, &meta))
			return false;
	}
	else if (!RelFileLocatorEquals(rel->rd_locator, h->locator) || meta.high_water != h->hw ||
			 meta.manifest_version != h->version || !sift_fsm_rehome_ready(rel, h->top, h->cut))
	{
		s->changes++;
		h->deferred = true;
		s->reason = "changed";
		return false;
	}
	sift_fsm_meta_move_set(rel);
	if (h->finish)
	{
		if (sift_fsm_meta_used_from(rel, h->cut))
			s->moved += sift_fsm_rehome_lists(rel, h->cut);
		sift_fsm_meta_move_set(NULL);
		if (sift_fsm_meta_used_from(rel, h->cut))
		{
			s->reason = "pinned";
			return false;
		}
		(void) sift_fsm_tail_shrink(rel, false);
		(void) sift_fsm_tail_shrink(rel, false);
		s->after = sift_col_meta_read(rel).high_water;
		s->reason = "complete";
		return false;
	}
	if (h->owners)
	{
		int			moved;

		h->finish = sift_manifest_rehome_owners(rel, h->cut, &h->owner_cursor, &moved);
		s->moved += moved;
		if (moved)
			(void) sift_fsm_reclaim_exclusive(rel, true);
	}
	else
	{
		t = sift_tail_collect(rel, &meta, h->cut, r->key, r);
		s->key_advances += t.nlists - (r->offset != 0 && t.nlists > 0);
		s->offset_advances += r->offset != 0;
		if (r->checkpoint.part_id)
		{
			h->version = meta.manifest_version;
			return true;
		}
		if (r->incomplete)
		{
			h->deferred = true;
			s->reason = "list";
			return false;
		}
		uint32		before = sift_fsm_meta_used_from(rel, h->cut);
		uint32		after;

		holders = t.n;
		if (!sift_tail_rehome_manifest(rel, h->cut, &t))
		{
			h->deferred = true;
			s->reason = "changed";
			s->changes++;
			return false;
		}
		rehome_headers(rel, &t);
		sift_compact_rehome_packed(rel, h->cut, &t);
		after = sift_fsm_meta_used_from(rel, h->cut);
		if (after < before)
			s->moved += before - after;
		h->owners = r->directory_done && r->scope == meta.nscopes;
	}
	h->version = sift_col_meta_read(rel).manifest_version;
	s->holders += holders;
	s->peak_holders = Max(s->peak_holders, holders);
	s->windows++;
	s->advances += !h->finish;
	return true;
}

static bool
rehome_run(Relation rel, bool *lock_skipped)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, rehome_run_visits, count));
	SiftRehomeStats *s = &sift_rehome_stats;
	Rehome		h = {0};
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	MemoryContext pass = CurrentMemoryContext;
	MemoryContext window;
	bool		more;
	BufferUsage io = pgBufferUsage;
	uint64		wal = pgWalUsage.wal_bytes;

	if (sift_maint_standby_blocks_tail() || sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel))
	{
		s->reason = "reader";
		return true;
	}
	BlockNumber top = sift_fsm_slab_rehome_start(rel, meta.high_water);
	if (top == InvalidBlockNumber || !reclaimable_significant(rel, &meta, top))
		return true;
	h.resume.budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1), (Size) 2 << 20);
	h.resume.limit = Min(SIFT_TAIL_MOVE_HOLDERS, h.resume.budget / (64 * 1024));
	window = sift_mem_allocset_create(pass, "sift tail rehome window");
	do
	{
		uint64		pages = sift_owner_stats.list_pages;
		uint64		writes = sift_xlog_pages_written;
		uint64		prior = s->holders;
		uint64		owner_writes = sift_owner_stats.writes;
		Size		bytes;
		SiftTailShrinkResult lock;

		CHECK_FOR_INTERRUPTS();
		s->requests++;
		lock = sift_fsm_tail_lock(rel, false);

		if (lock.lock_skipped || lock.standby_skipped)
		{
			if (lock.lock_skipped && sift_worker_paced())
				sift_pacer_note_lock_yield(RelationGetRelid(rel));
			if (lock.lock_skipped && lock_skipped != NULL)
				*lock_skipped = true;
			h.deferred = lock.lock_skipped || h.hw != 0;
			s->reason = lock.standby_skipped ? "reader" : "busy";
			break;
		}
		MemoryContextSwitchTo(window);
		PG_TRY();
		{
			more = rehome_window(rel, &h);
		}
		PG_FINALLY();
		{
			sift_fsm_meta_move_set(NULL);
			UnlockRelation(rel, AccessExclusiveLock);
			MemoryContextSwitchTo(pass);
		}
		PG_END_TRY();
		pages = sift_owner_stats.list_pages - pages;
		bytes = Max(h.resume.peak, MemoryContextMemAllocated(window, false));
		if (sift_owner_stats.writes != owner_writes)
			bytes += sift_owner_stats.peak;
		s->pages += pages;
		s->peak_pages = Max(s->peak_pages, pages);
		s->peak_bytes = Max(s->peak_bytes, bytes);
		s->peak_writes = Max(s->peak_writes, sift_xlog_pages_written - writes);
		MemoryContextReset(window);
		if (more && h.resume.checkpoint.part_id)
		{
			SiftPartitionEntry *e = &h.resume.checkpoint;

			pages = sift_owner_stats.list_pages;
			MemoryContextSwitchTo(window);
			more = sift_tail_relist(rel, e, h.version);
			MemoryContextSwitchTo(pass);
			s->checkpoints++;
			s->checkpoint_pages += sift_owner_stats.list_pages - pages;
			MemoryContextReset(window);
			h.resume.prepared = e->part_id;
			e->part_id = 0;
			h.version++;
			if (!more)
			{
				h.deferred = true;
				s->reason = "changed";
				s->changes++;
			}
			continue;
		}
		sift_maint_stage(SIFT_PHASE_RELOCATE, s->holders, 0);
		sift_progress_step(s->holders - prior, (sift_xlog_pages_written - writes) * BLCKSZ);
		if (more && s->windows == 1)
			SIFT_F2_GATE(SIFT_F2_GATE_REHOME_WINDOW);
		if (more && h.finish)
			SIFT_F2_GATE(SIFT_F2_GATE_REHOME_FINISH);
	} while (more);
	s->hits += pgBufferUsage.shared_blks_hit - io.shared_blks_hit;
	s->reads += pgBufferUsage.shared_blks_read - io.shared_blks_read;
	s->dirtied += pgBufferUsage.shared_blks_dirtied - io.shared_blks_dirtied;
	s->written += pgBufferUsage.shared_blks_written - io.shared_blks_written;
	s->wal += pgWalUsage.wal_bytes - wal;
	s->temp_read += pgBufferUsage.temp_blks_read - io.temp_blks_read;
	s->temp_written += pgBufferUsage.temp_blks_written - io.temp_blks_written;
	return !h.deferred;
}

/* One window of the directory from key, which it advances; whether it moved something */
static bool
relocate_window(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead, uint8 *key, bool *deferred, bool *lock_skipped)
{
	SiftColMetaPageData meta;
	MemoryContext pass;
	MemoryContext old;
	uint64		reusable;
	BlockNumber	top;
	uint32		pinned;
	Size		freed;

	keep_dead |= sift_worker_paced() && store->host->host_kind != SIFT_F2_HOST_INDEX && rel->rd_rel->relhasindex;
	if (sift_xid_unassignable() || sift_maint_standby_blocks_tail())
	{
		memset(key, 0, SIFT_BOUND_BYTES);
		return false;
	}
	(void) sift_fsm_tail_shrink(rel, false);
	meta = sift_col_meta_read(rel);
	reusable = sift_fsm_reusable_blocks(rel);
	top = sift_fsm_slab_rehome_start(rel, meta.high_water);
	if (reusable == 0 && RelationGetNumberOfBlocks(rel) <= meta.high_water && top == InvalidBlockNumber)
	{
		memset(key, 0, SIFT_BOUND_BYTES);
		return false;
	}
	pinned = top != InvalidBlockNumber ? sift_fsm_meta_used_from(rel, top) : 0;
	pass = sift_mem_allocset_create(CurrentMemoryContext, "sift tail relocate");
	old = MemoryContextSwitchTo(pass);
	*deferred = !rehome_run(rel, lock_skipped);
	if (*deferred)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(pass);
		memset(key, 0, SIFT_BOUND_BYTES);
		return false;
	}
	MemoryContextReset(pass);
	(void) sift_fsm_reclaim(rel);
	if (sift_fsm_reusable_blocks(rel) != 0)
		(void) relocate_run(rel, store, horizon, hot_cut, pass, skip_scope, keep_dead, key);
	else
		memset(key, 0, SIFT_BOUND_BYTES);
	freed = MemoryContextMemAllocated(pass, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(pass);
	sift_mem_release_os(freed);
	return sift_col_meta_read(rel).high_water < meta.high_water ||
		sift_fsm_reusable_blocks(rel) > reusable || (pinned > 0 && sift_fsm_meta_used_from(rel, top) < pinned);
}

/*
 * Windows from the cursor. A cycle walks every window once; another follows while a cycle moves something, until SIFT_TAIL_MAX_STALL_SWEEPS cycles in a row leave the high-water mark.
 * A maintenance step goes on while its budget lasts and stops after SIFT_TAIL_STEP_IDLE_WINDOWS windows in a row that moved nothing, the cursor where the next step resumes.
 */
static bool
relocate_cycles(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead, SiftTailCursor *c, bool *lock_skipped)
{
	const bool	step = sift_maint_step_active();

	for (int idle = 0; !sift_maint_step_spent(sift_f2_step_budget()) && (!step || idle < SIFT_TAIL_STEP_IDLE_WINDOWS);)
	{
		bool		moved;
		bool		deferred = false;

		CHECK_FOR_INTERRUPTS();
		if (c->key[0] == 0)
			c->cycle_hw = sift_col_meta_read(rel).high_water;
		moved = relocate_window(rel, store, horizon, hot_cut, skip_scope, keep_dead, c->key, &deferred, lock_skipped);
		if (deferred)
		{
			*c = (SiftTailCursor) {0};
			return true;
		}
		c->progress |= moved;
		idle = moved ? 0 : idle + 1;
		if (c->key[0] != 0)
			continue;
		c->stalls = sift_col_meta_read(rel).high_water < c->cycle_hw ? 0 : c->stalls + 1;
		if (!c->progress || c->stalls >= SIFT_TAIL_MAX_STALL_SWEEPS)
		{
			*c = (SiftTailCursor) {0};
			return false;
		}
		c->progress = false;
	}
	return true;
}

/* A maintenance step resumes the cursor of the relation that the steps of every backend share, a foreground pass runs its cycles to the end; whether cycles are left */
bool
sift_f2_tail_relocate_ex(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead, bool *lock_skipped)
{
	SiftTailCursor c = {0};
	bool		more;

	if (lock_skipped != NULL)
		*lock_skipped = false;
	sift_rehome_stats = (SiftRehomeStats) {.reason = "idle"};
	if (!sift_maint_step_active())
		return relocate_cycles(rel, store, horizon, hot_cut, skip_scope, keep_dead, &c, lock_skipped);
	c = sift_maint_tail_cursor(RelationGetRelid(rel));
	more = relocate_cycles(rel, store, horizon, hot_cut, skip_scope, keep_dead, &c, lock_skipped);
	sift_maint_tail_cursor_set(RelationGetRelid(rel), &c);
	return more;
}

void
sift_f2_tail_relocate(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut)
{
	(void) sift_f2_tail_relocate_ex(rel, store, horizon, hot_cut, false, false, NULL);
}
