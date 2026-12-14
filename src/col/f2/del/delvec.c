/*
 * col/delvec.c - the immutable deletion vector of a part (col/delvec.h).
 */
#include "core/host.h"

#include "access/transam.h"
#include "access/xact.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#ifdef SIFT_TESTING
#include "utils/array.h"
#endif

#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/part/format.h"
#include "col/f2/part/vis.h"
#include "col/f2/store/store.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/manifest.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/wal_conflict.h"
#include "core/xid_cache.h"

#ifdef SIFT_TESTING
static uint64 dv_image_walks;
uint64 sift_test_dv_appended;

PG_FUNCTION_INFO_V1(sift_test_f2_dv_counters);
Datum
sift_test_f2_dv_counters(PG_FUNCTION_ARGS)
{
	Datum counters[] = {Int64GetDatum(dv_image_walks), Int64GetDatum(sift_test_dv_appended)};

	dv_image_walks = sift_test_dv_appended = 0;
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(counters, lengthof(counters), INT8OID));
}
#endif

typedef struct Tup
{
	uint32		granule;
	uint16		row;
	SiftDvXmaxEntry x;
	int			seq;
} Tup;

static int
tup_cmp(const void *a, const void *b)
{
	const Tup  *x = a,
			   *y = b;

	if (x->granule != y->granule)
		return x->granule < y->granule ? -1 : 1;
	if (x->row != y->row)
		return x->row < y->row ? -1 : 1;
	return x->seq - y->seq;
}

/* The least and the greatest deleter the granule keeps, as full ids of the epoch of next; both invalid when it keeps none */
static void
xmax_bounds(const SiftDvGran *g, FullTransactionId next, FullTransactionId *lo, FullTransactionId *hi)
{
	*lo = *hi = InvalidFullTransactionId;
	for (int r = 0; r < g->ndead; r++)
		if (TransactionIdIsValid(g->xmax[r].xmax))
		{
			FullTransactionId f = sift_xid_fxid_at(next, g->xmax[r].xmax);

			if (!FullTransactionIdIsValid(*lo) || FullTransactionIdPrecedes(f, *lo))
				*lo = f;
			if (!FullTransactionIdIsValid(*hi) || FullTransactionIdFollows(f, *hi))
				*hi = f;
		}
}

/* The rows of base (ascending) and of the new marks of the granule (ascending, one for each row) as the rows of g, the row of base kept where both have it */
static void
merge_rows(SiftDvGran *g, const SiftDvGran *base, const Tup *m, int nm)
{
	int			cap = (base != NULL ? base->ndead : 0) + nm,
				i = 0,
				k = 0;

	g->rows = palloc(Max(cap, 1) * sizeof(uint16));
	g->xmax = palloc(Max(cap, 1) * sizeof(SiftDvXmaxEntry));
	while ((base != NULL && i < base->ndead) || k < nm)
	{
		if (k == nm || (base != NULL && i < base->ndead && base->rows[i] <= m[k].row))
		{
			if (k < nm && m[k].row == base->rows[i])
				k++;
			g->rows[g->ndead] = base->rows[i];
			g->xmax[g->ndead++] = base->xmax[i++];
		}
		else
		{
			g->rows[g->ndead] = m[k].row;
			g->xmax[g->ndead++] = m[k++].x;
		}
	}
}

static Tup *
marks_sorted(const SiftDvMark *marks, int n, uint32 ngranules, const uint16 *granule_rows)
{
	Tup		   *t = palloc_extended(mul_size(Max(n, 1), sizeof(Tup)), MCXT_ALLOC_HUGE);

	for (int k = 0; k < n; k++)
	{
		if (marks[k].granule >= ngranules || marks[k].row >= granule_rows[marks[k].granule])
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: row %u of granule %u is not in the part", marks[k].row, marks[k].granule)));
		t[k] = (Tup) {marks[k].granule, marks[k].row, {marks[k].xmax, marks[k].cmax}, k};
	}
	qsort(t, n, sizeof(Tup), tup_cmp);
	return t;
}

/* The marks of granule gid that start at t[*i]: one for each row (the first), moved to the start (*run); *i is past all of them, the count of the ones kept is returned */
static int
marks_run(Tup *t, int *i, int n, uint32 gid, Tup **run)
{
	int			j = *i,
				m = 0;

	*run = t + *i;
	while (j < n && t[j].granule == gid)
	{
		if (j == *i || t[j].row != t[j - 1].row)
			t[*i + m++] = t[j];
		j++;
	}
	*i = j;
	return m;
}

