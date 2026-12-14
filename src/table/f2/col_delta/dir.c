/*
 * table/f2/col_delta/dir.c - the directory of a long column delta chain: its pages, the entries that tell a reader which data pages to read, and their I/O (f2_col_delta_dir.h).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "storage/bufmgr.h"

#include "col/f2/meta.h"
#include "core/errctx.h"
#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/shm/dsmreg.h"
#include "core/shm/manifest.h"
#include "core/sift.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/xlog.h"

bool
sift_cddir_entry_wanted(const SiftColDeltaDirEntry *e, const SiftColDeltaPrune *prune)
{
	if (prune == NULL)
		return true;
	if (prune->part_gen != 0 && e->part_gen != 0 && e->part_gen != prune->part_gen)
		return false;
	if (prune->by_granule && (e->granule_hi < prune->granule_lo || e->granule_lo > prune->granule_hi))
		return false;
	return prune->attnum_bloom == 0 || (e->attnum_bloom & prune->attnum_bloom) != 0;
}

static SiftColDeltaDirEntry
sift_cddir_entry_of_batch(BlockNumber blk, const SiftColDeltaBatch *b)
{
	return (SiftColDeltaDirEntry) {
		.blkno = blk,.nrecs = b->nentries,.part_gen = b->part_gen,.granule_lo = b->granule_lo,.granule_hi = b->granule_hi,.attnum_bloom = b->attnum_bloom,
		.flags = (uint16) (b->dir_flags | ((b->page_flags & SIFT_CDPG_LEAVES) == 0 ? SIFT_CDD_FLAG_TID_ONLY : 0)),
	};
}

SiftColDeltaDirEntry
sift_cddir_entry_of_page(BlockNumber blk, const char *page)
{
	SiftColDeltaBatch seen;
	sift_col_delta_page_summary(page, &seen);
	return sift_cddir_entry_of_batch(blk, &seen);
}

static void
entry_widen(SiftColDeltaDirEntry *e, const SiftColDeltaBatch *b)
{
	e->part_gen = e->part_gen == b->part_gen ? e->part_gen : 0;
	e->granule_lo = Min(e->granule_lo, b->granule_lo);
	e->granule_hi = Max(e->granule_hi, b->granule_hi);
	e->attnum_bloom |= b->attnum_bloom;
	e->nrecs += b->nentries;
	e->flags = (uint16) ((e->flags | b->dir_flags) & ~((b->page_flags & SIFT_CDPG_LEAVES) != 0 ? SIFT_CDD_FLAG_TID_ONLY : 0));
}

void
sift_cddir_page_init(Page page, uint64 gen, uint32 part_id, BlockNumber next_dir_blk, uint32 pages_before)
{
	SiftColDeltaDirHdr *h;
	sift_page_init_part(page, SIFT_PT_COL_DELTA_DIR, gen, part_id);
	h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	memset(h, 0, sizeof(*h));
	h->magic = SIFT_CDDIR_MAGIC;
	h->version = SIFT_CDDIR_VER;
	h->part_id = part_id;
	h->total_delta_pages = pages_before;
	h->next_dir_blk = next_dir_blk;
	h->chain_mask = InvalidBlockNumber;
	h->min_xid = h->max_xid = InvalidFullTransactionId;
	SiftPageSetUsed(page, sizeof(*h));
	sift_page_seal(page);
}

static void
page_widen_xids(SiftColDeltaDirHdr *h, FullTransactionId lo, FullTransactionId hi)
{
	if (!FullTransactionIdIsValid(lo))
		return;
	if (!FullTransactionIdIsValid(h->min_xid) || FullTransactionIdPrecedes(lo, h->min_xid))
		h->min_xid = lo;
	h->max_xid = sift_fxid_max(h->max_xid, hi);
}

void
sift_cddir_page_append_batch(Page page, const SiftColDeltaDirEntry *ents, int n, uint32 expect_prev_total, FullTransactionId min_xid, FullTransactionId max_xid)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	SIFT_INVARIANT(h->total_delta_pages == expect_prev_total && n > 0 && h->nentries + (uint32) n <= SIFT_CDDIR_MAX_ENTRIES,
				   "CDDIR append batch (%d entries at %u/%u) exceeds page bounds", n, h->nentries, h->total_delta_pages);
	sift_cddir_upgrade(page);
	h->chain_mask = sift_cddir_widen(h->chain_mask, ents, n);
	memcpy(SiftPageGetData(page) + sizeof(*h) + (Size) h->nentries * sizeof(*ents), ents, (Size) n * sizeof(*ents));
	h->nentries += (uint32) n;
	h->total_delta_pages += (uint32) n;
	page_widen_xids(h, min_xid, max_xid);
	SiftPageSetUsed(page, sizeof(*h) + (Size) h->nentries * sizeof(*ents));
	sift_page_seal(page);
}

void
sift_cddir_page_widen_last(Page page, const SiftColDeltaBatch *b)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	SiftColDeltaDirEntry *last = (SiftColDeltaDirEntry *) (SiftPageGetData(page) + sizeof(*h)) + (h->nentries - 1);
	sift_cddir_upgrade(page);
	h->chain_mask |= sift_cd_chain_mask(b->attnum_bloom);
	entry_widen(last, b);
	if (b->nentries > 0)
		page_widen_xids(h, b->min_xid, b->max_xid);
	sift_page_seal(page);
}

const char *
sift_cddir_page_check(const char *page)
{
	const SiftColDeltaDirHdr *h;
	if (!sift_page_layout_ok(page))
		return "a page of the directory is not laid out as a page of the index";
	if (SiftPageGetOpaque((Page) page)->type != SIFT_PT_COL_DELTA_DIR || SiftPageGetOpaque((Page) page)->flags != 0)
		return "a page of the directory is not a column delta directory page";
	if (SiftPageGetUsed(page) < sizeof(*h) || !sift_page_sum_ok((Page) page))
		return "a page of the directory does not match its checksum";
	h = sift_cddir_page_hdr(page);
	if (h->magic != SIFT_CDDIR_MAGIC || h->version != SIFT_CDDIR_VER || (h->flags & ~SIFT_CDDIR_CHAIN_MASK) != 0 || (h->flags == 0 && h->chain_mask != InvalidBlockNumber))
		return "a page of the directory has a header this format does not have";
	if (h->nentries < 1 || h->nentries > SIFT_CDDIR_MAX_ENTRIES || h->nentries > h->total_delta_pages || SiftPageGetUsed(page) != sizeof(*h) + (Size) h->nentries * sizeof(SiftColDeltaDirEntry))
		return "a page of the directory holds a count of entries it does not have room for";
	if ((h->total_delta_pages == h->nentries) != (h->next_dir_blk == InvalidBlockNumber))
		return "a page of the directory is not as deep as its links say";
	for (uint32 i = 0; i < h->nentries; i++)
	{
		const SiftColDeltaDirEntry *e = &sift_cddir_page_entries(page)[i];
		if ((sift_cd_chain_mask(e->attnum_bloom) & ~sift_cddir_prefix(h)) != 0)
			return "the column delta directory mask misses an entry";
		if (e->blkno == InvalidBlockNumber || (e->flags & ~SIFT_CDD_FLAGS_KNOWN) != 0 || e->granule_lo > e->granule_hi)
			return "an entry of the directory is not one of this format";
	}
	return NULL;
}

/* ---- reading ---- */

