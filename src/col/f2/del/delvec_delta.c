/*
 * col/f2/del/delvec_delta.c - the codec of the deletion vector, its palette of deleters and its in-place delta tail (col/f2/del/delvec_delta.h).
 */
#include "core/host.h"

#include "col/f2/del/delvec_delta.h"
#include "core/f2/meta.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/xlog.h"

#ifndef SIFT_HREF_STANDALONE
#include "access/transam.h"
#include "storage/lmgr.h"

#include "col/f2/cache.h"
#include "col/f2/part/idx.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/manifest/manifest.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/popcount.h"
#include "core/horizon.h"
#include "core/tempfile.h"
#include "core/xid_cache.h"
#endif

#define DV_HDR(pg)	((SiftDvHeaderData *) SiftPageGetData(pg))

uint32
sift_dvd_base_crc(const char *bytes, uint32 base_len)
{
	/* check-memory: allow the base vector copy while computing its delta-tail checksum */
	char	   *tmp = MemoryContextAllocHuge(CurrentMemoryContext, base_len);
	uint32		crc;

	memcpy(tmp, bytes, base_len);
	memset(tmp + offsetof(SiftDvHeaderData, xid_min), 0, 2 * sizeof(FullTransactionId));
	memset(tmp + offsetof(SiftDvHeaderData, ndead_total), 0, sizeof(uint64));
	memset(tmp + offsetof(SiftDvHeaderData, stream_len), 0, sizeof(uint32));
	memset(tmp + offsetof(SiftDvHeaderData, pad), 0, sizeof(uint32));
	crc = sift_crc32c(tmp + 12, base_len - 12);
	pfree(tmp);
	return crc;
}

/* ---- deserialize ---- */

/* The rows the chunks of the tail name for one granule, in the order the chunks come: a row named twice keeps the first deleter */
typedef struct DeltaRow
{
	uint16		row;
	uint32		seq;
	SiftDvXmaxEntry x;
} DeltaRow;

typedef struct DeltaBucket
{
	uint32		gid;
	uint16		grows;
	int			n;
	int			cap;
	DeltaRow   *rows;
	FullTransactionId xid_max;
} DeltaBucket;

typedef struct DeltaBuckets
{
	DeltaBucket *b;
	int			n;
	int			cap;
	int32	   *slots;			/* the place in b plus one, 0: empty; a power of two long, at most half full */
	uint32		mask;
	uint32		seq;
} DeltaBuckets;

static void
buckets_free(DeltaBuckets *bs)
{
	for (int i = 0; i < bs->n; i++)
		pfree(bs->b[i].rows);
	pfree(bs->b);
	pfree(bs->slots);
}

static void
buckets_init(DeltaBuckets *bs)
{
	*bs = (DeltaBuckets) {.cap = 16,.mask = 63};
	bs->b = palloc(bs->cap * sizeof(DeltaBucket));
	bs->slots = palloc0((bs->mask + 1) * sizeof(int32));
}

static void
buckets_rehash(DeltaBuckets *bs)
{
	pfree(bs->slots);
	bs->mask = bs->mask * 2 + 1;
	bs->slots = palloc0((bs->mask + 1) * sizeof(int32));
	for (int i = 0; i < bs->n; i++)
	{
		uint32		h = (uint32) (sift_fmix64(bs->b[i].gid) & bs->mask);

		while (bs->slots[h] != 0)
			h = (h + 1) & bs->mask;
		bs->slots[h] = i + 1;
	}
}

static DeltaBucket *
bucket_of(DeltaBuckets *bs, uint32 gid, uint16 grows)
{
	uint32		h = (uint32) (sift_fmix64(gid) & bs->mask);

	for (; bs->slots[h] != 0; h = (h + 1) & bs->mask)
		if (bs->b[bs->slots[h] - 1].gid == gid)
			return &bs->b[bs->slots[h] - 1];
	if (bs->n == bs->cap)
	{
		bs->cap *= 2;
		bs->b = repalloc(bs->b, bs->cap * sizeof(DeltaBucket));
	}
	bs->b[bs->n] = (DeltaBucket) {.gid = gid,.grows = grows,.cap = 16,.rows = palloc(16 * sizeof(DeltaRow))};
	bs->slots[h] = ++bs->n;
	if ((uint64) bs->n * 2 > (uint64) bs->mask + 1)
		buckets_rehash(bs);
	return &bs->b[bs->n - 1];
}

static void
bucket_add(DeltaBuckets *bs, uint32 gid, uint16 grows, const uint16 *rows, uint32 n, SiftDvXmaxEntry x, const SiftDvOps *ops)
{
	DeltaBucket *b = bucket_of(bs, gid, grows);

	if (b->n + (int) n > b->cap)
	{
		b->cap = Max(b->cap * 2, b->n + (int) n);
		/* check-memory: allow the rows of the chunks of one delta tail, which a fold of the tail bounds */
		b->rows = repalloc(b->rows, b->cap * sizeof(DeltaRow));
	}
	for (uint32 r = 0; r < n; r++)
		b->rows[b->n++] = (DeltaRow) {.row = rows[r],.seq = bs->seq,.x = x};
	bs->seq++;
	if (TransactionIdIsValid(x.xmax))
	{
		FullTransactionId f = ops->fxid(ops->ctx, x.xmax);

		if (!FullTransactionIdIsValid(b->xid_max) || FullTransactionIdFollows(f, b->xid_max))
			b->xid_max = f;
	}
}

