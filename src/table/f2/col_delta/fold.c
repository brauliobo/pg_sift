/*
 * table/f2/col_delta/fold.c - the column deltas of a partition folded into the parts its compaction rewrites (the host side of SiftCompactFold, col/f2/compact/compact.h).
 *
 * open reads the chain once, a page at a time, and classifies it (f2_col_delta_compact.c): the records of the parts rewritten whose writers committed before the horizon are folds, and
 * it keeps their patches, the newest of each cell, by part and granule (fold_idx.c), with the pages the chain has; the rows of a record that stays are held back from the fold by the pass
 * that classifies them. A granule is folded, as the compaction reads it, from its patches alone. Once the parts are written, prepare reads the chain once more and classifies it with only the
 * records seen by open allowed to fold (the others came while the parts were written): what stays is written as the start of the chain of the new parts, its records of a rewritten part sent
 * to the row it is now. Under the partition lock only the records written since prepare are classified and carried after it, so that the writers of the partition wait on what came while it
 * ran, not on the length of the chain.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/tid/hash.h"

#include "access/transam.h"
#include "commands/vacuum.h"
#include "col/f2/vacuum/run.h"
#include "port/pg_bitutils.h"
#include "storage/lmgr.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/compact/compact.h"
#include "core/compat.h"
#include "core/crash_point.h"
#include "core/errctx.h"
#include "core/shm/dsmreg.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/maint/pace.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/u64set.h"
#include "core/wal_conflict.h"
#include "core/xid_cache.h"
#include "core/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"
#include "core/cmp.h"
#include "table/f2/col_delta/fold_store.h"

/* What is known of a page without reading it again: where its records start in the chain and how many there are */
typedef struct TrailPage
{
	BlockNumber blk;
	uint32		first_seq;
	uint32		nrecords;
} TrailPage;

typedef struct Trail
{
	Relation	rel;
	uint64		part_id;
	SiftColDeltaDiskReader disk;
	SiftColDeltaPageReader reader;
	TrailPage  *pages;			/* oldest first */
	int			npages;
	int			from;			/* the page a source of the trail starts at */
	BlockNumber *dir_blks;
	int			ndir;
	uint32		nrecords;
	uint64		head_gen;
	bool		prefix_held;
	FullTransactionId min_xid;	/* the oldest writer of the pages (invalid with none) */
	PGAlignedBlock page;		/* the page that was read last */
} Trail;

static void
trail_free(Trail *t)
{
	if (t->pages != NULL) pfree(t->pages);
	if (t->dir_blks != NULL) pfree(t->dir_blks);
	t->pages = NULL; t->dir_blks = NULL; t->npages = t->ndir = 0;
}

static const char *
trail_read(Trail *t, BlockNumber blk)
{
	const char *why = t->reader.read(t->reader.ctx, blk, t->page.data);
	return why != NULL ? why : sift_col_delta_page_check(t->page.data);
}

/* The blocks of a chain without a directory, from the newest page along the links */
static const char *
flat_blocks(Trail *t, const SiftColDeltaAnchor *anchor, BlockNumber *blks)
{
	BlockNumber blk = anchor->delta_head_blkno;
	const char *why = NULL;
	for (int i = anchor->npages - 1; i >= 0 && why == NULL; i--)
	{
		CHECK_FOR_INTERRUPTS();
		blks[i] = blk;
		why = trail_read(t, blk);
		blk = sift_col_delta_page_hdr(t->page.data)->prev_blk;
	}
	return why;
}

/* Only the newest page of a prepared trail can have grown. Its generation also distinguishes a replacement chain. */
static bool
trail_same_prefix(Trail *t, const BlockNumber *blks, const Trail *pre)
{
	int last;
	if (pre == NULL || t->npages < pre->npages)
		return false;
	last = pre->npages - 1;
	for (int i = 0; i <= last; i++)
		if (blks[i] != pre->pages[i].blk)
			return false;
	return trail_read(t, blks[last]) == NULL && SiftPageGetOpaque((Page) t->page.data)->gen == pre->head_gen &&
		sift_col_delta_page_hdr(t->page.data)->nentries >= pre->pages[last].nrecords;
}

static const char *
trail_summarize(Trail *t, const BlockNumber *blks, const Trail *pre)
{
	const char *why = NULL;
	int first = 0;
	t->prefix_held = trail_same_prefix(t, blks, pre);
	if (t->prefix_held)
	{
		first = pre->npages - 1;
		memcpy(t->pages, pre->pages, first * sizeof(TrailPage));
		t->nrecords = pre->pages[first].first_seq;
		t->min_xid = pre->min_xid;
	}
	for (int i = first; i < t->npages; i++)
	{
		const SiftColDeltaPageData *h;
		CHECK_FOR_INTERRUPTS();
		if (i != first || !t->prefix_held)
			why = trail_read(t, blks[i]);
		if (why == NULL)
			why = sift_col_delta_check_link(t->page.data, i + 1, i == 0 ? InvalidBlockNumber : blks[i - 1]);
		if (why != NULL)
			return why;
		h = sift_col_delta_page_hdr(t->page.data);
		if (FullTransactionIdIsValid(h->min_xid) && (!FullTransactionIdIsValid(t->min_xid) || FullTransactionIdPrecedes(h->min_xid, t->min_xid)))
			t->min_xid = h->min_xid;
		t->pages[i] = (TrailPage) {blks[i], t->nrecords, h->nentries};
		t->nrecords += h->nentries;
	}
	t->head_gen = SiftPageGetOpaque((Page) t->page.data)->gen;
	return NULL;
}

static bool
trail_finish(Trail *t, Relation rel, uint64 part_id, SiftColDeltaAnchor anchor, const Trail *pre, const char *why, SiftColDeltaDirEntry *ent)
{
	BlockNumber *blks = palloc(sizeof(BlockNumber) * anchor.npages);
	t->rel = rel; t->part_id = part_id;
	t->disk = (SiftColDeltaDiskReader) {.rel = rel,.part_id = (uint32) part_id};
	t->reader = sift_col_delta_disk_reader(&t->disk);
	t->npages = anchor.npages; t->pages = palloc(sizeof(TrailPage) * anchor.npages);
	if (why != NULL)
		SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) part_id);
	if (!sift_col_delta_anchor_sane(&anchor) || ((anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0) != (ent != NULL))
		SIFT_CORRUPT(rel, "The column delta anchor does not match its directory (partition %llu).", (unsigned long long) part_id);
	if (ent != NULL)
	{
		for (int i = 0; i < t->npages; i++)
			blks[i] = ent[i].blkno;
		pfree(ent);
	}
	else
		why = flat_blocks(t, &anchor, blks);
	if (why == NULL) why = trail_summarize(t, blks, pre);
	if (why != NULL) SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) part_id);
	pfree(blks);
	return true;
}

