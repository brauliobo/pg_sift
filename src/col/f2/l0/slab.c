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

/* The page of a chain, checked: share-locked to read it, exclusively to change it */
static Buffer
lock_slab(Relation rel, BlockNumber blk, uint32 part_id, int lockmode)
{
	Buffer		buf = sift_blk_read(rel, blk, lockmode);
	Page		page = BufferGetPage(buf);

	sift_page_expect(rel, page, blk, SIFT_PT_L0_SLAB, 0, part_id);
	if (SL(page)->magic != SIFT_L0_SLAB_MAGIC || !sift_page_sum_ok(page) || SiftPageGetUsed(page) < sizeof(SiftL0SlabPageData))
		SIFT_CORRUPT(rel, "Block %u: the slab of partition %u is damaged.", blk, part_id);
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
	slab_seal(page, used + b->bytes);
}


/* A compact batch: after its header, for each row the address (the first raw, then the zigzag difference to the previous), two bits for the state of each column of the row (a value, a null, a null that keeps a tag), the values, and the elements of its arrays, each behind a state byte */
enum
{
	CELL_VALUE,
	CELL_NULL,
	CELL_TAGGED
};

static inline uint64
zigzag(int64 v)
{
	return ((uint64) v << 1) ^ (uint64) (v >> 63);
}

static inline int64
unzigzag(uint64 v)
{
	return (int64) (v >> 1) ^ -(int64) (v & 1);
}

static void
put_varint(StringInfo s, uint64 v)
{
	for (; v >= 0x80; v >>= 7)
		appendStringInfoChar(s, (char) (v | 0x80));
	appendStringInfoChar(s, (char) v);
}

static uint64
get_varint(const char **p, const char *end)
{
	uint64		v = 0;

	for (int shift = 0; shift < 64; shift += 7)
	{
		uint8		b;

		if (*p >= end)
			break;
		b = (uint8) *(*p)++;
		v |= (uint64) (b & 0x7F) << shift;
		if (!(b & 0x80))
			return v;
	}
	SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside a number"));
}

static int
cell_state(const SiftCell *c)
{
	return !c->isnull ? CELL_VALUE : c->tag != 0 ? CELL_TAGGED : CELL_NULL;
}

static void
put_value(StringInfo s, SiftCellKind kind, const SiftCell *c)
{
	if (kind == SIFT_CELL_INT)
		put_varint(s, zigzag(c->i));
	else if (kind == SIFT_CELL_F8)
		appendBinaryStringInfo(s, (const char *) &c->f, sizeof(double));
	else
	{
		put_varint(s, c->slen);
		appendBinaryStringInfo(s, c->s, c->slen);
	}
}

static void
put_tag(StringInfo s, const SiftCell *c)
{
	appendStringInfoChar(s, (char) c->tag);
	put_varint(s, c->xp != NULL ? (uint64) c->xplen + 1 : 0);
	if (c->xp != NULL)
		appendBinaryStringInfo(s, c->xp, c->xplen);
}

static void
get_cell(const char **p, const char *end, SiftCellKind kind, int state, SiftCell *c)
{
	*c = (SiftCell) {.isnull = state != CELL_VALUE};
	if (state == CELL_VALUE && kind == SIFT_CELL_INT)
		c->i = unzigzag(get_varint(p, end));
	else if (state == CELL_VALUE && kind == SIFT_CELL_F8)
	{
		memcpy(&c->f, *p, sizeof(double));
		*p += sizeof(double);
	}
	else if (state == CELL_VALUE)
	{
		c->slen = (uint32) get_varint(p, end);
		c->s = *p;
		*p += c->slen;
	}
	else if (state == CELL_TAGGED)
	{
		uint64		xp;

		c->tag = (uint8) *(*p)++;
		xp = get_varint(p, end);
		if (xp > 0)
		{
			c->xplen = (uint32) (xp - 1);
			c->xp = *p;
			*p += c->xplen;
		}
	}
	if (*p > end)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside a value"));
}

