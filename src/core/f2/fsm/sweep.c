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
#include "utils/timestamp.h"
#include "utils/hsearch.h"

#include "core/shm/dsmreg.h"
#include "col/f2/meta.h"
#include "col/f2/f2.h"
#include "col/f2/drop/parts.h"
#include "col/f2/journal.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/format.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "core/cachebudget.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/proj.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "table/f2/blob.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/tbl.h"

#define SIFT_FSM_SWEEP_MAX_PCT	50		/* the share of the index the orphans may be: more is a reference the sweep missed, not a leak */

enum
{
	NAMED_DIR,
	NAMED_LIST,
	NAMED_PART,
	NAMED_DV,
	NAMED_SLAB,
	NAMED_PEND,
	NAMED_DELTA,
	NAMED_SCOPE,
	NAMED_PROJ,
	NAMED_JRNL,
	NAMED_WIDE,
	NAMED_TIER,
	NAMED_FREE,
	NNAMED
};

static const char *const NAMED_LABEL[NNAMED] = {"directory", "list", "part", "delvec", "slab", "pend_del", "delta", "scope", "projection", "journal", "wide value", "tier directory", "free slab"};

typedef struct Sweep
{
	Relation	rel;
	SiftColMetaPageData meta;
	PGAlignedBlock root;		/* the allocator root */
	SiftFsmSlabDir slabs;		/* its slabs and the pages of its chain */
	ExtVec		held;			/* the extents something names, the free lists and the queue included */
	ExtVec		packed;			/* the packed pages the parts name: one page holds the header of up to 16 of them */
	uint32		named[NNAMED];	/* how many of each kind of block the sweep named, for DEBUG1 */
	const char *why;			/* why the sweep gave up */
	MemoryContext cx;			/* what the sweep keeps */
	MemoryContext open_cx;		/* the part being named: reset when its blocks are held */
} Sweep;

/* How the pages of a chain link: where the next block sits in the payload, and the flags that make a chain one the sweep cannot follow */
typedef struct ChainSpec
{
	SiftPageType type;
	uint32		magic;
	bool		sum;			/* the checksum is kept (a page that is open keeps none) */
	uint32		link_off;
	int			flags_off;		/* the offset of a uint16 of flags in the payload, -1: none */
	uint16		unsupported;
} ChainSpec;

static const ChainSpec SCOPE_DIR = {SIFT_PT_SCOPEDIR, SIFT_SCOPEDIR_MAGIC, true, offsetof(SiftScopeDirPageData, next_blk), -1, 0};
static const ChainSpec L0_SLAB = {SIFT_PT_L0_SLAB, SIFT_L0_SLAB_MAGIC, false, offsetof(SiftL0SlabPageData, next_blk), offsetof(SiftL0SlabPageData, flags), SIFT_L0_SLAB_SHARD_DIR};
static const ChainSpec PEND_DEL = {SIFT_PT_PEND_DEL, SIFT_PEND_DEL_MAGIC, false, offsetof(SiftPendDelPageData, next_blk), offsetof(SiftPendDelPageData, flags), SIFT_PEND_DEL_SHARD_DIR};

static bool
give_up(Sweep *s, const char *why)
{
	s->why = why;
	return false;
}

static void
hold(Sweep *s, int kind, BlockNumber start, uint32 nblocks)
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

static void
hold_extents(Sweep *s, int kind, const SiftExtent *ext, int n)
{
	for (int i = 0; i < n; i++)
		hold(s, kind, ext[i].start, ext[i].nblocks);
}

static void
hold_blocks(Sweep *s, int kind, const BlockNumber *blk, int n)
{
	for (int i = 0; i < n; i++)
		hold(s, kind, blk[i], 1);
}

/* A copy of the page when it is a page of the type with the magic (and, for sum, a good checksum), else NULL: a reference to a page that is not what it says ends the sweep */
static Page
read_page(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, bool sum)
{
	Page		copy;
	Buffer		buf;

	if (blk >= RelationGetNumberOfBlocks(rel))
		return NULL;
	copy = palloc(BLCKSZ);
	buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	if (PageIsNew(copy) || !sift_page_layout_ok(copy) || SiftPageGetOpaque(copy)->type != type || *(uint32 *) SiftPageGetData(copy) != magic || (sum && !sift_page_sum_ok(copy)))
	{
		pfree(copy);
		return NULL;
	}
	return copy;
}