const SiftDvGran *
sift_dv_granule(const SiftDv *dv, uint32 granule)
{
	int			lo = 0,
				hi = dv->ndirty - 1;

	while (lo <= hi)
	{
		int			mid = (lo + hi) / 2;

		if (dv->gran[mid].granule_id == granule)
			return &dv->gran[mid];
		if (dv->gran[mid].granule_id < granule)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	return NULL;
}

bool
sift_dv_granule_equal(const SiftDv *left, uint32 lg, const SiftDv *right, uint32 rg)
{
	const SiftDvGran *a = left != NULL ? sift_dv_granule(left, lg) : NULL;
	const SiftDvGran *b = right != NULL ? sift_dv_granule(right, rg) : NULL;

	return a == b || (a != NULL && b != NULL && a->ndead == b->ndead &&
					  memcmp(a->rows, b->rows, a->ndead * sizeof(*a->rows)) == 0);
}

uint64
sift_dv_ndead(const SiftDv *dv)
{
	uint64		n = 0;

	for (int i = 0; i < dv->ndirty; i++)
		n += dv->gran[i].ndead;
	return n;
}

const SiftDvXmaxEntry *
sift_dv_find(const SiftDvGran *g, uint16 row, bool *dead)
{
	int			lo = 0,
				hi = g->ndead - 1;

	while (lo <= hi)
	{
		int			mid = (lo + hi) / 2;

		if (g->rows[mid] == row)
		{
			*dead = true;
			return &g->xmax[mid];
		}
		if (g->rows[mid] < row)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	*dead = false;
	return NULL;
}

/* The deleters of an unsettled granule are a handful of transactions for thousands of rows: the log is asked once for each (xc, made for snap, is not used for a settled granule or no snapshot) */
static inline bool
dv_row_seen(const SiftDvGran *g, int i, Snapshot snap, SiftXidCache *xc)
{
	return snap == NULL || g->xmax == NULL || sift_vis_deleted_cached(xc, g->xmax[i].xmax, g->xmax[i].cmax);
}

bool
sift_dv_row_deleted(const SiftDvGran *g, uint16 row, SiftXidCache *xc)
{
	bool		dead;
	const SiftDvXmaxEntry *x = sift_dv_find(g, row, &dead);

	return dead && (xc == NULL || g->xmax == NULL || sift_vis_deleted_cached(xc, x->xmax, x->cmax));
}

uint16
sift_dv_mask64(const SiftDvGran *g, Snapshot snap, uint64 *words128)
{
	uint16		n = 0;
	SiftXidCache xc;

	memset(words128, 0, SIFT_DV_MASK_WORDS * sizeof(uint64));
	if (snap != NULL && snap->snapshot_type == SNAPSHOT_ANY)
		return 0;
	if (snap != NULL && g->xmax != NULL)
		sift_xid_cache_init(&xc, snap);
	for (int i = 0; i < g->ndead; i++)
		if (dv_row_seen(g, i, snap, &xc))
		{
			words128[g->rows[i] >> 6] |= UINT64CONST(1) << (g->rows[i] & 63);
			n++;
		}
	return n;
}

uint16
sift_dv_visible_rows(const SiftDvGran *g, Snapshot snap, uint16 *out, uint16 max)
{
	uint16		n = 0;
	SiftXidCache xc;

	if (snap != NULL && g->xmax != NULL)
		sift_xid_cache_init(&xc, snap);
	for (int i = 0; i < g->ndead; i++)
		if (dv_row_seen(g, i, snap, &xc))
		{
			if (n < max)
				out[n] = g->rows[i];
			n++;
		}
	return n;
}

void
sift_dv_conflict_out(const SiftDvGran *g, Relation rel, Snapshot snap)
{
	TransactionId last = InvalidTransactionId;
	SiftXidCache xc;

	if (g->xmax == NULL)
		return;
	sift_xid_cache_init(&xc, snap);
	for (int i = 0; i < g->ndead; i++)
	{
		TransactionId xmax = g->xmax[i].xmax;

		if (xmax == last || !TransactionIdIsNormal(xmax) || dv_row_seen(g, i, snap, &xc) || TransactionIdIsCurrentTransactionId(xmax))
			continue;
		CheckForSerializableConflictOut(rel, xmax, snap);
		last = xmax;
	}
}

static char *
sift_dv_serialize(const SiftDv *dv, uint32 *len)
{
	SiftDvHorizon hz;

	sift_dvd_horizon_open(&hz);
	return sift_dvd_serialize(dv, &hz.ops, len);
}

static SiftDv *
sift_dv_deserialize(Relation rel, const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows)
{
	SiftDvHorizon hz;
	const char *why;
	SiftDv	   *dv;

	sift_dvd_horizon_open(&hz);
	dv = sift_dvd_deserialize(bytes, len, part_gen, dv_gen, granule_rows, &hz.ops, &why);
	if (dv == NULL)
		SIFT_SEG_CORRUPT(rel, part_gen, "The deletion vector %llu is damaged: %s.", (unsigned long long) dv_gen, why);
	return dv;
}

SiftDv *
sift_dv_settle(const SiftDv *dv, FullTransactionId horizon, FullTransactionId *stripped)
{
	SiftDv	   *out = palloc0(sizeof(SiftDv));
	SiftXidHorizonCache hc;
	FullTransactionId lo;

	sift_xid_horizon_init(&hc, horizon);
	*stripped = InvalidFullTransactionId;
	*out = *dv;
	out->ndirty = 0;
	out->gran = palloc0(Max(dv->ndirty, 1) * sizeof(SiftDvGran));
	for (int i = 0; i < dv->ndirty; i++)
	{
		const SiftDvGran *g = &dv->gran[i];
		SiftDvGran *o = &out->gran[out->ndirty];

		*o = *g;
		o->ndead = 0;
		o->rows = palloc(g->ndead * sizeof(uint16));
		o->xmax = palloc(g->ndead * sizeof(SiftDvXmaxEntry));
		for (int r = 0; r < g->ndead; r++)
		{
			SiftDvXmaxEntry x = g->xmax[r];

			if (TransactionIdIsValid(x.xmax) && sift_xid_horizon_older(&hc, x.xmax))
			{
				SiftHorizonStatus st = sift_xid_horizon_status(&hc, x.xmax);

				if (st == SIFT_H_COMMITTED_OLD)
				{
					FullTransactionId f = sift_xid_fxid_at(hc.next, x.xmax);

					if (!FullTransactionIdIsValid(*stripped) || FullTransactionIdFollows(f, *stripped))
						*stripped = f;
					x = (SiftDvXmaxEntry) {InvalidTransactionId, 0};
				}
				else if (st == SIFT_H_ABORTED)
					continue;
			}
			o->rows[o->ndead] = g->rows[r];
			o->xmax[o->ndead++] = x;
		}
		if (o->ndead > 0)
		{
			xmax_bounds(o, hc.next, &lo, &o->xid_max);
			out->ndirty++;
		}
	}
	return out;
}

SiftExtent
sift_dv_write(Relation rel, const SiftDv *dv, uint32 part_id, SiftPartDesc *desc)
{
	uint32		len;
	char	   *bytes = sift_dv_serialize(dv, &len);
	SiftDvStream stream = {.bytes = bytes,.len = len,.dv_gen = dv->dv_gen};

	sift_dv_write_streams(rel, part_id, &stream, &desc, 1, NULL);
	pfree(bytes);
	return (SiftExtent) {desc->dv_blk, desc->dv_nblocks};
}

int
sift_dv_extents(Relation rel, const SiftPartDesc *d, SiftExtent **out)
{
	SiftExtent *exts;

	if (d->dv_blk == InvalidBlockNumber)
	{
		*out = NULL;
		return 0;
	}
	if (d->dv_nblocks > SIFT_FSM_MAX_EXTENT)
	{
		Buffer		buf = sift_blk_read(rel, d->dv_blk, BUFFER_LOCK_SHARE);
		Page		pg = BufferGetPage(buf);
		const SiftDvHeaderData *h = (const SiftDvHeaderData *) SiftPageGetData(pg);

		sift_page_expect(rel, pg, d->dv_blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
		if (SiftPageGetUsed(pg) >= sizeof(*h) && h->nextents > 1 && h->nextents <= SIFT_DV_MAX_EXTENTS &&
			SiftPageGetUsed(pg) >= sizeof(*h) + (uint64) h->nextents * sizeof(SiftExtent))
		{
			uint32		next = h->nextents;

			exts = palloc((Size) (next + 1) * sizeof(SiftExtent));
			exts[0] = (SiftExtent) {d->dv_blk, 1};
			memcpy(exts + 1, SiftPageGetData(pg) + sizeof(*h), (Size) next * sizeof(SiftExtent));
			UnlockReleaseBuffer(buf);
			*out = exts;
			return (int) (next + 1);
		}
		UnlockReleaseBuffer(buf);
	}
	exts = palloc(sizeof(SiftExtent));
	exts[0] = (SiftExtent) {d->dv_blk, d->dv_nblocks};
	*out = exts;
	return 1;
}

void
sift_dv_release(Relation rel, const SiftPartDesc *d)
{
	SiftExtent *exts;
	int			n = sift_dv_extents(rel, d, &exts);

	if (n > 0)
	{
		sift_fsm_release(rel, exts, n, InvalidFullTransactionId);
		pfree(exts);
	}
}

void
sift_dv_extents_push(Relation rel, const SiftPartDesc *d, SiftExtent **v, int *n)
{
	SiftExtent *exts;
	int			ne = sift_dv_extents(rel, d, &exts);

	if (ne <= 0)
		return;
	sift_ext_append(v, n, exts, ne);
	pfree(exts);
}

bool
sift_dv_settle_due(const SiftPartDesc *d, FullTransactionId horizon)
{
	/* STOR[STOR-TBL-02]: DV xmax settle horizon (8B/dead_row + 24B/granule; oldest_fx vs 50M-XID freeze_fx) */
	return d->dv_blk != InvalidBlockNumber && (d->flags & SIFT_PART_FLAG_DV_SETTLED) == 0 &&
		(!FullTransactionIdIsValid(d->dv_max_xid) || FullTransactionIdPrecedes(d->dv_max_xid, horizon));
}

static void
dv_drop(SiftPartDesc *d)
{
	d->dv_blk = InvalidBlockNumber;
	d->dv_nblocks = 0;
	d->dv_gen = 0;
	d->dv_max_xid = InvalidFullTransactionId;
	d->ndead = 0;
	d->flags &= ~SIFT_PART_FLAG_DV_SETTLED;
	d->section_flags &= ~(SIFT_PART_DESC_HAS_DELTA_TAIL | SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_DV_META);
	d->dv_nrows = 0;
	d->dv_time_min = 0;
	d->dv_time_max = 0;
}

void
sift_dv_settle_part(Relation rel, uint32 part_id, SiftPartDesc *d, FullTransactionId horizon, SiftExtent **release, int *nrelease)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open_uncached(rel, sift_f2_store_open(rel), d, part_id));
	MemoryContext old = CurrentMemoryContext;
	MemoryContext scx = AllocSetContextCreate(old, "sift dv settle", ALLOCSET_SMALL_SIZES);
	FullTransactionId stripped = InvalidFullTransactionId;
	SiftDv	   *settled;

	PG_TRY();
	{
		MemoryContextSwitchTo(scx);
		settled = sift_dv_settle(sift_f2_pin_dv(rel, pin), horizon, &stripped);
		MemoryContextSwitchTo(old);
		if (FullTransactionIdIsValid(stripped))
			sift_wal_snapshot_conflict(rel, d->dv_blk, stripped);
		sift_dv_extents_push(rel, d, release, nrelease);
		if (settled->ndirty == 0)
			dv_drop(d);
		else
		{
			MemoryContextSwitchTo(scx);
			settled->dv_gen = sift_manifest_new_gen(rel, 1);
			sift_dv_write(rel, settled, part_id, d);
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(scx);
	}
	PG_END_TRY();
	sift_f2_pin_unhold(pin);
}

static char *
read_stream(Relation rel, const SiftPartDesc *desc, uint32 *len)
{
	Buffer		buf = sift_blk_read(rel, desc->dv_blk, BUFFER_LOCK_SHARE);
	Page		pg = BufferGetPage(buf);
	const SiftDvHeaderData *h;
	uint32		nextents,
				ngranules;
	char	   *bytes;

	sift_page_expect(rel, pg, desc->dv_blk, SIFT_PT_DELVEC, desc->dv_gen, SIFT_PART_ID_ANY);
	if (SiftPageGetUsed(pg) < sizeof(SiftDvHeaderData))
	{
		UnlockReleaseBuffer(buf);
		SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector at block %u is shorter than its header.", desc->dv_blk);
	}
	h = (const SiftDvHeaderData *) SiftPageGetData(pg);
	if (desc->ngranules != 0 && h->ngranules != desc->ngranules)
	{
		UnlockReleaseBuffer(buf);
		SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector at block %u covers %u granules, its part has %u.", desc->dv_blk, h->ngranules, desc->ngranules);
	}
	*len = h->stream_len;
	nextents = h->nextents;
	ngranules = h->ngranules;
	if (nextents > 1)
	{
		SiftExtent *exts;
		uint64		data_blocks = 0,
					from = 0;

		if (nextents > SIFT_DV_MAX_EXTENTS ||
			SiftPageGetUsed(pg) < sizeof(SiftDvHeaderData) + (uint64) nextents * sizeof(SiftExtent))
		{
			UnlockReleaseBuffer(buf);
			SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector at block %u has an invalid extent count %u.", desc->dv_blk, nextents);
		}
		exts = palloc((Size) nextents * sizeof(SiftExtent));
		memcpy(exts, SiftPageGetData(pg) + sizeof(SiftDvHeaderData), (Size) nextents * sizeof(SiftExtent));
		UnlockReleaseBuffer(buf);
		for (uint32 e = 0; e < nextents; e++)
			data_blocks += exts[e].nblocks;
		if (*len < sizeof(SiftDvHeaderData) || data_blocks + 1 != desc->dv_nblocks ||
			(uint64) *len > SIFT_PAYLOAD_BYTES(data_blocks))
		{
			pfree(exts);
			SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector at block %u claims %u bytes in %u blocks.", desc->dv_blk, *len, desc->dv_nblocks);
		}
		/* check-memory: allow the deletion vector stream of one part */
		bytes = MemoryContextAllocHuge(CurrentMemoryContext, *len);
		for (uint32 e = 0; e < nextents && from < *len; e++)
		{
			for (uint32 p = 0; p < exts[e].nblocks && from < *len; p++, from += SIFT_PAGE_PAYLOAD)
			{
				BlockNumber blk = (BlockNumber) ((uint64) exts[e].start + p);
				Buffer		dbuf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);

				sift_page_expect(rel, BufferGetPage(dbuf), blk, SIFT_PT_DELVEC, desc->dv_gen, SIFT_PART_ID_ANY);
				memcpy(bytes + from, SiftPageGetData(BufferGetPage(dbuf)), Min((uint64) *len - from, (uint64) SIFT_PAGE_PAYLOAD));
				UnlockReleaseBuffer(dbuf);
			}
		}
		pfree(exts);
		if (((const SiftDvHeaderData *) bytes)->ngranules != ngranules)
			SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector at block %u covers %u granules in its stream, %u in its header.", desc->dv_blk, ((const SiftDvHeaderData *) bytes)->ngranules, ngranules);
		return bytes;
	}
	if (*len < sizeof(SiftDvHeaderData) || (uint64) *len > SIFT_PAYLOAD_BYTES(desc->dv_nblocks))
	{
		UnlockReleaseBuffer(buf);
		SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector at block %u claims %u bytes in %u blocks.", desc->dv_blk, *len, desc->dv_nblocks);
	}
	/* check-memory: allow the deletion vector stream of one part */
	bytes = MemoryContextAllocHuge(CurrentMemoryContext, *len);
	for (uint64 from = 0, p = 0; from < *len; from += SIFT_PAGE_PAYLOAD, p++)
	{
		buf = p == 0 ? buf : sift_blk_read(rel, (BlockNumber) ((uint64) desc->dv_blk + p), BUFFER_LOCK_SHARE);
		sift_page_expect(rel, BufferGetPage(buf), (BlockNumber) ((uint64) desc->dv_blk + p), SIFT_PT_DELVEC, desc->dv_gen, SIFT_PART_ID_ANY);
		memcpy(bytes + from, SiftPageGetData(BufferGetPage(buf)), Min((uint64) *len - from, (uint64) SIFT_PAGE_PAYLOAD));
		UnlockReleaseBuffer(buf);
	}
	return bytes;
}

SiftDv *
sift_dv_read_stream(Relation rel, const SiftPartDesc *desc, uint32 part_id, const uint16 *granule_rows, uint32 *stream_len)
{
	char	   *bytes = read_stream(rel, desc, stream_len);
	SiftDv	   *dv = sift_dv_deserialize(rel, bytes, *stream_len, desc->part_gen, desc->dv_gen, granule_rows);

	pfree(bytes);
	return dv;
}

SiftDv *
sift_dv_read(Relation rel, const SiftPartDesc *desc, uint32 part_id, const uint16 *granule_rows)
{
	uint32		len;

	return sift_dv_read_stream(rel, desc, part_id, granule_rows, &len);
}

/* ---- the vector as the stream it was read from ---- */

/* A granule of the stream that the stream's own entry tells, or (ent NULL) one it does not: with a delta tail merged, or the rows of an aborted delete dropped */
typedef struct ImageGran
{
	uint32		granule_id;
	const SiftDvGranuleEntry *ent;
	SiftDvGran	patch;
} ImageGran;

struct SiftDvImage
{
	const char *bytes;
	uint32		base_len;
	uint32		n;
	ImageGran  *g;				/* the granules that have dead rows, ascending */
};

const SiftDvHeaderData *
sift_dv_image_header(const SiftDvImage *image)
{
	return (const SiftDvHeaderData *) image->bytes;
}

/* The rows of g whose deleter aborted are alive again: dropped; whether there were any */
static bool
gran_unabort(SiftDvGran *g, SiftXidHorizonCache *hc)
{
	int			k = 0;
	FullTransactionId lo;

	for (int r = 0; r < g->ndead; r++)
	{
		if (TransactionIdIsNormal(g->xmax[r].xmax) && sift_xid_horizon_status(hc, g->xmax[r].xmax) == SIFT_H_ABORTED)
			continue;
		g->rows[k] = g->rows[r];
		g->xmax[k++] = g->xmax[r];
	}
	if (k == g->ndead)
		return false;
	g->ndead = k;
	xmax_bounds(g, hc->next, &lo, &g->xid_max);
	return true;
}

uint64 *
sift_dv_gran_bits(const SiftDvGran *g)
{
	/* check-memory: allow one bit per row of a granule, at most 8192 rows */
	uint64 *bits = palloc0(((g->granule_rows + 63) / 64) * sizeof(uint64));

	for (int i = 0; i < g->ndead; i++)
		bits[g->rows[i] >> 6] |= UINT64CONST(1) << (g->rows[i] & 63);
	return bits;
}

void
sift_dv_gran_free(SiftDvGran *g)
{
	pfree(g->rows);
	pfree(g->xmax);
}

/* ---- one granule at a time ---- */

void
sift_dv_walk_begin(SiftDvWalk *w, Relation rel, const SiftPartDesc *desc, const uint16 *granule_rows)
{
	SiftDvHorizon hz;
	const char *why;

	*w = (SiftDvWalk) {.rel = rel,.desc = desc,.granule_rows = granule_rows,.tail = palloc0(sizeof(SiftDv))};
	w->bytes = read_stream(rel, desc, &w->len);
	w->tail->gran = palloc0(sizeof(SiftDvGran));
	why = sift_dvd_check_stream(w->bytes, w->len, desc->part_gen, desc->dv_gen, &w->base_len);
	if (why == NULL && w->base_len < w->len)
	{
		sift_dvd_horizon_open(&hz);
		why = sift_dvd_read_tail(w->tail, w->bytes, w->base_len, w->len, granule_rows, ((const SiftDvHeaderData *) w->bytes)->ngranules, &hz.ops);
	}
	if (why != NULL)
		SIFT_SEG_CORRUPT(rel, desc->part_gen, "The deletion vector %llu is damaged: %s.", (unsigned long long) desc->dv_gen, why);
}

bool
sift_dv_walk_next(SiftDvWalk *w, SiftDvGran *g)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) w->bytes;
	const SiftDvGranuleEntry *ent = (const SiftDvGranuleEntry *) (w->bytes + sift_dv_entries_off(w->bytes));
	const SiftDv *tail = w->tail;
	uint32		e = w->e,
				gid;
	int			t = w->t;
	const char *why = NULL;

	if (e == h->ndirty_granules && t == tail->ndirty)
		return false;
	gid = e == h->ndirty_granules ? tail->gran[t].granule_id : t == tail->ndirty ? ent[e].granule_id : Min(ent[e].granule_id, tail->gran[t].granule_id);
	if (gid >= h->ngranules)
		SIFT_SEG_CORRUPT(w->rel, w->desc->part_gen, "The deletion vector %llu names granule %u of %u.", (unsigned long long) w->desc->dv_gen, gid, h->ngranules);
	w->ent = e < h->ndirty_granules && ent[e].granule_id == gid ? &ent[w->e++] : NULL;
	w->patched = t < tail->ndirty && tail->gran[t].granule_id == gid;
	*g = (SiftDvGran) {.granule_id = gid,.granule_rows = w->granule_rows[gid],.rows = palloc(1),.xmax = palloc(1)};
	if (w->ent != NULL)
	{
		pfree(g->rows);
		pfree(g->xmax);
		why = sift_dvd_read_granule(g, w->ent, w->ent > ent ? w->ent - 1 : NULL, h, w->bytes, w->base_len, w->granule_rows);
	}
	if (why != NULL)
		SIFT_SEG_CORRUPT(w->rel, w->desc->part_gen, "The deletion vector %llu is damaged: %s.", (unsigned long long) w->desc->dv_gen, why);
	if (w->patched)
		sift_dvd_gran_union(g, &tail->gran[w->t++]);
	return true;
}

