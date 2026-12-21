/*
 * agg/star/star.h - the small relations a scan of Sift Aggregate joins to its fact rows before it groups them: each (a dimension) is read whole into a table of columns and a hash index (or, one
 * unique integer key that spans few more values than it has rows, its payload by key: agg/star/dense.h), then the
 * 2048-row batches of the fact table probe it. An inner, a left, a semi and an anti join on one to four equalities of integer, date, timestamp or text columns, and the join of a range of the
 * fact (recorded_on BETWEEN lo AND hi) with the rows of a table of periods, which one fact row may match more than once.
 *
 * A key whose dimension rows are all different (unique_keys) is answered by one lookup a row and a gather of the payload columns into the vectors of the batch; any other join is expanded to
 * the pairs of (fact row, dimension row), at most a batch of them at a time, which the cursor resumes. A key with a NULL is never equal to another: the rows of the dimension that have one are
 * not in the index, a fact row that has one finds no match. The dimension also tells what it proves of the fact scan (sift_star_push): the exact keys of a short list, the range of a longer one;
 * the distinct integers of a first key stay exact, sorted, as long as they fit the budget the table leaves (sift_star_keep_exact), however many they are.
 *
 * Portable: only core/host.h and agg/vec.h. The reading of a PlanState into a dimension, the planner and the executor node are in agg/star/plan.c and exec.c.
 */
#ifndef SIFT_AGG_STAR_STAR_H
#define SIFT_AGG_STAR_STAR_H

#include "core/host.h"

#include "agg/vec.h"

#define SIFT_STAR_MAX_DIMS		16
#define SIFT_STAR_MAX_KEYS		8
#define SIFT_STAR_MAX_PAY		16
#define SIFT_STAR_EXACT_MAX		1024	/* default key-list cap when budget is unset; scaled from budget by sift_star_exact_max() */
#define SIFT_STAR_EXACT_KEY_BYTES	(2 * sizeof(int64))	/* a key of SiftStarDim.exact: on the table, and in the push of a scan of the fact table (agg/star/keys.h) */
#define SIFT_STAR_RANGE_LIST_MAX 16		/* default range-list cap when budget is unset; scaled from budget by sift_star_range_list_max() */

static inline uint32
sift_star_exact_max(uint64 budget)
{
	return budget == 0 ? SIFT_STAR_EXACT_MAX : (uint32) Min(Max(budget / 2048, 64), 65536);
}

static inline int
sift_star_range_list_max(uint64 budget)
{
	return budget == 0 ? SIFT_STAR_RANGE_LIST_MAX : (int) Min(Max(budget / 1024, 64), 4096);
}

typedef enum SiftAggJoinMode
{
	SAGG_J_INNER_EQUI = 1,
	SAGG_J_LEFT_EQUI,
	SAGG_J_SEMI_EQUI,
	SAGG_J_ANTI_EQUI,
	SAGG_J_RANGE_SMALL,
	SAGG_J_RIGHT_EQUI,			/* the dimension is the preserved side: its rows no fact row matched come out once, with a NULL fact side */
	SAGG_J_FULL_EQUI,				/* both sides are preserved */
	SAGG_J_RANGE_SEMI,			/* a semi join of fact.col <@ dim.range: a fact row stays, once, when a period holds it */
	SAGG_J_RANGE_ANTI,			/* its anti join: a fact row stays when no period holds it */
	SAGG_J_RANGE_RIGHT,			/* the periods are the preserved side of fact.col <@ dim.range: a period no fact row falls in comes out once, with a NULL fact side */
	SAGG_J_RIGHT_ANTI,				/* the fact rows are the inner side of an anti join of the dimension: they only mark the rows they match, and the rows no fact row matched come out once */
	SAGG_J_RANGE_LEFT				/* a LEFT join of fact.col <@ dim.range: a fact row no period holds stays, once, with a NULL dimension side */
} SiftAggJoinMode;

/* The dimension is periods a point of the fact row is probed in (fact.col <@ dim.range) */
static inline bool
sift_star_period(SiftAggJoinMode mode)
{
	return mode == SAGG_J_RANGE_SMALL || mode == SAGG_J_RANGE_SEMI || mode == SAGG_J_RANGE_ANTI || mode == SAGG_J_RANGE_RIGHT || mode == SAGG_J_RANGE_LEFT;
}

/* The dimension only filters the fact rows by whether one of its rows matches: a semi or anti join */
static inline bool
sift_star_filters(SiftAggJoinMode mode)
{
	return mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI || mode == SAGG_J_RANGE_SEMI || mode == SAGG_J_RANGE_ANTI;
}

