/*
 * col/f2/del/delvec_write.c - the serialized form of a deletion vector (col/f2/del/delvec_delta.h), made one granule at a time: from the rows of a granule in memory, or from the bytes of the
 * granule in another stream, which a merge that does not touch the granule copies as they are.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/del/delvec_delta.h"
#ifndef SIFT_HREF_STANDALONE
#include "col/f2/meta.h"
#endif
#include "core/f2/fsm/release_guard.h"
#include "core/f2/meta.h"
#include "core/hash.h"
#include "core/limits.h"
#include "core/xlog.h"
#ifdef SIFT_TESTING
#include "core/shm/dsmreg.h"
#endif

#define PAY_LEAD	sizeof(uint64)

static SiftDvKind
kind_of(const SiftDvGran *g)
{
	if (g->ndead == g->granule_rows)
		return SIFT_DV_ALL_DEAD;
	return g->ndead > sift_limit(dv_array_max, SIFT_DV_ARRAY_MAX) ? SIFT_DV_BITMAP : SIFT_DV_ARRAY16;
}

static void
put_bitmap(const SiftDvGran *g, uint8 *bitmap)
{
	memset(bitmap, 0, SIFT_DV_BITMAP_BYTES);
	for (int r = 0; r < g->ndead; r++)
		bitmap[g->rows[r] >> 3] |= (uint8) (1 << (g->rows[r] & 7));
}

static bool
same_deleter(const SiftDvXmaxEntry *a, const SiftDvXmaxEntry *b)
{
	return a->xmax == b->xmax && a->cmax == b->cmax;
}

/* The deleters of the granule once each, in the order they first appear; the count stops one past the palette */
static int
palette_of(const SiftDvGran *g, SiftDvXmaxEntry *uniq)
{
	int			u = 0;

	for (int r = 0; r < g->ndead; r++)
	{
		int			k = 0;

		while (k < u && !same_deleter(&uniq[k], &g->xmax[r]))
			k++;
		if (k == u)
		{
			if (u > SIFT_DVG_RLE_MAX_UNIQ)
				return u;
			uniq[u++] = g->xmax[r];
		}
	}
	return u;
}

static bool
all_valid(const SiftDvGran *g)
{
	for (int r = 0; r < g->ndead; r++)
		if (!TransactionIdIsValid(g->xmax[r].xmax))
			return false;
	return true;
}

static bool
any_valid(const SiftDvGran *g)
{
	for (int r = 0; r < g->ndead; r++)
		if (TransactionIdIsValid(g->xmax[r].xmax))
			return true;
	return false;
}

/* The bytes of the deleters of the granule in the form that is smallest: 0, one entry, a palette, or one entry for each row */
typedef enum XmaxForm
{
	XM_NONE,
	XM_SINGLE,
	XM_RLE,
	XM_ROWS
} XmaxForm;

static XmaxForm
form_of(const SiftDvGran *g, int *nuniq)
{
	SiftDvXmaxEntry uniq[SIFT_DVG_RLE_MAX_UNIQ + 2];
	int			u;

	*nuniq = 0;
	if (!any_valid(g))
		return XM_NONE;
	u = palette_of(g, uniq);
	if (u == 1 && all_valid(g))
		return XM_SINGLE;
	if (u >= 2 && u <= SIFT_DVG_RLE_MAX_UNIQ && 4 + (uint32) u * sizeof(SiftDvXmaxEntry) + g->ndead < (uint32) g->ndead * sizeof(SiftDvXmaxEntry))
	{
		*nuniq = u;
		return XM_RLE;
	}
	return XM_ROWS;
}

static uint32
xmax_bytes(XmaxForm f, int ndead, int nuniq)
{
	switch (f)
	{
		case XM_SINGLE:
			return sizeof(SiftDvXmaxEntry);
		case XM_RLE:
			return MAXALIGN(4 + nuniq * sizeof(SiftDvXmaxEntry) + ndead);
		case XM_ROWS:
			return ndead * sizeof(SiftDvXmaxEntry);
		default:
			return 0;
	}
}

