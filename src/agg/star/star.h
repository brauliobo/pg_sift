#ifndef SIFT_AGG_STAR_STAR_H
#define SIFT_AGG_STAR_STAR_H
#include "core/host.h"
#include "agg/vec.h"
#define SIFT_STAR_MAX_DIMS		16
#define SIFT_STAR_MAX_KEYS		8
#define SIFT_STAR_MAX_PAY		16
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
static inline bool
sift_star_preserves_dim(SiftAggJoinMode mode)
{
	return mode == SAGG_J_RIGHT_EQUI || mode == SAGG_J_FULL_EQUI || mode == SAGG_J_RANGE_RIGHT || mode == SAGG_J_RIGHT_ANTI;
}
typedef enum SiftStarCls
{
	SSC_INT,					/* int2, int4, int8, date, timestamp, timestamptz, bool: the int64 of the value */
	SSC_F64,					/* the bits of a float8 */
	SSC_STR						/* a string of bytes */
} SiftStarCls;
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
	bool		on;				/* a condition of the join runs on the pairs (agg/join/ffi.h): sift_star_expand gives the pairs of the keys, whether or not a fact row has one, and the caller keeps the fact rows no pair passes */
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
	uint32		nnull;			/* the rows of a NULL key its read passed over, which match nothing and are not held (agg/star/ffi.h; all join modes) */
	bool		shared_matches;
	uint64	   *matched;		/* a dimension of RIGHT or FULL join (sift_star_preserves_dim): bit i = row i (0-based) was matched by a fact row; allocated by sift_star_dim_finish */
	int64	   *exact;			/* the distinct values of an integer first key of an inner or semi join, sorted: while they fit the budget (sift_star_keep_exact) */
	uint32		nexact;
	bool		dense;			/* the dense form: the payload of the row of key k in slot k - dbase, no key column and no index */
	int64		dbase;
	uint32		dcap;			/* the slots; a row is 1 + its slot */
	uint64	   *dhas;			/* bit s: slot s holds a row */
	void	   *dpay[SIFT_STAR_MAX_PAY];	/* the values of each payload column, pwidth bytes a slot (8: the bits of an int64 or float8, the offset of a string in arena) */
	uint64	   *dnull[SIFT_STAR_MAX_PAY];	/* bit s: the value of slot s is NULL */
	uint32	   *dlen[SIFT_STAR_MAX_PAY];	/* the length of each string of an SSC_STR column */
	struct SiftStarLazy *lazy;	/* on-demand B-tree point probing (agg/star/ffi.h); NULL for eager hash */
} SiftStarDim;
extern void sift_star_dim_init(SiftStarDim *d, const SiftStarShape *shape);
extern bool sift_star_dim_add(SiftStarDim *d, const SiftStarRow *row);
extern void sift_star_dim_finish(SiftStarDim *d);
extern void sift_star_dim_free(SiftStarDim *d);
extern void sift_star_dim_view(SiftStarDim *view, const SiftStarDim *table, const SiftStarShape *sh, const int *pay_of);
typedef struct SiftStarProbe
{
	const SiftVec *key[SIFT_STAR_MAX_KEYS];
	uint16		n;
	const uint64 *active;
} SiftStarProbe;
extern uint32 sift_star_probe(const SiftStarDim *d, const SiftStarProbe *p, uint32 *match);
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
extern uint32 sift_star_expand(const SiftStarDim *d, const SiftStarProbe *p, const uint64 *gate, SiftStarCursor *cur, uint16 *fact_idx, uint32 *dim_row, uint32 cap);
typedef struct SiftStarRange
{
	int64		lo;
	int64		hi;
} SiftStarRange;
typedef enum SiftStarPushKind
{
	SSP_NONE,					/* nothing (an anti join, a left join, a float key, more distinct strings than SIFT_STAR_EXACT_MAX) */
	SSP_EXACT,					/* the key is one of nkeys values (none: the join keeps no fact row): an IN list the marks of a part answer exactly, a sorted set the zones of a granule are bisected in */
	SSP_RANGE,					/* an integer key is in [lo, hi]: the zones and marks of the parts and granules; a filter on the keys (agg/ffi.h) on top when there are many */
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
extern SiftStarPush sift_star_push(const SiftStarDim *d, int k);
#endif							/* SIFT_AGG_STAR_STAR_H */
