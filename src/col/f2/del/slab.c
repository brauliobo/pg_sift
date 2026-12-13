/*
 * col/f2/del/slab.c - see f2_del_slab.h.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "core/limits.h"

#include "col/f2/del/slab.h"

static bool
has_tid(const uint64 *v, uint32 n, uint64 tid)
{
	uint32		lo = sift_u64_lower_bound(v, n, tid);

	return lo < n && v[lo] == tid;
}

int
sift_del_slab_hits(const uint64 *sorted_tids, uint32 nrefs, const SiftPendDelRec *recs, int n, bool *hit)
{
	int			nhit = 0;

	for (int i = 0; i < n; i++)
	{
		hit[i] = (recs[i].tid & SIFT_PD_TID_SUCC) == 0 && has_tid(sorted_tids, nrefs, recs[i].tid & SIFT_PD_TID_MASK);
		nhit += hit[i];
	}
	return nhit;
}

bool
sift_l0_grace_due(uint32 rows, uint32 pages, bool inserters_settled)
{
	return rows >= sift_limit(l0_slab_flush_rows, SIFT_L0_SLAB_FLUSH_ROWS) / 2 || pages >= SIFT_L0_GRACE_PAGES || inserters_settled;
}

#ifndef SIFT_S49_STANDALONE

#include "col/f2/f2.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/vacuum/run.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/xid_cache.h"
#include "storage/lmgr.h"

static int
tid_cmp(const void *a, const void *b)
{
	uint64		x = *(const uint64 *) a,
				y = *(const uint64 *) b;

	return x < y ? -1 : x > y;
}

/* The deletes of a hit whose deleter committed before every snapshot: the version they name is dead to all, and is the set the flush leaves out */
static SiftPendDelIndex *
settled_deletes(const SiftPendDelRec *recs, int n, const bool *hit, bool *settled, int *nsettled)
{
	SiftXidHorizonCache hc;
	uint64	   *tids = palloc(Max(n, 1) * sizeof(uint64));
	SiftPendDelIndex *px;

	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	*nsettled = 0;
	for (int i = 0; i < n; i++)
	{
		settled[i] = hit[i] && TransactionIdIsNormal(recs[i].xmax) && sift_xid_horizon_status(&hc, recs[i].xmax) == SIFT_H_COMMITTED_OLD;
		if (settled[i])
			tids[(*nsettled)++] = recs[i].tid & SIFT_PD_TID_MASK;
	}
	px = *nsettled > 0 ? sift_pdel_idx_build(tids, *nsettled) : NULL;
	pfree(tids);
	return px;
}

/*
 * The addresses the slab names, ascending: the references of a slab of them (a chain or a directory) as they are, not resolved against the heap, whose versions a VACUUM deletes
 * are the ones no snapshot sees any more; the rows of an inline slab
 */
static uint64 *
slab_tids(Relation rel, uint64 part_id, BlockNumber head, const SiftPartSpec *spec, uint32 *n)
{
	uint64	   *tids;

	if (sift_l0_slab_is_href(rel, part_id, head))
	{
		SiftL0HeapRef *refs = sift_l0_href_refs(rel, part_id, head, n);

		tids = palloc(Max(*n, 1) * sizeof(uint64));
		for (uint32 i = 0; i < *n; i++)
			tids[i] = sift_f2_tid(&refs[i].ctid);
		pfree(refs);
	}
	else
	{
		/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
		SiftRowBuf *rb = sift_rowbuf_new(spec);

		sift_l0_slab_read(rel, part_id, head, rb, spec, NULL, NULL, NULL);
		*n = (uint32) rb->n;
		tids = memcpy(palloc(Max(*n, 1) * sizeof(uint64)), rb->tid, *n * sizeof(uint64));
		sift_rowbuf_free(rb);
	}
	qsort(tids, *n, sizeof(uint64), tid_cmp);
	return tids;
}

bool
sift_slab_has_tid(Relation rel, uint64 part_id, BlockNumber head, const SiftPartSpec *spec, uint64 tid)
{
	uint32		n;
	uint64	   *tids = slab_tids(rel, part_id, head, spec, &n);
	bool		found = has_tid(tids, n, tid);

	pfree(tids);
	return found;
}

/* Some delete names a row of the slab: only then is the slab sorted into a part, so that the delete finds the row */
static bool
slab_holds_deleted(Relation rel, uint64 part_id, BlockNumber head, const SiftPartSpec *spec, const SiftPendDelRec *recs, int n)
{
	uint32		ntids;
	uint64	   *tids = slab_tids(rel, part_id, head, spec, &ntids);
	bool	   *hit = palloc(Max(n, 1) * sizeof(bool));
	int			nhit = sift_del_slab_hits(tids, ntids, recs, n, hit);

	pfree(tids);
	pfree(hit);
	return nhit > 0;
}