static void
write_xmax(char *dst, XmaxForm f, const SiftDvGran *g, int nuniq)
{
	if (f == XM_SINGLE)
		memcpy(dst, g->xmax, sizeof(SiftDvXmaxEntry));
	else if (f == XM_ROWS)
		memcpy(dst, g->xmax, g->ndead * sizeof(SiftDvXmaxEntry));
	else if (f == XM_RLE)
	{
		SiftDvXmaxEntry uniq[SIFT_DVG_RLE_MAX_UNIQ + 2];
		uint16		n = nuniq;
		uint8	   *idx = (uint8 *) dst + 4 + nuniq * sizeof(SiftDvXmaxEntry);

		(void) palette_of(g, uniq);
		memcpy(dst, &n, sizeof(n));
		memcpy(dst + 4, uniq, nuniq * sizeof(SiftDvXmaxEntry));
		for (int r = 0; r < g->ndead; r++)
		{
			int			k = 0;

			while (!same_deleter(&uniq[k], &g->xmax[r]))
				k++;
			idx[r] = (uint8) k;
		}
	}
}

struct SiftDvBuilder
{
	const SiftDvOps *ops;
	uint32		ngranules;
	uint64		part_gen;
	uint64		dv_gen;
	uint64		ndead;
	SiftDvGranuleEntry *ent;
	uint32		nent;
	uint64		capent;
	char	   *pay;			/* what the entries point to, after the entries: it starts with a word that no offset names, so that an offset of 0 is none */
	uint64		pay_len;
	uint64		pay_cap;
	FullTransactionId xmin;
	FullTransactionId xmax;
	uint16		flags;
};

static void
check_stream_limit(uint64 total)
{
	if (total > UINT32_MAX)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift: deletion vector size %llu exceeds maximum %u bytes",
						(unsigned long long) total, UINT32_MAX),
				 errhint("Compact or vacuum the table to reduce the number of deleted rows in one part.")));
}

SiftDvBuilder *
sift_dvb_new(const SiftDvOps *ops, uint32 ngranules, uint64 part_gen, uint64 dv_gen)
{
	SiftDvBuilder *b = palloc0(sizeof(*b));

	b->ops = ops;
	b->ngranules = ngranules;
	b->part_gen = part_gen;
	b->dv_gen = dv_gen;
	b->flags = SIFT_DV_FLAG_ALL_SETTLED;
	b->pay_cap = 1024;
	/* check-memory: allow the payload buffer of one deletion vector, bounded by UINT32_MAX */
	b->pay = MemoryContextAllocHuge(CurrentMemoryContext, b->pay_cap);
	memset(b->pay, 0, b->pay_cap);
	b->pay_len = PAY_LEAD;
	return b;
}

static uint64
pay_take(SiftDvBuilder *b, uint32 n)
{
	uint64		at = b->pay_len;

	check_stream_limit(at + n);
	if (at + n > b->pay_cap)
	{
		uint64		cap = Min(Max(b->pay_cap * 2, at + n), UINT32_MAX);

		/* check-memory: allow the payload buffer of one deletion vector, bounded by UINT32_MAX */
		b->pay = repalloc_huge(b->pay, cap);
		memset(b->pay + b->pay_cap, 0, cap - b->pay_cap);
		b->pay_cap = cap;
	}
	b->pay_len += n;
	return at;
}

static SiftDvGranuleEntry *
ent_take(SiftDvBuilder *b, uint32 granule_id, uint16 kind, uint16 ndead)
{
	if (b->nent == b->capent)
	{
		const uint64 maxent = (UINT32_MAX - sizeof(SiftDvHeaderData)) / sizeof(*b->ent);
		Size		bytes;

		check_stream_limit(sizeof(SiftDvHeaderData) + ((uint64) b->nent + 1) * sizeof(*b->ent));
		b->capent = b->capent == 0 ? 16 : Min(b->capent * 2, maxent);
		bytes = (Size) b->capent * sizeof(*b->ent);
		/* check-memory: allow the directory of one deletion vector, bounded by its serialized size */
		b->ent = b->ent != NULL ? repalloc_huge(b->ent, bytes) : palloc(bytes);
	}
	b->ent[b->nent] = (SiftDvGranuleEntry) {.granule_id = granule_id,.kind = kind,.ndead = ndead};
	b->ndead += ndead;
	return &b->ent[b->nent++];
}

