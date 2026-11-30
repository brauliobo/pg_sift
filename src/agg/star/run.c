/*
 * agg/star/run.c - the dimensions of a star join read from the plans of the node (agg/star/run.h).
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
#include "agg/star/keys.h"
#include "agg/star/leaves.h"
#include "agg/star/run.h"
#include "core/memtrack.h"

#define STAR_MAX_PARTS	(1 << 16)

struct SiftAggStarRun
{
	const SiftAggExt *x;
	PlanState  *ps[SIFT_STAR_MAX_DIMS];
	SiftAggDimLeaves *leaves[SIFT_STAR_MAX_DIMS];	/* the rows of the plan from the leaves of an index of its table (agg/star/leaves.h); NULL: from the plan */
	SiftStarDim dim[SIFT_STAR_MAX_DIMS];
	bool		have[SIFT_STAR_MAX_DIMS];
	bool		read[SIFT_STAR_MAX_DIMS];	/* the plan has run: it is rescanned before it runs again */
	SiftAggFoundFact fact;		/* the fact scan whose found flags may answer a dimension (ops NULL: none) */
	SiftAggFound *found[SIFT_STAR_MAX_DIMS];
	SiftAggFoundStats fstats;
	SiftDimTry *dc[SIFT_STAR_MAX_DIMS];	/* what the pass may keep of the dimension (agg/dim_cache.h) */
	bool		kept[SIFT_STAR_MAX_DIMS];	/* the table is an entry of the cache: pinned until the tables are freed, not freed with them */
	uint32		hits;			/* the dimensions read from the cache, and those read from the plan to be kept */
	uint32		built;
	bool		shared[SIFT_STAR_MAX_DIMS];	/* the table is the statement's, shared with the other nodes that join the same relation (agg/join/lookup.h): not this node's to free */
	uint32		nshared;		/* the tables another node had read */
	uint32		nparts[SIFT_STAR_MAX_DIMS];
	uint32		part[SIFT_STAR_MAX_DIMS];
	uint32		nchunks[SIFT_STAR_MAX_DIMS];	/* the passes the part in hand is read in: its rows are more than a budget, whatever the parts, and are read a budget at a time */
	uint32		chunk[SIFT_STAR_MAX_DIMS];
	uint32	   *cstart[SIFT_STAR_MAX_DIMS];	/* the first row of each chunk among the rows of the part */
	bool		keyed[SIFT_STAR_MAX_DIMS];	/* the last chunk is the distinct keys of the part: a dimension of an outer, semi or anti join read in chunks */
	bool		dirty[SIFT_STAR_MAX_DIMS];	/* the part or chunk of the pass is not the one the table holds */
	uint32		passes;
	uint32		nulls;			/* the rows of a NULL key the read of a dimension in hand passed over (take_row) */
	uint32		key_filters;	/* the columns of the fact table the keys of a dimension filtered in its last scan (sift_agg_star_scan_keys) */
	uint32		scans_left;		/* the scans of the fact table the pass still has to read */
	uint64		budget;
	uint64		bytes;
	MemoryContext qcx;			/* the query: the plans of the dimensions allocate their scans in it */
	MemoryContext cx;			/* the tables */
	MemoryContext rowcx;		/* one row of a plan */
	SiftMemTracker mt;			/* agg_lookup: the tables of the pass, held to half of hash_mem */
};

uint64
sift_agg_star_budget(int ndims)
{
	return Min(Max((uint64) get_hash_memory_limit() / 2 / Max(ndims, 1), 4096), MaxAllocSize);
}

