/*
 * agg/ext.h - what the aggregate scan of Sift Aggregate reads beyond the columns of one table: the small relations of a star join (up to SIFT_STAR_MAX_DIMS dimensions, each an inner or left
 * equi join of the fact table, read whole from the plan of the dimension into the tables of agg/star/star.h) and the array an unnest of the index takes apart (the elements of the array
 * column's leaves, without the rows being built). The planner makes a SiftAggExt, plan.c stores it with the spec (agg/spec_pack.c), and exec.c hands it to the scan.
 */
#ifndef SIFT_AGG_EXT_H
#define SIFT_AGG_EXT_H

#include "postgres.h"

#include "access/tupdesc.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

#include "agg/engine.h"
#include "agg/star/star.h"

#define SIFT_AGG_XELEM_COLS	16		/* the columns of an element: at most SIFT_F2_PULL_MAX_CHILD */
#define SIFT_AGG_XTESTS		16		/* the tests of the elements of an array a statement makes of a row (EXISTS, jsonpath): each is a boolean of the row */
#define SIFT_AGG_XSTREAMS	4		/* the arrays of a row whose elements one statement reads: the one its pairs come from and those its tests read */

/* the column is the flag of a test (the virtual attribute SIFT_AGG_XFLAG_VATT + the test a FILTER reads it by), no column of the table */
static inline bool
sift_agg_col_is_flag(const SiftAggCol *c)
{
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && c->jleaf == 0 && c->attno >= SIFT_AGG_XFLAG_VATT && c->attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS;
}
#define SIFT_AGG_XCMPS		4		/* the comparisons of an element with a column of its row one test has */
#define SIFT_AGG_XPARTS		8		/* the parts of one test, each passed by some element of the row (the objects of the pattern of a containment) */

/* A dimension of a star join: the fact attributes and the columns of the plan of the dimension its keys and payload are */
/* the dim of the columns of SiftAggExt.jexpr: a stage after the dimensions, whose payload the pipe computes */
#define SIFT_AGG_JOINED_DIM	SIFT_STAR_MAX_DIMS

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
	bool		first_row;		/* a lateral sub-select cut to its first row (agg/lateral_plan.h), read as the first row of each key of its table */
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

/* the function has no lateral relation of its own: only tests read its elements, and a row the leaves cannot hold is decided by the call of its test */
static inline bool
sift_agg_elem_fn_tests_only(SiftAggElemFn fn)
{
	return fn == SAGG_E_PATH || fn == SAGG_E_ELEMS_INT;
}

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

/* A col_leaf sentinel for the synthetic 1-based WITH ORDINALITY column of an unnest */
#define SIFT_AGG_ORD_LEAF (-2)

/* The element slot that holds the 1-based ordinality column, or -1 if none */
static inline int
sift_agg_elem_ord_slot(const SiftAggXElem *e)
{
	for (int c = 0; c < e->ncols; c++)
		if (e->col_leaf[c] == SIFT_AGG_ORD_LEAF)
			return c;
	return -1;
}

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
 * element columns, agg/unnest/jsonb.h) and the comparisons with the columns of the row.
 * A row whose document the leaves cannot hold is decided from the heap. need: the rows the statement keeps (0 all: a FILTER reads the flag as the virtual attribute SIFT_AGG_XFLAG_VATT + the test;
 * 1 those where it is true; 2 those where it is false). nullable: a jsonpath is NULL for a row with no document, an EXISTS is false; doc_leaf: the presence leaf of the document whose key the array
 * of a jsonpath is, which says the rows with no document (a document without the key has no array either; -1: a NULL array is a NULL document). joined: the conditions of the join read
 * the flag (a split EXISTS, agg/exists_plan.h), and the function of a row read from the heap that raises raises when the row has gone through the dimensions (agg/pipe.h, late_row).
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

static inline bool
sift_agg_probe_reads_empty(SiftAggEmptyReads reads, uint32 nnull)
{
	return reads == SAGG_EMPTY_ALL || (reads == SAGG_EMPTY_NULLS && nnull > 0);
}

