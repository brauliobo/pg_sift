/*
 * agg/star/run.c - the dimensions of a star join read from the plans of the node (agg/star/run.h).
 *
 * Uses single-pass radix-partitioned external hash tables (agg/star/radix.h) so every dimension
 * PlanState is scanned strictly once (zero ExecReScan loops), including when >1 dimension spills
 * or when preserved RIGHT/FULL dimensions contain NULL keys.
 */
/* check-memory: allow-allocs every array here follows the dimensions of one statement, not the rows of the table */
#include "postgres.h"

#include <math.h>

#include "miscadmin.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeHash.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rangetypes.h"
#include "utils/typcache.h"

#include "agg/datum.h"
#include "agg/dim_cache.h"
#include "agg/join/lookup.h"
#include "agg/star/cost.h"
#include "agg/star/keys.h"
#include "agg/star/leaves.h"
#include "agg/star/radix.h"
#include "agg/star/run.h"
#include "core/memtrack.h"

#define STAR_MAX_PARTS	(1 << 16)

struct SiftAggStarRun
{
	const SiftAggExt *x;
	PlanState  *ps[SIFT_STAR_MAX_DIMS];
	SiftAggDimLeaves *leaves[SIFT_STAR_MAX_DIMS];
	SiftStarDim dim[SIFT_STAR_MAX_DIMS];
	SiftStarRadix *radix[SIFT_STAR_MAX_DIMS];	/* single-pass radix spill & NULL-key store (NULL until spilled or NULL-key preserved) */
	bool		have[SIFT_STAR_MAX_DIMS];
	bool		scanned_once[SIFT_STAR_MAX_DIMS];	/* true only after an entire star join completed and was closed for outer NestLoop rescan */
	SiftAggFoundFact fact;
	SiftAggFound *found[SIFT_STAR_MAX_DIMS];
	SiftAggFoundStats fstats;
	SiftDimTry *dc[SIFT_STAR_MAX_DIMS];
	bool		kept[SIFT_STAR_MAX_DIMS];
	uint32		hits;
	uint32		built;
	bool		shared[SIFT_STAR_MAX_DIMS];
	uint32		nshared;
	uint32		nparts[SIFT_STAR_MAX_DIMS];
	uint32		part[SIFT_STAR_MAX_DIMS];
	uint32		chunk[SIFT_STAR_MAX_DIMS];
	bool		chunk_more[SIFT_STAR_MAX_DIMS];
	bool		keyed[SIFT_STAR_MAX_DIMS];
	bool		in_keys[SIFT_STAR_MAX_DIMS];
	bool		dirty[SIFT_STAR_MAX_DIMS];
	uint32		passes;
	uint32		key_filters;
	uint32		scans_left;
	uint64		budget;
	uint64		bytes;
	MemoryContext qcx;
	MemoryContext cx;
	MemoryContext rowcx;
	SiftMemTracker mt;
};

uint64
sift_agg_star_budget(int ndims)
{
	return Min(Max((uint64) get_hash_memory_limit() / 2 / Max(ndims, 1), 4096), MaxAllocSize);
}

/* Remaining budget for dimension d after accounting for already-resident dims and a 4KB reserve per unbuilt dim */
static uint64
dim_budget(const SiftAggStarRun *r, int d)
{
	uint64		used = 0;

	for (int e = 0; e < r->x->ndims; e++)
		if (e != d)
			used += r->have[e] ? r->dim[e].bytes : r->found[e] == NULL ? 4096 : 0;
	return Min(r->budget > used ? Max(r->budget - used, 4096) : 4096, MaxAllocSize);
}

SiftAggStarRun *
sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, MemoryContext cx)
{
	SiftAggStarRun *r = MemoryContextAllocZero(cx, sizeof(SiftAggStarRun));

	r->x = x;
	r->qcx = cx;
	r->cx = sift_mem_allocset_create(cx, "sift agg star dimensions");
	r->rowcx = sift_mem_allocset_create(cx, "sift agg star row");
	sift_mem_init(&r->mt, "agg_lookup", r->cx, false, SIFT_BUDGET_HASH_MEM, 1, 2);
	r->budget = Max((uint64) get_hash_memory_limit() / 2, (uint64) 4096 * Max(x->ndims, 1));
	r->passes = 1;
	for (int d = 0; d < x->ndims; d++)
	{
		r->ps[d] = children[d];
		r->leaves[d] = sift_agg_dim_leaves(children[d], cx);
		r->nparts[d] = 1;
		SIFT_INVARIANT(!sift_star_preserves_dim(x->dim[d].mode) || d == x->ndims - 1, "the RIGHT or FULL dimension %d of a star join of %d is its last (preserved_ok)", d, x->ndims);
	}
	return r;
}