static uint64
star_budget(const SiftAggExt *x)
{
	return sift_agg_star_budget(x->ndims);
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
	r->budget = star_budget(x);
	r->passes = 1;
	for (int d = 0; d < x->ndims; d++)
	{
		r->ps[d] = children[d];
		r->leaves[d] = sift_agg_dim_leaves(children[d], cx);
		r->nparts[d] = r->nchunks[d] = 1;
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

/* How a cell of a column of a dimension is read, resolved once a read: its class, its type and, for a type no native vector holds, the length of the type (-1: a varlena) */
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
	TypeCacheEntry *range_tc;	/* SAGG_J_RANGE_SMALL: the range type of the key */
} StarRead;

/* the bytes of a datum of a type no native vector holds and that is passed by reference: the whole value, in the memory of the row */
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

/* the bytes a value of an SSC_INT payload column of the type takes in a dense table: those int_of reads */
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

	return (StarCell) {.cls = cls,.typid = typid,.native = native,.typlen = native ? 0 : get_typlen(typid)};
}

static void
shape_of(const SiftAggExt *x, int d, uint64 budget, SiftStarShape *sh)
{
	const SiftAggXDim *xd = &x->dim[d];

	*sh = (SiftStarShape) {.mode = xd->mode,.nkeys = xd->nkeys,.npay = xd->npay,.budget = budget,.lo_inc = true,.hi_inc = true,.on = x->on[d] != NIL,.sparse = xd->sparse};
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

/* The period a range column holds, as the inclusive int64 bounds of its elements: the row of an empty or NULL range is no period, and its first key is its lower bound (the one key a period dimension has) */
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

/*
 * The cells of the row of the plan the keys and payload columns are, in the memory of the row; false when the row is not of the part. A row of a NULL key joins nothing: it is taken only when
 * nulls asks for those rows of a dimension a RIGHT or FULL join keeps (counted in r->nulls when passed over), which the end of a pass sends to the output without holding them in its table.
 */
static bool
take_row(SiftAggStarRun *r, int d, const StarRead *rd, TupleTableSlot *slot, uint32 nparts, uint32 part, bool nulls, SiftStarRow *row)
{
	const SiftAggXDim *xd = &r->x->dim[d];
	bool		anynull = false;

	for (int k = 0; k < xd->nkeys; k++)
	{
		bool		isnull;
		const Datum v = slot_getattr(slot, xd->kcol[k], &isnull);

		if (sift_star_period(xd->mode))
			take_period(xd, rd->range_tc, v, isnull, row);
		else
			put_cell(&rd->key[k], v, isnull, &row->key_i[k], &row->key_p[k], &row->key_len[k], &row->key_null[k]);
		anynull |= isnull;
	}
	r->nulls += anynull && !nulls && sift_star_preserves_dim(rd->shape.mode);
	if (anynull != nulls)
		return false;
	if (!nulls && nparts > 1 && sift_star_row_part(&rd->shape, row, nparts) != part)
		return false;
	for (int c = 0; c < xd->npay; c++)
	{
		bool		isnull;
		const Datum v = slot_getattr(slot, xd->pcol[c], &isnull);

		put_cell(&rd->pay[c], v, isnull, &row->pay_i[c], &row->pay_p[c], &row->pay_len[c], &row->pay_null[c]);
	}
	return true;
}

static TupleTableSlot *
next_row(SiftAggStarRun *r, int d)
{
	MemoryContext old = MemoryContextSwitchTo(r->qcx);
	TupleTableSlot *slot = r->leaves[d] != NULL ? sift_agg_dim_leaves_next(r->leaves[d]) : ExecProcNode(r->ps[d]);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
rewind_dim(SiftAggStarRun *r, int d)
{
	if (r->read[d] && r->leaves[d] != NULL)
		sift_agg_dim_leaves_close(r->leaves[d]);
	else if (r->read[d])
	{
		MemoryContext old = MemoryContextSwitchTo(r->qcx);

		ExecReScan(r->ps[d]);
		MemoryContextSwitchTo(old);
	}
	r->read[d] = true;
	r->nulls = 0;
}

/* The next row of the plan of dimension d that is of the part, or with nulls of a NULL key (its cells in the memory of the row, until the next call): false at the end */
static bool
next_taken(SiftAggStarRun *r, int d, const StarRead *rd, uint32 nparts, uint32 part, bool nulls, SiftStarRow *row)
{
	TupleTableSlot *slot;

	while ((slot = next_row(r, d)) != NULL && !TupIsNull(slot))
	{
		MemoryContext old;
		bool		keep;

		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(r->rowcx);
		old = MemoryContextSwitchTo(r->rowcx);
		*row = (SiftStarRow) {0};
		keep = take_row(r, d, rd, slot, nparts, part, nulls, row);
		MemoryContextSwitchTo(old);
		if (keep)
			return true;
	}
	return false;
}

static bool
part_row(SiftAggStarRun *r, int d, const StarRead *rd, uint32 nparts, uint32 part, SiftStarRow *row)
{
	return next_taken(r, d, rd, nparts, part, false, row);
}

/* The pass of the distinct keys of the part: the last chunk of a keyed dimension */
static bool
keys_pass(const SiftAggStarRun *r, int d)
{
	return r->keyed[d] && r->chunk[d] + 1 == r->nchunks[d];
}

/*
 * How the table of the pass joins: as the statement says, but a keyed dimension joins the rows of each chunk as an inner join (a right one when it keeps its own rows), and its keys, in the last pass,
 * as a semi join (semi) or an anti join (left, full, anti: the fact rows of a key no row of the part has, which an outer join keeps with a NULL dimension side)
 */
static SiftAggJoinMode
pass_mode(const SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	if (!r->keyed[d])
		return mode;
	if (keys_pass(r, d))
		return mode == SAGG_J_SEMI_EQUI ? SAGG_J_SEMI_EQUI : SAGG_J_ANTI_EQUI;
	return sift_star_preserves_dim(mode) ? SAGG_J_RIGHT_EQUI : SAGG_J_INNER_EQUI;
}

/* Reads the plan of the dimension into its table: the rows [from, to) of the part of its keys, or its distinct keys in the keys pass; false when they do not fit the budget */
static bool
read_dim(SiftAggStarRun *r, int d, uint32 nparts, uint32 part, uint32 from, uint32 to, uint64 budget)
{
	StarRead	sh;
	SiftStarDim *dim = &r->dim[d];
	SiftStarRow row;
	bool		fits = true;
	const bool	keys = keys_pass(r, d);
	uint32		at = 0;

	read_of(r->x, d, budget, &sh);
	sh.shape.mode = pass_mode(r, d);
	rewind_dim(r, d);
	sift_star_dim_init(dim, &sh.shape);
	while (fits && at < to && part_row(r, d, &sh, nparts, part, &row))
		if (at++ >= from)
			fits = keys ? sift_star_dim_add_key(dim, &row) : sift_star_dim_add(dim, &row);
	if (fits)
		sift_star_dim_finish(dim);
	dim->nnull = r->nulls;
	return fits;
}

/* The rows of a part that no number of parts makes smaller (many rows of one key) in the chunks that each fit: the first row of each */
static void
plan_chunks(SiftAggStarRun *r, int d, uint32 nparts, uint32 part)
{
	StarRead	sh;
	SiftStarDim dim;
	SiftStarRow row;
	uint32		cap = 8,
				at = 0;

	read_of(r->x, d, r->budget, &sh);
	rewind_dim(r, d);
	if (r->cstart[d] != NULL)
		pfree(r->cstart[d]);
	r->cstart[d] = palloc(sizeof(uint32) * cap);
	r->cstart[d][0] = 0;
	r->nchunks[d] = 1;
	sift_star_dim_init(&dim, &sh.shape);
	while (part_row(r, d, &sh, nparts, part, &row))
	{
		if (!sift_star_dim_add(&dim, &row))
		{
			if (r->nchunks[d] == cap)
				r->cstart[d] = repalloc(r->cstart[d], sizeof(uint32) * (cap *= 2));
			r->cstart[d][r->nchunks[d]++] = at;
			sift_star_dim_free(&dim);
			sift_star_dim_init(&dim, &sh.shape);
			if (!sift_star_dim_add(&dim, &row))
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a row of a dimension of the star join does not fit one allocation"),
								errhint("Run the statement with sift.enable_agg = off.")));
		}
		at++;
	}
	sift_star_dim_free(&dim);
}

