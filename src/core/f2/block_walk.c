/*
 * core/f2/block_walk.c - unified reachable-block walker for format major 2 (core/f2/block_walk.h).
 */
#include "core/host.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/f2/derived/derived.h"
#include "core/u64set.h"
#include "col/f2/drop/parts.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "core/f2/block_walk.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/manifest.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/col_delta/dir.h"
#include "core/cmp.h"

static const char *const BLOCK_LABELS[SIFT_NBLK_KINDS] = {
	[SIFT_BLK_META] = "metapage",
	[SIFT_BLK_DIR] = "directory page",
	[SIFT_BLK_LIST] = "list page",
	[SIFT_BLK_PART_TAIL] = "partition tail page",
	[SIFT_BLK_PART] = "part",
	[SIFT_BLK_PACKED] = "packed part page",
	[SIFT_BLK_DV] = "deletion vector",
	[SIFT_BLK_SLAB] = "micro-slab page",
	[SIFT_BLK_PEND] = "pending delete page",
	[SIFT_BLK_DELTA] = "column delta page",
	[SIFT_BLK_SCOPE_DIR] = "scope",
	[SIFT_BLK_SCOPE] = "scope",
	[SIFT_BLK_PROJ_DIR] = "projection",
	[SIFT_BLK_PROJ] = "projection",
	[SIFT_BLK_JRNL] = "key journal page",
	[SIFT_BLK_WIDE] = "wide value",
	[SIFT_BLK_TIER] = "tier directory",
	[SIFT_BLK_FSM_LIST] = "list page",
	[SIFT_BLK_SLAB_FREE] = "free slab",
	[SIFT_BLK_FREE] = "free block",
	[SIFT_BLK_POOL] = "metadata page of a lost pool",
	[SIFT_BLK_STRUCT_PENDING] = "retired structural page",
};

static const char *const EXTENT_NAMES[SIFT_NBLK_KINDS] = {
	[SIFT_BLK_META] = "meta",
	[SIFT_BLK_DIR] = "partdir",
	[SIFT_BLK_LIST] = "partlist",
	[SIFT_BLK_PART_TAIL] = "part_tail",
	[SIFT_BLK_PART] = "part",
	[SIFT_BLK_PACKED] = "packed",
	[SIFT_BLK_DV] = "delvec",
	[SIFT_BLK_SLAB] = "slab",
	[SIFT_BLK_PEND] = "pend_del",
	[SIFT_BLK_DELTA] = "col_delta",
	[SIFT_BLK_SCOPE_DIR] = "scope_dir",
	[SIFT_BLK_SCOPE] = "scope",
	[SIFT_BLK_PROJ_DIR] = "proj_dir",
	[SIFT_BLK_PROJ] = "proj_part",
	[SIFT_BLK_JRNL] = "journal",
	[SIFT_BLK_WIDE] = "wide",
	[SIFT_BLK_TIER] = "tier_dir",
	[SIFT_BLK_FSM_LIST] = "fsm_list",
	[SIFT_BLK_SLAB_FREE] = "free_slab",
	[SIFT_BLK_FREE] = "free_extent",
	[SIFT_BLK_POOL] = "meta_pool",
	[SIFT_BLK_STRUCT_PENDING] = "struct_pending",
};

const char *
sift_f2_block_label(SiftF2BlockKind kind)
{
	return BLOCK_LABELS[kind];
}

const char *
sift_f2_block_extent_name(SiftF2BlockKind kind)
{
	return EXTENT_NAMES[kind];
}

/* How the pages of a chain link: where the next block sits in the payload, and the flags that make a chain one this walk stops on */
typedef struct ChainSpec
{
	SiftPageType type;
	uint32		magic;
	bool		sum;
	uint32		link_off;
	int			flags_off;
	uint16		unsupported;
} ChainSpec;

