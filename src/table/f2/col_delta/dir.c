/*
 * table/f2/col_delta/dir.c - the directory of a long column delta chain: its pages, the entries that tell a reader which data pages to read, and their I/O (f2_col_delta_dir.h).
 */
#include "postgres.h"

#include "storage/bufmgr.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"
#include "core/shm/dsmreg.h"
#include "core/sift.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/xlog.h"

/* ---- the entries ---- */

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

/* ---- the pages ---- */

static void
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
	h->prev_dir_blk = InvalidBlockNumber;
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

static bool
sift_cddir_page_add(Page page, const SiftColDeltaDirEntry *e, FullTransactionId min_xid, FullTransactionId max_xid)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);

	if (h->nentries >= SIFT_CDDIR_MAX_ENTRIES)
		return false;
	memcpy(SiftPageGetData(page) + sizeof(*h) + (Size) h->nentries * sizeof(*e), e, sizeof(*e));
	h->nentries++;
	h->total_delta_pages++;
	page_widen_xids(h, min_xid, max_xid);
	SiftPageSetUsed(page, sizeof(*h) + (Size) h->nentries * sizeof(*e));
	sift_page_seal(page);
	return true;
}

void
sift_cddir_page_widen_last(Page page, const SiftColDeltaBatch *b)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	SiftColDeltaDirEntry *last = (SiftColDeltaDirEntry *) (SiftPageGetData(page) + sizeof(*h)) + (h->nentries - 1);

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
	if (h->magic != SIFT_CDDIR_MAGIC || h->version != SIFT_CDDIR_VER || h->flags != 0 || h->prev_dir_blk != InvalidBlockNumber)
		return "a page of the directory has a header this format does not have";
	if (h->nentries < 1 || h->nentries > SIFT_CDDIR_MAX_ENTRIES || h->nentries > h->total_delta_pages || SiftPageGetUsed(page) != sizeof(*h) + (Size) h->nentries * sizeof(SiftColDeltaDirEntry))
		return "a page of the directory holds a count of entries it does not have room for";
	if ((h->total_delta_pages == h->nentries) != (h->next_dir_blk == InvalidBlockNumber))
		return "a page of the directory is not as deep as its links say";
	for (uint32 i = 0; i < h->nentries; i++)
	{
		const SiftColDeltaDirEntry *e = &sift_cddir_page_entries(page)[i];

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

/* The pages of the chain the entries of a directory page count, [*lo, *hi): every directory page holds exact total_delta_pages */
static const char *
dir_page_span(const char *page, int npages, bool newest, int *lo, int *hi)
{
	const char *why = sift_cddir_page_check(page);
	const SiftColDeltaDirHdr *h;

	if (why != NULL)
		return why;
	h = sift_cddir_page_hdr(page);
	*hi = newest ? npages : (int) h->total_delta_pages;
	*lo = (int) h->total_delta_pages - (int) h->nentries;
	if ((int) h->total_delta_pages != *hi || *lo >= *hi || *lo < 0)
		return "a page of the directory does not hold the pages its anchor counts";
	return NULL;
}

const char *
sift_cddir_chain_blocks(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start, BlockNumber **dir_blks, int *ndir)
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
			why = dir_page_span(buf, anchor->npages, *ndir == 0, &lo, &hi);
		if (why == NULL && hi != filled)
			why = "a page of the directory does not hold the pages its anchor counts";
		if (why != NULL)
			break;
		*dir_blks = grow_blks(*dir_blks, *ndir);
		(*dir_blks)[(*ndir)++] = blk;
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
			why = dir_page_span(buf, anchor->npages, k == 0, &lo, &hi);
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

static const char *
copy_entry(void *arg, int i, const SiftColDeltaDirEntry *e)
{
	((SiftColDeltaDirEntry *) arg)[i] = *e;
	return NULL;
}

const char *
sift_cddir_chain_entries(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir)
{
	SiftColDeltaDirEntry *ent;
	const char *why = sift_cddir_chain_blocks(anchor, reader, 0, dir_blks, ndir);

	if (why != NULL)
		return why;
	ent = palloc(sizeof(SiftColDeltaDirEntry) * anchor->npages);
	why = sift_cddir_chain_walk(anchor, reader, 0, *dir_blks, *ndir, copy_entry, ent);
	if (why != NULL)
	{
		pfree(ent);
		pfree(*dir_blks);
		*dir_blks = NULL;
		*ndir = 0;
		return why;
	}
	*entries = ent;
	return NULL;
}

const char *
sift_cddir_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, SiftColDeltaChain *out)
{
	SiftColDeltaDirEntry *ent;
	const char *why = sift_cddir_chain_entries(anchor, reader, &ent, &out->dir_blks, &out->ndir);
	int			n = anchor->npages,
				keep = 0;

	if (why != NULL)
		return why;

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
	else
	{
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
		sift_manifest_commit(d->rel, &edit);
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
	return append_in_place(ctx, head, dir_head, b, next, false);
}

static BlockNumber sift_cddir_io_newest_data(Relation rel, uint32 part_id, BlockNumber dir_head);
static BlockNumber sift_cddir_io_promote(Relation rel, uint32 part_id, BlockNumber data_head, int npages);
static BlockNumber sift_cddir_io_add(Relation rel, uint32 part_id, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n, bool cow, BlockNumber **created_out, int *ncreated_out, bool *superseded);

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
	BlockNumber new_head;

	sift_newlog_end(&d->new_pages);
	new_head = sift_cddir_io_add(d->rel, (uint32) d->entry->part_id, dir_head, blks, parts, n, !disk_has_alloc(d, dir_head), &created, &ncreated, &superseded);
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
	/* Long index delta chains can pin slabs. Table appends take their pages from the metadata pool. */
	bool data_page = rel->rd_rel->relkind == RELKIND_INDEX && depth > SIFT_CDDIR_FLAT_PAGES;
	BlockNumber blk = data_page ? sift_fsm_alloc(rel, 1).start : sift_fsm_alloc_meta_page(rel);
	Page		page;

	disk_track_blk(&d->alloc_blks, &d->nalloc, &d->alloc_cap, blk);
	page = sift_newlog_page(&d->new_pages, blk);
	sift_col_delta_page_init(page, gen, part_id, prev, depth);
	SIFT_INVARIANT(sift_col_delta_page_append(page, b), "a column delta batch of one page did not fit an empty page");
	return blk;
}