void
sift_dv_walk_end(SiftDvWalk *w)
{
	for (int i = 0; i < w->tail->ndirty; i++)
		sift_dv_gran_free(&w->tail->gran[i]);
	pfree(w->tail->gran);
	pfree(w->tail);
	if (w->bytes != NULL)
		pfree((char *) w->bytes);
}

SiftDvMask *
sift_dv_read_masks(Relation rel, const SiftPartDesc *desc, const SiftGranuleDesc *dir, uint32 ngranules)
{
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext scratch = sift_mem_allocset_create(caller, "sift vacuum dv walk");
	SiftDvMask *masks = palloc0(ngranules * sizeof(SiftDvMask));
	SiftXidHorizonCache hc;
	SiftDvWalk walk;
	SiftDvGran g;
	uint16 *rows;

	MemoryContextSwitchTo(scratch);
	rows = palloc(ngranules * sizeof(uint16));
	for (uint32 i = 0; i < ngranules; i++)
		rows[i] = dir[i].nrows;
	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	sift_dv_walk_begin(&walk, rel, desc, rows);
	while (sift_dv_walk_next(&walk, &g))
	{
		(void) gran_unabort(&g, &hc);
		if (g.ndead > 0)
		{
			MemoryContextSwitchTo(caller);
			masks[g.granule_id] = (SiftDvMask) {.bits = sift_dv_gran_bits(&g),.ndead = g.ndead};
			MemoryContextSwitchTo(scratch);
		}
		sift_dv_gran_free(&g);
	}
	sift_dv_walk_end(&walk);
	MemoryContextSwitchTo(caller);
	sift_mem_delete_release(scratch);
	return masks;
}