static void
put_row_compact(StringInfo s, const SiftRowBuf *rb, int r)
{
	int			ntop = 0;
	char	   *mask;
	int			masklen;

	for (int c = 0; c < rb->ncols; c++)
		ntop += !sift_rowbuf_is_child(rb, c);
	masklen = (2 * ntop + 7) / 8;
	mask = palloc0(masklen);
	for (int c = 0, k = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
		{
			SiftCell	cell = sift_rowbuf_cell(rb, c, r);

			mask[(2 * k) / 8] |= (char) (cell_state(&cell) << ((2 * k) % 8));
			k++;
		}
	appendBinaryStringInfo(s, mask, masklen);
	for (int c = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
		{
			SiftCell	cell = sift_rowbuf_cell(rb, c, r);

			if (cell.isnull && cell.tag != 0)
				put_tag(s, &cell);
			else if (!cell.isnull)
				put_value(s, rb->kinds[c], &cell);
		}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
			for (uint32 j = rb->estart[g][r]; j < rb->estart[g][r + 1]; j++)
			{
				int			c = rb->children[k];
				SiftCell	cell = sift_rowbuf_cell(rb, c, j);

				appendStringInfoChar(s, (char) cell_state(&cell));
				if (cell.isnull && cell.tag != 0)
					put_tag(s, &cell);
				else if (!cell.isnull)
					put_value(s, rb->kinds[c], &cell);
			}
	}
}

/* The record of rows [from, to) as a compact batch */
static StringInfo
encode_compact(const SiftRowBuf *rb, int from, int to)
{
	StringInfo	s = makeStringInfo();
	SiftL0BatchHeader *h;

	enlargeStringInfo(s, SIFT_L0_COMPACT_HDR);
	s->len = SIFT_L0_COMPACT_HDR;
	memset(s->data, 0, SIFT_L0_COMPACT_HDR);
	for (int r = from; r < to; r++)
	{
		if (r == from)
			appendBinaryStringInfo(s, (const char *) &rb->tid[r], sizeof(uint64));
		else
			put_varint(s, zigzag((int64) (rb->tid[r] - rb->tid[r - 1])));
		put_row_compact(s, rb, r);
	}
	while (s->len % 8 != 0)
		appendStringInfoChar(s, '\0');
	h = (SiftL0BatchHeader *) s->data;
	h->nrows = to - from;
	h->flags = SIFT_L0_BATCH_ROW_COMPACT;
	h->bytes = s->len;
	h->xmin = rb->xmin[from];
	h->cmin = rb->cmin[from];
	return s;
}

static const char *
get_row_compact(const char *p, const char *end, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 *tid, bool first)
{
	SiftCell   *cells = palloc0(Max(rb->ncols, 1) * sizeof(SiftCell));
	SiftCell  **elem = palloc0(Max(rb->ncols, 1) * sizeof(SiftCell *));
	const uint8 *mask;
	uint8		key[SIFT_BOUND_BYTES];
	int			ntop = 0;

	if (first)
	{
		if (end - p < (ptrdiff_t) sizeof(uint64))
			SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside an address"));
		memcpy(tid, p, sizeof(uint64));
		p += sizeof(uint64);
	}
	else
		*tid += (uint64) unzigzag(get_varint(&p, end));
	for (int c = 0; c < rb->ncols; c++)
		ntop += !sift_rowbuf_is_child(rb, c);
	if (end - p < (2 * ntop + 7) / 8)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside its null bits"));
	mask = (const uint8 *) p;
	p += (2 * ntop + 7) / 8;
	for (int c = 0, k = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
		{
			get_cell(&p, end, rb->kinds[c], (mask[(2 * k) / 8] >> ((2 * k) % 8)) & 3, &cells[c]);
			k++;
		}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		uint32		cnt = cells[rb->groups[gi]].isnull ? 0 : (uint32) cells[rb->groups[gi]].i;

		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
		{
			int			c = rb->children[k];

			if (cnt > (uint64) (end - p))
				SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch holds %u elements in %ld bytes", cnt, (long) (end - p)));
			elem[c] = palloc(Max(cnt, 1) * sizeof(SiftCell));
			for (uint32 j = 0; j < cnt; j++)
			{
				int			state;

				if (p >= end)
					SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside an element"));
				state = (uint8) *p++;
				get_cell(&p, end, rb->kinds[c], state, &elem[c][j]);
			}
		}
	}
	sift_row_key(spec, cells, *tid, key);
	sift_rowbuf_add(rb, *tid, b->xmin, b->cmin, 0, key, cells, (const SiftCell *const *) elem);
	for (int c = 0; c < rb->ncols; c++)
		if (elem[c] != NULL)
			pfree(elem[c]);
	pfree(elem);
	pfree(cells);
	return p;
}

static void
read_compact(SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b)
{
	const char *p = (const char *) b + SIFT_L0_COMPACT_HDR,
			   *end = (const char *) b + b->bytes;
	uint64		tid = 0;

	for (int r = 0; r < b->nrows; r++)
		p = get_row_compact(p, end, rb, spec, b, &tid, r == 0);
}

/* The batches of rows [0, n) of rb, one for each run of the same (xmin, cmin) */
static void
encode_batches(const SiftRowBuf *rb, StringInfo *recs, int *nrecs)
{
	SiftColIn  *cols = palloc(Max(rb->ncols, 1) * sizeof(SiftColIn));
	SiftColIn  *gcols = palloc(Max(rb->ncols, 1) * sizeof(SiftColIn));
	SiftRows	all = {0};
	bool		have_all = false;

	*nrecs = 0;
	for (int from = 0; from < rb->n;)
	{
		int			to = from + 1,
					room;
		StringInfo	s;
		SiftL0BatchHeader *h;
		SiftGranuleIn gi;
		uint8		lo[SIFT_BOUND_BYTES],
					hi[SIFT_BOUND_BYTES];

		while (to < rb->n && rb->xmin[to] == rb->xmin[from] && rb->cmin[to] == rb->cmin[from])
			to++;
		if (to - from < SIFT_L0_COMPACT_ROWS)
		{
			recs[(*nrecs)++] = encode_compact(rb, from, to);
			from = to;
			continue;
		}
		if (!have_all)
		{
			all = sift_rowbuf_rows((SiftRowBuf *) rb, cols, &(SiftPartSpec) {.ncols = rb->ncols});
			have_all = true;
		}
		room = sift_rows_granule_len(&all, from);
		to = Min(to, from + room);
		s = makeStringInfo();
		for (int c = 0; c < rb->ncols; c++)
			gcols[c] = sift_colin_slice(&all.cols[c], all.cols[c].group1 > 0 ? (int) all.cols[all.cols[c].group1 - 1].eoff[from] : from);
		gi = (SiftGranuleIn) {.nrows = to - from,.ncols = rb->ncols,.tid = rb->tid + from,.cols = gcols,.min_xid = InvalidFullTransactionId,
		.max_xid = InvalidFullTransactionId};
		for (uint32 i = 0; i < sizeof(SiftL0BatchHeader); i++)
			appendStringInfoChar(s, '\0');
		(void) sift_granule_encode(s, &gi);
		memcpy(lo, rb->keys[from], SIFT_BOUND_BYTES);
		memcpy(hi, rb->keys[from], SIFT_BOUND_BYTES);
		for (int r = from + 1; r < to; r++)
		{
			if (memcmp(rb->keys[r], lo, SIFT_BOUND_BYTES) < 0)
				memcpy(lo, rb->keys[r], SIFT_BOUND_BYTES);
			if (memcmp(rb->keys[r], hi, SIFT_BOUND_BYTES) > 0)
				memcpy(hi, rb->keys[r], SIFT_BOUND_BYTES);
		}
		h = (SiftL0BatchHeader *) s->data;
		h->nrows = to - from;
		h->bytes = s->len;
		h->xmin = rb->xmin[from];
		h->cmin = rb->cmin[from];
		memcpy(h->key_lo, lo, SIFT_BOUND_BYTES);
		memcpy(h->key_hi, hi, SIFT_BOUND_BYTES);
		recs[(*nrecs)++] = s;
		from = to;
	}
}

/* What the chain at head holds: its tail, pages and rows; true when its tail is sealed, so that it takes no more batches before it is flushed */
static bool
chain_totals(Relation rel, uint32 part_id, BlockNumber head, BlockNumber *tail, int *pages, uint32 *rows)
{
	bool		sealed = false;

	*pages = 0;
	*rows = 0;
	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf = lock_slab(rel, blk, part_id, BUFFER_LOCK_SHARE);

		*tail = blk;
		(*pages)++;
		*rows += SL(BufferGetPage(buf))->page_rows;
		sealed = (SL(BufferGetPage(buf))->flags & SIFT_L0_SLAB_SEALED) != 0;
		blk = SL(BufferGetPage(buf))->next_blk;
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

	if (sift_l0_slab_is_dir(rel, part_id, head))
		return sift_l0_dir_rows(rel, part_id, head);
	if (sift_l0_slab_is_href(rel, part_id, head))
		return sift_l0_href_chain_rows(rel, part_id, head);
	(void) chain_totals(rel, (uint32) part_id, head, &tail, &pages, &rows);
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
	if (pages >= SIFT_L0_SLAB_MAX_PAGES || nrows + ((const SiftL0BatchHeader *) rec)->nrows >= sift_limit(l0_slab_flush_rows, SIFT_L0_SLAB_FLUSH_ROWS))
	{
		SL(pg)->flags |= SIFT_L0_SLAB_SEALED;
		slab_seal(pg, SiftPageGetUsed(pg));
	}
}

/* A chain of batches as an append finds it: read once, then kept up to date in memory as the append places its batches */
typedef struct SlabChain
{
	BlockNumber tail;			/* InvalidBlockNumber: no chain */
	int			pages;
	uint32		rows;
	bool		sealed;
	bool		live;			/* a flush left a directory that took writes meanwhile: the chain is not the first of an empty partition */
} SlabChain;

static SlabChain
chain_of(Relation rel, uint32 part_id, BlockNumber head)
{
	SlabChain	c = {.tail = InvalidBlockNumber};

	if (head != InvalidBlockNumber)
		c.sealed = chain_totals(rel, part_id, head, &c.tail, &c.pages, &c.rows);
	return c;
}

/* The chain is not sealed and nbatches more pages keep it within SIFT_L0_SLAB_MAX_PAGES */
static bool
chain_has_room(const SlabChain *c, int nbatches)
{
	return !c->sealed && c->pages + nbatches <= SIFT_L0_SLAB_MAX_PAGES;
}

/*
 * A chain that holds as many rows or pages as it may is written out as an L0 part before the rows go on, so that the micro-slab turns over every SIFT_L0_SLAB_FLUSH_ROWS rows and the
 * commits that follow land in the fresh slab, where a transaction that found the chain full wrote a part and a manifest commit of its own. A chain of references is no chain of batches:
 * batches go behind none, so it is written out whatever it holds. The chain an append of nbatches batches finds behind head, none after a write, or none with live set when the write left a
 * directory that its writers had put rows into; the caller holds the lock of the partition.
 */
static SlabChain
chain_to_append(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber head, int nbatches)
{
	SlabChain	c = {.tail = InvalidBlockNumber};
	SiftPartitionEntry after;

	if (head == InvalidBlockNumber)
		return c;
	if (!sift_l0_slab_is_dir(rel, part_id, head) && !sift_l0_slab_is_href(rel, part_id, head))
	{
		c = chain_of(rel, (uint32) part_id, head);
		if (chain_has_room(&c, nbatches))
			return c;
	}
	(void) sift_l0_slab_flush(rel, part_id, key_lo, spec);
	return (SlabChain) {.tail = InvalidBlockNumber,.live = sift_manifest_find_entry(rel, part_id, key_lo, &after) && after.l0_slab_blk != InvalidBlockNumber};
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

	encode_batches(rows, recs, &nrecs);
	if (nrecs != 1 || chain_totals(rel, (uint32) part_id, head, &tail, &pages, &nrows))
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

	encode_batches(rows, recs, &nrecs);
	if (nrecs != 1 || recs[0]->len > SLAB_ROOM)
		return false;
	*blk = page.blk;
	pg = sift_xlog_register(x, sift_blk_new(rel, *blk), GENERIC_XLOG_FULL_IMAGE);
	slab_init(pg, page.gen, (uint32) part_id, InvalidBlockNumber);
	slab_seal(pg, sizeof(SiftL0SlabPageData));
	add_batch(pg, recs[0]->data);
	return true;
}

/* The batch in a page of its own behind the tail of the chain (none: the first page, which the entry of the partition names), the page and the link from the tail in one record */
static void
add_page(Relation rel, uint64 part_id, const uint8 *key_lo, SlabChain *c, const char *rec)
{
	SiftMetaNew page = sift_meta_new(rel);
	BlockNumber blk = page.blk;
	SiftXlog	x = sift_xlog_start(rel);
	Page		pg = sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);

	slab_init(pg, page.gen, (uint32) part_id, InvalidBlockNumber);
	slab_seal(pg, sizeof(SiftL0SlabPageData));
	add_batch(pg, rec);
	if (c->tail == InvalidBlockNumber)
	{
		SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.set_l0_slab = true,.new_l0_slab_blk = blk};

		sift_xlog_done(&x);
		sift_manifest_commit(rel, &e);
	}
	else
	{
		Page		prev = sift_xlog_register(&x, lock_slab(rel, c->tail, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE), 0);

		SL(prev)->next_blk = blk;
		SL(prev)->flags |= SIFT_L0_SLAB_SEALED;
		slab_seal(prev, SiftPageGetUsed(prev));
		sift_xlog_done(&x);
	}
	c->tail = blk;
	c->pages++;
}