/* Every page of a chain, from head on, held; false when a page is not of the chain, the chain loops or a page says it is one the sweep cannot follow */
static bool
hold_chain(Sweep *s, int kind, BlockNumber head, const ChainSpec *c)
{
	uint32		limit = RelationGetNumberOfBlocks(s->rel);

	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Page		p = read_page(s->rel, blk, c->type, c->magic, c->sum);

		if (p == NULL || limit-- == 0)
			return give_up(s, "a chain page is not what its link says, or the chain loops");
		if (c->flags_off >= 0 && (*(uint16 *) (SiftPageGetData(p) + c->flags_off) & c->unsupported) != 0)
			return give_up(s, "a chain is a shard directory");
		hold(s, kind, blk, 1);
		memcpy(&blk, SiftPageGetData(p) + c->link_off, sizeof(blk));
		CHECK_FOR_INTERRUPTS();
		pfree(p);
	}
	return true;
}

static void
hold_slab_page(void *ctx, BlockNumber blk, const char *pg)
{
	hold(ctx, SiftPageGetOpaque((Page) pg)->type == SIFT_PT_PEND_DEL ? NAMED_PEND : NAMED_SLAB, blk, 1);
}

/* The micro-slab of a partition: a chain, or a shard directory with the chains of its shards */
static bool
hold_slab(Sweep *s, const SiftPartitionEntry *e)
{
	if (e->l0_slab_blk == InvalidBlockNumber || !sift_l0_slab_is_dir(s->rel, e->part_id, e->l0_slab_blk))
		return hold_chain(s, NAMED_SLAB, e->l0_slab_blk, &L0_SLAB);
	sift_l0_dir_pages_frozen(s->rel, e->part_id, e->l0_slab_blk, hold_slab_page, s);
	return true;
}

/* A page of the directory of the partitions with its level, held */
static bool
hold_dir_page(Sweep *s, BlockNumber blk, uint32 level, Page *out)
{
	Page		p = read_page(s->rel, blk, SIFT_PT_PARTDIR, SIFT_PARTDIR_MAGIC, true);
	const SiftPartDirPageData *d = p != NULL ? (const SiftPartDirPageData *) SiftPageGetData(p) : NULL;
	Size		esz = level == 0 ? sizeof(SiftPartitionEntry) : sizeof(SiftPartDirKey);

	if (d == NULL || d->level != level || d->nentries == 0)
		return give_up(s, "a page of the directory of the partitions is not the level it was named as");
	if (d->nentries > (level == 0 ? SIFT_PARTDIR_LEAF_CAP : SIFT_PARTDIR_INT_CAP) || SiftPageGetUsed(p) < sizeof(SiftPartDirPageData) + d->nentries * esz)
		return give_up(s, "a page of the directory of the partitions names more entries than it holds");
	hold(s, NAMED_DIR, blk, 1);
	*out = p;
	return true;
}

/* The pages of the directory of the partitions: the root, the interior pages under it and the leaves */
static bool
hold_tree(Sweep *s, BlockNumber blk, uint32 level)
{
	Page		p;
	const SiftPartDirKey *k;
	int			n;

	if (level > SIFT_PARTDIR_MAX_LEVEL)
		return give_up(s, "the directory of the partitions has more levels than the format");
	if (!hold_dir_page(s, blk, level, &p))
		return false;
	if (level == 0)
		return true;
	k = (const SiftPartDirKey *) (SiftPageGetData(p) + sizeof(SiftPartDirPageData));
	n = ((const SiftPartDirPageData *) SiftPageGetData(p))->nentries;
	for (int i = 0; i < n; i++)
		if (!hold_tree(s, k[i].child_blk, level - 1))
			return false;
	return true;
}

/* A part is opened in a context of its own, which hold_opened resets: the sweep keeps the blocks of every part, not the header page and the lists of each */
static void
open_part_begin(Sweep *s)
{
	MemoryContextSwitchTo(s->open_cx);
}

