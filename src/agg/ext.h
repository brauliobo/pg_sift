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

/*
 * A LATERAL generate_series(lo, hi[, step]) of the fact row: the pseudo-dimension SIFT_AGG_SERIES_DIM, whose one column (slot 0) the pipe computes from the row (agg/join/series.h) before
 * the dimensions probe. lo and hi are 1 + their place in SiftAggExt.kexpr (lo 0: the statement has no series); type is int4 or int8; left: a row with no value is one pair with a NULL one
 */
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
	bool		sparse;			/* the statistics say the keys spread past what the dense form holds: its table starts in the hash form (agg/star/dense.h) */
	Index		pvarno[SIFT_STAR_MAX_PAY];	/* as kvarno, of each payload column */
	int			pres[SIFT_STAR_MAX_PAY];	/* a payload expression hoisted onto the dimension plan: its 1-based resno (0: plain column pcol/pvarno) */
	uint32		prow_ref;		/* bit c: payload slot c is a packed ctid row-ref (TIDOID from subplan, stored as INT8OID) */
	Oid			scope_summary_oid;	/* scope summary index matching a filter-only strict dim (InvalidOid: none) */
	int			scope_ord;			/* scope ordinal on scope_summary_oid */
	Expr	   *scope_keys;			/* constant key expression (int or int array) for the scope */
} SiftAggXDim;

/* The function of the lateral relation: unnest of an array column, or jsonb_to_recordset, jsonb_array_elements_text, jsonb_array_elements of objects read by their members (SAGG_E_MEMBERS), jsonb_each or
 * jsonb_each_text of a jsonb one; SAGG_E_PATH: no lateral relation, the tests are over the keys of the objects of a jsonb array (jsonpath, @>); SAGG_E_ELEMS_INT: no lateral relation, the tests are
 * over the integers of a list of numbers (@>) */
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

/*
 * How the statement reads the value of a member of jsonb_each / jsonb_each_text: through its text, (value #>> '{}')::T or value::T of the text, or as jsonb_each's jsonb cast to T: a string or a
 * boolean raises for the cast and not for the text; or the text of jsonb_each_text as it is, which raises for no value. SAGG_V_INT*: the jsonb cast to an integer type from the float8 leaf of an index, the type of column 1 then: the store reads the leaf as the
 * integers the cast gives (sift_unnest_int_cells), and a row with a member the leaf cannot hold, or whose cast only its document decides, from the heap with the cast, whose errors are the statement's.
 * SAGG_V_NUMBER: CASE WHEN jsonb_typeof(value) = 'number' THEN value::float8 END, the cast of a number and NULL for any other JSON value (a JSON null too), which raises for no value but a number.
 */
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

/*
 * The array of an unnest: the attribute of the index, the leaf of its lengths, and one leaf for each column of its elements (the one of unnest, the declared columns of a recordset, all of them
 * read so that a value the leaf cannot hold is known to the scan whichever column the statement names).
 */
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

/*
 * An element compared with a column of its row: the SiftCmpOp (agg/kern/kern.h) of the element column against the column outer of the index, both integers or both float8. group 0: a conjunct of the
 * test; g: an arm of its disjunction g, whose other arms are the quals of the element of test_quals (the rows of a disjunction are the union of the rows of its arms)
 */
typedef struct SiftAggXCmp
{
	int			op;
	int			elem;
	int			outer;
	Oid			outer_type;
	int			group;
} SiftAggXCmp;

/*
 * A test of the elements of the array of a row, a boolean of the row: for each of its parts some element passes the quals of the part (test_quals[i]: the parts, each a list of quals over the
 * element columns, agg/unnest/ffi.h) and the comparisons with the columns of the row.
 * A row whose document the leaves cannot hold is decided from the heap. need: the rows the statement keeps (0 all: a FILTER reads the flag as the virtual attribute SIFT_AGG_XFLAG_VATT + the test;
 * 1 those where it is true; 2 those where it is false). nullable: a jsonpath is NULL for a row with no document, an EXISTS is false; doc_leaf: the presence leaf of the document whose key the array
 * of a jsonpath is, which says the rows with no document (a document without the key has no array either; -1: a NULL array is a NULL document). joined: the conditions of the join read
 * the flag (a split EXISTS, agg/exists_plan.h), and the function of a row read from the heap that raises raises when the row has gone through the dimensions (agg/accumulator.h, late_row).
 */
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

/* What PostgreSQL's plan of a join reads of the fact table when a dimension of an inner or semi join has no row: the rows it tests the quals of the fact table on */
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

/* The rows of the scan go through the pipe (agg/accumulator.h): to the dimensions of a star join, or to the values of a series */
static inline bool
sift_agg_ext_piped(const SiftAggExt *x)
{
	return x != NULL && (x->ndims > 0 || x->series.lo > 0);
}

/* The column the probing side has key k of dimension d in: what the scan or the unnest maps to a slot of its pipe */
extern SiftAggCol sift_agg_xdim_key_col(const SiftAggXDim *xd, int k);