/* A vector of blocks that holds 4 and doubles when n (a power of two from 4 on) are in it */
static BlockNumber *
grow_blks(BlockNumber *v, int n)
{
	if (v == NULL)
		return palloc(sizeof(BlockNumber) * 4);
	return n >= 4 && (n & (n - 1)) == 0 ? repalloc(v, sizeof(BlockNumber) * 2 * n) : v;
}

/* The pages of the chain the entries of a directory page count, [*lo, *hi): newest head may grow in place past captured npages */
const char *
sift_cddir_page_span(const char *page, int npages, bool newest, int *lo, int *hi)
{
	const char *why = sift_cddir_page_check(page);
	const SiftColDeltaDirHdr *h;
	if (why != NULL)
		return why;
	h = sift_cddir_page_hdr(page);
	*lo = (int) h->total_delta_pages - (int) h->nentries;
	*hi = newest ? npages : (int) h->total_delta_pages;
	if ((newest ? (int) h->total_delta_pages < npages : (int) h->total_delta_pages != *hi) || *lo >= *hi || *lo < 0)
		return "a page of the directory does not hold the pages its anchor counts";
	return NULL;
}

static const char *
read_dir_chain(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start,
			   BlockNumber **dir_blks, int *ndir, SiftColDeltaDirEntry *entries)
{
	char	   *buf = palloc(BLCKSZ);
	BlockNumber blk = anchor->delta_head_blkno;
	const char *why = NULL;
	int			filled = anchor->npages;

	*dir_blks = NULL;
	*ndir = 0;
	while (filled > start && why == NULL)
	{
		int			lo;
		int			hi;
		CHECK_FOR_INTERRUPTS();
		why = blk == InvalidBlockNumber ? "the directory of a chain is shorter than its anchor says" : reader->read_dir(reader->ctx, blk, buf);
		if (why == NULL)
			why = sift_cddir_page_span(buf, anchor->npages, *ndir == 0, &lo, &hi);
		if (why == NULL && hi != filled)
			why = "a page of the directory does not hold the pages its anchor counts";
		if (why != NULL)
			break;
		*dir_blks = grow_blks(*dir_blks, *ndir);
		(*dir_blks)[(*ndir)++] = blk;
		if (entries != NULL)
			memcpy(entries + lo, sift_cddir_page_entries(buf), (hi - lo) * sizeof(*entries));
		filled = lo;
		blk = sift_cddir_page_hdr(buf)->next_dir_blk;
	}
	pfree(buf);
	if (why == NULL && start == 0 && blk != InvalidBlockNumber)
		why = "the directory of a chain is longer than its anchor says";
	if (why != NULL && *dir_blks != NULL)
	{
		pfree(*dir_blks);
		*dir_blks = NULL;
		*ndir = 0;
	}
	return why;
}

const char *
sift_cddir_chain_blocks(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start, BlockNumber **dir_blks, int *ndir)
{
	return read_dir_chain(anchor, reader, start, dir_blks, ndir, NULL);
}

const char *
sift_cddir_chain_walk(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start, const BlockNumber *dir_blks, int ndir, SiftCddirEntryVisit visit, void *arg)
{
	char	   *buf = palloc(BLCKSZ);
	const char *why = NULL;
	int			next = start;
	for (int k = ndir - 1; k >= 0 && why == NULL; k--)
	{
		int			lo;
		int			hi;
		CHECK_FOR_INTERRUPTS();
		why = reader->read_dir(reader->ctx, dir_blks[k], buf);
		if (why == NULL)
			why = sift_cddir_page_span(buf, anchor->npages, k == 0, &lo, &hi);
		if (why == NULL && (k == ndir - 1 ? lo > start || hi <= start : lo != next))
			why = "a page of the directory does not hold the pages its anchor counts";
		if (why != NULL)
			break;
		for (int i = Max(lo, start); i < hi && why == NULL; i++)
			why = visit(arg, i, &sift_cddir_page_entries(buf)[i - lo]);
		next = hi;
	}
	pfree(buf);
	return why;
}

