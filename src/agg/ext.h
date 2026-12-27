#ifndef SIFT_AGG_EXT_H
#define SIFT_AGG_EXT_H
#include "postgres.h"
#include "access/tupdesc.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "agg/engine.h"
#include "agg/star/star.h"
#include "commands/explain.h"
#include "nodes/execnodes.h"
#include "access/genam.h"
#include "nodes/params.h"
#include "utils/tuplestore.h"
#include "utils/array.h"
#include "agg/planning.h"
#include "agg/cost/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "agg/inset/inset.h"
#include "core/ffi.h"
#define SIFT_AGG_XELEM_COLS	16		/* the columns of an element: at most SIFT_F2_PULL_MAX_CHILD */
#define SIFT_AGG_XTESTS		16		/* the tests of the elements of an array a statement makes of a row (EXISTS, jsonpath): each is a boolean of the row */
#define SIFT_AGG_XSTREAMS	4		/* the arrays of a row whose elements one statement reads: the one its pairs come from and those its tests read */
#define SIFT_AGG_XCMPS		4		/* the comparisons of an element with a column of its row one test has */
#define SIFT_AGG_SERIES_DIM	(SIFT_STAR_MAX_DIMS + 1)
typedef struct SiftAggXSeries
{
	int			lo;
	int			hi;
	int64		step;
	Oid			type;
	bool		left;
} SiftAggXSeries;
typedef struct SiftAggXDim
{
	SiftAggJoinMode mode;
	bool		first_row;		/* a lateral sub-select cut to its first row (agg/ffi.h), read as the first row of each key of its table */
	bool		probed;			/* ... read by probes of the sub-select for the keys of the fact rows */
	bool		at_most_one;	/* a left lookup can match at most one row per probe */
	int			nkeys;
	uint32		null_safe;		/* bit k: key k compares IS NOT DISTINCT FROM (NULL matches NULL) */
	uint32		guard_dims;		/* bit g: quiet emptying dim g must hold rows before this dim runs */
	uint32		guard_any_row;	/* bit g: any tuple from guard dim g (even NULL key) suffices */
	int			fatt[SIFT_STAR_MAX_KEYS];	/* the attribute of the index each key is of the fact table (fsrc SAGG_SRC_ATTR) */
	Oid			ftype[SIFT_STAR_MAX_KEYS];
	SiftAggSrc	fsrc[SIFT_STAR_MAX_KEYS];	/* where the probing side has the key: a column of the index, the element of the unnest (fslot: its column) or a payload column of an earlier dimension (fdim, fslot) */
	int			fdim[SIFT_STAR_MAX_KEYS];
	int			fslot[SIFT_STAR_MAX_KEYS];
	int			kx[SIFT_STAR_MAX_KEYS];		/* a key the probing side computes: 1 + its place in SiftAggExt.kexpr, the other fields of it naming no column (0: the column they name) */
	int			kres[SIFT_STAR_MAX_KEYS];	/* a key the plan of the dimension computes from its columns: its position in the tuples of that plan (0: the column kcol names) */
	Oid			ktype[SIFT_STAR_MAX_KEYS];	/* the type of the key column of the dimension */
	AttrNumber	kcol[SIFT_STAR_MAX_KEYS];	/* the column of the dimension: its attribute while planned, then its position in the tuples of its plan */
	Index		kvarno[SIFT_STAR_MAX_KEYS];	/* the relation of the column when the dimension is a join of several (0: the attribute is the one of the only relation) */
	int			npay;
	AttrNumber	pcol[SIFT_STAR_MAX_PAY];
	Oid			ptype[SIFT_STAR_MAX_PAY];
	double		span;			/* the planner's: the values the statistics say the one integer key of a dimension of unique keys spans, which the table of its dense form is as wide as (0: none) */
	double		plan_rows;		/* planner's estimated row count for this dimension (0: unknown) */
	bool		sparse;			/* the statistics say the keys spread past what the dense form holds: its table starts in the hash form */
	Index		pvarno[SIFT_STAR_MAX_PAY];	/* as kvarno, of each payload column */
	int			pres[SIFT_STAR_MAX_PAY];	/* a payload expression hoisted onto the dimension plan: its 1-based resno (0: plain column pcol/pvarno) */
	uint32		prow_ref;		/* bit c: payload slot c is a packed ctid row-ref (TIDOID from subplan, stored as INT8OID) */
	Oid			scope_summary_oid;	/* scope summary index matching a filter-only strict dim (InvalidOid: none) */
	int			scope_ord;			/* scope ordinal on scope_summary_oid */
	Expr	   *scope_keys;			/* constant key expression (int or int array) for the scope */
} SiftAggXDim;
typedef enum SiftAggElemFn
{
	SAGG_E_UNNEST = 0,
	SAGG_E_RECORDSET,
	SAGG_E_PATH,
	SAGG_E_ELEMS_TEXT,
	SAGG_E_OBJECT_KEYS,
	SAGG_E_ELEMS_INT,
	SAGG_E_MEMBERS,
	SAGG_E_EACH,
	SAGG_E_EACH_TEXT
} SiftAggElemFn;
typedef enum SiftAggValueRead
{
	SAGG_V_NONE = 0,
	SAGG_V_TEXT,
	SAGG_V_RAW,
	SAGG_V_CAST,
	SAGG_V_NUMBER,
	SAGG_V_NUMERIC,
	SAGG_V_INT2,
	SAGG_V_INT4,
	SAGG_V_INT8
} SiftAggValueRead;
typedef struct SiftAggXElem
{
	SiftAggElemFn fn;
	int			attno;
	Oid			type;			/* unnest: the type of the element */
	int			group_leaf;
	SiftArrKind image;			/* unnest of an array the index keeps as its image alone (paths 'auto:'), of elements of this kind: group_leaf and col_leaf[0] are its head, whose images the
								 * store walks for the elements; 0: none */
	char	   *key;			/* recordset: the key of the document whose array it takes apart (jsonb_to_recordset(doc -> 'key')); NULL for the document itself */
	bool		left;			/* LEFT JOIN LATERAL ... ON true: a row with no element is kept with a NULL one */
	bool		semi;			/* EXISTS over the elements: a row once, when an element passes elem_where, and no element */
	SiftAggValueRead vread;		/* jsonb_each, jsonb_each_text: how the statement reads column 1, the value of the member (column 0 is its key) */
	int			ncols;
	int			col_leaf[SIFT_AGG_XELEM_COLS];
	Oid			col_type[SIFT_AGG_XELEM_COLS];
	bool		col_kind[SIFT_AGG_XELEM_COLS];	/* the column is the kind of the value the leaf has in the element (SIFT_ELEM_KIND_*, agg/vec.h), not the value */
	Oid			col_valid_type[SIFT_AGG_XELEM_COLS];	/* the text of a member the statement reads the NULLs of only (`e ->> 'k' IS NULL`, count): the type its typed leaf is read as, whose
													 * validity the column has with no text (a row read from the heap has the text); InvalidOid: a column of values */
} SiftAggXElem;
typedef struct SiftAggXCmp
{
	int			op;
	int			elem;
	int			outer;
	Oid			outer_type;
	int			group;
} SiftAggXCmp;
typedef struct SiftAggXTest
{
	int			need;
	bool		nullable;
	bool		joined;
	int			stream;			/* the array whose elements the test reads (sift_agg_ext_stream) */
	int			doc_leaf;
	int			dim;			/* >= nmain: first lookup dimension probed per element of stream; -1: none */
	int			ndims;			/* number of lookup dimensions for this test (>= 1 when dim >= 0) */
	int			stage;			/* >= 0: main dims [0 .. stage) run before this test's raising exprs; -1: ext->td_after */
	int			ncmps;
	SiftAggXCmp	cmp[SIFT_AGG_XCMPS];
} SiftAggXTest;
#define SIFT_AGG_RESID_COLS	16
typedef enum SiftAggEmptyReads
{
	SAGG_EMPTY_NONE,			/* none: it reads the dimension first */
	SAGG_EMPTY_FIRST,			/* those up to the first its quals keep, in the order of the table: a hash join reads one outer row before it builds its table */
	SAGG_EMPTY_ALL,				/* every row: a nested loop over the fact table, or a hash table of it built first */
	SAGG_EMPTY_NULLS,			/* probe a preserved dimension if it has NULL-key rows */
	SAGG_EMPTY_UNKNOWN			/* a plan not known here (the planner keeps the normal plan) */
} SiftAggEmptyReads;
typedef struct SiftAggExt
{
	int			ndims;
	SiftAggXDim	dim[SIFT_STAR_MAX_DIMS];
	SiftAggXSeries series;
	List	   *kexpr;			/* the probing sides of the keys that are expressions (lower(i.category), o.k + i.n - 3), over the virtual attributes 1.. of rcol like resid: PostgreSQL's evaluator gives their vectors before the dimension is probed */
	List	   *jexpr;			/* the keys and arguments of the joined rows (coalesce(m.tag, '-'), s.kind || o.source), over the same attributes: PostgreSQL's evaluator gives their vectors after the
								 * last dimension, the columns of SIFT_AGG_JOINED_DIM */
	List	   *resid;			/* the conditions of the join that no key says (an inequality, a WHERE over the columns of a left join), over the virtual attributes 1.. of rcol (agg/join/ffi.h); a pair that fails one leaves the join */
	List	   *on[SIFT_STAR_MAX_DIMS];	/* the conditions of the ON clause of dimension d that no key says, over the same virtual attributes: a pair that fails one is no match (a fact row of a left or full join is kept without the dimension row, a row of a right or full join's dimension stays unmatched) */
	int			nrcol;
	SiftAggCol	rcol[SIFT_AGG_RESID_COLS];
	bool		unnest;
	bool		row_tests;		/* the statement has no lateral relation: each row is one pair, and its tests are its flags */
	SiftAggXElem elem;			/* stream 0: the array the lateral relation takes apart, or the first one the tests read */
	int			nstreams;		/* the other arrays the tests read, streams[0 .. nstreams): the scan reads elements of 1 + nstreams arrays */
	SiftAggXElem streams[SIFT_AGG_XSTREAMS - 1];
	List	   *where;			/* unnest: the quals of the fact table over INDEX_VAR attributes, which the scan evaluates on its batches (it has no index keys) */
	List	   *elem_where;		/* unnest: the quals of the element in the order the executor of the statement runs them (agg/unnest/ffi.h): a comparison the scan decides, over the virtual attributes of its
								 * columns (agg/unnest/ffi.h), or a clause PostgreSQL evaluates as (the clause over the inputs of SIFT_AGG_PGX_RELID, the slot and type of each input) */
	int			ntests;			/* tests of the row's elements: the scan gives each row once, with a flag for each test (the attribute SIFT_AGG_XFLAG_VATT + i of a FILTER) */
	SiftAggXTest test[SIFT_AGG_XTESTS];
	List	   *test_quals;		/* of each test: its parts over the element columns, the expression a row the leaves cannot hold is decided by (a jsonpath; NIL for an EXISTS, decided by the function),
								 * and its disjunctions: of each, the arms over the element columns that are no comparison with the row (SiftAggXCmp.group) */
	List	   *elem_names;		/* recordset: the name of each column, as String nodes */
	List	   *elem_array;		/* unnest: the array of a row as an expression of the table's columns when it is not the column of elem.attno itself (doc -> 'key', or an expression of the index), which the rows read from the heap evaluate; NIL otherwise */
	List	   *stream_names;	/* of each stream after the first: the elem_names of its array */
	List	   *stream_arrays;	/* of each stream after the first: its array as an expression of the table's columns, which the rows read from the heap evaluate */
	List	   *heap_where;		/* unnest: the quals of the fact table as the statement has them, which a row read from the heap is tested with (the batches of the index decide the others) */
	List	   *late_probe;		/* unnest: the keys and aggregates that read a column of the element computed late, for a member whose cast raised (agg/unnest/ffi.h) */
	bool		late_joined;	/* unnest: a key, ON or residual condition of the join reads a column of the element computed late: the pair of a member whose cast raised raises when it is made,
								 * as PostgreSQL evaluates the condition before the join can drop the pair */
	bool		quals_first;	/* a qual of the fact table may raise: the keys of the dimensions narrow no fact row ahead of it (scan keys, a filter of an unnest, a scope route), as PostgreSQL tests it before the join */
	bool		cut_equi_only;	/* quals_first cleared via star_filter_covers_cut(): only equi/semi dimensions filter the fact scan ahead of raising quals, never uncovered period dimensions */
	bool		jexpr_row;		/* more than one expression in jexpr may raise: reach_groups evaluates jexpr and folds row by row */
	bool		key_raises;		/* a key probe expression of a dimension may raise: dimension keys do not filter the fact scan ahead of evaluating it */
	List	   *late_where;		/* unnest: the quals of the element as the statement has them, over the member, when elem_where reads a late column (agg/unnest/ffi.h); NIL otherwise */
	SiftAggEmptyReads empty_reads;	/* quals_first: what PostgreSQL's plan reads of the fact table when a dimension of an inner or semi join has no row */
	int			nmain;			/* the main dimensions before an EXISTS (ndims when not semi) */
	int			td_after;		/* main dims [0 .. td_after) run before raising test_dim; [td_after .. nmain) after */
	uint32		td_empty_none;	/* bit d (d >= td_after): every retained PG path skips td when dim d is empty */
	uint32		td_empty_any_row;	/* bit d: PG skips td only when dim d has 0 rows altogether (nnull == 0 too) */
	uint32		dim_empty_none;	/* bit d (d < nmain): every retained PG path skips fact when dim d has 0 rows (nrows == 0 && nnull == 0) */
	uint32		dim_null_skips_fact;
	SiftAggEmptyReads probe_empty;	/* what PostgreSQL's plan evaluates join probe keys on when a dimension has no row */
	List	   *first_quals;	/* SAGG_EMPTY_FIRST: the quals of the fact table over its own columns, in the order PostgreSQL's scan tests them; NIL otherwise */
	List	   *test_inits;		/* SubPlans (InitPlans) adopted from EXISTS sub-selects during planning, moved onto CustomScan.initPlan by sift_agg_plan_path */
} SiftAggExt;
static inline bool
sift_agg_ext_piped(const SiftAggExt *x)
{
	return x != NULL && (x->ndims > 0 || x->series.lo > 0);
}
extern SiftAggCol sift_agg_xdim_key_col(const SiftAggXDim *xd, int k);
extern bool sift_agg_rel_owned(Oid relid, bool is_table);
extern bool sift_agg_input_holds(const SiftAggInput *in, int att, SiftAggClass cls);
extern const SiftCardStatsView *sift_agg_rel_card_view(Oid reloid, bool is_table);
extern SiftAggSource *sift_agg_rel_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);
#define SIFT_AGG_MAX_BOUNDS	8
typedef struct SiftAggBound
{
	int			slot;
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	bool		isnull;			/* a disjunct of an OR range set: the column IS NULL (lo and hi unused) */
} SiftAggBound;
#define SIFT_AGG_MAX_INSETS	4
typedef struct SiftAggRange
{
	int			nbounds;
	SiftAggBound bound[SIFT_AGG_MAX_BOUNDS];
} SiftAggRange;
#define SIFT_AGG_MAX_SETS	4
typedef struct SiftAggRangeSet
{
	int			nranges;
	SiftAggRange *range;
	bool		periodic;		/* the ranges of an equality of a periodic calendar step (agg/periodic.c), which EXPLAIN counts as a filter in source */
} SiftAggRangeSet;
struct SiftAggVexpr
{
	SiftVexprProg prog;
	ZoneOff    *zone;			/* the zone of a timestamptz the program reads: the scan covers the instants of a chunk before it evaluates (zone_cover) */
	int			nbounds;
	SiftAggBound bound[SIFT_AGG_MAX_BOUNDS];
	int			ninsets;
	SiftAggInSet inset[SIFT_AGG_MAX_INSETS];
	int			nsets;
	SiftAggRangeSet set[SIFT_AGG_MAX_SETS];
};
extern void sift_agg_input_init_info(SiftAggInput *in, const IndexOptInfo *ix);
extern void sift_agg_input_init_rel(SiftAggInput *in, Relation index);
extern void sift_agg_input_init_table(SiftAggInput *in, Relation tbl);
extern int sift_agg_input_attno(const SiftAggInput *in, int col);
extern void sift_agg_input_bind(SiftAggInput *in, EState *estate);
extern int	sift_agg_input_add_var(SiftAggInput *in, const Var *v);
extern int	sift_agg_input_add_text(SiftAggInput *in, const Var *v);
extern int	sift_agg_input_add_value(SiftAggInput *in, const Var *v);
extern bool sift_agg_inset_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggInSet *out);
extern void sift_agg_array_elems(ArrayType *a, Datum **elems, bool **nulls, int *n);
extern bool sift_agg_array_ints(MemoryContext keep, const Node *arr, Oid vartype, ParamListInfo params, EState *estate, bool allow_unbound,
								const int64 **vals, int *n);