/* The blocks of the part opened after open_part_begin: its header, extent lists and stream, or the packed page that holds its header */
static void
hold_opened(Sweep *s, int kind, const SiftPart *part)
{
	SiftExtent *ext;
	int			n;

	MemoryContextSwitchTo(s->cx);
	if (part->is_packed)
		sift_fsm_extvec_add(&s->packed, part->header_blk, 1, InvalidFullTransactionId);
	else
	{
		ext = sift_part_blocks(part, &n);
		hold_extents(s, kind, ext, n);
		pfree(ext);
	}
	MemoryContextReset(s->open_cx);
}

/* The extents of the wide values a sift_table keeps beside its parts (a text, jsonb or array value over the wide threshold): named by the granules that refer to them */
static SiftF2Store *
wide_store(const Sweep *s)
{
	SiftF2Store *store = sift_f2_store_open(s->rel);

	return store->host->reclaim_dead_blobs != NULL ? store : NULL;
}

/* The extents collected in the part's context, held in the sweep's */
static void
hold_wide(Sweep *s, const SiftExtVec *wide)
{
	MemoryContextSwitchTo(s->cx);
	hold_extents(s, NAMED_WIDE, wide->ext, wide->n);
	MemoryContextReset(s->open_cx);
}

static void
hold_part_wide(Sweep *s, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	SiftExtVec	wide = {0};
	SiftF2PartPin *pin;

	open_part_begin(s);
	pin = sift_f2_pin_hold(sift_f2_pin_open(s->rel, store, d, part_id));
	sift_part_wide_extents(s->rel, store, pin, &wide);
	sift_f2_pin_unhold(pin);
	hold_wide(s, &wide);
}

static bool
hold_delta(Sweep *s, const SiftColDeltaAnchor *a, uint32 part_id)
{
	SiftColDeltaDiskReader disk = {.rel = s->rel,.part_id = part_id};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&disk);
	SiftColDeltaChain chain;
	SiftExtent *ext;
	int			n;

	if (!sift_col_delta_anchor_has_chain(a))
		return true;
	if (sift_col_delta_chain_read(a, &reader, &chain) != NULL)
		return give_up(s, "a column delta chain is not what its anchor says");
	ext = sift_col_delta_chain_extents(&chain, &n);
	hold_extents(s, NAMED_DELTA, ext, n);
	pfree(ext);
	sift_col_delta_chain_free(&chain);
	return true;
}

static bool
hold_part(Sweep *s, const SiftPartDesc *d, uint32 part_id)
{
	if (d->col_delta_blk != InvalidBlockNumber)
	{
		SiftColDeltaAnchor a = sift_col_delta_anchor_none();

		if (d->col_delta_nblocks == 0 || d->col_delta_nblocks > SIFT_COL_DELTA_MAX_PAGES)
			return give_up(s, "a part has an invalid column delta page count");
		a.delta_head_blkno = d->col_delta_blk;
		a.npages = d->col_delta_nblocks;
		if (!hold_delta(s, &a, part_id))
			return false;
	}
	if (d->dv_blk != InvalidBlockNumber)
	{
		SiftExtent *exts;
		int			n = sift_dv_extents(s->rel, d, &exts);

		hold_extents(s, NAMED_DV, exts, n);
		pfree(exts);
	}
	if ((d->ext_flags & SIFT_PART_EXT_REMOTE) == 0)
	{
		SiftF2Store *wide = wide_store(s);

		if (wide != NULL)
			hold_part_wide(s, wide, d, part_id);
		open_part_begin(s);
		hold_opened(s, NAMED_PART, sift_part_open_desc(s->rel, d, part_id));
	}
	return true;
}

typedef struct SlabWideCtx
{
	Relation	rel;
	SiftExtVec *wide;
} SlabWideCtx;

static void
hold_slab_wide_cb(const SiftRowBuf *rb, int col, int row, void *arg)
{
	SlabWideCtx *ctx = arg;

	if (rb->xpay != NULL && rb->xpay[col] != NULL && rb->xpay[col][row] != NULL)
		sift_tbl_blob_release_ref(ctx->rel, rb->xpay[col][row], rb->xplen[col][row], ctx->wide);
}