static const ChainSpec SCOPE_DIR = {SIFT_PT_SCOPEDIR, SIFT_SCOPEDIR_MAGIC, true, offsetof(SiftScopeDirPageData, next_blk), -1, 0};
static const ChainSpec L0_SLAB = {SIFT_PT_L0_SLAB, SIFT_L0_SLAB_MAGIC, false, offsetof(SiftL0SlabPageData, next_blk), offsetof(SiftL0SlabPageData, flags), SIFT_L0_SLAB_SHARD_DIR};
static const ChainSpec PEND_DEL = {SIFT_PT_PEND_DEL, SIFT_PEND_DEL_MAGIC, false, offsetof(SiftPendDelPageData, next_blk), offsetof(SiftPendDelPageData, flags), SIFT_PEND_DEL_SHARD_DIR};

static bool
fail_walk(SiftF2BlockWalk *w, const char *why)
{
	if (w->strict)
		SIFT_CORRUPT(w->rel, "%s", why);
	w->why = why;
	return false;
}

static void
emit_one(SiftF2BlockWalk *w, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks)
{
	if (nblocks == 0)
		return;
	if (w->pool_mask != 0)
	{
		uint64		lo = Max((uint64) start, (uint64) w->pool_lo);
		uint64		hi = Min((uint64) start + nblocks, (uint64) w->pool_lo + SIFT_FSM_POOL_SPAN);

		for (uint64 b = lo; b < hi; b++)
			w->pool_seen |= UINT32_C(1) << (b - w->pool_lo);
	}
	w->emit(w->ctx, kind, gen, start, nblocks);
}

static void
emit_extents(SiftF2BlockWalk *w, SiftF2BlockKind kind, uint64 gen, const SiftExtent *ext, int n)
{
	for (int i = 0; i < n; i++)
		emit_one(w, kind, gen, ext[i].start, ext[i].nblocks);
}

static void
emit_blocks(SiftF2BlockWalk *w, SiftF2BlockKind kind, const BlockNumber *blk, int n)
{
	for (int i = 0; i < n; i++)
		emit_one(w, kind, 0, blk[i], 1);
}

static void
record_packed(SiftF2BlockWalk *w, BlockNumber blk)
{
	if (w->npacked == w->max_packed)
	{
		Size		ncap = Max((Size) 64, w->max_packed * 2);
		BlockNumber *nv;

		if (w->packed != NULL)
			/* check-memory: allow one vector of packed part header blocks per relation walk */
			nv = repalloc_huge(w->packed, ncap * sizeof(BlockNumber));
		else
			/* check-memory: allow one vector of packed part header blocks per relation walk */
			nv = MemoryContextAllocHuge(w->cx, ncap * sizeof(BlockNumber));
		w->packed = nv;
		w->max_packed = ncap;
	}
	w->packed[w->npacked++] = blk;
}

static void
flush_packed(SiftF2BlockWalk *w)
{
	Size		n = 0;

	if (w->npacked == 0)
		return;
	if (w->npacked > 1)
		qsort(w->packed, w->npacked, sizeof(BlockNumber), sift_cmp_u32);
	for (Size i = 0; i < w->npacked; i++)
		if (n == 0 || w->packed[n - 1] != w->packed[i])
			w->packed[n++] = w->packed[i];
	for (Size i = 0; i < n; i++)
		emit_one(w, SIFT_BLK_PACKED, 0, w->packed[i], 1);
	pfree(w->packed);
	w->packed = NULL;
	w->npacked = 0;
	w->max_packed = 0;
}

/* A copy of the page when it is a page of the type with the magic (and, for sum, a good checksum), else NULL */
static Page
read_page(SiftF2BlockWalk *w, BlockNumber blk, SiftPageType type, uint32 magic, bool sum, const char *what)
{
	Page		copy;
	Buffer		buf;

	if (blk >= RelationGetNumberOfBlocks(w->rel))
	{
		if (w->strict)
			SIFT_CORRUPT(w->rel, "The %s at block %u lies past the end of the file.", what, blk);
		w->why = "a page reference lies past the end of the file";
		return NULL;
	}
	copy = palloc(BLCKSZ);
	buf = sift_blk_read(w->rel, blk, BUFFER_LOCK_SHARE);
	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	if (PageIsNew(copy) || !sift_page_layout_ok(copy) || SiftPageGetOpaque(copy)->type != type || *(uint32 *) SiftPageGetData(copy) != magic || (sum && !sift_page_sum_ok(copy)))
	{
		pfree(copy);
		if (w->strict)
			SIFT_CORRUPT(w->rel, "The %s at block %u is not the page its reference says.", what, blk);
		w->why = "a page is not what its reference says";
		return NULL;
	}
	return copy;
}