const char *
sift_cddir_chain_entries(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir)
{
	SiftColDeltaDirEntry *ent = palloc(sizeof(*ent) * anchor->npages);
	const char *why = read_dir_chain(anchor, reader, 0, dir_blks, ndir, ent);

	if (why != NULL)
		pfree(ent);
	else
		*entries = ent;
	return why;
}

const char *
sift_cddir_read_entries(const SiftColDeltaDirEntry *ent, int n, const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, SiftColDeltaChain *out)
{
	const char *why = NULL;
	int			keep = 0;
	for (int i = 0; i < n; i++)
		keep += sift_cddir_entry_wanted(&ent[i], prune);
	/* MEM[MEM-TBL-15]: caller-scoped col_delta chain arena (the pages the prune keeps * 8 KB; freed by chain_free) */
	out->arena = palloc((Size) Max(keep, 1) * BLCKSZ);
	out->blks = palloc(sizeof(BlockNumber) * Max(keep, 1));
	out->nchain = n;
	for (int i = 0; i < n && why == NULL; i++)
	{
		char	   *dst = out->arena + (Size) out->npages * BLCKSZ;
		if (!sift_cddir_entry_wanted(&ent[i], prune))
			continue;
		CHECK_FOR_INTERRUPTS();
		why = reader->read(reader->ctx, ent[i].blkno, dst);
		if (why == NULL)
			why = sift_col_delta_page_check(dst);
		if (why == NULL)
			why = sift_col_delta_check_link(dst, i + 1, i == 0 ? InvalidBlockNumber : ent[i - 1].blkno);
		out->blks[out->npages++] = ent[i].blkno;
	}
	return why;
}

const char *
sift_cddir_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, SiftColDeltaChain *out)
{
	SiftColDeltaDirEntry *ent;
	const char *why = sift_cddir_chain_entries(anchor, reader, &ent, &out->dir_blks, &out->ndir);
	if (why != NULL)
		return why;
	why = sift_cddir_read_entries(ent, anchor->npages, reader, prune, out);
	pfree(ent);
	return why;
}

SiftExtent *
sift_col_delta_chain_extents(const SiftColDeltaChain *c, int *n)
{
	SiftExtent *x = palloc(sizeof(SiftExtent) * Max(c->npages + c->ndir, 1));
	Assert(c->npages == c->nchain);
	for (int i = 0; i < c->npages; i++)
		x[i] = (SiftExtent) {c->blks[i], 1};
	for (int i = 0; i < c->ndir; i++)
		x[c->npages + i] = (SiftExtent) {c->dir_blks[i], 1};
	*n = c->npages + c->ndir;
	return x;
}

static const char *
sift_cddir_promote_entries(BlockNumber head, int n, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry *entries, FullTransactionId *min_xid, FullTransactionId *max_xid)
{
	char	   *buf = palloc(BLCKSZ);
	const char *why = NULL;
	BlockNumber blk = head;
	for (int i = n - 1; i >= 0 && why == NULL; i--)
	{
		why = reader->read(reader->ctx, blk, buf);
		if (why == NULL)
			why = sift_col_delta_page_check(buf);
		if (why == NULL)
			why = sift_col_delta_check_link(buf, i + 1, i == 0 ? InvalidBlockNumber : sift_col_delta_page_hdr(buf)->prev_blk);
		if (why == NULL)
		{
			entries[i] = sift_cddir_entry_of_page(blk, buf);
			if (!FullTransactionIdIsValid(*min_xid) || FullTransactionIdPrecedes(sift_col_delta_page_hdr(buf)->min_xid, *min_xid))
				*min_xid = sift_col_delta_page_hdr(buf)->min_xid;
			*max_xid = sift_fxid_max(*max_xid, sift_col_delta_page_hdr(buf)->max_xid);
		}
		blk = sift_col_delta_page_hdr(buf)->prev_blk;
	}
	pfree(buf);
	return why;
}

/* ---- the writer of a chain on disk ---- */

static void
disk_track_blk(BlockNumber **blks, int *n, int *cap, BlockNumber blk)
{
	if (blk == InvalidBlockNumber)
		return;
	if (*n == *cap)
	{
		int			ncap = Max(8, *cap * 2);

		*blks = *blks != NULL ? repalloc(*blks, (Size) ncap * sizeof(BlockNumber)) : palloc((Size) ncap * sizeof(BlockNumber));
		*cap = ncap;
	}
	(*blks)[(*n)++] = blk;
}

static void
disk_free_tracked(SiftColDeltaDiskChain *d)
{
	if (d->alloc_blks != NULL)
	{
		pfree(d->alloc_blks);
		d->alloc_blks = NULL;
	}
	d->nalloc = d->alloc_cap = 0;
	if (d->replace_blks != NULL)
	{
		pfree(d->replace_blks);
		d->replace_blks = NULL;
	}
	d->nreplace = d->replace_cap = 0;
}