/* The wide values the rows of the micro-slab refer to: they are written before the rows are, and a part takes the references over when the slab is flushed */
static bool
hold_slab_wide(Sweep *s, const SiftPartitionEntry *e)
{
	SiftF2Store *store = wide_store(s);
	SiftExtVec	wide = {0};
	SlabWideCtx ctx = {.rel = s->rel,.wide = &wide};
	SiftRowBuf *rb;
	BlockNumber *pages;
	int			npages;

	if (store == NULL || e->l0_slab_blk == InvalidBlockNumber)
		return true;
	open_part_begin(s);
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	rb = sift_rowbuf_new(&store->spec);
	sift_l0_slab_read(s->rel, e->part_id, e->l0_slab_blk, rb, &store->spec, InvalidSnapshot, &pages, &npages);
	sift_rowbuf_visit_top_tag(rb, SIFT_COLTAG_WIDE_BLOB, 0, rb->n, hold_slab_wide_cb, &ctx);
	sift_rowbuf_free(rb);
	hold_wide(s, &wide);
	return true;
}

/* The part list pages of the partition, then its parts, micro-slab, pending deletes and column delta chain */
static bool
hold_partition(Sweep *s, const SiftPartitionEntry *e)
{
	SiftPartDesc *parts;
	SiftColDeltaAnchor a;
	int			np;
	uint32		listed = 0;

	for (BlockNumber blk = e->manifest_blk; blk != InvalidBlockNumber;)
	{
		Page		p = read_page(s->rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, true);
		const SiftPartListPageData *l = p != NULL ? (const SiftPartListPageData *) SiftPageGetData(p) : NULL;

		if (l == NULL || l->part_id != e->part_id || l->nparts == 0 || (listed += l->nparts) > e->nparts)
			return give_up(s, "a part list page is not the partition's");
		hold(s, NAMED_LIST, blk, 1);
		blk = l->next_blk;
		pfree(p);
	}
	if (listed != e->nparts)
		return give_up(s, "a partition lists other parts than its entry counts");
	parts = sift_manifest_read_parts(s->rel, e, &np);
	for (int i = 0; i < np; i++)
		if (!hold_part(s, &parts[i], (uint32) e->part_id))
			return false;
	pfree(parts);
	a = sift_manifest_read_col_delta(s->rel, e);
	return hold_delta(s, &a, (uint32) e->part_id) && hold_slab(s, e) && hold_slab_wide(s, e) &&
		hold_chain(s, NAMED_PEND, e->pend_del_blk, &PEND_DEL);
}

static bool
hold_scopes(Sweep *s)
{
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(s->rel, &s->meta, &n);

	if (s->meta.scope_dir_blk != InvalidBlockNumber)
	{
		if (!hold_chain(s, NAMED_SCOPE, s->meta.scope_dir_blk, &SCOPE_DIR))
			return false;
	}
	for (int i = 0; i < n; i++)
		if ((refs[i].flags & SIFT_SCOPEREF_HELD) && refs[i].header_blk != InvalidBlockNumber)
		{
			open_part_begin(s);
			hold_opened(s, NAMED_SCOPE, sift_part_open(s->rel, refs[i].header_blk, refs[i].meta_gen, 0));
		}
	return true;
}

static bool
hold_projections(Sweep *s)
{
	int			nrefs,
				nb;
	SiftManifestProjRef *refs;
	BlockNumber *blk;

	if (s->meta.nprojs == 0)
		return true;
	refs = sift_manifest_read_projs(s->rel, &s->meta, &nrefs);
	blk = sift_proj_ref_dir_blocks(s->rel, &s->meta, &nb);
	hold_blocks(s, NAMED_PROJ, blk, nb);
	for (int i = 0; i < nrefs; i++)
	{
		SiftProjParts parts = sift_manifest_read_proj_parts(s->rel, &refs[i]);

		blk = sift_proj_one_dir_blocks(s->rel, &refs[i], &nb);
		hold_blocks(s, NAMED_PROJ, blk, nb);
		for (int k = 0; k < parts.nparts; k++)
		{
			open_part_begin(s);
			hold_opened(s, NAMED_PROJ, sift_part_open(s->rel, parts.parts[k].header_blk, parts.parts[k].part_gen, SIFT_PROJ_PART_ID));
		}
	}
	return true;
}