/* Every page of a chain, from head on, with cycle detection bounded by the file block count */
static bool
walk_chain(SiftF2BlockWalk *w, SiftF2BlockKind kind, BlockNumber head, const ChainSpec *c)
{
	uint64		steps = 0,
				nblocks = RelationGetNumberOfBlocks(w->rel);

	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Page		p;

		CHECK_FOR_INTERRUPTS();
		if (++steps > nblocks)
		{
			if (w->strict)
				SIFT_CORRUPT(w->rel, "The chain of %s pages from block %u loops.", BLOCK_LABELS[kind], head);
			return fail_walk(w, "a chain page is not what its link says, or the chain loops");
		}
		p = read_page(w, blk, c->type, c->magic, c->sum, BLOCK_LABELS[kind]);
		if (p == NULL)
			return false;
		if (c->flags_off >= 0 && (*(const uint16 *) (SiftPageGetData(p) + c->flags_off) & c->unsupported) != 0)
		{
			pfree(p);
			return fail_walk(w, "a chain is a shard directory");
		}
		emit_one(w, kind, 0, blk, 1);
		memcpy(&blk, SiftPageGetData(p) + c->link_off, sizeof(blk));
		pfree(p);
	}
	return true;
}

static bool
walk_dir_page(SiftF2BlockWalk *w, BlockNumber blk, uint32 level, Page *out)
{
	Page		p = read_page(w, blk, SIFT_PT_PARTDIR, SIFT_PARTDIR_MAGIC, true, "directory page");
	const SiftPartDirPageData *d = p != NULL ? (const SiftPartDirPageData *) SiftPageGetData(p) : NULL;
	Size		esz = level == 0 ? sizeof(SiftPartitionEntry) : sizeof(SiftPartDirKey);

	if (p == NULL)
		return false;
	if (d->level != level || d->nentries == 0)
	{
		pfree(p);
		return fail_walk(w, "a page of the directory of the partitions is not the level it was named as");
	}
	if (d->nentries > (level == 0 ? SIFT_PARTDIR_LEAF_CAP : SIFT_PARTDIR_INT_CAP) || SiftPageGetUsed(p) < sizeof(SiftPartDirPageData) + d->nentries * esz)
	{
		pfree(p);
		return fail_walk(w, "a page of the directory of the partitions names more entries than it holds");
	}
	emit_one(w, SIFT_BLK_DIR, 0, blk, 1);
	*out = p;
	return true;
}

static bool
walk_tree(SiftF2BlockWalk *w, BlockNumber blk, uint32 level, SiftManifestRead *out, int *cap)
{
	Page		p = NULL;
	bool		ok = true;

	if (level > SIFT_PARTDIR_MAX_LEVEL)
		return fail_walk(w, "the directory of the partitions has more levels than the format");
	if (!walk_dir_page(w, blk, level, &p))
		return false;
	if (level > 0)
		for (int i = 0; i < PDIR(p)->nentries && ok; i++)
			ok = walk_tree(w, INTK(p)[i].child_blk, level - 1, out, cap);
	else
	{
		int n = PDIR(p)->nentries;

		if (out->n + n > *cap)
		{
			*cap = Max(2 * *cap, out->n + n);
			/* check-memory: allow one directory entry per partition */
			out->entries = repalloc_extended(out->entries, (Size) *cap * sizeof(SiftPartitionEntry), MCXT_ALLOC_HUGE);
		}
		memcpy(out->entries + out->n, LEAF(p), n * sizeof(SiftPartitionEntry));
		out->n += n;
	}
	pfree(p);
	return ok;
}

