/* A page's generation identifies its immutable predecessors. Index the low bit of
 * their count in a backend-local LRU cache, so an append merges older runs and
 * a probe clears one bit per run. Only page addresses are cached; visibility is
 * decided on every probe. */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "utils/rel.h"

#include "core/cache_lru.h"
#include "core/hash.h"
#include "core/page_io.h"
#include "core/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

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

typedef struct RunKey
{
	RelFileLocator locator;
	uint64		gen;
	BlockNumber blk;
	uint32		left;
} RunKey;

typedef struct RunEntry
{
	RunKey		key;
	SiftCacheLruNode node;
	PointRun   *run;
} RunEntry;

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

static void
run_drop(void *entry)
{
	RunEntry   *e = entry;

	if (e->run != NULL)
	{
		sift_cache_free(e->run);
		e->run = NULL;
	}
}

static SiftCacheLru run_lru;
static const SiftCacheKind run_kind = SIFT_CACHE_LRU_KIND("table_delta_point_runs", &run_lru);
static SiftCacheLru run_lru = SIFT_CACHE_LRU("sift cache col delta runs", RunKey, RunEntry, node, run_drop, &run_kind);

/* One posting per page for adjacent rows in a bitmap word, or remaps to the same heap block. visit_page checks the exact address. */
static uint32
tid_hash(uint64 tid)
{
	return (uint32) sift_fmix64(tid >> 16);
}

static uint32
row_hash(uint64 gen, uint32 granule, uint16 row)
{
	return (uint32) sift_fmix64(gen * SIFT_FIB64 + ((uint64) granule << 16 | (row / 64)));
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

static RunKey
run_key(PointRead *r, PointCursor cur)
{
	RunKey		key;

	memset(&key, 0, sizeof(key));
	key.locator = r->disk.rel->rd_locator;
	key.gen = cur.gen;
	key.blk = cur.blk;
	key.left = cur.left;
	return key;
}

static PointRun *
build_run(PointRead *r, PointCursor cur, const RunKey *key)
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
		uint32		last_row = 0, last_tid = 0;
		bool		have_tid = false;
		PointCursor next;

		CHECK_FOR_INTERRUPTS();
		next = read_data(r, cur.prev, cur.left);
		sift_col_delta_recs_init_hdrs(&it, sift_col_delta_page_first(r->page), sift_col_delta_page_end(r->page));
		while (sift_col_delta_recs_next(&it, &rec, &h))
		{
			SiftColDeltaMove mv;
			uint64		tid = sift_col_delta_decode_move(&it, rec, &h, &mv) ? mv.new_tid : 0;
			uint32		row = row_hash(h.part_gen, h.granule_id, h.row_ordinal);
			uint32		block = tid_hash(tid);
			bool		add_row = run->n == start || row != last_row;
			bool		add_tid = tid && (!have_tid || block != last_tid);
			Size		need = offsetof(PointRun, items) + (run->n + add_row + add_tid) * sizeof(Posting);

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
			if (add_row)
				run->items[run->n++] = (Posting) {row, cur.left, cur.prev};
			if (add_tid)
			{
				run->items[run->n++] = (Posting) {block, cur.left, cur.prev};
				have_tid = true;
				last_tid = block;
			}
			last_row = row;
		}
		run->next = cur = next;
		while (cur.left > stop)
		{
			RunKey		older = run_key(r, cur);
			RunEntry   *e = sift_cache_lru_find(&run_lru, &older);
			const PointRun *part;
			Size		need;

			if (e == NULL)
				break;
			part = e->run;
			need = offsetof(PointRun, items) + (run->n + part->n) * sizeof(Posting);
			if (need > limit)
				goto done;
			if (need > bytes)
			{
				bytes = Min(limit, Max(need, bytes * 2));
				run = repalloc(run, bytes);
			}
			memcpy(run->items + run->n, part->items, part->n * sizeof(Posting));
			run->n += part->n;
			run->next = cur = part->next;
			sift_cache_lru_remove(&run_lru, e);
		}
	}