/* The granule keeps the deleters at recs (n of them): its greatest is its xid_max, and with the least it bounds the vector; one that is not committed leaves the vector unsettled */
static void
note_deleters(SiftDvBuilder *b, SiftDvGranuleEntry *e, const char *recs, uint32 n)
{
	FullTransactionId lo = InvalidFullTransactionId;

	for (uint32 i = 0; i < n; i++)
	{
		SiftDvXmaxEntry x;
		FullTransactionId f;

		memcpy(&x, recs + i * sizeof(x), sizeof(x));
		if (!TransactionIdIsValid(x.xmax))
			continue;
		f = b->ops->fxid(b->ops->ctx, x.xmax);
		if (!FullTransactionIdIsValid(lo) || FullTransactionIdPrecedes(f, lo))
			lo = f;
		if (!FullTransactionIdIsValid(e->xid_max) || FullTransactionIdFollows(f, e->xid_max))
			e->xid_max = f;
		if (!b->ops->committed(b->ops->ctx, x.xmax))
			b->flags &= ~SIFT_DV_FLAG_ALL_SETTLED;
	}
	b->flags |= SIFT_DV_FLAG_HAS_XMAX | ((e->kind & SIFT_DVG_SINGLE_XMAX) ? SIFT_DV_FLAG_SINGLE_XMAX : 0) | ((e->kind & SIFT_DVG_RLE_XMAX) ? SIFT_DV_FLAG_RLE_XMAX : 0);
	if (!FullTransactionIdIsValid(b->xmin) || FullTransactionIdPrecedes(lo, b->xmin))
		b->xmin = lo;
	if (!FullTransactionIdIsValid(b->xmax) || FullTransactionIdFollows(e->xid_max, b->xmax))
		b->xmax = e->xid_max;
}

void
sift_dvb_gran(SiftDvBuilder *b, const SiftDvGran *g)
{
	SiftDvKind	kind = kind_of(g);
	int			nuniq;
	XmaxForm	form = form_of(g, &nuniq);
	SiftDvGranuleEntry *e = ent_take(b, g->granule_id, kind, g->ndead);

	if (kind == SIFT_DV_ARRAY16)
	{
		e->payload_off = (uint32) pay_take(b, MAXALIGN(g->ndead * sizeof(uint16)));
		memcpy(b->pay + e->payload_off, g->rows, g->ndead * sizeof(uint16));
	}
	else if (kind == SIFT_DV_BITMAP)
	{
		e->payload_off = (uint32) pay_take(b, SIFT_DV_BITMAP_BYTES);
		put_bitmap(g, (uint8 *) b->pay + e->payload_off);
	}
	if (form == XM_NONE)
		return;
	e->xmax_off = (uint32) pay_take(b, xmax_bytes(form, g->ndead, nuniq));
	write_xmax(b->pay + e->xmax_off, form, g, nuniq);
	e->kind |= form == XM_SINGLE ? SIFT_DVG_SINGLE_XMAX : form == XM_RLE ? SIFT_DVG_RLE_XMAX : 0;
	note_deleters(b, e, (const char *) g->xmax, g->ndead);
}

void
sift_dvb_raw(SiftDvBuilder *b, const SiftDvGranuleEntry *src, const char *bytes)
{
	SiftDvGranuleEntry *e = ent_take(b, src->granule_id, src->kind, src->ndead);
	uint16		kind = src->kind & SIFT_DVG_KIND_MASK;
	uint32		npay = kind == SIFT_DV_ARRAY16 ? MAXALIGN(src->ndead * sizeof(uint16)) : kind == SIFT_DV_BITMAP ? SIFT_DV_BITMAP_BYTES : 0;
	const char *x = bytes + src->xmax_off;
	uint16		nu = 0;
	uint32		nrec = src->ndead,
				nbytes;
	XmaxForm	form = (src->kind & SIFT_DVG_SINGLE_XMAX) ? XM_SINGLE : (src->kind & SIFT_DVG_RLE_XMAX) ? XM_RLE : XM_ROWS;

	if (npay > 0)
	{
		e->payload_off = (uint32) pay_take(b, npay);
		memcpy(b->pay + e->payload_off, bytes + src->payload_off, npay);
	}
	if (src->xmax_off == 0)
		return;
	if (form == XM_RLE)
		memcpy(&nu, x, sizeof(nu));
	nbytes = xmax_bytes(form, src->ndead, nu);
	e->xmax_off = (uint32) pay_take(b, nbytes);
	memcpy(b->pay + e->xmax_off, x, nbytes);
	if (form == XM_SINGLE)
		nrec = 1;
	else if (form == XM_RLE)
	{
		nrec = nu;
		x += 4;
	}
	note_deleters(b, e, x, nrec);
}