static void
walk_open_part(SiftF2BlockWalk *w, SiftF2BlockKind kind, const SiftPartDesc *d, BlockNumber header_blk, uint64 part_gen, uint32 part_id)
{
	MemoryContext old = MemoryContextSwitchTo(w->open_cx);
	SiftPart   *part = d != NULL ? sift_part_open_desc(w->rel, d, part_id) : sift_part_open(w->rel, header_blk, part_gen, part_id);
	bool		is_packed = part->is_packed;
	BlockNumber packed_blk = part->header_blk;
	int			n = 0;
	SiftExtent *ext = is_packed ? NULL : kind == SIFT_BLK_SCOPE ?
		sift_scope_part_blocks(w->rel, part, NULL, false, &n) : sift_part_blocks(part, &n);

	MemoryContextSwitchTo(old);
	if (is_packed)
		record_packed(w, packed_blk);
	else
	{
		emit_extents(w, kind, part_gen, ext, n);
		if (ext != NULL)
			pfree(ext);
	}
	MemoryContextReset(w->open_cx);
}

static SiftF2Store *
wide_store(const SiftF2BlockWalk *w)
{
	SiftF2Store *store = sift_f2_store_open(w->rel);

	return store->host->reclaim_dead_blobs != NULL && store->host->release_wide_ref != NULL ? store : NULL;
}

static void
walk_part_wide(SiftF2BlockWalk *w, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	SiftExtVec	wide = {0};
	MemoryContext old = MemoryContextSwitchTo(w->open_cx);
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(w->rel, store, d, part_id));

	sift_part_wide_extents(w->rel, store, pin, &wide);
	sift_f2_pin_unhold(pin);
	MemoryContextSwitchTo(old);
	emit_extents(w, SIFT_BLK_WIDE, 0, wide.ext, wide.n);
	if (wide.ext != NULL)
		pfree(wide.ext);
	MemoryContextReset(w->open_cx);
}

static bool
walk_delta(SiftF2BlockWalk *w, const SiftColDeltaAnchor *a, uint32 part_id)
{
	SiftColDeltaDiskReader disk = {.rel = w->rel,.part_id = part_id};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&disk);
	SiftColDeltaChain chain;
	SiftExtent *ext;
	int			n;

	if (!sift_col_delta_anchor_has_chain(a))
		return true;
	if (sift_col_delta_chain_read(a, &reader, &chain) != NULL)
	{
		if (w->strict)
			SIFT_CORRUPT(w->rel, "The column delta chain of partition %u is not what its anchor says.", part_id);
		return fail_walk(w, "a column delta chain is not what its anchor says");
	}
	ext = sift_col_delta_chain_extents(&chain, &n);
	emit_extents(w, SIFT_BLK_DELTA, 0, ext, n);
	pfree(ext);
	sift_col_delta_chain_free(&chain);
	return true;
}

static bool
walk_part(SiftF2BlockWalk *w, const SiftPartDesc *d, uint32 part_id)
{
	if (d->col_delta_blk != InvalidBlockNumber)
	{
		SiftColDeltaAnchor a = sift_col_delta_anchor_none();

		if (d->col_delta_nblocks == 0 || d->col_delta_nblocks > SIFT_COL_DELTA_MAX_PAGES)
			return fail_walk(w, "a part has an invalid column delta page count");
		a.delta_head_blkno = d->col_delta_blk;
		a.npages = d->col_delta_nblocks;
		if (!walk_delta(w, &a, part_id))
			return false;
	}
	if (d->dv_blk != InvalidBlockNumber)
	{
		SiftExtent *exts;
		int			n = sift_dv_extents(w->rel, d, &exts);

		emit_extents(w, SIFT_BLK_DV, d->part_gen, exts, n);
		if (exts != NULL)
			pfree(exts);
	}
	if ((d->ext_flags & SIFT_PART_EXT_REMOTE) == 0)
	{
		SiftF2Store *wide = wide_store(w);

		if (wide != NULL)
			walk_part_wide(w, wide, d, part_id);
		walk_open_part(w, SIFT_BLK_PART, d, InvalidBlockNumber, d->part_gen, part_id);
	}
	return true;
}

