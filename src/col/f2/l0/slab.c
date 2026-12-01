/*
 * col/l0_slab.c - the OLTP micro-slab of a partition (col/l0_slab.h).
 */
#include "core/host.h"
#include "core/limits.h"

#include "access/xlog.h"
#include "lib/stringinfo.h"
#include "storage/lmgr.h"

#include "col/f2/cache.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/compact/compact.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/batch_codec.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "core/damage.h"
#include "core/f2/gate.h"
#include "core/page_io.h"

#define SL(p)	((SiftL0SlabPageData *) SiftPageGetData(p))
#define SLAB_ROOM	(SIFT_PAGE_PAYLOAD - sizeof(SiftL0SlabPageData))

static void
slab_seal(Page page, uint32 used)
{
	SiftPageSetUsed(page, used);
	sift_page_seal(page);
}

static void
slab_init(Page page, uint64 gen, uint32 part_id, BlockNumber next)
{
	sift_page_init_part(page, SIFT_PT_L0_SLAB, gen, part_id);
	SL(page)->magic = SIFT_L0_SLAB_MAGIC;
	SL(page)->next_blk = next;
	SL(page)->min_xid = SL(page)->max_xid = InvalidFullTransactionId;
}

static void
check_slab(Relation rel, Buffer buf, uint32 part_id)
{
	Page		page = BufferGetPage(buf);
	BlockNumber blk = BufferGetBlockNumber(buf);

	sift_page_expect(rel, page, blk, SIFT_PT_L0_SLAB, 0, part_id);
	if (SL(page)->magic != SIFT_L0_SLAB_MAGIC || !sift_page_sum_ok(page) || SiftPageGetUsed(page) < sizeof(SiftL0SlabPageData))
		SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is damaged.", blk, part_id);
}

static Buffer
lock_slab(Relation rel, BlockNumber blk, uint32 part_id, int lockmode)
{
	Buffer		buf = sift_blk_read(rel, blk, lockmode);

	check_slab(rel, buf, part_id);
	return buf;
}

static void
widen(Page page, const SiftL0BatchHeader *b)
{
	FullTransactionId f = sift_xid_to_fxid(b->xmin);

	if (!FullTransactionIdIsValid(SL(page)->min_xid) || FullTransactionIdPrecedes(f, SL(page)->min_xid))
		SL(page)->min_xid = f;
	if (!FullTransactionIdIsValid(SL(page)->max_xid) || FullTransactionIdFollows(f, SL(page)->max_xid))
		SL(page)->max_xid = f;
}

static void
add_batch(Page page, const char *rec)
{
	const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) rec;
	uint32		used = SiftPageGetUsed(page);

	memcpy(SiftPageGetData(page) + used, rec, b->bytes);
	SL(page)->nbatches++;
	SL(page)->page_rows += b->nrows;
	widen(page, b);
	SiftPageSetUsed(page, used + b->bytes);
}


/* What the chain at head holds: its tail, pages and rows; true when its tail is sealed, so that it takes no more batches before it is flushed */
static bool
chain_totals(Relation rel, uint32 part_id, BlockNumber head, BlockNumber *tail, int *pages, uint32 *rows, bool *reverse)
{
	bool		sealed = false;

	*pages = 0;
	*rows = 0;
	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf = lock_slab(rel, blk, part_id, BUFFER_LOCK_SHARE);
		const SiftL0SlabPageData *sl = SL(BufferGetPage(buf));

		*tail = blk;
		*reverse = (sl->flags & SIFT_L0_SLAB_REV) != 0;
		sealed = (sl->flags & SIFT_L0_SLAB_SEALED) != 0;
		if (*reverse)
		{
			*pages = sl->chain_pages;
			*rows = sl->chain_rows;
			UnlockReleaseBuffer(buf);
			break;
		}
		(*pages)++;
		*rows += sl->page_rows;
		blk = sl->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return sealed;
}

uint64
sift_l0_slab_rows(Relation rel, uint64 part_id, BlockNumber head)
{
	BlockNumber tail;
	int			pages;
	uint32		rows;
	bool		reverse;

	if (sift_l0_slab_is_dir(rel, part_id, head))
		return sift_l0_dir_rows(rel, part_id, head);
	if (sift_l0_slab_is_href(rel, part_id, head))
		return sift_l0_href_chain_rows(rel, part_id, head);
	(void) chain_totals(rel, (uint32) part_id, head, &tail, &pages, &rows, &reverse);
	return rows;
}