/* The batch at the end of the tail page when it fits there, else in a page of its own; c follows the chain */
static void
place_or_add(Relation rel, uint64 part_id, const uint8 *key_lo, SlabChain *c, const char *rec)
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
		add_page(rel, part_id, key_lo, c, rec);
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

	encode_batches(rows, recs, &nrecs);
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
		c = chain_to_append(rel, part_id, key_lo, spec, e.l0_slab_blk, nrecs);
		break;
	}
	first = c.tail == InvalidBlockNumber;
	if (c.live || c.pages + nrecs > SIFT_L0_SLAB_MAX_PAGES)
	{
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		return SIFT_L0_NO_ROOM;
	}
	for (int i = 0; i < nrecs; i++)
		place_or_add(rel, part_id, key_lo, &c, recs[i]->data);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	if (first)
		sift_l0_slab_request_flush(rel, part_id);
	return SIFT_L0_APPENDED;
}

SiftL0Append
sift_l0_slab_append_deleting(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftPendDelRec *dels, int ndel,
							 const SiftPartSpec *spec)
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
	if (e.l0_slab_blk != InvalidBlockNumber && sift_l0_slab_is_dir(rel, part_id, e.l0_slab_blk))
	{
		UnlockPage(rel, lock, ExclusiveLock);
		return SIFT_L0_NO_ROOM;
	}
	if (chain_to_append(rel, part_id, key_lo, spec, e.l0_slab_blk, 1).tail == InvalidBlockNumber && e.l0_slab_blk != InvalidBlockNumber)
		e = sift_manifest_read_range(rel, key_lo, NULL).entries[0];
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