static void
walk_slab_page_cb(void *ctx, BlockNumber blk, const char *pg)
{
	SiftF2BlockWalk *w = ctx;

	emit_one(w, SiftPageGetOpaque((Page) pg)->type == SIFT_PT_PEND_DEL ? SIFT_BLK_PEND : SIFT_BLK_SLAB, 0, blk, 1);
}

typedef struct SlabWideWalk
{
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *wide;
} SlabWideWalk;

static void
walk_slab_wide_cb(const SiftRowBuf *rb pg_attribute_unused(), int col pg_attribute_unused(), int row pg_attribute_unused(),
				  const char *bytes, uint32 len, void *arg)
{
	SlabWideWalk *ctx = arg;

	ctx->host->release_wide_ref(ctx->rel, bytes, len, ctx->wide);
}

static void
walk_slab_wide(SiftF2BlockWalk *w, const SiftPartitionEntry *e, BlockNumber l0_head)
{
	SiftF2Store *store = wide_store(w);
	SiftExtVec	wide = {0};
	SlabWideWalk ctx;
	MemoryContext old;
	SiftRowBuf *rb;
	BlockNumber *pages = NULL;
	int			npages = 0;
	uint64		slab_mem;

	if (store == NULL || l0_head == InvalidBlockNumber)
		return;
	ctx = (SlabWideWalk) {.rel = w->rel,.host = store->host,.wide = &wide};
	old = MemoryContextSwitchTo(w->open_cx);
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	rb = sift_rowbuf_new(&store->spec);
	sift_l0_slab_read(w->rel, e->part_id, l0_head, rb, &store->spec, InvalidSnapshot, &pages, &npages);
	sift_rowbuf_visit_wide(rb, 0, rb->n, walk_slab_wide_cb, &ctx);
	sift_rowbuf_free(rb);
	if (pages != NULL)
		pfree(pages);
	MemoryContextSwitchTo(old);
	emit_extents(w, SIFT_BLK_WIDE, 0, wide.ext, wide.n);
	if (wide.ext != NULL)
		pfree(wide.ext);
	slab_mem = MemoryContextMemAllocated(w->open_cx, true);
	MemoryContextReset(w->open_cx);
	if (slab_mem > 0)
		sift_mem_release_os(slab_mem);
}

static bool
walk_slab(SiftF2BlockWalk *w, const SiftPartitionEntry *e, BlockNumber l0_head)
{
	Page		p;
	bool		is_dir;

	if (l0_head == InvalidBlockNumber)
		return true;
	p = read_page(w, l0_head, SIFT_PT_L0_SLAB, SIFT_L0_SLAB_MAGIC, false, "micro-slab page");
	if (p == NULL)
		return false;
	is_dir = sift_l0_page_is_dir((const char *) p);
	pfree(p);
	/* The directory buffer gives a snapshot of the shard heads, and appends keep the links from those heads alive. */
	if (is_dir)
		sift_l0_dir_pages(w->rel, e->part_id, l0_head, walk_slab_page_cb, w);
	else if (!walk_chain(w, SIFT_BLK_SLAB, l0_head, &L0_SLAB))
		return false;
	walk_slab_wide(w, e, l0_head);
	return true;
}