static inline bool
sift_star_anti(SiftAggJoinMode mode)
{
	return mode == SAGG_J_ANTI_EQUI || mode == SAGG_J_RANGE_ANTI;
}

/* The rows of the dimension are kept whether or not a fact row matches them: they are marked as the scan matches them and the ones left come out when it ends (agg/join/lookup.h) */
static inline bool
sift_star_preserves_dim(SiftAggJoinMode mode)
{
	return mode == SAGG_J_RIGHT_EQUI || mode == SAGG_J_FULL_EQUI || mode == SAGG_J_RANGE_RIGHT || mode == SAGG_J_RIGHT_ANTI;
}

/* The fact rows only mark the rows of the dimension they match: the rows the join keeps of it come out when the scan ends, and no pair */
static inline bool
sift_star_only_marks(SiftAggJoinMode mode)
{
	return mode == SAGG_J_RIGHT_ANTI;
}

/* A dimension of no row leaves no fact row: an inner or semi join, by keys or periods */
static inline bool
sift_star_emptied_by_dim(SiftAggJoinMode mode)
{
	return mode == SAGG_J_INNER_EQUI || mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_RANGE_SMALL || mode == SAGG_J_RANGE_SEMI;
}

/* The fact rows that match nothing stay, with a NULL dimension side */
static inline bool
sift_star_keeps_fact(SiftAggJoinMode mode)
{
	return mode == SAGG_J_LEFT_EQUI || mode == SAGG_J_FULL_EQUI || mode == SAGG_J_RANGE_LEFT;
}

static inline bool
sift_star_preserves_only_dim(SiftAggJoinMode mode)
{
	return sift_star_preserves_dim(mode) && !sift_star_keeps_fact(mode);
}

/* A dimension too big for its share of work_mem is read in chunks of its rows (agg/star/run.h): its keys alone tell which fact rows match a row, including inner and right range joins. A range semi, anti or left join (its unmatched fact rows need every period) and a key join that keeps or filters fact rows with an ON condition on the pairs need the whole dimension */
static inline bool
sift_star_chunks(SiftAggJoinMode mode, bool on_pairs)
{
	return mode != SAGG_J_RANGE_SEMI && mode != SAGG_J_RANGE_ANTI && mode != SAGG_J_RANGE_LEFT && !(on_pairs && (sift_star_filters(mode) || sift_star_keeps_fact(mode)));
}

typedef enum SiftStarCls
{
	SSC_INT,					/* int2, int4, int8, date, timestamp, timestamptz, bool: the int64 of the value */
	SSC_F64,					/* the bits of a float8 */
	SSC_STR						/* a string of bytes */
} SiftStarCls;

/* One row for the dimension, as the caller read it: keys and payload by column; a string is a pointer and a length (it is copied) */
typedef struct SiftStarRow
{
	int64		key_i[SIFT_STAR_MAX_KEYS];
	const char *key_p[SIFT_STAR_MAX_KEYS];
	uint32		key_len[SIFT_STAR_MAX_KEYS];
	bool		key_null[SIFT_STAR_MAX_KEYS];
	int64		pay_i[SIFT_STAR_MAX_PAY];	/* an int64, or the bits of a float8 */
	const char *pay_p[SIFT_STAR_MAX_PAY];
	uint32		pay_len[SIFT_STAR_MAX_PAY];
	bool		pay_null[SIFT_STAR_MAX_PAY];
	int64		lo,
				hi;				/* a period dimension: the bounds of the period */
	bool		lo_null,
				hi_null;
} SiftStarRow;

typedef struct SiftStarShape
{
	SiftAggJoinMode mode;
	int			nkeys;
	uint32		null_safe;		/* bit k: key k compares IS NOT DISTINCT FROM (NULL matches NULL) */
	uint32		date_to_ts_mask;	/* bit k: probe key k is DATEOID while dim stores Timestamp usecs */
	uint32		dim_date_to_ts_mask;	/* bit k: dim key k was DATEOID normalized to Timestamp usecs */
	SiftStarCls kcls[SIFT_STAR_MAX_KEYS];
	int			npay;
	SiftStarCls pcls[SIFT_STAR_MAX_PAY];
	uint8		pwidth[SIFT_STAR_MAX_PAY];	/* the bytes of the values of an SSC_INT payload column in a dense table: 1, 2, 4 or 8 (0: 8) */
	bool		on;				/* a condition of the join runs on the pairs (agg/join/lookup.h): sift_star_expand gives the pairs of the keys, whether or not a fact row has one, and the caller keeps the fact rows no pair passes */
	bool		lo_inc;			/* SAGG_J_RANGE_SMALL: the bounds are in the period (BETWEEN) or not (< or >) */
	bool		hi_inc;
	bool		sparse;			/* SiftAggXDim.sparse: no dense form */
	uint32		dense_span;		/* planner-proven dense span (0 when unknown) */
	uint32		est_rows;		/* planner's estimated row count (0 when unknown) */
	uint64		budget;			/* the bytes the table may take: the work_mem a join may use; adding past it fails */
} SiftStarShape;

