#ifndef SIFT_AGG_UNNEST_FFI_H
#define SIFT_AGG_UNNEST_FFI_H

#include "postgres.h"
#include "fmgr.h"
#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"
#include "utils/jsonb.h"
#include "agg/plan/ffi.h"
#include "agg/ext.h"
#include "agg/filter/ffi.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "agg/expr/pg.h"
#include "agg/vec.h"
#include "col/col.h"
#include "core/host.h"
#include "core/popcount.h"
#include "datatype/timestamp.h"
#include "agg/engine.h"
#include "agg/star/star.h"

/* The virtual attribute of the quals the scan evaluates on its batches (an INDEX_VAR varattno above every column of an index): column c of the element (the leaf of a jsonb key of the fact table is SIFT_AGG_JTEXT_VATT, agg/engine.h) */
#define SIFT_AGG_ELEM_VATT	(1 << 13)

/* The lateral function scan of the statement: its function, the column of the fact table it takes, and what it declares */
typedef struct SiftAggElemRte
{
	SiftAggElemFn fn;
	const Expr *array;			/* the array of a row: a column of the fact table, an expression of it that the index holds as a column, or the key of such a document (base -> 'key') */
	const Expr *base;			/* the column or index expression that holds the array, array itself or the document it is a key of */
	const char *key;			/* the key of the document base that holds the array; NULL when base is the array */
	Oid			elem;			/* unnest: the type of the element */
	int			ord_attno;		/* WITH ORDINALITY 1-based varattno (funccolcount + 1), 0 if none */
	List	   *names;			/* jsonb_to_recordset: the String of each declared column; SAGG_E_PATH: of each member the tests read */
	List	   *types;			/* and its type, as Oid cells */
	List	   *kinds;			/* SAGG_E_PATH: whether the column is the kind of the member (SIFT_ELEM_KIND_*) and not its value, as int cells */
} SiftAggElemRte;

/* rte is the function scan of the sub-select of the EXISTS sp, which takes an array of the fact table (an expression of the parameters sp passes); false for any other. out->array is that array in the terms of the fact table */
extern bool sift_agg_unnest_exists_rte(const RangeTblEntry *rte, const SubPlan *sp, SiftAggElemRte *out);
/* e reads the fact table alone: one of its columns or an expression of them */
extern bool sift_agg_unnest_array_ok(PlannerInfo *root, const RelOptInfo *fact, const Expr *e);
/* The column of the statement a virtual attribute of the element is: the vector the pairs of the unnest bring of it */
extern SiftAggCol sift_agg_elem_vatt_col(int attno, Oid typid);

/* The group leaf of the list of attribute att (the document itself, or its key `key`): its lengths, whose children are its elements or the keys of its objects (-1: none) */
extern int	sift_agg_unnest_group_of(const SiftAggLeaves *r, int att, const char *key);

/* Element column c of n elements as the statement reads it (type): the values decoded, or, for a column read for its NULLs only, empty texts (in cx) with the validity of its leaf */
extern SiftVec sift_agg_elem_col_vec(const SiftAggXElem *e, int c, SiftVecType type, const void *data, const uint64 *valid, uint32 n, MemoryContext cx);

/* the array of a row is `array` (a column of the table, an expression of it the index holds as a column, or the key of such a document): its place in rte */
extern void sift_agg_unnest_array_rte(const Expr *array, SiftAggElemRte *out);

/* no number, boolean or document has s as its `->>` text */
extern bool sift_agg_json_text_unambiguous(const char *s);