static SiftStarCls
cls_of_type(Oid typid)
{
	if (!sift_agg_type_native(typid))
		return get_typbyval(typid) ? SSC_INT : SSC_STR;
	switch (sift_agg_class(typid))
	{
		case SAGG_C_F64:
			return SSC_F64;
		case SAGG_C_TEXT:
			return SSC_STR;
		default:
			return SSC_INT;
	}
}

static int64
int_of(Oid typid, Datum v)
{
	switch (typid)
	{
		case INT2OID:
			return DatumGetInt16(v);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(v);
		case BOOLOID:
			return DatumGetBool(v);
		default:
			return DatumGetInt64(v);
	}
}

typedef struct StarCell
{
	SiftStarCls cls;
	Oid			typid;
	bool		native;
	int16		typlen;
} StarCell;

typedef struct StarRead
{
	SiftStarShape shape;
	StarCell	key[SIFT_STAR_MAX_KEYS];
	StarCell	pay[SIFT_STAR_MAX_PAY];
	TypeCacheEntry *range_tc;
} StarRead;

static void
datum_bytes(int16 typlen, Datum v, const char **p, uint32 *len)
{
	if (typlen == -1)
	{
		struct varlena *t = pg_detoast_datum((struct varlena *) DatumGetPointer(v));

		*p = (const char *) t;
		*len = VARSIZE(t);
	}
	else
	{
		*p = DatumGetPointer(v);
		*len = (uint32) typlen;
	}
}

static void
put_cell(const StarCell *c, Datum v, bool isnull, int64 *i, const char **p, uint32 *len, bool *null)
{
	*null = isnull;
	if (isnull)
		return;
	if (c->cls == SSC_STR && !c->native)
		datum_bytes(c->typlen, v, p, len);
	else if (c->cls == SSC_STR)
	{
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(v));

		*p = VARDATA_ANY(t);
		*len = VARSIZE_ANY_EXHDR(t);
	}
	else if (c->cls == SSC_F64)
	{
		const double f = c->typid == FLOAT4OID ? (double) DatumGetFloat4(v) : DatumGetFloat8(v);

		memcpy(i, &f, sizeof(double));
	}
	else
		*i = int_of(c->typid, v);
}

static uint8
int_width(Oid typid)
{
	switch (typid)
	{
		case BOOLOID:
			return 1;
		case INT2OID:
			return 2;
		case INT4OID:
		case DATEOID:
			return 4;
		default:
			return 8;
	}
}

static StarCell
cell_of(SiftStarCls cls, Oid typid)
{
	const bool	native = sift_agg_type_native(typid);

	return (StarCell) {.cls = cls, .typid = typid, .native = native, .typlen = native ? 0 : get_typlen(typid)};
}

static void
shape_of(const SiftAggExt *x, int d, uint64 budget, SiftStarShape *sh)
{
	const SiftAggXDim *xd = &x->dim[d];

	*sh = (SiftStarShape) {.mode = xd->mode, .nkeys = xd->nkeys, .npay = xd->npay, .budget = budget, .lo_inc = true, .hi_inc = true, .on = x->on[d] != NIL, .sparse = xd->sparse};
	for (int k = 0; k < xd->nkeys; k++)
		sh->kcls[k] = sift_star_period(xd->mode) ? SSC_INT : cls_of_type(xd->ktype[k]);
	for (int c = 0; c < xd->npay; c++)
	{
		sh->pcls[c] = cls_of_type(xd->ptype[c]);
		sh->pwidth[c] = int_width(xd->ptype[c]);
	}
}

static void
read_of(const SiftAggExt *x, int d, uint64 budget, StarRead *rd)
{
	const SiftAggXDim *xd = &x->dim[d];

	shape_of(x, d, budget, &rd->shape);
	for (int k = 0; k < xd->nkeys; k++)
		rd->key[k] = cell_of(rd->shape.kcls[k], xd->ktype[k]);
	for (int c = 0; c < xd->npay; c++)
		rd->pay[c] = cell_of(rd->shape.pcls[c], xd->ptype[c]);
	rd->range_tc = sift_star_period(xd->mode) ? lookup_type_cache(xd->ktype[0], TYPECACHE_RANGE_INFO) : NULL;
}

