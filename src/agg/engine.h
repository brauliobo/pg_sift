/*
 * agg/engine.h - Sift Aggregate, the aggregate scan of an index of format major 2: the rows the scan of col/f2/scan/scan.c accepts (its pruning, its filters on the compressed
 * chunks, its deletion vectors and pending deletes) are vetted against the heap in batches, decoded to the vectors of agg/vec.h and folded into the groups of agg/ht/ht.h
 * by the kernels of agg/kern/kern.h; one tuple leaves for each group. The planner side adds the path for a single table whose sift_col index of format major 2 holds every
 * column the query reads.
 */
#ifndef SIFT_AGG_ENGINE_H
#define SIFT_AGG_ENGINE_H

#include "postgres.h"
#include "core/cachebudget.h"
#include "core/store/delta.h"

#include "catalog/pg_type_d.h"
#include "access/skey.h"
#include "executor/executor.h"
#include "utils/rel.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

#include "agg/settings.h"
#include "agg/vclass.h"
#include "agg/vec.h"
#include "agg/win/datebin.h"
#include "core/nan_fold.h"
#include "core/tidbridge.h"
#include "col/am.h"
#include "core/store/ops.h"
#include "core/float4.h"

typedef enum SiftAggKind
{
	SAGG_COUNT_STAR,
	SAGG_COUNT,
	SAGG_SUM,
	SAGG_AVG,
	SAGG_MIN,
	SAGG_MAX,
	SAGG_COUNT_DISTINCT,
	SAGG_GROUPING,				/* GROUPING(keys): arg.attno is the index of its SiftAggFunc */
	SAGG_ARG_MAX,				/* sift.arg_max(val, cmp): arg is val, arg2 is cmp */
	SAGG_ARG_MIN,
	SAGG_STDDEV_POP,				/* of a float column: the state of PostgreSQL's float8_accum (group_ext.h) */
	SAGG_STDDEV_SAMP,
	SAGG_VAR_POP,
	SAGG_VAR_SAMP,
	SAGG_BOOL_OR,
	SAGG_BOOL_AND,
	SAGG_GEN_PG,					/* generic PostgreSQL aggregate (aggtransfn/aggcombinefn/aggfinalfn + optional DISTINCT/ORDER BY tuplesort) */
	SAGG_OSA,					/* ordered-set / hypothetical-set aggregate (WITHIN GROUP: mode, percentile_disc/cont, rank/dense_rank/...) */
	SAGG_SUM_DISTINCT,			/* sum(DISTINCT x) of an integer, numeric or float column: each distinct value of a group joins the sum of SAGG_SUM once (group_dist.c) */
	SAGG_AVG_DISTINCT,
	SAGG_COUNT_ROWS,				/* COUNT(DISTINCT x) of pairs of an unnest, x an integer key of a row of the scanned table (a numeric key stays SAGG_COUNT_DISTINCT, which counts its NaN): the rows of a group, each counted at its first pair (group/ext.c) */
	SAGG_STRING_AGG
} SiftAggKind;

/* the aggregates whose values go through the exact set of agg/distinct/distinct.h */
static inline bool
sift_agg_kind_distinct(SiftAggKind kind)
{
	return kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT;
}

/* the ones that add the distinct values: the exact set hands each value to the group's sum (group_dist.c) instead of counting it */
static inline bool
sift_agg_kind_valued(SiftAggKind kind)
{
	return kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT;
}

/* the aggregate whose state and result a DISTINCT sum or average has */
static inline SiftAggKind
sift_agg_kind_base(SiftAggKind kind)
{
	return kind == SAGG_SUM_DISTINCT ? SAGG_SUM : kind == SAGG_AVG_DISTINCT ? SAGG_AVG : kind;
}

#define SIFT_AGG_MAX_KEYS	32
#define SIFT_AGG_MAX_DCOLS	8		/* the columns of a COUNT(DISTINCT (a, b, ..)) */
#define SIFT_AGG_MAX_FILTERS	64		/* the distinct FILTER (WHERE ..) clauses of a statement: one bit of a row's mask each (agg/filter/pivot.h) */
#define SIFT_AGG_MAX_FCOLS	128		/* the columns they read */

static inline bool
sift_agg_kind_reads_column(SiftAggKind kind)
{
	return kind != SAGG_COUNT_STAR && kind != SAGG_GROUPING;
}

static inline SiftAggClass
sift_agg_class(Oid typid)
{
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case DATEOID:
			return SAGG_C_I32;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case NUMERICOID:		/* a numeric of the INT class: its scaled integer; an argument of an aggregate only */
			return SAGG_C_I64;
		case FLOAT4OID:
		case FLOAT8OID:
			return SAGG_C_F64;
		case BOOLOID:
			return SAGG_C_BOOL;
		case TEXTOID:
		case VARCHAROID:
			return SAGG_C_TEXT;
		default:
			return SAGG_C_NONE;
	}
}

/* The val and the cmp of sift.arg_max and sift.arg_min the groups fold as integers: a numeric is a scaled integer with its NaN apart, which PostgreSQL folds */
static inline bool
sift_agg_arg_val_type(Oid typid)
{
	return (sift_agg_class(typid) == SAGG_C_I32 || sift_agg_class(typid) == SAGG_C_I64) && typid != NUMERICOID;
}

static inline bool
sift_agg_arg_cmp_type(Oid typid)
{
	const SiftAggClass c = sift_agg_class(typid);

	return (c == SAGG_C_I32 || c == SAGG_C_I64 || c == SAGG_C_F64) && typid != NUMERICOID;
}

/* the class of a column in the batches of an unnest: a char(n) is read as the strings of its dictionary */
static inline SiftAggClass
sift_agg_unnest_class(Oid typid)
{
	return typid == BPCHAROID ? SAGG_C_TEXT : sift_agg_class(typid);
}

/* SiftAggCol.scale of a column the scan reads as datums: a type the native vectors do not hold, or a numeric whose NaN, infinities and digit count are values of it instead of scaled integers */
#define SIFT_AGG_SCALE_DATUM	(-1)

/* Where the values of a column of the scan come from */
typedef enum SiftAggSrc
{
	SAGG_SRC_ATTR = 0,			/* a leaf of the index: the first one of attno, or the one jleaf names */
	SAGG_SRC_DIM,					/* column slot of the dimension dim of a star join */
	SAGG_SRC_ELEM					/* the element of the unnested array of the index */
} SiftAggSrc;

/* The virtual attribute of the boolean flag of test i of the elements of a row's array (SiftAggExt.test, agg/ext.h), which a FILTER reads */
#define SIFT_AGG_XFLAG_VATT		(3 << 12)

/* The ints each input of an SiftAggSpec.pgexpr item has after its result type: its attribute, type, scale, source and slot (agg/expr/pg.c) */
#define SIFT_AGG_PGX_INTS		5