static void
disk_release_blks_quiet(Relation rel, const BlockNumber *blks, int n)
{
	SiftExtent * volatile ext = NULL;
	if (rel == NULL || n <= 0)
		return;
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		ext = palloc((Size) n * sizeof(SiftExtent));
		for (int i = 0; i < n; i++)
			ext[i] = (SiftExtent) {blks[i], 1};
		sift_fsm_release(rel, ext, n, InvalidFullTransactionId);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
	if (ext != NULL)
		pfree(ext);
	RESUME_INTERRUPTS();
}

void
sift_col_delta_disk_abort(SiftColDeltaDiskChain *d)
{
	if (d == NULL)
		return;
	if (!d->committed)
		disk_release_blks_quiet(d->rel, d->alloc_blks, d->nalloc);
	disk_free_tracked(d);
}

void
sift_col_delta_disk_finish(SiftColDeltaDiskChain *d)
{
	if (d == NULL)
		return;
	disk_release_blks_quiet(d->rel, d->replace_blks, d->nreplace);
	disk_free_tracked(d);
}

static void
disk_commit_anchor(void *ctx, const SiftColDeltaAnchor *a)
{
	SiftColDeltaDiskChain *d = ctx;
	SiftManifestEdit edit = {.part_id = d->entry->part_id,.key_lo = d->entry->key_lo,.set_col_delta = true,.new_col_delta = *a};
	SiftExtent *release = NULL;
	sift_newlog_end(&d->new_pages);
	if (d->capture != NULL)
		*d->capture = *a;
	else if (d->tail_committed)
	{
		d->tail_committed = false;
		d->committed = true;
		disk_free_tracked(d);
#ifdef SIFT_TESTING
		sift_shm_manifest_test_postwal_fault();
#endif
	}
	else
	{
		SiftPartTailView tv = {.tail_blk = d->tail_blk};

		if (d->tail_blk != InvalidBlockNumber)
			sift_part_tail_read(d->rel, d->entry, &tv);
		if (d->nreplace > 0)
		{
			release = palloc((Size) d->nreplace * sizeof(SiftExtent));
			for (int i = 0; i < d->nreplace; i++)
				release[i] = (SiftExtent) {d->replace_blks[i], 1};
			edit.release = release;
			edit.nrelease = d->nreplace;
		}
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "col_delta_dir_commit") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: col_delta dir commit failed (col_delta_dir_commit)")));	/* check-errors: allow */
#endif
		d->committed = false;
		edit.committed = &d->committed;
		sift_part_tail_commit_heads(d->rel, d->entry, &tv, &edit);
		if (release != NULL)
			pfree(release);
		disk_free_tracked(d);
		d->committed = false;
	}
}

/* The records of b that fit the newest page, appended to it in place; with whole, all of them or none */
static bool
append_in_place(SiftColDeltaDiskChain *d, BlockNumber head, BlockNumber dir_head, SiftColDeltaBatch *b, FullTransactionId next, bool whole)
{
	Relation	rel = d->rel;
	uint32		part_id = (uint32) d->entry->part_id;
	pg_atomic_uint64 *counter = sift_part_append_counter(&rel->rd_locator, part_id);
	Buffer		buf = sift_blk_read(rel, head, BUFFER_LOCK_EXCLUSIVE),
				dbuf = InvalidBuffer;
	Page		page = BufferGetPage(buf);
	SiftColDeltaBatch part = {0};
	const SiftColDeltaBatch *batch = b;
	uint32		room;

	sift_page_expect(rel, page, head, SIFT_PT_COL_DELTA, 0, part_id);
	if (!sift_page_sum_ok(page))
		SIFT_CORRUPT(rel, "Block %u of the column delta chain does not match its checksum.", head);
	d->chain_mask = sift_cd_prefix(sift_col_delta_page_hdr(page));
	room = (sift_col_delta_page_hdr(page)->flags & SIFT_CDPG_SEALED) != 0 ? 0 : SIFT_PAGE_PAYLOAD - SiftPageGetUsed(page);
	if (!whole && b->nbytes > room)
	{
		sift_col_delta_batch_split(b, room, next, &part);
		batch = &part;
	}
	if (batch->nentries == 0 || batch->nbytes > room)
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	if (dir_head != InvalidBlockNumber)
		dbuf = sift_blk_read(rel, dir_head, BUFFER_LOCK_EXCLUSIVE);
	sift_col_delta_xlog_append(rel, buf, dbuf, batch);
	d->chain_mask |= sift_cd_chain_mask(batch->attnum_bloom);
	(void) pg_atomic_fetch_add_u64(counter, 1);
	if (dbuf != InvalidBuffer)
		UnlockReleaseBuffer(dbuf);
	UnlockReleaseBuffer(buf);
	if (!whole)
		sift_col_delta_batch_free(batch == b ? b : &part);
	return true;
}

static bool
disk_append_head(void *ctx, BlockNumber head, BlockNumber dir_head, SiftColDeltaBatch *b, FullTransactionId next)
{
	SiftColDeltaDiskChain *d = ctx;

	if (d->capture != NULL && d->nalloc == 0)
	{
		d->chain_mask = PG_UINT32_MAX;
		return false;
	}
	return append_in_place(d, head, dir_head, b, next, false);
}

static BlockNumber sift_cddir_io_newest_data(Relation rel, uint32 part_id, BlockNumber dir_head);
static BlockNumber sift_cddir_io_promote(Relation rel, uint32 part_id, BlockNumber data_head, int npages);
static BlockNumber sift_cddir_io_add(Relation rel, uint32 part_id, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n, bool cow, BlockNumber tail_blk, BlockNumber **created_out, int *ncreated_out, bool *superseded, bool *tail_committed);