static void
take_period(const SiftAggXDim *xd, TypeCacheEntry *tc, Datum v, bool isnull, SiftStarRow *row)
{
	RangeBound	lower,
				upper;
	bool		empty = isnull;

	if (!isnull)
		range_deserialize(tc, DatumGetRangeTypeP(v), &lower, &upper, &empty);
	row->lo_null = row->hi_null = empty;
	row->key_null[0] = isnull;
	if (empty)
		return;
	row->lo = lower.infinite ? PG_INT64_MIN : int_of(xd->ftype[0], lower.val);
	row->hi = upper.infinite ? PG_INT64_MAX : int_of(xd->ftype[0], upper.val);
	if ((!lower.infinite && !lower.inclusive && row->lo == PG_INT64_MAX) ||
		(!upper.infinite && !upper.inclusive && row->hi == PG_INT64_MIN))
	{
		row->lo_null = row->hi_null = true;
		return;
	}
	row->lo += !lower.infinite && !lower.inclusive;
	row->hi -= !upper.infinite && !upper.inclusive;
	row->lo_null = row->hi_null = row->lo > row->hi;
	row->key_i[0] = row->lo;
}

/* Decode one slot into row; sets *anynull when any key column is NULL. Reads payload whenever !*anynull || preserves. */
static void
decode_slot(const SiftAggStarRun *r, int d, const StarRead *rd, TupleTableSlot *slot, SiftStarRow *row, bool *anynull)
{
	const SiftAggXDim *xd = &r->x->dim[d];
	bool		has_null = false;

	*row = (SiftStarRow) {0};
	for (int k = 0; k < xd->nkeys; k++)
	{
		bool		isnull;
		const Datum v = slot_getattr(slot, xd->kcol[k], &isnull);

		if (sift_star_period(xd->mode))
			take_period(xd, rd->range_tc, v, isnull, row);
		else
			put_cell(&rd->key[k], v, isnull, &row->key_i[k], &row->key_p[k], &row->key_len[k], &row->key_null[k]);
		has_null |= isnull;
	}
	*anynull = has_null;
	if (has_null && !sift_star_preserves_dim(rd->shape.mode))
		return;
	for (int c = 0; c < xd->npay; c++)
	{
		bool		isnull;
		const Datum v = slot_getattr(slot, xd->pcol[c], &isnull);

		put_cell(&rd->pay[c], v, isnull, &row->pay_i[c], &row->pay_p[c], &row->pay_len[c], &row->pay_null[c]);
	}
}

static TupleTableSlot *
next_row(SiftAggStarRun *r, int d)
{
	MemoryContext old = MemoryContextSwitchTo(r->qcx);
	TupleTableSlot *slot = r->leaves[d] != NULL ? sift_agg_dim_leaves_next(r->leaves[d]) : ExecProcNode(r->ps[d]);

	MemoryContextSwitchTo(old);
	return slot;
}

static SiftAggJoinMode
pass_mode(const SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	if (!r->keyed[d])
		return mode;
	if (r->in_keys[d])
		return mode == SAGG_J_SEMI_EQUI ? SAGG_J_SEMI_EQUI : SAGG_J_ANTI_EQUI;
	return sift_star_preserves_dim(mode) ? SAGG_J_RIGHT_EQUI : SAGG_J_INNER_EQUI;
}

static void
free_dim(SiftAggStarRun *r, int d)
{
	if (r->have[d] && !r->kept[d] && !r->shared[d])
		sift_star_dim_free(&r->dim[d]);
	r->have[d] = r->kept[d] = r->shared[d] = false;
}

static bool
find_kept(SiftAggStarRun *r, int d, uint64 budget)
{
	SiftStarShape sh;

	shape_of(r->x, d, budget, &sh);
	r->dc[d] = sift_dimcache_try(r->ps[d], &r->x->dim[d], &sh, r->cx);
	if (r->dc[d] == NULL || !sift_dimcache_find(r->dc[d], budget, &r->dim[d]))
		return false;
	r->have[d] = r->kept[d] = true;
	r->hits++;
	return true;
}