typedef struct SiftAggCol
{
	int			attno;			/* of the index, 1-based; of the table, when the spec is_table */
	Oid			typid;
	int			scale;			/* numeric: the digits after the point of the scaled integer the leaf holds; 0 for any other type */
	int			jleaf;			/* 1 + the leaf of a key of the jsonb attribute whose `->>` text (typid text) or float8 cast the column is; 0: the first leaf of attno */
	int			jmember;		/* 1 + the entry of SiftAggSpec.jmembers of what the column reads by a path of a document: a member of a map (jleaf the leaf of the values of the map, found in each row by its key), or the cast of the jsonb of a path the index declares (jleaf its leaf); 0: none */
	bool		jtype;			/* with jleaf: the column is jsonb_typeof(doc -> 'key') (typid text), the type each row's chunk keeps of the key, not the value of it */
	bool		jsonb_cast;		/* with jleaf: the column is (doc -> 'key')::float8, which raises for a value that is no number where the `->>` text is converted */
	bool		jint;			/* with jleaf: the column is (doc ->> 'key')::int2, int4 or int8 of an integer leaf, which raises for a text that is no integer */
	SiftAggSrc	src;
	int			dim;			/* SAGG_SRC_DIM: the dimension */
	int			slot;			/* SAGG_SRC_DIM: the payload column of the dimension */
	int			derive;			/* 1 + the number of its entry in SiftAggSpec.derive when the key or argument is computed from the column (attno is then the source) */
	Oid			collid;			/* a key: the collation its type is grouped under (the interner of a generic key, agg/datum.h) */
} SiftAggCol;

/* the two columns are one column of the scan: the same read of the same source */
static inline bool
sift_agg_col_same(const SiftAggCol *a, const SiftAggCol *b)
{
	return a->attno == b->attno && a->typid == b->typid && a->jleaf == b->jleaf && a->jmember == b->jmember && a->jtype == b->jtype && a->jsonb_cast == b->jsonb_cast &&
		a->jint == b->jint && a->src == b->src && a->dim == b->dim && a->slot == b->slot && a->derive == b->derive;
}

/* How the scan decodes the column: SAGG_C_DATUM for a column the planner marked to be read as datums (agg/datum.h) and for a whole jsonb document */
static inline SiftAggClass
sift_agg_col_class(const SiftAggCol *c)
{
	return c->scale == SIFT_AGG_SCALE_DATUM || c->typid == JSONBOID ? SAGG_C_DATUM : sift_agg_class(c->typid);
}

struct SiftAggExt;

typedef struct SiftAggCall
{
	SiftAggKind	kind;
	SiftAggCol	arg;			/* attno 0 for count(*) */
	SiftAggCol	arg2;			/* sift.arg_max, sift.arg_min: the column the order is of; attno 0 for the others */
	int			nxcols;			/* COUNT(DISTINCT (a, b, ..)): the columns after arg, which is the first */
	SiftAggCol	xcol[SIFT_AGG_MAX_DCOLS - 1];
	int			fclause;		/* FILTER (WHERE ..): 1 + the number of its clause in SiftAggSpec.filter, 0 for none */
	int16		dist_fuse_key;	/* > 0: conditional COUNT(DISTINCT) calls sharing the same underlying value expression */
	Oid			restype;
	const text *sep;
} SiftAggCall;

/* a generic PostgreSQL aggregate or an ordered-set one (agg/gen/gen.h): it reads up to nine columns, one per argument that is not a constant, and folds a NaN as PostgreSQL's own function does */
static inline bool
group_is_gen(const SiftAggCall *a)
{
	return a->kind == SAGG_GEN_PG || a->kind == SAGG_OSA;
}

/* PostgreSQL's transition of the aggregate raises the overflow of finite floats (float8pl, float4pl, float8_accum): a row of any group raises it before the first group is out */
static inline bool
sift_agg_folds_overflow(const SiftAggCall *a)
{
	const SiftAggKind base = sift_agg_kind_base(a->kind);

	return (base == SAGG_SUM || base == SAGG_AVG || (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_VAR_SAMP)) && sift_agg_class(a->arg.typid) == SAGG_C_F64;
}

/* The addition by which a float sum or average folds its NaNs as PostgreSQL's float8pl, float4pl, float8_accum or float4_accum does */
static inline SiftNanOp
sift_agg_nan_op(const SiftAggCall *a)
{
	return sift_nan_op(sift_agg_kind_base(a->kind) == SAGG_AVG, a->arg.typid == FLOAT4OID);
}

/* The merge of two states of the aggregate may raise whatever their values: the combine of a generic aggregate, the sum of the distinct floats of a group (its values are no state until
 * merged), a float sum or average under sift.agg_exact_float (float8pl of the two partial sums) */
static inline bool
sift_agg_merge_may_raise(const SiftAggCall *a)
{
	return group_is_gen(a) || (sift_agg_folds_overflow(a) && (sift_agg_kind_valued(a->kind) || sift_agg_exact_float));
}

/* A numeric NaN is not NULL: these aggregates fold it. It counts, and makes a sum or an average NaN, a maximum NaN and a minimum NaN when no other row has a value, and is one more distinct value */
static inline bool
sift_agg_agg_takes_nan(const SiftAggCall *a)
{
	return a->kind == SAGG_COUNT || a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_MIN || a->kind == SAGG_MAX || sift_agg_kind_valued(a->kind) ||
		(a->kind == SAGG_COUNT_DISTINCT && a->nxcols == 0);
}

/* The keys (indexes into SiftAggSpec.key) the arguments of a GROUPING() name */
typedef struct SiftAggFunc
{
	int			nargs;
	int			key[SIFT_AGG_MAX_KEYS];
} SiftAggFunc;

/* A key that is date_bin(stride, column, origin) of a timestamp or timestamptz column: the key's column is the source, and the scan bins it (agg/win/datebin.h) */
typedef struct SiftAggBin
{
	int			key;			/* the index into SiftAggSpec.key */
	int64		stride_us;
	int64		origin;
	bool		date_source;
	bool		out_date;
	SiftDateBinStatus status;	/* the error of PostgreSQL the stride or the origin raises for every finite source (a stride with months): the scan raises it for the first such row */
} SiftAggBin;

/* A key or an argument computed from columns of the row (agg/expr/str.h): the vector of the batch it is is made after the columns are decoded */
typedef enum SiftAggDeriveKind
{
	SVD_NONE = 0,
	SVD_STRLEN,					/* length(text) of src: the characters (the bytes in a single-byte encoding), as the type of the key or argument says */
	SVD_URL_HOST,				/* regexp_replace(src, '^https?://(?:www\\.)?([^/]+)/.*$', '\\1') */
	SVD_EXTRACT,				/* extract(minute or hour FROM src), src a timestamp; aux is the unit in microseconds */
	SVD_CASE_STR,				/* CASE WHEN cond[0] = cval[0] AND .. THEN src ELSE the constant END, text */
	SVD_ARITH,					/* + - * of float8 columns (src, cond[0..]) and a constant (aux): the postfix tokens in cval, agg/plan/rewrite.h; the batches of an unnest only */
	SVD_NUM_EXPR,				/* the exact scaled-integer product of up to three affine factors of numeric columns (agg/expr/num.h) */
	SVD_PG_EXPR					/* arbitrary PostgreSQL Expr evaluated over active rows via ExecEvalExpr with per-batch ResetExprContext */
} SiftAggDeriveKind;

#define SIFT_AGG_MAX_DERIVE	64
#define SIFT_AGG_MAX_CASE	4
#define SIFT_AGG_ELSE_BYTES	12