/* The rows of the chunk in hand among those of the part (the keys pass reads them all) */
static uint32
chunk_from(const SiftAggStarRun *r, int d)
{
	return r->nchunks[d] > 1 && !keys_pass(r, d) ? r->cstart[d][r->chunk[d]] : 0;
}

static uint32
chunk_to(const SiftAggStarRun *r, int d)
{
	return r->nchunks[d] - r->keyed[d] > r->chunk[d] + 1 ? r->cstart[d][r->chunk[d] + 1] : UINT32_MAX;
}

/* The join keeps the fact rows of the keys the dimension has (semi) or has not (anti, and the fact side of a left or full join), whatever its rows */
static bool
joins_keys(SiftAggJoinMode mode)
{
	return mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI || sift_star_keeps_fact(mode);
}

/*
 * The passes of a part that no number of parts makes smaller: the chunks of its rows that each fit, each matched by every fact row of the part (a right or full join sends the rows of the chunk
 * no fact row matched at the end of its pass), then for a join of the keys the distinct keys of the part (a semi or anti join needs those alone). The keys tell which fact row matches a row only
 * when the condition is the keys: a range join, or a join of the keys with a condition on the pairs, is not read in chunks.
 */
static void
chunk_dim(SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	if (!sift_star_chunks(mode, r->x->on[d] != NIL))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a dimension of a star join does not fit work_mem and no chunks of it answer the join"),
						errdetail("A range semi or anti join, or an outer, semi or anti join with a condition on its pairs, is not read in chunks."), errhint("Increase work_mem.")));
	r->keyed[d] = joins_keys(mode);
	r->nchunks[d] = 0;
	if (mode != SAGG_J_SEMI_EQUI && mode != SAGG_J_ANTI_EQUI)
		plan_chunks(r, d, r->nparts[d], r->part[d]);
	r->nchunks[d] += r->keyed[d];
	r->chunk[d] = 0;
}