/* The granule, one at a time, so that what is held is the stream, a few bytes for a granule that is all dead or has one deleter, and not the rows it stands for: the granules that the delta tail names
 * or an aborted delete leaves rows of are decoded and kept (the tail is the one page of its vector) */
SiftDvImage *
sift_dv_image_read(Relation rel, const SiftPartDesc *desc, const uint16 *granule_rows, bool *unaborted)
{
	SiftDvImage *img = palloc0(sizeof(SiftDvImage));
	SiftXidHorizonCache hc;
	SiftDvWalk	w;
	SiftDvGran	g;

#ifdef SIFT_TESTING
	dv_image_walks++;
#endif
	sift_dv_walk_begin(&w, rel, desc, granule_rows);
	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	img->bytes = w.bytes;
	img->base_len = w.base_len;
	/* check-memory: allow one image entry per dirty granule of the deletion vector */
	img->g = MemoryContextAllocHuge(CurrentMemoryContext,
									((Size) ((const SiftDvHeaderData *) w.bytes)->ndirty_granules + w.tail->ndirty + 1) * sizeof(ImageGran));
	*unaborted = false;
	while (sift_dv_walk_next(&w, &g))
	{
		bool		dropped = gran_unabort(&g, &hc),
					whole = !w.patched && !dropped;

		*unaborted |= dropped;
		if (g.ndead > 0)
			img->g[img->n++] = whole ? (ImageGran) {g.granule_id, w.ent, {0}} : (ImageGran) {g.granule_id, NULL, g};
		if (g.ndead == 0 || whole)
			sift_dv_gran_free(&g);
	}
	w.bytes = NULL;
	sift_dv_walk_end(&w);
	return img;
}