/* The evaluation of jsonb_to_recordset on the document of a row, for the rows the leaves cannot hold */
typedef struct SiftAggRecFn
{
	FmgrInfo	flinfo;
	ReturnSetInfo rsinfo;
	ExprContext *econtext;
	TupleDesc	desc;
	TupleTableSlot *slot;
	int			ncols;
	int			ord_slot;		/* element slot for WITH ORDINALITY, or -1 */
	int			kind_slot;		/* element slot for jsonb_each kind column, or -1 */
	uint64		ord;			/* 1-based ordinality counter across chunks of one row */
	Oid			type[SIFT_AGG_XELEM_COLS];
	int16		typlen[SIFT_AGG_XELEM_COLS];
	bool		typbyval[SIFT_AGG_XELEM_COLS];
	bool		present[SIFT_AGG_XELEM_COLS];	/* a kind column of a recordset (sift_agg_unnest_column of SIFT_AGG_ELEM_PRESENT): 1 for each element, which the function gives */
	SiftAggElemFn fn;
	SiftAggValueRead vread;		/* jsonb_each, jsonb_each_text: the members come with the value as the function gives it, which values() reads as the statement does */
	Datum		empty_path;
	Oid			vtype;
	FmgrInfo	vfn;			/* the cast of jsonb_each's jsonb to the type of the value, or its #>> '{}' */
	FmgrInfo	vin[SIFT_AGG_XELEM_COLS];	/* the input function of the type of a column computed late: the value of jsonb_each, the cast of a member of SAGG_E_MEMBERS */
	Oid			vio[SIFT_AGG_XELEM_COLS];
	text	   *member[SIFT_AGG_XELEM_COLS];	/* SAGG_E_MEMBERS: the key each column reads of an element */
	const char *mkey[SIFT_AGG_XELEM_COLS];
	int			mkeylen[SIFT_AGG_XELEM_COLS];
	bool		has_late;		/* SAGG_E_MEMBERS: has non-TEXTOID cast columns */
	bool		need_val;		/* SAGG_E_MEMBERS: late_where requires element Jsonb Datum in val[] */
	Jsonb	   *jb;				/* SAGG_E_MEMBERS: detoasted input array */
	JsonbIterator *jit;			/* SAGG_E_MEMBERS: direct iterator over jb */
	uint32		jrem;			/* SAGG_E_MEMBERS: remaining elements in jit */
	JsonbValue *elem_jbv;		/* SAGG_E_MEMBERS: element values for late member_casts */
	Datum	   *val;			/* the value of jsonb_each, the element of SAGG_E_MEMBERS */
	bool	   *val_null;
	Datum	   *key;			/* the key of jsonb_each */
} SiftAggRecFn;

extern SiftAggRecFn *sift_agg_recfn_new(MemoryContext cx, const SiftAggXElem *e, const List *names);
/*
 * The elements of doc, as the vectors ev[0..ncols) (data, valid) allocated in cx, which also holds what the function leaves of the call; returns how many. With err, a data exception of the
 * function is not raised but left in *err (in cx), with no element: the error of an EXISTS, which the row raises only when it reaches the test (agg/accumulator.h, late_row)
 */
extern uint32 sift_agg_recfn_call(SiftAggRecFn *f, Datum doc, MemoryContext cx, SiftVec *ev, ErrorData **err);
/* The same a chunk at a time: open calls the function on doc, its rows in a tuplestore of cx (spilled past work_mem); next gives the following max of them as ev in cx, fewer at the end */
extern void sift_agg_recfn_open(SiftAggRecFn *f, Datum doc, MemoryContext cx, ErrorData **err);
extern uint32 sift_agg_recfn_next(SiftAggRecFn *f, MemoryContext cx, SiftVec *ev, uint32 max);
/*
 * jsonb_each and jsonb_each_text: the value column of the n members of the last call or chunk, for the members of keep (NULL: all), which are those that reach the statement's expressions. The cast of a
 * member that raises is the error of the pair of that member, which a join may drop: it is not raised here but left in late[k] (n entries, zeroed by the caller; the member has no value), for the
 * caller to raise when the pair reaches an expression of the statement that reads the value (agg/unnest/ffi.h). Any other error (a cancel, out of memory) is raised.
 */
extern void sift_agg_recfn_values(SiftAggRecFn *f, const uint64 *keep, MemoryContext cx, SiftVec *ev, uint32 n, ErrorData **late);
extern void sift_agg_recfn_free(SiftAggRecFn *f);