SiftChainStamp
sift_l0_slab_stamp(Relation rel, uint64 part_id, BlockNumber head)
{
	SiftChainStamp st = {0};

	if (sift_l0_slab_is_dir(rel, part_id, head))
		return sift_l0_dir_stamp(rel, part_id, head);
	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf = lock_slab(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
		const SiftL0SlabPageData *sl = SL(BufferGetPage(buf));

		st.lsn += PageGetLSN(BufferGetPage(buf));
		st.count += sl->page_rows;
		st.pages++;
		if (!FullTransactionIdIsValid(st.max_xid) || FullTransactionIdFollows(sl->max_xid, st.max_xid))
			st.max_xid = sl->max_xid;
		blk = sl->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return st;
}

static bool
batch_fits(Page page, const char *rec)
{
	return SiftPageGetUsed(page) + ((const SiftL0BatchHeader *) rec)->bytes <= SIFT_PAGE_PAYLOAD;
}

/* Adds the batch to the tail page of the chain (pages, nrows: what the chain holds before it), which is sealed when the chain has reached its limits */
static void
place_batch(Page pg, const char *rec, int pages, uint32 nrows)
{
	add_batch(pg, rec);
	if ((SL(pg)->flags & SIFT_L0_SLAB_REV) != 0)
		SL(pg)->chain_rows = nrows + ((const SiftL0BatchHeader *) rec)->nrows;
	if (pages >= SIFT_L0_SLAB_MAX_PAGES || nrows + ((const SiftL0BatchHeader *) rec)->nrows >= sift_limit(l0_slab_flush_rows, SIFT_L0_SLAB_FLUSH_ROWS))
		SL(pg)->flags |= SIFT_L0_SLAB_SEALED;
	slab_seal(pg, SiftPageGetUsed(pg));
}

/* A chain of batches as an append finds it: read once, then kept up to date in memory as the append places its batches */
typedef struct SlabChain
{
	BlockNumber tail;			/* InvalidBlockNumber: no chain */
	int			pages;
	uint32		rows;
	bool		sealed;
	bool		reverse;
	bool		live;			/* a flush left a directory that took writes meanwhile: the chain is not the first of an empty partition */
} SlabChain;

static SlabChain
chain_of(Relation rel, uint32 part_id, BlockNumber head)
{
	SlabChain	c = {.tail = InvalidBlockNumber,.reverse = true};

	if (head != InvalidBlockNumber)
		c.sealed = chain_totals(rel, part_id, head, &c.tail, &c.pages, &c.rows, &c.reverse);
	return c;
}

/* The chain is not sealed and nbatches more pages keep it within SIFT_L0_SLAB_MAX_PAGES */
static bool
chain_has_room(const SlabChain *c, int nbatches)
{
	return !c->sealed && c->pages + nbatches <= SIFT_L0_SLAB_MAX_PAGES;
}

static SlabChain
chain_to_append(Relation rel, uint64 part_id, BlockNumber head)
{
	if (head == InvalidBlockNumber)
		return (SlabChain) {.tail = InvalidBlockNumber,.reverse = true};
	if (sift_l0_slab_is_dir(rel, part_id, head) || sift_l0_slab_is_href(rel, part_id, head))
		return (SlabChain) {.tail = InvalidBlockNumber,.live = true};
	return chain_of(rel, (uint32) part_id, head);
}

bool
sift_l0_slab_place(SiftXlog *x, Relation rel, uint64 part_id, BlockNumber head, const SiftRowBuf *rows)
{
	/* check-memory: allow the rows of one transaction batch, which work_mem bounds */
	StringInfo *recs = palloc((rows->n + 1) * sizeof(StringInfo));
	int			nrecs,
				pages = 0;
	uint32		nrows = 0;
	BlockNumber tail = InvalidBlockNumber;
	Buffer		buf;
	bool		reverse;

	sift_l0_encode_batches(rows, recs, &nrecs);
	if (nrecs != 1 || chain_totals(rel, (uint32) part_id, head, &tail, &pages, &nrows, &reverse))
		return false;
	buf = lock_slab(rel, tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE);
	if (!batch_fits(BufferGetPage(buf), recs[0]->data))
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	place_batch(sift_xlog_register(x, buf, 0), recs[0]->data, pages, nrows);
	return true;
}

bool
sift_l0_slab_first(SiftXlog *x, Relation rel, SiftMetaNew page, uint64 part_id, const SiftRowBuf *rows, BlockNumber *blk)
{
	/* check-memory: allow the rows of one transaction batch, which work_mem bounds */
	StringInfo *recs = palloc((rows->n + 1) * sizeof(StringInfo));
	int			nrecs;
	Page		pg;

	sift_l0_encode_batches(rows, recs, &nrecs);
	if (nrecs != 1 || recs[0]->len > SLAB_ROOM)
		return false;
	*blk = page.blk;
	pg = sift_xlog_register(x, sift_blk_new(rel, *blk), GENERIC_XLOG_FULL_IMAGE);
	slab_init(pg, page.gen, (uint32) part_id, InvalidBlockNumber);
	SL(pg)->flags = SIFT_L0_SLAB_REV;
	SL(pg)->chain_pages = 1;
	slab_seal(pg, sizeof(SiftL0SlabPageData));
	place_batch(pg, recs[0]->data, 1, 0);
	return true;
}

/* A new reverse tail links to the former tail. A forward chain keeps its original anchor. */
static void
add_page(Relation rel, uint64 part_id, SlabChain *c, const char *rec)
{
	SiftMetaNew page = sift_meta_new(rel);
	BlockNumber blk = page.blk;
	SiftXlog	x = sift_xlog_start(rel);
	Page		pg = sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);

	slab_init(pg, page.gen, (uint32) part_id, c->reverse ? c->tail : InvalidBlockNumber);
	if (c->reverse)
	{
		SL(pg)->flags = SIFT_L0_SLAB_REV;
		SL(pg)->chain_pages = c->pages + 1;
	}
	slab_seal(pg, sizeof(SiftL0SlabPageData));
	place_batch(pg, rec, c->pages + 1, c->rows);
	if (!c->reverse)
	{
		Page prev = sift_xlog_register(&x, lock_slab(rel, c->tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE), 0);

		SL(prev)->next_blk = blk;
		SL(prev)->flags |= SIFT_L0_SLAB_SEALED;
		slab_seal(prev, SiftPageGetUsed(prev));
	}
	sift_xlog_done(&x);
	c->tail = blk;
	c->pages++;
}

