/*
 * col/f2/l0/href.c - the heap-reference L0 slab (col/f2/l0/href.h).
 */
#include "core/host.h"
#include "core/limits.h"

#include "col/f2/l0/href.h"
#include "col/f2/l0/shard_dir.h"
#include "core/f2/meta.h"
#include "core/xid_cache.h"

#ifndef SIFT_HREF_STANDALONE
#include "storage/lmgr.h"

#include "col/f2/del/pend.h"

#include "col/f2/l0/href_fetch.h"
#include "core/shm/dsmreg.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/manifest/manifest.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/shm/lease.h"
#endif

#define SL(pg)	((SiftL0SlabPageData *) SiftPageGetData(pg))

FullTransactionId
sift_l0_href_fxid(TransactionId xid)
{
	return sift_xid_fxid_at(ReadNextFullTransactionId(), xid);
}

void
sift_l0_href_format(char *pg, BlockNumber prev, uint16 chain_pages, uint32 chain_rows)
{
	SiftL0SlabPageData *sl = SL(pg);

	Assert(sift_page_layout_ok(pg));
	memset(sl, 0, sizeof(*sl));
	sl->magic = SIFT_L0_SLAB_MAGIC;
	sl->flags = SIFT_L0_SLAB_REV | SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_NOCRC_OPEN;
	sl->prev_blk = prev;
	sl->chain_pages = chain_pages;
	sl->chain_rows = chain_rows;
	sl->min_xid = sl->max_xid = InvalidFullTransactionId;
	SiftPageSetUsed(pg, sizeof(*sl));
}