/*
 * True if node n contains a PARAM_EXEC that belongs to sp->parParam (a column/expression of the outer fact row).
 */
extern bool sift_agg_exists_has_subplan_param(const Node *n, const SubPlan *sp);

extern List *sift_agg_unnest_path_bounds(const SiftAggExt *x);

struct SiftUnnestIn;
struct SiftAggStarRun;
struct SiftPred;

typedef struct SiftAggElemEval SiftAggElemEval;

/* The quals (SiftAggExt.elem_where) over the element columns, in their order; they compiled when the statement was planned */
extern SiftAggElemEval *sift_agg_elem_eval_open(MemoryContext cx, const List *quals);
/* Compute a 6-bit bin mask when every qual in ee only reads col and pred_mask matches every predicate */
extern bool sift_agg_elem_eval_where_mask(const SiftAggElemEval *ee, int col,
										  bool (*pred_mask) (const struct SiftPred *p, const void *ctx, uint8 *mask_out),
										  const void *ctx, uint8 *mask_out);
/* True when ee consists of a single native equality predicate col = 'str' */
extern bool sift_agg_elem_eval_where_eq_str(const SiftAggElemEval *ee, int col,
											const char **val_out, uint32 *len_out);
/*
 * bit e of keep, for the elements [lo, hi), is whether element e passes the quals; ev: the element columns. Each qual PostgreSQL evaluates runs, as in the normal plan, only on the elements the quals
 * before it keep, of the rows of rows (its parent_mask, poison and doc_valid; the elements of rows read from the heap: NULL, all of them): an error it raises is one the normal plan raises
 */
extern void sift_agg_elem_eval(SiftAggElemEval *ee, const SiftVec *ev, uint32 lo, uint32 hi, const struct SiftUnnestIn *rows, uint64 *keep);

typedef struct SiftAggRowTests SiftAggRowTests;

extern SiftAggRowTests *sift_agg_row_tests_open_exec(MemoryContext cx, const SiftAggSpec *spec);
typedef int (*SiftAggTestColumnSlot) (void *arg, const SiftAggCol *col);
extern void sift_agg_row_tests_bind_dims(SiftAggRowTests *t, const struct SiftAggStarRun *star, SiftAggTestColumnSlot slot, void *arg);
/* The elements of one stream of a batch (SiftAggExt: an array of the rows): its layout, the rows that have the array, and the element columns of the granule */
typedef struct SiftAggStreamIn
{
	const SiftArrayLayout *lay;
	const uint64 *doc_valid;
	const SiftVec *ev;
} SiftAggStreamIn;

/*
 * The tests of the rows of the batch that are in rows, each on the elements of its stream (in[stream]): yes[k] bit r is whether test k is true of row r, known[k] whether the row has a document (a
 * test of a NULL document is not true). col: the columns of the batch, outer[k * SIFT_AGG_XCMPS + c] the one comparison c of test k is with.
 */
extern void sift_agg_row_tests_eval(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint64 yes[][SIFT_VEC_WORDS],
								   uint64 known[][SIFT_VEC_WORDS]);
extern void sift_agg_row_tests_eval_mask(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint32 test_mask,
										 uint64 yes[][SIFT_VEC_WORDS], uint64 known[][SIFT_VEC_WORDS]);
/*
 * Test k of one row whose nel elements are ev, with the one value outer[c] each comparison c is with. late[e] (late NULL: none) is the error the members of element e raised
 * (sift_agg_recfn_values): as PostgreSQL's EXISTS, which stops at the first element that passes, it is the statement's when no element before it passes
 */
extern bool sift_agg_row_test_one(SiftAggRowTests *t, int k, const SiftVec *ev, uint32 nel, const SiftVec *outer, const SiftVec *col, uint32 row, ErrorData *const *late, ErrorData **err);