/* The pages of the chain the anchor names, checked as they are read; false when it names none */
static bool
trail_open_anchor(Trail *t, Relation rel, uint64 part_id, SiftColDeltaAnchor anchor, const Trail *pre)
{
	SiftColDeltaDirEntry *ent = NULL; const char *why = NULL;

	*t = (Trail) {0};
	if (!sift_col_delta_anchor_has_chain(&anchor)) return false;
	if ((anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0)
		why = sift_col_delta_safe_cddir_entries(rel, part_id, 0, &anchor, &ent, &t->dir_blks, &t->ndir);
	return trail_finish(t, rel, part_id, anchor, pre, why, ent);
}
static bool
trail_open(Trail *t, Relation rel, const SiftPartitionEntry *entry, const Trail *pre)
{
	SiftColDeltaAnchor anchor; SiftColDeltaDirEntry *ent; bool has; const char *why;

	*t = (Trail) {0};
	why = sift_col_delta_safe_cddir_open(rel, entry, &anchor, &ent, &t->dir_blks, &t->ndir, &has);
	if (!has || !sift_col_delta_anchor_has_chain(&anchor)) return false;
	return trail_finish(t, rel, entry->part_id, anchor, pre, why, ent);
}

static const char *
trail_page(void *ctx, int i, uint32 *nrecords)
{
	Trail	   *t = ctx;
	const char *why = trail_read(t, t->pages[t->from + i].blk);
	if (why != NULL)
		SIFT_CORRUPT(t->rel, "%s (partition %llu).", why, (unsigned long long) t->part_id);
	*nrecords = t->pages[t->from + i].nrecords;
	return t->page.data;
}

static SiftExtent *
trail_extents(const Trail *t, int *n)
{
	SiftExtent *x = palloc(sizeof(SiftExtent) * Max(t->npages, 1));
	for (int i = 0; i < t->npages; i++)
		x[i] = (SiftExtent) {t->pages[i].blk, 1};
	*n = t->npages;
	return x;
}

typedef struct RecIter
{
	SiftColDeltaRecs recs;
	uint32		left;
	uint32		nextseq;
	const uint8 *rec;
	SiftColDeltaEntryHdr h;
	uint32		seq;
} RecIter;

static bool
rec_next(RecIter *it)
{
	if (it->left == 0 || !sift_col_delta_recs_next(&it->recs, &it->rec, &it->h))
		return false;
	it->left--;
	it->seq = it->nextseq++;
	return true;
}

static RecIter
trail_iter(Trail *t, int i)
{
	uint32		count;
	const char *page = trail_page(t, i, &count);
	RecIter		it = {.left = count,.nextseq = t->pages[i].first_seq};
	sift_col_delta_recs_init(&it.recs, sift_col_delta_page_first(page), sift_col_delta_page_end(page));
	return it;
}

typedef struct Fold
{
	Relation	rel;
	const SiftF2Store *store;
	SiftXidHorizonCache hc;
	SiftColDeltaHorizon hz;
	uint64	   *gens;			/* of the parts rewritten, ascending */
	int			ngens;
	SiftPartDesc *parts;		/* of the partition */
	int			nparts;
	MemoryContext cx;			/* of the fold: what it keeps lives as long as it */
	Trail		trail;			/* the chain as open read it */
	uint32		nrecords;		/* its records: the ones that may fold under the lock */
	uint64		delta_cut;		/* durable monotonic cut of the folded delta set */
	SiftColDeltaFoldIdx *idx;	/* the patches that fold, by part and granule */
	bool	   *folded_leaf;
	bool		has_folds;
	uint64		remap_gen;		/* the part remap was built for, 0: none */
	const SiftColRemap *remap;
	/* what stays of the chain as prepare read it (pre, of the parts pre_live), written before the partition lock as the start of the new chain (out, its anchor new_anchor) */
	SiftPartitionEntry pre_entry;
	Trail		pre;
	uint64	   *pre_live;
	int			pre_nlive;
	SiftColDeltaChainOut *out;
	SiftColDeltaAnchor new_anchor;
	FullTransactionId stripped;
} Fold;

/* The leaf a patch is of: a sift_col index names it (its attribute is the leaf plus one), a table by the number of its column; -1 for the address of the row */
static int
patch_leaf(const SiftF2Store *store, int16 attnum)
{
	if (attnum == SIFT_CD_ATT_TID_REMAP)
		return -1;
	return store->host->host_kind == SIFT_F2_HOST_INDEX ? attnum - 1 : store->att_first[attnum];
}

static bool
in_sorted(const uint64 *v, int n, uint64 x)
{
	int			at = sift_u64_lower_bound(v, n, x);
	return at < n && v[at] == x;
}

static void
note_group_leaf_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	Fold	   *f = arg;

	(void) kind;
	(void) is_elem;
	(void) elem_idx;
	(void) elem_count;
	(void) cell;
	if (leaf_idx < f->store->ncols)
		f->folded_leaf[leaf_idx] = true;
}

static void
note_rec_leaves(Fold *f, const uint8 *rec, const SiftColDeltaEntryHdr *h)
{
	const uint8 *p = rec + sizeof(*h),
			   *end = rec + h->rec_bytes;

	for (int k = 0; k < h->ncols; k++)
	{
		SiftColDeltaPatch pt;
		int			leaf;
		p = sift_col_delta_decode_col(p, end, &pt);
		SIFT_INVARIANT(p != NULL, "a column delta page was read before it was checked");
		if ((pt.flags & SIFT_CDCOL_GROUP_REPLACE) != 0)
			sift_cdi_walk_group(&pt, note_group_leaf_cb, f);
		else if ((leaf = patch_leaf(f->store, pt.attnum)) >= 0)
			f->folded_leaf[leaf] = true;
	}
}