static int
delta_row_cmp(const void *a, const void *b)
{
	const DeltaRow *x = a;
	const DeltaRow *y = b;

	if (x->row != y->row)
		return x->row < y->row ? -1 : 1;
	return x->seq < y->seq ? -1 : x->seq > y->seq;
}

static int
bucket_cmp(const void *a, const void *b)
{
	const DeltaBucket *x = a;
	const DeltaBucket *y = b;

	return x->gid < y->gid ? -1 : x->gid > y->gid;
}

/* The rows of the bucket ascending, a row once (its first deleter) */
static void
bucket_settle(DeltaBucket *b)
{
	int			k = 0;

	qsort(b->rows, b->n, sizeof(DeltaRow), delta_row_cmp);
	for (int i = 0; i < b->n; i++)
		if (k == 0 || b->rows[k - 1].row != b->rows[i].row)
			b->rows[k++] = b->rows[i];
	b->n = k;
}

void
sift_dvd_gran_union(SiftDvGran *g, const SiftDvGran *t)
{
	uint16	   *nr = palloc((g->ndead + t->ndead) * sizeof(uint16));
	SiftDvXmaxEntry *nx = palloc((g->ndead + t->ndead) * sizeof(SiftDvXmaxEntry));
	int			a = 0,
				i = 0,
				k = 0;

	while (a < g->ndead || i < t->ndead)
	{
		if (i == t->ndead || (a < g->ndead && g->rows[a] <= t->rows[i]))
		{
			i += i < t->ndead && g->rows[a] == t->rows[i];
			nr[k] = g->rows[a];
			nx[k++] = g->xmax[a++];
		}
		else
		{
			nr[k] = t->rows[i];
			nx[k++] = t->xmax[i++];
		}
	}
	pfree(g->rows);
	pfree(g->xmax);
	g->rows = nr;
	g->xmax = nx;
	g->ndead = k;
	if (FullTransactionIdIsValid(t->xid_max) && (!FullTransactionIdIsValid(g->xid_max) || FullTransactionIdFollows(t->xid_max, g->xid_max)))
		g->xid_max = t->xid_max;
}

static SiftDvGran
gran_new(const DeltaBucket *b)
{
	SiftDvGran	g = {.granule_id = b->gid,.granule_rows = b->grows,.ndead = b->n,.xid_max = b->xid_max};

	g.rows = palloc(Max(b->n, 1) * sizeof(uint16));
	g.xmax = palloc(Max(b->n, 1) * sizeof(SiftDvXmaxEntry));
	for (int i = 0; i < b->n; i++)
	{
		g.rows[i] = b->rows[i].row;
		g.xmax[i] = b->rows[i].x;
	}
	return g;
}

/* The vector with the rows of every bucket: one merge of the granules of the vector with the buckets, both ascending by granule */
static void
buckets_apply(SiftDv *dv, DeltaBuckets *bs)
{
	SiftDvGran *out = palloc((dv->ndirty + bs->n) * sizeof(SiftDvGran));
	int			a = 0,
				k = 0;

	qsort(bs->b, bs->n, sizeof(DeltaBucket), bucket_cmp);
	for (int i = 0; i < bs->n; i++)
	{
		bucket_settle(&bs->b[i]);
		while (a < dv->ndirty && dv->gran[a].granule_id < bs->b[i].gid)
			out[k++] = dv->gran[a++];
		if (a < dv->ndirty && dv->gran[a].granule_id == bs->b[i].gid)
		{
			SiftDvGran	t = gran_new(&bs->b[i]);

			sift_dvd_gran_union(&dv->gran[a], &t);
			pfree(t.rows);
			pfree(t.xmax);
			out[k++] = dv->gran[a++];
		}
		else
			out[k++] = gran_new(&bs->b[i]);
	}
	while (a < dv->ndirty)
		out[k++] = dv->gran[a++];
	pfree(dv->gran);
	dv->gran = out;
	dv->ndirty = k;
}