typedef struct SiftStarDim
{
	SiftStarShape shape;
	uint32		nrows;
	uint32		cap;
	uint64		bytes;
	uint64		peak_bytes;
	bool		finished;
	bool		unique_keys;
	uint64	   *col[SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_PAY];	/* the int64 or float8 bits of a value, the offset of a string in arena */
	uint32	   *len[SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_PAY];
	uint8	   *null[SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_PAY];
	char	   *arena;
	uint64		arena_used;
	uint64		arena_cap;
	int64	   *lo;
	int64	   *hi;
	uint8	   *period_ok;
	uint32	   *rng_ord;		/* a range join, from sift_star_dim_finish: the periods that are not NULL by (lo, hi, row): their rows (0-based) */
	int64	   *rng_lo;			/* ... their bounds, dense, for the search */
	int64	   *rng_hi;
	int64	   *rng_max;		/* a segment tree over rng_hi (2 * rng_size entries): the largest hi of each span of periods */
	uint32		nrng;
	uint32		rng_size;		/* the leaves of the tree: nrng up to a power of 2 */
	bool		rng_disjoint;	/* no period reaches the lo of the next: a point is in at most one */
	int64		hull_min;
	int64		hull_max;
	uint32		ht_cap;
	uint32	   *head;			/* the first row of each key, 1-based; 0 empty */
	uint32	   *next;			/* the next row of the same key, 0 at the last */
	uint32		ndistinct;
	uint32		nnull;			/* the rows of a NULL key its read passed over, which match nothing and are not held (agg/star/run.h; all join modes) */
	bool		shared_matches;
	uint64	   *matched;		/* a dimension of RIGHT or FULL join (sift_star_preserves_dim): bit i = row i (0-based) was matched by a fact row; allocated by sift_star_dim_finish */
	int64	   *exact;			/* the distinct values of an integer first key of an inner or semi join, sorted: while they fit the budget (sift_star_keep_exact) */
	uint32		nexact;
	bool		dense;			/* the dense form (agg/star/dense.h): the payload of the row of key k in slot k - dbase, no key column and no index */
	int64		dbase;
	uint32		dcap;			/* the slots; a row is 1 + its slot */
	uint64	   *dhas;			/* bit s: slot s holds a row */
	void	   *dpay[SIFT_STAR_MAX_PAY];	/* the values of each payload column, pwidth bytes a slot (8: the bits of an int64 or float8, the offset of a string in arena) */
	uint64	   *dnull[SIFT_STAR_MAX_PAY];	/* bit s: the value of slot s is NULL */
	uint32	   *dlen[SIFT_STAR_MAX_PAY];	/* the length of each string of an SSC_STR column */
	struct SiftStarLazy *lazy;	/* on-demand B-tree point probing (agg/star/lazy.h); NULL for eager hash */
} SiftStarDim;

/* the bytes of the bitmap of the rows of a dimension a fact row matched (SiftStarDim.matched) */
static inline Size
sift_star_matched_bytes(const SiftStarDim *d)
{
	return ((Size) d->nrows + 63) / 64 * sizeof(uint64);
}

/* row i (0-based) of a table of the hash form has a non-null-safe NULL key, which no fact row matches (the dense form has no NULL key) */
static inline bool
sift_star_row_null_key(const SiftStarDim *d, uint32 i)
{
	for (int k = 0; !d->dense && k < d->shape.nkeys; k++)
		if (!((d->shape.null_safe >> k) & 1) && d->null[k][i])
			return true;
	return false;
}

/* rows a and b (0-based) of a table have the same key: NULL matches NULL here */
static inline bool
sift_star_rows_equal(const SiftStarDim *d, uint32 a, uint32 b)
{
	for (int k = 0; k < d->shape.nkeys; k++)
	{
		const bool	na = d->null[k][a],
					nb = d->null[k][b];

		if (na || nb)
		{
			if (na != nb)
				return false;
			continue;
		}
		if (d->shape.kcls[k] == SSC_STR)
		{
			if (d->len[k][a] != d->len[k][b] || memcmp(d->arena + d->col[k][a], d->arena + d->col[k][b], d->len[k][a]) != 0)
				return false;
		}
		else if (d->col[k][a] != d->col[k][b])
			return false;
	}
	return true;
}