typedef struct SiftAggDerive
{
	SiftAggDeriveKind kind;
	SiftAggCol	src;
	int64		aux;
	int			ncond;
	SiftAggCol	cond[SIFT_AGG_MAX_CASE];
	int64		cval[SIFT_AGG_MAX_CASE];
	int			else_len;
	uint8		else_bytes[SIFT_AGG_ELSE_BYTES];
	bool		utf8;			/* length counts characters of a UTF-8 string */
} SiftAggDerive;

/* ORDER BY .. LIMIT of the groups: the sort column (its position in the tuple of the node), the ordering operator, its collation and where it puts the NULLs */
typedef struct SiftAggTopKItem
{
	int			pos;
	Oid			sortop;
	Oid			collid;
	bool		nulls_first;
} SiftAggTopKItem;

#define SIFT_AGG_MAX_TOPK_ITEMS	12

/* A column a row Top-N gives: the heap row of the winner (the plan's tlist names its attribute), a key its heap of winners carries (a column of a dimension), or an aggregate of the whole set */
typedef enum SiftAggRowFrom
{
	SAGG_OUT_HEAP,
	SAGG_OUT_KEY,					/* at: the key */
	SAGG_OUT_TOTAL,					/* at: the aggregate */
	SAGG_OUT_DIM_HEAP				/* at: the key carrying the dimension's packed ctid */
} SiftAggRowFrom;

typedef struct SiftAggRowOut
{
	SiftAggRowFrom from;
	int			at;
} SiftAggRowOut;

/* the end of the keys of a TID range: no block is as large as this */
#define SIFT_AGG_TID_END	(UINT64CONST(1) << 48)
/* The ctid bounds by constant TIDs among the RestrictInfos clauses of the base relation relid as one range [*lo, *hi) of keys (block << 16 | offset), the other clauses in *rest; false: no bound
 * (agg/plan/tid.c) */
extern bool sift_agg_tid_bounds(Index relid, const List *clauses, uint64 *lo, uint64 *hi, List **rest);

struct SiftScopeWeights;

typedef struct SiftAggSpec
{
	const struct SiftScanRowMask *cpu_rows;
	const struct SiftScopeWeights *scope_weights;
	Oid			relid;			/* what the scan reads: the sift_col index, or the sift_table when is_table */
	bool		is_table;
	int			nparts;			/* a partitioned table: the index of each live partition, read into the one set of groups (indexoid is the first); 0 for one index */
	Oid		   *part_index;
	int			part_ncols;		/* the attributes of the partitioned table, and the attribute of each in every partition (part_attno[partition * part_ncols + attno - 1], 0 for a dropped one) */
	AttrNumber *part_attno;
	bool	   *part_is_table;	/* of each partition: its sift_table is read, not an index of it (the other fields of a partition are those of part_index) */
	struct PartitionPruneInfo *prune;	/* a generic plan: PostgreSQL's steps that prune the partitions on the values of the execution (agg/part_prune.c); NULL without them */
	List	   *prune_rels;		/* the partitioned table of each PartitionedRelPruneInfo of prune, in order */
	Expr	   *prune_array;	/* the array of `key = ANY (array)` whose elements the steps take one by one (agg/part_prune.c); NULL without one */
	List	   *prune_opt;		/* optional-parameter pruning units: each list_make4(NullTest *guard, PartitionPruneInfo *, List *rels, Expr *array) */
	int			parts_removed;	/* the partitions the steps ruled out when the scan began */
	bool		parts_none;		/* they ruled out every partition: the first one stays as the shape of the plan, and the node opens none */
	bool		part_finish;	/* the partition key is in the group key: a serial scan finishes and gives the groups of a partition when its rows end, and starts the next on an empty table */
	int			nkeys;
	SiftAggCol  *key;
	int			naggs;
	SiftAggCall  *agg;
	int			nsets;			/* GROUPING SETS, ROLLUP, CUBE: the sets as masks over the keys; 0 for a plain GROUP BY */
	uint32	   *set_mask;
	int			nfuncs;
	SiftAggFunc *func;
	List	   *fact_quals;
	List	   *indexqual;		/* the quals of the scan as an index scan has them: clauses on INDEX_VAR attributes */
	int			nfilters;
	List	   *filter;			/* of each distinct FILTER clause, the list of its quals in the form of indexqual */
	int			nfcols;
	SiftAggCol	fcol[SIFT_AGG_MAX_FCOLS];	/* the columns the clauses read, after the columns of the aggregates in the vectors of a batch */
	int			nbins;
	SiftAggBin	bin[SIFT_AGG_MAX_KEYS];
	List	   *exact_numeric_paths;
	List	   *jmembers;		/* of each member of a document the scan reads by a path (SiftAggCol.jmember): the attribute of the document, the leaf of the values and the type the member is read as (Integer nodes), then the keys from the document (String nodes) */
	List	   *jsonqual;		/* the quals on the keys of jsonb documents the clauses of an operator class cannot say (agg/qual/jsonb.c) */
	List	   *vqual;			/* the quals no scan key says (a column against a column, OR, a numeric against a constant), over the columns the scan decodes (agg/qual/bqual.h): they narrow every batch */
	int			vqual_prune_n;	/* leading batch quals that can reject a granule before any raising qual */
	bool		vqual_ordered;	/* true when vqual clauses must run in list order (via pg/pgx) to preserve raising semantics */
	struct SiftAggExt *ext;		/* the dimensions of a star join or the array an unnest takes apart (agg/ext.h); NULL for the scan of the columns of one table */
	Oid			text_indexoid;	/* a sift index whose search keeps the rows: its hits go to the scan as bridges (agg/text.c); InvalidOid without one */
	List	   *text_queries;	/* the search: an OR of arms, each the list of the queries (text Consts or $n) it ANDs */
	int			par_strategy;	/* SiftAggParStrategy of the plan (0: serial) */
	int			par_workers;
	int			nderive;
	SiftAggDerive derive[SIFT_AGG_MAX_DERIVE];
	bool		affine;			/* keys elided because they are the first key plus a constant: a first key outside [aff_lo, aff_hi] overflows one of them, an error as it is in PostgreSQL */
	Oid			aff_type;
	int64		aff_lo;
	int64		aff_hi;
	List	   *topn_desc;		/* EXPLAIN of a row Top-N: its sort keys */
	List	   *agg_desc;		/* its aggregates of the whole set (NULL: none) */
	const char *serial_because;	/* EXPLAIN VERBOSE: the rule that keeps the scan in one process while the session allows workers (NULL: none) */
	Oid         derived_preagg;
	int         derived_preagg_cube1;	/* 1-based planner-chosen physical cube ordinal in derived_preagg (0: unspecified) */
	Oid         derived_list_preagg;
	double      derived_list_uncovered_share;	/* planner-only: share of base rows/granules not covered by derived_list_preagg */
	int8        derived_dead_left_dim1;	/* 1-based dead left-join dim index (0: none) */
	List       *derived_list_veto;	/* (oid, reason) entries for sift_preagg indexes declined by the planner */
	bool        derived_quals_implied;
	List	   *gen_written;	/* the planner's: the Aggrefs of genref as the statement writes them, which a reason names (not packed) */
	double		key_share;		/* the planner's: the share of the rows a join keeps by the key the parts are sorted by first (sift_agg_join_key_share), with key_runs keys; key_runs 0: none (not packed) */
	double		key_runs;
	int			prune_share_ppm;	/* packed base/range granule prune share in ppm (1..999999; 0: unpruned / unset) */
	int			nout;			/* a row Top-N: the columns the node gives, in the order of its scan tlist */
	SiftAggRowOut *out;
	bool		rows;			/* ORDER BY .. LIMIT of the rows of one table, not of groups: the keys are the sort columns (then the columns of the dimensions the rows carry), topk the K, and the node gives the rows it fetches from the heap (agg/topn/rows.h); the aggregates are those of the whole set the rows carry */
	uint32		groups_est;		/* the groups the planner expects (0: unknown): the group table is sized for them at the start */
	uint32		topk;			/* LIMIT + OFFSET of the query when the node gives the best groups in order (0: all groups, unordered) */
	List	   *topk_count;		/* a row Top-N whose LIMIT and OFFSET an execution gives (expressions of parameters): the two, whose sum is its K (topk is the planner's guess); NIL: topk is the K */
	Node	   *skip;			/* a row Top-N under a Limit that has no OFFSET: the OFFSET of the statement, whose rows the node passes over itself (NULL: none) */
	uint64		skip_rows;		/* at run time, a row Top-N of one relation: the rows of skip, the first of which its store may pass over unread (SiftAggScanStats.rows_skipped) */
	int			ntopk;
	SiftAggTopKItem topk_item[SIFT_AGG_MAX_TOPK_ITEMS];
	bool		topk_ties;		/* the best K and every row that ties the K-th on the sort items: the sort keys past them, which the node does not read, are sorted above it */
	bool		rows_unbounded;	/* a row Top-N whose WHERE may raise: no bound of its first key leaves a granule out, as PostgreSQL computes the WHERE of every row it sorts */
	bool		having;			/* the node runs a HAVING qual on the groups: the K best are the best that pass it, not the best of all groups */
	int			nord;			/* the groups leave sorted by ord[0..nord), keys of the node's tuple, for the pathkeys of the path (agg/plan/order.c); 0: in no order */
	SiftAggTopKItem ord[SIFT_AGG_MAX_TOPK_ITEMS];
	List	   *ord_expr;		/* of each item of ord, the expression of its key it sorts by (a COALESCE of the key, a flag), on the node's tuple (Vars of INDEX_VAR), or NULL; NIL: none has one */
	List	   *pgexpr;			/* the PostgreSQL expressions of the SVD_PG_EXPR derivations: their items (agg/expr/pg.h) */
	bool		constant_groups;	/* GROUP BY of expressions that read no column: no group when no row is read (the single set of no keys has a row only once a row was folded) */
	List	   *genref;			/* the Aggref of each SAGG_GEN_PG and SAGG_OSA aggregate, in the order of agg (agg/gen/gen.h) */
	bool		tid_range;		/* the WHERE bounds ctid: the rows whose heap row's ctid is in [tid_lo, tid_hi), as block << 16 | offset (agg/vet.h) */
	bool		may_raise;		/* true if any expression, agg, key, or unnest/join part of the spec may raise (SiftAggFuse refuses to fuse) */
	bool		date_range_raises;	/* true if the spec's only raising risk is date_bin/date_trunc 22008 on extreme BC dates/timestamps */
	uint8		fuse_paths_flags;	/* plan-time fuse path safety decision (SIFT_FUSE_PATHS_*); 0 means check at executor start */
	uint64		tid_lo;
	uint64		tid_hi;
	uint32		lock_k;			/* LIMIT + OFFSET of a query with no ORDER BY, HAVING or DISTINCT: any K groups with their exact aggregates answer it, so the group table takes no group after the K-th (0: all groups) */
	struct SiftAggMarker *marker;	/* the scope conjunct of the quals (agg/scope/marker.h); NULL: the quals hold none */
	struct SiftAggScopeRoute *route;	/* the scope whose summary routes the scan by the keys of a join of its pairs (agg/scope/route.h); NULL: none */
	struct SiftAggExec *exec;	/* what the node that runs the scan prepared of the expressions above that need the executor (agg/pg_exec.h); set when the node begins, never packed */
} SiftAggSpec;