/* One pass over the chain as open reads it: its records, the counts per part and granule, and the leaves and parts they fold into */
static void
survey(Fold *f, const SiftPartDesc *parts, int nparts)
{
	uint64	   *live = sift_col_delta_sorted_gens(parts, nparts);
	SiftColDeltaPass *pass = sift_col_delta_pass_begin(f->gens, f->ngens, live, nparts, &f->hz, UINT32_MAX);
	f->idx = sift_col_delta_fold_idx_new(f->gens, f->ngens, f->trail.npages);
	for (int i = 0; i < f->trail.npages; i++)
	{
		RecIter		it = trail_iter(&f->trail, i);
		sift_vacuum_delay_point();
		sift_f2_pace_pages(1);
		sift_f2_pace_pay();
		while (rec_next(&it))
			if (sift_col_delta_pass_class(pass, it.rec, it.seq, &(bool) {false}, &(FullTransactionId) {0}) == SIFT_CDC_FOLD)
			{
				uint64		cut = sift_col_delta_record_cut(f->trail.page.data, it.recs.p);

				f->has_folds = true;
				if (cut > f->delta_cut)
					f->delta_cut = cut;
				sift_col_delta_fold_idx_add(f->idx, sift_u64_lower_bound(f->gens, f->ngens, it.h.part_gen), i, it.seq, &it.h);
				note_rec_leaves(f, it.rec, &it.h);
			}
	}
	sift_col_delta_pass_end(pass);
	pfree(live);
}

static void *
fold_open(Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, FullTransactionId horizon)
{
	Fold	   *f = palloc0(sizeof(Fold));

	*f = (Fold) {.rel = rel,.store = sift_f2_store_open(rel),.gens = memcpy(palloc(sizeof(uint64) * Max(ngens, 1)), gens, sizeof(uint64) * ngens),
		.ngens = ngens,.cx = CurrentMemoryContext};
	sift_xid_horizon_init(&f->hc, horizon);
	f->hz = (SiftColDeltaHorizon) {.ctx = &f->hc,.status = sift_col_delta_horizon_status};
	qsort(f->gens, ngens, sizeof(uint64), sift_cmp_u64);
	if (trail_open(&f->trail, rel, entry, NULL))
	{
		f->nparts = nparts;
		f->parts = memcpy(palloc(sizeof(SiftPartDesc) * Max(nparts, 1)), parts, sizeof(SiftPartDesc) * nparts);
		f->folded_leaf = palloc0(sizeof(bool) * Max(f->store->ncols, 1));
		survey(f, parts, nparts);
	}
	f->nrecords = f->trail.nrecords;
	if (f->delta_cut == 0 && f->trail.npages > 0)
		f->delta_cut = (f->trail.head_gen << 16) | (uint16) f->trail.pages[f->trail.npages - 1].nrecords;
	return f;
}

static const bool *fold_folded_leaves(void *fold) { return ((Fold *) fold)->folded_leaf; }
static uint64 fold_watermark(void *fold) { return ((Fold *) fold)->delta_cut; }

static bool
fold_folds_part(void *fold, uint64 part_gen)
{
	Fold	   *f = fold;

	return f->has_folds && sift_col_delta_fold_idx_has_part(f->idx, sift_u64_lower_bound(f->gens, f->ngens, part_gen));
}

static void
release_wide(Fold *f, const char *ref, uint32 len, SiftExtent **release, int *nrelease)
{
	SiftExtVec	v = {0};
	sift_tbl_blob_release_ref(f->rel, ref, len, &v);
	sift_ext_vec_drain(&v, release, nrelease);
	if (v.ext != NULL) pfree(v.ext);
}

/* The scale of the scaled integers the part keeps the leaf as: a part written before a numeric ALTER TABLE .. TYPE widened the column */
static uint8
part_scale(Fold *f, uint64 part_gen, int leaf)
{
	if (f->remap_gen != part_gen)
	{
		MemoryContext old = MemoryContextSwitchTo(f->cx);
		int			k = 0;
		while (k < f->nparts && f->parts[k].part_gen != part_gen)
			k++;
		SIFT_INVARIANT(k < f->nparts && f->store->host->build_col_remap != NULL, "a column delta of leaf %d is of another kind than its column", leaf);
		f->remap = f->store->host->build_col_remap(f->store, f->rel, sift_part_open(f->rel, f->parts[k].header_blk, part_gen, (uint32) f->trail.part_id), f->cx);
		f->remap_gen = part_gen;
		MemoryContextSwitchTo(old);
	}
	SIFT_INVARIANT(f->remap != NULL && f->remap->num64_scale != NULL && f->remap->num64_scale[leaf] >= 0, "a column delta of leaf %d is of another kind than its column", leaf);
	return (uint8) f->remap->num64_scale[leaf];
}

/* The patch in the kind the rows have the leaf in: a patch written before a numeric ALTER TABLE .. TYPE widened the column is a scaled integer of the scale of its part */
static const SiftColDeltaPatch *
patch_as_now(Fold *f, uint64 part_gen, const SiftRowBuf *rows, int leaf, SiftColDeltaPatch *p)
{
	if (SIFT_CDCOL_KIND(p->flags) != rows->kinds[leaf])
		sift_col_delta_patch_widen(p, part_scale(f, part_gen, leaf));
	return p;
}

static const char *
trail_page_at(void *ctx, int i, uint32 *first_seq, uint32 *nrecords)
{
	*first_seq = ((const Trail *) ctx)->pages[i].first_seq;
	return trail_page(ctx, i, nrecords);
}

static SiftColDeltaPatchIter
gran_patches(Fold *f, uint64 part_gen, uint32 granule_id, bool tid_remap_only)
{
	SiftColDeltaPatchIter it;
	Trail	   *t = f->trail.npages > 0 ? &f->trail : &f->pre;
	const SiftColDeltaGranMap *gm = t->npages > 0 ? sift_col_delta_fold_idx_gran(f->idx, sift_u64_lower_bound(f->gens, f->ngens, part_gen), granule_id,
																				trail_page_at, t, t->npages, f->nrecords, tid_remap_only) : NULL;
	sift_col_delta_patches_all(&it, gm);
	return it;
}

static bool
fold_folds_granule(void *fold, uint64 part_gen, uint32 granule_id)
{
	SiftColDeltaPatchIter it = gran_patches(fold, part_gen, granule_id, false);
	return sift_col_delta_patch_next(&it) != NULL;
}