/* Load current partition (or next chunk / distinct-keys pass) from radix spill set without any ExecReScan */
static void
load_from_radix(SiftAggStarRun *r, int d, uint64 budget, uint32 pass)
{
	SiftStarRadix *rx = r->radix[d];
	StarRead	rd;
	bool		fits;

	read_of(r->x, d, budget, &rd);
	if (r->chunk[d] > 0 || r->in_keys[d])
	{
		rd.shape.mode = pass_mode(r, d);
		fits = sift_star_radix_load(rx, r->part[d], &rd.shape, &r->dim[d], !r->in_keys[d], r->in_keys[d],
									r->in_keys[d], &r->chunk_more[d]);
		if (!fits)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("the keys of a dimension of a star join do not fit work_mem"),
							errhint("Increase work_mem.")));
		return;
	}
	rd.shape.mode = r->x->dim[d].mode;
	fits = sift_star_radix_fit(rx, r->part[d], &rd.shape, &r->dim[d], STAR_MAX_PARTS, pass == 0, &r->nparts[d], &r->chunk_more[d]);
	if (fits)
		return;

	/* Partition still exceeds budget (skew or single-part range join): stream chunks from local spill file */
	{
		const SiftAggJoinMode mode = r->x->dim[d].mode;

		sift_star_dim_free(&r->dim[d]);
		if (!sift_star_chunks(mode, r->x->on[d] != NIL))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("a dimension of a star join does not fit work_mem and no chunks of it answer the join"),
							errdetail("A range semi or anti join, or an outer, semi or anti join with a condition on its pairs, is not read in chunks."),
							errhint("Increase work_mem.")));
		r->keyed[d] = mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI || sift_star_keeps_fact(mode);
		r->chunk[d] = 0;
		r->in_keys[d] = mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI;
		rd.shape.mode = pass_mode(r, d);
		fits = sift_star_radix_load(rx, r->part[d], &rd.shape, &r->dim[d], !r->in_keys[d], true,
									r->in_keys[d], &r->chunk_more[d]);
		if (!fits)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("the keys of a dimension of a star join do not fit work_mem"),
							errhint("Increase work_mem.")));
	}
}

/*
 * Single-pass dimension build: reads child PlanState r->ps[d] strictly ONCE.
 * If the dimension fits in budget, builds directly into r->dim[d] (supporting dim_cache & shared_dim).
 * On first overflow, spills buffered + remaining rows into radix partitions (agg/star/radix.h) in that
 * same pass and loads part 0 from local BufFile (zero ExecReScan calls!).
 */