static bool
disk_has_alloc(const SiftColDeltaDiskChain *d, BlockNumber blk)
{
	for (int i = 0; i < d->nalloc; i++)
		if (d->alloc_blks[i] == blk)
			return true;
	return false;
}

static BlockNumber
disk_dir_data_head(void *ctx, BlockNumber dir_head)
{
	SiftColDeltaDiskChain  *d = ctx;

	return sift_cddir_io_newest_data(d->rel, (uint32) d->entry->part_id, dir_head);
}

bool
sift_col_delta_disk_append_in_place(SiftColDeltaDiskChain *d, const SiftColDeltaAnchor *a, SiftColDeltaBatch *b, FullTransactionId next)
{
	bool		indexed = (a->flags & SIFT_CDLA_INDEXED_DIR) != 0;
	uint16		flags = a->flags | sift_col_delta_anchor_flags_of(b->page_flags);

	if ((b->page_flags & SIFT_CDPG_LEAVES) != 0)
		flags &= (uint16) ~SIFT_CDLA_TID_ONLY;
	if (!sift_col_delta_anchor_has_chain(a) || flags != a->flags)
		return false;
	return append_in_place(d, indexed ? disk_dir_data_head(d, a->delta_head_blkno) : a->delta_head_blkno, indexed ? a->delta_head_blkno : InvalidBlockNumber, b, next, true);
}

static BlockNumber
disk_dir_promote(void *ctx, BlockNumber data_head, int npages)
{
	SiftColDeltaDiskChain *d = ctx;
	BlockNumber dir_blk;

	sift_newlog_end(&d->new_pages);
	dir_blk = sift_cddir_io_promote(d->rel, (uint32) d->entry->part_id, data_head, npages);
	disk_track_blk(&d->alloc_blks, &d->nalloc, &d->alloc_cap, dir_blk);
	return dir_blk;
}

static BlockNumber
disk_dir_add(void *ctx, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n)
{
	SiftColDeltaDiskChain *d = ctx;
	BlockNumber *created = NULL;
	int			ncreated = 0;
	bool		superseded = false;
	bool		published_dir = !disk_has_alloc(d, dir_head);
	bool		inplace_tail = published_dir && d->capture == NULL && d->tail_blk != InvalidBlockNumber;
	bool		cow = published_dir && !inplace_tail;
	BlockNumber new_head;

	sift_newlog_end(&d->new_pages);
	if (d->rel->rd_rel->relkind == RELKIND_INDEX)
		sift_col_delta_index_pages(d->rel, (uint32) d->entry->part_id, blks[n - 1], n);
	new_head = sift_cddir_io_add(d->rel, (uint32) d->entry->part_id, dir_head, blks, parts, n, cow,
								 inplace_tail ? d->tail_blk : InvalidBlockNumber, &created, &ncreated, &superseded, &d->tail_committed);
	for (int i = 0; i < ncreated; i++)
		disk_track_blk(&d->alloc_blks, &d->nalloc, &d->alloc_cap, created[i]);
	if (created != NULL)
		pfree(created);
	if (superseded)
		disk_track_blk(&d->replace_blks, &d->nreplace, &d->replace_cap, dir_head);
	return new_head;
}

static uint64
disk_reserve_gens(void *ctx, uint32 n)
{
	SiftColDeltaDiskChain  *d = ctx;
	uint64		first;

	if (d->gen_left < n)
		return sift_manifest_new_gen(d->rel, n);
	first = d->gen_next;
	d->gen_next += n;
	d->gen_left -= n;
	return first;
}

static BlockNumber
disk_new_page(void *ctx, const SiftColDeltaBatch *b, BlockNumber prev, uint16 depth, uint64 gen)
{
	SiftColDeltaDiskChain  *d = ctx;
	Relation	rel = d->rel;
	uint32		part_id = (uint32) d->entry->part_id;
	/* Beyond a flat index chain, limit the metadata footprint to the size of the indexed parts. */
	uint64 meta_limit = Min(SIFT_COL_DELTA_FOLD_MAX_PAGES, Max(SIFT_CDDIR_FLAT_PAGES, d->entry->total_bytes / BLCKSZ));
	bool data_page = rel->rd_rel->relkind == RELKIND_INDEX && depth > meta_limit;
	BlockNumber blk = data_page ? sift_fsm_alloc(rel, 1).start : sift_fsm_alloc_meta_page(rel);
	Page		page;
	SiftColDeltaPageData *h;

	disk_track_blk(&d->alloc_blks, &d->nalloc, &d->alloc_cap, blk);
	page = sift_newlog_page(&d->new_pages, blk);
	sift_col_delta_page_init(page, gen, part_id, prev, depth);
	h = (SiftColDeltaPageData *) SiftPageGetData(page);
	h->flags |= SIFT_CDPG_CHAIN_MASK;
	h->chain_mask = depth == 1 ? 0 : d->chain_mask;
	SIFT_INVARIANT(sift_col_delta_page_append(page, b), "a column delta batch of one page did not fit an empty page");
	d->chain_mask = h->chain_mask;
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "legacy_delta_header") != NULL)
	{
		h->flags &= ~SIFT_CDPG_CHAIN_MASK;
		h->chain_mask = 0;
		sift_page_seal(page);
	}
#endif
	return blk;
}