/* the key is a column of the fact side (otherwise an expression the pipe evaluates) */
static inline bool
sift_agg_xdim_key_is_col(const SiftAggXDim *xd, int k)
{
	return xd->kx[k] == 0;
}

/* The format that owns a relation is the one the registry finds (core/store/ops.h); these ask it and give NULL, false or -1 where it keeps no such capability */
extern bool sift_agg_rel_owned(Oid relid, bool is_table);
/* the relation of the input holds attribute att, of the class, in one leaf the scan decodes as it is stored (SAGG_C_NONE: a jsonb document read for the presence of a key) */
extern bool sift_agg_input_holds(const SiftAggInput *in, int att, SiftAggClass cls);
/* the statistics the index or the sift_table folded when its parts were written (agg/cost/ffi.h), NULL when it has none, and the leaf of them that holds column col (0-based) of an index, -1 when it has none */
extern const SiftCardStatsView *sift_agg_rel_card_view(Oid reloid, bool is_table);
/* the batches of the input over the snapshot of the estate: only the rows that pass quals (NULL: all), in the order of the index columns (ascending, NULLs last) when sorted is set */
extern SiftAggSource *sift_agg_rel_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);

#define SIFT_AGG_MAX_BOUNDS	8

/* A conjunct of the quals that bounds an input column of the integer class (an int, a date, a timestamp) to a closed range: a source may leave unread what lies wholly outside it; a row it keeps is still tested by the program */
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

/* A disjunct of an OR conjunct as the bounds it puts on the columns (an AND of them) */
typedef struct SiftAggRange
{
	int			nbounds;
	SiftAggBound bound[SIFT_AGG_MAX_BOUNDS];
} SiftAggRange;

#define SIFT_AGG_MAX_SETS	4

/* An OR conjunct as the ranges of its disjuncts: a row passes it only inside one of them, so a source may leave unread what lies outside all of them (none: no row passes) */
typedef struct SiftAggRangeSet
{
	int			nranges;
	SiftAggRange *range;
	bool		periodic;		/* the ranges of an equality of a periodic calendar step (agg/periodic.c), which EXPLAIN counts as a filter in source */
} SiftAggRangeSet;

/* A compiled expression with the columns and booleans it reads (slots of the input it was compiled against) */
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

/* Starts an input over the index, as the planner sees it and as the executor opened it */
extern void sift_agg_input_init_info(SiftAggInput *in, const IndexOptInfo *ix);
extern void sift_agg_input_init_rel(SiftAggInput *in, Relation index);
/* Starts an input over a sift_table, whose columns are its attributes */
extern void sift_agg_input_init_table(SiftAggInput *in, Relation tbl);
/* The attribute of the relation that column col (1-based) of the input holds */
extern int sift_agg_input_attno(const SiftAggInput *in, int col);
/* the program reads the PARAM_EXEC values of estate when it is compiled: a correlated scan compiles again when it is rescanned */
extern void sift_agg_input_bind(SiftAggInput *in, EState *estate);
/* Adds the column of the index that holds the table column of v (its slot, -1 when no column of the index does, the type does not decode, or the format does not hold it) */
extern int	sift_agg_input_add_var(SiftAggInput *in, const Var *v);

/* A text column of the index as bytes (SVEC_STRVIEW), for the operators that group or order by it without computing on it (the partition sort); -1 for a column of any other type */
extern int	sift_agg_input_add_text(SiftAggInput *in, const Var *v);
/* The column of the index that holds the table column of v as the values of its type, as sift_agg_vec_datum makes them: its native vector, else its datums (SVEC_DATUM); -1 when the format holds neither */
extern int	sift_agg_input_add_value(SiftAggInput *in, const Var *v);

/*
 * The conjunct as an in-set when it is `column = ANY (array)` with a constant or an external parameter array over an int, a date or a timestamp column (the elements may be of any integer type),
 * the values of this execution (none while the path is made, which no row passes): the set goes to out, the column to the input; false for any other conjunct. keep: where the values live.
 */
extern bool sift_agg_inset_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggInSet *out);

/* The elements of an array of any element type, each read at the width and alignment its type says (the arrays of the caller's context, to free) */
extern void sift_agg_array_elems(ArrayType *a, Datum **elems, bool **nulls, int *n);

/*
 * The integers of a constant or parameter array of the integer class for a column of vartype, ascending, NULL elements left out (in keep);
 * a NULL array is a valid empty set (*n = 0). When allow_unbound is true, an unresolved parameter (while the path is made, before parameters
 * or estate exist) also succeeds with *n = 0; when false, an unresolved parameter is refused.
 */
extern bool sift_agg_array_ints(MemoryContext keep, const Node *arr, Oid vartype, ParamListInfo params, EState *estate, bool allow_unbound,
								const int64 **vals, int *n);

/* The value this execution gives the parameter; false while the path is made (no parameters) or when it is not of the type the plan was made for */
extern bool sift_agg_param_value(ParamListInfo params, const Param *p, Datum *value, bool *isnull);