static void
build_dim(SiftAggStarRun *r, int d, uint32 pass)
{
	MemoryContext old = MemoryContextSwitchTo(r->cx);
	MemoryContext dim_cx;
	const uint64 budget = dim_budget(r, d);
	const bool	preserves = sift_star_preserves_dim(r->x->dim[d].mode);
	StarRead	rd;
	SiftStarShape sh;
	SiftAggSharedDim *share = NULL;
	bool		keep = false;
	bool		hit = false;
	bool		spilled = false;
	TupleTableSlot *slot;

	free_dim(r, d);
	r->dc[d] = NULL;
	if (pass == 0)
	{
		sift_star_radix_free(r->radix[d]);
		r->radix[d] = NULL;
	}

	if (pass == 0 && r->fact.ops != NULL)
		r->found[d] = sift_agg_found_open(&r->fact, r->x, d, r->ps[d], r->cx, &r->fstats);
	if (r->found[d] != NULL)
	{
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	/* Already radix-partitioned on pass 0: load next partition / chunk from BufFile (zero ExecReScan!) */
	if (r->radix[d] != NULL && r->radix[d]->parts != NULL)
	{
		load_from_radix(r, d, budget, pass);
		r->have[d] = true;
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	if (pass == 0 && find_kept(r, d, budget))
	{
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}

	keep = (pass == 0 && r->dc[d] != NULL);
	if (!keep && pass == 0)
	{
		shape_of(r->x, d, budget, &sh);
		share = sift_agg_shared_dim_open(r->ps[d], &r->x->dim[d], &sh, &r->dim[d], &hit);
	}
	if (hit)
	{
		r->shared[d] = true;
		r->nshared++;
		r->have[d] = true;
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}

	if (pass == 0 && r->scanned_once[d])
	{
		if (r->leaves[d] != NULL)
			sift_agg_dim_leaves_close(r->leaves[d]);
		else
		{
			MemoryContext qold = MemoryContextSwitchTo(r->qcx);

			ExecReScan(r->ps[d]);
			MemoryContextSwitchTo(qold);
		}
	}
	r->scanned_once[d] = true;
	read_of(r->x, d, budget, &rd);
	dim_cx = keep ? sift_dimcache_read_cx(r->dc[d]) : (share != NULL ? sift_agg_shared_dim_cx(share) : r->cx);
	MemoryContextSwitchTo(dim_cx);
	sift_star_dim_init(&r->dim[d], &rd.shape);

	/* Single pass over the dimension PlanState */
	while ((slot = next_row(r, d)) != NULL && !TupIsNull(slot))
	{
		MemoryContext save_cx;
		SiftStarRow row;
		bool		anynull = false;

		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(r->rowcx);
		save_cx = MemoryContextSwitchTo(r->rowcx);
		decode_slot(r, d, &rd, slot, &row, &anynull);
		MemoryContextSwitchTo(save_cx);

		if (anynull)
		{
			if (preserves)
			{
				MemoryContext cur = MemoryContextSwitchTo(r->cx);

				if (r->radix[d] == NULL)
					r->radix[d] = sift_star_radix_new(r->cx);
				sift_star_radix_put(r->radix[d], &rd.shape, &row, true);
				MemoryContextSwitchTo(cur);
			}
			continue;
		}
		if (spilled)
		{
			sift_star_radix_put(r->radix[d], &rd.shape, &row, false);
			continue;
		}
		if (!sift_star_dim_add(&r->dim[d], &row))
		{
			uint32		nparts = 1;

			/* Switch to single-pass radix spill without ever rescanning r->ps[d] */
			MemoryContextSwitchTo(r->cx);
			if (sift_star_parts_split(&rd.shape) && sift_star_dim_splits(&r->dim[d], 2))
			{
				const uint64 est_rows = (uint64) Max(r->ps[d]->plan->plan_rows, (double) r->dim[d].nrows);
				const uint64 est_bytes = Max(r->dim[d].bytes * 2, est_rows * (uint64) Max(r->ps[d]->plan->plan_width + 48, 64));
				uint32		n = 2;

				while (n < STAR_MAX_PARTS && est_bytes * 2 > budget * (uint64) n)
					n <<= 1;
				nparts = n;
			}
			if (r->radix[d] == NULL)
				r->radix[d] = sift_star_radix_new(r->cx);
			sift_star_radix_spill_dim(r->radix[d], &r->dim[d], nparts);
			sift_star_dim_free(&r->dim[d]);
			if (share != NULL)
			{
				sift_agg_shared_dim_abort(share);
				share = NULL;
			}
			keep = false;
			sift_star_radix_put(r->radix[d], &rd.shape, &row, false);
			r->nparts[d] = nparts;
			r->part[d] = 0;
			spilled = true;
		}
	}

	MemoryContextSwitchTo(r->cx);
	if (spilled)
		load_from_radix(r, d, budget, pass);
	else
	{
		MemoryContextSwitchTo(dim_cx);
		sift_star_dim_finish(&r->dim[d]);
		r->dim[d].nnull = r->radix[d] != NULL ? r->radix[d]->nnull : 0;
		MemoryContextSwitchTo(r->cx);
		if (keep)
		{
			r->built++;
			r->kept[d] = sift_dimcache_keep(r->dc[d], &r->dim[d]);
		}
		else if (share != NULL)
		{
			sift_agg_shared_dim_publish(share, &r->dim[d]);
			r->shared[d] = true;
		}
	}
	r->have[d] = true;
	r->dirty[d] = false;
	MemoryContextSwitchTo(old);
}

static double
str_bytes(const SiftStarShape *sh, double width)
{
	int			nstr = 0;

	for (int k = 0; k < sh->nkeys; k++)
		nstr += sh->kcls[k] == SSC_STR;
	for (int c = 0; c < sh->npay; c++)
		nstr += sh->pcls[c] == SSC_STR;
	return nstr > 0 ? width + MAXIMUM_ALIGNOF * nstr : 0;
}

double
sift_agg_star_dim_bytes(SiftAggJoinMode mode, Oid ktype, const Oid *ptypes, int npay, double rows, double width, double span, uint64 budget)
{
	SiftStarShape sh = {.mode = mode, .nkeys = 1, .npay = npay, .budget = budget, .lo_inc = true, .hi_inc = true};

	sh.kcls[0] = cls_of_type(ktype);
	for (int c = 0; c < npay; c++)
	{
		sh.pcls[c] = cls_of_type(ptypes[c]);
		sh.pwidth[c] = int_width(ptypes[c]);
	}
	return sift_star_dense_est(&sh, rows, span, str_bytes(&sh, width));
}

double
sift_agg_star_reads(const SiftAggExt *x, int d, double rows, double width, double *passes)
{
	const uint64 budget = sift_agg_star_budget(x->ndims);
	SiftStarShape sh;
	double		strs,
				bytes;

	shape_of(x, d, budget, &sh);
	strs = str_bytes(&sh, width);
	bytes = x->dim[d].span > 0 ? sift_star_dense_est(&sh, rows, x->dim[d].span, strs) : -1;
	if (bytes < 0)
		bytes = sift_star_table_est(&sh, rows, strs);
	*passes = 1;
	if (bytes <= budget)
		return 1;
	return sift_agg_star_spill_reads(&sh, rows, strs, bytes, STAR_MAX_PARTS, passes);
}

/* Are all dimensions other than d currently at their final odometer state? */
static bool
other_dims_final(const SiftAggStarRun *r, int d)
{
	for (int e = 0; e < r->x->ndims; e++)
		if (e != d && (r->chunk_more[e] || (r->keyed[e] && !r->in_keys[e]) || r->part[e] + 1 < r->nparts[e]))
			return false;
	return true;
}

/* Did any dimension other than d split into >1 pass? */
static bool
other_dims_split(const SiftAggStarRun *r, int d)
{
	for (int e = 0; e < r->x->ndims; e++)
		if (e != d && (r->nparts[e] > 1 || r->chunk[e] > 0 || r->chunk_more[e] || (r->keyed[e] && !r->in_keys[e])))
			return true;
	return false;
}

static bool
streams_nulls(const SiftAggStarRun *r, int d)
{
	return sift_star_preserves_dim(r->x->dim[d].mode) && r->found[d] == NULL && r->part[d] == 0 &&
		!r->chunk_more[d] && !r->in_keys[d] && r->radix[d] != NULL && r->radix[d]->nnull > 0;
}

static bool
next_pass(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (r->chunk_more[d])
		{
			r->chunk[d]++;
			r->dirty[d] = true;
			return true;
		}
		if (r->keyed[d] && !r->in_keys[d])
		{
			r->chunk[d]++;
			r->in_keys[d] = true;
			r->dirty[d] = true;
			return true;
		}
		if (r->part[d] + 1 < r->nparts[d])
		{
			r->part[d]++;
			r->chunk[d] = 0;
			r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = false;
			r->dirty[d] = true;
			return true;
		}
		if (r->part[d] != 0 || r->chunk[d] != 0 || r->in_keys[d])
			r->dirty[d] = true;
		r->part[d] = r->chunk[d] = 0;
		r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = false;
	}
	return false;
}

void
sift_agg_star_fact(SiftAggStarRun *r, const SiftAggSpec *spec, const SiftAggFoundFact *fact)
{
	if (sift_agg_found_serves(spec, fact))
		r->fact = *fact;
}

bool
sift_agg_star_found_col(const SiftAggStarRun *r, int d, SiftAggCol *col)
{
	if (r->found[d] == NULL)
		return false;
	*col = sift_agg_found_col(r->found[d]);
	return true;
}

const SiftAggFoundStats *
sift_agg_star_found_stats(const SiftAggStarRun *r)
{
	return &r->fstats;
}

bool
sift_agg_star_joins_none(const SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims && !sift_star_preserves_dim(r->x->dim[d].mode); d++)
		if (r->found[d] == NULL && r->dim[d].nrows == 0 &&
			(r->x->dim[d].mode == SAGG_J_INNER_EQUI || r->x->dim[d].mode == SAGG_J_SEMI_EQUI || r->x->dim[d].mode == SAGG_J_RANGE_SEMI))
			return true;
	return false;
}