extern void sift_star_dim_init(SiftStarDim *d, const SiftStarShape *shape);
static inline uint64
sift_star_dim_peak_extra(const SiftStarDim *d)
{
	return d->peak_bytes > d->bytes ? d->peak_bytes - d->bytes : 0;
}

/* Minimum bytes a 1-row hash table of shape takes in sift_star_dim_add. */
extern uint64 sift_star_min_hash_bytes(const SiftStarShape *sh);
/* Hash-form bytes for nrows rows and arena_cap arena bytes, before finish. */
extern uint64 sift_star_hash_bytes(const SiftStarShape *sh, uint32 nrows, uint64 arena_cap);
/* The bytes the table takes for nrows rows of str_bytes bytes of strings each, as sift_star_dim_add counts them: what the planner expects of a dimension */
extern double sift_star_table_est(const SiftStarShape *sh, double nrows, double str_bytes);
/* The same for a dimension of unique integer keys spread over span values in the dense form (agg/star/dense.h); -1 when the table would not keep that form */
extern double sift_star_dense_est(const SiftStarShape *sh, double nrows, double span, double str_bytes);
/* false when the row would take the table past its budget (the first row of an empty table, as a hash join batch takes it, only past one allocation) (nothing is added) */
extern bool sift_star_dim_add(SiftStarDim *d, const SiftStarRow *row);
/* the same for the keys of the row alone, unless the table holds them: the distinct keys of a dimension, with a NULL payload (a semi or anti join of its keys only) */
extern bool sift_star_dim_add_key(SiftStarDim *d, const SiftStarRow *row);
/* the index over the rows added */
extern void sift_star_dim_finish(SiftStarDim *d);
extern void sift_star_dim_free(SiftStarDim *d);
/* The finished table as a join of shape sh reads it (its own mode, the payload column c of it in column pay_of[c] of the table): the arrays of the table, never freed through the view */
extern void sift_star_dim_view(SiftStarDim *view, const SiftStarDim *table, const SiftStarShape *sh, const int *pay_of);
/* The finished table as one block of bytes (agg/star/flat.c): its size, its copy into dst (MAXALIGN'd), and the table that reads the arrays of such a block in place (never freed, never written) */
extern uint64 sift_star_dim_flat_bytes(const SiftStarDim *d);
extern void sift_star_dim_flat_write(const SiftStarDim *d, char *dst);
extern void sift_star_dim_flat_map(SiftStarDim *d, const char *src);

/* The key columns of the fact batch the dimension is probed with (a range join: key[0] is the column the periods are of) */
typedef struct SiftStarProbe
{
	const SiftVec *key[SIFT_STAR_MAX_KEYS];
	uint16		n;
	const uint64 *active;
} SiftStarProbe;

/*
 * A dimension too big for its budget is joined in parts: the keys fall into nparts classes by hash, the dimension is read once for each class (its rows of the class only, a row with a NULL key
 * in none: sift_star_row_part gives it part 0 and no row of the part would match it) and the fact rows of the class are probed against it, so that every fact row is joined in exactly one pass.
 */
/* whether parts split the rows of the dimension: a range join or one with no key puts every row in part 0, so a table too big for its budget is read in chunks */
static inline bool
sift_star_parts_split(const SiftStarShape *sh)
{
	return !sift_star_period(sh->mode) && sh->nkeys > 0;
}
extern uint32 sift_star_row_part(const SiftStarShape *sh, const SiftStarRow *row, uint32 nparts);
/* whether the rows of the table fall in more than one of nparts parts: when not (one key, or NULL keys), more parts never make the part of the table smaller */
extern bool sift_star_dim_splits(const SiftStarDim *d, uint32 nparts);
/* the closed bounds of period r of the dimension, its open ends stepped in (push.c); false when it holds no value */
extern bool sift_star_dim_range(const SiftStarDim *dim, uint32 r, int64 *lo_out, int64 *hi_out);
extern uint32 sift_star_probe_part(const SiftStarShape *sh, const SiftStarProbe *p, uint32 r, uint32 nparts);

/* match[r] = the 1-based first dimension row of the key of fact row r (0: none) for the rows of active; returns the rows that matched. An equi join only */
/* Probe a single key in its stored form, after any dimension-side conversion. */
extern uint32 sift_star_probe_i64(const SiftStarDim *d, int64 key, bool valid);
extern uint32 sift_star_probe_key(const SiftStarDim *d, const SiftStarDim *src, uint32 row);
extern uint32 sift_star_probe(const SiftStarDim *d, const SiftStarProbe *p, uint32 *match);
/*
 * mask &= the rows the join keeps (inner and semi: those with a match; anti: those without; left: all); gate, when not NULL, are the rows the join applies to: a row that is not in it has no match.
 * Returns the rows of mask left.
 */
