/* A page's generation identifies its immutable predecessors. Index the low bit of
 * their count, so an append keeps the older runs and a probe clears one bit per
 * run. Only page addresses are shared. Visibility is decided on every probe. */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "utils/rel.h"

#include "core/hash.h"
#include "core/page_io.h"
#include "core/shm/block_cache.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"

typedef struct PointCursor
{
	uint64		gen;
	BlockNumber blk;
	BlockNumber prev;
	uint32		left;
} PointCursor;

typedef struct Posting
{
	uint32		hash;
	uint32		depth;
	BlockNumber blk;
} Posting;

typedef struct PointRun
{
	PointCursor next;
	uint32		n;
	Posting		items[FLEXIBLE_ARRAY_MEMBER];
} PointRun;

typedef struct PointQuery
{
	uint32		hash;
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

static uint32
row_hash(uint64 gen, uint32 granule, uint16 row)
{
	return (uint32) sift_fmix64(gen * SIFT_FIB64 + ((uint64) granule << 16 | row));
}

static int
posting_cmp(const void *a, const void *b)
{
	const Posting *x = a, *y = b;

	if (x->hash != y->hash)
		return x->hash < y->hash ? -1 : 1;
	return (int) y->depth - (int) x->depth;
}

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
	return (PointCursor) {SiftPageGetOpaque(r->page)->gen, blk, h->prev_blk, h->chain_pages - 1};
}

static uint64
remap_tid(const uint8 *rec, const SiftColDeltaEntryHdr *h)
{
	SiftColDeltaPatch col;

	if (h->ncols && sift_col_delta_decode_col(rec + sizeof(*h), rec + h->rec_bytes, &col) && col.attnum == SIFT_CD_ATT_TID_REMAP)
		return (uint64) col.val.i;
	return 0;
}

static SiftShmBlockKey
run_key(PointRead *r, PointCursor cur)
{
	SiftShmBlockKey key;

	sift_shm_block_key_init(&key, &r->disk.rel->rd_locator, cur.gen, cur.blk, cur.left, SIFT_SHM_BLK_RAW, SIFT_SHM_BLK_F_DELTA);
	return key;
}

static PointRun *
build_run(PointRead *r, PointCursor cur, const SiftShmBlockKey *key)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, build_run_visits, count));
	uint32		stop = cur.left & (cur.left - 1);
	Size		limit = Min((Size) work_mem * 1024 / 4, (Size) 1024 * 1024);
	Size		bytes = Min(limit, (Size) BLCKSZ);
	PointRun   *run = palloc(bytes);

	run->n = 0;
	run->next = cur;
	while (cur.left > stop)
	{
		SiftColDeltaRecs it;
		SiftColDeltaEntryHdr h;
		const uint8 *rec;
		uint32		start = run->n;
		PointCursor next;

		CHECK_FOR_INTERRUPTS();
		next = read_data(r, cur.prev, cur.left);
		sift_col_delta_recs_init(&it, sift_col_delta_page_first(r->page), sift_col_delta_page_end(r->page));
		while (sift_col_delta_recs_next(&it, &rec, &h))
		{
			uint64		tid = remap_tid(rec, &h);
			Size		need = offsetof(PointRun, items) + (run->n + 2) * sizeof(Posting);

			if (need > limit)
			{
				run->n = start;
				goto done;
			}
			if (need > bytes)
			{
				bytes = Min(limit, bytes * 2);
				run = repalloc(run, bytes);
			}
			run->items[run->n++] = (Posting) {row_hash(h.part_gen, h.granule_id, h.row_ordinal), cur.left, cur.prev};
			if (tid)
				run->items[run->n++] = (Posting) {(uint32) sift_fmix64(tid), cur.left, cur.prev};
		}
		run->next = cur = next;
		while (cur.left > stop)
		{
			SiftShmBlockKey older = run_key(r, cur);
			SiftShmBlockPin pin;
			const PointRun *part;
			Size		need;

			if (!sift_shm_block_cache_get(&older, &pin))
				break;
			part = pin.data;
			need = offsetof(PointRun, items) + (run->n + part->n) * sizeof(Posting);
			if (need > limit)
			{
				sift_shm_block_cache_unpin(&pin);
				goto done;
			}
			if (need > bytes)
			{
				bytes = Min(limit, Max(need, bytes * 2));
				run = repalloc(run, bytes);
			}
			memcpy(run->items + run->n, part->items, part->n * sizeof(Posting));
			run->n += part->n;
			run->next = cur = part->next;
			sift_shm_block_cache_unpin(&pin);
		}
	}
done:
	qsort(run->items, run->n, sizeof(Posting), posting_cmp);
	if (run->n)
		sift_shm_block_cache_put(key, run, offsetof(PointRun, items) + run->n * sizeof(Posting), 0, 0, NULL);
	return run;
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

static void
matches(PointRead *r, const PointRun *run, PointQuery *q)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, matches_visits, count));
	uint32		lo = 0, hi = run->n;
	BlockNumber last = InvalidBlockNumber;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (run->items[mid].hash < q->hash)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (; lo < run->n && run->items[lo].hash == q->hash && !answered(q); lo++)
	{
		const Posting *item = &run->items[lo];

		if (item->blk != last)
		{
			CHECK_FOR_INTERRUPTS();
			read_data(r, item->blk, item->depth);
			visit_page(r, q);
			last = item->blk;
		}
	}
}

static PointCursor
probe_run(PointRead *r, PointCursor cur, PointQuery *q)
{
	SiftShmBlockKey key = run_key(r, cur);
	SiftShmBlockPin pin;
	PointRun   *built = NULL;
	const PointRun *run;
	PointCursor next;

	if (sift_shm_block_cache_get(&key, &pin))
		run = pin.data;
	else
		run = built = build_run(r, cur, &key);
	next = run->next;
	if (q)
		matches(r, run, q);
	if (built)
		pfree(built);
	else
		sift_shm_block_cache_unpin(&pin);
	return next;
}

void
sift_col_delta_index_pages(Relation rel, uint32 part_id, BlockNumber head, int added)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, col_delta_index_pages_visits, count));
	PointRead	r = {.disk = {.rel = rel,.part_id = part_id}};
	PointCursor cur;
	int			stop;

	if (!sift_shm_block_cache_enabled())
		return;
	r.reader = sift_col_delta_disk_reader(&r.disk);
	r.page = palloc(BLCKSZ);
	cur = read_data(&r, head, 0);
	stop = (int) cur.left - added;
	while ((int) cur.left > Max(stop, 0))
	{
		PointCursor next = probe_run(&r, cur, NULL);

		if (next.left == cur.left)
			break;
		cur = next;
	}
	pfree(r.page);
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
	bool		indexed = tv->col_delta.npages > SIFT_CDDIR_FLAT_PAGES && sift_shm_block_cache_enabled();
	PointCursor cur;

	q.hash = q.reverse ? (uint32) sift_fmix64(target->tid) : row_hash(target->part_gen, target->granule_id, target->row_ordinal);
	r.reader = sift_col_delta_disk_reader(&r.disk);
	r.page = palloc(BLCKSZ);
	cur = read_data(&r, sift_col_delta_data_head(&r.disk, tv), tv->col_delta.npages);
	visit_page(&r, &q);
	while (cur.left && !answered(&q))
	{
		PointCursor next = indexed ? probe_run(&r, cur, &q) : cur;

		if (next.left == cur.left)
		{
			CHECK_FOR_INTERRUPTS();
			next = read_data(&r, cur.prev, cur.left);
			visit_page(&r, &q);
		}
		cur = next;
	}
	pfree(r.page);
}