SiftStarOpen
sift_agg_star_open(SiftAggStarRun *r, uint32 pass, uint32 scans)
{
	bool		preserves = false,
				need_end = false;
	uint64		live = 0;

	if (pass == 0)
		for (int d = 0; d < r->x->ndims; d++)
		{
			r->part[d] = r->chunk[d] = 0;
			r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = false;
			r->dirty[d] = true;
		}
	else if (!next_pass(r))
		return SSO_DONE;
	r->passes = pass + 1;
	r->scans_left = scans;
	for (int d = 0; d < r->x->ndims; d++)
		if (r->dirty[d])
			free_dim(r, d);
	for (int d = 0; d < r->x->ndims; d++)
		if (r->dirty[d])
			build_dim(r, d, pass);
	sift_mem_used(&r->mt);
	for (int d = 0; d < r->x->ndims; d++)
	{
		const bool	pd = sift_star_preserves_dim(r->x->dim[d].mode);

		live += r->have[d] ? r->dim[d].bytes : 0;
		preserves |= pd;
		need_end |= pd && other_dims_final(r, d) && (r->dim[d].nrows > 0 || streams_nulls(r, d));
	}
	r->bytes = Max(r->bytes, live);
	if (!need_end)
		for (int d = 0; d < r->x->ndims; d++)
			if (r->found[d] == NULL && r->dim[d].nrows == 0 && !streams_nulls(r, d) &&
				(r->x->dim[d].mode == SAGG_J_RIGHT_EQUI || r->x->dim[d].mode == SAGG_J_RANGE_RIGHT ||
				 sift_star_only_marks(r->x->dim[d].mode)))
				return SSO_EMPTY;
	return !preserves && sift_agg_star_joins_none(r) ? SSO_EMPTY : SSO_SCAN;
}