static bool
fold_granule_state(void *fold, uint64 part_gen, uint32 granule_id, uint64 *delta_cut, uint64 *hash_lo, uint64 *hash_hi)
{
	Fold	   *f = fold;
	Trail	   *t = f->trail.npages > 0 ? &f->trail : &f->pre;

	sift_phase_visit(sift_resource_id(col_granule_refresh, fold_state_visits, count));
	if (!fold_folds_part(f, part_gen) || t->npages == 0)
	{
		*delta_cut = *hash_lo = *hash_hi = 0;
		return false;
	}
	return sift_col_delta_fold_idx_gran_state(f->idx, sift_u64_lower_bound(f->gens, f->ngens, part_gen), granule_id,
											  trail_page_at, t, t->npages, f->nrecords, delta_cut, hash_lo, hash_hi);
}

static uint64
fold_part_digest(void *fold, uint64 part_gen)
{
	Fold	   *f = fold;
	Trail	   *t = f->trail.npages > 0 ? &f->trail : &f->pre;

	sift_phase_visit(sift_resource_id(col_granule_refresh, fold_part_digest_visits, count));
	if (!fold_folds_part(f, part_gen) || t->npages == 0)
		return 0;
	return sift_col_delta_fold_idx_part_digest(f->idx, sift_u64_lower_bound(f->gens, f->ngens, part_gen), trail_page_at, t, t->npages, f->nrecords);
}

static void fold_apply_group(SiftRowBuf *rb, const SiftColDeltaPatch *p);

static void
fold_apply(void *fold, uint64 part_gen, uint32 granule_id, uint32 row0, SiftRowBuf *rows, SiftExtent **release, int *nrelease)
{
	Fold	   *f = fold;
	SiftColDeltaPatchIter it;
	if (!fold_folds_part(f, part_gen))
		return;
	it = gran_patches(f, part_gen, granule_id, false);
	for (const SiftColDeltaPatch *at; (at = sift_col_delta_patch_next(&it)) != NULL;)
	{
		SiftColDeltaPatch pt = *at;
		int			leaf = patch_leaf(f->store, pt.attnum);
		const char *old;
		uint32		oldlen;
		if (pt.row_ordinal < row0 || pt.row_ordinal - row0 >= (uint32) rows->n)
			continue;
		pt.row_ordinal -= row0;
		if (pt.attnum == SIFT_CD_ATT_TID_REMAP)
			sift_rowbuf_set_tid(rows, pt.row_ordinal, (uint64) pt.val.i);
		else if ((pt.flags & SIFT_CDCOL_GROUP_REPLACE) != 0)
			fold_apply_group(rows, &pt);
		else if (leaf >= 0 && sift_col_delta_fold_apply(rows, leaf, patch_as_now(f, part_gen, rows, leaf, &pt), &old, &oldlen))
			release_wide(f, old, oldlen, release, nrelease);
	}
}

typedef struct FoldGroupCtx
{
	SiftRowBuf *rb;
	const SiftColDeltaPatch *p;
	uint32		elem_off;
	uint32		elem_total;
	uint32		elem_old_cnt;
	uint32		elem_new_cnt;
	uint32		elem_old_total;
	int16		resized_pcol;
	int64		resized_delta;
} FoldGroupCtx;

static void
fold_resize_elem_col(SiftRowBuf *rb, uint16 leaf_idx, SiftCellKind kind, uint32 off, uint32 old_cnt, uint32 new_cnt, uint32 total)
{
	uint32		new_total = total - old_cnt + new_cnt;

	if (rb->isnull[leaf_idx] != NULL)
		rb->isnull[leaf_idx] = sift_cdi_resize_elem_arr(rb->isnull[leaf_idx], sizeof(bool), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->tag != NULL && rb->tag[leaf_idx] != NULL)
		rb->tag[leaf_idx] = sift_cdi_resize_elem_arr(rb->tag[leaf_idx], sizeof(uint8), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->kinds[leaf_idx] == SIFT_CELL_INT && rb->i[leaf_idx] != NULL)
		rb->i[leaf_idx] = sift_cdi_resize_elem_arr(rb->i[leaf_idx], sizeof(int64), off, old_cnt, new_cnt, total, rb->cx);
	else if (rb->kinds[leaf_idx] == SIFT_CELL_F8 && rb->f[leaf_idx] != NULL)
		rb->f[leaf_idx] = sift_cdi_resize_elem_arr(rb->f[leaf_idx], sizeof(double), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->s[leaf_idx] != NULL)
		rb->s[leaf_idx] = sift_cdi_resize_elem_arr(rb->s[leaf_idx], sizeof(char *), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->slen[leaf_idx] != NULL)
		rb->slen[leaf_idx] = sift_cdi_resize_elem_arr(rb->slen[leaf_idx], sizeof(uint32), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->xpay != NULL && rb->xpay[leaf_idx] != NULL)
	{
		rb->xpay[leaf_idx] = sift_cdi_resize_elem_arr(rb->xpay[leaf_idx], sizeof(char *), off, old_cnt, new_cnt, total, rb->cx);
		rb->xplen[leaf_idx] = sift_cdi_resize_elem_arr(rb->xplen[leaf_idx], sizeof(uint32), off, old_cnt, new_cnt, total, rb->cx);
	}
	rb->nelem[leaf_idx] = new_total;
	rb->ecap[leaf_idx] = new_total;
}

static void
fold_put_xpay(SiftRowBuf *rb, uint16 leaf_idx, int r, int cap, const SiftCell *cell)
{
	if (cell->xp != NULL)
	{
		char	   *copy;

		if (rb->xpay == NULL)
		{
			rb->xpay = MemoryContextAllocZero(rb->cx, rb->ncols * sizeof(char **));
			rb->xplen = MemoryContextAllocZero(rb->cx, rb->ncols * sizeof(uint32 *));
		}
		if (rb->xpay[leaf_idx] == NULL)
		{
			rb->xpay[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(char *));
			rb->xplen[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(uint32));
		}
		copy = MemoryContextAlloc(rb->cx, Max(cell->xplen, 1));
		if (cell->xplen > 0)
			memcpy(copy, cell->xp, cell->xplen);
		rb->xpay[leaf_idx][r] = copy;
		rb->xplen[leaf_idx][r] = cell->xplen;
	}
	else if (rb->xpay != NULL && rb->xpay[leaf_idx] != NULL)
	{
		rb->xpay[leaf_idx][r] = NULL;
		rb->xplen[leaf_idx][r] = 0;
	}
}