static void
decode_batch(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b)
{
	SiftGranuleView v;
	SiftRowVer *vers;

	if ((b->flags & SIFT_L0_BATCH_ROW_COMPACT) != 0)
	{
		read_compact(rb, spec, b);
		return;
	}
	v = sift_granule_open(rel, (const char *) b + sizeof(SiftL0BatchHeader), b->bytes - sizeof(SiftL0BatchHeader), NULL);
	/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
	vers = palloc(b->nrows * sizeof(SiftRowVer));
	for (int r = 0; r < b->nrows; r++)
		vers[r] = (SiftRowVer) {b->xmin, b->cmin};
	sift_rowbuf_add_granule(rb, &v, vers, spec, NULL);
}

typedef struct DirDecode
{
	Relation	rel;
	SiftRowBuf *rb;
	const SiftPartSpec *spec;
	BlockNumber *pages;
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

	decode_batch(d->rel, d->rb, d->spec, b);
}

static void
read_dir_batches(Relation rel, uint64 part_id, BlockNumber anchor, SiftRowBuf *rb, const SiftPartSpec *spec, BlockNumber **pages, int *npages)
{
	SiftHrefIo	h;
	DirDecode	d = {.rel = rel,.rb = rb,.spec = spec,.pages = pages != NULL ? palloc(SIFT_L0_SHARD_ABS_MAX * sizeof(BlockNumber)) : NULL,.cap = SIFT_L0_SHARD_ABS_MAX};
	SiftL0ScanVisitor v = {.batch = dir_batch,.page = dir_page,.ctx = &d};

	sift_href_io_init(&h, rel, (uint32) part_id);
	sift_l0_scan(&h.io, anchor, &v, true);
	if (pages != NULL)
		*pages = d.pages;
	if (npages != NULL)
		*npages = d.np;
}