/*
 * The equalities `element column = constant` (OpExprs over SIFT_AGG_ELEM_VATT + the column) of the tests of stream s that every row the statement keeps passes (need 1, or a WHERE that reads the
 * flag as true): a row the layout holds none of whose elements passes one of them is not kept, so a format may leave unread the units whose elements cannot pass one. calls: one of those tests
 * is an EXISTS, which a row whose list the layout cannot hold decides by calling its function (that may raise for a JSON null), not by a containment
 */
extern List *sift_agg_ext_required_elems(const SiftAggExt *x, int s, bool *calls);

/*
 * An equality eq of sift_agg_ext_required_elems as the predicate p of the leaf of its element column, its value in v: false when the column has no leaf of its own (a kind, an array the index
 * keeps as its image alone, whose leaf holds the whole images) or the leaf cannot decide it
 */
extern bool sift_agg_elem_leaf_pred(const SiftAggXElem *el, const OpExpr *eq, SiftColPred *p, SiftColValue *v);

typedef struct SiftAggLateProbe SiftAggLateProbe;

/* The items and the quals of the element (SiftAggExt.late_where) over the members of rec, the evaluation of the function of the rows read from the heap */
extern SiftAggLateProbe *sift_agg_late_probe_open(const List *items, const List *where, EState *estate, const SiftAggRecFn *rec);

/*
 * The elements of a chunk of nel members of rec, read from the heap, that the quals ee keep (NULL: all), and in *late the error of the late columns of each kept member (NULL: rec computes none).
 * When the quals read a late column, a member whose cast raised is tested by the quals as the statement has them: the error is the statement's when they reach the cast, as they do in its plan.
 */
extern uint64 *sift_agg_late_keep(SiftAggLateProbe *lp, SiftAggElemEval *ee, SiftAggRecFn *rec, ExprContext *econtext, MemoryContext cx, SiftVec *ev, uint32 nel, ErrorData ***late);

typedef struct SiftUnnestIn
{
	const SiftArrayLayout *lay;
	const uint64 *parent_mask;	/* the parents that take part (n_parents bits) */
	const uint64 *elem_mask;	/* the elements that pass the quals of the element (n_elems bits); NULL: all of them */
	const uint64 *poison;		/* the parents whose column cannot hold their array (n_parents bits); NULL: none */
	const uint64 *doc_valid;	/* the parents whose document is not NULL; NULL: all. A NULL document has no elements */
	bool		left;			/* LEFT JOIN LATERAL ... ON true: a parent with no element is one pair with SIFT_UNNEST_NONE */
} SiftUnnestIn;

struct SiftAggElemEval;

/*
 * ee: the quals of the element (NULL: none). True when the cells of a cube answer the spec; *dims, bit c: the element column c is one the cube must have as a dimension. The dimensions of a star
 * join may only keep the fact rows by one column of the table and give the statement nothing: the cells answer a granule whose rows the caller proves all join once
 */
extern bool sift_agg_elem_cells_ok(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims);
extern bool sift_agg_elem_cells_ok_f2(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims,
									  bool allow_vqual, bool allow_month);
extern int sift_agg_cells_vqual_absent_leaf(const Node *clause);
extern const Var *sift_agg_cells_vqual_dict_var(const Node *clause);

typedef enum SiftMonthUnit
{
	SIFT_MUNIT_MONTH = 0,
	SIFT_MUNIT_QUARTER = 1,
	SIFT_MUNIT_YEAR = 2,
	SIFT_MUNIT_DAY = 3,
	SIFT_MUNIT_WEEK = 4
} SiftMonthUnit;

extern bool sift_agg_shift_date(int32 d0, const Interval *iv, int32 *out);

#define SIFT_TWO_CELLS_MAX_AGGS	64
#define SIFT_TWO_BIN_MAX_CLAUSES 4