static bool
walk_partition(SiftF2BlockWalk *w, const SiftPartitionEntry *e)
{
	SiftPartDesc *parts;
	SiftPartTailView tv;
	int			np;
	uint32		listed = 0;
	bool		has_delta = false;
	uint64		steps = 0,
				nblocks = RelationGetNumberOfBlocks(w->rel);

	for (BlockNumber blk = e->manifest_blk; blk != InvalidBlockNumber;)
	{
		Page		p;
		const SiftPartListPageData *l;
		bool		delta;

		CHECK_FOR_INTERRUPTS();
		if (++steps > nblocks)
		{
			if (w->strict)
				SIFT_CORRUPT(w->rel, "The chain of part list pages from block %u loops.", e->manifest_blk);
			return fail_walk(w, "a part list chain loops");
		}
		p = read_page(w, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, true, "part list page");
		if (p == NULL)
			return false;
		l = (const SiftPartListPageData *) SiftPageGetData(p);
		delta = (l->flags & SIFT_PARTLIST_FLAG_DELTA) != 0;
		has_delta |= delta;
		if (l->part_id != e->part_id || (!delta && l->nparts == 0) || (!has_delta && l->nparts > e->nparts - listed))
		{
			pfree(p);
			if (w->strict)
				SIFT_CORRUPT(w->rel, "The part list page at block %u is not partition %llu's.", blk, (unsigned long long) e->part_id);
			return fail_walk(w, "a part list page is not the partition's");
		}
		if (!has_delta)
			listed += l->nparts;
		emit_one(w, SIFT_BLK_LIST, 0, blk, 1);
		blk = l->next_blk;
		pfree(p);
	}
	if (!has_delta && listed != e->nparts)
	{
		if (w->strict)
			SIFT_CORRUPT(w->rel, "Partition %llu lists %u parts and its entry counts %u.", (unsigned long long) e->part_id, listed, (unsigned) e->nparts);
		return fail_walk(w, "a partition lists other parts than its entry counts");
	}
	parts = sift_manifest_read_parts(w->rel, e, &np);
	for (int i = 0; i < np; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (!walk_part(w, &parts[i], (uint32) e->part_id))
		{
			pfree(parts);
			return false;
		}
	}
	pfree(parts);
	if (sift_partentry_is_tail_backed(e))
	{
		BlockNumber tblk = sift_partentry_disk_tail_blk(e);

		if (tblk != InvalidBlockNumber)
		{
			Page		tp = read_page(w, tblk, SIFT_PT_PART_TAIL, SIFT_PART_TAIL_MAGIC, true, "partition tail page");

			if (tp == NULL)
				return false;
			if (sift_part_tail_page_check(w->rel, (const char *) tp, tblk, (uint32) e->part_id, 0) != NULL)
			{
				pfree(tp);
				if (w->strict)
					SIFT_CORRUPT(w->rel, "Partition %llu tail page at block %u is damaged.", (unsigned long long) e->part_id, tblk);
				return fail_walk(w, "a partition tail page is damaged");
			}
			sift_part_tail_decode_page((const char *) tp, tblk, &tv);
			pfree(tp);
			emit_one(w, SIFT_BLK_PART_TAIL, 0, tblk, 1);
		}
		else
			sift_part_tail_read(w->rel, e, &tv);
	}
	else
		sift_part_tail_read(w->rel, e, &tv);
	return walk_delta(w, &tv.col_delta, (uint32) e->part_id) && walk_slab(w, e, tv.l0_head) &&
		walk_chain(w, SIFT_BLK_PEND, tv.pd_head, &PEND_DEL);
}

static void
emit_owner(void *arg, BlockNumber blk)
{
	emit_one(arg, SIFT_BLK_DIR, 0, blk, 1);
}

static bool
walk_partition_metadata(SiftF2BlockWalk *w, SiftManifestRead *mr)
{
	int ntier;
	int cap = SIFT_PARTDIR_LEAF_CAP;
	BlockNumber *tier = sift_manifest_tier_blocks(w->rel, &w->meta, &ntier);

	if (w->meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS)
		sift_mf_walk_owners(w->rel, emit_owner, w);
	emit_blocks(w, SIFT_BLK_TIER, tier, ntier);
	if (tier != NULL)
		pfree(tier);
	mr->entries = palloc(cap * sizeof(SiftPartitionEntry));
	return walk_tree(w, w->meta.partdir_root_blk, w->meta.partdir_level, mr, &cap);
}

