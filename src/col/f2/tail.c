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
#include "col/f2/proj/proj.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_plan.h"
#include "col/f2/part/format.h"
#include "core/compat.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "core/worker.h"

typedef struct TailItem
{
	const SiftPartitionEntry *entry;	/* TAIL_PART */
	uint64		gen;			/* TAIL_PART, TAIL_PROJ_PART */
	int			scope_ord;		/* TAIL_SCOPE */
	uint16		proj_id;		/* TAIL_PROJ_PART, TAIL_PROJ_DIR */
	BlockNumber proj_header;	/* TAIL_PROJ_PART */
	uint32		proj_dir_pages;
	uint32		inline_extents;
} TailItem;

/* The holders found: the spans and the items are kept in cx; what one holder is read with (its opened part, its extents) lives in scan until the next holder, so that the parts of the relation are not open together */
typedef struct Tail
{
	MemoryContext cx;
	MemoryContext scan;
	BlockNumber high_water;
	BlockNumber slab_lo;		/* the first block of the metadata slabs that end the file, high_water when none does */
	bool		slab_pins;		/* slabs end the file and their pages in use do not fit in the free pages of the slabs below */
	SiftTailSpan *span;
	TailItem   *item;
	SiftTailPart *part;			/* of each holder: what a move of the pieces of its stream needs */
	int			n;
	int			cap;
} Tail;

/* A slab goes back to the file when no page of it is in use, so a holder with a page in the slabs that end the file holds the end of the file, whatever block of them its page is */
static BlockNumber
slab_run_start(Relation rel, BlockNumber high_water)
{
	BlockNumber lo = high_water;

	while (lo > 0 && sift_fsm_is_meta_block(rel, lo - 1))
		lo--;
	return lo;
}

/* The end of the blocks [start, start + nblocks) as the file is held by them: those of the slabs that end the file hold all of it */
static BlockNumber
holder_hi(const Tail *t, BlockNumber start, uint32 nblocks)
{
	return start >= t->slab_lo ? t->high_water : start + nblocks;
}

static void
tail_add(Relation rel, Tail *t, SiftTailKind kind, TailItem it, const SiftExtent *ext, int n, uint64 reserve, SiftTailPart part)
{
	SiftTailSpan s = {.kind = kind,.lo = PG_UINT32_MAX};

	for (int i = 0; i < n; i++)
	{
		s.lo = Min(s.lo, ext[i].start);
		s.hi = Max(s.hi, holder_hi(t, ext[i].start, ext[i].nblocks));
		if (!sift_fsm_is_meta_block(rel, ext[i].start))
			s.blocks += ext[i].nblocks;
	}
	s.blocks = Max(s.blocks, reserve);
	if (t->n == t->cap)
	{
		t->cap = Max(64, t->cap * 2);
		t->span = t->n == 0 ? MemoryContextAlloc(t->cx, t->cap * sizeof(SiftTailSpan)) : repalloc(t->span, t->cap * sizeof(SiftTailSpan));
		t->item = t->n == 0 ? MemoryContextAlloc(t->cx, t->cap * sizeof(TailItem)) : repalloc(t->item, t->cap * sizeof(TailItem));
		t->part = t->n == 0 ? MemoryContextAlloc(t->cx, t->cap * sizeof(SiftTailPart)) : repalloc(t->part, t->cap * sizeof(SiftTailPart));
	}
	if (part.nstream > 0)
		part.stream = memcpy(MemoryContextAlloc(t->cx, part.nstream * sizeof(SiftExtent)), part.stream, part.nstream * sizeof(SiftExtent));
	t->span[t->n] = s;
	t->part[t->n] = part;
	t->item[t->n++] = it;
	MemoryContextReset(t->scan);
}