static char *
finish(SiftDvBuilder *b, const SiftGranuleDesc *dir, uint32 *len)
{
	const uint32 nwords = (uint32) (((uint64) b->ngranules + 63) / 64);
	const uint64 cov_bytes = sizeof(SiftDvCoverage) + (uint64) nwords * sizeof(uint64);
	const uint64 entries_off = sizeof(SiftDvHeaderData) + cov_bytes;
	const uint64 base = entries_off + (uint64) b->nent * sizeof(SiftDvGranuleEntry),
				total = base + b->pay_len - PAY_LEAD,
				size = total + (dir != NULL ? (uint64) b->ngranules * sizeof(uint16) : 0);
	char	   *buf;
	SiftDvHeaderData *h;
	SiftDvCoverage cov;
	uint64	   *dirty;

	check_stream_limit(size);
	/* check-memory: allow the serialized deletion vector of one part, bounded by UINT32_MAX */
	buf = MemoryContextAllocHuge(CurrentMemoryContext, (Size) size);
	memset(buf, 0, (Size) total);
	h = (SiftDvHeaderData *) buf;
	dirty = (uint64 *) (buf + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage));
	for (uint32 i = 0; i < b->nent; i++)
	{
		if (b->ent[i].granule_id < b->ngranules)
			dirty[b->ent[i].granule_id >> 6] |= UINT64CONST(1) << (b->ent[i].granule_id & 63);
		b->ent[i].payload_off += b->ent[i].payload_off != 0 ? (uint32) (base - PAY_LEAD) : 0;
		b->ent[i].xmax_off += b->ent[i].xmax_off != 0 ? (uint32) (base - PAY_LEAD) : 0;
	}
	cov = (SiftDvCoverage) {
		.nwords = nwords,
		.bitmap_crc = nwords > 0 ? sift_crc32c((const char *) dirty, (Size) nwords * sizeof(uint64)) : 0,
		.entries_off = (uint32) entries_off,
		.coverage_flags = 0,
	};
	memcpy(buf + sizeof(SiftDvHeaderData), &cov, sizeof(cov));
	h->magic = SIFT_DV_MAGIC;
	h->version = SIFT_DV_VERSION_V2;
	h->flags = b->flags | SIFT_DV_FLAG_HAS_COV;
	h->ngranules = b->ngranules;
	h->part_gen = b->part_gen;
	h->dv_gen = b->dv_gen;
	h->xid_min = b->xmin;
	h->xid_max = b->xmax;
	h->ndead_total = b->ndead;
	h->ndirty_granules = b->nent;
	h->stream_len = (uint32) total;
	h->nextents = 1;
	if (b->nent > 0)
		memcpy(buf + entries_off, b->ent, (Size) b->nent * sizeof(SiftDvGranuleEntry));
	memcpy(buf + base, b->pay + PAY_LEAD, (Size) (b->pay_len - PAY_LEAD));
	h->crc32c = sift_crc32c(buf + 12, (Size) total - 12);
	for (uint32 g = 0; dir != NULL && g < b->ngranules; g++)
		memcpy(buf + total + (Size) g * sizeof(uint16), &dir[g].nrows, sizeof(uint16));
	*len = (uint32) size;
	if (b->ent != NULL)
		pfree(b->ent);
	pfree(b->pay);
	pfree(b);
	return buf;
}

char *
sift_dvb_finish(SiftDvBuilder *b, uint32 *len)
{
	return finish(b, NULL, len);
}

static char *
serialize(const SiftDv *dv, const SiftGranuleDesc *dir, const SiftDvOps *ops, uint32 *len)
{
	SiftDvBuilder *b = sift_dvb_new(ops, dv->ngranules, dv->part_gen, dv->dv_gen);

	for (int i = 0; i < dv->ndirty; i++)
		sift_dvb_gran(b, &dv->gran[i]);
	return finish(b, dir, len);
}