static const char *
decode_granule(SiftDvGran *g, const SiftDvGranuleEntry *e, const SiftDvGranuleEntry *prev, const SiftDvHeaderData *h, const char *bytes, uint32 end, const uint16 *granule_rows)
{
	uint32		nr;
	uint16		kind = e->kind & SIFT_DVG_KIND_MASK;
	bool		single = (e->kind & SIFT_DVG_SINGLE_XMAX) != 0,
				rle = (e->kind & SIFT_DVG_RLE_XMAX) != 0;

	if ((e->kind & ~(SIFT_DVG_KIND_MASK | SIFT_DVG_SINGLE_XMAX | SIFT_DVG_RLE_XMAX)) != 0 || (single && rle))
		return "a granule of the deletion vector has flags that no form of the vector has";
	if ((single && (!(h->flags & SIFT_DV_FLAG_SINGLE_XMAX) || e->xmax_off == 0)) || (rle && (!(h->flags & SIFT_DV_FLAG_RLE_XMAX) || e->xmax_off == 0)))
		return "a granule of the deletion vector keeps its deleters in a form the vector does not say it has";
	if (e->granule_id >= h->ngranules || (prev != NULL && e->granule_id <= prev->granule_id) || e->ndead == 0)
		return "the deletion vector lists a granule out of order";
	g->granule_id = e->granule_id;
	nr = granule_rows[e->granule_id];
	if (nr > SIFT_GRANULE_ROWS || e->ndead > nr)
		return "a granule of the deletion vector has too many dead rows";
	g->granule_rows = nr;
	g->ndead = e->ndead;
	g->xid_max = e->xid_max;
	g->rows = palloc(g->ndead * sizeof(uint16));
	g->xmax = palloc0(g->ndead * sizeof(SiftDvXmaxEntry));
	if (kind == SIFT_DV_ALL_DEAD)
	{
		if ((uint32) g->ndead != nr)
			return "a granule is all dead with a count that is not its rows";
		for (uint32 r = 0; r < nr; r++)
			g->rows[r] = r;
	}
	else if (kind == SIFT_DV_ARRAY16 && (uint64) e->payload_off + g->ndead * sizeof(uint16) <= end)
		memcpy(g->rows, bytes + e->payload_off, g->ndead * sizeof(uint16));
	else if (kind == SIFT_DV_BITMAP && (uint64) e->payload_off + SIFT_DV_BITMAP_BYTES <= end)
	{
		const uint8 *bm = (const uint8 *) bytes + e->payload_off;
		int			k = 0;

		for (uint32 i = 0; i < SIFT_DV_BITMAP_BYTES; i++)
			for (uint32 bits = bm[i]; bits != 0; bits &= bits - 1)
			{
				const uint32 row = i * 8 + pg_rightmost_one_pos32(bits);

				if (row >= nr || k == g->ndead)
					return "the bitmap of a granule has extra or out of range dead rows";
				g->rows[k++] = row;
			}
		if (k != g->ndead)
			return "the bitmap of a granule holds another count of dead rows than its entry";
	}
	else
		return "a granule of the deletion vector has a kind or a payload that is not in the vector";
	for (int r = 0; r < g->ndead; r++)
		if (g->rows[r] >= nr || (r > 0 && g->rows[r] <= g->rows[r - 1]))
			return "a granule lists a dead row out of order or out of range";
	if (e->xmax_off == 0)
		return NULL;
	if (rle)
	{
		uint16		nu;
		const uint8 *idx;
		SiftDvXmaxEntry uniq[SIFT_DVG_RLE_MAX_UNIQ];

		if ((uint64) e->xmax_off + 4 > end)
			return "the palette of deleters of a granule lies outside the vector";
		memcpy(&nu, bytes + e->xmax_off, sizeof(nu));
		if (nu < 2 || nu > SIFT_DVG_RLE_MAX_UNIQ || (uint64) e->xmax_off + 4 + nu * sizeof(SiftDvXmaxEntry) + g->ndead > end)
			return "the palette of deleters of a granule has a size that is not one or lies outside the vector";
		memcpy(uniq, bytes + e->xmax_off + 4, nu * sizeof(SiftDvXmaxEntry));
		idx = (const uint8 *) bytes + e->xmax_off + 4 + nu * sizeof(SiftDvXmaxEntry);
		for (int r = 0; r < g->ndead; r++)
		{
			if (idx[r] >= nu)
				return "a dead row names a deleter past the palette of its granule";
			g->xmax[r] = uniq[idx[r]];
		}
		return NULL;
	}
	if ((uint64) e->xmax_off + (single ? 1 : g->ndead) * sizeof(SiftDvXmaxEntry) > end)
		return "the deleters of a granule lie outside the vector";
	for (int r = 0; r < g->ndead; r++)
		memcpy(&g->xmax[r], bytes + e->xmax_off + (single ? 0 : r * sizeof(SiftDvXmaxEntry)), sizeof(SiftDvXmaxEntry));
	return NULL;
}

const char *
sift_dvd_read_granule(SiftDvGran *g, const SiftDvGranuleEntry *e, const SiftDvGranuleEntry *prev, const SiftDvHeaderData *h, const char *bytes, uint32 end, const uint16 *granule_rows)
{
	const char *why;

	*g = (SiftDvGran) {0};
	why = decode_granule(g, e, prev, h, bytes, end, granule_rows);
	if (why != NULL && g->rows != NULL)
	{
		pfree(g->rows);
		pfree(g->xmax);
	}
	return why;
}