/* the binning of a key that is a date_bin or date_trunc of its column (the column alone does not tell it), NULL for any other key */
static inline const SiftAggBin *
sift_agg_key_bin(const SiftAggSpec *spec, int key)
{
	for (int b = 0; b < spec->nbins; b++)
		if (spec->bin[b].key == key)
			return &spec->bin[b];
	return NULL;
}

/* What the scan of partition k reads (k = 0 when the table is not partitioned) */
static inline Oid
sift_agg_spec_part_oid(const SiftAggSpec *s, int k)
{
	return s->nparts > 0 ? s->part_index[k] : s->relid;
}

static inline bool
sift_agg_spec_part_is_table(const SiftAggSpec *s, int k)
{
	return s->nparts > 0 ? s->part_is_table[k] : s->is_table;
}

/* A column a row Top-N gives is one of the heap row of a winner: the winners are fetched by their address */
static inline bool
sift_agg_spec_rows_fetch(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nout; i++)
		if (s->out[i].from == SAGG_OUT_HEAP)
			return true;
	return false;
}

static inline bool
sift_agg_spec_rows_dim_fetch(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nout; i++)
		if (s->out[i].from == SAGG_OUT_DIM_HEAP)
			return true;
	return false;
}

/*
 * The vectors of a batch: argvec[j] is the argument of aggregate j, argvec[naggs + j] its second argument (sift.arg_max, sift.arg_min), and then the columns after the first of each
 * COUNT(DISTINCT (a, b, ..)), the ones of aggregate j from sift_agg_agg_xvec.
 */
static inline int
sift_agg_agg_xvec(const SiftAggSpec *s, int j)
{
	int			at = 2 * s->naggs;

	for (int i = 0; i < j; i++)
		at += s->agg[i].nxcols;
	return at;
}

/* and then the columns of the FILTER clauses, fcol[i] at sift_agg_spec_fvec + i */
static inline int
sift_agg_spec_fvec(const SiftAggSpec *s)
{
	return sift_agg_agg_xvec(s, s->naggs);
}

static inline int
sift_agg_spec_nvec(const SiftAggSpec *s)
{
	return sift_agg_spec_fvec(s) + s->nfcols;
}

static inline bool
sift_agg_spec_distinct(const SiftAggSpec *s)
{
	for (int j = 0; j < s->naggs; j++)
		if (s->agg[j].kind == SAGG_COUNT_DISTINCT)
			return true;
	return false;
}

/* An aggregate or key over sift.score(ctid): the rows of the fold have to come with their scores */
static inline bool
sift_agg_spec_reads_score(const SiftAggSpec *s)
{
	for (int i = 0; i < s->nkeys; i++)
		if (s->key[i].attno == SIFT_AGG_SCORE_ATTNO)
			return true;
	for (int j = 0; j < s->naggs; j++)
		if (sift_agg_kind_reads_column(s->agg[j].kind) && s->agg[j].arg.attno == SIFT_AGG_SCORE_ATTNO)
			return true;
	return false;
}