/* The quals and PostgreSQL expressions of the spec with the values this execution gives their parameters ($n) as constants: what the batch quals, the FILTER clauses, the computed sort keys and the
 * quals of the table an unnest reads, of a generic plan run with (sift_agg_spec_unpack; while planning, and in a node started only to be explained, there are none) */
extern Node *sift_agg_bind_param_node(Node *n, ParamListInfo params);
extern void sift_agg_bind_params(SiftAggSpec *spec, ParamListInfo params);

/* Adds to bound[0 .. *n - 1] the bounds a conjunct gives (at most SIFT_AGG_MAX_BOUNDS), the columns it reads added to in */
extern void sift_agg_bounds_of(const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, int *n, SiftAggBound *bound);
/*
 * The ranges of a conjunct that is an OR (its arrays in keep), each disjunct an AND of comparisons, BETWEENs, IS NULL tests or an IN list (one range a value) of the columns bound_of takes, the columns added to in;
 * a disjunct no row passes adds none. false when the clause is no OR, or a disjunct bounds no column or has more ranges than SIFT_AGG_MAX_RANGES: then the OR rules nothing out.
 */
extern bool sift_agg_or_ranges_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
/* A conjunct that is `column IS NULL` as the one range of a set, as an OR of one disjunct is: a source may leave unread what holds no NULL of the column; false for any other conjunct */
extern bool sift_agg_null_range_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
/* The ranges a source leaves the granules outside of unread when it starts: those of an OR, or of an equality of a periodic calendar step (sift_agg_periodic_ranges) */
extern bool sift_agg_ranges_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);
/*
 * The ranges of an equality of a periodic calendar step of a timestamp column with a constant or a parameter (extract(month|doy|day|hour|minute ..), to_char of the numeric fields in order)
 * (agg/periodic.c): the windows of the span of the column in the statistics of the index, read in the session's zone, and the values outside that span. false for any other conjunct, a span
 * of more windows than it enumerates, or ranges that keep more than an eighth of it.
 */
extern bool sift_agg_periodic_ranges(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggRangeSet *out);

/*
 * e (an Expr, or a RestrictInfo) over the columns of relid, read through the index of in, to a program; the columns it needs are added to in. params: the values of this execution, NULL where the
 * path is being made. The program of a boolean expression is one that filters (prog.out_is_bool). false: the machine does not run it.
 */
extern bool sift_agg_vexpr_compile(MemoryContext cxt, const Node *e, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out);
/* the conjunction of the clauses (an empty list: no program, true) */
extern bool sift_agg_vexpr_quals(MemoryContext cxt, const List *clauses, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out);

/* EXPLAIN lines of an operator: the index (or, is_table, the sift_table) it reads and a count it kept */
extern void sift_agg_explain_index(ExplainState *es, Oid relid, bool is_table);
extern void sift_agg_explain_count(ExplainState *es, const char *label, int64 value);

/* The planner keeps the target of an upper stage in root->upper_targets and sets it on the stage's rel only after the hooks ran: the operators read and add their paths with it */
extern void sift_agg_stage_target(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *output_rel);

extern Path *sift_agg_postgres_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups);
/* A path of the operator: the cost, the order it keeps, the private list the plan callback reads; added to output_rel. custom_paths are the plans of the relations it reads besides its own scan (the dimensions of a join) */
extern void sift_agg_add_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths);
/* The same path, not added: for the operator above that takes it as its input */
extern Path *sift_agg_make_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, List *pathkeys, List *custom_private, List *custom_paths);
/* A parallel-aware, parallel-safe CustomPath with parallel_workers = nworkers */
extern Path *sift_agg_make_parallel_path(RelOptInfo *output_rel, const CustomPathMethods *methods, double startup, double total, double rows, int nworkers, List *pathkeys, List *custom_private, List *custom_paths);

/* The CustomScan of a path: tlist over the Vars of custom_private[1] (the scan tlist), the relation of the index recorded for the plan cache */
extern Plan *sift_agg_plan_scan(PlannerInfo *root, CustomPath *best, List *tlist, const CustomScanMethods *methods, Oid indexoid, const Node *exprs);

/* The executor parameters of the expressions, appended to *out (a node's custom_exprs: PostgreSQL scans those for the parameters a node reads, so the node is scanned again when one changes); not those inside a sub-plan: it sets its own */
extern bool sift_agg_collect_params(Node *n, List **out);

/* The Vars an expression list reads of relid as the scan tlist (without duplicates), and the nodes of tag extra (T_Aggref, T_WindowFunc: a node of the operator), NIL when it reads anything else */
extern List *sift_agg_scan_tlist(const List *exprs, Index relid, NodeTag extra);

/* A numeric of v * 10^-scale, as PostgreSQL makes of the digits: a sum or an average that leaves the machine as a 128-bit integer */
extern Datum sift_agg_numeric_from_i128(SiftI128 v, int scale);

#endif	/* SIFT_AGG_EXT_H */
