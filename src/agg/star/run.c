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
#include "agg/star/first_row.h"
#include "agg/star/keys.h"
#include "agg/star/leaves.h"
#include "agg/star/run.h"
#include "agg/star/cost.h"
#include "core/memtrack.h"

#define STAR_MAX_PARTS	(1 << 16)

struct SiftAggStarRun
{
	const SiftAggExt *x;
	SiftAggFirstRow *first;		/* the fact rows PostgreSQL reads when a dimension has no row (agg/star/first_row.h) */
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
	uint32		chunk[SIFT_STAR_MAX_DIMS];
	bool		chunk_more[SIFT_STAR_MAX_DIMS];	/* streaming chunks of part[d]: more rows remain in the open cursor or pend_row[d] */
	bool		keyed[SIFT_STAR_MAX_DIMS];	/* a chunked outer, semi or anti dim also runs a distinct-keys pass */
	bool		in_keys[SIFT_STAR_MAX_DIMS];	/* currently on the distinct-keys pass of chunked part[d] */
	bool		has_pending[SIFT_STAR_MAX_DIMS];	/* one overflow row held in pend_row[d] / pend_cx[d] */
	uint32		nulls_seen[SIFT_STAR_MAX_DIMS];	/* NULL-key rows skipped across a chunk stream of part 0 */
	SiftStarRow pend_row[SIFT_STAR_MAX_DIMS];
	MemoryContext pend_cx[SIFT_STAR_MAX_DIMS];
	bool		dirty[SIFT_STAR_MAX_DIMS];	/* the part or chunk of the pass is not the one the table holds */
	uint32		passes;
	uint32		nulls;			/* the rows of a NULL key the read of a dimension in hand passed over (take_row) */
	uint32		key_filters;	/* the columns of the fact table the keys of a dimension filtered in its last scan (sift_agg_star_scan_keys) */
	uint32		scans_left;		/* the scans of the fact table the pass still has to read */
	uint64		budget;			/* total hash_mem/2 budget shared dynamically across dimensions */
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
sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, SiftAggFirstRow *first, MemoryContext cx)
{
	SiftAggStarRun *r = MemoryContextAllocZero(cx, sizeof(SiftAggStarRun));

	r->x = x;
	r->first = first;
	r->qcx = cx;
	r->cx = sift_mem_allocset_create(cx, "sift agg star dimensions");
	r->rowcx = sift_mem_allocset_create(cx, "sift agg star row");
	sift_mem_init(&r->mt, "agg_lookup", r->cx, false, SIFT_BUDGET_HASH_MEM, 1, 2);
	r->budget = Max((uint64) get_hash_memory_limit() / 2, (uint64) 4096 * Max(x->ndims, 1));
	r->passes = 1;
	for (int d = 0; d < x->ndims; d++)
	{
		r->ps[d] = children[d];
		r->leaves[d] = children[d] != NULL ? sift_agg_dim_leaves(children[d], cx) : NULL;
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
	bool		keep = false;

	while (!keep && (slot = next_row(r, d)) != NULL && !TupIsNull(slot))
	{
		MemoryContext old;

		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(r->rowcx);
		old = MemoryContextSwitchTo(r->rowcx);
		*row = (SiftStarRow) {0};
		keep = take_row(r, d, rd, slot, nparts, part, nulls, row);
		MemoryContextSwitchTo(old);
	}
	return keep;
}

static void
row_too_big(void)
{
	ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a row of a dimension of the star join does not fit one allocation"),
					errhint("Run the statement with sift.enable_agg = off.")));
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
	if (r->in_keys[d])
		return mode == SAGG_J_SEMI_EQUI ? SAGG_J_SEMI_EQUI : SAGG_J_ANTI_EQUI;
	return sift_star_preserves_dim(mode) ? SAGG_J_RIGHT_EQUI : SAGG_J_INNER_EQUI;
}

/* Copy the single overflow row that ended a chunk so the next chunk resumes without rewinding */
static void
save_pending(SiftAggStarRun *r, int d, const SiftStarShape *sh, const SiftStarRow *row)
{
	MemoryContext old;

	r->pend_cx[d] = r->pend_cx[d] ? (MemoryContextReset(r->pend_cx[d]), r->pend_cx[d]) : sift_mem_allocset_create(r->cx, "sift agg star pending");
	old = MemoryContextSwitchTo(r->pend_cx[d]);
	r->pend_row[d] = *row;
	for (int k = 0; k < sh->nkeys; k++)
		if (sh->kcls[k] == SSC_STR && !row->key_null[k] && row->key_len[k] > 0)
			r->pend_row[d].key_p[k] = memcpy(palloc(row->key_len[k]), row->key_p[k], row->key_len[k]);
	for (int c = 0; c < sh->npay; c++)
		if (sh->pcls[c] == SSC_STR && !row->pay_null[c] && row->pay_len[c] > 0)
			r->pend_row[d].pay_p[c] = memcpy(palloc(row->pay_len[c]), row->pay_p[c], row->pay_len[c]);
	MemoryContextSwitchTo(old);
	r->has_pending[d] = true;
}