static const char *
decode_chunk_hdr(const char *p, uint32 avail, SiftDvDeltaChunkHdr32 *out, Size *hdr_bytes, uint32 *need)
{
	uint16		magic;

	if (avail < sizeof(uint16))
		return "a chunk of the delta tail is cut off";
	memcpy(&magic, p, sizeof(magic));
	if (magic == SIFT_DV_DELTA_MAGIC)
	{
		SiftDvDeltaChunkHdr c;

		if (avail < sizeof(c))
			return "a chunk of the delta tail is cut off";
		memcpy(&c, p, sizeof(c));
		*out = (SiftDvDeltaChunkHdr32) {.magic = c.magic,.nmarks = c.nmarks,.granule_id = c.granule_id,.chunk_flags = c.chunk_flags,.xmax = c.xmax,.cmax = c.cmax};
		*hdr_bytes = sizeof(c);
		*need = SIFT_DV_CHUNK_BYTES(c.nmarks);
		return NULL;
	}
	if (magic == SIFT_DV_DELTA_MAGIC32)
	{
		if (avail < sizeof(*out))
			return "a chunk of the delta tail is cut off";
		memcpy(out, p, sizeof(*out));
		*hdr_bytes = sizeof(*out);
		*need = SIFT_DV_CHUNK32_BYTES(out->nmarks);
		return out->pad != 0 ? "a chunk of the delta tail has non-zero padding" : NULL;
	}
	return "a chunk of the delta tail has no magic, no rows, a granule that is not in the part or flags that are not its";
}

const char *
sift_dvd_read_tail(SiftDv *dv, const char *bytes, uint32 from, uint32 len, const uint16 *granule_rows, uint32 ngranules, const SiftDvOps *ops)
{
	DeltaBuckets bs;
	const char *why = NULL;

	buckets_init(&bs);
	for (uint32 pos = from; pos < len && why == NULL;)
	{
		SiftDvDeltaChunkHdr32 c = {0};
		uint32		need = 0;
		Size		hdr_bytes = 0;

		why = decode_chunk_hdr(bytes + pos, len - pos, &c, &hdr_bytes, &need);
		if (why == NULL && (c.nmarks == 0 || c.nmarks > SIFT_DV_DELTA_MAX_MARKS || c.granule_id >= ngranules || (c.chunk_flags & ~SIFT_DV_DELTA_SETTLED) != 0))
			why = "a chunk of the delta tail has no magic, no rows, a granule that is not in the part or flags that are not its";
		if (why == NULL && (need > len - pos || ((c.chunk_flags & SIFT_DV_DELTA_SETTLED) != 0 && (c.xmax != InvalidTransactionId || c.cmax != 0))))
			why = "a chunk of the delta tail lies outside the vector or is settled and has a deleter";
		if (why == NULL)
		{
			uint16	   *rows = palloc(c.nmarks * sizeof(uint16));

			memcpy(rows, bytes + pos + hdr_bytes, c.nmarks * sizeof(uint16));
			for (uint32 r = 0; r < c.nmarks && why == NULL; r++)
				if (rows[r] >= granule_rows[c.granule_id] || (r > 0 && rows[r] <= rows[r - 1]))
					why = "a chunk of the delta tail lists a row out of order or out of range";
			if (why == NULL)
				bucket_add(&bs, c.granule_id, granule_rows[c.granule_id], rows, c.nmarks, (SiftDvXmaxEntry) {c.xmax, c.cmax}, ops);
			pfree(rows);
			pos += need;
		}
	}
	if (why == NULL)
		buckets_apply(dv, &bs);
	buckets_free(&bs);
	return why;
}

const char *
sift_dvd_check_stream(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, uint32 *base_len)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	bool		tail;

	if (len < sizeof(SiftDvHeaderData) || h->magic != SIFT_DV_MAGIC || h->version != SIFT_DV_VERSION || h->stream_len != len)
		return "the deletion vector has the wrong magic or size";
	tail = (h->flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
	if (tail && (h->pad < sizeof(SiftDvHeaderData) || h->pad > len || (h->pad & 3) != 0))
		return "the delta tail of the deletion vector starts outside it";
	*base_len = tail ? h->pad : len;
	if (h->crc32c != (tail ? sift_dvd_base_crc(bytes, *base_len) : sift_crc32c(bytes + 12, len - 12)))
		return "the deletion vector has the wrong checksum";
	if (h->part_gen != part_gen || h->dv_gen != dv_gen || sizeof(SiftDvHeaderData) + (uint64) h->ndirty_granules * sizeof(SiftDvGranuleEntry) > *base_len)
		return "the deletion vector belongs to another part or generation";
	return NULL;
}