static void
fold_finish_resized_pcol(FoldGroupCtx *g)
{
	SiftRowBuf *rb = g->rb;
	uint32	   *es;
	uint32		new_total;

	if (g->resized_pcol < 0 || g->resized_delta == 0)
		return;
	es = rb->estart[g->resized_pcol];
	new_total = g->elem_old_total - g->elem_old_cnt + g->elem_new_cnt;
	if (rb->parent != NULL)
		for (int c = 0; c < rb->ncols; c++)
			if (rb->parent[c] == g->resized_pcol && rb->nelem[c] != new_total)
				fold_resize_elem_col(rb, (uint16) c, rb->kinds[c],
									 g->elem_off, g->elem_old_cnt, g->elem_new_cnt,
									 g->elem_old_total);
	for (int k = (int) g->p->row_ordinal + 1; k <= rb->n; k++)
		es[k] = (uint32) ((int64) es[k] + g->resized_delta);
	rb->nelem[g->resized_pcol] = es[rb->n];
	g->resized_pcol = -1;
	g->resized_delta = 0;
}

static void
fold_group_cell_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	FoldGroupCtx *g = arg;
	SiftRowBuf *rb = g->rb;
	int			r = g->p->row_ordinal;
	int			idx;
	int			cap;
	SiftColDeltaPatch sp;
	const char *old;
	uint32		oldlen;

	if (leaf_idx >= rb->ncols)
		return;
	if (is_elem)
	{
		int16		pcol;

		if (rb->parent == NULL || rb->estart == NULL)
			return;
		pcol = rb->parent[leaf_idx];
		if (pcol < 0 || pcol >= rb->ncols || rb->estart[pcol] == NULL)
			return;
		if (elem_idx == 0)
		{
			if (g->resized_pcol >= 0 && g->resized_pcol != pcol)
				fold_finish_resized_pcol(g);
			uint32		off = rb->estart[pcol][r];
			uint32		old_cnt = rb->estart[pcol][r + 1] - off;
			uint32		total = rb->estart[pcol][rb->n];

			g->elem_off = off;
			g->elem_total = total - old_cnt + elem_count;
			if (elem_count != old_cnt)
			{
				fold_resize_elem_col(rb, leaf_idx, kind, off, old_cnt, elem_count, total);
				g->elem_old_cnt = old_cnt;
				g->elem_new_cnt = elem_count;
				g->elem_old_total = total;
				g->resized_pcol = pcol;
				g->resized_delta = (int64) elem_count - (int64) old_cnt;
			}
		}
		if (elem_count == 0)
			return;
		idx = (int) (g->elem_off + elem_idx);
		cap = (int) g->elem_total;
		rb->isnull[leaf_idx][idx] = cell->isnull;
		if (rb->tag != NULL && rb->tag[leaf_idx] != NULL)
			rb->tag[leaf_idx][idx] = cell->tag;
		if (kind == SIFT_CELL_INT)
			rb->i[leaf_idx][idx] = cell->isnull ? 0 : cell->i;
		else if (kind == SIFT_CELL_F8)
			rb->f[leaf_idx][idx] = cell->isnull ? 0 : cell->f;
		else
		{
			if (rb->s[leaf_idx] == NULL)
			{
				rb->s[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(char *));
				rb->slen[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(uint32));
			}
			if (cell->isnull)
			{
				rb->s[leaf_idx][idx] = NULL;
				rb->slen[leaf_idx][idx] = 0;
			}
			else
			{
				char	   *copy = MemoryContextAlloc(rb->cx, Max(cell->slen, 1));

				if (cell->slen > 0)
					memcpy(copy, cell->s, cell->slen);
				rb->s[leaf_idx][idx] = copy;
				rb->slen[leaf_idx][idx] = cell->slen;
			}
		}
		fold_put_xpay(rb, leaf_idx, idx, cap, cell);
		return;
	}
	if (elem_idx != 0)
		return;
	sp = (SiftColDeltaPatch) {
		.row_ordinal = g->p->row_ordinal,
		.attnum = (int16) (leaf_idx + 1),
		.flags = (uint8) (SIFT_CDCOL_PACK_FLAGS(cell->isnull, kind) | (cell->tag != 0 ? SIFT_CDCOL_HAS_TAG : 0)),
		.tag = cell->tag,
		.vlen = (uint16) cell->slen,
	};
	if (kind == SIFT_CELL_INT)
		sp.val.i = cell->i;
	else if (kind == SIFT_CELL_F8)
		sp.val.f = cell->f;
	else
		sp.val.s = cell->s;
	(void) sift_col_delta_fold_apply(rb, leaf_idx, &sp, &old, &oldlen);
	fold_put_xpay(rb, leaf_idx, r, rb->n, cell);
}

static void
fold_apply_group(SiftRowBuf *rb, const SiftColDeltaPatch *p)
{
	FoldGroupCtx ctx = {.rb = rb,.p = p,.resized_pcol = -1};

	sift_cdi_walk_group(p, fold_group_cell_cb, &ctx);
	fold_finish_resized_pcol(&ctx);
}

static void
fold_row_tids(void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n)
{
	Fold	   *f = fold;
	SiftColDeltaPatchIter it;
	if (!fold_folds_part(f, part_gen))
		return;
	it = gran_patches(f, part_gen, granule_id, true);
	for (const SiftColDeltaPatch *pt; (pt = sift_col_delta_patch_next(&it)) != NULL;)
		if (pt->attnum == SIFT_CD_ATT_TID_REMAP && pt->row_ordinal < n)
			tids[pt->row_ordinal] = (uint64) pt->val.i;
}

/* ---- where the rows went ---- */

typedef struct Placed
{
	uint64		tid;
	uint64		part_gen;
	uint32		granule_id;
	uint16		row;
} Placed;

typedef struct Placement
{
	Placed	   *v;
	int			n;
} Placement;

static int
placed_cmp(const void *a, const void *b)
{
	uint64		x = ((const Placed *) a)->tid, y = ((const Placed *) b)->tid;
	return x < y ? -1 : x > y;
}

static bool
placed_at(void *ctx, uint64 tid, uint64 *part_gen, uint32 *granule_id, uint16 *row)
{
	FoldValue  *v = fold_value(ctx, (FoldKey) {0, tid}, false);

	if (v == NULL || !v->placed)
		return false;
	*part_gen = v->gen;
	*granule_id = v->granule;
	*row = v->row;
	return true;
}

/* Whether two rows of the placement have one address: a record that names it is for one of them, and nothing says which */
static bool
placed_twice(const Placement *pl)
{
	for (int i = 1; i < pl->n; i++)
		if (pl->v[i].tid == pl->v[i - 1].tid)
			return true;
	return false;
}

