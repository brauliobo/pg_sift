#ifndef SIFT_AGG_ENGINE_H
#define SIFT_AGG_ENGINE_H
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_ile[])(void);
#include "core/host.h"
#include "core/runtime.h"
#include "agg/vec.h"
#include "agg/planning.h"
typedef __int128 SiftWinI128 __attribute__((aligned(8)));
typedef unsigned __int128 SiftWinU128 __attribute__((aligned(8)));
typedef enum SiftDateBinStatus
{
	SDB_OK = 0,
	SDB_ORIGIN_RANGE,			/* origin out of range (infinite) */
	SDB_STRIDE_MONTHS,			/* timestamps cannot be binned into intervals containing months or years */
	SDB_INTERVAL_RANGE,			/* interval out of range: the stride's microseconds, or the difference of the source and the origin, overflow */
	SDB_STRIDE_NOT_POSITIVE,	/* stride must be greater than zero */
	SDB_TS_RANGE				/* timestamp out of range */
} SiftDateBinStatus;
typedef struct SiftDateBin
{
	int64		stride_us;
	int64		origin;
	bool		date_source;
	bool		out_date;
	SiftDateBinStatus stride_status;	/* what the stride and the origin raise for any finite source */
} SiftDateBin;
#define sift_datebin_one ((SiftDateBinStatus (*)(const SiftDateBin *b, int64 ts, int64 *out)) sift_vtbl_agg_exec_host_pg[104])
#define sift_datebin_batch ((SiftDateBinStatus (*)(const SiftDateBin *b, const SiftBatchSel *bs, const SiftVec *in, int64 *out, uint32 *err_row)) sift_vtbl_agg_exec_host_pg[102])
#define sift_datebin_message ((const char *(*)(SiftDateBinStatus s)) sift_vtbl_agg_exec_host_pg[103])
#define SIFT_WINX_MAX_OFFSET	4096
#include "postgres.h"
#include "nodes/pathnodes.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "catalog/pg_type_d.h"
#include "access/skey.h"
#include "executor/executor.h"
#include "utils/rel.h"
#include "nodes/extensible.h"
#include "core/ffi.h"
#include "core/span.h"
#include "col/ffi.h"
#include "access/stratnum.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/lsyscache.h"
extern PGDLLIMPORT bool sift_enable_agg;
extern bool sift_planning_without_sift_agg;
extern PGDLLIMPORT bool sift_enable_dim_cache;
extern PGDLLIMPORT bool sift_agg_exact_float;
extern PGDLLIMPORT bool sift_agg_force;
extern void sift_agg_define_gucs(void);
extern void sift_agg_force_price(Path *p);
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
static inline bool
sift_agg_kind_valued(SiftAggKind kind)
{
	return kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT;
}
static inline SiftAggKind
sift_agg_kind_base(SiftAggKind kind)
{
	return kind == SAGG_SUM_DISTINCT ? SAGG_SUM : kind == SAGG_AVG_DISTINCT ? SAGG_AVG : kind;
}
#define SIFT_AGG_MAX_KEYS	32
#define SIFT_AGG_MAX_DCOLS	8		/* the columns of a COUNT(DISTINCT (a, b, ..)) */
#define SIFT_AGG_MAX_FILTERS	64		/* the distinct FILTER (WHERE ..) clauses of a statement: one bit of a row's mask each (agg/filter/ffi.h) */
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
#define SIFT_AGG_SCALE_DATUM	(-1)
typedef enum SiftAggSrc
{
	SAGG_SRC_ATTR = 0,			/* a leaf of the index: the first one of attno, or the one jleaf names */
	SAGG_SRC_DIM,					/* column slot of the dimension dim of a star join */
	SAGG_SRC_ELEM					/* the element of the unnested array of the index */
} SiftAggSrc;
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
	Oid			collid;			/* a key: the collation its type is grouped under (the interner of a generic key, agg/ffi.h) */
} SiftAggCol;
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
static inline bool
group_is_gen(const SiftAggCall *a)
{
	return a->kind == SAGG_GEN_PG || a->kind == SAGG_OSA;
}
static inline SiftNanOp
sift_agg_nan_op(const SiftAggCall *a)
{
	return sift_nan_op(sift_agg_kind_base(a->kind) == SAGG_AVG, a->arg.typid == FLOAT4OID);
}
static inline bool
sift_agg_agg_takes_nan(const SiftAggCall *a)
{
	return a->kind == SAGG_COUNT || a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_MIN || a->kind == SAGG_MAX || sift_agg_kind_valued(a->kind) ||
		(a->kind == SAGG_COUNT_DISTINCT && a->nxcols == 0);
}
typedef struct SiftAggFunc
{
	int			nargs;
	int			key[SIFT_AGG_MAX_KEYS];
} SiftAggFunc;
typedef struct SiftAggBin
{
	int			key;			/* the index into SiftAggSpec.key */
	int64		stride_us;
	int64		origin;
	bool		date_source;
	bool		out_date;
	SiftDateBinStatus status;	/* the error of PostgreSQL the stride or the origin raises for every finite source (a stride with months): the scan raises it for the first such row */
} SiftAggBin;
typedef enum SiftAggDeriveKind
{
	SVD_NONE = 0,
	SVD_STRLEN,					/* length(text) of src: the characters (the bytes in a single-byte encoding), as the type of the key or argument says */
	SVD_URL_HOST,				/* regexp_replace(src, '^https?://(?:www\\.)?([^/]+)/.*$', '\\1') */
	SVD_EXTRACT,				/* extract(minute or hour FROM src), src a timestamp; aux is the unit in microseconds */
	SVD_CASE_STR,				/* CASE WHEN cond[0] = cval[0] AND .. THEN src ELSE the constant END, text */
	SVD_ARITH,					/* + - * of float8 columns (src, cond[0..]) and a constant (aux): the postfix tokens in cval, agg/plan/ffi.h; the batches of an unnest only */
	SVD_NUM_EXPR,				/* the exact scaled-integer product of up to three affine factors of numeric columns (agg/expr/pg.h) */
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
typedef struct SiftAggTopKItem
{
	int			pos;
	Oid			sortop;
	Oid			collid;
	bool		nulls_first;
} SiftAggTopKItem;
#define SIFT_AGG_MAX_TOPK_ITEMS	12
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
	bool		rows;			/* ORDER BY .. LIMIT of the rows of one table, not of groups: the keys are the sort columns (then the columns of the dimensions the rows carry), topk the K, and the node gives the rows it fetches from the heap (agg/topn/ffi.h); the aggregates are those of the whole set the rows carry */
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
	bool		tid_range;		/* the WHERE bounds ctid: the rows whose heap row's ctid is in [tid_lo, tid_hi), as block << 16 | offset (agg/ffi.h) */
	bool		may_raise;		/* true if any expression, agg, key, or unnest/join part of the spec may raise (SiftAggFuse refuses to fuse) */
	bool		date_range_raises;	/* true if the spec's only raising risk is date_bin/date_trunc 22008 on extreme BC dates/timestamps */
	uint8		fuse_paths_flags;	/* plan-time fuse path safety decision (SIFT_FUSE_PATHS_*); 0 means check at executor start */
	uint64		tid_lo;
	uint64		tid_hi;
	uint32		lock_k;			/* LIMIT + OFFSET of a query with no ORDER BY, HAVING or DISTINCT: any K groups with their exact aggregates answer it, so the group table takes no group after the K-th (0: all groups) */
	struct SiftAggMarker *marker;	/* the scope conjunct of the quals (agg/scope/ffi.h); NULL: the quals hold none */
	struct SiftAggScopeRoute *route;	/* the scope whose summary routes the scan by the keys of a join of its pairs (agg/scope/ffi.h); NULL: none */
	struct SiftAggExec *exec;	/* what the node that runs the scan prepared of the expressions above that need the executor (agg/ffi.h); set when the node begins, never packed */
} SiftAggSpec;
static inline const SiftAggBin *
sift_agg_key_bin(const SiftAggSpec *spec, int key)
{
	for (int b = 0; b < spec->nbins; b++)
		if (spec->bin[b].key == key)
			return &spec->bin[b];
	return NULL;
}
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
static inline int
sift_agg_agg_xvec(const SiftAggSpec *s, int j)
{
	int			at = 2 * s->naggs;
	for (int i = 0; i < j; i++)
		at += s->agg[i].nxcols;
	return at;
}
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
extern bool sift_agg_json_read(const SiftAggRel *rel, const Expr *e, SiftAggCol *out);
extern bool sift_agg_json_map_member(const SiftAggRel *rel, const Expr *e, SiftAggCol *out, List **path);
extern const struct SiftColSchema *sift_agg_rel_leaves(const SiftAggRel *rel);
typedef int (*SiftAggMemberVatt) (void *arg, const Expr *e, Oid *typid);
extern Expr *sift_agg_json_vars(const SiftAggRel *rel, const Expr *e, bool values, bool truth, SiftAggMemberVatt member, void *arg);
extern bool sift_agg_json_type_col(const SiftAggRel *rel, const Var *v, SiftAggCol *out);
static inline int
sift_agg_col_input_attno(const SiftAggCol *c)
{
	if (c->jmember > 0)
		return sift_agg_member_vatt(c->jmember, c->jsonb_cast);
	if (c->jleaf == 0)
		return c->attno;
	return sift_agg_jvatt_base(c->jtype, c->jint, c->typid) + c->jleaf - 1;
}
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
static inline SiftAggCol
sift_agg_member_col(const SiftAggSpec *s, int attno)
{
	const int	at = (attno - SIFT_AGG_JMEMBER_VATT) / 2;
	const List *m = list_nth(s->jmembers, at);
	return (SiftAggCol) {.attno = intVal(linitial(m)),.typid = (Oid) intVal(lthird(m)),.jleaf = intVal(lsecond(m)) + 1,.jmember = at + 1,.jsonb_cast = (attno - SIFT_AGG_JMEMBER_VATT) % 2 == 1};
}
static inline SiftAggCol
sift_agg_vatt_col(int attno, int att, Oid typid, int scale)
{
	return (SiftAggCol) {.attno = att,.typid = typid,.scale = scale,.jleaf = sift_agg_vatt_leaf(attno) + 1,.jtype = sift_agg_vatt_is_type(attno),.jint = sift_agg_vatt_is_int_cast(attno)};
}
static inline SiftAggCol
sift_agg_spec_vatt_col(const SiftAggSpec *s, int attno, Oid typid, int scale)
{
	return sift_agg_vatt_is_member(attno) ? sift_agg_member_col(s, attno) : sift_agg_vatt_col(attno, attno, typid, scale);
}
extern bool sift_agg_json_member(const Expr *e, bool as_text, const Var **doc, const char **key);
extern const Var *sift_agg_doc_chain(const Expr *e, List **path);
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
extern SiftAggJsonExc sift_agg_json_exception_read(Oid typid, bool jsonb_cast, const char *payload, uint32 len, MemoryContext cx, SiftAggJsonValue *out);
extern void sift_agg_json_exception_raise(Oid typid, bool jsonb_cast, const char *payload, uint32 len, MemoryContext cx);
extern SiftAggJsonExc sift_agg_json_float_int(Oid typid, double f, Datum *out);
extern void sift_agg_json_float_int_raise(Oid typid, double f);
#define sift_agg_json_payload_member ((bool (*)(const char *payload, uint32 len, const List *keys, MemoryContext cx, const char **out, uint32 *outlen)) sift_vtbl_agg_plan_host_pg[153])
extern bool sift_agg_json_array_length(const char *payload, uint32 len, MemoryContext cx, int64 *n);
extern void sift_agg_json_array_length_raise(const char *payload, uint32 len, MemoryContext cx);
extern int	sift_agg_json_presence(const SiftAggRel *rel, const Expr *clause);
extern PGDLLIMPORT const CustomScanMethods sift_agg_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_ordered_plan_methods;
extern void sift_agg_exec_begin(SiftAggSpec *spec, struct PlanState *ps);
extern bool sift_agg_compile_aggregate(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, IndexOptInfo *ix, Relation irel, const SiftStoreSchema *table, void *extra, SiftAggSpec *spec, List **scan_tlist, List **group_exprs);
extern bool sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
#define sift_agg_vec_of_gen ((bool (*)(const SiftAggSpec *spec, int v)) sift_vtbl_agg_exec_host_pg[96])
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
#define sift_agg_agg_kind ((bool (*)(const Aggref *a, SiftAggKind *kind)) sift_vtbl_agg_plan_host_pg[18])
extern const CustomPathMethods *sift_agg_group_methods(void);
extern SiftAggSpec *sift_agg_spec_unpack(const List *l, ParamListInfo params);
#define sift_agg_scope_route_free ((void (*)(struct SiftAggScopeRoute *r)) sift_vtbl_agg_plan_host_pg[258])
extern const SiftAggSpec *sift_agg_spec_of_source(const SiftAggSpec *spec, int source);
typedef struct SiftAggGroup SiftAggGroup;
extern SiftAggGroup *sift_agg_group_new(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc);
typedef void (*SiftAggRowPrepareFn) (void *arg);
extern void sift_agg_group_update(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
typedef struct SiftAggDerived SiftAggDerived;
#define sift_agg_derive_batch ((void (*)(SiftAggGroup *g, SiftAggDerived *derived, int nderive, const SiftBatchSel *bs, SiftVec *const *argvec)) sift_vtbl_agg_exec_host_pg[15])
#define sift_agg_derived_eval ((void (*)(SiftAggDerived *dv, const SiftBatchSel *bs)) sift_vtbl_agg_exec_host_pg[16])
extern bool sift_agg_spec_count_only(const SiftAggSpec *spec);
extern void sift_agg_group_add_rows(SiftAggGroup *g, uint64 n);
extern void sift_agg_group_finish(SiftAggGroup *g);
extern bool sift_agg_group_next(SiftAggGroup *g, Datum *values, bool *isnull);
extern void sift_agg_group_free(SiftAggGroup *g);
typedef void (*SiftAggDistPut) (void *arg, uint32 set_idx, uint32 slot, const void *bytes, uint32 len);
#define sift_agg_scaled_numeric ((Datum (*)(SiftI128 v, int scale)) sift_vtbl_agg_exec_host_pg[78])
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
	uint64		point_rows;		/* the rows of the granules read that the point directory of the index named (col/f2/ffi.h) */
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
	uint64		grans_preagg;	/* granules answered from their pre-aggregates (col/f2/agg/ffi.h) */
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
typedef bool (*SiftAggChunkFn) (void *arg, const SiftTidBridge **bridge);
#define SIFT_AGG_TEXT_MAX_ARMS	16
extern double sift_agg_text_cost(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *text, List *quals, List *arms, double *touch);
typedef struct SiftAggText SiftAggText;
#define sift_agg_text_chunk ((bool (*)(void *text, const SiftTidBridge **bridge)) sift_vtbl_agg_plan_host_pg[294])
typedef bool (*SiftAggRecheck) (void *arg, uint64 key);
typedef struct SiftAggFoldCol
{
	int			attno;
	int			leaf;
	SiftAggClass cls;
	int			scale;			/* a numeric: the digits after the point of the scaled integer the leaf holds */
} SiftAggFoldCol;
typedef void (*SiftAggBatchFn) (void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
typedef struct SiftAggScan SiftAggScan;
typedef struct SiftAggRows SiftAggRows;
struct SiftClause;
struct SiftAggStarRun;
typedef struct SiftAggScanArm
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggScanStats *stats;
	const struct SiftClause *gate;
	struct SiftAggStarRun *star;
} SiftAggScanArm;
struct PlanState;
struct SiftAggScanSrc;
extern bool agg_rte_has_rls(PlannerInfo *root, const RangeTblEntry *rte);
extern bool agg_rel_security_ok(PlannerInfo *root, RelOptInfo *rel);
#define agg_query_has_rls ((bool (*)(PlannerInfo *root)) sift_vtbl_agg_plan_ile[20])
extern bool agg_relid_has_rls(Oid relid);
static inline bool
agg_coll_det(Oid coll)
{
	return !OidIsValid(coll) || get_collation_isdeterministic(coll);
}
#define agg_type_equal_image ((bool (*)(Oid typid, Oid coll)) sift_vtbl_agg_plan_host_pg[11])
extern int	agg_op_strategy(Oid opno, Oid type);
#define agg_node_has_extern_param ((bool (*)(const Node *node)) sift_vtbl_agg_plan_ile[31])
#define agg_query_has_extern_param ((bool (*)(const Node *node)) sift_vtbl_agg_plan_host_pg[9])
extern bool agg_node_alone(Node *node);
extern bool agg_node_has_exec_param(const Node *node);
extern bool agg_node_has_param(const Node *node);
#define agg_node_may_raise ((bool (*)(Node *n)) sift_vtbl_agg_plan_host_pg[5])
extern bool agg_unplanned_node_may_raise(Node *n);
#define agg_node_quiet ((bool (*)(Node *n)) sift_vtbl_agg_plan_host_pg[6])
extern bool agg_lookup_skip_unsafe(const struct PlanState *state, bool probed, const struct SiftAggScanSrc *fact);
extern bool agg_planned_expr_may_raise(PlannerInfo *root, Node *n);
extern bool agg_planned_qual_may_raise(PlannerInfo *root, Node *n);
#define agg_planned_virtual_expr_may_raise_opt ((bool (*)(PlannerInfo *root, Node *n, bool ignore_bc_trunc)) sift_vtbl_agg_plan_ile[36])
extern bool agg_planned_query_may_raise(PlannerInfo *root);
extern bool agg_rinfos_may_raise(const List *rinfos);
extern bool agg_node_null_on_null(Node *n);
#define agg_eflags_rescannable ((bool (*)(int eflags)) sift_vtbl_agg_exec_host_pg[0])
#define agg_index_complete ((bool (*)(const IndexOptInfo *ii)) sift_vtbl_agg_plan_ile[28])
#define agg_index_col ((int (*)(const IndexOptInfo *ii, AttrNumber attno)) sift_vtbl_agg_plan_ile[27])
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
#define sift_star_dim_init ((void (*)(SiftStarDim *d, const SiftStarShape *shape)) sift_vtbl_agg_plan_host_pg[422])
#define sift_star_dim_add ((bool (*)(SiftStarDim *d, const SiftStarRow *row)) sift_vtbl_agg_plan_host_pg[419])
#define sift_star_dim_finish ((void (*)(SiftStarDim *d)) sift_vtbl_agg_plan_host_pg[420])
#define sift_star_dim_free ((void (*)(SiftStarDim *d)) sift_vtbl_agg_plan_host_pg[421])
#define sift_star_dim_view ((void (*)(SiftStarDim *view, const SiftStarDim *table, const SiftStarShape *sh, const int *pay_of)) sift_vtbl_agg_plan_host_pg[423])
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
#define sift_star_push ((SiftStarPush (*)(const SiftStarDim *d, int k)) sift_vtbl_agg_plan_host_pg[427])
#endif /* SIFT_AGG_ENGINE_H */