extern uint16 sift_star_apply(const SiftStarDim *d, const uint32 *match, const uint64 *gate, uint16 n, uint64 *mask);
/* column pay of the dimension for each of n rows: dim_row[i] (1-based, 0: none, which is NULL); bits for an int or a float8, views for a string; valid_out is the rows that are not NULL */
extern void sift_star_gather_bits(const SiftStarDim *d, int pay, const uint32 *dim_row, uint16 n, uint64 *out, uint64 *valid_out);
extern void sift_star_gather_str(const SiftStarDim *d, int pay, const uint32 *dim_row, uint16 n, SiftStrView *out, uint64 *valid_out);
/* the same for a payload column that holds the bytes of datums (a type no native vector holds, passed by reference): out[i] is the address of the value, aligned, valid while the dimension lives */
extern void sift_star_gather_datum(const SiftStarDim *d, int pay, const uint32 *dim_row, uint16 n, uint64 *out, uint64 *valid_out);

/* The pairs of a join that can match a row more than once, resumed where the last call ended */
typedef struct SiftStarCursor
{
	uint32		row;
	uint32		chain;
	bool		in_row;
	bool		matched;
	uint32		nhit;			/* a range join: the periods (rows, ascending) that hold the point of the row, and how many were given */
	uint32		hit_at;
	uint32		hit_cap;
	uint32	   *hit;
} SiftStarCursor;

extern void sift_star_cursor_init(const SiftStarDim *d, SiftStarCursor *cur);
extern void sift_star_cursor_free(SiftStarCursor *cur);

/* fact_idx[k] and dim_row[k] (0: none) of at most cap pairs; returns how many; a left join gives an unmatched row one pair with dim_row 0 */
extern uint32 sift_star_expand(const SiftStarDim *d, const SiftStarProbe *p, const uint64 *gate, SiftStarCursor *cur, uint16 *fact_idx, uint32 *dim_row, uint32 cap);
extern bool sift_star_cursor_done(const SiftStarCursor *cur, uint16 n);

/* What a key column of the dimension tells the scan of the fact table, from the keys it holds */
typedef struct SiftStarRange
{
	int64		lo;
	int64		hi;
} SiftStarRange;

typedef enum SiftStarPushKind
{
	SSP_NONE,					/* nothing (an anti join, a left join, a float key, more distinct strings than SIFT_STAR_EXACT_MAX) */
	SSP_EXACT,					/* the key is one of nkeys values (none: the join keeps no fact row): an IN list the marks of a part answer exactly, a sorted set the zones of a granule are bisected in */
	SSP_RANGE,					/* an integer key is in [lo, hi]: the zones and marks of the parts and granules; a filter on the keys (agg/sip_scan.h) on top when there are many */
	SSP_RANGE_LIST				/* an integer key is in one of nranges disjoint sorted intervals within [lo, hi] (at most SIFT_STAR_RANGE_LIST_MAX) */
} SiftStarPushKind;

typedef struct SiftStarPush
{
	SiftStarPushKind kind;
	const int64 *keys;			/* SSP_EXACT of the first integer key: the values, sorted */
	const uint32 *rows;			/* SSP_EXACT of any other key: a row (0-based) of the table that holds each value */
	uint32		nkeys;
	int64		lo;				/* an integer key: the least and the greatest of its values */
	int64		hi;
	int			nranges;		/* SSP_RANGE_LIST: disjoint sorted inclusive intervals [lo, hi] */
	SiftStarRange *ranges;		/* palloc'd in the current context when nranges > 0 */
	bool		empty;			/* the join keeps no fact row: the scan need not run */
} SiftStarPush;

/* Coalesce smallest gaps of nr sorted disjoint ranges down to at most max_ranges; returns new count */
extern int	sift_star_coalesce_ranges(SiftStarRange *ranges, int nr, int max_ranges);
/* Keep the distinct integers of the first key in SiftStarDim.exact when SIFT_STAR_EXACT_KEY_BYTES each fit half the budget past the table (its bytes count them): a table read in parts stays as small as it was */
extern void sift_star_keep_exact(SiftStarDim *d);
/* The push of key column k (palloc'd lists, in the current context) */
extern SiftStarPush sift_star_push(const SiftStarDim *d, int k);

#endif							/* SIFT_AGG_STAR_STAR_H */