typedef struct PlaceMatch
{
	Placement  *out;
	int			cap;
	uint64		tid;
	uint64		gen;
	bool		twice;
} PlaceMatch;

static void
place_match(void *arg, uint32 granule, uint16 row)
{
	PlaceMatch *m = arg;
	if (m->out->n == m->cap)
		m->twice = true;
	else
		m->out->v[m->out->n++] = (Placed) {m->tid, m->gen, granule, row};
}

static bool
place_hashed(Relation rel, const SiftPartDesc *d, const SiftPart *part, const SiftGranuleDesc *dir, const uint64 *want, int nwant, Placement *pl)
{
	SiftTidHashProbe probe = {0};
	PlaceMatch	m = {.out = pl,.cap = nwant,.gen = d->part_gen};
	for (int i = 0; i < nwant && !m.twice; i++)
	{
		if (want[i] < d->tid_min || want[i] > d->tid_max)
			continue;
		CHECK_FOR_INTERRUPTS();
		m.tid = want[i];
		sift_tid_hash_probe(rel, part, dir, d->nrows, m.tid, &probe, place_match, &m);
	}
	return m.twice;
}

/*
 * Every row of the outputs that a record to move names, found by the TID index of each part and the addresses of the granules it cannot exclude, in *pl: false when two rows have one address.
 * The addresses wanted are distinct, so a row found when every one of them has its row is a second row of one of them.
 */
static bool
place_rows(Relation rel, uint64 part_id, const SiftPartDesc *out, int nout, const uint64 *want, int nwant, Placement *pl)
{
	bool		twice = false;
	/* MEM[MEM-TBL-02]: col_delta fold per-granule scratch ctx (reset each granule in place_rows) */
	MemoryContext pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift column delta fold part"),
				gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift column delta fold granule"),
				outer = CurrentMemoryContext;

	*pl = (Placement) {.v = palloc(sizeof(Placed) * Max(nwant, 1))};
	for (int k = 0; k < nout && nwant > 0 && !twice; k++)
	{
		SiftPart   *part;
		SiftGranuleDesc *dir;
		uint64		len;
		const SiftTidIndexEntry *tix;

		MemoryContextSwitchTo(pcx);
		part = sift_part_open(rel, out[k].header_blk, out[k].part_gen, (uint32) part_id);
		dir = sift_part_granule_dir(rel, part);
		if (sift_part_section(part, SEC_TID_HASH) != NULL && nwant <= Max((int) part->hdr.ngranules * 4, 16))
			twice = place_hashed(rel, &out[k], part, dir, want, nwant, pl);
		else
		{
			tix = sift_part_read_section(rel, part, SEC_TID_INDEX, &len);
			SIFT_INVARIANT(tix != NULL && len == (uint64) part->hdr.ngranules * sizeof(*tix), "a part written by a compaction has no TID index");
			for (uint32 g = 0; g < part->hdr.ngranules && !twice; g++)
			{
				uint64	   *tids;
				int			at = sift_u64_lower_bound(want, nwant, tix[g].tid_min);

				CHECK_FOR_INTERRUPTS();
				if (at >= nwant || want[at] > tix[g].tid_max)
					continue;
				MemoryContextSwitchTo(gcx);
				tids = sift_part_read_tids(rel, part, dir, g);
				for (uint16 r = 0; r < dir[g].nrows && !twice; r++)
					if (in_sorted(want, nwant, tids[r]) && !(twice = pl->n == nwant))
						pl->v[pl->n++] = (Placed) {tids[r], out[k].part_gen, g, r};
				MemoryContextReset(gcx);
				MemoryContextSwitchTo(pcx);
			}
		}
		MemoryContextSwitchTo(outer);
		MemoryContextReset(pcx);
	}
	MemoryContextDelete(gcx);
	MemoryContextDelete(pcx);
	qsort(pl->v, pl->n, sizeof(Placed), placed_cmp);
	return !twice && !placed_twice(pl);
}

/* What stays of the plan's records goes on the new chain, those that move sent to the rows of the outputs they are now; false: two rows of the outputs have an address a record names */
static bool
carry_plan(Fold *f, uint64 part_id, const SiftPartDesc *out, int nout, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next)
{
	uint32		id = 0;

	sift_phase_visit(sift_resource_id(table_delta_maintenance, carry_plan_visits, count));
	if (plan->want)
		do
		{
			FoldPage   *page = fold_page(plan->want, id, true);
			uint64		want[lengthof(page->items)];
			Placement	pl;
			bool		ok;

			for (int i = 0; i < page->n; i++)
				want[i] = page->items[i].key.start;
			ok = place_rows(f->rel, part_id, out, nout, want, page->n, &pl);
			for (int i = 0, j = 0; i < page->n; i++)
			{
				FoldValue  *v = &page->items[i].value;

				v->placed = j < pl.n && pl.v[j].tid == want[i];
				if (v->placed)
				{
					Placed	   *r = &pl.v[j++];

					*v = (FoldValue) {.gen = r->part_gen,.granule = r->granule_id,.row = r->row,.placed = true};
				}
			}
			pfree(pl.v);
			if (!ok)
				return false;
			id = page->next;
		} while (id != 0);
	sift_col_delta_chain_out_feed(f->out, plan, src, next, &(SiftColDeltaRemap) {.ctx = plan->want,.locate = placed_at});
	return true;
}

static void
fold_finish(void *fold, bool published, uint32 holdoff)
{
	Fold	   *f = fold;

	if (f->out != NULL)
	{
		SiftColDeltaDiskChain *d = sift_col_delta_chain_out_disk(f->out);

		if (published)
			sift_col_delta_disk_finish(d);
		else
		{
			sift_xlog_catch_release(&d->new_pages.x, holdoff, InvalidBuffer);
			sift_col_delta_disk_abort(d);
		}
		sift_col_delta_chain_out_free(f->out);
		f->out = NULL;
	}
	trail_free(&f->pre);
}

/*
 * Before the partition lock, with the outputs written: the chain as it is now is classified and what stays written as the start of the new chain, so that the commit under the lock reads
 * only the records written since, whatever the length of the chain. Nothing is written when no record would fold, go or move.
 */