void
sift_l0_href_add(char *pg, const SiftL0HeapRef *refs, uint32 k)
{
	SiftL0SlabPageData *sl = SL(pg);
	FullTransactionId next = ReadNextFullTransactionId(),
				lo = InvalidFullTransactionId,
				hi = InvalidFullTransactionId;

	Assert(k > 0 && k <= sift_l0_href_room(pg) && (sl->flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0);
	memcpy(SIFT_L0_HREF_PTR(pg) + sl->page_rows, refs, k * sizeof(SiftL0HeapRef));
	for (uint32 i = 0; i < k; i++)
	{
		FullTransactionId f;

		if (!TransactionIdIsNormal(refs[i].xmin))
			continue;
		f = sift_xid_fxid_at(next, refs[i].xmin);
		if (!FullTransactionIdIsValid(lo) || FullTransactionIdPrecedes(f, lo))
			lo = f;
		if (!FullTransactionIdIsValid(hi) || FullTransactionIdFollows(f, hi))
			hi = f;
	}
	if (FullTransactionIdIsValid(lo) && (!FullTransactionIdIsValid(sl->min_xid) || FullTransactionIdPrecedes(lo, sl->min_xid)))
		sl->min_xid = lo;
	if (FullTransactionIdIsValid(hi) && (!FullTransactionIdIsValid(sl->max_xid) || FullTransactionIdFollows(hi, sl->max_xid)))
		sl->max_xid = hi;
	sl->page_rows += (uint16) k;
	sl->chain_rows += k;
	SiftPageSetUsed(pg, sizeof(*sl) + sl->page_rows * sizeof(SiftL0HeapRef));
}

void
sift_l0_href_seal(char *pg)
{
	SL(pg)->flags = (SL(pg)->flags | SIFT_L0_SLAB_SEALED) & ~SIFT_L0_SLAB_NOCRC_OPEN;
	sift_page_seal(pg);
}

static const char *
sift_l0_href_verify(const char *pg)
{
	const SiftL0SlabPageData *sl = (const SiftL0SlabPageData *) SiftPageGetData(pg);
	bool		sealed = (sl->flags & SIFT_L0_SLAB_SEALED) != 0;

	if (!sift_page_layout_ok(pg))
		return "the page is not laid out as a page of the index";
	if (SiftPageGetOpaque((Page) pg)->type != SIFT_PT_L0_SLAB || SiftPageGetUsed(pg) < sizeof(*sl) || sl->magic != SIFT_L0_SLAB_MAGIC)
		return "the page is not a slab page";
	if ((sl->flags & (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV | SIFT_L0_SLAB_SHARD_DIR)) != (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV))
		return "the page is not a heap-reference page of a reverse chain";
	if (sl->page_rows > SIFT_L0_HEAPREF_CAP || SiftPageGetUsed(pg) != sizeof(*sl) + sl->page_rows * sizeof(SiftL0HeapRef))
		return "the references of the page do not end where pd_lower says";
	if (sealed ? ((sl->flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0 || !sift_page_sum_ok((Page) pg)) : ((sl->flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 || sl->crc32c != 0))
		return sealed ? "the checksum of the sealed page is wrong" : "the open page has a checksum or lacks SIFT_L0_SLAB_NOCRC_OPEN";
	for (uint32 i = 0; i < sl->page_rows; i++)
	{
		const SiftL0HeapRef *r = (const SiftL0HeapRef *) (SiftPageGetData(pg) + sizeof(*sl)) + i;

		if (!ItemPointerIsValid(&r->ctid) || (r->flags & ~(SIFT_L0_HREF_MIDTXN | SIFT_L0_HREF_UPDATE_NEW)) != 0)
			return "a reference has no address or a reserved flag";
	}
	return NULL;
}

BlockNumber
sift_l0_href_first(const SiftL0PageIO *io, const SiftL0HeapRef *refs, uint32 n)
{
	BlockNumber blk = io->alloc(io->ctx);
	char	   *pg = io->record_page(io->ctx, blk, SIFT_PT_L0_SLAB, true);

	sift_l0_href_format(pg, InvalidBlockNumber, 1, 0);
	sift_l0_href_add(pg, refs, n);
	return blk;
}

/* The references the tail page takes (0 when sealed): read under a share lock that is let go before any page is taken */
static uint32
tail_room(const SiftL0PageIO *io, BlockNumber tail, bool *sealed, uint16 *chain_pages, uint32 *chain_rows)
{
	const char *pg = io->read_lock(io->ctx, tail, SIFT_PT_L0_SLAB);
	const SiftL0SlabPageData *sl = (const SiftL0SlabPageData *) SiftPageGetData(pg);
	uint32		room;

	*sealed = (sl->flags & SIFT_L0_SLAB_SEALED) != 0;
	*chain_pages = sl->chain_pages;
	*chain_rows = sl->chain_rows;
	room = *sealed ? 0 : sift_l0_href_room(pg);
	io->read_unlock(io->ctx, tail);
	return room;
}

/* The pages the references past the room of the tail make one record take, at most the pages a record may hold behind the tail */
static int
record_new_pages(uint32 room, uint32 n)
{
	return n <= room ? 0 : (int) Min((n - room + SIFT_L0_HEAPREF_CAP - 1) / SIFT_L0_HEAPREF_CAP, (uint32) SIFT_L0_REC_PAGES - 1);
}

BlockNumber
sift_l0_href_chain_append(const SiftL0PageIO *io, BlockNumber tail, const SiftL0HeapRef *refs, uint32 n)
{
	while (n > 0)
	{
		BlockNumber last_blk = tail;
		BlockNumber fresh[SIFT_L0_REC_PAGES];
		char	   *last = NULL;
		uint32		take;
		bool		tail_sealed;
		uint16		prev_pages;
		uint32		prev_rows;
		uint32		room = tail_room(io, tail, &tail_sealed, &prev_pages, &prev_rows);
		int			nfresh = record_new_pages(room, n),
					used = 0;

		for (int i = 0; i < nfresh; i++)
			fresh[i] = io->alloc(io->ctx);
		io->record_begin(io->ctx);
		if (!tail_sealed)
		{
			last = io->record_page(io->ctx, tail, SIFT_PT_L0_SLAB, false);
			take = Min(n, sift_l0_href_room(last));
			if (take > 0)
				sift_l0_href_add(last, refs, take);
			refs += take;
			n -= take;
		}
		while (n > 0 && used < nfresh)
		{
			BlockNumber nb = fresh[used++];
			char	   *np = io->record_page(io->ctx, nb, SIFT_PT_L0_SLAB, true);

			if (last != NULL)
			{
				sift_l0_href_seal(last);
				prev_pages = SL(last)->chain_pages;
				prev_rows = SL(last)->chain_rows;
			}
			sift_l0_href_format(np, last_blk, prev_pages + 1, prev_rows);
			take = Min(n, (uint32) SIFT_L0_HEAPREF_CAP);
			sift_l0_href_add(np, refs, take);
			refs += take;
			n -= take;
			last = np;
			last_blk = nb;
		}
		io->record_done(io->ctx);
		tail = last_blk;
	}
	return tail;
}

typedef struct Segment
{
	BlockNumber blk;
	uint32		n;
	SiftL0HeapRef *refs;
} Segment;

/* The references and the pages of a directory of shards (and of the directory it is still draining): every shard chain, no order */
typedef struct DirRead
{
	const char *why;
	BlockNumber bad;
	SiftL0HeapRef *refs;
	uint32		n;
	uint32		cap;
	BlockNumber *pages;
	uint32		np;
	uint32		pcap;
} DirRead;

static void
dir_page(void *ctx, BlockNumber blk, const char *pg)
{
	DirRead    *r = ctx;

	if (r->np == r->pcap)
		r->pages = repalloc(r->pages, (r->pcap *= 2) * sizeof(BlockNumber));
	r->pages[r->np++] = blk;
	if (r->why == NULL && SiftPageGetOpaque((Page) pg)->type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg) && (r->why = sift_l0_href_verify(pg)) != NULL)
		r->bad = blk;
}

static void
dir_refs(void *ctx, const SiftL0HeapRef *refs, uint32 n)
{
	DirRead    *r = ctx;

	if (r->n + n > r->cap)
		r->refs = repalloc(r->refs, (r->cap = Max(r->cap * 2, r->n + n)) * sizeof(SiftL0HeapRef));
	memcpy(r->refs + r->n, refs, n * sizeof(SiftL0HeapRef));
	r->n += n;
}

static SiftL0HeapRef *
dir_chain_read(const SiftL0PageIO *io, BlockNumber anchor, uint32 *n, BlockNumber **pages, uint32 *npages, const char **why, BlockNumber *bad_blk)
{
	/* check-memory: allow the references of one slab, that the flush of a slab keeps small */
	DirRead		r = {.refs = palloc(SIFT_L0_HEAPREF_CAP * sizeof(SiftL0HeapRef)),.cap = SIFT_L0_HEAPREF_CAP,
		.pages = palloc(2 * SIFT_L0_FRESH_MAX * sizeof(BlockNumber)),.pcap = 2 * SIFT_L0_FRESH_MAX};
	SiftL0ScanVisitor v = {.page = dir_page,.refs = dir_refs,.ctx = &r};

	sift_l0_scan(io, anchor, &v, true);
	*why = r.why;
	*bad_blk = r.bad;
	*n = r.n;
	if (npages != NULL)
		*npages = r.np;
	if (pages != NULL)
		*pages = r.pages;
	else
		pfree(r.pages);
	if (r.why != NULL)
	{
		pfree(r.refs);
		return NULL;
	}
	return r.refs;
}

SiftL0HeapRef *
sift_l0_href_chain_read(const SiftL0PageIO *io, BlockNumber tail, uint32 *n, BlockNumber **pages, uint32 *npages, const char **why, BlockNumber *bad_blk)
{
	uint32		seg_cap = 64,
				seg_max = 2 * SIFT_L0_SLAB_ADAPT_MAX_PAGES;
	/* check-memory: allow bounded to one adaptive L0 href chain */
	Segment	   *seg = palloc(seg_cap * sizeof(Segment));
	uint32		np = 0,
				total = 0;
	SiftL0HeapRef *out;
	const char *apg = io->read_lock(io->ctx, tail, SIFT_PT_L0_SLAB);
	bool		is_dir = sift_l0_page_is_dir(apg);

	io->read_unlock(io->ctx, tail);
	if (is_dir)
	{
		pfree(seg);
		return dir_chain_read(io, tail, n, pages, npages, why, bad_blk);
	}
	*why = NULL;
	for (BlockNumber blk = tail, cur; blk != InvalidBlockNumber && *why == NULL;)
	{
		const char *pg = io->read_lock(io->ctx, cur = blk, SIFT_PT_L0_SLAB);
		const SiftL0SlabPageData *sl = (const SiftL0SlabPageData *) SiftPageGetData(pg);

		*why = np == seg_max ? "the chain is longer than a chain can be" : sift_l0_href_verify(pg);
		if (*why == NULL)
		{
			if (np == seg_cap)
			{
				seg_cap = Min(seg_cap * 2, seg_max);
				/* check-memory: allow bounded to one adaptive L0 href chain */
				seg = repalloc(seg, seg_cap * sizeof(Segment));
			}
			/* check-memory: allow the references of one page of a chain, at most its page capacity */
			seg[np] = (Segment) {cur, sl->page_rows, palloc(Max(sl->page_rows, 1) * sizeof(SiftL0HeapRef))};
			memcpy(seg[np].refs, SIFT_L0_HREF_PTR(pg), sl->page_rows * sizeof(SiftL0HeapRef));
			total += sl->page_rows;
			np++;
			blk = sl->prev_blk;
		}
		else
			*bad_blk = cur;
		io->read_unlock(io->ctx, cur);
	}
	/* check-memory: allow the references of one slab, that the flush of a slab keeps small */
	out = palloc(Max(total, 1) * sizeof(SiftL0HeapRef));
	*n = 0;
	if (pages != NULL)
		*pages = palloc(Max(np, 1) * sizeof(BlockNumber));
	for (uint32 i = np; i > 0; i--)
	{
		memcpy(out + *n, seg[i - 1].refs, seg[i - 1].n * sizeof(SiftL0HeapRef));
		*n += seg[i - 1].n;
		if (pages != NULL)
			(*pages)[np - i] = seg[i - 1].blk;
	}
	for (uint32 i = 0; i < np; i++)
		pfree(seg[i].refs);
	pfree(seg);
	if (npages != NULL)
		*npages = np;
	if (*why != NULL)
	{
		pfree(out);
		return NULL;
	}
	return out;
}

#define SIFT_L0_GC_MAX_REFS		(SIFT_L0_GC_MAX_BYTES / sizeof(SiftL0HeapRef))

uint32
sift_l0_href_submit(SiftL0GroupCommit *gc, const SiftL0ShardCtx *ctx, const RelFileLocator *loc, uint64 part_id, uint32 shard, BlockNumber anchor,
					const SiftL0HeapRef *refs, uint32 n, uint32 *applied)
{
	for (uint32 done = *applied = 0; done < n;)
	{
		uint32		take = Min(n - done, (uint32) SIFT_L0_GC_MAX_REFS),
					result;
		SiftL0GcReq req = {.locator = *loc,.part_id = part_id,.shard_id = (uint16) (shard | SIFT_L0_GC_SHARD_HEAPREF),.expect_slab_blk = anchor,
			.expect_pd_blk = InvalidBlockNumber,.rec = refs + done,.rec_bytes = take * sizeof(SiftL0HeapRef)};

		result = sift_l0_gc_submit(gc, &req, sift_l0_shard_apply, (void *) ctx);
		if (result != SIFT_L0_GC_APPLIED)
			return result;
		*applied = done += take;
	}
	return SIFT_L0_GC_APPLIED;
}

#ifndef SIFT_HREF_STANDALONE

/* ---- SiftL0PageIO over buffers ---- */

/* The page and the generation it is formatted with are taken together, before the record locks any buffer */
static BlockNumber
href_alloc(void *ctx)
{
	SiftHrefIo *h = ctx;
	SiftMetaNew fresh = sift_meta_new(h->rel, NULL);

	Assert(h->nfresh < lengthof(h->fresh));
	h->fresh[h->nfresh++] = fresh;
	return fresh.blk;
}

/*
 * Under the stripe of a shard (sift_l0_shard_apply): the pages and their generations from the spare ones of this backend, or from what the slot of the file holds, the allocator never asked.
 * Pages are taken before generations: pages the chunk has no generations for, or past the end of the relation, are kept bare for the writer to number and extend to outside the stripe,
 * and no generation is spent on pages the pool does not have
 */
static bool
href_alloc_pooled(void *ctx, BlockNumber *blks, int n)
{
	SiftHrefIo *h = ctx;
	uint64		gen;

	Assert(h->nfresh + n <= lengthof(h->fresh));
	if (h->nspare >= n)
	{
		for (int i = 0; i < n; i++)
			blks[i] = (h->fresh[h->nfresh++] = h->spare[--h->nspare]).blk;
		return true;
	}
	if (h->nbare + n > lengthof(h->bare))
		return false;
	sift_fsm_track_alloc(h->rel);
	if (!sift_lease_page_take(&h->rel->rd_locator, blks, n))
		return false;
	memcpy(h->bare + h->nbare, blks, n * sizeof(BlockNumber));
	h->nbare += n;
	if (!sift_blk_covered(h->rel, blks, n) || !sift_lease_take_try(SIFT_LEASE_GEN, &h->rel->rd_locator, n, &gen))
		return false;
	h->nbare -= n;
	for (int i = 0; i < n; i++)
		h->fresh[h->nfresh++] = (SiftMetaNew) {blks[i], gen + i};
	return true;
}

void
sift_href_io_spare_fill(SiftHrefIo *h)
{
	BlockNumber blks[SIFT_L0_FRESH_MAX];
	uint64		gen;

	CHECK_FOR_INTERRUPTS();
	gen = h->nbare > 0 ? sift_manifest_new_gen(h->rel, (uint32) h->nbare) : 0;
	while (h->nbare > 0)
	{
		int			i = h->nbare - 1;
		SiftMetaNew page = {h->bare[i], gen + i};

		if (h->nspare < lengthof(h->spare))
			h->spare[h->nspare++] = page;
		else
			sift_meta_new_release(h->rel, page);
		h->nbare--;
	}
	while (h->nspare < lengthof(h->spare))
		h->spare[h->nspare++] = sift_meta_new(h->rel, NULL);
	for (int i = 0; i < h->nspare; i++)
		blks[i] = h->spare[i].blk;
	sift_blk_cover(h->rel, blks, h->nspare);
}

typedef void (*HrefRelease) (Relation rel, const BlockNumber *blocks, int *n);

static void
href_return_pages(SiftHrefIo *h, HrefRelease release)
{
	BlockNumber blocks[SIFT_L0_FRESH_MAX];

	for (int i = 0; i < h->nspare; i++)
		blocks[i] = h->spare[i].blk;
	release(h->rel, blocks, &h->nspare);
	release(h->rel, h->bare, &h->nbare);
	for (int i = 0; i < h->nfresh; i++)
		blocks[i] = h->fresh[i].blk;
	release(h->rel, blocks, &h->nfresh);
}

void
sift_href_io_spare_release(SiftHrefIo *h)
{
	href_return_pages(h, sift_fsm_release_unpublished_blocks);
}

void
sift_href_io_spare_abort(SiftHrefIo *h, uint32 holdoff)
{
	sift_xlog_catch_release(&h->x, holdoff, h->rd);
	h->rd = InvalidBuffer;
	href_return_pages(h, sift_fsm_release_unpublished_blocks_quiet);
}

static int
href_fresh_index(const SiftHrefIo *h, BlockNumber blk)
{
	for (int i = 0; i < h->nfresh; i++)
		if (h->fresh[i].blk == blk)
			return i;
	SIFT_INVARIANT(false, "a page of the references was formatted that its writer did not take");
	pg_unreachable();
}

static void
href_release(void *ctx, const BlockNumber *blocks, int n)
{
	SiftExtent *ext = palloc(n * sizeof(SiftExtent));

	for (int i = 0; i < n; i++)
		ext[i] = (SiftExtent) {blocks[i], 1};
	sift_fsm_release(((SiftHrefIo *) ctx)->rel, ext, n, ReadNextFullTransactionId());
	pfree(ext);
}

static void
href_begin(void *ctx)
{
	SiftHrefIo *h = ctx;

	h->x = sift_xlog_start(h->rel);
}

static char *
href_page(void *ctx, BlockNumber blk, SiftPageType type, bool full)
{
	SiftHrefIo *h = ctx;
	Buffer		buf;
	Page		pg;

	for (int i = 0; i < h->x.n; i++)
		if (BufferGetBlockNumber(h->x.buf[i]) == blk)
			return h->x.page[i];
	if (full)
	{
		pg = sift_xlog_register(&h->x, sift_blk_new(h->rel, blk), GENERIC_XLOG_FULL_IMAGE);
		sift_page_init_part(pg, type, h->fresh[href_fresh_index(h, blk)].gen, h->part_id);
		return pg;
	}
	buf = sift_blk_read(h->rel, blk, BUFFER_LOCK_EXCLUSIVE);
	pg = sift_xlog_register(&h->x, buf, 0);
	sift_page_expect(h->rel, BufferGetPage(buf), blk, type, 0, h->part_id);
	return pg;
}

static void
href_done(void *ctx)
{
	SiftHrefIo *h = ctx;

	sift_xlog_finish(&h->x);
	for (int i = 0; i < h->x.n; i++)
		if (h->x.full[i])
		{
			int			at = href_fresh_index(h, BufferGetBlockNumber(h->x.buf[i]));

			h->fresh[at] = h->fresh[--h->nfresh];
		}
	sift_xlog_release(&h->x);
}

static void
href_abort(void *ctx)
{
	SiftHrefIo *h = ctx;

	sift_xlog_abort_release(&h->x);
}

static const char *
href_rdlock(void *ctx, BlockNumber blk, SiftPageType type)
{
	SiftHrefIo *h = ctx;
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_blk_read(h->rel, blk, BUFFER_LOCK_SHARE);
	Page		pg = BufferGetPage(buf);

	PG_TRY();
	{
		sift_page_expect(h->rel, pg, blk, type, 0, h->part_id);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	h->rd = buf;
	return pg;
}

static void
href_rdunlock(void *ctx, BlockNumber blk)
{
	SiftHrefIo *h = ctx;

	UnlockReleaseBuffer(h->rd);
	h->rd = InvalidBuffer;
}

void
sift_href_io_init(SiftHrefIo *h, Relation rel, uint32 part_id)
{
	*h = (SiftHrefIo) {.rel = rel,.part_id = part_id,.rd = InvalidBuffer};
	h->io = (SiftL0PageIO) {.ctx = h,.alloc = href_alloc,.alloc_pooled = href_alloc_pooled,.release = href_release,.record_begin = href_begin,.record_page = href_page,
		.record_done = href_done,.record_abort = href_abort,.read_lock = href_rdlock,.read_unlock = href_rdunlock};
}

/* ---- the writers of one partition, under its lock: no group commit, no shared memory (a backend that is alone writes here) ---- */

/* The chain at tail takes n more references: it is a chain of references, not sealed, and the rows and pages stay within what a flush is asked at */
/*
 * Soft vs hard limits for a cold heapref chain: explicit sift.test_limits overrides below
 * SIFT_L0_SLAB_FLUSH_ROWS are honored strictly; in normal operation, soft_rows (4096) triggers
 * async maintenance and caps non-OLTP batches (>= SIFT_L0_MICRO_MIN), while small OLTP
 * transactions (< SIFT_L0_MICRO_MIN) keep appending O(1) up to the hard back-pressure ceiling
 * instead of flushing the entire slab synchronously inside PRE_COMMIT.
 */
static void
href_eff_limits(uint32 *soft_rows, uint32 *hard_rows, uint32 *hard_pages)
{
	uint32		lim_rows = (uint32) sift_limit(l0_slab_flush_rows, SIFT_L0_SLAB_FLUSH_ROWS);

	*soft_rows = lim_rows;
	if (lim_rows < SIFT_L0_SLAB_FLUSH_ROWS)
	{
		*hard_rows = lim_rows;
		*hard_pages = SIFT_L0_HEAPREF_MAX_PAGES;
		return;
	}
	*hard_rows = SIFT_L0_HEAPREF_HARD_ROWS;
	*hard_pages = SIFT_L0_HEAPREF_HARD_PAGES;
}

static bool
href_page_takes(Relation rel, uint64 part_id, BlockNumber tail, Page pg, uint32 n, bool in_place)
{
	const SiftL0SlabPageData *sl;
	uint32		soft_rows,
				hard_rows,
				hard_pages,
				row_lim,
				page_lim;
	bool		oltp = n < SIFT_L0_MICRO_MIN;

	if (sift_l0_page_is_dir((const char *) pg))
		return false;
	sift_page_expect(rel, pg, tail, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
	href_eff_limits(&soft_rows, &hard_rows, &hard_pages);
	row_lim = oltp ? hard_rows : soft_rows;
	page_lim = oltp ? hard_pages : SIFT_L0_HEAPREF_MAX_PAGES;
	sl = (const SiftL0SlabPageData *) SiftPageGetData(pg);
	if ((sl->flags & SIFT_L0_SLAB_HEAPREF) == 0)
		return false;
	if ((sl->flags & SIFT_L0_SLAB_SEALED) != 0 && (in_place || !(oltp && hard_rows > soft_rows)))
		return false;
	if (!(sl->chain_rows < row_lim && sl->chain_pages < page_lim && sl->chain_rows + n <= page_lim * SIFT_L0_HEAPREF_CAP))
		return false;
	return !in_place || sift_l0_href_room(pg) >= n;
}

/* The chain at tail takes n more references: small OLTP appends (< SIFT_L0_MICRO_MIN) may extend up to the hard ceiling (opening a fresh page past a sealed tail); larger batches stop at the soft flush threshold */
static bool
chain_takes(Relation rel, uint64 part_id, BlockNumber tail, uint32 n)
{
	Buffer		buf = sift_blk_read(rel, tail, BUFFER_LOCK_SHARE);
	bool		ok = href_page_takes(rel, part_id, tail, BufferGetPage(buf), n, false);

	UnlockReleaseBuffer(buf);
	return ok;
}

/* A chain that has reached the hard ceiling is sealed so the next write flushes it; the soft threshold wakes async maintenance without stalling OLTP PRE_COMMIT */
static bool
seal_if_full(Relation rel, uint64 part_id, BlockNumber tail)
{
	Buffer		buf = sift_blk_read(rel, tail, BUFFER_LOCK_SHARE);
	const SiftL0SlabPageData *sl = (const SiftL0SlabPageData *) SiftPageGetData(BufferGetPage(buf));
	uint32		soft_rows,
				hard_rows,
				hard_pages;
	bool		full,
				watchdog;
	SiftXlog	x;

	href_eff_limits(&soft_rows, &hard_rows, &hard_pages);
	sift_page_expect(rel, BufferGetPage(buf), tail, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
	full = sl->chain_rows >= hard_rows || sl->chain_pages >= hard_pages;
	watchdog = full || sl->chain_rows >= soft_rows / 2 || sl->chain_pages >= SIFT_L0_HEAPREF_MAX_PAGES / 2 ||
		(sl->flags & SIFT_L0_SLAB_SEALED) != 0;
	UnlockReleaseBuffer(buf);
	if (!full)
		return watchdog;
	buf = sift_blk_read(rel, tail, BUFFER_LOCK_EXCLUSIVE);
	sl = (const SiftL0SlabPageData *) SiftPageGetData(BufferGetPage(buf));
	sift_page_expect(rel, BufferGetPage(buf), tail, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
	if (sl->chain_rows < hard_rows && sl->chain_pages < hard_pages)
	{
		UnlockReleaseBuffer(buf);
		return watchdog;
	}
	x = sift_xlog_start(rel);
	sift_l0_href_seal(sift_xlog_register(&x, buf, 0));
	sift_xlog_done(&x);
	return true;
}

/* A new chain of the refs: its first page, then the pages they need after it; its tail */
static BlockNumber
first_chain(SiftHrefIo *h, const SiftL0HeapRef *refs, uint32 n)
{
	uint32		k = Min(n, (uint32) SIFT_L0_HEAPREF_CAP);
	BlockNumber head;

	h->io.record_begin(h);
	head = sift_l0_href_first(&h->io, refs, k);
	h->io.record_done(h);
	return k < n ? sift_l0_href_chain_append(&h->io, head, refs + k, n - k) : head;
}

/* The refs at the end of the chain at head (InvalidBlockNumber: a new chain), committed as the anchor when the tail moves; its tail. The pages a failure took go to the orphan sweep */
static BlockNumber
append_chain(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *tv, const uint8 *key_lo, BlockNumber head, const SiftL0HeapRef *refs, uint32 n, const SiftL0Bounds *bounds)
{
	SiftHrefIo	h;
	BlockNumber tail;

	if (head != InvalidBlockNumber && bounds != NULL)
		sift_part_tail_widen_l0_bounds(rel, entry, tv, bounds);
	sift_href_io_init(&h, rel, (uint32) entry->part_id);
	PG_TRY();
	{
		tail = head == InvalidBlockNumber ? first_chain(&h, refs, n) : sift_l0_href_chain_append(&h.io, head, refs, n);
		if (tail != head)
		{
			SiftChainStamp st = tail != InvalidBlockNumber ? sift_l0_slab_stamp(rel, entry->part_id, tail) : (SiftChainStamp) {0};
			SiftL0Bounds nb = sift_l0_bounds_widen(head != InvalidBlockNumber, &tv->l0_bounds, bounds);

			sift_part_tail_commit_heads(rel, entry, tv, &(SiftManifestEdit) {
				.part_id = entry->part_id,.key_lo = key_lo,.set_l0_slab = true,
				.new_l0_slab_blk = tail,.new_l0_pages = st.pages,.new_l0_rows = st.count,
				.set_l0_bounds = bounds != NULL,.new_l0_bounds = nb
			});
		}
	}
	PG_CATCH();
	{
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return tail;
}

SiftL0Append
sift_l0_href_append(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftPartSpec *spec, const SiftL0Bounds *bounds, bool flush_cold)
{
	SiftPartitionEntry e;
	SiftPartTailView tv;
	BlockNumber head,
				tail;
	bool		first,
				hot_ok = n <= SIFT_L0_HOT_MAX_REFS;

	if (n > SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP)
		return SIFT_L0_NO_ROOM;
	bool		ready = false;

	while (!ready)
	{
		SiftL0Append result;
		uint32		applied,
					hot;
		bool		busy;

		CHECK_FOR_INTERRUPTS();
		hot = hot_ok ? sift_l0_hot_refs(rel, part_id, key_lo, key_hi, refs, n, bounds, &applied) : SIFT_L0_NOT_HOT;
		if (sift_l0_hot_result(hot, &result))
			return result;
		busy = sift_l0_lock_busy(rel, part_id);
		if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
			return SIFT_L0_MOVED;
		sift_part_tail_read(rel, &e, &tv);
		head = tv.l0_head;
		if (hot_ok)
		{
			SiftL0Route route = sift_l0_settle(rel, part_id, key_lo, &e, true, busy);

			if (route == SIFT_L0_HOT)
			{
				sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
				continue;
			}
			if (route == SIFT_L0_REFUSED)
			{
				sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
				return SIFT_L0_NO_ROOM;
			}
		}
		if (head == InvalidBlockNumber || chain_takes(rel, part_id, head, n))
			break;
		if (flush_cold && n < SIFT_L0_MICRO_MIN && !sift_l0_slab_is_dir(rel, part_id, head) && sift_l0_slab_is_href(rel, part_id, head))
		{
			sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
			SIFT_L0_NOTE(SIFT_L0_EV_COLD_HREF_FLUSH);
			(void) sift_l0_slab_flush_at(rel, part_id, key_lo, spec, head);
			continue;
		}
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		return SIFT_L0_NO_ROOM;
	}
	first = head == InvalidBlockNumber;
	tail = append_chain(rel, &e, &tv, key_lo, head, refs, n, bounds);
	{
		bool		watchdog = seal_if_full(rel, part_id, tail);

		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (first || watchdog)
			sift_l0_slab_request_flush_ex(rel, part_id, key_lo, watchdog);
	}
	return SIFT_L0_APPENDED;
}

static bool
href_place_room(Relation rel, uint64 part_id, BlockNumber tail, uint32 n, Buffer *locked_out)
{
	Buffer		buf;
	bool		room;

	if (tail == InvalidBlockNumber)
		return n <= SIFT_L0_HEAPREF_CAP;
	buf = sift_blk_read(rel, tail, locked_out != NULL ? BUFFER_LOCK_EXCLUSIVE : BUFFER_LOCK_SHARE);
	room = href_page_takes(rel, part_id, tail, BufferGetPage(buf), n, true);
	if (room && locked_out != NULL)
	{
		*locked_out = buf;
		return true;
	}
	UnlockReleaseBuffer(buf);
	return room;
}

static bool
l0_bounds_would_widen(const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftL0Bounds *bounds)
{
	SiftL0Bounds next;

	if (!sift_partentry_is_tail_backed(e) || tv->l0_head == InvalidBlockNumber || bounds == NULL)
		return false;
	next = sift_l0_bounds_widen(true, &tv->l0_bounds, bounds);
	return memcmp(&tv->l0_bounds, &next, sizeof(next)) != 0;
}

static bool
pd_page_head_ready(Relation rel, Page pd_pg)
{
	const SiftPendDelPageData *pd = (const SiftPendDelPageData *) SiftPageGetData(pd_pg);

	return (pd->flags & (SIFT_PEND_DEL_SETTLED | SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_SLAB)) == 0 &&
		pd->next_blk == InvalidBlockNumber &&
		FullTransactionIdIsNormal(pd->max_xid) &&
		(sift_pend_del_wait_reason(rel, false) & SIFT_PEND_DEL_WAIT_INDEX) == 0;
}

SiftL0Append
sift_l0_href_append_deleting(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftL0Bounds *bounds, const SiftPendDelRec *dels, int ndel)
{
	SiftPartitionEntry e;
	SiftPartTailView tv;
	volatile bool published = false;
	SiftManifestEdit edit = {.part_id = part_id,.key_lo = key_lo,.committed = &published};
	SiftUncommittedGuard *guard;
	SiftXlog   *x;
	uint32		holdoff;
	volatile Buffer pd_buf = InvalidBuffer;
	volatile Buffer l0_buf = InvalidBuffer;
	bool		head_ready = false;

	if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
		return SIFT_L0_MOVED;
	sift_part_tail_read(rel, &e, &tv);
	if (tv.l0_head != InvalidBlockNumber && tv.pd_head != InvalidBlockNumber && !l0_bounds_would_widen(&e, &tv, bounds))
	{
		bool		legacy_forward = false;

		pd_buf = sift_pend_del_try_lock(rel, &e, &tv, dels, ndel, &legacy_forward);
		if (pd_buf != InvalidBuffer)
		{
			Buffer		locked = InvalidBuffer;

			if (!href_place_room(rel, part_id, tv.l0_head, n, &locked))
			{
				UnlockReleaseBuffer(pd_buf);
				sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
				return SIFT_L0_NO_ROOM;
			}
			l0_buf = locked;
		}
		else if (!legacy_forward)
		{
			sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
			return SIFT_L0_NO_ROOM;
		}
	}
	if (pd_buf == InvalidBuffer)
	{
		if (!href_place_room(rel, part_id, tv.l0_head, n, NULL) || !sift_pend_del_can_place(rel, &e, &tv, dels, ndel))
		{
			sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
			return SIFT_L0_NO_ROOM;
		}
		if (tv.l0_head != InvalidBlockNumber && bounds != NULL)
			sift_part_tail_widen_l0_bounds(rel, &e, &tv, bounds);
	}
	guard = palloc(sizeof(*guard));
	x = palloc0(sizeof(*x));
	holdoff = InterruptHoldoffCount;
	sift_uncommitted_guard_init(guard, rel);
	PG_TRY();
	{
		SiftMetaNew slab_page = {InvalidBlockNumber},
					pend_page = {InvalidBlockNumber};
		Page		pd_pg = NULL,
					pg;

		if (tv.l0_head == InvalidBlockNumber)
			slab_page = sift_meta_new(rel, guard);
		if (tv.pd_head == InvalidBlockNumber)
			pend_page = sift_meta_new(rel, guard);
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_href_append") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the pages of a new slab were taken and its append failed (l0_href_append)")));	/* check-errors: allow */
#endif
		*x = sift_xlog_start(rel);
		if (tv.pd_head != InvalidBlockNumber)
		{
			Buffer		pb = pd_buf;

			pd_buf = InvalidBuffer;
			pd_pg = sift_pend_del_place(x, rel, &e, &tv, pb, dels, ndel);
		}
		else
		{
			edit.set_pend_del = true;
			edit.new_pend_del_blk = sift_pend_del_first(x, rel, pend_page, part_id, dels, ndel);
			edit.new_pend_del_pages = 1;
			edit.new_pend_del_recs = (uint64) ndel;
		}
		if (tv.l0_head != InvalidBlockNumber)
		{
			Buffer		lb = l0_buf;

			l0_buf = InvalidBuffer;
			pg = sift_xlog_register(x, lb != InvalidBuffer ? lb : sift_blk_read(rel, tv.l0_head, BUFFER_LOCK_EXCLUSIVE), 0);
		}
		else
		{
			pg = sift_xlog_register(x, sift_blk_new(rel, slab_page.blk), GENERIC_XLOG_FULL_IMAGE);
			sift_page_init_part(pg, SIFT_PT_L0_SLAB, slab_page.gen, (uint32) part_id);
			sift_l0_href_format(pg, InvalidBlockNumber, 1, 0);
			edit.set_l0_slab = true;
			edit.new_l0_slab_blk = slab_page.blk;
			edit.new_l0_pages = 1;
			edit.new_l0_rows = n;
			edit.set_l0_bounds = bounds != NULL;
			if (bounds != NULL)
				edit.new_l0_bounds = *bounds;
		}
		sift_l0_href_add(pg, refs, n);
		if (pd_pg != NULL)
			head_ready = pd_page_head_ready(rel, pd_pg);
		sift_xlog_done(x);
		if (edit.set_l0_slab || edit.set_pend_del)
			sift_part_tail_commit_heads(rel, &e, &tv, &edit);
	}
	PG_CATCH();
	{
		if (l0_buf != InvalidBuffer)
			UnlockReleaseBuffer(l0_buf);
		if (pd_buf != InvalidBuffer)
			UnlockReleaseBuffer(pd_buf);
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		sift_uncommitted_guard_rethrow(guard, published);
	}
	PG_END_TRY();
	sift_uncommitted_guard_disarm(guard);
	pfree(x);
	pfree(guard);
	if (edit.set_l0_slab || edit.set_pend_del)
		sift_pend_del_request_ready(rel, part_id, key_lo);
	else
		sift_pend_del_request_ready_at(rel, &e, &tv, head_ready);
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	if (edit.set_l0_slab)
		sift_l0_slab_request_flush(rel, part_id, key_lo);
	return SIFT_L0_APPENDED;
}

#endif							/* !SIFT_HREF_STANDALONE */