/* A part with a stream of its own in blocks can have the pieces of it moved: where its header and extent list lie, and its deletion vector, hold the file at the end they reach. A part with no stream (all of it in its header) has a header to move and no pieces */
static SiftTailPart
movable_part(const Tail *t, const SiftPart *p, const SiftPartDesc *d)
{
	SiftTailPart m = {0};

	if (p == NULL || p->is_packed)
		return m;
	m.stream = p->extents;
	m.nstream = (int) p->hdr.total_extents;
	m.meta_hi = holder_hi(t, p->header_blk, 1);
	for (int i = 0; i < p->nextlist_pages; i++)
		m.meta_hi = Max(m.meta_hi, holder_hi(t, p->extlist_pages[i], 1));
	m.dv_hi = d->dv_blk == InvalidBlockNumber ? 0 : holder_hi(t, d->dv_blk, d->dv_nblocks);
	return m;
}

static void
add_part(Relation rel, Tail *t, const SiftPartitionEntry *e, const SiftPartDesc *d)
{
	MemoryContext old = MemoryContextSwitchTo(t->scan);
	bool		remote = (d->ext_flags & SIFT_PART_EXT_REMOTE) != 0;
	int			n = 0;
	SiftPart   *p = remote ? NULL : sift_part_open_desc(rel, d, (uint32) e->part_id);
	SiftExtent *ext = remote ? palloc(sizeof(SiftExtent)) : sift_part_blocks(p, &n);
	SiftTailPart m = movable_part(t, p, d);

	if (d->dv_blk != InvalidBlockNumber)
	{
		ext = repalloc(ext, (n + 1) * sizeof(SiftExtent));
		ext[n++] = (SiftExtent) {d->dv_blk, d->dv_nblocks};
	}
	MemoryContextSwitchTo(old);
	tail_add(rel, t, TAIL_PART, (TailItem) {.entry = e,.gen = d->part_gen}, ext, n, 0, m);
}

static void
add_dir(Relation rel, Tail *t, uint16 proj_id, const BlockNumber *blk, int n, int nref_blocks)
{
	SiftExtent *ext = palloc(Max(n, 1) * sizeof(SiftExtent));

	for (int i = 0; i < n; i++)
		ext[i] = (SiftExtent) {blk[i], 1};
	tail_add(rel, t, TAIL_PROJ_DIR, (TailItem) {.proj_id = proj_id}, ext, n, (uint64) n + nref_blocks, (SiftTailPart) {0});
}

/* The parts of every projection and the pages of its directory; the pages of the refs are one holder, owned by the first projection whose rewrite carries them */
static void
add_projections(Relation rel, Tail *t, const SiftColMetaPageData *meta)
{
	int			nrefs,
				nref_blocks;
	SiftManifestProjRef *refs = sift_manifest_read_projs(rel, meta, &nrefs);
	BlockNumber *ref_blocks = sift_proj_ref_dir_blocks(rel, meta, &nref_blocks);

	if (nrefs > 0)
		add_dir(rel, t, refs[0].proj_id, ref_blocks, nref_blocks, 0);
	for (int i = 0; i < nrefs; i++)
	{
		SiftProjParts parts = sift_manifest_read_proj_parts(rel, &refs[i]);
		int			nb;
		int			link_pages = (refs[i].nlinks + SIFT_PROJDIR_LINK_CAP - 1) / SIFT_PROJDIR_LINK_CAP;
		BlockNumber *blk = sift_proj_one_dir_blocks(rel, &refs[i], &nb);

		for (int k = 0; k < parts.nparts; k++)
		{
			int			n;
			MemoryContext old = MemoryContextSwitchTo(t->scan);
			const SiftPartDesc *d = &parts.parts[k];
			SiftPart   *part = sift_part_open_desc(rel, d, SIFT_PROJ_PART_ID);
			SiftExtent *ext = sift_part_blocks(part, &n);
			TailItem	item = {.proj_id = refs[i].proj_id,.gen = d->part_gen,.proj_header = d->header_blk,.proj_dir_pages = nb + nref_blocks - link_pages,
				.inline_extents = (SIFT_PAGE_PAYLOAD - part->hdr.extents_off - part->hdr.inline_meta_len) / sizeof(SiftExtent)};

			MemoryContextSwitchTo(old);
			tail_add(rel, t, TAIL_PROJ_PART, item, ext, n, 0, movable_part(t, part, d));
		}
		add_dir(rel, t, refs[i].proj_id, blk, nb, nref_blocks);
	}
}