/* Reads the plan of the dimension into its table (whole part, distinct keys, or one streamed chunk); false when non-chunked read exceeds budget */
static bool
read_dim(SiftAggStarRun *r, int d, uint32 nparts, uint32 part, uint64 budget, bool chunked, bool rewind)
{
	StarRead	sh;
	SiftStarDim *dim = &r->dim[d];
	SiftStarRow row;
	bool		fits = true;

	read_of(r->x, d, budget, &sh);
	sh.shape.mode = pass_mode(r, d);
	if (rewind)
	{
		rewind_dim(r, d);
		r->has_pending[d] = false;
		r->nulls_seen[d] = 0;
	}
	sift_star_dim_init(dim, &sh.shape);
	if (chunked)
	{
		if (r->has_pending[d] && !(r->has_pending[d] = false, sift_star_dim_add(dim, &r->pend_row[d])))
			row_too_big();
		r->chunk_more[d] = false;
		while (next_taken(r, d, &sh, nparts, part, false, &row))
		{
			r->nulls_seen[d] += r->nulls;
			r->nulls = 0;
			if (!sift_star_dim_add(dim, &row))
			{
				if (dim->nrows == 0)
					row_too_big();
				save_pending(r, d, &sh.shape, &row);
				r->chunk_more[d] = true;
				break;
			}
		}
		r->nulls_seen[d] += r->nulls;
		r->nulls = 0;
		sift_star_dim_finish(dim);
		dim->nnull = r->nulls_seen[d];
		return true;
	}
	while (fits && next_taken(r, d, &sh, nparts, part, false, &row))
		fits = r->in_keys[d] ? sift_star_dim_add_key(dim, &row) : sift_star_dim_add(dim, &row);
	if (fits)
		sift_star_dim_finish(dim);
	dim->nnull = r->nulls;
	return fits;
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

/* Reads dimension d for the pass; in the first pass, with the classes of keys it needs to fit, or as the cache holds it when it need not be read. A table that fits whole and is not kept for later statements is the statement's: a node that joins the same relation takes it */
static void
build_dim(SiftAggStarRun *r, int d, uint32 pass)
{
	MemoryContext old = MemoryContextSwitchTo(r->cx);
	const uint64 budget = dim_budget(r, d);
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
	if (r->chunk[d] > 0 || r->in_keys[d])
	{
		if (!read_dim(r, d, r->nparts[d], r->part[d], budget, !r->in_keys[d], r->in_keys[d]))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the keys of a dimension of a star join do not fit work_mem"),
							errhint("Increase work_mem.")));
		r->have[d] = true;
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	if (pass == 0 && r->nparts[d] == 1 && find_kept(r, d, budget))
	{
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
			shape_of(r->x, d, budget, &sh);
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
		fits = read_dim(r, d, r->nparts[d], r->part[d], budget, false, true);
		MemoryContextSwitchTo(r->cx);
		small = fits && (r->nparts[d] == 1 || r->dim[d].bytes <= budget / 2);
		last = small || pass > 0 || r->nparts[d] >= STAR_MAX_PARTS || !sift_star_parts_split(&r->dim[d].shape) ||
			!sift_star_dim_splits(&r->dim[d], r->nparts[d] * 2);
		if (!fits && last)
		{
			const SiftAggJoinMode mode = r->x->dim[d].mode;

			whole = false;
			sift_star_dim_free(&r->dim[d]);
			if (share != NULL)
				sift_agg_shared_dim_abort(share);
			share = NULL;
			if (!sift_star_chunks(mode, r->x->on[d] != NIL))
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a dimension of a star join does not fit work_mem and no chunks of it answer the join"),
								errdetail("A range semi, anti or left join, or an outer, semi or anti join with a condition on its pairs, is not read in chunks."), errhint("Increase work_mem.")));
			r->keyed[d] = mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI || sift_star_keeps_fact(mode);
			r->chunk[d] = 0;
			r->in_keys[d] = mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI;
			fits = read_dim(r, d, r->nparts[d], r->part[d], budget, !r->in_keys[d], true);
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

/* The pass sends the rows of a NULL key of preserved dimension d once the last row chunk of part 0 reached EOF */
static bool
streams_nulls(const SiftAggStarRun *r, int d)
{
	return sift_star_preserves_dim(r->x->dim[d].mode) && r->found[d] == NULL && r->part[d] == 0 && !r->chunk_more[d] && !r->in_keys[d] && r->dim[d].nnull > 0;
}

/* dimension d starts at the first chunk of the part: read again when reread */
static void
reset_dim(SiftAggStarRun *r, int d, uint32 part, bool reread)
{
	r->dirty[d] |= reread;
	r->part[d] = part;
	r->chunk[d] = 0;
	r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = r->has_pending[d] = false;
	r->nulls_seen[d] = 0;
}

/* The odometer of the passes: streamed chunks of a part, its distinct-keys pass, its parts, then the next dimension's */
static bool
next_pass(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]))
		{
			r->in_keys[d] |= !r->chunk_more[d];
			r->chunk[d]++;
			r->dirty[d] = true;
			return true;
		}
		if (r->part[d] + 1 < r->nparts[d])
		{
			reset_dim(r, d, r->part[d] + 1, true);
			return true;
		}
		reset_dim(r, d, 0, r->part[d] != 0 || r->chunk[d] != 0 || r->in_keys[d]);
	}
	return false;
}