/* The batch at the end of the tail page when it fits there, else in a page of its own; c follows the chain */
static void
place_or_add(Relation rel, uint64 part_id, SlabChain *c, const char *rec)
{
	Buffer		buf = InvalidBuffer;

	if (c->tail != InvalidBlockNumber)
		buf = lock_slab(rel, c->tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE);
	if (BufferIsValid(buf) && batch_fits(BufferGetPage(buf), rec))
	{
		SiftXlog	x = sift_xlog_start(rel);

		place_batch(sift_xlog_register(&x, buf, 0), rec, c->pages, c->rows);
		sift_xlog_done(&x);
	}
	else
	{
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		add_page(rel, part_id, c, rec);
	}
	c->rows += ((const SiftL0BatchHeader *) rec)->nrows;
}

SiftL0Append
sift_l0_slab_append(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftPartSpec *spec)
{
	/* check-memory: allow the rows of one transaction batch, which work_mem bounds */
	StringInfo *recs = palloc((rows->n + 1) * sizeof(StringInfo));
	int			nrecs;
	bool		hot_ok,
				first;
	SiftPartitionEntry e;
	SlabChain	c;
	BlockNumber anchor;

	sift_l0_encode_batches(rows, recs, &nrecs);
	for (int i = 0; i < nrecs; i++)
		if (recs[i]->len > SLAB_ROOM)
			return SIFT_L0_NO_ROOM;
	hot_ok = nrecs == 1 && recs[0]->len <= SIFT_L0_GC_MAX_BYTES;
	for (;;)
	{
		const SiftL0BatchHeader *rec = (const SiftL0BatchHeader *) recs[0]->data;
		uint32		applied;
		bool		busy;

		CHECK_FOR_INTERRUPTS();
		if (hot_ok && sift_l0_hot_batches(rel, part_id, key_lo, &rec, 1, &applied) == SIFT_L0_GC_APPLIED)
			return SIFT_L0_APPENDED;
		busy = sift_l0_lock_busy(rel, part_id);
		if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
			return SIFT_L0_MOVED;
		if (hot_ok && sift_l0_settle(rel, part_id, key_lo, &e, false, busy) == SIFT_L0_HOT)
		{
			UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
			continue;
		}
		c = chain_to_append(rel, part_id, e.l0_slab_blk);
		if (!c.live && chain_has_room(&c, nrecs))
			break;
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		if (e.l0_slab_blk == InvalidBlockNumber || !sift_l0_slab_flush(rel, part_id, key_lo, spec))
			return SIFT_L0_NO_ROOM;
	}
	first = c.tail == InvalidBlockNumber;
	anchor = c.tail;
	for (int i = 0; i < nrecs; i++)
		place_or_add(rel, part_id, &c, recs[i]->data);
	if (c.reverse && c.tail != anchor)
		sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = part_id,.key_lo = key_lo,.set_l0_slab = true,.new_l0_slab_blk = c.tail});
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	if (first)
		sift_l0_slab_request_flush(rel, part_id);
	return SIFT_L0_APPENDED;
}