static void
free_dim(SiftAggStarRun *r, int d)
{
	if (r->have[d] && !r->kept[d] && !r->shared[d])
		sift_star_dim_free(&r->dim[d]);
	r->have[d] = r->kept[d] = r->shared[d] = false;
}

/* The table of dimension d as a statement before it kept it, when the table it was read from is still the one */
static bool
find_kept(SiftAggStarRun *r, int d)
{
	SiftStarShape sh;

	shape_of(r->x, d, r->budget, &sh);
	r->dc[d] = sift_dimcache_try(r->ps[d], &r->x->dim[d], &sh, r->cx);
	if (r->dc[d] == NULL || !sift_dimcache_find(r->dc[d], r->budget, &r->dim[d]))
		return false;
	r->have[d] = r->kept[d] = true;
	r->hits++;
	return true;
}

/* Reads dimension d for the pass; in the first pass, with the classes of keys it needs to fit, or as the cache holds it when it need not be read. A table that fits whole and is not kept for later statements is the statement's: a node that joins the same relation takes it */
static void
build_dim(SiftAggStarRun *r, int d, uint32 pass)
{
	MemoryContext old = MemoryContextSwitchTo(r->cx);
	bool		settled = false;

	free_dim(r, d);
	r->dc[d] = NULL;
	if (pass == 0 && r->fact.ops != NULL)
		r->found[d] = sift_agg_found_open(&r->fact, r->x, d, r->ps[d], r->cx, &r->fstats);
	if (r->found[d] != NULL)
	{
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	if (pass == 0 && r->nparts[d] == 1 && find_kept(r, d))
	{
		r->bytes = Max(r->bytes, r->dim[d].bytes);
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	do
	{
		const bool	keep = pass == 0 && r->nparts[d] == 1 && r->dc[d] != NULL;
		SiftStarShape sh;
		bool		hit = false;
		SiftAggSharedDim *share = NULL;
		bool		fits,
					small,
					last,
					whole = true;

		if (!keep && pass == 0 && r->nparts[d] == 1)
		{
			shape_of(r->x, d, r->budget, &sh);
			share = sift_agg_shared_dim_open(r->ps[d], &r->x->dim[d], &sh, &r->dim[d], &hit);
		}
		if (hit)
		{
			r->shared[d] = true;
			r->nshared++;
			break;
		}
		if (keep)
			MemoryContextSwitchTo(sift_dimcache_read_cx(r->dc[d]));
		else if (share != NULL)
			MemoryContextSwitchTo(sift_agg_shared_dim_cx(share));
		fits = read_dim(r, d, r->nparts[d], r->part[d], chunk_from(r, d), chunk_to(r, d), r->budget);
		MemoryContextSwitchTo(r->cx);
		small = fits && (r->nparts[d] == 1 || r->dim[d].bytes <= r->budget / 2);
		last = small || pass > 0 || r->nparts[d] >= STAR_MAX_PARTS || !sift_star_parts_split(&r->dim[d].shape) ||
			!sift_star_dim_splits(&r->dim[d], r->nparts[d] * 2);
		if (!fits && last)
		{
			whole = false;
			sift_star_dim_free(&r->dim[d]);
			if (share != NULL)
				sift_agg_shared_dim_abort(share);
			share = NULL;
			if (!keys_pass(r, d))
			{
				chunk_dim(r, d);
				fits = read_dim(r, d, r->nparts[d], r->part[d], chunk_from(r, d), chunk_to(r, d), r->budget);
			}
			if (!fits)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the keys of a dimension of a star join do not fit work_mem"),
								errhint("Increase work_mem.")));
		}
		settled = fits && last;
		if (keep && fits && whole)
		{
			r->built++;
			r->kept[d] = sift_dimcache_keep(r->dc[d], &r->dim[d]);
		}
		else if (settled && share != NULL)
		{
			sift_agg_shared_dim_publish(share, &r->dim[d]);
			r->shared[d] = true;
		}
		if (settled)
			continue;
		sift_star_dim_free(&r->dim[d]);
		if (share != NULL)
			sift_agg_shared_dim_abort(share);
		r->nparts[d] *= 2;
		r->part[d] = 0;
	} while (!settled);
	r->have[d] = true;
	r->dirty[d] = false;
	r->bytes = Max(r->bytes, r->dim[d].bytes);
	MemoryContextSwitchTo(old);
}