char *
sift_dvd_serialize(const SiftDv *dv, const SiftDvOps *ops, uint32 *len)
{
	return serialize(dv, NULL, ops, len);
}

char *
sift_dvd_serialize_packed(const SiftDv *dv, const SiftGranuleDesc *dir, const SiftDvOps *ops, uint64 *len)
{
	uint32		size;
	char	   *bytes = serialize(dv, dir, ops, &size);

	*len = size;
	return bytes;
}

#ifndef SIFT_HREF_STANDALONE

#include "col/f2/store/store.h"
#include "core/derived.h"
#include "utils/memutils.h"

static void
dv_set_meta(Relation rel, uint32 part_id, const SiftDvHeaderData *h, SiftPartDesc *d)
{
	sift_phase_visit(sift_resource_id(col_wire_build, dv_set_meta_visits, count));
	d->dv_nrows = h->ndead_total;
	d->section_flags &= ~SIFT_PART_DESC_DV_META;
	d->dv_time_min = 0;
	d->dv_time_max = 0;
	if (h->ndirty_granules == 0 || h->ndead_total == 0)
	{
		d->dv_time_min = PG_INT64_MAX;
		d->dv_time_max = PG_INT64_MIN;
		d->section_flags |= SIFT_PART_DESC_DV_META;
		return;
	}
	if ((d->flags & SIFT_PART_FLAG_HAS_TIME0) == 0 || d->time_min[0] > d->time_max[0])
		return;
	d->dv_time_min = d->time_min[0];
	d->dv_time_max = d->time_max[0];
	d->section_flags |= SIFT_PART_DESC_DV_META;
	if (d->header_blk == InvalidBlockNumber || (d->ext_flags & SIFT_PART_EXT_REMOTE) != 0 ||
		sift_am_oid_is_derived(rel->rd_rel->relam) || d->ngranules == 0)
		return;
	{
		const SiftF2Store *store = sift_f2_store_open(rel);
		const int	tcol = store != NULL ? store->spec.time_cols[0] - 1 : -1;

		if (tcol >= 0)
		{
			MemoryContext old = CurrentMemoryContext;
			MemoryContext cx = AllocSetContextCreate(old, "sift dv meta", ALLOCSET_SMALL_SIZES);
			const SiftDvGranuleEntry *ents = (const SiftDvGranuleEntry *) ((const char *) h + sift_dv_entries_off((const char *) h));
			SiftPart   *part;
			uint64		zlen = 0;
			SiftZone   *zones;

			MemoryContextSwitchTo(cx);
			part = sift_part_open_desc(rel, d, part_id);
			zones = sift_part_read_section(rel, part, SEC_ZONES, &zlen);
			if (zones != NULL && tcol < part->hdr.ncols &&
				zlen >= (uint64) part->hdr.ncols * part->hdr.ngranules * sizeof(SiftZone))
			{
				const SiftZone *tz = zones + (uint64) tcol * part->hdr.ngranules;
				int64		lo = PG_INT64_MAX,
							hi = PG_INT64_MIN;

				for (uint32 k = 0; k < h->ndirty_granules; k++)
				{
					const uint32 g = ents[k].granule_id;

					if (g < part->hdr.ngranules && !(tz[g].flags & SIFT_ZONE_NONE))
					{
						lo = Min(lo, tz[g].min);
						hi = Max(hi, tz[g].max);
					}
				}
				d->dv_time_min = lo;
				d->dv_time_max = hi;
			}
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
		}
	}
}