static void
read_batches(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, BlockNumber **pages, int *npages)
{
	int			np = 0,
				cap = SIFT_L0_SLAB_MAX_PAGES;

	if (sift_l0_slab_is_dir(rel, part_id, head))
	{
		read_dir_batches(rel, part_id, head, rb, spec, pages, npages);
		return;
	}
	if (pages != NULL)
		*pages = palloc(cap * sizeof(BlockNumber));
	for (BlockNumber blk = head; blk != InvalidBlockNumber;)
	{
		Buffer		buf = lock_slab(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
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
			decode_batch(rel, rb, spec, b);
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

void
sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages)
{
	if (sift_l0_slab_is_href(rel, part_id, head))
		sift_l0_href_read(rel, part_id, head, rb, spec, snap, NULL, pages, npages);
	else
		read_batches(rel, part_id, head, rb, spec, pages, npages);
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

	read_batches(rel, part_id, head, rb, spec, &pages, &npages);
	sift_l0_slab_publish(rel, part_id, key_lo, spec, rb, pages, npages);
	sift_rowbuf_free(rb);
}

bool
sift_l0_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec)
{
	SiftManifestRead mr;
	BlockNumber head;

	SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
	SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
	head = sift_manifest_lock_part(rel, &part_id, &key_lo, &mr)->l0_slab_blk;
	if (head == InvalidBlockNumber)
	{
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
		return false;
	}
	if (sift_l0_slab_is_dir(rel, part_id, head))
		sift_l0_hot_flush(rel, part_id, key_lo, head);
	else if (sift_l0_slab_is_href(rel, part_id, head))
		sift_l0_href_flush_chain(rel, part_id, key_lo, spec, head);
	else
		flush_batches(rel, part_id, key_lo, spec, head);
	mr = sift_manifest_read_range(rel, key_lo, NULL);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	sift_f2_maint_note_parts(rel, mr.entries, 1, NULL, NULL);
	return true;
}
