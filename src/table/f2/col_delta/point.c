/* Point lookups over column-delta page chains read directly through PostgreSQL shared_buffers. */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "utils/rel.h"

#include "core/page_io.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"

typedef struct PointCursor
{
	BlockNumber prev;
	uint32		left;
} PointCursor;

typedef struct PointQuery
{
	bool		reverse;
	SiftColDeltaTarget *target;
	const SiftColDeltaOps *ops;
	SiftColDeltaCollector *collector;
} PointQuery;

typedef struct PointRead
{
	SiftColDeltaDiskReader disk;
	SiftColDeltaPageReader reader;
	char	   *page;
} PointRead;

static PointCursor
read_data(PointRead *r, BlockNumber blk, uint32 depth)
{
	const char *why = r->reader.read(r->reader.ctx, blk, r->page);
	const SiftColDeltaPageData *h = sift_col_delta_page_hdr(r->page);

	if (!why)
		why = sift_col_delta_page_check(r->page);
	if (why)
		SIFT_CORRUPT(r->disk.rel, "%s (block %u).", why, blk);
	if ((depth && h->chain_pages != depth) || (h->chain_pages == 1) != (h->prev_blk == InvalidBlockNumber))
		SIFT_CORRUPT(r->disk.rel, "Invalid column delta link at block %u.", blk);
	return (PointCursor) {h->prev_blk, h->chain_pages - 1};
}

static uint64
remap_tid(const uint8 *rec, const SiftColDeltaEntryHdr *h)
{
	SiftColDeltaPatch col;

	if (h->ncols && sift_col_delta_decode_col(rec + sizeof(*h), rec + h->rec_bytes, &col) && col.attnum == SIFT_CD_ATT_TID_REMAP)
		return (uint64) col.val.i;
	return 0;
}

static void
visit_page(PointRead *r, PointQuery *q)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, visit_page_visits, count));
	SiftColDeltaTarget *t = q->target;
	SiftColDeltaRecs it;
	SiftColDeltaEntryHdr h;
	const uint8 *rec;

	if (q->collector)
		sift_col_delta_collector_page(q->collector, sift_col_delta_page_hdr(r->page)->chain_pages);
	sift_col_delta_recs_init(&it, sift_col_delta_page_first(r->page), sift_col_delta_page_end(r->page));
	while (sift_col_delta_recs_next(&it, &rec, &h))
	{
		if (q->reverse ? remap_tid(rec, &h) != t->tid :
			h.part_gen != t->part_gen || h.granule_id != t->granule_id || h.row_ordinal != t->row_ordinal)
			continue;
		if (!q->ops->visible(q->ops->ctx, h.xmin, h.cid))
			continue;
		if (q->reverse)
			*t = (SiftColDeltaTarget) {h.part_gen, h.granule_id, h.row_ordinal, t->tid};
		else if (q->collector)
			sift_col_delta_collect_record(q->collector, rec, &h);
		else
			t->tid = remap_tid(rec, &h);
	}
}

static bool
answered(const PointQuery *q)
{
	return q && !q->collector && (q->reverse ? q->target->part_gen : q->target->tid);
}

BlockNumber
sift_col_delta_data_head(SiftColDeltaDiskReader *disk, const SiftPartTailView *tv)
{
	const SiftColDeltaAnchor *a = &tv->col_delta;
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(disk);
	PGAlignedBlock page;
	int			lo, hi;
	const char *why;

	if (!(a->flags & SIFT_CDLA_INDEXED_DIR))
		return a->delta_head_blkno;
	if (tv->cd_entries)
		return tv->cd_entries[a->npages - 1].blkno;
	why = reader.read_dir(disk, a->delta_head_blkno, page.data);
	if (!why)
		why = sift_cddir_page_span(page.data, a->npages, true, &lo, &hi);
	if (why)
		SIFT_CORRUPT(disk->rel, "%s (partition %u).", why, disk->part_id);
	return sift_cddir_page_entries(page.data)[hi - lo - 1].blkno;
}

void
sift_col_delta_point(Relation rel, uint32 part_id, const SiftPartTailView *tv, uint64 ver,
					 SiftColDeltaTarget *target, const SiftColDeltaOps *ops, SiftColDeltaCollector *collector)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, col_delta_point_visits, count));
	PointRead	r = {.disk = {.rel = rel,.part_id = part_id,.snap_manifest_ver = ver}};
	PointQuery	q = {.target = target,.ops = ops,.collector = collector,.reverse = target->part_gen == 0};
	PointCursor cur;

	r.reader = sift_col_delta_disk_reader(&r.disk);
	r.page = palloc(BLCKSZ);
	cur = read_data(&r, sift_col_delta_data_head(&r.disk, tv), tv->col_delta.npages);
	visit_page(&r, &q);
	while (cur.left && !answered(&q))
	{
		CHECK_FOR_INTERRUPTS();
		cur = read_data(&r, cur.prev, cur.left);
		visit_page(&r, &q);
	}
	pfree(r.page);
}