/* the bytes of strings a row of width bytes puts in the arena of the table: each string is aligned */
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
	SiftStarShape sh = {.mode = mode,.nkeys = 1,.npay = npay,.budget = budget,.lo_inc = true,.hi_inc = true};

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
	const uint64 budget = star_budget(x);
	SiftStarShape sh;
	double		parts = 2,
				strs,
				bytes;

	shape_of(x, d, budget, &sh);
	strs = str_bytes(&sh, width);
	bytes = x->dim[d].span > 0 ? sift_star_dense_est(&sh, rows, x->dim[d].span, strs) : -1;
	if (bytes < 0)
		bytes = sift_star_table_est(&sh, rows, strs);
	*passes = 1;
	if (bytes <= budget)
		return 1;
	if (!sift_star_parts_split(&sh))
	{
		const bool	chunks = sift_star_chunks(sh.mode, sh.on);

		*passes = chunks ? ceil(bytes / budget) : 1;
		return 2 + (chunks ? *passes : 0);
	}
	while (parts < STAR_MAX_PARTS && sift_star_table_est(&sh, rows / parts, strs) > budget / 2)
		parts *= 2;
	*passes = parts;
	return log2(parts) + parts;
}

/* The pass sends the rows of a NULL key of preserved dimension d: the one of its first chunk of part 0, when its read passed over such rows or stopped short of the end of its plan (a chunk) */
static bool
streams_nulls(const SiftAggStarRun *r, int d)
{
	return sift_star_preserves_dim(r->x->dim[d].mode) && r->found[d] == NULL && r->part[d] == 0 && r->chunk[d] == 0 && (r->dim[d].nnull > 0 || r->nchunks[d] > 1);
}