static void
fold_prepare(void *fold, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *out, int nout)
{
	Fold	   *f = fold;
	SiftColDeltaPageSource src = {.ctx = &f->pre,.page = trail_page};
	SiftColDeltaCompactPlan plan;
	SiftPartDesc *parts;

	sift_col_delta_fold_idx_reset(f->idx);
	trail_free(&f->trail);
	f->pre_entry = sift_col_delta_fresh_entry(f->rel, part_id, key_lo);
	if (!trail_open(&f->pre, f->rel, &f->pre_entry, NULL))
		return;
	src.npages = f->pre.npages;
	parts = sift_manifest_read_parts(f->rel, &f->pre_entry, &f->pre_nlive);
	f->pre_live = sift_col_delta_sorted_gens(parts, f->pre_nlive);
	pfree(parts);
	sift_xid_horizon_init(&f->hc, f->hc.horizon);
	sift_col_delta_compact_stream(&src, f->gens, f->ngens, f->pre_live, f->pre_nlive, &f->hz, f->nrecords, &plan);
	if (plan.nfolded == 0 && plan.ndropped == 0 && plan.nwant == 0)
	{
		sift_col_delta_compact_plan_free(&plan);
		trail_free(&f->pre);
		return;
	}
	f->out = sift_col_delta_chain_out_begin(f->rel, &f->pre_entry, &f->new_anchor);
	f->stripped = plan.stripped;
	if (!carry_plan(f, part_id, out, nout, &plan, &src, ReadNextFullTransactionId()))
		fold_finish(f, false, InterruptHoldoffCount);
	sift_col_delta_compact_plan_free(&plan);
#ifdef SIFT_TESTING
	if (f->out != NULL && f->new_anchor.npages > 0 && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "compact_fold_prepared") != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: compaction failed after preparing a column delta chain")));	/* check-errors: allow */
#endif
}

/* The chain under the lock is the one prepare carried, with the records written since after its own: the same pages, the last of them with as many records or more, of parts that are all still there */
static bool
prepared_holds(const Fold *f, const Trail *now, const uint64 *live, int nlive)
{
	if (!now->prefix_held)
		return false;
	for (int i = 0; i < f->pre_nlive; i++)
		if (!in_sorted(live, nlive, f->pre_live[i]))
			return false;
	return true;
}

/*
 * What the commit carries under the lock: after a prepare, the records written since it (none of which folds, as open did not see them); with none, the whole chain, when a record of it
 * would fold, go or move (false with the chain kept). *placed is false when two rows of the outputs have an address a record names.
 */
static bool
commit_records(Fold *f, Trail *t, const SiftPartitionEntry *entry, const uint64 *live, int nlive, const SiftPartDesc *out, int nout, FullTransactionId next, bool *placed)
{
	SiftColDeltaPageSource src = {.ctx = t,.npages = t->npages,.page = trail_page};
	SiftColDeltaCompactPlan plan;
	uint32		fold_limit = f->nrecords;

	*placed = true;
	if (f->out != NULL)
	{
		t->from = f->pre.npages - 1;
		src = (SiftColDeltaPageSource) {.ctx = t,.npages = t->npages - t->from,.page = trail_page,.skip = f->pre.pages[t->from].nrecords};
		fold_limit = 0;
	}
	sift_col_delta_compact_stream(&src, f->gens, f->ngens, live, nlive, &f->hz, fold_limit, &plan);
	if (f->out == NULL)
	{
		if (plan.nfolded == 0 && plan.ndropped == 0 && plan.nwant == 0)
		{
			sift_col_delta_compact_plan_free(&plan);
			return false;
		}
		f->out = sift_col_delta_chain_out_begin(f->rel, entry, &f->new_anchor);
	}
	f->stripped = sift_fxid_max(f->stripped, plan.stripped);
	*placed = carry_plan(f, entry->part_id, out, nout, &plan, &src, next);
	t->from = 0;
	sift_col_delta_compact_plan_free(&plan);
	return true;
}

static bool
fold_commit(void *fold, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, const SiftPartDesc *out, int nout, SiftManifestEdit *edit, SiftExtent **release,
			int *nrelease, FullTransactionId *stripped)
{
	Fold	   *f = fold;
	Trail		t;
	FullTransactionId next = ReadNextFullTransactionId();
	int			nfreed;
	SiftExtent *freed;
	bool		has_chain,
				rewritten,
				placed = true;

	sift_col_delta_fold_idx_reset(f->idx);
	trail_free(&f->trail);
	has_chain = trail_open(&t, f->rel, entry, f->out != NULL ? &f->pre : NULL);
	SIFT_INVARIANT(!f->has_folds || has_chain, "the chain of a partition went while its compaction held the lock");
	if (!has_chain)
	{
		fold_finish(f, false, InterruptHoldoffCount);
		return true;
	}
	uint64	   *live = sift_col_delta_sorted_gens(parts, nparts);

	if (f->out != NULL && !prepared_holds(f, &t, live, nparts))
		fold_finish(f, false, InterruptHoldoffCount);
	sift_xid_horizon_init(&f->hc, f->hc.horizon);
	rewritten = commit_records(f, &t, entry, live, nparts, out, nout, next, &placed);
	pfree(live);
	if (!rewritten || !placed)
	{
		fold_finish(f, false, InterruptHoldoffCount);
		trail_free(&t);
		return placed;
	}
	sift_col_delta_chain_out_seal(f->out);
	trail_free(&f->pre);
	edit->set_col_delta = true;
	edit->new_col_delta = f->new_anchor;
	SIFT_CRASH_POINT(f2_col_delta_fold_pre_p2);
	freed = trail_extents(&t, &nfreed);
	/* check-memory: allow released col_delta chain extents of a partition fold */
	*release = repalloc_huge(*release, sizeof(SiftExtent) * ((Size) *nrelease + nfreed + 1));
	memcpy(*release + *nrelease, freed, sizeof(SiftExtent) * nfreed);
	*nrelease += nfreed;
	pfree(freed);
	edit->struct_release = t.dir_blks; edit->nstruct_release = t.ndir; t.dir_blks = NULL; t.ndir = 0;
	*stripped = sift_fxid_max(*stripped, f->stripped);
	trail_free(&t);
	return true;
}

static const SiftCompactFold col_delta_fold = {
	.open = fold_open,.folded_leaves = fold_folded_leaves,.folded_watermark = fold_watermark,.folded_part_digest = fold_part_digest,.folded_granule_state = fold_granule_state,.folds_part = fold_folds_part,.folds_granule = fold_folds_granule,.apply = fold_apply,.row_tids = fold_row_tids,.prepare = fold_prepare,.commit = fold_commit,.finish = fold_finish,
};

void
sift_col_delta_fold_install(void)
{
	sift_compact_fold = &col_delta_fold;
}