int
sift_del_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber tail, const SiftPendDelRec *recs, int n, bool *done)
{
	SiftHrefIo	h;
	const char *why;
	BlockNumber bad = InvalidBlockNumber,
			   *pages = NULL;
	uint32		nrefs,
				npages;
	SiftL0HeapRef *refs;
	uint64	   *tids;
	bool	   *hit,
			   *settled;
	int			nsettled;
	SiftPendDelIndex * volatile px = NULL;
	SiftRowBuf * volatile rb = NULL;
	SiftPartitionEntry entry;
	bool		have_entry = false;

	if (n == 0)
		return -1;
	if (sift_l0_slab_is_dir(rel, part_id, tail) || !sift_l0_slab_is_href(rel, part_id, tail))
		return slab_holds_deleted(rel, part_id, tail, spec, recs, n) ? SIFT_DEL_SLAB_BUSY : -1;
	sift_href_io_init(&h, rel, (uint32) part_id);
	refs = sift_l0_href_chain_read(&h.io, tail, &nrefs, &pages, &npages, &why, &bad);
	if (refs == NULL)
	{
		if (pages != NULL)
			pfree(pages);
		SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is damaged: %s.", bad, (uint32) part_id, why);
	}
	tids = palloc(Max(nrefs, 1) * sizeof(uint64));
	for (uint32 i = 0; i < nrefs; i++)
		tids[i] = sift_f2_tid(&refs[i].ctid);
	qsort(tids, nrefs, sizeof(uint64), tid_cmp);
	hit = palloc0(Max(n, 1) * sizeof(bool));
	settled = palloc0(Max(n, 1) * sizeof(bool));
	if (sift_del_slab_hits(tids, nrefs, recs, n, hit) == 0)
	{
		pfree(hit);
		pfree(settled);
		pfree(pages);
		pfree(refs);
		pfree(tids);
		return -1;
	}
	if (!sift_part_lock_acquire(rel, part_id, SIFT_PART_FLUSH, ExclusiveLock, true))
	{
		pfree(hit);
		pfree(settled);
		pfree(pages);
		pfree(refs);
		pfree(tids);
		return SIFT_DEL_SLAB_BUSY;
	}
	PG_TRY();
	{
		px = settled_deletes(recs, n, hit, settled, &nsettled);
		/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
		rb = sift_rowbuf_new(spec);
		sift_href_rows(rel, NULL, px, refs, nrefs, rb);
		sift_l0_slab_publish(rel, part_id, key_lo, spec, rb, pages, (int) npages, NULL);
		for (int i = 0; i < n; i++)
			done[i] |= settled[i];
		have_entry = sift_manifest_find_entry(rel, part_id, key_lo, &entry);
	}
	PG_FINALLY();
	{
		if (rb != NULL)
			sift_rowbuf_free(rb);
		if (px != NULL)
			sift_pdel_idx_free(px);
		pfree(hit);
		pfree(settled);
		pfree(pages);
		pfree(refs);
		pfree(tids);
		sift_part_lock_release(rel, part_id, SIFT_PART_FLUSH, ExclusiveLock);
	}
	PG_END_TRY();
	if (have_entry)
		sift_f2_maint_note_flushes(rel, &entry, 1);
	return nsettled;
}

typedef struct SlabGrace
{
	Relation	rel;
	FullTransactionId horizon;
	uint32		rows, pages;
	bool		settled;
} SlabGrace;

static void
slab_grace(void *arg, BlockNumber tail)
{
	sift_phase_visit(sift_resource_id(col_slab_grace, slab_grace_visits, count));
	SlabGrace  *g = arg;
	Buffer		buf = sift_blk_read(g->rel, tail, BUFFER_LOCK_SHARE);
	const SiftL0SlabPageData *hd = (const SiftL0SlabPageData *) SiftPageGetData(BufferGetPage(buf));

	g->rows += hd->chain_rows;
	g->pages += hd->chain_pages;
	g->settled &= (hd->flags & SIFT_L0_SLAB_HEAPREF) == 0 || FullTransactionIdPrecedes(hd->max_xid, g->horizon);
	UnlockReleaseBuffer(buf);
}

BlockNumber
sift_l0_slab_due(Relation rel, const SiftPartitionEntry *entry, FullTransactionId horizon)
{
	BlockNumber head = sift_part_l0_head(rel, entry);
	SlabGrace	g = {.rel = rel,.horizon = horizon,.settled = true};

	if (head == InvalidBlockNumber)
		return InvalidBlockNumber;
	sift_l0_slab_units(rel, entry->part_id, head, slab_grace, &g);
	return sift_l0_grace_due(g.rows, g.pages, g.settled) ? head : InvalidBlockNumber;
}

#endif