done:
	qsort(run->items, run->n, sizeof(Posting), posting_cmp);
	if (run->n > 0)
	{
		Size		sz = offsetof(PointRun, items) + run->n * sizeof(Posting);

		if (sift_cache_room(sz))
		{
			PointRun   *copy = MemoryContextAlloc(sift_cache_lru_context(&run_lru), sz);
			RunEntry   *e;

			memcpy(copy, run, sz);
			PG_TRY();
			{
				e = sift_cache_lru_enter(&run_lru, key);
			}
			PG_CATCH();
			{
				sift_cache_free(copy);
				PG_RE_THROW();
			}
			PG_END_TRY();
			e->run = copy;
			if (!sift_cache_commit())
				sift_cache_lru_remove(&run_lru, e);
			while (sift_cache_cx_bytes(run_lru.cx) > sift_cache_scan_bytes() && sift_cache_lru_evict(&run_lru))
				;
		}
	}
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
	{
		sift_col_delta_collector_page(q->collector, sift_col_delta_page_hdr(r->page)->chain_pages);
		sift_col_delta_recs_init(&it, sift_col_delta_page_first(r->page), sift_col_delta_page_end(r->page));
	}
	else
		sift_col_delta_recs_init_hdrs(&it, sift_col_delta_page_first(r->page), sift_col_delta_page_end(r->page));
	while (sift_col_delta_recs_next(&it, &rec, &h))
	{
		SiftColDeltaMove mv;

		if (q->reverse)
		{
			if (!sift_col_delta_decode_move(&it, rec, &h, &mv) || mv.new_tid != t->tid)
				continue;
		}
		else
		{
			sift_phase_visit(sift_resource_id(table_delta_lookup, visit_page_records, count));
			if (h.part_gen != t->part_gen || h.granule_id != t->granule_id)
			{
				sift_col_delta_recs_skip_batch(&it);
				sift_phase_visit(sift_resource_id(table_delta_lookup, visit_page_batches_skipped, count));
				continue;
			}
			sift_phase_visit(sift_resource_id(table_delta_lookup, visit_page_granule_records, count));
			if (h.row_ordinal != t->row_ordinal)
				continue;
		}
		if (!q->ops->visible(q->ops->ctx, h.xmin, h.cid))
			continue;
		if (q->reverse)
			*t = (SiftColDeltaTarget) {mv.part_gen, mv.granule_id, mv.row_ordinal, t->tid};
		else if (q->collector)
			sift_col_delta_collect_record(q->collector, rec, &h);
		else
			t->tid = sift_col_delta_decode_move(&it, rec, &h, &mv) ? mv.new_tid : 0;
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
	RunKey		key = run_key(r, cur);
	RunEntry   *e = sift_cache_lru_find(&run_lru, &key);
	PointRun   *built = NULL;
	const PointRun *run;
	PointCursor next;

	if (e != NULL)
	{
		sift_cache_lru_touch(&run_lru, e);
		run = e->run;
	}
	else
		run = built = build_run(r, cur, &key);
	next = run->next;
	if (q)
		matches(r, run, q);
	if (built)
		pfree(built);
	return next;
}

void
sift_col_delta_index_pages(Relation rel, uint32 part_id, BlockNumber head, int added)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, col_delta_index_pages_visits, count));
	PointRead	r = {.disk = {.rel = rel,.part_id = part_id}};
	PointCursor cur;
	int			stop;

	if (sift_cache_limit_bytes() == 0)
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
	bool		indexed = tv->col_delta.npages > SIFT_CDDIR_FLAT_PAGES && sift_cache_limit_bytes() > 0;
	BlockNumber head_blk = InvalidBlockNumber;
	PointCursor cur;

	r.reader = sift_col_delta_disk_reader(&r.disk);
	if (!q.reverse && tv->col_delta.npages > 0 &&
		(tv->cd_entries != NULL || (tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0))
	{
		const SiftColDeltaDirEntry *ent = tv->cd_entries;
		const SiftCdCoverage *cov = tv->cd_cov;
		uint32		ncov = tv->ncd_cov;
		bool		cov_complete = tv->cd_cov_complete;
		SiftColDeltaDirEntry *owned_ent = NULL;
		SiftCdCoverage *owned_cov = NULL;
		int			nent = tv->col_delta.npages;
		bool		handled = false;

		if (ent == NULL)
		{
			BlockNumber *dir_blks = NULL;
			int			ndir = 0;
			const char *why = sift_cddir_chain_entries_cov(&tv->col_delta, &r.reader, &owned_ent,
														   &owned_cov, &ncov, &cov_complete, &dir_blks, &ndir);

			sift_f2_cddir_handle_error(rel, &tv->col_delta, part_id, ver, dir_blks, why);
			ent = owned_ent;
			cov = owned_cov;
		}
		head_blk = ent[nent - 1].blkno;
		if (cov_complete)
		{
			if (!sift_cddir_cov_granule_dirty(cov, ncov, target->part_gen, target->granule_id))
			{
#ifdef SIFT_TESTING
				sift_test_cddir_v2_neg_hits++;
#endif
				handled = true;
			}
			else
			{
				SiftColDeltaPrune prune = {
					.part_gen = target->part_gen,
					.by_granule = true,
					.granule_lo = target->granule_id,
					.granule_hi = target->granule_id,
					.attnum_bloom = collector != NULL ? 0 : sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP),
				};
				uint8	   *wanted = palloc0((Size) nent);
				int			keep = 0;

				(void) sift_cddir_cov_mark_pages(cov, ncov, target->part_gen, true,
												 target->granule_id, target->granule_id, wanted, nent);
				for (int i = 0; i < nent; i++)
				{
					if (wanted[i] && sift_cddir_entry_wanted(&ent[i], &prune))
						keep++;
					else
						wanted[i] = 0;
				}
				if (keep == 0)
				{
#ifdef SIFT_TESTING
					sift_test_cddir_v2_neg_hits++;
#endif
					handled = true;
				}
				else if (!indexed || keep <= SIFT_CDDIR_FLAT_PAGES)
				{
					r.page = palloc(BLCKSZ);
					for (int i = nent - 1; i >= 0 && !answered(&q); i--)
					{
						if (!wanted[i])
							continue;
						CHECK_FOR_INTERRUPTS();
						read_data(&r, ent[i].blkno, (uint32) (i + 1));
						visit_page(&r, &q);
					}
					pfree(r.page);
					r.page = NULL;
					handled = true;
				}
				pfree(wanted);
			}
		}
		if (owned_ent != NULL)
			pfree(owned_ent);
		if (owned_cov != NULL)
			pfree(owned_cov);
		if (handled)
			return;
	}
	q.hash = q.reverse ? tid_hash(target->tid) : row_hash(target->part_gen, target->granule_id, target->row_ordinal);
	r.page = palloc(BLCKSZ);
	cur = read_data(&r, head_blk != InvalidBlockNumber ? head_blk : sift_col_delta_data_head(&r.disk, tv), tv->col_delta.npages);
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