static bool
walk_scopes(SiftF2BlockWalk *w)
{
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(w->rel, &w->meta, &n);

	if (w->meta.scope_dir_blk != InvalidBlockNumber && !walk_chain(w, SIFT_BLK_SCOPE_DIR, w->meta.scope_dir_blk, &SCOPE_DIR))
	{
		if (refs != NULL)
			pfree(refs);
		return false;
	}
	for (int i = 0; i < n; i++)
		if ((refs[i].flags & SIFT_SCOPEREF_HELD) && refs[i].header_blk != InvalidBlockNumber)
			walk_open_part(w, SIFT_BLK_SCOPE, NULL, refs[i].header_blk, refs[i].meta_gen, 0);
	if (refs != NULL)
		pfree(refs);
	return true;
}

static bool
walk_derived(SiftF2BlockWalk *w)
{
	SiftDerivedLedger ledger;
	uint32		part_id = sift_derived_part_id(w->rel);
	SiftU64Set	seen;

	sift_derived_ledger_read(w->rel, &w->meta, &ledger, false);
	for (int i = 0; i < ledger.nblocks; i++)
		emit_one(w, SIFT_BLK_PROJ_DIR, w->meta.derived_link_gen, ledger.blocks[i], 1);
	sift_u64set_init(&seen, (uint64) Max(ledger.n, 1));
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftPartDesc *part = &ledger.records[i].part;

		if (part->part_gen != 0 && sift_u64set_add(&seen, part->part_gen))
			walk_open_part(w, (part->flags & SIFT_PART_FLAG_SCOPE) != 0 ? SIFT_BLK_SCOPE : SIFT_BLK_PROJ, NULL, part->header_blk, part->part_gen, part_id);
	}
	sift_u64set_free(&seen);
	if (ledger.blocks != NULL)
		pfree(ledger.blocks);
	if (ledger.records != NULL)
		pfree(ledger.records);
	return true;
}

static bool
walk_journal(SiftF2BlockWalk *w)
{
	Page		p;
	const SiftKeyJrnlHeader *h;

	if (w->meta.jrnl_blk == InvalidBlockNumber)
		return true;
	p = read_page(w, w->meta.jrnl_blk, SIFT_PT_KEYJRNL, SIFT_KJ_MAGIC, true, "key journal header");
	if (p == NULL)
		return false;
	h = (const SiftKeyJrnlHeader *) SiftPageGetData(p);
	if (h->nslots != SIFT_KJ_SLOTS)
	{
		pfree(p);
		return fail_walk(w, "the key journal header is not what the metapage says");
	}
	emit_one(w, SIFT_BLK_JRNL, 0, w->meta.jrnl_blk, 1);
	emit_blocks(w, SIFT_BLK_JRNL, h->slot_blk, h->nslots);
	pfree(p);
	return true;
}