static void
add_scopes(Relation rel, Tail *t, const SiftColMetaPageData *meta)
{
	int			nrefs;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, meta, &nrefs);

	for (int i = 0; i < nrefs; i++)
	{
		if (!(refs[i].flags & SIFT_SCOPEREF_ACTIVE) || refs[i].header_blk == InvalidBlockNumber)
			continue;
		{
			int			n;
			MemoryContext old = MemoryContextSwitchTo(t->scan);
			SiftPart   *part = sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0);
			SiftExtent *ext = sift_part_blocks(part, &n);
			SiftPartDesc d = {.dv_blk = InvalidBlockNumber};
			TailItem	item = {.scope_ord = refs[i].scope_ord,.gen = refs[i].meta_gen,.proj_header = refs[i].header_blk,
				.inline_extents = (SIFT_PAGE_PAYLOAD - part->hdr.extents_off - part->hdr.inline_meta_len) / sizeof(SiftExtent)};

			MemoryContextSwitchTo(old);
			tail_add(rel, t, TAIL_SCOPE, item, ext, n, 0, movable_part(t, part, &d));
		}
	}
	if (refs != NULL)
		pfree(refs);
}

static Tail
collect(Relation rel, const SiftColMetaPageData *meta, BlockNumber slab_lo)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	Tail		t = {.cx = CurrentMemoryContext,.scan = sift_mem_allocset_create(CurrentMemoryContext, "sift tail holder"),
		.high_water = meta->high_water,.slab_lo = slab_lo};

	t.slab_pins = t.slab_lo < t.high_water && sift_fsm_meta_short_below(rel, t.slab_lo, false) > 0;

	for (int i = 0; i < mr.n; i++)
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		for (int p = 0; p < np; p++)
			add_part(rel, &t, &mr.entries[i], &parts[p]);
		pfree(parts);
	}
	if (meta->nscopes > 0)
		add_scopes(rel, &t, meta);
	if (meta->nprojs > 0)
		add_projections(rel, &t, meta);
	MemoryContextDelete(t.scan);
	return t;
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
				const bool	scoped = sift_f2_scoped(rel);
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
		case TAIL_SCOPE:
			sift_f2_scope_move(rel, it->scope_ord);
			break;
		case TAIL_PROJ_PART:
			(void) sift_proj_move_part(rel, it->proj_id, it->gen);
			break;
		case TAIL_PROJ_DIR:
			(void) sift_proj_move_dir(rel, it->proj_id);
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

/* The new header takes the place of the old in the descriptor of the part, unless the part was compacted, dropped or given a new deletion vector since the move was planned: then the blocks written go back */
static bool
publish_move(Relation rel, const TailItem *it, const SiftPartDesc *planned, const SiftPartMove *mv)
{
	uint64		part_id = it->entry->part_id;
	SiftManifestRead mr;
	SiftPartDesc *parts,
				upd;
	SiftManifestEdit e;
	int			at;

	LockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	parts = find_part(rel, it, &mr, &at);
	if (parts == NULL || parts[at].header_blk != planned->header_blk || parts[at].dv_blk != planned->dv_blk || parts[at].dv_gen != planned->dv_gen)
	{
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		sift_fsm_release(rel, mv->made, mv->nmade, InvalidFullTransactionId);
		return false;
	}
	upd = parts[at];
	upd.header_blk = mv->header_blk;
	e = (SiftManifestEdit) {.part_id = part_id,.key_lo = mr.entries[0].key_lo,.update_parts = &upd,.expect_parts = &parts[at],.nupdate = 1,.release = mv->freed,.nrelease = mv->nfreed};
	sift_manifest_commit(rel, &e);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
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
	uint64		want;

	if (parts == NULL || (parts[at].flags & SIFT_PART_FLAG_PACKED_SLOT) || (parts[at].ext_flags & SIFT_PART_EXT_REMOTE) ||
		(whole != NULL && parts[at].dv_blk != InvalidBlockNumber))
		return PIECES_SKIPPED;
	planned = parts[at];
	part = sift_part_open_desc(rel, &planned, (uint32) it->entry->part_id);
	want = sift_tail_blocks_from(part->extents, part->hdr.total_extents, cut);
	if (want == 0 && cut != HEADER_ONLY)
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
	}
	mv = sift_part_move_tail(rel, part, cut, to, nto);
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "tail_move") != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the pieces were written below the cut and their move failed (tail_move)")));	/* check-errors: allow */
#endif
	return publish_move(rel, it, &planned, &mv) ? PIECES_MOVED : PIECES_SKIPPED;
}