void
sift_dv_write_streams_body(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n,
						   SiftUncommittedGuard *g, void (*write_fn) (Relation, const SiftDvQPage *, int))
{
	SiftDvQPage q[MAX_GENERIC_XLOG_PAGES];
	int			nq = 0;

	if (n > 0 && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_3)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_DV_V2);
	for (int i = 0; i < n; i++)
	{
		const char *bytes = streams[i].bytes;
		const uint32 len = streams[i].len;
		const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
		uint32		npages = (uint32) SIFT_PAYLOAD_PAGES((uint64) len);
#ifdef SIFT_TESTING
		bool		fail = descs[i]->dv_blk != InvalidBlockNumber && sift_test_dsm_fail != NULL &&
			strstr(sift_test_dsm_fail, "dv_replace_write") != NULL;
#endif

		if (npages > SIFT_FSM_MAX_EXTENT)
		{
			SiftExtent *exts = palloc(SIFT_DV_MAX_EXTENTS * sizeof(SiftExtent));
			BlockNumber dir_blk = sift_fsm_alloc_meta_page(rel);
			int			next;
			uint32		dir_len;
			char	   *dir_pay;
			SiftDvHeaderData hdir = *h;
			uint32		total_blocks = 1;
			uint64		from = 0;

			sift_uncommitted_guard_track_blocks(g, &dir_blk, 1);
			next = sift_fsm_alloc_stream(rel, npages, exts, SIFT_DV_MAX_EXTENTS);
			sift_uncommitted_guard_track_extents(g, exts, next);
			dir_len = (uint32) (sizeof(SiftDvHeaderData) + (Size) next * sizeof(SiftExtent));
			dir_pay = palloc(dir_len);
			if (nq > 0)
			{
				write_fn(rel, q, nq);
				nq = 0;
			}
			hdir.nextents = (uint32) next;
			hdir.flags &= ~SIFT_DV_FLAG_DELTA_TAIL;
			memcpy(dir_pay, &hdir, sizeof(hdir));
			memcpy(dir_pay + sizeof(hdir), exts, (Size) next * sizeof(SiftExtent));
			q[0] = (SiftDvQPage) {dir_blk, dir_pay, dir_len, streams[i].dv_gen, part_id};
			write_fn(rel, q, 1);
			pfree(dir_pay);
			for (int e = 0; e < next; e++)
			{
				total_blocks += exts[e].nblocks;
				for (uint32 p = 0; p < exts[e].nblocks; p++)
				{
					uint32		chunk = from < len ? (uint32) Min((uint64) len - from, (uint64) SIFT_PAGE_PAYLOAD) : 0;

					if (nq == MAX_GENERIC_XLOG_PAGES)
					{
						write_fn(rel, q, nq);
						nq = 0;
					}
					q[nq++] = (SiftDvQPage) {exts[e].start + p, bytes + from, chunk, streams[i].dv_gen, part_id};
					from += chunk;
				}
			}
			pfree(exts);
			descs[i]->dv_blk = dir_blk;
			descs[i]->dv_nblocks = total_blocks;
		}
		else
		{
			uint32		capacity = npages + (npages > 1 && npages < SIFT_FSM_MAX_EXTENT);
			SiftExtent	ext = capacity == 1 ? (SiftExtent) {sift_fsm_alloc_meta_page(rel), 1} : sift_fsm_alloc(rel, capacity);

			sift_uncommitted_guard_track_extents(g, &ext, 1);
			for (uint32 p = 0; p < capacity; p++)
			{
				uint32		from = (uint32) Min((uint64) len, SIFT_PAYLOAD_BYTES(p));

				if (nq == MAX_GENERIC_XLOG_PAGES)
				{
					write_fn(rel, q, nq);
					nq = 0;
				}
				q[nq++] = (SiftDvQPage) {ext.start + p, bytes + from, (uint32) Min((uint64) len - from, (uint64) SIFT_PAGE_PAYLOAD), streams[i].dv_gen, part_id};
			}
			descs[i]->dv_blk = ext.start;
			descs[i]->dv_nblocks = ext.nblocks;
		}
		descs[i]->dv_gen = streams[i].dv_gen;
		descs[i]->dv_max_xid = h->xid_max;
		descs[i]->ndead = h->ndead_total;
		descs[i]->flags = (descs[i]->flags & ~SIFT_PART_FLAG_DV_SETTLED) |
			((h->flags & SIFT_DV_FLAG_ALL_SETTLED) ? SIFT_PART_FLAG_DV_SETTLED : 0);
		descs[i]->section_flags = (descs[i]->section_flags & ~SIFT_PART_DESC_HAS_DELTA_TAIL) |
			SIFT_PART_DESC_DV_TAIL_KNOWN;
		dv_set_meta(rel, part_id, h, descs[i]);
#ifdef SIFT_TESTING
		if (fail)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: replacement deletion vector write failed (dv_replace_write)")));	/* check-errors: allow */
#endif
	}
	if (nq > 0)
		write_fn(rel, q, nq);
}

#endif