SiftColDeltaWriter
sift_col_delta_disk_writer(SiftColDeltaDiskChain *d)
{
	d->new_pages = SIFT_NEWLOG_BEGIN(d->rel);
	d->tail_blk = d->capture == NULL ? sift_partentry_disk_tail_blk(d->entry) : InvalidBlockNumber;
	d->tail_committed = false;
	return (SiftColDeltaWriter) {.ctx = d,.append_head = disk_append_head,.dir_data_head = disk_dir_data_head,.dir_promote = disk_dir_promote,.dir_add = disk_dir_add,
								 .reserve_gens = disk_reserve_gens,.new_page = disk_new_page,.commit_anchor = disk_commit_anchor};
}

/* ---- the directory pages on disk ---- */

static Buffer
dir_buffer(Relation rel, BlockNumber blk, uint32 part_id, int lockmode)
{
	Buffer		buf = sift_blk_read(rel, blk, lockmode);

	sift_page_expect(rel, BufferGetPage(buf), blk, SIFT_PT_COL_DELTA_DIR, 0, part_id);
	if (!sift_page_sum_ok(BufferGetPage(buf)))
		SIFT_CORRUPT(rel, "Block %u of the column delta directory does not match its checksum.", blk);
	return buf;
}

static BlockNumber
sift_cddir_io_newest_data(Relation rel, uint32 part_id, BlockNumber dir_head)
{
	Buffer		buf = dir_buffer(rel, dir_head, part_id, BUFFER_LOCK_SHARE);
	const SiftColDeltaDirHdr *h = sift_cddir_page_hdr((const char *) BufferGetPage(buf));
	BlockNumber blk = sift_cddir_page_entries((const char *) BufferGetPage(buf))[h->nentries - 1].blkno;

	UnlockReleaseBuffer(buf);
	return blk;
}

static void
format_dir_page_gen(Relation rel, BlockNumber blk, uint64 gen, uint32 part_id, BlockNumber next, uint32 pages_before, uint32 prefix, const SiftColDeltaDirEntry *first, int nfirst, FullTransactionId min_xid, FullTransactionId max_xid)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, directory_format_visits, count));
	SiftXlog	x = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);

	sift_cddir_page_init(page, gen, part_id, next, pages_before);
	sift_cddir_set_prefix(page, prefix);
	sift_cddir_page_append_batch(page, first, nfirst, pages_before, min_xid, max_xid);
	sift_xlog_done(&x);
}

static void
format_dir_page(Relation rel, BlockNumber blk, uint32 part_id, BlockNumber next, uint32 pages_before, uint32 prefix, const SiftColDeltaDirEntry *first, int nfirst, FullTransactionId min_xid, FullTransactionId max_xid)
{
	format_dir_page_gen(rel, blk, sift_manifest_new_gen(rel, 1), part_id, next, pages_before, prefix, first, nfirst, min_xid, max_xid);
}

static BlockNumber
sift_cddir_io_promote(Relation rel, uint32 part_id, BlockNumber data_head, int npages)
{
	BlockNumber blk;
	SiftColDeltaDirEntry ent[SIFT_CDDIR_FLAT_PAGES];
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = part_id};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	const char *why;
	FullTransactionId lo = InvalidFullTransactionId,
				hi = InvalidFullTransactionId;

	SIFT_INVARIANT(npages >= 1 && npages <= SIFT_CDDIR_FLAT_PAGES, "a chain the directory is made for is not a short flat chain");
	why = sift_cddir_promote_entries(data_head, npages, &reader, ent, &lo, &hi);
	if (why != NULL)
		SIFT_CORRUPT(rel, "%s (partition %u).", why, part_id);
	blk = sift_fsm_alloc_meta_page(rel);
	format_dir_page(rel, blk, part_id, InvalidBlockNumber, 0, 0, ent, npages, lo, hi);
	return blk;
}

/* The writers of the pages of the parts as one range */
static void
parts_xid_range(const SiftColDeltaBatch *parts, int n, FullTransactionId *lo, FullTransactionId *hi)
{
	*lo = *hi = InvalidFullTransactionId;
	for (int i = 0; i < n; i++)
	{
		if (!FullTransactionIdIsValid(parts[i].min_xid))
			continue;
		if (!FullTransactionIdIsValid(*lo) || FullTransactionIdPrecedes(parts[i].min_xid, *lo))
			*lo = parts[i].min_xid;
		*hi = sift_fxid_max(*hi, parts[i].max_xid);
	}
}

static uint16
batches_tail_bits(const SiftColDeltaBatch *parts, int n)
{
	uint16		f = 0;

	for (int i = 0; i < n; i++)
	{
		uint16		af = sift_col_delta_anchor_flags_of(parts[i].page_flags) |
			((parts[i].page_flags & SIFT_CDPG_LEAVES) != 0 ? 0 : SIFT_CDLA_TID_ONLY);
		SiftColDeltaAnchor a = {.flags = af};

		f |= sift_cddir_xlog_anchor_bits(&a);
	}
	if ((f & SIFT_XL_CDDIR_LEAVES) != 0)
		f &= (uint16) ~SIFT_XL_CDDIR_TID_ONLY;
	return f;
}

static Buffer
lock_tail_buf(Relation rel, BlockNumber tail_blk, uint32 part_id)
{
	Buffer		tbuf = sift_blk_read(rel, tail_blk, BUFFER_LOCK_EXCLUSIVE);
	const char *why = sift_part_tail_page_check(rel, (const char *) BufferGetPage(tbuf), tail_blk, part_id, 0);

	if (why != NULL)
	{
		UnlockReleaseBuffer(tbuf);
		SIFT_CORRUPT(rel, "Block %u: %s (partition %u).", tail_blk, why, part_id);
	}
	return tbuf;
}