static PiecesMove
move_projection(Relation rel, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole)
{
	const uint64 want = sift_tail_blocks_from(part->stream, part->nstream, cut);
	const int	max = (int) Min(want, (uint64) SIFT_TAIL_MAX_PIECES);
	SiftExtent *to = want > 0 ? palloc(max * sizeof(SiftExtent)) : NULL;
	int			n = want > 0 ? alloc_pieces(rel, want, cut, whole, to, max) : 0;

	if (n == 0 && cut != HEADER_ONLY)
		return want > 0 ? PIECES_NO_ROOM : PIECES_SKIPPED;
	if (cut != HEADER_ONLY)
	{
		BlockNumber below = whole != NULL ? whole->below_cut : cut;
		uint32		extents = 2 * part->nstream + n;
		uint32		extra = extents > it->inline_extents ? extents - it->inline_extents : 0;
		uint32		pages = 1 + it->proj_dir_pages + (extra + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP;

		if (!sift_fsm_move_meta_below(rel, below, pages))
		{
			sift_fsm_release(rel, to, n, InvalidFullTransactionId);
			return PIECES_NO_ROOM;
		}
	}
	return sift_proj_move_tail(rel, it->proj_id, it->gen, it->proj_header, cut, to, n) ? PIECES_MOVED : PIECES_SKIPPED;
}

static PiecesMove
move_scope(Relation rel, const TailItem *it, const SiftTailPart *part, BlockNumber cut, const SiftTailPick *whole)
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
	if (!sift_f2_scope_move_tail(rel, it->scope_ord, it->gen, it->proj_header, cut, to, n))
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

	if (kind == TAIL_PROJ_PART)
		return move_projection(rel, it, part, cut, whole);
	if (kind == TAIL_SCOPE)
		return move_scope(rel, it, part, cut, whole);
	part_id = it->entry->part_id;
	if (!ConditionalLockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock))
		return PIECES_SKIPPED;
	moved = move_pieces_locked(rel, it, cut, whole);
	UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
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

/* The highest holder that has stream at or above the cut; -1 when none has */
static int
top_above(const Tail *t, BlockNumber cut)
{
	int			top = -1;
	BlockNumber hi = cut;

	for (int i = 0; i < t->n; i++)
		if (t->part[i].nstream > 0 && sift_tail_stream_hi(&t->part[i]) > hi)
		{
			top = i;
			hi = sift_tail_stream_hi(&t->part[i]);
		}
	return top;
}