/* The header of the key journal and the pages of its records */
static bool
hold_journal(Sweep *s)
{
	Page		p;
	const SiftKeyJrnlHeader *h;

	if (s->meta.jrnl_blk == InvalidBlockNumber)
		return true;
	p = read_page(s->rel, s->meta.jrnl_blk, SIFT_PT_KEYJRNL, SIFT_KJ_MAGIC, true);
	h = p != NULL ? (const SiftKeyJrnlHeader *) SiftPageGetData(p) : NULL;
	if (h == NULL || h->nslots != SIFT_KJ_SLOTS)
		return give_up(s, "the key journal header is not what the metapage says");
	hold(s, NAMED_JRNL, s->meta.jrnl_blk, 1);
	hold_blocks(s, NAMED_JRNL, h->slot_blk, h->nslots);
	return true;
}

/* The partitions: their directory pages and everything each of them holds */
static bool
hold_partitions(Sweep *s)
{
	SiftManifestRead mr;

	int			ntier;
	BlockNumber *tier = sift_manifest_tier_blocks(s->rel, &s->meta, &ntier);

	hold_blocks(s, NAMED_TIER, tier, ntier);
	if (tier != NULL)
		pfree(tier);
	if (!hold_tree(s, s->meta.partdir_root_blk, s->meta.partdir_level))
		return false;
	mr = sift_manifest_read_range(s->rel, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
	{
		sift_vacuum_delay_point();
		if (!hold_partition(s, &mr.entries[i]))
			return false;
	}
	return true;
}

/* The lists of the allocator with their pages, the queue, the pages of the chain of the slabs and the free blocks of every slab; the root and the slabs are copied */
static void
hold_allocator(Sweep *s)
{
	Buffer		buf = sift_blk_read(s->rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE);
	const SiftFsmMetaPageData *m;
	ExtVec		pages = {0};

	sift_fsm_check_root(s->rel, buf);
	memcpy(s->root.data, BufferGetPage(buf), BLCKSZ);
	s->slabs = sift_fsm_dir_read(s->rel, s->root.data, NULL);
	UnlockReleaseBuffer(buf);
	m = FSMM(s->root.data);
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		sift_fsm_walk_list(s->rel, m->class_head[k], k, &s->held, &pages);
	sift_fsm_walk_list(s->rel, m->quarantine_head, SIFT_FSM_CLASS_QUEUE, &s->held, &pages);
	for (Size i = 0; i < pages.n; i++)
		hold(s, NAMED_LIST, pages.v[i].start, 1);
	for (int p = 1; p < s->slabs.npages; p++)
		hold(s, NAMED_LIST, s->slabs.blk[p], 1);
	for (uint32 k = 0; k < s->slabs.n; k++)
	{
		const SiftFsmSlab *sl = s->slabs.slab[k];

		for (uint32 b = 0, run = 0; b <= sl->nblocks; b++)
		{
			bool		free = b < sl->nblocks && (sl->free[b / 64] & (UINT64CONST(1) << (b % 64))) != 0;

			if (free)
				run++;
			else if (run > 0)
			{
				hold(s, NAMED_FREE, sl->start + b - run, run);
				run = 0;
			}
		}
	}
}

static void
sort_unique_packed(Sweep *s)
{
	Size		n = 0;

	sift_fsm_ext_sort(&s->packed);
	for (Size i = 0; i < s->packed.n; i++)
		if (n == 0 || s->packed.v[n - 1].start != s->packed.v[i].start)
			s->packed.v[n++] = s->packed.v[i];
	for (Size i = 0; i < n; i++)
		hold(s, NAMED_PART, s->packed.v[i].start, 1);
}

/* Cuts [start, end) at the edges of the slabs: a metadata page goes back to its bitmap, a block of the data zone to a list, and one extent is never both */
static void
add_orphans(Sweep *s, ExtVec *out, uint64 start, uint64 end)
{
	while (start < end)
	{
		uint64		stop = end;

		for (uint32 k = 0; k < s->slabs.n; k++)
		{
			uint64		lo = s->slabs.slab[k]->start,
						hi = lo + s->slabs.slab[k]->nblocks;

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

	sort_unique_packed(s);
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
 * A count for each slot of a hash of the relation files that an error path left extents in (sift_fsm_note_orphans): the next VACUUM sweeps them without a restart of the server. Relations that
 * share a slot only sweep once more than they need to; a server whose registry has no room for the table waits for the sweep of its next start, as before it had one.
 */
#define ORPHAN_HINTS		256

typedef struct OrphanHints
{
	pg_atomic_uint32 n[ORPHAN_HINTS];
} OrphanHints;

static void
orphan_hints_init(SIFT_DSM_INIT_ARGS)
{
	OrphanHints *h = ptr;

	for (int i = 0; i < ORPHAN_HINTS; i++)
		pg_atomic_init_u32(&h->n[i], 0);
}

static pg_atomic_uint32 *
orphan_hint(const RelFileLocator *loc)
{
	static OrphanHints *hints;

	/* MEM[MEM-SHM-19]: DSM orphan hints sift_orphan_hint_1 (1 kB fixed) */
	if (hints == NULL)
		hints = sift_dsm_try("sift_orphan_hint_1", sizeof(OrphanHints), orphan_hints_init);
	return hints != NULL ? &hints->n[hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator)) % ORPHAN_HINTS] : NULL;
}

static uint32
orphan_hint_read(Relation rel)
{
	pg_atomic_uint32 *h = orphan_hint(&rel->rd_locator);

	return h != NULL ? pg_atomic_read_u32(h) : 0;
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
	pg_atomic_uint32 *h = orphan_hint(loc);

	if (h != NULL)
		pg_atomic_fetch_add_u32(h, 1);
}

/* A complete sweep took what the error paths counted before it started */
static void
orphan_hint_clear(Relation rel, uint32 seen)
{
	pg_atomic_uint32 *h = orphan_hint(&rel->rd_locator);

	if (h != NULL && seen != 0)
		(void) pg_atomic_compare_exchange_u32(h, &seen, 0);
}

bool
sift_fsm_sweep_due(Relation rel)
{
	Buffer		buf;
	bool		due;

	if (orphan_hint_read(rel) != 0)
		return true;
	if (swept_clean_here(rel))
		return false;
	buf = sift_blk_read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE);
	due = FSMM(BufferGetPage(buf))->swept_start != server_start();
	UnlockReleaseBuffer(buf);
	return due;
}

/* Records that this server has swept the relation: the sweep named every page and freed what nothing names, so the window of the last batch of a pool has none that it leaves unnamed any more */
static void
mark_swept(Relation rel)
{
	Buffer		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = sift_xlog_start(rel);
	Page		root = sift_xlog_register(&x, sift_fsm_lock_root(rel), 0);

	FSMM(root)->swept_start = server_start();
	FSMM(root)->pool_lo = FSMM(root)->pool_mask = 0;
	sift_fsm_root_seal(root);
	sift_xlog_done(&x);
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

/* Names everything the relation holds; false (and why) when it holds something the sweep cannot name */
static bool
collect(Sweep *s)
{
	hold(s, NAMED_DIR, 0, SIFT_FSM_BLKNO + 1);
	hold_allocator(s);
	return hold_partitions(s) && hold_scopes(s) && hold_projections(s) && hold_journal(s);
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
	for (int k = 0; k < NNAMED; k++)
		appendStringInfo(&buf, "%s%s %u", k > 0 ? ", " : "", NAMED_LABEL[k], s->named[k]);
	ereport(DEBUG1, (errmsg("sift index \"%s\": the orphan sweep named %s; free and queued extents %zu; orphans %llu", RelationGetRelationName(s->rel), buf.data, (size_t) s->held.n, (unsigned long long) orphans)));
	pfree(buf.data);
}

static uint64
sweep_locked(Relation rel)
{
	Sweep		s = {.rel = rel,.meta = sift_col_meta_read(rel),.cx = CurrentMemoryContext,
		.open_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift orphan sweep part")};
	ExtVec		orphans = {0};
	uint64		blocks = 0;
	uint32		hint = orphan_hint_read(rel);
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
	if (blocks == 0 && FSMM(s.root.data)->pool_mask == 0)
		remember_swept_clean(rel);
	else
		mark_swept(rel);
	orphan_hint_clear(rel, hint);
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
	TupleDesc	desc = RelationGetDescr(rel);

	if (rel->rd_rel->relkind == RELKIND_INDEX)
		return true;
	for (int i = 0; i < desc->natts; i++)
		if (TupleDescAttr(desc, i)->attlen < 0)
			return false;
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

PG_FUNCTION_INFO_V1(sift_test_f2_swept_start);
PG_FUNCTION_INFO_V1(sift_test_f2_swept_current);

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