extern bool sift_agg_param_value(ParamListInfo params, const Param *p, Datum *value, bool *isnull);
extern Node *sift_agg_bind_param_node(Node *n, ParamListInfo params);
extern void sift_agg_bind_params(SiftAggSpec *spec, ParamListInfo params);
extern void sift_agg_bounds_of(const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, int *n, SiftAggBound *bound);
extern bool sift_agg_or_ranges_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
extern bool sift_agg_null_range_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
extern bool sift_agg_ranges_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
extern bool sift_agg_periodic_ranges(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
extern bool sift_agg_vexpr_compile(MemoryContext cxt, const Node *e, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out);
extern bool sift_agg_vexpr_quals(MemoryContext cxt, const List *clauses, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out);
extern void sift_agg_explain_index(ExplainState *es, Oid relid, bool is_table);
extern void sift_agg_explain_count(ExplainState *es, const char *label, int64 value);
extern void sift_agg_stage_target(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *output_rel);
extern Path *sift_agg_postgres_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups);
extern void sift_agg_add_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths);
extern Path *sift_agg_make_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths);
extern Path *sift_agg_make_parallel_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, int nworkers, List *pathkeys, List *custom_private, List *custom_paths);
extern Plan *sift_agg_plan_scan(PlannerInfo *root, CustomPath *best, List *tlist, const CustomScanMethods *methods, Oid indexoid, const Node *exprs);
extern bool sift_agg_collect_params(Node *n, List **out);
extern List *sift_agg_scan_tlist(const List *exprs, Index relid, NodeTag extra);
extern Datum sift_agg_numeric_from_i128(SiftI128 v, int scale);
#include "core/cmp.h"
#include "core/host.h"
#include "core/wide_datum.h"
#include "agg/vec.h"
#include "col/col.h"
#include "nodes/primnodes.h"
#define SIFT_CLAUSE_MAX_PREDS	16
typedef enum SiftPredOp
{
	SPO_EQ,
	SPO_NE,
	SPO_LT,
	SPO_LE,
	SPO_GT,
	SPO_GE,
	SPO_IN,						/* equal to one of the constants */
	SPO_IS_NULL,
	SPO_NOT_NULL,
	SPO_NOT_IN,					/* equal to none of the constants (no NULL among them) */
	SPO_LIKE					/* a text that LIKE matches: the pattern of the shape like whose literal is s (needle) */
} SiftPredOp;
typedef enum SiftPredKind
{
	SPK_INT,
	SPK_F64,
	SPK_STR,
	SPK_NUM,
	SPK_WIDE
} SiftPredKind;
typedef struct SiftPredStr
{
	const uint8 *bytes;
	uint32		len;
} SiftPredStr;
typedef union SiftPredValue
{
	int64		i;
	double		f;
	SiftPredStr s;
	Datum		num;
	sift_w128	wide;
} SiftPredValue;
typedef struct SiftInSet
{
	SiftPredKind kind;
	uint32		n;
	SiftPredValue *values;
	uint32	   *lookup;
	uint32		mask;
	bool		empty;
	bool		has_null;
	bool		has_nan;
} SiftInSet;
extern void sift_in_set_add_numeric(SiftInSet *set, Datum num, int scale);
typedef struct SiftPred
{
	SiftPredOp	op;
	SiftPredKind kind;
	int			group;			/* 0: a conjunct of the clause; n: one of the consecutive arms of the disjunction n, which is a conjunct (the rows of a pred are the ones it is true for, so an OR is their union) */
	int			vec;			/* the column: its index in the vectors given to sift_clause_eval */
	int64		i;
	double		f;
	SiftPredStr s;
	SiftLikeShape like;
	SiftLikeNeedle needle;
	SiftInSet	set;
	bool		empty_array;
} SiftPred;
typedef struct SiftClause
{
	int			npred;
	SiftPred	pred[SIFT_CLAUSE_MAX_PREDS];
} SiftClause;
extern void sift_clause_eval(const SiftClause *c, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out);
extern void sift_clause_union_rows(const SiftClause *clauses, SiftVec *const *vecs, uint32 n_raw,
								   const uint64 *active, uint64 gates, uint64 all_true, uint64 *out);
#define SIFT_PIVOT_MAX_FILTERS	64
typedef struct SiftFilterMasks SiftFilterMasks;
extern const uint64 *sift_fmasks_bits(const SiftFilterMasks *m, int f);
extern bool sift_agg_clause_make_params(MemoryContext cx, const List *quals, SiftAggSpec *spec, SiftClause *out, SiftBytes *canon);
extern int	sift_agg_numeric_typmod_scale(int32 typmod);
extern bool sift_agg_clause_bind(MemoryContext cx, const List *quals, const SiftAggSpec *spec, SiftClause *out);
#include "core/compat.h"
#include "core/tidbridge.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#endif	/* SIFT_AGG_EXT_H */