/* One holder's pieces moved to where the file can end at the lowest cut that the free space takes; a cut it is too scattered for is raised until the file would gain no more than it must */
static bool
relocate_pieces(Relation rel, const Tail *t, BlockNumber hw, uint64 free_blocks, bool skip_scope)
{
	BlockNumber cut,
				from = hw - Min(free_blocks, hw);
	const BlockNumber min_gap = Min(SIFT_TAIL_SHRINK_MIN_BLOCKS, free_blocks);

	while (sift_tail_pick_cut(t->span, t->part, t->n, hw, t->slab_pins, free_blocks, min_gap, from, &cut))
	{
		int			top = top_above(t, cut);
		PiecesMove	moved = (top < 0 || (skip_scope && t->span[top].kind == TAIL_SCOPE && free_blocks * 2 < hw)) ?
			PIECES_SKIPPED : move_pieces(rel, t->span[top].kind, &t->item[top], &t->part[top], cut, NULL);

		if (moved != PIECES_NO_ROOM)
			return moved == PIECES_MOVED;
		from = cut + (hw - cut + 1) / 2;
	}
	return false;
}

static void
refresh_scopes_below(Relation rel, const Tail *t, BlockNumber high_water)
{
	uint64		scope_blocks = 0;
	SiftExtent *ext = NULL;
	int			n = 0;
	MemoryContext old_cx;

	for (int i = 0; i < t->n; i++)
		if (t->span[i].kind == TAIL_SCOPE)
			scope_blocks += t->span[i].blocks;
	if (scope_blocks > 0)
	{
		int			max = (int) (scope_blocks / SIFT_FSM_MAX_EXTENT + SIFT_FSM_NCLASSES + 1);

		ext = palloc(max * sizeof(SiftExtent));
		n = sift_fsm_alloc_below(rel, scope_blocks, high_water, false, ext, max);
	}
	old_cx = CurrentMemoryContext;
	PG_TRY();
	{
		if (n > 0)
			sift_part_prefer_extents(rel, ext, n);
		(void) sift_f2_scope_refresh(rel);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		sift_f2s_bridge_clear_rel(rel);
		if (n > 0)
			preferred_failed(rel);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (n > 0)
		sift_part_release_preferred(rel);
	sift_f2s_bridge_clear_rel(rel);
	if (ext != NULL)
		pfree(ext);
}

static bool
relocate_run(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, MemoryContext pass, bool skip_scope, bool keep_dead)
{
	SiftColMetaPageData meta;
	Tail		t;
	MemoryContext move = sift_mem_allocset_create(pass, "sift tail move");
	MemoryContext old = MemoryContextSwitchTo(move);
	int			left = -1;
	volatile bool pieces = false;
	volatile bool changed = false;
	volatile bool any_rewritten = false;

	(void) sift_fsm_reclaim(rel);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		meta = sift_col_meta_read(rel);
		MemoryContextSwitchTo(pass);
		t = collect(rel, &meta, slab_run_start(rel, meta.high_water));
		MemoryContextSwitchTo(move);
		for (;;)
		{
			uint64		free_blocks = sift_fsm_reusable_blocks(rel);
			SiftTailPick pick;
			bool		moved;

			if (left < 0 && (pieces = relocate_pieces(rel, &t, meta.high_water, free_blocks, skip_scope)))
				break;
			if (!sift_tail_pick(t.span, t.n, meta.high_water, free_blocks, SIFT_TAIL_SHRINK_MIN_BLOCKS, &pick))
				break;
			if (left < 0)
				left = pick.run;
			if (skip_scope && t.span[pick.top].kind == TAIL_SCOPE && free_blocks * 2 < meta.high_water)
				break;
			const SiftTailPart *part = &t.part[pick.top];
			const TailItem *it = &t.item[pick.top];

			if (part->nstream > 0 && part->dv_hi == 0)
				moved = move_pieces(rel, t.span[pick.top].kind, it, part, 0, &pick) == PIECES_MOVED;
			else
			{
				bool		rewritten = any_rewritten;

				moved = move_below(rel, store, &t.span[pick.top], it, &pick, horizon, hot_cut, keep_dead, &rewritten);
				any_rewritten = rewritten;
			}
			if (!moved)
				break;
			changed = true;
			t.span[pick.top].hi = 0;
			t.part[pick.top].nstream = 0;
			MemoryContextReset(move);
			if (--left == 0)
				break;
			for (int i = 0; i < t.n; i++)
				meta.high_water = i == 0 ? t.span[i].hi : Max(meta.high_water, t.span[i].hi);
			sift_vacuum_delay_point();
			sift_f2_pace_pay();
		}
		if (any_rewritten)
			refresh_scopes_below(rel, &t, meta.high_water);
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(move);
		if (any_rewritten)
			sift_f2s_bridge_clear_rel(rel);
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	(void) sift_fsm_tail_shrink(rel, changed || pieces);
	return pieces;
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
			(void) sift_fsm_reclaim_exclusive(rel);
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
		(void) sift_fsm_reclaim_exclusive(rel);
	}
	if (sift_manifest_scopedir_from(rel, lo))
	{
		uint8		first_key[SIFT_BOUND_BYTES] = {0};
		SiftPartitionEntry ent;

		sift_manifest_find_key(rel, first_key, &ent);
		(void) sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = ent.part_id,.key_lo = ent.key_lo,.relist_scopes = true});
		(void) sift_fsm_reclaim_exclusive(rel);
	}
}