/* the passes read dimension d again, in parts, chunks or a pass of its keys: the rows of the table of a pass no fact row matched are known at its end, those of a dimension read once at the last pass */
static bool
dim_split(const SiftAggStarRun *r, int d)
{
	return r->nparts[d] > 1 || r->chunk[d] > 0 || r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]);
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
	if (r->found[d] != NULL)
		*col = sift_agg_found_col(r->found[d]);
	return r->found[d] != NULL;
}

const SiftAggFoundStats *
sift_agg_star_found_stats(const SiftAggStarRun *r)
{
	return &r->fstats;
}

bool
sift_agg_star_joins_none(const SiftAggStarRun *r)
{
	for (int d = 0; r->x->empty_reads != SAGG_EMPTY_ALL && d < r->x->ndims && !sift_star_preserves_dim(r->x->dim[d].mode); d++)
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
	uint64		live = 0;

	if (pass == 0)
		for (int d = 0; d < r->x->ndims; d++)
			reset_dim(r, d, 0, true);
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
		live += r->have[d] ? r->dim[d].bytes : 0;
		split += dim_split(r, d);
		preserves |= sift_star_preserves_dim(r->x->dim[d].mode);
	}
	r->bytes = Max(r->bytes, live);
	if (split > 1 && preserves)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("more than one star join dimension exceeded its work_mem budget"),
						errhint("Increase work_mem or run the statement with sift.enable_agg = off.")));
	for (int d = 0; d < r->x->ndims; d++)
		if (r->found[d] == NULL && r->dim[d].nrows == 0 && (r->x->dim[d].mode == SAGG_J_RIGHT_EQUI || r->x->dim[d].mode == SAGG_J_RANGE_RIGHT || sift_star_only_marks(r->x->dim[d].mode)) && !streams_nulls(r, d))
			return sift_agg_first_row_open(r->x, r->first);
	return !preserves && sift_agg_star_joins_none(r) ? sift_agg_first_row_open(r->x, r->first) : SSO_SCAN;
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

	read_of(r->x, d, dim_budget(r, d), &rd);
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
			row_too_big();
	} while (more);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

void
sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p)
{
	bool		last = true;

	if (--r->scans_left > 0)
		return;
	for (int d = 0; d < r->x->ndims; d++)
		last &= !r->chunk_more[d] && (!r->keyed[d] || r->in_keys[d]) && r->part[d] + 1 >= r->nparts[d];
	p->held = 0;
	for (int d = 0; d < r->x->ndims; d++)
		if (!last && !dim_split(r, d))
			p->held |= UINT32_C(1) << d;
		else if (streams_nulls(r, d))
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
		if (r->nparts[d] > 1 || r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]) || streams_nulls(r, d))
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
		r->nparts[d] = 1;
		r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = r->has_pending[d] = r->dirty[d] = false;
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
	return *hits + *built > 0;
}

/* the inner and semi dimensions whose keys filter the fact rows: those ahead of the first RIGHT or FULL one, which marks its rows by the fact rows the others keep, when no qual of the fact table may raise */
static bool
filters_fact(const SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	for (int e = 0; e <= d; e++)
		if (sift_star_preserves_dim(r->x->dim[e].mode))
			return false;
	return r->found[d] == NULL && !r->x->quals_first && (mode == SAGG_J_INNER_EQUI || mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_RANGE_SMALL || mode == SAGG_J_RANGE_SEMI);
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
		free_dim(r, d);
		r->dc[d] = NULL;
		r->found[d] = NULL;
		r->pend_cx[d] = NULL;
		reset_dim(r, d, 0, true);
	}
	MemoryContextReset(r->cx);
	sift_mem_release_os(r->bytes);
}