/*
 * Copy-on-write or tail-backed in-place directory growth:
 * - tail_blk valid & !cow & fit == n: all n entries fit in active dir_head, updated atomically with PartTail via SIFT_XLOG_CDDIR_APPEND (0xA0) / GenericXLog.
 * - tail_blk valid & !cow & fit < n: never mutate published dir_head; allocate and initialize unpublished overflow page(s) for all n entries first, then atomically link & update PartTail.
 * - cow (legacy non-tail-backed): clone dir_head + fit into a new CDDIR page.
 * - !cow & tail_blk InvalidBlockNumber (unpublished chain / capture): append in place to unpublished dir_head.
 */
static BlockNumber
sift_cddir_io_add(Relation rel, uint32 part_id, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n, bool cow,
				  BlockNumber tail_blk, BlockNumber **created_out, int *ncreated_out, bool *superseded, bool *tail_committed)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, directory_add_visits, count));
	bool		inplace_tail = !cow && tail_blk != InvalidBlockNumber;
	Buffer		buf = dir_buffer(rel, dir_head, part_id, cow ? BUFFER_LOCK_SHARE : BUFFER_LOCK_EXCLUSIVE);
	const char *pg = (const char *) BufferGetPage(buf);
	const char *why = sift_cddir_page_check(pg);
	SiftColDeltaDirHdr old_h = {0};
	int			fit;
	SiftColDeltaDirEntry *cow_ents = NULL;
	SiftColDeltaDirEntry *ents;
	uint32		total, prefix;
	BlockNumber volatile head = dir_head;
	BlockNumber * volatile created = NULL;
	int volatile ncreated = 0;
	Buffer volatile tbuf = InvalidBuffer;
	BlockNumber * volatile ovf_blks = NULL;
	uint32		holdoff = InterruptHoldoffCount;
	MemoryContext old_cx = CurrentMemoryContext;

	*tail_committed = false;
	if (why != NULL)
	{
		UnlockReleaseBuffer(buf);
		SIFT_CORRUPT(rel, "%s (partition %u).", why, part_id);
	}
	old_h = *sift_cddir_page_hdr(pg);
	prefix = sift_cddir_prefix(&old_h);
	fit = Min(n, SIFT_CDDIR_MAX_ENTRIES - (int) old_h.nentries);
	ents = palloc(Max(n, 1) * sizeof(SiftColDeltaDirEntry));
	for (int i = 0; i < n; i++)
		ents[i] = sift_cddir_entry_of_batch(blks[i], &parts[i]);
	if (inplace_tail && fit == n)
	{
		uint16		tbits = batches_tail_bits(parts, n);
		FullTransactionId lo,
					hi;
		Buffer		tbuf_fit;
		SiftXlCddirAppend xl;

#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && (strstr(sift_test_dsm_fail, "col_delta_dir_commit") != NULL || strstr(sift_test_dsm_fail, "manifest_held") != NULL))
		{
			bool		held_fail = strstr(sift_test_dsm_fail, "manifest_held") != NULL;

			UnlockReleaseBuffer(buf); pfree(ents);
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("%s", held_fail ? "sift test: the commit fails after its hold (manifest_held)" : "sift test: col_delta dir commit failed (col_delta_dir_commit)")));	/* check-errors: allow */
		}
#endif
		tbuf_fit = lock_tail_buf(rel, tail_blk, part_id);
		parts_xid_range(parts, n, &lo, &hi);
		xl = (SiftXlCddirAppend) {
			.min_xid = lo,.max_xid = hi,.prev_total_delta_pages = old_h.total_delta_pages,
			.nentries = (uint16) n,.flags = SIFT_XL_CDDIR_HAS_TAIL | tbits,
		};
		sift_cddir_xlog_append(rel, buf, tbuf_fit, &xl, NULL, ents);
		UnlockReleaseBuffer(tbuf_fit);
		UnlockReleaseBuffer(buf);
		*tail_committed = true;
		*superseded = false;
		pfree(ents);
		*created_out = NULL;
		*ncreated_out = 0;
		return dir_head;
	}
	else if (inplace_tail)
	{
		UnlockReleaseBuffer(buf);
		*superseded = false;
	}
	else if (fit > 0 && !cow)
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		page = sift_xlog_register(&x, buf, 0);
		FullTransactionId lo, hi;

		parts_xid_range(parts, fit, &lo, &hi);
		sift_cddir_page_append_batch(page, ents, fit, old_h.total_delta_pages, lo, hi);
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "legacy_delta_header") != NULL)
		{
			SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);

			h->flags = 0;
			h->chain_mask = InvalidBlockNumber;
			sift_page_seal(page);
		}