#define SIFT_TAIL_RELOC_MIN_PCT		5
#define SIFT_TAIL_RELOC_MIN_BLOCKS	((uint64) 256 * 1024 * 1024 / BLCKSZ)

static bool
reclaimable_significant(Relation rel, const SiftColMetaPageData *meta)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	uint64		reclaimable = sift_fsm_reusable_blocks(rel) + sift_fsm_stats_fast(rel).quarantine_blocks + (nblocks > meta->high_water ? nblocks - meta->high_water : 0);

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

	if (sift_maint_standby_streams() || sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel) ||
		(sift_worker_paced() && sift_pacer_running_backends(MyDatabaseId) > 0))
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
	if (sift_horizon_vacuum_reading(rel))
	{
		UnlockRelation(rel, AccessExclusiveLock);
		return;
	}
	PG_TRY();
	{
		sift_fsm_meta_pool_drain(rel);
		(void) sift_fsm_reclaim_exclusive(rel);
		meta = sift_col_meta_read(rel);
		top = sift_fsm_slab_rehome_start(rel, meta.high_water);
		if (top != InvalidBlockNumber && (sift_fsm_meta_used_from(rel, top) > 0 || sift_fsm_meta_short_below(rel, top, true) > 0) &&
			sift_fsm_slab_room_below(rel, top))
		{
			t = collect(rel, &meta, top);
			sift_fsm_meta_move_set(rel);
			rehome_headers(rel, &t);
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

void
sift_f2_tail_relocate_ex(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut, bool skip_scope, bool keep_dead)
{
	SiftColMetaPageData meta;
	MemoryContext pass;
	MemoryContext old;
	uint32		stall = 0;

	keep_dead |= sift_worker_paced() && store->host->host_kind != SIFT_F2_HOST_INDEX && rel->rd_rel->relhasindex;
	/* The locks of the pass are WAL-logged for a standby, which takes a transaction id */
	if (sift_xid_unassignable())
		return;
	(void) sift_fsm_tail_shrink(rel, false);
	meta = sift_col_meta_read(rel);
	if (sift_fsm_reusable_blocks(rel) == 0 && RelationGetNumberOfBlocks(rel) <= meta.high_water &&
		sift_fsm_slab_rehome_start(rel, meta.high_water) == InvalidBlockNumber)
		return;
	pass = sift_mem_allocset_create(CurrentMemoryContext, "sift tail relocate");
	old = MemoryContextSwitchTo(pass);
	while (tail_pass(rel, store, horizon, hot_cut, pass, &stall, skip_scope, keep_dead))
		;
	Size freed = MemoryContextMemAllocated(pass, true);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(pass);
	sift_mem_release_os(freed);
}

void
sift_f2_tail_relocate(Relation rel, const SiftF2Store *store, FullTransactionId horizon, int64 hot_cut)
{
	sift_f2_tail_relocate_ex(rel, store, horizon, hot_cut, false, false);
}