static bool
raw_dead(const SiftDvGranuleEntry *e, const char *bytes, uint16 row)
{
	const char *p = bytes + e->payload_off;
	int			lo = 0,
				hi = (int) e->ndead - 1;

	switch (e->kind & SIFT_DVG_KIND_MASK)
	{
		case SIFT_DV_ALL_DEAD:
			return true;
		case SIFT_DV_BITMAP:
			return (((const uint8 *) p)[row >> 3] >> (row & 7)) & 1;
		default:
			while (lo <= hi)
			{
				int			mid = (lo + hi) / 2;
				uint16		r;

				memcpy(&r, p + mid * sizeof(uint16), sizeof(r));
				if (r == row)
					return true;
				if (r < row)
					lo = mid + 1;
				else
					hi = mid - 1;
			}
			return false;
	}
}

bool
sift_dv_image_dead(const SiftDvImage *img, uint32 granule, uint16 row)
{
	int			lo = 0,
				hi = (int) img->n - 1;

	while (lo <= hi)
	{
		const ImageGran *s = &img->g[(lo + hi) / 2];

		if (s->granule_id == granule)
		{
			bool		dead;

			if (s->ent != NULL)
				return raw_dead(s->ent, img->bytes, row);
			(void) sift_dv_find(&s->patch, row, &dead);
			return dead;
		}
		if (s->granule_id < granule)
			lo = (lo + hi) / 2 + 1;
		else
			hi = (lo + hi) / 2 - 1;
	}
	return false;
}