#include "table/f2/col_delta/gc.h"

/* Retire unused records and freeze settled index patches. Reports whether the chain is empty. */
SiftColDeltaGc
sift_col_delta_gc(Relation rel, uint64 part_id, const uint8 *key_lo, FullTransactionId oldest_fx)
{
	SiftPartitionEntry e;
	Trail		t;
	SiftColDeltaPageSource src = {.ctx = &t,.page = trail_page};
	SiftColDeltaCompactPlan plan;
	SiftPartDesc *parts;
	SiftXidHorizonCache hc;
	SiftColDeltaHorizon hz = {.ctx = &hc,.status = sift_col_delta_horizon_status};
	uint64	   *live;
	int			nparts;
	bool		gone = false;
	uint64		before = sift_xlog_pages_written;

	if (!sift_part_lock_acquire(rel, part_id, SIFT_PART_COMPACT, ExclusiveLock, true))
		return (SiftColDeltaGc) {0};
	sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	e = sift_col_delta_fresh_entry(rel, part_id, key_lo);
	if (trail_open(&t, rel, &e, NULL))
	{
		src.npages = t.npages;
		parts = sift_manifest_read_parts(rel, &e, &nparts);
		live = sift_col_delta_sorted_gens(parts, nparts);
		sift_xid_horizon_init(&hc, oldest_fx);
		if (rel->rd_rel->relkind == RELKIND_INDEX)
			sift_col_delta_freeze_plan(&src, live, nparts, &hz, &plan);
		else
			sift_col_delta_compact_stream(&src, NULL, 0, live, nparts, &hz, UINT32_MAX, &plan);
		gone = plan.ncarry == 0;
		if (gone)
		{
			int			nrelease;
			SiftExtent *release = trail_extents(&t, &nrelease);

			sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = part_id,.key_lo = e.key_lo,.set_col_delta = true,.new_col_delta = sift_col_delta_anchor_none(),.release = release,.nrelease = nrelease,.struct_release = t.dir_blks,.nstruct_release = t.ndir});
			pfree(release);
		}
		else if (FullTransactionIdIsValid(plan.stripped))
			replace_segment(rel, &e, &t, &src, &plan, sift_col_delta_anchor_none());
		else if (plan.ndropped > 0)
			shrink_chain(rel, &e, &t, &src, &plan, live, nparts, &hz);
		sift_col_delta_compact_plan_free(&plan);
		trail_free(&t);
		pfree(live);
		pfree(parts);
	}
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	sift_part_lock_release(rel, part_id, SIFT_PART_COMPACT, ExclusiveLock);
	return (SiftColDeltaGc) {.gone = gone,.bytes_written = (sift_xlog_pages_written - before) * BLCKSZ};
}

FullTransactionId
sift_col_delta_min_xid(Relation rel, const SiftPartitionEntry *entry)
{
	Trail		t;
	FullTransactionId lo;

	if (!trail_open(&t, rel, entry, NULL)) return InvalidFullTransactionId;
	lo = t.min_xid;
	trail_free(&t);
	return lo;
}

typedef struct FoldDensity
{
	uint64		gen;
	uint64		bytes;
	uint64		patches;
	uint64		remaps;
} FoldDensity;

static int
denser_first(const void *a, const void *b)
{
	const FoldDensity *x = a, *y = b;
	double		left = (double) x->patches * y->bytes;
	double		right = (double) y->patches * x->bytes;

	if (left != right)
		return left > right ? -1 : 1;
	if (x->remaps != y->remaps)
		return x->remaps > y->remaps ? -1 : 1;
	return sift_cmp_u64(&x->gen, &y->gen);
}

int
sift_col_delta_fold_gens(Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, FullTransactionId horizon, bool fold_short, uint64 *gens, int ngens)
{
	sift_phase_visit(sift_resource_id(table_delta_maintenance, col_delta_fold_gens_visits, count));
	SiftColDeltaAnchor anchor = sift_manifest_read_col_delta(rel, entry);
	Trail		t;
	SiftXidHorizonCache hc;
	SiftColDeltaHorizon hz = {.ctx = &hc,.status = sift_col_delta_horizon_status};
	SiftU64Set	listed;

	/* STOR[STOR-TBL-09]: routine maintenance batches small changes before rewriting a part */
	if (!fold_short && !sift_f2_fold_due(rel, anchor, entry->total_bytes))
		return ngens;
	if (!trail_open_anchor(&t, rel, entry->part_id, anchor, NULL)) return ngens;
	uint64	   *live = sift_col_delta_sorted_gens(parts, nparts);
	SiftColDeltaPass *pass = sift_col_delta_pass_begin(live, nparts, live, nparts, &hz, UINT32_MAX);
	sift_xid_horizon_init(&hc, horizon);
	FoldDensity *rank = palloc0_array(FoldDensity, nparts);

	sift_u64set_init(&listed, nparts + ngens);
	for (int k = 0; k < ngens; k++) sift_u64set_add(&listed, gens[k]);
	for (int i = 0; i < nparts; i++)
	{
		int			k = sift_u64_lower_bound(live, nparts, parts[i].part_gen);

		rank[k].gen = parts[i].part_gen;
		rank[k].bytes = Max(parts[i].nbytes, 1);
		if (parts[i].ext_flags & SIFT_PART_EXT_REMOTE)
			sift_u64set_add(&listed, parts[i].part_gen);
	}
	for (int i = 0; i < t.npages; i++)
	{
		RecIter		it = trail_iter(&t, i);
		while (rec_next(&it))
			if (sift_col_delta_pass_class(pass, it.rec, it.seq, &(bool) {false}, &(FullTransactionId) {0}) == SIFT_CDC_FOLD)
			{
				FoldDensity *d = &rank[sift_u64_lower_bound(live, nparts, it.h.part_gen)];

				if ((it.h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) && it.h.ncols == 1)
					d->remaps += it.h.rec_bytes;
				else
					d->patches += it.h.rec_bytes;
			}
	}
	qsort(rank, nparts, sizeof(*rank), denser_first);
	for (int i = 0; i < nparts; i++)
		if ((rank[i].patches || rank[i].remaps) && sift_u64set_add(&listed, rank[i].gen))
			gens[ngens++] = rank[i].gen;
	pfree(rank);
	sift_u64set_free(&listed); sift_col_delta_pass_end(pass); pfree(live); trail_free(&t);
	return ngens;
}

#include "table/f2/col_delta/fold_test.h"