extern Bitmapset *sift_agg_numeric_paths(const SiftAggSpec *spec);
extern bool sift_agg_has_numeric_paths(const SiftAggSpec *spec);
extern bool sift_agg_path_avg_needs_check(const SiftAggCall *a);
extern int sift_agg_spec_path_avgs(const SiftAggSpec *spec);

/* What the planner side tells of the relation a jsonb qual or read is bound against */
typedef struct SiftAggRel
{
	Index		relid;
	Oid			reloid;			/* the index, or the table */
	const IndexOptInfo *index;	/* NULL for a sift_table */
	const SiftColRel *colrel;	/* NULL for a sift_table */
	const SiftStoreSchema *table;	/* a sift_table: the schema of its store, whose attributes are those of the table */
	const SiftStoreOps *ops;	/* the format of the index, NULL when it holds nothing of it (a stale index) */
	const Bitmapset *notnull;	/* the attributes no row of the scan has NULL: a NOT NULL constraint holds them, or an inner unnest takes them apart */
	bool		numeric_paths;
	bool		int_casts;		/* the integer cast of the `->>` text of a key reads its integer leaf (SiftJsonbOps.int_casts, which a plan may turn off: AggPlan.members) */
} SiftAggRel;

/*
 * agg/qual/jsonb.c: `doc ? 'k'`, jsonb_exists(doc, 'k') and jsonb_typeof(doc -> 'k') = 'type' (or IN a list of types) over a document of the index whose key is a leaf, as the element of
 * SiftAggSpec.jsonqual the scan keys are made from; and `doc ->> 'k'` and `(doc ->> 'k')::float8` as a column of the scan. NULL / false when the leaf does not hold what the query asks.
 */
extern List *sift_agg_json_qual(const SiftAggRel *rel, const Expr *clause);
extern bool sift_agg_json_read(const SiftAggRel *rel, const Expr *e, SiftAggCol *out);
/*
 * `(doc -> .. ->> 'k')::float8`, and from PostgreSQL 18 on `(doc -> .. -> 'k')::type` (float8, and of a member of a map an integer), of a member of a map of float8 values of a document or of a path the
 * index declares float8, as a column of the scan (jleaf the leaf of the values), and the keys from the document; the text of a path the index declares is its leaf alone, with no keys (NIL)
 */
extern bool sift_agg_json_map_member(const SiftAggRel *rel, const Expr *e, SiftAggCol *out, List **path);
extern bool sift_agg_values_exact(const SiftAggRel *rel);
/* The leaves of the relation: those of its index, or of the store of its table */
extern const struct SiftColSchema *sift_agg_rel_leaves(const SiftAggRel *rel);
/* the virtual attribute of the member of a map e reads (sift_agg_member_vatt), and its type; InvalidAttrNumber: e reads none */
typedef int (*SiftAggMemberVatt) (void *arg, const Expr *e, Oid *typid);

/*
 * e with every jsonb_typeof(doc -> 'key') of a shredded scalar key as a Var of the virtual attribute SIFT_AGG_JTYPE_VATT + leaf (varno rel->relid, a copy), and with values every
 * `doc ->> 'key'` and its float8 cast as one of the text or float8 kind: the scan reads a value a leaf cannot hold from the exception of its chunk, which a scan key (a FILTER) does not; the column such a Var is.
 * A key test (`?`, `?|`, `?&`) of a NOT NULL document, or one read for its truth alone (truth: e is a WHERE or FILTER clause), is the presence of its keys (SIFT_AGG_JPRES_VATT); a containment
 * read for its truth alone is the conjunction of the tests of its leaves (agg/qual/contains.h)
 */
extern Expr *sift_agg_json_vars(const SiftAggRel *rel, const Expr *e, bool values, bool truth, SiftAggMemberVatt member, void *arg);
extern bool sift_agg_json_group(const SiftAggRel *rel, const Expr *e, SiftAggCol *out);
extern bool sift_agg_json_type_col(const SiftAggRel *rel, const Var *v, SiftAggCol *out);
/* The statement reads the type and the value of one key apart from the scan keys: PostgreSQL's own plan decides which values it reads */
extern bool sift_agg_json_type_clash(const SiftAggSpec *s);
/* The attribute a column is an input of an expression or a qual by: its own, or the virtual one of what it reads of a key of a document */
static inline int
sift_agg_col_input_attno(const SiftAggCol *c)
{
	if (c->jmember > 0)
		return sift_agg_member_vatt(c->jmember, c->jsonb_cast);
	if (c->jleaf == 0)
		return c->attno;
	return sift_agg_jvatt_base(c->jtype, c->jint, c->typid) + c->jleaf - 1;
}

/* The attribute a batch of the scan holds the column in: a value of a key of a document is the leaf of the key (SIFT_AGG_JLEAF_VATT), its type or presence the virtual one of it */
static inline int
sift_agg_col_batch_attno(const SiftAggCol *c)
{
	if (c->jleaf == 0)
		return c->attno;
	return c->jtype ? sift_agg_col_input_attno(c) : SIFT_AGG_JLEAF_VATT + c->jleaf - 1;
}

/* The keys from the document to member jmember of a map (SiftAggSpec.jmembers) */
static inline List *
sift_agg_member_path(const SiftAggSpec *s, int jmember)
{
	List	   *path = list_copy_tail(list_nth(s->jmembers, jmember - 1), 3);

	return path != NIL && IsA(llast(path), Const) ? list_truncate(path, list_length(path) - 1) : path;
}

static inline const Const *
sift_agg_member_numeric_match(const SiftAggSpec *s, int jmember)
{
	const Node *last = llast((List *) list_nth(s->jmembers, jmember - 1));

	return IsA(last, Const) ? (const Const *) last : NULL;
}

/* The column of the scan the virtual attribute of a member is (sift_agg_member_vatt): the attribute of its document, the leaf of its values, the type and the cast */
static inline SiftAggCol
sift_agg_member_col(const SiftAggSpec *s, int attno)
{
	const int	at = (attno - SIFT_AGG_JMEMBER_VATT) / 2;
	const List *m = list_nth(s->jmembers, at);

	return (SiftAggCol) {.attno = intVal(linitial(m)),.typid = (Oid) intVal(lthird(m)),.jleaf = intVal(lsecond(m)) + 1,.jmember = at + 1,.jsonb_cast = (attno - SIFT_AGG_JMEMBER_VATT) % 2 == 1};
}

/* The column of the scan a virtual attribute of a key of document attribute att is: the type or the presence, the text or a cast of it, of the key whose leaf is in the attribute */
static inline SiftAggCol
sift_agg_vatt_col(int attno, int att, Oid typid, int scale)
{
	return (SiftAggCol) {.attno = att,.typid = typid,.scale = scale,.jleaf = sift_agg_vatt_leaf(attno) + 1,.jtype = sift_agg_vatt_is_type(attno),.jint = sift_agg_vatt_is_int_cast(attno)};
}