/* Stream NULL-key rows of preserved dimension d from rx->nulls BufFile (zero ExecReScan!) */
static void
emit_null_batch(void *ctx, int d, const SiftStarDim *batch)
{
	sift_agg_pipe_unmatched((SiftAggPipe *) ctx, d, batch);
}

void
sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p)
{
	uint64	   *saved_matched[SIFT_STAR_MAX_DIMS] = {0};

	if (--r->scans_left > 0)
		return;
	/* Accumulate matched bits across odometer cycles when >1 dim spills with preserved dims */
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (sift_star_preserves_dim(r->x->dim[d].mode) && r->dim[d].matched != NULL && other_dims_split(r, d))
		{
			if (r->radix[d] == NULL)
				r->radix[d] = sift_star_radix_new(r->cx);
			sift_star_radix_accum_matched(r->radix[d], r->part[d], r->chunk[d], &r->dim[d]);
			if (other_dims_final(r, d))
				sift_star_radix_merge_matched(r->radix[d], r->part[d], r->chunk[d], &r->dim[d]);
			else
			{
				saved_matched[d] = r->dim[d].matched;
				r->dim[d].matched = NULL;
			}
		}
		if (streams_nulls(r, d) && other_dims_final(r, d))
		{
			SiftStarShape sh;

			shape_of(r->x, d, dim_budget(r, d), &sh);
			sift_star_radix_stream_nulls(r->radix[d], &sh, d, emit_null_batch, p);
		}
	}
	sift_agg_pipe_finish(p);
	for (int d = 0; d < r->x->ndims; d++)
		if (saved_matched[d] != NULL)
			r->dim[d].matched = saved_matched[d];
}

void
sift_agg_star_attach(const SiftAggStarRun *r, SiftAggPipe *p)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		p->dim[d] = &r->dim[d];
		p->found[d] = r->found[d];
		p->nparts[d] = r->nparts[d];
		p->part[d] = r->part[d];
	}
}

bool
sift_agg_star_one_pass(const SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
		if (r->nparts[d] > 1 || r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]) || streams_nulls(r, d))
			return false;
	return true;
}

static uint64
dim_flat_bytes(const SiftAggStarRun *r, int d)
{
	return r->found[d] != NULL ? sift_agg_found_flat_bytes(r->found[d]) : sift_star_dim_flat_bytes(&r->dim[d]);
}

uint64
sift_agg_star_flat_bytes(const SiftAggStarRun *r)
{
	uint64		bytes = MAXALIGN(2 * r->x->ndims * sizeof(uint64));

	for (int d = 0; d < r->x->ndims; d++)
		bytes += dim_flat_bytes(r, d);
	return bytes;
}

uint64
sift_agg_star_flat_write(const SiftAggStarRun *r, char *dst)
{
	uint64	   *off = (uint64 *) dst;
	uint64		at = MAXALIGN(2 * r->x->ndims * sizeof(uint64)),
				rows = 0;

	for (int d = 0; d < r->x->ndims; d++)
	{
		off[2 * d] = at;
		off[2 * d + 1] = r->found[d] != NULL;
		if (r->found[d] != NULL)
			sift_agg_found_flat_write(r->found[d], dst + at);
		else
			sift_star_dim_flat_write(&r->dim[d], dst + at);
		at += dim_flat_bytes(r, d);
		rows += r->found[d] != NULL ? 0 : r->dim[d].nrows;
	}
	return rows;
}