static void
walk_allocator(SiftF2BlockWalk *w)
{
	uint32 holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(w->rel);
	const SiftFsmMetaPageData *m;
	ExtVec		pages = {0},
				free_ext = {0},
				struct_ext = {0};

	PG_TRY();
	{
		memcpy(w->root.data, BufferGetPage(buf), BLCKSZ);
		if (w->keep_slabs)
		{
			w->slabs = sift_fsm_dir_read(w->rel, memcpy(palloc(BLCKSZ), w->root.data, BLCKSZ), NULL);
			w->slabs.own[0] = true;
		}
		else
			w->slabs = sift_fsm_dir_read(w->rel, w->root.data, NULL);
		m = FSMM(w->root.data);
		w->pool_lo = m->pool_lo;
		w->pool_mask = m->pool_mask;
		for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
			sift_fsm_walk_list(w->rel, m->class_head[k], k, &free_ext, &pages);
		sift_fsm_walk_list(w->rel, m->quarantine_head, SIFT_FSM_CLASS_QUEUE, &free_ext, &pages);
		sift_fsm_walk_struct_queue(w->rel, w->root.data, &struct_ext, &pages);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	for (Size i = 0; i < struct_ext.n; i++)
		emit_one(w, SIFT_BLK_STRUCT_PENDING, 0, struct_ext.v[i].start, struct_ext.v[i].nblocks);
	if (struct_ext.v != NULL)
		pfree(struct_ext.v);
	for (Size i = 0; i < pages.n; i++)
		emit_one(w, SIFT_BLK_FSM_LIST, 0, pages.v[i].start, 1);
	if (w->walk_free)
		for (Size i = 0; i < free_ext.n; i++)
			emit_one(w, SIFT_BLK_FREE, 0, free_ext.v[i].start, free_ext.v[i].nblocks);
	if (pages.v != NULL)
		pfree(pages.v);
	if (free_ext.v != NULL)
		pfree(free_ext.v);
	for (int p = 1; p < w->slabs.npages; p++)
		emit_one(w, SIFT_BLK_FSM_LIST, 0, w->slabs.blk[p], 1);
	for (uint32 k = 0; k < w->slabs.n; k++)
	{
		const SiftFsmSlab *sl = w->slabs.slab[k];

		for (uint32 b = 0, run = 0; b <= sl->nblocks; b++)
		{
			bool		is_free = b < sl->nblocks && (sl->free[b / 64] & (UINT64CONST(1) << (b % 64))) != 0;

			if (is_free)
				run++;
			else if (run > 0)
			{
				emit_one(w, SIFT_BLK_SLAB_FREE, 0, sl->start + b - run, run);
				run = 0;
			}
		}
	}
}

static void
emit_lost_pool(SiftF2BlockWalk *w)
{
	if (!w->emit_pool || w->pool_mask == 0)
		return;
	for (int i = 0; i < SIFT_FSM_POOL_SPAN; i++)
	{
		uint64		b = (uint64) w->pool_lo + i;

		if ((w->pool_mask & (UINT32_C(1) << i)) && !(w->pool_seen & (UINT32_C(1) << i)) && b < w->meta.high_water)
			w->emit(w->ctx, SIFT_BLK_POOL, 0, (BlockNumber) b, 1);
	}
}

static bool
walk_owners(SiftF2BlockWalk *w)
{
	SiftStructRead read;
	SiftManifestRead mr = {0};
	bool volatile ok;

	sift_struct_read_lock(w->rel, &read);
	PG_TRY();
	{
		w->meta = *SIFT_COL_META(BufferGetPage(read.meta));
		walk_allocator(w);
		ok = walk_partition_metadata(w, &mr);
		for (int i = 0; i < mr.n && ok; i++)
			ok = walk_partition(w, &mr.entries[i]);
		if (ok)
			ok = sift_am_is_derived(w->meta.common.am_kind) ? walk_derived(w) : walk_scopes(w) && walk_journal(w);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	if (mr.entries != NULL)
		pfree(mr.entries);
	return ok;
}

bool
sift_f2_walk_blocks(SiftF2BlockWalk *w)
{
	bool		ok;

	w->cx = CurrentMemoryContext;
	w->open_cx = sift_mem_allocset_create(w->cx, "sift f2 block walk part");
	w->why = NULL;
	w->pool_seen = 0;
	w->npacked = 0;
	w->max_packed = 0;
	w->packed = NULL;
	w->slabs = (SiftFsmSlabDir) {0};
	emit_one(w, SIFT_BLK_META, 0, 0, SIFT_FSM_BLKNO + 1);
	sift_vacuum_delay_point();
	ok = walk_owners(w);
	if (ok)
	{
		flush_packed(w);
		emit_lost_pool(w);
	}
	else if (w->packed != NULL)
	{
		pfree(w->packed);
		w->packed = NULL;
	}
	if (!w->keep_slabs || !ok)
	{
		sift_fsm_dir_free(&w->slabs);
		w->slabs = (SiftFsmSlabDir) {0};
	}
	MemoryContextDelete(w->open_cx);
	w->open_cx = NULL;
	return ok;
}