/* The column of the scan of the spec a virtual attribute is: a member of a map, or what it reads of a key of a document */
static inline SiftAggCol
sift_agg_spec_vatt_col(const SiftAggSpec *s, int attno, Oid typid, int scale)
{
	return sift_agg_vatt_is_member(attno) ? sift_agg_member_col(s, attno) : sift_agg_vatt_col(attno, attno, typid, scale);
}
/* e is doc -> 'k' or doc['k'] (as_text false), or doc ->> 'k' or its #>> '{}' (as_text true), of a column doc and a constant text key */
extern bool sift_agg_json_member(const Expr *e, bool as_text, const Var **doc, const char **key);
/* the jsonb column e is a chain of ->, ->> and subscripts with constant object keys over (NULL: it is not one), and the keys in order (NIL: e is the column) */
extern const Var *sift_agg_doc_chain(const Expr *e, List **path);
/* e is a shredded jsonb attribute of the relation: the column of the index (1-based) or the attribute of the table that holds it */
extern bool sift_agg_json_doc_att(const SiftAggRel *rel, const Expr *e, int *att);

typedef enum SiftAggJsonExc
{
	SAGG_JX_NULL,					/* a JSON null, or a value whose cast is NULL */
	SAGG_JX_VALUE,
	SAGG_JX_RAISES,				/* PostgreSQL's cast of the value raises: sift_agg_json_exception_raise raises its error */
	SAGG_JX_INEXACT				/* the integer cast of a number a float8 leaf holds rounded (a tie, x.5, or an integer past 2^52): the decimal of the document decides it */
} SiftAggJsonExc;

typedef struct SiftAggJsonValue
{
	const char *text;			/* SAGG_C_TEXT */
	uint32		tlen;
	Datum		value;			/* the float8, bool or integer of the cast */
} SiftAggJsonValue;

/* the integer an integer vector holds of the bool or integer value of a cast */
static inline int64
sift_agg_json_int(Oid typid, Datum value)
{
	switch (typid)
	{
		case INT2OID:
			return DatumGetInt16(value);
		case INT4OID:
			return DatumGetInt32(value);
		case INT8OID:
			return DatumGetInt64(value);
		default:
			return DatumGetBool(value);
	}
}

static inline double
sift_agg_json_float(Oid typid, Datum value)
{
	return typid == FLOAT4OID ? sift_f4_datum_wide(value) : DatumGetFloat8(value);
}

/* The value of an exception as a column of class cls reads it (the `->>` text, its float8 or bool cast, or the cast of the jsonb to float8 or an integer), without raising: the scan raises only for the rows it keeps */
extern SiftAggJsonExc sift_agg_json_exception_read(Oid typid, bool jsonb_cast, const char *payload, uint32 len, MemoryContext cx, SiftAggJsonValue *out);
extern void sift_agg_json_exception_raise(Oid typid, bool jsonb_cast, const char *payload, uint32 len, MemoryContext cx);
/*
 * The integer cast of the jsonb of a number a float8 leaf holds, as numeric rounds it: SAGG_JX_RAISES when the type cannot hold it (sift_agg_json_float_int_raise raises PostgreSQL's error), SAGG_JX_INEXACT
 * when the decimals the leaf rounds to f do not all cast to one integer, which only the document of the row tells
 */
extern SiftAggJsonExc sift_agg_json_float_int(Oid typid, double f, Datum *out);
extern void sift_agg_json_float_int_raise(Oid typid, double f);
/* The member the keys lead to from the jsonb of the payload (a jsonb datum of len bytes), as the payload of one, made in cx; false: none (a key is missing, or a value on the way is no object) */
extern bool sift_agg_json_payload_member(const char *payload, uint32 len, const List *keys, MemoryContext cx, const char **out, uint32 *outlen);
/* the number of elements of the jsonb of the payload, a value of a list jsonb_array_length reads (SiftJsonbOps.array_length): false when it is no array, whose error sift_agg_json_array_length_raise raises */
extern bool sift_agg_json_array_length(const char *payload, uint32 len, MemoryContext cx, int64 *n);
extern void sift_agg_json_array_length_raise(const char *payload, uint32 len, MemoryContext cx);
/* `doc ? 'k'` of a key whose leaf the scan reads the presence of: the virtual attribute of the presence (InvalidAttrNumber: none) */
extern int	sift_agg_json_presence(const SiftAggRel *rel, const Expr *clause);

extern PGDLLIMPORT const CustomScanMethods sift_agg_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_ordered_plan_methods;

/* Prepares the expressions of spec that need the executor (agg/pg_exec.h) under the node ps, which begins: spec.exec */
extern void sift_agg_exec_begin(SiftAggSpec *spec, struct PlanState *ps);
extern void sift_agg_exec_rebind_vqual(SiftAggSpec *spec, MemoryContext cx);
extern void sift_agg_exec_reset(const SiftAggSpec *spec);

extern void sift_agg_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
/* The executor parameters of every expression of the spec the node evaluates (sift_agg_collect_params), appended to *out: its custom_exprs */
extern void sift_agg_spec_collect_params(const SiftAggSpec *spec, List **out);
/*
 * The aggregate of the statement over the columns of index ix (open as irel) of rel, or of the store of a sift_table, without its WHERE quals, for a scan that brings its own rows (agg/hybrid/plan.c): the keys and aggregates in
 * *spec, the entries of the rows the aggregate leaves in *scan_tlist (the keys, then the aggregates), the grouping expressions in *group_exprs; false when the index does not hold what the statement reads.
 * extra is the GroupPathExtraData of the upper path. sift_agg_plan_shape says whether the statement is of the shape the aggregate scan serves (one table, no windows or DISTINCT ON).
 */
extern bool sift_agg_compile_aggregate(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, IndexOptInfo *ix, Relation irel, const SiftStoreSchema *table, void *extra, SiftAggSpec *spec,
									  List **scan_tlist, List **group_exprs);
extern bool sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
/* is vector v of a batch (the argvec of sift_agg_group_update) one the generic or ordered-set aggregates of the spec read (agg/gen/gen.c) */
extern bool sift_agg_vec_of_gen(const SiftAggSpec *spec, int v);

/* is vector v of a batch one that folds a NaN: the argument of an aggregate that takes it, a column of a COUNT(DISTINCT (a, b, ..)) (its NaN is a value of the key, agg/distinct/key.c),
 * or a numeric column of the FILTER clauses (agg/filter/eval.c puts a NaN above every number) */
