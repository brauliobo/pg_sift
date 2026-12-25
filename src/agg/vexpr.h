/*
 * agg/vexpr.h - what the operators of Sift Aggregate (agg/topn/topn.h, agg/win/window.h, agg/stream.h, agg/sip_scan.h, agg/cost/card.h) share: the format they run over, the columns of the index a query reads,
 * the batches a scan hands them, and the compiler of the expressions of the query (agg/vexpr/vexpr.h) from the Expr trees PostgreSQL planned.
 *
 * The format of a relation is the SiftStoreOps the registry finds for it (core/store/ops.h): whether it owns an index, holds a leaf in a column, is sorted by columns, and the source of batches
 * it opens over a snapshot are asked of it, and the operators know nothing else of the files.
 *
 * An expression is compiled twice: when the path is made, to know that the machine runs it (parameters stand for typed NULLs), and when the node starts or is scanned again, with the
 * parameters of that execution (a generic plan keeps its Param nodes; no value is ever kept from the plan) and the zone of the session at that time (a plan outlives a SET TIME ZONE).
 */
#ifndef SIFT_AGG_VEXPR_PLAN_H
#define SIFT_AGG_VEXPR_PLAN_H

#include "postgres.h"

#include "commands/explain.h"
#include "nodes/execnodes.h"
#include "access/genam.h"
#include "nodes/params.h"
#include "utils/tuplestore.h"
#include "nodes/pathnodes.h"
#include "utils/array.h"

#include "agg/batch_source.h"
#include "agg/cost/card_est.h"
#include "agg/vexpr/vexpr.h"
#include "agg/engine.h"
#include "agg/inset/inset.h"
#include "core/zoneoff.h"

/* The format that owns a relation is the one the registry finds (core/store/ops.h); these ask it and give NULL, false or -1 where it keeps no such capability */
extern bool sift_agg_rel_owned(Oid relid, bool is_table);
/* the owner of the relation keeps its parts in an order (core/store/ops.h SiftOrderOps): the operators that read the order of the parts, and the Top-N tournament, are planned over it */
extern bool sift_agg_rel_ordered(Oid relid, bool is_table);
/* the relation of the input holds attribute att, of the class, in one leaf the scan decodes as it is stored (SAGG_C_NONE: a jsonb document read for the presence of a key) */
extern bool sift_agg_input_holds(const SiftAggInput *in, int att, SiftAggClass cls);
/* the parts of the index are sorted by the attributes atts[0 .. n-1], each ascending, NULLs last */
extern bool sift_agg_rel_sorted_by(Oid relid, bool is_table, const int *atts, int n);
/* the statistics the index or the sift_table folded when its parts were written (agg/cost/card_est.h), NULL when it has none, and the leaf of them that holds column col (0-based) of an index, -1 when it has none */
extern const SiftCardStatsView *sift_agg_rel_card_view(Oid reloid, bool is_table);
extern int	sift_agg_rel_card_leaf(Oid indexoid, int col);
/* The share of the rows of a sift_table its store keeps as rows, which a scan decodes and vets whatever its quals prune (SiftStoreStats.row_frac) */
extern double sift_agg_rel_row_frac(Oid relid);
/* The share of the rows of an index a delete or a column delta may hit, whose addresses a scan decodes (SiftStoreStats.addr_frac) */
extern double sift_agg_index_addr_frac(Oid indexoid);
/* the batches of the input over the snapshot of the estate: only the rows that pass quals (NULL: all), in the order of the index columns (ascending, NULLs last) when sorted is set */
extern SiftAggSource *sift_agg_rel_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);
extern bool sift_agg_rel_par_ok(Oid relid, bool is_table);
extern void sift_agg_rel_par_plan(EState *estate, const SiftAggInput *in, SiftParPlan *out);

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

#define SIFT_AGG_MAX_RANGES	64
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

/* The decoding of a column of the type of the Var: false for a type the engine does not decode (SiftAggClass SAGG_C_NONE) or a numeric without a precision of at most 38 digits */
extern bool sift_agg_vec_type(Oid typid, int32 typmod, SiftAggInCol *out);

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

/* The SiftCmpOp of the operator name (= <> < <= > >=); false for any other */
extern bool sift_agg_cmp_op_of(const char *name, int *op);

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
extern Path *sift_agg_postgres_serial_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, PathTarget *target, List *having, double groups);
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

#endif							/* SIFT_AGG_VEXPR_PLAN_H */