/* The odometer of the passes: the chunks of the part of a dimension, then its parts, then the next dimension's. The chunks of a part are known when it is read */
static bool
next_pass(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (r->chunk[d] + 1 < r->nchunks[d])
		{
			r->chunk[d]++;
			r->dirty[d] = true;
			return true;
		}
		if (r->part[d] + 1 < r->nparts[d])
		{
			r->part[d]++;
			r->chunk[d] = 0;
			r->nchunks[d] = 1;
			r->keyed[d] = false;
			r->dirty[d] = true;
			return true;
		}
		if (r->part[d] != 0 || r->chunk[d] != 0)
			r->dirty[d] = true;
		r->part[d] = r->chunk[d] = 0;
		r->nchunks[d] = 1;
		r->keyed[d] = false;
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
	bool		preserves = false;
	int			split = 0;

	if (pass == 0)
		for (int d = 0; d < r->x->ndims; d++)
		{
			r->part[d] = r->chunk[d] = 0;
			r->nchunks[d] = 1;
			r->keyed[d] = false;
			r->dirty[d] = true;
		}
	else if (!next_pass(r))
		return SSO_DONE;
	r->passes = pass + 1;
	r->scans_left = scans;
	for (int d = 0; d < r->x->ndims; d++)
		if (r->dirty[d])
			build_dim(r, d, pass);
	sift_mem_used(&r->mt);
	for (int d = 0; d < r->x->ndims; d++)
	{
		split += r->nparts[d] > 1 || r->nchunks[d] > 1;
		preserves |= sift_star_preserves_dim(r->x->dim[d].mode);
	}
	if (split > 1)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("more than one star join dimension exceeded its work_mem budget"),
						errhint("Increase work_mem or run the statement with sift.enable_agg = off.")));
	for (int d = 0; d < r->x->ndims; d++)
		if (r->found[d] == NULL && r->dim[d].nrows == 0 && (((r->x->dim[d].mode == SAGG_J_RIGHT_EQUI || sift_star_only_marks(r->x->dim[d].mode)) && !streams_nulls(r, d)) || r->x->dim[d].mode == SAGG_J_RANGE_RIGHT))
			return SSO_EMPTY;
	return !preserves && sift_agg_star_joins_none(r) ? SSO_EMPTY : SSO_SCAN;
}

/* The rows of a NULL key of preserved dimension d, read from its plan in tables of a budget each, come out as rows no fact row matched */
static void
stream_nulls(SiftAggStarRun *r, int d, SiftAggPipe *p)
{
	MemoryContext cx = sift_mem_allocset_create(r->cx, "sift agg star NULL keys");
	MemoryContext old = MemoryContextSwitchTo(cx);
	StarRead	rd;
	SiftStarDim batch;
	SiftStarRow row;
	bool		more;

	read_of(r->x, d, r->budget, &rd);
	rewind_dim(r, d);
	sift_star_dim_init(&batch, &rd.shape);
	do
	{
		more = next_taken(r, d, &rd, 1, 0, true, &row);
		if (more && sift_star_dim_add(&batch, &row))
			continue;
		sift_star_dim_finish(&batch);
		MemoryContextSwitchTo(old);
		sift_agg_pipe_unmatched(p, d, &batch);
		MemoryContextSwitchTo(cx);
		MemoryContextReset(cx);
		sift_star_dim_init(&batch, &rd.shape);
		if (more && !sift_star_dim_add(&batch, &row))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a row of a dimension of the star join does not fit one allocation"),
							errhint("Run the statement with sift.enable_agg = off.")));
	} while (more);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