SiftL0Append
sift_l0_slab_append_deleting(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftPendDelRec *dels, int ndel)
{
	SiftPartitionEntry e;
	BlockNumber lock = SIFT_PART_LOCK_BLKNO(part_id);
	SiftManifestEdit edit = {.part_id = part_id,.key_lo = key_lo};
	SiftMetaNew slab_page = {InvalidBlockNumber},
				pend_page = {InvalidBlockNumber};
	bool		slab_used = false,
				pend_used = false;
	SiftXlog	x;
	bool		fused;

	if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &e))
		return SIFT_L0_MOVED;
	SlabChain	c = chain_to_append(rel, part_id, e.l0_slab_blk);

	if (c.live || !chain_has_room(&c, 1))
	{
		UnlockPage(rel, lock, ExclusiveLock);
		return SIFT_L0_NO_ROOM;
	}
	if (e.l0_slab_blk == InvalidBlockNumber)
		slab_page = sift_meta_new(rel);
	if (e.pend_del_blk == InvalidBlockNumber)
		pend_page = sift_meta_new(rel);
	x = sift_xlog_start(rel);
	fused = e.pend_del_blk == InvalidBlockNumber || sift_pend_del_place(&x, rel, part_id, e.pend_del_blk, dels, ndel);
	if (fused && e.l0_slab_blk == InvalidBlockNumber)
	{
		edit.set_l0_slab = true;
		fused = slab_used = sift_l0_slab_first(&x, rel, slab_page, part_id, rows, &edit.new_l0_slab_blk);
	}
	else if (fused)
		fused = sift_l0_slab_place(&x, rel, part_id, e.l0_slab_blk, rows);
	if (fused && e.pend_del_blk == InvalidBlockNumber)
	{
		edit.set_pend_del = true;
		edit.new_pend_del_blk = sift_pend_del_first(&x, rel, pend_page, part_id, dels, ndel);
		pend_used = true;
	}
	if (fused)
	{
		sift_xlog_done(&x);
		if (edit.set_l0_slab || edit.set_pend_del)
			sift_manifest_commit(rel, &edit);
	}
	else
	{
		sift_xlog_abort(&x);
		for (int i = 0; i < x.n; i++)
			UnlockReleaseBuffer(x.buf[i]);
	}
	if (slab_page.blk != InvalidBlockNumber && !(fused && slab_used))
		sift_meta_new_release(rel, slab_page);
	if (pend_page.blk != InvalidBlockNumber && !(fused && pend_used))
		sift_meta_new_release(rel, pend_page);
	UnlockPage(rel, lock, ExclusiveLock);
	if (fused && edit.set_l0_slab)
		sift_l0_slab_request_flush(rel, part_id);
	return fused ? SIFT_L0_APPENDED : SIFT_L0_NO_ROOM;
}