SiftDv *
sift_dvd_deserialize(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows, const SiftDvOps *ops, const char **why)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	const SiftDvGranuleEntry *ent = (const SiftDvGranuleEntry *) (bytes + sizeof(SiftDvHeaderData));
	SiftDv	   *dv;
	uint32		base_len = 0;

	if ((*why = sift_dvd_check_stream(bytes, len, part_gen, dv_gen, &base_len)) != NULL)
		return NULL;
	dv = palloc0(sizeof(SiftDv));
	dv->part_gen = part_gen;
	dv->dv_gen = dv_gen;
	dv->ngranules = h->ngranules;
	dv->stream_flags = h->flags;
	dv->stream_xid_max = h->xid_max;
	/* check-memory: allow one granule slot per dirty granule of the deletion vector */
	dv->gran = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(h->ndirty_granules, 1) * sizeof(SiftDvGran));
	memset(dv->gran, 0, (Size) Max(h->ndirty_granules, 1) * sizeof(SiftDvGran));
	for (uint32 i = 0; i < h->ndirty_granules && *why == NULL; i++)
	{
		*why = sift_dvd_read_granule(&dv->gran[dv->ndirty], &ent[i], i > 0 ? &ent[i - 1] : NULL, h, bytes, base_len, granule_rows);
		dv->ndirty += *why == NULL;
	}
	if (*why == NULL && base_len < len)
		*why = sift_dvd_read_tail(dv, bytes, base_len, len, granule_rows, h->ngranules, ops);
	if (*why != NULL)
	{
		for (int i = 0; i < dv->ndirty; i++)
		{
			pfree(dv->gran[i].rows);
			pfree(dv->gran[i].xmax);
		}
		pfree(dv->gran);
		pfree(dv);
		return NULL;
	}
	return dv;
}

SiftDv *
sift_dvd_deserialize_packed(const char *bytes, uint64 len, uint64 nrows, uint32 grow, const SiftGranuleDesc *dir,
							const SiftDvOps *ops, const char **why)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	const bool head = len >= sizeof(*h) && h->stream_len >= sizeof(*h) && (h->flags & SIFT_DV_FLAG_DELTA_TAIL) == 0;
	const uint64 tail = head ? (uint64) h->ngranules * sizeof(uint16) : 0;
	const bool packed = head && len == h->stream_len + tail;
	const bool bare = head && !packed && dir == NULL && len == h->stream_len;
	uint64		rows = 0;
	uint16	   *grows;
	SiftDv	   *dv = NULL;
	*why = "the packed deletion vector has invalid base granule row counts";
	if (!packed && !bare && !(head && dir != NULL && len == h->stream_len))
		return NULL;
	grows = palloc_array(uint16, Max(h->ngranules, 1));
	if (packed)
		memcpy(grows, bytes + h->stream_len, (Size) tail);
	else if (bare && !sift_dvd_bare_rows(bytes, h->stream_len, grow, nrows, grows))
		goto done;
	for (uint32 g = 0; g < h->ngranules; g++)
	{
		if (!packed && !bare)
			grows[g] = dir[g].nrows;
		if (grows[g] == 0 || grows[g] > SIFT_GRANULE_ROWS || (dir != NULL && grows[g] != dir[g].nrows))
			goto done;
		rows += grows[g];
	}
	if (rows == nrows)
		dv = sift_dvd_deserialize(bytes, h->stream_len, h->part_gen, h->dv_gen, grows, ops, why);
done:
	pfree(grows);
	return dv;
}

#ifndef SIFT_HREF_STANDALONE

/* ---- the server side: buffers, records, the manifest ---- */

static bool
horizon_committed(void *ctx, TransactionId xmax)
{
	SiftHorizonStatus st = sift_xid_horizon_status(&((SiftDvHorizon *) ctx)->hc, xmax);

	return st == SIFT_H_COMMITTED_OLD || st == SIFT_H_COMMITTED_NEW;
}

static FullTransactionId
horizon_fxid(void *ctx, TransactionId xmax)
{
	return sift_xid_fxid_at(((SiftDvHorizon *) ctx)->hc.next, xmax);
}

void
sift_dvd_horizon_open(SiftDvHorizon *h)
{
	sift_xid_horizon_init(&h->hc, InvalidFullTransactionId);
	h->ops = (SiftDvOps) {.ctx = h,.committed = horizon_committed,.fxid = horizon_fxid};
}