typedef struct SiftAggExt
{
	int			ndims;
	SiftAggXDim	dim[SIFT_STAR_MAX_DIMS];
	SiftAggXSeries series;
	List	   *kexpr;			/* the probing sides of the keys that are expressions (lower(i.category), o.k + i.n - 3), over the virtual attributes 1.. of rcol like resid: PostgreSQL's evaluator gives their vectors before the dimension is probed */
	List	   *jexpr;			/* the keys and arguments of the joined rows (coalesce(m.tag, '-'), s.kind || o.source), over the same attributes: PostgreSQL's evaluator gives their vectors after the
								 * last dimension, the columns of SIFT_AGG_JOINED_DIM */
	List	   *resid;			/* the conditions of the join that no key says (an inequality, a WHERE over the columns of a left join), over the virtual attributes 1.. of rcol (agg/join/lookup.h); a pair that fails one leaves the join */
	List	   *on[SIFT_STAR_MAX_DIMS];	/* the conditions of the ON clause of dimension d that no key says, over the same virtual attributes: a pair that fails one is no match (a fact row of a left or full join is kept without the dimension row, a row of a right or full join's dimension stays unmatched) */
	int			nrcol;
	SiftAggCol	rcol[SIFT_AGG_RESID_COLS];
	bool		unnest;
	bool		row_tests;		/* the statement has no lateral relation: each row is one pair, and its tests are its flags */
	SiftAggXElem elem;			/* stream 0: the array the lateral relation takes apart, or the first one the tests read */
	int			nstreams;		/* the other arrays the tests read, streams[0 .. nstreams): the scan reads elements of 1 + nstreams arrays */
	SiftAggXElem streams[SIFT_AGG_XSTREAMS - 1];
	List	   *where;			/* unnest: the quals of the fact table over INDEX_VAR attributes, which the scan evaluates on its batches (it has no index keys) */
	List	   *elem_where;		/* unnest: the quals of the element in the order the executor of the statement runs them (agg/unnest/test.h): a comparison the scan decides, over the virtual attributes of its
								 * columns (agg/unnest/jsonb.h), or a clause PostgreSQL evaluates as (the clause over the inputs of SIFT_AGG_PGX_RELID, the slot and type of each input) */
	int			ntests;			/* tests of the row's elements: the scan gives each row once, with a flag for each test (the attribute SIFT_AGG_XFLAG_VATT + i of a FILTER) */
	SiftAggXTest test[SIFT_AGG_XTESTS];
	List	   *test_quals;		/* of each test: its parts over the element columns, the expression a row the leaves cannot hold is decided by (a jsonpath; NIL for an EXISTS, decided by the function),
								 * and its disjunctions: of each, the arms over the element columns that are no comparison with the row (SiftAggXCmp.group) */
	List	   *elem_names;		/* recordset: the name of each column, as String nodes */
	List	   *elem_array;		/* unnest: the array of a row as an expression of the table's columns when it is not the column of elem.attno itself (doc -> 'key', or an expression of the index), which the rows read from the heap evaluate; NIL otherwise */
	List	   *stream_names;	/* of each stream after the first: the elem_names of its array */
	List	   *stream_arrays;	/* of each stream after the first: its array as an expression of the table's columns, which the rows read from the heap evaluate */
	List	   *heap_where;		/* unnest: the quals of the fact table as the statement has them, which a row read from the heap is tested with (the batches of the index decide the others) */
	List	   *late_probe;		/* unnest: the keys and aggregates that read a column of the element computed late, for a member whose cast raised (agg/unnest/late.h) */
	bool		late_joined;	/* unnest: a key, ON or residual condition of the join reads a column of the element computed late: the pair of a member whose cast raised raises when it is made,
								 * as PostgreSQL evaluates the condition before the join can drop the pair */
	bool		quals_first;	/* a qual of the fact table may raise: the keys of the dimensions narrow no fact row ahead of it (scan keys, a filter of an unnest, a scope route), as PostgreSQL tests it before the join */
	bool		cut_equi_only;	/* quals_first cleared via star_filter_covers_cut(): only equi/semi dimensions filter the fact scan ahead of raising quals, never uncovered period dimensions */
	bool		jexpr_row;		/* more than one expression in jexpr may raise: reach_groups evaluates jexpr and folds row by row */
	bool		key_raises;		/* a key probe expression of a dimension may raise: dimension keys do not filter the fact scan ahead of evaluating it */
	List	   *late_where;		/* unnest: the quals of the element as the statement has them, over the member, when elem_where reads a late column (agg/unnest/late.h); NIL otherwise */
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

extern SiftAggExt *sift_agg_ext_new(void);

/* The rows of the scan go through the pipe (agg/pipe.h): to the dimensions of a star join, or to the values of a series */
static inline bool
sift_agg_ext_piped(const SiftAggExt *x)
{
	return x != NULL && (x->ndims > 0 || x->series.lo > 0);
}

/* Every test that reads stream s is one the conditions of the join read (SiftAggXTest.joined), and some test reads it */
static inline bool
sift_agg_stream_joined(const SiftAggExt *x, int s)
{
	bool		any = false;

	for (int k = 0; k < x->ntests; k++)
		if (x->test[k].stream == s)
		{
			if (!x->test[k].joined)
				return false;
			any = true;
		}
	return any;
}

/* The array s of the elements the scan reads, with the names of its recordset columns and, when it is no column of the table itself, its expression (NULL: the column of attno) */
static inline const SiftAggXElem *
sift_agg_ext_stream(const SiftAggExt *x, int s)
{
	return s == 0 ? &x->elem : &x->streams[s - 1];
}

static inline const List *
sift_agg_ext_stream_names(const SiftAggExt *x, int s)
{
	return s == 0 ? x->elem_names : list_nth(x->stream_names, s - 1);
}

static inline const Expr *
sift_agg_ext_stream_array(const SiftAggExt *x, int s)
{
	return s == 0 ? (x->elem_array != NIL ? linitial(x->elem_array) : NULL) : list_nth(x->stream_arrays, s - 1);
}
/* The column the probing side has key k of dimension d in: what the scan or the unnest maps to a slot of its pipe */
extern SiftAggCol sift_agg_xdim_key_col(const SiftAggXDim *xd, int k);

/* the key is a column of the fact side (otherwise an expression the pipe evaluates) */
static inline bool
sift_agg_xdim_key_is_col(const SiftAggXDim *xd, int k)
{
	return xd->kx[k] == 0;
}
/* The Ext of a spec as a list: [ints, where, elem_where, elem_names, heap_where, resid, kexpr]; NIL for none */
/* The positions of the key and payload columns of every dimension in the output of its plan (custom_plans of the node), from the attributes the planner chose */
extern void sift_agg_ext_resolve(SiftAggExt *x, const List *custom_plans);

#endif							/* SIFT_AGG_EXT_H */