/* The granule that the marks run (m of them, ascending, one for a row) add rows to, and the rows of the stream's granule s (NULL: none) it has; the builder takes the merged granule */
static void
merge_granule(SiftDvBuilder *b, const SiftDvImage *img, const ImageGran *s, const Tup *run, int m, uint32 gid, const uint16 *granule_rows)
{
	SiftDvGran	base = {0},
				g = {.granule_id = gid,.granule_rows = granule_rows[gid]};
	const SiftDvGran *bg = s != NULL ? &s->patch : NULL;

	if (s != NULL && s->ent != NULL)
	{
		const char *why = sift_dvd_read_granule(&base, s->ent, NULL, (const SiftDvHeaderData *) img->bytes, img->bytes, img->base_len, granule_rows);

		SIFT_INVARIANT(why == NULL, "the granule of a deletion vector read before does not read: %s", why);
		bg = &base;
	}
	merge_rows(&g, bg, run, m);
	sift_dvb_gran(b, &g);
	sift_dv_gran_free(&g);
	if (base.rows != NULL)
		sift_dv_gran_free(&base);
}

char *
sift_dv_image_merge(const SiftDvImage *img, const SiftDvMark *marks, int n, uint64 part_gen, uint64 dv_gen, uint32 ngranules, const uint16 *granule_rows, uint32 *len)
{
	const uint32 nimg = img != NULL ? img->n : 0;
	Tup		   *t = marks_sorted(marks, n, ngranules, granule_rows);
	SiftDvHorizon hz;
	SiftDvBuilder *b;
	uint32		a = 0;
	int			i = 0;

	sift_dvd_horizon_open(&hz);
	b = sift_dvb_new(&hz.ops, ngranules, part_gen, dv_gen);
	while (a < nimg || i < n)
	{
		const uint32 gid = a == nimg ? t[i].granule : i == n ? img->g[a].granule_id : Min(img->g[a].granule_id, t[i].granule);
		const ImageGran *s = a < nimg && img->g[a].granule_id == gid ? &img->g[a++] : NULL;
		Tup		   *run;
		int			m = marks_run(t, &i, n, gid, &run);

		if (m > 0)
			merge_granule(b, img, s, run, m, gid, granule_rows);
		else if (s->ent != NULL)
			sift_dvb_raw(b, s->ent, img->bytes);
		else
			sift_dvb_gran(b, &s->patch);
	}
	pfree(t);
	return sift_dvb_finish(b, len);
}