static inline bool
sift_agg_vec_takes_nan(const SiftAggSpec *spec, int v)
{
	const int	f = v - sift_agg_spec_fvec(spec);

	if (f >= 0 && f < spec->nfcols)
		return spec->fcol[f].typid == NUMERICOID && spec->fcol[f].derive == 0;
	if (v >= 2 * spec->naggs)
		return true;
	return (v < spec->naggs && sift_agg_kind_reads_column(spec->agg[v].kind) && (sift_agg_agg_takes_nan(&spec->agg[v]) || spec->agg[v].nxcols > 0)) ||
		sift_agg_vec_of_gen(spec, v);
}
extern bool sift_agg_agg_kind(const Aggref *a, SiftAggKind *kind);
extern bool sift_agg_kind_takes(SiftAggKind kind, Oid typid);
/* The aggregate of the facts of a join as a scan of the index (the tuple of its scan tlist): false when a key, an aggregate or a qual of the facts is not one the scan decides (agg/scope/plan.c adds the members of a scope key) */
extern bool sift_agg_compile_fact(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, IndexOptInfo *ix, GroupPathExtraData *extra, SiftAggSpec *spec, List **scan_tlist);
/* stddev, variance, bool_or and bool_and by name and argument type (group_ext.c) */
extern bool sift_agg_ext_kind(const char *name, Oid argtype, SiftAggKind *kind);
/* the methods of the path of the aggregate scan (agg/plan/rewrite.c makes the paths of its Top-K) */
extern const CustomPathMethods *sift_agg_group_methods(void);
extern List *sift_agg_spec_pack(const SiftAggSpec *s);
/* The spec of a plan; with the parameters of an execution (NULL: while planning), the external parameters its PostgreSQL expressions read are their values */
extern SiftAggSpec *sift_agg_spec_unpack(const List *l, ParamListInfo params);
extern void sift_agg_scope_route_free(struct SiftAggScopeRoute *r);
static inline void
sift_agg_spec_free(SiftAggSpec *spec)
{
	if (spec == NULL)
		return;
	if (spec->ext != NULL)
		pfree(spec->ext);
	if (spec->route != NULL)
		sift_agg_scope_route_free(spec->route);
	pfree(spec);
}
/* The attribute of the parent that a column of the plan names, in the relation of partition source the node reads */
static inline AttrNumber
sift_agg_spec_source_attno(const SiftAggSpec *spec, int source, AttrNumber attno)
{
	return spec->nparts > 0 && attno > 0 && attno <= spec->part_ncols ? spec->part_attno[source * spec->part_ncols + attno - 1] : attno;
}

/* The plan as partition source of the node reads it: its batch quals name the attributes of the partition, which numbers its columns as it was made */
extern const SiftAggSpec *sift_agg_spec_of_source(const SiftAggSpec *spec, int source);
/* The plan reads the columns of a sift_table only where sift_agg_spec_of_source renames them for a partition that numbers its columns otherwise: no unnest or join, no jsonb key or member, no text search */
extern bool sift_agg_spec_renames(const SiftAggSpec *spec);

/* The groups: keys and aggregates folded from batches, then every group once */
typedef struct SiftAggGroup SiftAggGroup;
struct SiftAggBudget;