#endif
		sift_xlog_done(&x);
		*superseded = false;
	}
	else
	{
		if (fit > 0)
		{
			/* check-memory: allow old_h.nentries + fit <= SIFT_CDDIR_MAX_ENTRIES (at most one directory page) */
			cow_ents = palloc((Size) (old_h.nentries + fit) * sizeof(SiftColDeltaDirEntry));
			memcpy(cow_ents, sift_cddir_page_entries(pg), (Size) old_h.nentries * sizeof(SiftColDeltaDirEntry));
			memcpy(cow_ents + old_h.nentries, ents, (Size) fit * sizeof(SiftColDeltaDirEntry));
		}
		UnlockReleaseBuffer(buf);
		*superseded = fit > 0;
	}
	if (!inplace_tail)
		prefix = sift_cddir_widen(prefix, ents, fit);
	total = old_h.total_delta_pages + (fit > 0 && !cow && !inplace_tail ? (uint32) fit : 0);
	PG_TRY();
	{
		BlockNumber *c_blks = NULL;
		int			c_n = 0,
					c_cap = 0;
		uint16		tbits = inplace_tail ? batches_tail_bits(parts, n) : 0;

		if (inplace_tail)
		{
			int			novf = (n + SIFT_CDDIR_MAX_ENTRIES - 1) / SIFT_CDDIR_MAX_ENTRIES;
			uint64		gen0;

			ovf_blks = palloc((Size) novf * sizeof(BlockNumber));
			for (int k = 0; k < novf; k++)
			{
				ovf_blks[k] = sift_fsm_alloc_meta_page(rel);
				disk_track_blk(&c_blks, &c_n, &c_cap, ovf_blks[k]);
				created = c_blks;
				ncreated = c_n;
			}
			tbuf = lock_tail_buf(rel, tail_blk, part_id);
			gen0 = sift_manifest_new_gen(rel, (uint32) novf);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "cddir_ovf_split") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: CDDIR overflow split aborted before commit (cddir_ovf_split)")));	/* check-errors: allow */
			if (sift_test_dsm_fail != NULL && (strstr(sift_test_dsm_fail, "col_delta_dir_commit") != NULL || strstr(sift_test_dsm_fail, "manifest_held") != NULL))
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("%s", strstr(sift_test_dsm_fail, "manifest_held") != NULL ? "sift test: the commit fails after its hold (manifest_held)" : "sift test: col_delta dir commit failed (col_delta_dir_commit)")));	/* check-errors: allow */
#endif
			for (int k = 0, at = 0; k < novf; k++, at += SIFT_CDDIR_MAX_ENTRIES)
			{
				int			take = Min(n - at, SIFT_CDDIR_MAX_ENTRIES);
				FullTransactionId lo,
							hi;
				bool		last_chunk = (k == novf - 1);
				BlockNumber ovf_blk = ovf_blks[k];

				parts_xid_range(parts + at, take, &lo, &hi);
				if (last_chunk)
				{
					Buffer		ovf_buf = sift_blk_new(rel, ovf_blk);
					SiftXlCddirNewHdr nh = {.gen = gen0 + (uint64) k,.part_id = part_id,.next_dir_blk = head,.prefix = prefix};
					SiftXlCddirAppend xl = {
						.min_xid = lo,.max_xid = hi,.prev_total_delta_pages = total,
						.nentries = (uint16) take,.flags = SIFT_XL_CDDIR_NEW_PAGE | SIFT_XL_CDDIR_PREFIX | SIFT_XL_CDDIR_HAS_TAIL | tbits,
					};

					sift_cddir_xlog_append(rel, ovf_buf, tbuf, &xl, &nh, ents + at);
					UnlockReleaseBuffer(tbuf);
					tbuf = InvalidBuffer;
					UnlockReleaseBuffer(ovf_buf);
					*tail_committed = true;
				}
				else
					format_dir_page_gen(rel, ovf_blk, gen0 + (uint64) k, part_id, head, total, prefix, ents + at, take, lo, hi);
				prefix = sift_cddir_widen(prefix, ents + at, take);
				head = ovf_blk;
				total += (uint32) take;
			}
			pfree(ovf_blks);
			ovf_blks = NULL;
		}
		else
		{
			if (fit > 0 && cow)
			{
				FullTransactionId lo,
							hi;
				BlockNumber cow_blk;

				parts_xid_range(parts, fit, &lo, &hi);
				if (FullTransactionIdIsValid(old_h.min_xid) && (!FullTransactionIdIsValid(lo) || FullTransactionIdPrecedes(old_h.min_xid, lo)))
					lo = old_h.min_xid;
				hi = sift_fxid_max(old_h.max_xid, hi);
				cow_blk = sift_fsm_alloc_meta_page(rel);
				disk_track_blk(&c_blks, &c_n, &c_cap, cow_blk);
				created = c_blks;
				ncreated = c_n;
				format_dir_page(rel, cow_blk, part_id, old_h.next_dir_blk, old_h.total_delta_pages - old_h.nentries, prefix,
								cow_ents, (int) old_h.nentries + fit, lo, hi);
				head = cow_blk;
				total += (uint32) fit;
			}
			for (int at = fit; at < n; at += SIFT_CDDIR_MAX_ENTRIES)
			{
				int			take = Min(n - at, SIFT_CDDIR_MAX_ENTRIES);
				FullTransactionId lo,
							hi;
				BlockNumber ovf_blk;

				parts_xid_range(parts + at, take, &lo, &hi);
				ovf_blk = sift_fsm_alloc_meta_page(rel);
				disk_track_blk(&c_blks, &c_n, &c_cap, ovf_blk);
				created = c_blks;
				ncreated = c_n;
				format_dir_page(rel, ovf_blk, part_id, head, total, prefix, ents + at, take, lo, hi);
				prefix = sift_cddir_widen(prefix, ents + at, take);
				head = ovf_blk;
				total += (uint32) take;
			}
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, tbuf);
		tbuf = InvalidBuffer;
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		if (ovf_blks != NULL)
			pfree(ovf_blks);
		HOLD_INTERRUPTS();
		disk_release_blks_quiet(rel, created, ncreated);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		if (created != NULL)
			pfree(created);
		if (cow_ents != NULL)
			pfree(cow_ents);
		pfree(ents);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (cow_ents != NULL)
		pfree(cow_ents);
	pfree(ents);
	*created_out = created;
	*ncreated_out = ncreated;
	return head;
}