typedef enum SiftTwoAggSrc
{
	STWO_AGG_NONE = 0,
	STWO_AGG_FACT_COUNT,		/* COUNT(*) or COUNT(non-null inner agg/id) -> fact_count */
	STWO_AGG_DIM_COUNT,			/* COUNT(elem_dim) -> dim nonnull ? fact_count : 0 */
	STWO_AGG_FACT_NONNULL,		/* COUNT(inner_avg/sum/min/max(ecol)) -> fact_meas.count_nonnull */
	STWO_AGG_FACT_AVG,			/* outer AVG/SUM/MIN/MAX of inner AVG(ecol) -> fact_meas */
	STWO_AGG_ELEM_SUM,			/* outer SUM(inner_sum(ecol)) -> elem meas */
	STWO_AGG_ELEM_SUM_AVG,		/* outer AVG(inner_sum(ecol)) -> sum from elem meas, n from fact_nonnull */
	STWO_AGG_ELEM_MINMAX,		/* outer MIN(inner_min(ecol)) or MAX(inner_max(ecol)) -> elem meas */
	STWO_AGG_ELEM_CNT_STAR,		/* outer SUM/AVG(inner_count_star) -> sum=row_count, n=fact_count */
	STWO_AGG_ELEM_CNT_COL,		/* outer SUM/AVG(inner_count(ecol)) -> sum=meas.count_nonnull, n=fact_count */
	STWO_AGG_BIN_COUNT,			/* outer COUNT(*)/COUNT(col) FILTER (WHERE bin_pred) -> bins / fact_bins */
	STWO_AGG_DIST_ATTR,			/* outer COUNT(DISTINCT row_attr) [FILTER (WHERE bin_pred)] -> dist_leaf */
	STWO_AGG_GROUPING			/* GROUPING(keys): metadata computed by SiftAggGroup */
} SiftTwoAggSrc;

typedef struct SiftTwoBinPred
{
	int			ecol;			/* element column slot in inner_spec->ext->elem */
	int			nclauses;
	bool		is_or;
	bool		want_nonnull;	/* true for COUNT(col) / COUNT(DISTINCT col), false for COUNT(*) */
	uint8		op[SIFT_TWO_BIN_MAX_CLAUSES];
	double		val[SIFT_TWO_BIN_MAX_CLAUSES];
} SiftTwoBinPred;

typedef struct SiftTwoAggMap
{
	SiftTwoAggSrc src;
	int			ecol;			/* element column slot (for measure, dim, or bin) */
	int			inner_key;		/* inner_spec->key index (for STWO_AGG_DIST_ATTR) */
	bool		has_bin;
	bool		map_only_bin;	/* true when bin predicate came from inner SUM/MIN/MAX (exact on map cubes only) */
	SiftTwoBinPred bin;
} SiftTwoAggMap;

typedef struct SiftTwoCellsPlan
{
	uint64		inner_elem_dims;	/* bit c: element column c is in inner GROUP BY (must match cube dims exactly) */
	uint64		outer_dims;			/* bit c: element column c is read by outer keys or inner elem_where */
	int			key_ecol[SIFT_AGG_MAX_KEYS];
	int			month_key_idx;		/* outer key index for date_trunc('month', ...)::date, -1: none */
	uint64		rewrite_dist_id;	/* bit j: outer agg j is COUNT(DISTINCT id) rewritten to COUNT(*)/COUNT(case) */
	int			naggs;
	SiftTwoAggMap agg[SIFT_TWO_CELLS_MAX_AGGS];
} SiftTwoCellsPlan;

extern bool sift_agg_month_expr_derive(const SiftAggSpec *spec, int derive_idx, int rdim,
									   SiftMonthUnit *unit_out, SiftAggCol *date_col_out,
									   int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_month_invariant_derive(const SiftAggSpec *spec, int derive_idx);

extern bool sift_agg_cells_pgexpr_ok(const Node *e);
extern bool sift_agg_month_expr_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim,
									  bool check_iv_bound, SiftMonthUnit *unit_out,
									  int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_rdim_shift_interval(const SiftStarDim *dim, int pay, uint32 row, Interval *out);

#endif	/* SIFT_AGG_UNNEST_FFI_H */