/* desc is the tuple the groups leave as: its attributes are the keys then the aggregates */
extern SiftAggGroup *sift_agg_group_new(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc);
/* The same with the bytes the groups may hold before they spill (sift_agg_group_new: hash memory) */
extern SiftAggGroup *sift_agg_group_new_within(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc, uint64 budget);
extern void sift_agg_group_set_budget(SiftAggGroup *g, struct SiftAggBudget *exec_budget);
extern void sift_agg_group_set_filter_all_true(SiftAggGroup *g, uint64 mask);
typedef void (*SiftAggRowPrepareFn) (void *arg);
extern void sift_agg_group_set_row_prepare(SiftAggGroup *g, SiftAggRowPrepareFn fn, void *arg);
extern struct SiftAggBudget *sift_agg_group_exec_budget(SiftAggGroup *g);
/* keyvec[i] is key i and argvec[j] the argument of aggregate j (NULL for count(*)); the rows are those of bs */
extern void sift_agg_group_update(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
/* The derived columns of a batch that go to the groups g (NULL: elsewhere). A column only the aggregates with a FILTER read is computed for the rows their clauses keep */
typedef struct SiftAggDerived SiftAggDerived;
extern void sift_agg_derive_batch(SiftAggGroup *g, SiftAggDerived *derived, int nderive, const SiftBatchSel *bs, SiftVec *const *argvec);
/* The vector of dv for the rows of bs, into dv->out */
extern void sift_agg_derived_eval(SiftAggDerived *dv, const SiftBatchSel *bs);
/* Rows that no key or filter tells apart, for a statement of count(*) alone (sift_agg_spec_count_only) */
extern bool sift_agg_spec_count_only(const SiftAggSpec *spec);
/* The grouping set every other lies inside, when the states of every aggregate add exactly: the scan updates it alone and sums the others from it (agg/group/sets.c); -1 for none */
extern int	sift_agg_spec_fold_set(const SiftAggSpec *spec);
extern void sift_agg_group_add_rows(SiftAggGroup *g, uint64 n);
extern void sift_agg_group_finish(SiftAggGroup *g);
/* A state of a group may hold the overflow of a float sum or of a variance, which sift_agg_group_finish raises (agg/group/int.h: group_acc_may_overflow), or may raise as it merges (sift_agg_merge_may_raise) */
extern bool sift_agg_group_may_overflow(const SiftAggGroup *g);
/* The next group as the Datums of the keys then the aggregates; false after the last */
extern bool sift_agg_group_next(SiftAggGroup *g, Datum *values, bool *isnull);
extern uint64 sift_agg_group_bytes(const SiftAggGroup *g);
extern uint64 sift_agg_group_budget(const SiftAggGroup *g);
extern void sift_agg_group_spill_stats(const SiftAggGroup *g, uint64 *puts, uint64 *bytes);
extern uint64 sift_agg_group_spill_parts(const SiftAggGroup *g);
extern void sift_agg_group_free(SiftAggGroup *g);
/* The groups of from, a finished table of the same statement and one set of keys, merged into into by their states; false when into spilled (agg/group/rec.c) */
extern bool sift_agg_group_absorb(SiftAggGroup *into, SiftAggGroup *from);
/* A row of a COUNT(DISTINCT) of a participant of a parallel run: the bytes of its key (the group and the value, or the value of a set of no keys) */
typedef void (*SiftAggDistPut) (void *arg, uint32 set_idx, uint32 slot, const void *bytes, uint32 len);
extern void sift_agg_group_scan_sink(SiftAggGroup *g, SiftAggDistPut put, void *arg);
/* v * 10^-scale as the numeric PostgreSQL makes of the digits: the scale is its display scale */
extern Datum sift_agg_scaled_numeric(SiftI128 v, int scale);
extern const char *sift_agg_group_mode(const SiftAggGroup *g);

/* The scan: every batch of rows of the index of the spec goes to the group (or to the function of the caller) */
/* Why the rows of a batch are checked against the heap (agg/vet.c): none, the visibility map leaves them in doubt, the inserts of their part are not settled, the map's fence failed, they are
 * the rows of a write buffer slab, or of an unsettled part a column delta patches */
typedef enum SiftVetWhy
{
	SIFT_VET_NONE,
	SIFT_VET_VM,
	SIFT_VET_UNSETTLED,
	SIFT_VET_FENCE,
	SIFT_VET_L0_SLAB,
	SIFT_VET_COL_DELTA,
	SIFT_VET_NWHY
} SiftVetWhy;

typedef struct SiftAggScanStats
{
	uint64		batches;
	uint64		grans;			/* granules (units) the scan read, and those the zones and the skipping indexes ruled out unread */
	uint64		grans_pruned_zone;
	uint64		grans_pruned_bloom;
	uint64		grans_pruned_skip;
	uint64		grans_pruned_dict;	/* granules a dictionary of the part said no row of passes, ruled out unread */
	uint64		sparse_decodes;		/* element dictionary columns decoded only across surviving runs */
	uint64		grans_pruned_tid;
	uint64		grans_pruned_router;
	uint64		l0_slabs_read;
	uint64		bytes_compressed;
	uint64		bytes_decoded;
	SiftScanCacheStats cache;
	uint64		window_granules, window_parts, window_batches;
	uint64		aio_batches, aio_blocks;
	uint64		grans_threaded, grans_replayed;
	uint64		grans_pruned_search;	/* ... and those none of whose rows is in the match set of the statement's text query */
	uint64		point_rows;		/* the rows of the granules read that the point directory of the index named (col/f2/point_dir.h) */
	uint64		src_filters;	/* the equalities of a periodic calendar step whose ranges the source left the granules outside of unread (agg/periodic.c) */
	uint64		rows;
	uint64		heap_vet_rows;
	uint64		heap_vet_blocks;	/* the distinct heap blocks of the rows of each batch checked against the heap */
	uint64		heap_vet_why[SIFT_VET_NWHY];	/* heap_vet_rows by why they were checked */
	uint64		log_vet_rows;
	uint64		heap_rows_dead;
	uint64		dirty_rows;
	bool		derived_preagg_used;
	bool		derived_preagg_cube_set;
	int16		derived_preagg_cube;
	Oid			derived_preagg_oid;
	SiftDeltaStats coverage;
	uint64		global_rollups_used;
	uint64		unmerged_delta_parts;
	uint64		grans_preagg;	/* granules answered from their pre-aggregates (col/f2/agg/preagg.h) */
	uint64		grans_preagg_delta;	/* ... of them, those corrected for dead rows */
	uint64		grans_preagg_super;	/* the groups of them answered as one from the summary of the group */
	uint64		grans_preagg_net;	/* ... those answered net of the rows the statement leaves out that their summaries keep apart (exceptions) */
	uint64		grans_except_read;	/* the granules whose rows left out were kept apart but that were read all the same */
	uint64		heap_reread_rows;	/* rows whose value the leaves cannot hold, read again: the document an unnest takes apart from the heap, the value of a JSON key from its payload or heap row */
	uint64		grans_reread;	/* ... the granules read that hold such a row */
	uint64		chunks;			/* passes of a scan that takes the hits of a text query as bridges */
	uint64		bridge_tids;
	uint64		bridge_rows;	/* the rows the scan read that the bridges keep: the matches it found in the store */
	uint64		global_order_reads;	/* row Top-Ns answered off an order of the key the store keeps (the order arrays of Format 1), not off its units */
	uint64		global_order_fetches;
	uint32		dist_stream_units;	/* the units a count(DISTINCT) read in the order of the zones of its column (agg/sweep_dist.c), and whether it gave the sweep up */
	bool		dist_stream_given_up;
	uint64		run_heads;		/* units of a row Top-N whose best rows the heads of their sorted runs gave, not read (Format 1) */
	uint64		rows_skipped;	/* the first rows of SiftAggSpec.skip_rows the store passed over unread: the rows of the Top-N follow them */
	uint64		dict_mat_elems;	/* element dictionary entries materialized to StrView during unnest */
	uint64		xtest_elems_tested;	/* elements evaluated by early element row tests */
	uint64		dim_probes;		/* star dimension key probes during unnest */
} SiftAggScanStats;

/* The next chunk of the hits of the spec's text query as a finalized bridge that holds no lossy page, false at the end of the hits */
typedef bool (*SiftAggChunkFn) (void *arg, const SiftTidBridge **bridge);

/* agg/text.c: the text query of a statement of the aggregate (the planner reads it from the quals, the executor feeds it to the scan as chunks) */
/* A text index of the rel that holds every row the query reads: the whole table, or the rows of a predicate the query implies */
extern bool sift_agg_text_index(const IndexOptInfo *ix);
/* The arms of a search are at most this many: the product of the branches of its ANDed clauses */
#define SIFT_AGG_TEXT_MAX_ARMS	16
/* The clause is a search of a text index of rel, or an OR of searches of one: that index, and in branches the query (a text Const or $n) of each */
extern IndexOptInfo *sift_agg_text_match(RelOptInfo *rel, RestrictInfo *ri, List **branches);
/* The clause is a match of a text index of the relation, which no scan key or batch qual decides */
extern bool sift_agg_text_clause(RelOptInfo *rel, RestrictInfo *ri);
/* touch: the fraction of the rows of the store that the scan of the chunks reads (the granules the hits are in) */
extern double sift_agg_text_cost(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *text, List *quals, List *arms, double *touch);
/* A btree or bitmap path on the other conditions of rel reads fewer rows than the scan walks postings (postings: the rows the text query matches), unless sift.agg_force is on: PostgreSQL's plan stands */
extern bool sift_agg_search_key_first(PlannerInfo *root, RelOptInfo *rel, double postings);

typedef struct SiftAggText SiftAggText;
/* The hits of the arms of the spec's search; a hit whose text the index leaves undecided is decided on the text of the row of heap the snapshot sees */
extern SiftAggText *sift_agg_text_open(const SiftAggSpec *spec, Relation heap, Snapshot snapshot, MemoryContext parent);
extern bool sift_agg_text_chunk(void *text, const SiftTidBridge **bridge);
extern void sift_agg_text_close(SiftAggText *t);

/*
 * The fold of the rows of a scan into the groups, which the zone scan of the format (core/store/ops.h) drives with the rows of a scan of the index and a caller with the rows of its own (agg/hybrid/exec_fold.c): sift_agg_fold_batch_scored
 * takes a batch of rows (the ColView of each leaf, indexed by leaf; sift_agg_fold_cols are the ones to decode), the live ones decided by the stored values and the maybe ones they could not decide;
 * the recheck says whether the heap keeps a maybe row (visible, and passing the quals the scan holds); the visibility map is trusted for the batch only while vm_trusted(vm_arg) says so after
 * it was read (NULL: always). A fold lives in the memory context it began in.
 */
typedef struct SiftAggScan SiftAggFold;
typedef bool (*SiftAggRecheck) (void *arg, uint64 key);

/* The columns a fold reads: their column of the index (1-based), their leaf in the store and the class of their values */
typedef struct SiftAggFoldCol
{
	int			attno;
	int			leaf;
	SiftAggClass cls;
	int			scale;			/* a numeric: the digits after the point of the scaled integer the leaf holds */
} SiftAggFoldCol;

/* The rows of a batch as the vectors of the keys and of the arguments of the aggregates (keyvec[i] is key i, argvec[j] the argument of aggregate j); what a scan hands each batch to */
typedef void (*SiftAggBatchFn) (void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
typedef struct SiftAggScan SiftAggScan;

/* The rows the scan keeps go to rows (agg/topn/rows.h) instead of the groups */
typedef struct SiftAggRows SiftAggRows;

/*
 * The arms of a cohort of SiftAggFuse (agg/fuse/fuse.h) that scan the same index with the same keys, in one pass: the rows are looked at in the heap once and every arm folds them into its groups. arms[0]
 * is the leader, whose keys, heap and snapshot the pass uses.
 */
struct SiftAggFuseCohort;

struct SiftClause;

struct SiftAggStarRun;

/*
 * An arm of a pass: its spec (with the columns of its gate when the arms have different keys), its groups, the gate: the rows of the pass it takes (NULL: all), and the dimensions of its star join
 * (NULL: none), read in one pass, that its rows go through before its groups
 */
typedef struct SiftAggScanArm
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggScanStats *stats;
	const struct SiftClause *gate;
	struct SiftAggStarRun *star;
} SiftAggScanArm;

#endif							/* SIFT_AGG_ENGINE_H */