typedef struct DirDecode
{
	Relation	rel;
	SiftRowBuf *rb;
	const SiftPartSpec *spec;
	BlockNumber *pages;
	uint64		tid;
	int			np;
	int			cap;
} DirDecode;

static void
dir_page(void *ctx, BlockNumber blk, const char *pg)
{
	DirDecode  *d = ctx;

	if (d->pages == NULL)
		return;
	if (d->np == d->cap)
		d->pages = repalloc(d->pages, (d->cap *= 2) * sizeof(BlockNumber));
	d->pages[d->np++] = blk;
}

static void
dir_batch(void *ctx, const SiftL0BatchHeader *b)
{
	DirDecode  *d = ctx;

	sift_l0_decode_batch(d->rel, d->rb, d->spec, b, d->tid);
}

static void
read_dir_batches(Relation rel, uint64 part_id, BlockNumber anchor, SiftRowBuf *rb, const SiftPartSpec *spec, uint64 tid, BlockNumber **pages, int *npages)
{
	SiftHrefIo	h;
	DirDecode	d = {.rel = rel,.rb = rb,.spec = spec,.tid = tid,.pages = pages != NULL ? palloc(SIFT_L0_SHARD_ABS_MAX * sizeof(BlockNumber)) : NULL,.cap = SIFT_L0_SHARD_ABS_MAX};
	SiftL0ScanVisitor v = {.batch = dir_batch,.page = dir_page,.ctx = &d};

	sift_href_io_init(&h, rel, (uint32) part_id);
	sift_l0_scan(&h.io, anchor, &v, true);
	if (pages != NULL)
		*pages = d.pages;
	if (npages != NULL)
		*npages = d.np;
}

static void
read_batches(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, uint64 tid, Buffer first, BlockNumber **pages, int *npages)
{
	int			np = 0,
				cap = SIFT_L0_SLAB_MAX_PAGES;

	if (sift_l0_page_is_dir(BufferGetPage(first)))
	{
		UnlockReleaseBuffer(first);
		read_dir_batches(rel, part_id, head, rb, spec, tid, pages, npages);
		return;
	}
	check_slab(rel, first, (uint32) part_id);
	if (pages != NULL)
		*pages = palloc(cap * sizeof(BlockNumber));
	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf = blk == head ? first : lock_slab(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
		Page		pg = BufferGetPage(buf);
		uint32		used = SiftPageGetUsed(pg),
					off = sizeof(SiftL0SlabPageData);

		for (int i = 0; i < SL(pg)->nbatches; i++)
		{
			const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) (SiftPageGetData(pg) + off);
			bool		compact;

			if (off + SIFT_L0_COMPACT_HDR > used)
				SIFT_CORRUPT(rel, "Block %u: batch %d of the slab is outside the page.", blk, i);
			compact = (b->flags & SIFT_L0_BATCH_ROW_COMPACT) != 0;
			if (b->bytes % 8 != 0 || off + b->bytes > used || b->bytes <= (compact ? SIFT_L0_COMPACT_HDR : sizeof(SiftL0BatchHeader)))
				SIFT_CORRUPT(rel, "Block %u: batch %d of the slab is outside the page.", blk, i);
			sift_l0_decode_batch(rel, rb, spec, b, tid);
			off += b->bytes;
		}
		if (pages != NULL)
		{
			if (np == cap)
				*pages = repalloc(*pages, (cap *= 2) * sizeof(BlockNumber));
			(*pages)[np] = blk;
		}
		np++;
		blk = SL(pg)->next_blk;
		UnlockReleaseBuffer(buf);
	}
	if (npages != NULL)
		*npages = np;
}

static void
read_slab(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, uint64 tid, BlockNumber **pages, int *npages)
{
	Buffer first = sift_blk_read(rel, head, BUFFER_LOCK_SHARE);
	Page page = BufferGetPage(first);
	bool href = sift_l0_page_is_dir(page) ? (SIFT_L0_DIR(page)->dir_flags & SIFT_L0_DIR_HEAPREF) != 0 : sift_l0_href_is(page);

	if (href)
	{
		UnlockReleaseBuffer(first);
		sift_l0_href_read(rel, part_id, head, rb, spec, snap, NULL, pages, npages);
	}
	else
		read_batches(rel, part_id, head, rb, spec, tid, first, pages, npages);
}