void
sift_agg_star_map(SiftAggStarRun *r, const char *src)
{
	const uint64 *off = (const uint64 *) src;

	for (int d = 0; d < r->x->ndims; d++)
	{
		free_dim(r, d);
		r->found[d] = off[2 * d + 1] ? sift_agg_found_flat_map(src + off[2 * d], r->cx) : NULL;
		if (r->found[d] == NULL)
			sift_star_dim_flat_map(&r->dim[d], src + off[2 * d]);
		r->have[d] = r->shared[d] = r->found[d] == NULL;
		r->part[d] = r->chunk[d] = 0;
		r->nparts[d] = 1;
		r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = false;
		r->dirty[d] = false;
	}
	r->passes = 1;
}

uint32
sift_agg_star_passes(const SiftAggStarRun *r)
{
	return r->passes;
}

uint32
sift_agg_star_shared(const SiftAggStarRun *r)
{
	return r->nshared;
}

uint32
sift_agg_star_key_filters(const SiftAggStarRun *r)
{
	return r->key_filters;
}

uint64
sift_agg_star_leaf_reads(const SiftAggStarRun *r)
{
	uint64		n = 0;

	for (int d = 0; d < r->x->ndims; d++)
		n += r->leaves[d] != NULL ? sift_agg_dim_leaves_reads(r->leaves[d]) : 0;
	return n;
}

uint64
sift_agg_star_bytes(const SiftAggStarRun *r)
{
	return r->bytes;
}

bool
sift_agg_star_cache(const SiftAggStarRun *r, uint32 *hits, uint32 *built)
{
	*hits = r->hits;
	*built = r->built;
	return r->hits + r->built > 0;
}

static bool
filters_fact(const SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	for (int e = 0; e <= d; e++)
		if (sift_star_preserves_dim(r->x->dim[e].mode))
			return false;
	return r->found[d] == NULL && (mode == SAGG_J_INNER_EQUI || mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_RANGE_SMALL || mode == SAGG_J_RANGE_SEMI);
}

static int
collect_pushes(const SiftAggStarRun *r, SiftAggSrc src, bool fit, int *slot, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push)
{
	int			n = 0;

	for (int d = 0; d < r->x->ndims; d++)
	{
		const SiftAggXDim *xd = &r->x->dim[d];

		for (int k = 0; filters_fact(r, d) && k < xd->nkeys; k++)
			if (xd->fsrc[k] == src && xd->kx[k] == 0 &&
				(fit ? sift_agg_star_fit_push(xd, &r->dim[d], k, &push[n]) : (push[n] = sift_star_push(&r->dim[d], k)).kind != SSP_NONE))
			{
				slot[n] = src == SAGG_SRC_ATTR ? xd->fatt[k] : xd->fslot[k];
				if (xdim != NULL)
					xdim[n] = xd;
				dim[n] = &r->dim[d];
				key[n++] = k;
			}
	}
	return n;
}

int
sift_agg_star_attr_pushes(const SiftAggStarRun *r, int *att, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push)
{
	return collect_pushes(r, SAGG_SRC_ATTR, true, att, xdim, dim, key, push);
}

int
sift_agg_star_elem_pushes(const SiftAggStarRun *r, int *elem, const SiftStarDim **dim, int *key, SiftStarPush *push)
{
	return collect_pushes(r, SAGG_SRC_ELEM, false, elem, NULL, dim, key, push);
}

void
sift_agg_star_add_key_filters(SiftAggStarRun *r, uint32 columns)
{
	r->key_filters += columns;
}

void
sift_agg_star_set_key_filters(SiftAggStarRun *r, uint32 columns)
{
	r->key_filters = columns;
}

void
sift_agg_star_close(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (r->leaves[d] != NULL)
			sift_agg_dim_leaves_close(r->leaves[d]);
		sift_star_radix_free(r->radix[d]);
		r->radix[d] = NULL;
		free_dim(r, d);
		r->dc[d] = NULL;
		r->found[d] = NULL;
		r->nparts[d] = 1;
		r->part[d] = r->chunk[d] = 0;
		r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = false;
	}
	MemoryContextReset(r->cx);
	sift_mem_release_os(r->bytes);
}
