/*
 * table/f2/col_delta/watch.c - what a cache of the records of a column delta chain remembers of the chain it has read, and how it reads what the chain gained (f2_col_delta.h).
 *
 * Only the newest page can grow in place. Its block, generation, depth, link and record prefix identify the chain the watch has read. A fold or rewrite allocates pages of other generations.
 *
 * check-memory: allow-allocs each read holds a page buffer, the blocks of the directory pages from the watched page on and the entries of a flat chain (at most SIFT_CDDIR_FLAT_PAGES)
 */
#include "postgres.h"

#include "miscadmin.h"
#include "port/pg_crc32c.h"
#include "utils/memutils.h"

#include "core/page_io.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"

void
sift_col_delta_watch_reset(SiftColDeltaWatch *w)
{
	w->npages = 0;
}

/* The checksum of the first used bytes of the records of a page */
static uint32
records_sum(const char *page, uint32 used)
{
	const uint8 *first = sift_col_delta_page_first(page);
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, first, (const uint8 *) SiftPageGetData(page) + used - first);
	FIN_CRC32C(crc);
	return crc;
}

/* The page as seen to byte used of its data */
static SiftColDeltaHeadSeen
head_seen_to(const char *page, uint32 used)
{
	return (SiftColDeltaHeadSeen) {.gen = SiftPageGetOpaque((Page) page)->gen,.used = used,.sum = records_sum(page, used),
								   .chain_pages = sift_col_delta_page_hdr(page)->chain_pages,.prev_blk = sift_col_delta_page_hdr(page)->prev_blk};
}

/* The newest page of the watch as the chain has it now: the same page (its generation, depth and link), and its records the ones it held */
static bool
same_head(const SiftColDeltaHeadSeen *held, const char *now)
{
	const SiftColDeltaPageData *b = sift_col_delta_page_hdr(now);

	return held->gen == SiftPageGetOpaque((Page) now)->gen && held->chain_pages == b->chain_pages && held->prev_blk == b->prev_blk && SiftPageGetUsed(now) >= held->used &&
		records_sum(now, held->used) == held->sum;
}

static bool
read_page(const SiftColDeltaPageReader *reader, BlockNumber blk, char *dst)
{
	return reader->read(reader->ctx, blk, dst) == NULL && sift_col_delta_page_check(dst) == NULL;
}

/* A page the prune leaves out because of the attributes it patches (not because it is of another part): what the watch will not have seen of the chain */
static bool
left_out(const SiftColDeltaPrune *prune, const SiftColDeltaDirEntry *e)
{
	if (prune == NULL || sift_cddir_entry_wanted(e, prune))
		return false;
	return prune->part_gen == 0 || e->part_gen == 0 || e->part_gen == prune->part_gen;
}

/* A read of the chain from the newest page the watch has seen on, oldest first: each page the prune does not leave out is read into r->last and visited */
typedef struct WatchWalk
{
	const SiftColDeltaPageReader *reader;
	const SiftColDeltaAnchor *a;
	const SiftColDeltaWatch *w;
	const SiftColDeltaPrune *prune;
	SiftColDeltaPageVisit visit;
	void	   *arg;
	SiftColDeltaWatchRead *r;
	BlockNumber prev;			/* the block of the entry walked before */
} WatchWalk;

static bool
visit_page(WatchWalk *ww, BlockNumber blk, uint32 from_used)
{
	ww->r->last_blk = blk;
	return ww->visit(ww->arg, blk, ww->r->last, from_used);
}

static bool
watch_read_head(WatchWalk *ww)
{
	return read_page(ww->reader, ww->w->blk, ww->r->last) && same_head(&ww->w->head, ww->r->last) && visit_page(ww, ww->w->blk, ww->w->head.used);
}

static const char *
walk_entry(void *arg, int i, const SiftColDeltaDirEntry *e)
{
	WatchWalk  *ww = arg;
	BlockNumber prev = ww->prev;
	bool		ok;

	ww->prev = e->blkno;
	if (i < ww->w->npages)
		ok = e->blkno == ww->w->blk && watch_read_head(ww);
	else if (i < ww->a->npages - 1 && !sift_cddir_entry_wanted(e, ww->prune))
	{
		if (left_out(ww->prune, e))
			ww->r->skipped_bloom |= e->attnum_bloom;
		return NULL;
	}
	else
		ok = read_page(ww->reader, e->blkno, ww->r->last) && sift_col_delta_check_link(ww->r->last, i + 1, prev) == NULL && visit_page(ww, e->blkno, 0);
	return ok ? NULL : "the chain is not the one the watch saw";
}

/* The pages its directory lists, one directory page in memory at a time */
static bool
walk_dir(WatchWalk *ww, int start, const SiftColDeltaDirEntry *entries)
{
	BlockNumber *dir_blks;
	int			ndir;
	const char *why;

	if (entries != NULL)
	{
		for (int i = start; i < ww->a->npages; i++)
			if (walk_entry(ww, i, &entries[i]) != NULL)
				return false;
		return true;
	}
	why = sift_cddir_chain_blocks(ww->a, ww->reader, start, &dir_blks, &ndir);

	if (why != NULL)
		return false;
	why = sift_cddir_chain_walk(ww->a, ww->reader, start, dir_blks, ndir, walk_entry, ww);
	pfree(dir_blks);
	return why == NULL;
}