SiftColDeltaWriter
sift_col_delta_disk_writer(SiftColDeltaDiskChain *d)
{
	d->new_pages = SIFT_NEWLOG_BEGIN(d->rel);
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
format_dir_page(Relation rel, BlockNumber blk, uint32 part_id, BlockNumber next, uint32 pages_before, const SiftColDeltaDirEntry *first, int nfirst, FullTransactionId min_xid, FullTransactionId max_xid)
{
	uint64		gen = sift_manifest_new_gen(rel, 1);
	SiftXlog	x = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);

	sift_cddir_page_init(page, gen, part_id, next, pages_before);
	for (int i = 0; i < nfirst; i++)
		SIFT_INVARIANT(sift_cddir_page_add(page, &first[i], min_xid, max_xid), "the entries of a new directory page did not fit it");
	sift_xlog_done(&x);
}

static BlockNumber
new_dir_page(Relation rel, uint32 part_id, BlockNumber next, uint32 pages_before, const SiftColDeltaDirEntry *first, int nfirst, FullTransactionId min_xid, FullTransactionId max_xid)
{
	BlockNumber blk = sift_fsm_alloc_meta_page(rel);

	format_dir_page(rel, blk, part_id, next, pages_before, first, nfirst, min_xid, max_xid);
	return blk;
}

static BlockNumber
sift_cddir_io_promote(Relation rel, uint32 part_id, BlockNumber data_head, int npages)
{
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
	return new_dir_page(rel, part_id, InvalidBlockNumber, 0, ent, npages, lo, hi);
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

/*
 * Copy-on-write directory growth: if dir_head is already published (cow) and has room for fit > 0 entries, clone dir_head + fit into a new directory page without touching live dir_head;
 * if dir_head is still unpublished in this chain (!cow), append fit entries to it in place. Any remaining entries form overflow directory pages chaining onto the head.
 */
static BlockNumber
sift_cddir_io_add(Relation rel, uint32 part_id, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n, bool cow,
				  BlockNumber **created_out, int *ncreated_out, bool *superseded)
{
	Buffer		buf = dir_buffer(rel, dir_head, part_id, cow ? BUFFER_LOCK_SHARE : BUFFER_LOCK_EXCLUSIVE);
	const char *pg = (const char *) BufferGetPage(buf);
	const char *why = sift_cddir_page_check(pg);
	SiftColDeltaDirHdr old_h;
	int			fit;
	SiftColDeltaDirEntry *cow_ents = NULL;
	SiftColDeltaDirEntry *ents;
	uint32		total;
	BlockNumber volatile head = dir_head;
	BlockNumber * volatile created = NULL;
	int volatile ncreated = 0;
	MemoryContext old_cx = CurrentMemoryContext;

	if (why != NULL)
	{
		UnlockReleaseBuffer(buf);
		SIFT_CORRUPT(rel, "%s (partition %u).", why, part_id);
	}
	old_h = *sift_cddir_page_hdr(pg);
	fit = Min(n, SIFT_CDDIR_MAX_ENTRIES - (int) old_h.nentries);
	ents = palloc(Max(n, 1) * sizeof(SiftColDeltaDirEntry));
	for (int i = 0; i < n; i++)
		ents[i] = sift_cddir_entry_of_batch(blks[i], &parts[i]);
	if (fit > 0 && !cow)
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		page = sift_xlog_register(&x, buf, 0);

		for (int i = 0; i < fit; i++)
			SIFT_INVARIANT(sift_cddir_page_add(page, &ents[i], parts[i].min_xid, parts[i].max_xid), "an entry that fit the unpublished directory page did not");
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
	total = old_h.total_delta_pages + (fit > 0 && !cow ? (uint32) fit : 0);
	PG_TRY();
	{
		BlockNumber *c_blks = NULL;
		int			c_n = 0,
					c_cap = 0;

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
			format_dir_page(rel, cow_blk, part_id, old_h.next_dir_blk, old_h.total_delta_pages - old_h.nentries,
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
			format_dir_page(rel, ovf_blk, part_id, head, total, ents + at, take, lo, hi);
			head = ovf_blk;
			total += (uint32) take;
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		disk_release_blks_quiet(rel, created, ncreated);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		if (created != NULL)
			pfree(created);
		if (cow_ents != NULL)
			pfree(cow_ents);
		pfree(ents);
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (cow_ents != NULL)
		pfree(cow_ents);
	pfree(ents);
	*created_out = created;
	*ncreated_out = ncreated;
	return head;
}