static pg_noinline void
write_queued_try(Relation rel, const SiftDvQPage *q, int nq, SiftXlog *x, uint32 holdoff)
{
	PG_TRY();
	{
		*x = sift_xlog_start(rel);
		for (int i = 0; i < nq; i++)
		{
			Page		pg = sift_xlog_register(x, sift_blk_new(rel, q[i].blk), GENERIC_XLOG_FULL_IMAGE);

			sift_page_init_part(pg, SIFT_PT_DELVEC, q[i].gen, q[i].part_id);
			if (q[i].n > 0)
				memcpy(SiftPageGetData(pg), q[i].bytes, q[i].n);
			SiftPageSetUsed(pg, q[i].n);
		}
		sift_xlog_done(x);
		sift_maint_written((uint64) nq * BLCKSZ);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

static void
write_queued(Relation rel, const SiftDvQPage *q, int nq)
{
	SiftXlog	x = {0};

	write_queued_try(rel, q, nq, &x, InterruptHoldoffCount);
}

static pg_noinline void
dv_write_streams_guarded(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *local_guard)
{
	PG_TRY();
	{
		sift_dv_write_streams_body(rel, part_id, streams, descs, n, local_guard, write_queued);
	}
	PG_CATCH();
	{
		HOLD_INTERRUPTS();
		sift_uncommitted_guard_abort_quiet(local_guard);
		RESUME_INTERRUPTS();
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_dv_write_streams(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *guard)
{
	if (guard != NULL)
		sift_dv_write_streams_body(rel, part_id, streams, descs, n, guard, write_queued);
	else
	{
		SiftUncommittedGuard local_guard;

		sift_uncommitted_guard_init(&local_guard, rel);
		dv_write_streams_guarded(rel, part_id, streams, descs, n, &local_guard);
		sift_uncommitted_guard_disarm(&local_guard);
	}
}

/* The header of the deletion vector at blk (of generation gen, 0: any), share-locked in *buf: another page, magic or version, or a tail outside its stream is damage */
static const SiftDvHeaderData *
dv_head(Relation rel, BlockNumber blk, uint64 gen, Buffer *buf)
{
	const SiftDvHeaderData *h;

	*buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	sift_page_expect(rel, BufferGetPage(*buf), blk, SIFT_PT_DELVEC, gen, SIFT_PART_ID_ANY);
	h = DV_HDR(BufferGetPage(*buf));
	if (h->magic != SIFT_DV_MAGIC || h->version != SIFT_DV_VERSION ||
		((h->flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 && (h->pad < sizeof(SiftDvHeaderData) || h->pad > h->stream_len || (h->pad & 3) != 0)))
		SIFT_CORRUPT(rel, "Block %u: the deletion vector has the wrong magic or a tail outside its stream.", blk);
	return h;
}

uint32
sift_dv_stream_len(Relation rel, BlockNumber dv_blk)
{
	return sift_dv_stamp(rel, dv_blk).pages;
}

SiftChainStamp
sift_dv_stamp(Relation rel, BlockNumber dv_blk)
{
	Buffer		buf;
	const SiftDvHeaderData *h = dv_head(rel, dv_blk, 0, &buf);
	SiftChainStamp c = {.lsn = PageGetLSN(BufferGetPage(buf)),.count = h->ndead_total,.pages = h->stream_len,.max_xid = h->xid_max};

	UnlockReleaseBuffer(buf);
	return c;
}

uint64
sift_dv_part_ndead(Relation rel, const SiftPartDesc *d)
{
	return d->dv_blk != InvalidBlockNumber ? sift_dv_stamp(rel, d->dv_blk).count : d->ndead;
}

uint32
sift_dv_refresh_desc(Relation rel, SiftPartDesc *d)
{
	Buffer		buf;
	const SiftDvHeaderData *h;
	uint32		len;

	if (d->dv_blk == InvalidBlockNumber)
		return 0;
	h = dv_head(rel, d->dv_blk, d->dv_gen, &buf);
	len = h->stream_len;
	d->ndead = h->ndead_total;
	d->dv_max_xid = h->xid_max;
	d->flags = (d->flags & ~SIFT_PART_FLAG_DV_SETTLED) |
		((h->flags & SIFT_DV_FLAG_ALL_SETTLED) ? SIFT_PART_FLAG_DV_SETTLED : 0);
	UnlockReleaseBuffer(buf);
	return len;
}

static uint32
count_bits(const uint64 *bits, uint32 ngranules)
{
	uint32		n = 0;

	for (uint32 w = 0; w < ((uint64) ngranules + 63) / 64; w++)
		n += sift_pc64(bits[w]);
	return n;
}

uint32
sift_dv_dirty_granules(Relation rel, const SiftPartDesc *d, const uint16 *granule_rows, uint32 ngranules, uint64 *dirty_bits)
{
	Buffer		buf;
	const SiftDvHeaderData *h;
	uint64	   *bits = dirty_bits;
	bool		own = false;

	if (d->dv_blk == InvalidBlockNumber)
		return 0;
	h = dv_head(rel, d->dv_blk, d->dv_gen, &buf);
	if (dirty_bits == NULL && (h->flags & SIFT_DV_FLAG_DELTA_TAIL) == 0)
	{
		uint32		ndirty = h->ndirty_granules;

		UnlockReleaseBuffer(buf);
		return ndirty;
	}
	if (d->dv_nblocks > 1)
	{
		SiftDv	   *dv;
		uint32		ndirty = h->ndirty_granules;

		UnlockReleaseBuffer(buf);
		if (granule_rows == NULL)
			return ndirty;
		dv = sift_dv_read(rel, d, 0, granule_rows);
		if (dv == NULL)
			return 0;
		for (int i = 0; i < dv->ndirty; i++)
		{
			if (dirty_bits != NULL && dv->gran[i].granule_id < ngranules)
				dirty_bits[dv->gran[i].granule_id >> 6] |= UINT64CONST(1) << (dv->gran[i].granule_id & 63);
			sift_dv_gran_free(&dv->gran[i]);
		}
		ndirty = (uint32) dv->ndirty;
		pfree(dv->gran);
		pfree(dv);
		return ndirty;
	}
	if (bits == NULL)
	{
		bits = palloc0(((uint64) ngranules + 63) / 64 * sizeof(uint64));
		own = true;
	}
	{
		const SiftDvGranuleEntry *ent = (const SiftDvGranuleEntry *) ((const char *) h + sizeof(SiftDvHeaderData));
		const uint32 end = h->stream_len;
		const uint32 base_end = (h->flags & SIFT_DV_FLAG_DELTA_TAIL) ? h->pad : end;

		if (end > SIFT_PAGE_PAYLOAD || sizeof(SiftDvHeaderData) + (uint64) h->ndirty_granules * sizeof(SiftDvGranuleEntry) > base_end)
			SIFT_CORRUPT(rel, "Block %u: the deletion vector of part %llu lists more granules than it holds.", d->dv_blk, (unsigned long long) d->part_gen);
		for (uint32 i = 0; i < h->ndirty_granules; i++)
			if (ent[i].granule_id < ngranules)
				bits[ent[i].granule_id >> 6] |= UINT64CONST(1) << (ent[i].granule_id & 63);
		if ((h->flags & SIFT_DV_FLAG_DELTA_TAIL) != 0)
		{
			uint32		pos = h->pad;

		while (pos < end)
		{
			SiftDvDeltaChunkHdr32 c = {0};
			uint32		need = 0;
			Size		hdr_bytes;

			if (decode_chunk_hdr((const char *) h + pos, end - pos, &c, &hdr_bytes, &need) != NULL || need == 0 || need > end - pos)
				SIFT_CORRUPT(rel, "Block %u: a chunk of the delta tail of part %llu is cut off or has no magic.", d->dv_blk, (unsigned long long) d->part_gen);
			if (c.granule_id < ngranules)
				bits[c.granule_id >> 6] |= UINT64CONST(1) << (c.granule_id & 63);
			pos += need;
		}
		}
	}
	UnlockReleaseBuffer(buf);
	{
		uint32		res = count_bits(bits, ngranules);

		if (own)
			pfree(bits);
		return res;
	}
}

#define SIFT_DV_CONSOLIDATE_TAIL_BYTES	1024

static bool
tail_stamp(Relation rel, const SiftPartDesc *d, SiftChainStamp *stamp)
{
	Buffer		buf;
	const SiftDvHeaderData *h;
	bool		tail;

	if (d->dv_blk == InvalidBlockNumber || (d->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 ||
		(d->section_flags & (SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL)) == SIFT_PART_DESC_DV_TAIL_KNOWN)
		return false;
	h = dv_head(rel, d->dv_blk, d->dv_gen, &buf);
	/* STOR[STOR-F2-06]: consolidate a delvec once its delta tail holds 1024 B or the page is 3/4 full (no page rewrite for a 16 B delta) */
	tail = (h->flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 && (h->stream_len - h->pad >= SIFT_DV_CONSOLIDATE_TAIL_BYTES || h->stream_len > SIFT_PAYLOAD_BYTES(d->dv_nblocks) / 4 * 3);
	*stamp = (SiftChainStamp) {.lsn = PageGetLSN(BufferGetPage(buf)),.count = h->ndead_total,.pages = h->stream_len,.max_xid = h->xid_max};
	UnlockReleaseBuffer(buf);
	return tail;
}

typedef struct Fold
{
	SiftPartDesc part;
	SiftDvStream stream;
	SiftChainStamp stamp;
} Fold;

static bool
fold_current(Relation rel, const Fold *fold, const SiftPartDesc *now)
{
	SiftChainStamp stamp;

	if (now == NULL || now->header_blk != fold->part.header_blk || now->dv_gen != fold->part.dv_gen ||
		now->dv_blk != fold->part.dv_blk || now->dv_nblocks != fold->part.dv_nblocks)
		return false;
	stamp = sift_dv_stamp(rel, now->dv_blk);
	return stamp.lsn == fold->stamp.lsn && stamp.pages == fold->stamp.pages && stamp.count == fold->stamp.count;
}

static pg_noinline void
folds_flush_try(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int out,
				SiftManifestEdit *e, SiftUncommittedGuard *guard, volatile bool *committed, MemoryContext old_cx)
{
	PG_TRY();
	{
		sift_dv_write_streams(rel, part_id, streams, descs, out, guard);
		sift_manifest_commit(rel, e);
		sift_uncommitted_guard_disarm(guard);
	}
	PG_CATCH();
	{
		ErrorData  *edata = sift_error_take(old_cx);

		sift_uncommitted_guard_finish(guard, *committed);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
}

static int
folds_flush_locked(Relation rel, uint64 part_id, const uint8 *key_lo, Fold *folds, int n)
{
	SiftPartitionEntry entry;
	int			out = 0;

	if (sift_manifest_find_entry(rel, part_id, key_lo, &entry))
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &entry, &np);
		SiftPartGenIndex by_gen;
		SiftPartDesc *updated = palloc(n * sizeof(*updated));
		SiftPartDesc **descs = palloc(n * sizeof(*descs));
		SiftExtent *release = NULL;
		int			nrel = 0;
		SiftDvStream *streams = palloc(n * sizeof(*streams));

		sift_part_gen_idx_init(&by_gen, parts, np);
		for (int i = 0; i < n; i++)
		{
			const SiftPartDesc *now = sift_part_gen_idx_find(&by_gen, folds[i].part.part_gen);

			if (!fold_current(rel, &folds[i], now))
				continue;
			updated[out] = *now;
			updated[out].dv_blk = InvalidBlockNumber;
			descs[out] = &updated[out];
			sift_dv_extents_push(rel, now, &release, &nrel);
			streams[out++] = folds[i].stream;
		}
		if (out > 0)
		{
			volatile bool committed = false;
			SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.update_parts = updated,.nupdate = out,.release = release,.nrelease = nrel,.committed = &committed};
			SiftUncommittedGuard guard;

			sift_uncommitted_guard_init(&guard, rel);
			folds_flush_try(rel, (uint32) part_id, streams, descs, out, &e, &guard, &committed, CurrentMemoryContext);
		}
		sift_part_gen_idx_free(&by_gen);
		pfree(parts);
		pfree(updated);
		pfree(descs);
		if (release != NULL)
			pfree(release);
		pfree(streams);
	}
	return out;
}

static int
folds_flush(Relation rel, uint64 part_id, const uint8 *key_lo, Fold *folds, int n)
{
	int			out;

	if (n == 0)
		return 0;
	sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	PG_TRY();
	{
		out = folds_flush_locked(rel, part_id, key_lo, folds, n);
	}
	PG_FINALLY();
	{
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	}
	PG_END_TRY();
	for (int i = 0; i < n; i++)
		pfree(folds[i].stream.bytes);
	return out;
}

static void
fold_prepare(Relation rel, uint64 part_id, const SiftPartDesc *d, Fold *fold, MemoryContext held, MemoryContext scratch)
{
	MemoryContext old = MemoryContextSwitchTo(scratch);
	SiftPart   *part = sift_part_open_desc(rel, d, (uint32) part_id);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
	const uint32 ngranules = part->hdr.ngranules;
	uint16	   *grows = palloc(Max(ngranules, 1) * sizeof(uint16));
	SiftDvHorizon hz;
	SiftDvWalk	w;
	SiftDvGran	g;
	SiftDvBuilder *builder;

	for (uint32 i = 0; i < ngranules; i++)
		grows[i] = dir[i].nrows;
	sift_dv_walk_begin(&w, rel, d, grows);
	sift_dvd_horizon_open(&hz);
	fold->part = *d;
	fold->stream.dv_gen = sift_manifest_new_gen(rel, 1);
	builder = sift_dvb_new(&hz.ops, ngranules, d->part_gen, fold->stream.dv_gen);
	while (sift_dv_walk_next(&w, &g))
	{
		if (w.patched)
			sift_dvb_gran(builder, &g);
		else
			sift_dvb_raw(builder, w.ent, w.bytes);
		sift_dv_gran_free(&g);
	}
	sift_dv_walk_end(&w);
	MemoryContextSwitchTo(held);
	fold->stream.bytes = sift_dvb_finish(builder, &fold->stream.len);
	MemoryContextSwitchTo(old);
}

int
sift_dv_consolidate(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry entry;
	SiftPartDesc *parts;
	SiftMemTracker mem;
	MemoryContext scratch;
	Fold	   *folds;
	int			np,
				n = 0;
	volatile int total = 0;
	const uint64 budget = sift_f2_step_budget();
	const uint64 batch_limit = sift_maint_step_active() ? budget / 4 : UINT64_MAX;
	uint64		bytes = 0;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		if (sift_manifest_find_entry(rel, part_id, key_lo, &entry))
		{
			parts = sift_manifest_read_parts(rel, &entry, &np);
			folds = palloc(Max(np, 1) * sizeof(*folds));
			sift_mem_init(&mem, "f2_dv_consolidate", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
			scratch = AllocSetContextCreate(mem.root_cx, "sift deletion vector fold", ALLOCSET_SMALL_SIZES);
			for (int p = 0; p < np && !sift_maint_step_spent(budget); p++)
			{

				Fold		next;
				uint64		size;

				if (!tail_stamp(rel, &parts[p], &next.stamp))
					continue;
				fold_prepare(rel, part_id, &parts[p], &next, mem.root_cx, scratch);
				size = 2 * (2 + SIFT_PAYLOAD_PAGES((uint64) next.stream.len)) * BLCKSZ;
				MemoryContextReset(scratch);
				if (n > 0 && (bytes + size > batch_limit || sift_mem_pressure(&mem, true) != SIFT_MEM_OK))
				{
					if (!sift_maint_step_can_write_est(budget, bytes, n == 1))
						break;
					total += folds_flush(rel, part_id, key_lo, folds, n);
					n = bytes = 0;
					sift_f2_pace_pay();
				}
				folds[n++] = next;
				bytes += size;
			}
			if (n > 0 && sift_maint_step_can_write_est(budget, bytes, n == 1))
				total += folds_flush(rel, part_id, key_lo, folds, n);
			sift_mem_end(&mem);
			pfree(folds);
			pfree(parts);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return total;
}

#endif							/* !SIFT_HREF_STANDALONE */