/* The pages of a flat chain, found by their links from the newest */
static bool
walk_flat(WatchWalk *ww, int start)
{
	SiftColDeltaDirEntry *ent = palloc(sizeof(SiftColDeltaDirEntry) * (ww->a->npages - start));
	BlockNumber blk = ww->a->delta_head_blkno;
	bool		ok = true;

	for (int i = ww->a->npages - 1; i >= start && ok; i--)
	{
		ok = read_page(ww->reader, blk, ww->r->last);
		if (ok)
		{
			ent[i - start] = sift_cddir_entry_of_page(blk, ww->r->last);
			blk = sift_col_delta_page_hdr(ww->r->last)->prev_blk;
		}
	}
	for (int i = start; i < ww->a->npages && ok; i++)
		ok = walk_entry(ww, i, &ent[i - start]) == NULL;
	pfree(ent);
	return ok;
}

/* A manifest entry and PartTail anchor name a chain; shrink_chain/GC swaps tail_blk and delta_head_blkno. */
bool
sift_col_delta_watch_matches(const SiftColDeltaWatch *w, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a)
{
	return w->npages == (int) a->npages && w->manifest_blk == entry->manifest_blk &&
		w->manifest_gen == entry->manifest_gen &&
		w->tail_blk == sift_partentry_disk_tail_blk(entry) &&
		w->delta_head_blkno == a->delta_head_blkno;
}

bool
sift_col_delta_watch_read(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a,
						  const SiftColDeltaDirEntry *entries, uint64 manifest_ver, const SiftColDeltaWatch *w, const SiftColDeltaPrune *prune, SiftColDeltaPageVisit visit, void *arg,
						  SiftColDeltaWatchRead *r)
{
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) entry->part_id,.snap_manifest_ver = manifest_ver};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	WatchWalk	ww = {.reader = &reader,.a = a,.w = w,.prune = prune,.visit = visit,.arg = arg,.r = r,.prev = InvalidBlockNumber};
	int			start = Max(w->npages - 1, 0);
	bool		ok;
	BlockNumber tail_blk = sift_partentry_disk_tail_blk(entry);

	*r = (SiftColDeltaWatchRead) {
		.manifest_blk = entry->manifest_blk,
		.manifest_gen = entry->manifest_gen,
		.tail_blk = tail_blk,
		.delta_head_blkno = a->delta_head_blkno,
	};
	if (!sift_col_delta_anchor_sane(a) || !sift_col_delta_anchor_has_chain(a) || a->npages < w->npages ||
		(w->npages > 0 && w->tail_blk != tail_blk))
		return false;
	r->last = palloc(BLCKSZ);
	if (sift_col_delta_watch_matches(w, entry, a))
		ok = watch_read_head(&ww);
	else
		ok = (a->flags & SIFT_CDLA_INDEXED_DIR) != 0 ? walk_dir(&ww, start, entries) : walk_flat(&ww, start);
	if (!ok)
		sift_col_delta_watch_release(r);
	return ok;
}

void
sift_col_delta_watch_cover(SiftColDeltaWatch *w, const SiftColDeltaWatchRead *r, int npages, BlockNumber blk, const char *head, uint32 used)
{
	w->blk = blk;
	w->manifest_blk = r->manifest_blk;
	w->manifest_gen = r->manifest_gen;
	w->tail_blk = r->tail_blk;
	w->delta_head_blkno = r->delta_head_blkno;
	w->head = head_seen_to(head, used);
	w->npages = npages;
}

void
sift_col_delta_watch_set(SiftColDeltaWatch *w, const SiftColDeltaAnchor *a, const SiftColDeltaWatchRead *r)
{
	sift_col_delta_watch_cover(w, r, a->npages, r->last_blk, r->last, SiftPageGetUsed(r->last));
}

void
sift_col_delta_watch_release(SiftColDeltaWatchRead *r)
{
	if (r->last != NULL)
		pfree(r->last);
	*r = (SiftColDeltaWatchRead) {0};
}

const char *
sift_col_delta_walk_reverse(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaReversePage visit, void *arg)
{
	PGAlignedBlock dir, data;
	BlockNumber head = anchor->delta_head_blkno;
	bool		indexed = (anchor->flags & SIFT_CDLA_INDEXED_DIR) != 0;
	BlockNumber prev = indexed ? InvalidBlockNumber : head;

	for (int depth = anchor->npages; depth > 0;)
	{
		int			lo = 0;
		int			hi = depth;
		const SiftColDeltaDirEntry *entries = NULL;
		const char *why;

		if (indexed)
		{
			if (head == InvalidBlockNumber)
				return "the directory of a chain is shorter than its anchor says";
			why = reader->read_dir(reader->ctx, head, dir.data);
			if (why == NULL)
				why = sift_cddir_page_span(dir.data, anchor->npages, depth == anchor->npages, &lo, &hi);
			if (why != NULL)
				return why;
			if (hi != depth)
				return "a page of the directory does not hold the pages its anchor counts";
			entries = sift_cddir_page_entries(dir.data);
			head = sift_cddir_page_hdr(dir.data)->next_dir_blk;
			if (depth == anchor->npages)
				prev = entries[hi - lo - 1].blkno;
		}
		for (; depth > lo; depth--)
		{
			CHECK_FOR_INTERRUPTS();
			if (prev == InvalidBlockNumber || (indexed && prev != entries[depth - lo - 1].blkno))
				return "a column delta page does not match its chain";
			why = reader->read(reader->ctx, prev, data.data);
			if (why == NULL)
				why = sift_col_delta_page_check(data.data);
			if (why != NULL)
				return why;
			prev = sift_col_delta_page_hdr(data.data)->prev_blk;
			why = sift_col_delta_check_link(data.data, depth, depth == 1 ? InvalidBlockNumber : prev);
			if (why != NULL)
				return why;
			visit(arg, data.data, depth);
		}
	}
	return indexed && head != InvalidBlockNumber ? "the directory of a chain is longer than its anchor says" : NULL;
}