void
sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p)
{
	if (--r->scans_left > 0)
		return;
	for (int d = 0; d < r->x->ndims; d++)
		if (streams_nulls(r, d))
			stream_nulls(r, d, p);
	sift_agg_pipe_finish(p);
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
		if (r->nparts[d] > 1 || r->nchunks[d] > 1 || streams_nulls(r, d))
			return false;
	return true;
}

/* The tables as one block: the offset of each from the start and whether the found flags answer it, then each table flat (agg/star/flat.c), or the answer of the flags (agg/join/found.h) */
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
		r->nparts[d] = r->nchunks[d] = 1;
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

/* the inner and semi dimensions whose keys filter the fact rows: those ahead of the first RIGHT or FULL one, which marks its rows by the fact rows the others keep */
static bool
filters_fact(const SiftAggStarRun *r, int d)
{
	for (int e = 0; e <= d; e++)
		if (sift_star_preserves_dim(r->x->dim[e].mode))
			return false;
	return r->found[d] == NULL && (r->x->dim[d].mode == SAGG_J_INNER_EQUI || r->x->dim[d].mode == SAGG_J_SEMI_EQUI);
}

int
sift_agg_star_elem_pushes(const SiftAggStarRun *r, int *elem, const SiftStarDim **dim, int *key, SiftStarPush *push)
{
	int			n = 0;

	for (int d = 0; d < r->x->ndims; d++)
		for (int k = 0; filters_fact(r, d) && k < r->x->dim[d].nkeys; k++)
			if (r->x->dim[d].fsrc[k] == SAGG_SRC_ELEM && r->x->dim[d].kx[k] == 0 && (push[n] = sift_star_push(&r->dim[d], k)).kind != SSP_NONE)
			{
				elem[n] = r->x->dim[d].fslot[k];
				dim[n] = &r->dim[d];
				key[n++] = k;
			}
	return n;
}

void
sift_agg_star_add_key_filters(SiftAggStarRun *r, uint32 columns)
{
	r->key_filters += columns;
}

ScanKey
sift_agg_star_scan_keys(SiftAggStarRun *r, Relation index, ScanKey keys, int nkeys, uint32 in_max, int *n)
{
	ScanKey		out = palloc(((Size) nkeys + 3 * SIFT_STAR_MAX_KEYS * r->x->ndims) * sizeof(ScanKeyData));
	Bitmapset  *filtered = NULL;

	if (nkeys > 0)
		memcpy(out, keys, nkeys * sizeof(ScanKeyData));
	*n = nkeys;
	for (int d = 0; d < r->x->ndims; d++)
	{
		const SiftAggXDim *xd = &r->x->dim[d];

		for (int k = 0; filters_fact(r, d) && k < xd->nkeys; k++)
			if (xd->fsrc[k] == SAGG_SRC_ATTR && xd->kx[k] == 0 && sift_agg_star_push_keys(xd, &r->dim[d], k, index, in_max, out, n))
				filtered = bms_add_member(filtered, xd->fatt[k]);
	}
	r->key_filters = (uint32) bms_num_members(filtered);
	return out;
}

void
sift_agg_star_close(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (r->leaves[d] != NULL)
			sift_agg_dim_leaves_close(r->leaves[d]);
		free_dim(r, d);
		r->dc[d] = NULL;
		r->found[d] = NULL;
		r->cstart[d] = NULL;
		r->nchunks[d] = 1;
		r->keyed[d] = false;
	}
	MemoryContextReset(r->cx);
	sift_mem_release_os(r->bytes);
}