void
sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages)
{
	read_slab(rel, part_id, head, rb, spec, snap, 0, pages, npages);
}

void
sift_l0_slab_read_tid(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, uint64 tid)
{
	read_slab(rel, part_id, head, rb, spec, snap, tid, NULL, NULL);
}

bool
sift_l0_slab_write_part(Relation rel, uint64 part_id, const SiftPartSpec *spec, SiftRowBuf *rb, SiftPartDesc *d)
{
	SiftCompressTier tier = rb->n >= SIFT_L0_TO_L1_DIRECT_ROWS ? SIFT_TIER_WARM_L1 : SIFT_TIER_HOT_L0;
	SiftColIn  *cols;
	SiftRows	r;

	if (rb->n == 0)
		return false;
	cols = palloc(Max(spec->ncols, 1) * sizeof(SiftColIn));
	sift_rowbuf_sort(rb, spec);
	sift_rowbuf_cluster(rb, spec, tier);
	r = sift_rowbuf_rows(rb, cols, spec);
	*d = sift_part_write_rows(rel, (uint32) part_id, sift_manifest_new_gen(rel, 1), rb->n >= SIFT_L0_TO_L1_DIRECT_ROWS ? 1 : 0, tier, &r);
	return true;
}

void
sift_l0_slab_publish(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, SiftRowBuf *rb, const BlockNumber *pages, int npages)
{
	SiftExtent *rel_ext = palloc(Max(npages, 1) * sizeof(SiftExtent));
	SiftPartDesc d;
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.set_l0_slab = true,.new_l0_slab_blk = InvalidBlockNumber,.add_parts = &d,.key_sig = sift_f2_spec_key_sig(spec)};

	e.nadd = sift_l0_slab_write_part(rel, part_id, spec, rb, &d);
	for (int i = 0; i < npages; i++)
		rel_ext[i] = (SiftExtent) {pages[i], 1};
	e.release = rel_ext;
	e.nrelease = npages;
	sift_manifest_commit(rel, &e);
	pfree(rel_ext);
}

/* The chain of batches at head, written out as a part; the caller holds the lock of the partition */
static void
flush_batches(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber head)
{
/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(spec);
	BlockNumber *pages;
	int			npages;

	sift_l0_slab_read(rel, part_id, head, rb, spec, NULL, &pages, &npages);
	sift_l0_slab_publish(rel, part_id, key_lo, spec, rb, pages, npages);
	sift_rowbuf_free(rb);
}

bool
sift_l0_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec)
{
	SiftPartitionEntry entry;
	BlockNumber head;
	BlockNumber flush_lock;
	LOCKTAG		tag;
	bool		nested;
	const uint8 *start = key_lo;
	const uint64 requested = part_id;

	SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
	SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_PART_LOCK_BLKNO(part_id));
	nested = LockHeldByMe(&tag, ExclusiveLock, false);
	for (;;)
	{
		sift_manifest_lock_part(rel, &part_id, &key_lo, &entry);
		head = entry.l0_slab_blk;
		flush_lock = SIFT_SLAB_FLUSH_LOCK_BLKNO(part_id);
		if (head != InvalidBlockNumber && ConditionalLockPage(rel, flush_lock, ExclusiveLock))
			break;
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		if (head == InvalidBlockNumber || nested)
			return false;
		LockPage(rel, flush_lock, ExclusiveLock);
		UnlockPage(rel, flush_lock, ExclusiveLock);
		key_lo = start;
		part_id = requested;
	}
	if (!sift_l0_hot_flush(rel, part_id, key_lo, spec, head))
	{
		if (sift_l0_slab_is_href(rel, part_id, head))
			sift_l0_href_flush_chain(rel, part_id, key_lo, spec, head);
		else
			flush_batches(rel, part_id, key_lo, spec, head);
	}
	sift_manifest_find_key(rel, key_lo, &entry);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	UnlockPage(rel, flush_lock, ExclusiveLock);
	sift_f2_maint_note_parts(rel, &entry, 1, NULL, NULL);
	return true;
}
