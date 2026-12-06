/*
 * agg/plan/int.h - what plan.c (a table) and plan_part.c (a table of partitions) of Sift Aggregate share: the state of the plan of one index, and the compile of a statement against it.
 */
#ifndef SIFT_AGG_PLAN_INT_H
#define SIFT_AGG_PLAN_INT_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/plan/shape.h"
#include "agg/refuse.h"
#include "col/am.h"
#include "core/store/ops.h"

struct SiftAggRelSource;

/* The leaves an unnest reads the arrays of a relation by: those of a sift_col index, or of the store of a sift_table whose format reads its elements (SiftJsonbOps.table_elems); schema NULL: none.
 * Attribute att (of the index or the table) is held by the leaves that name it among the nleaves[att] from first[att] (SiftStoreSchema); json[att]: it is a jsonb document */
typedef struct SiftAggLeaves
{
	const SiftColSchema *schema;
	const int  *first;
	const int  *nleaves;
	const bool *json;
} SiftAggLeaves;

/* i over the leaves of attribute att of r */
#define foreach_att_leaf(i, r, att) \
	for (int i = (r)->first[att]; i < (r)->first[att] + (r)->nleaves[att]; i++) \
		if ((r)->schema->cols[i].attno == (att))

typedef struct AggPlan
{
	PlannerInfo *root;
	RelOptInfo *rel;
	RelOptInfo *out;
	Oid			relid;			/* the relation scanned: the index, or the table */
	IndexOptInfo *index;		/* a sift_col: its index; NULL for a sift_table */
	const SiftColRel *colrel;	/* a sift_col: the planner's own copy of the state of its index, which a reload of the relcache entry does not free; NULL for any other source */
	SiftAggLeaves leaves;
	const SiftStoreOps *ops;	/* the format of the relation; for an index NULL when it holds nothing (a stale index) */
	bool		is_table;		/* a sift_table: sch is the schema of its store, as it is of an index, whose attributes are those of the table */
	SiftStoreSchema sch;
	const AttrNumber *tab_att;	/* a sift_table partition read by the plan of its partitioned table (SiftAggRelSource.part_att): sch is its schema as the attributes of the parent name them; NULL: its own */
	List	   *part_leaves;
	SiftAggSpec	spec;
	int		   *key_bit;		/* the bit of the set masks each key of the statement is: its key of the scan, past them a constant of grouping sets (const_keys.c); -1 none */
	int			cap_aggs;		/* the room of spec.agg and spec.func */
	int			cap_funcs;
	List	   *scan_tlist;
	struct HTAB *scan_lookup;
	List	   *generated;
	bool		generated_loaded;
	SiftFilterReg *freg;		/* the distinct FILTER clauses of the statement */
	bool		in_filter;		/* compiling a FILTER clause: its operands are constants, which the clause folds into its bitmaps at plan time */
	bool		pg_derive;		/* a key or argument that PostgreSQL's evaluator computes is not computed by the native derivations: the partitions of one table compile to one plan whichever kinds of relation they are */
	AggRefusal	why;			/* the first reason the compile gave up for, which sift_agg_compile_on names for the arm, and the expression of the statement it refused (NULL: no one) */
	Node	   *why_at;
	bool		batch_ok;		/* the quals no scan key says may be run over the batches of the scan (SiftAggSpec.vqual): the scan of one relation that no other operator reads the rows of, or the unnest of its array by a store that runs them (SiftJsonbOps.row_quals) */
	struct SiftAggExt *xseed;	/* the dimensions or the unnest the join of the statement makes of its relations (agg/ext.h); NULL for a scan of the fact relation alone */
	Node	   *pair_src[SIFT_AGG_RESID_COLS];	/* the Var or the expression of the fact table each column xseed->rcol[i] of the pairs is (agg/join/pairs.h) */
	List	   *dim_rels;		/* the RelOptInfo of each dimension, in the order of xseed->dim */
	List	   *gen_vars;		/* the columns the generic aggregates read, from any relation of the statement: the position + 1 of a column is the attribute their expressions read it as (agg/gen/gen.h) */
	RelOptInfo *elem_rel;		/* the relation of the unnest */
	int			elem_ord_attno;	/* 1-based varattno of WITH ORDINALITY column on elem_rel, 0 if none */
	RelOptInfo *series_rel;		/* the relation of a LATERAL generate_series of the fact row (agg/join/series_plan.h) */
	AttrNumber	pair_doc;		/* the document an inner unnest takes its array from: a row of a NULL document has no element, so every row the statement reads has a value of it; 0: none */
	bool		numeric_paths;
	bool		check_path_avg;
	bool		members;		/* a member of a map of a document, and the integer cast of a key, may be a column of the scan of a format that reads the rows its leaves cannot hold from the document (sift_agg_members_again); a format whose scan reads them from the exceptions of its chunks (SiftJsonbOps.exact_values) always may */
	bool		score_ok;		/* an aggregate over sift.score(ctid): the scan that brings its rows brings their scores (agg/hybrid/plan.c) */
	IndexOptInfo *text;			/* the sift index of the text queries of the statement, if it has them (agg/text.c) */
	List	   *text_quals;		/* the clauses they come from */
	List	   *text_queries;		/* the arms of their search (SiftAggSpec.text_queries) */
	const RestrictInfo *sub_qual;	/* the EXISTS over the elements of an array that the scan joins the dimensions of its elements for and decides itself (agg/exists_plan.h): no clause of the table is compiled for it */
	List	   *key_quals;		/* the clauses that are scan keys of a key column of the index: an unnest tests its rows by them before it reads their elements (col/f2/agg/unnest/where.c) */
	List	   *batch_quals;	/* the clauses that are batch quals (SiftAggSpec.vqual) */
	List	   *tests;			/* the tests of the elements of an array (EXISTS, jsonpath) that the scan decides itself (agg/unnest/exists.h): no clause of the table is compiled for those of a WHERE, a FILTER reads their flags */
	const int  *elem_map;		/* the element column of the union of the tests' (SiftAggElemRte) that column i of the relation of the test being built is; NULL: its own */
	int			elem_stream;	/* the stream of the Ext (sift_agg_ext_stream) whose elements are the columns of elem_rel */
	bool		heap_rows;		/* the unnest of a sift_table reads every row again by its address: a qual or a test of the statement only the row itself decides (sift_agg_unnest_ready) */
	bool		unmatched_null;	/* the key being compiled reads a placeholder the outer join of a preserved dimension nulls (sift_agg_placeholder_key): a derivation, NULL in its unmatched rows */
	bool		derive_raises;	/* a pre-join derivation compiled so far may raise */
	bool		rows_from_store;	/* the columns a row Top-N gives are those its scan decodes, which it carries beside the sort columns: no heap row is fetched (sift_agg_rows_store_path) */
	List	   *cuts;			/* the aggregates the statement reads only as slices, carrying their cut (agg/order/cut.h) */
	double		lift_rows;		/* the rows a join of lookups PostgreSQL only guesses passes (sift_agg_lookups_guess), whose groups the path reports to the plan above; 0: its own count */
	const char *route_why;		/* EXPLAIN (SIFT): why the scope route the join names was not taken (NULL: none refused) */
} AggPlan;

/* An index of format major 2 with no expression; usable also has no predicate (a partial index serves a statement that implies it, which only plan.c judges) */
extern bool sift_agg_index_owned(const IndexOptInfo *ix);
extern bool sift_agg_index_usable(const IndexOptInfo *ix);
/* The copies of the unordered serial group paths of out that leave their groups sorted for the window, the DISTINCT or the ORDER BY of the statement (agg/plan/order.c) */
extern void sift_agg_order_paths(PlannerInfo *root, RelOptInfo *out);
/* The push path of a join in the orders the statement and the GroupAggregate of its own plan sort the groups by: unordered, it loses to the sorted plan of the join the costs cannot tell from it */
extern void sift_agg_order_push_paths(PlannerInfo *root, RelOptInfo *out, const CustomPath *cp);

/* Compiles the keys, aggregates and quals of the statement against p->index; false when the index does not hold what they read */
extern bool sift_agg_compile_on(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);

/*
 * Whether a plan that read members (p->members) is compiled again without them: the format reads the member of a row its leaves cannot hold from the document (no SiftJsonbOps.exact_values), and
 * the plan failed with members or integer casts of keys, or a member read may raise before a batch qual, a FILTER, a join or a text bridge can exclude its row
 */
extern bool sift_agg_members_again(const AggPlan *p, bool ok);

/* The group path of the statement over one source: compiled with the members of a map as columns of the scan, and again without them when the plan drops rows after the source (plan_hybrid.c) */
extern void sift_agg_source_group_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, const struct SiftAggRelSource *s, GroupPathExtraData *extra, List *group_exprs);

/* Compiles the keys, sets and aggregates of the statement, not its quals, against p->index; the caller's scan brings the rows (plan_hybrid.c) */
extern bool sift_agg_compile_head(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
/* the Ext the spec of p is compiled with (p->xseed), which knows whether a qual of the fact table may raise (SiftAggExt.quals_first) */
extern SiftAggExt *sift_agg_spec_ext(AggPlan *p);

/* plan_hybrid.c: sift.score(ctid) as the argument of an aggregate when the scan brings scores; the text query (body @@> 'q') among the quals; the statement is of the shape the node answers */
extern bool sift_agg_score_col(AggPlan *p, const Expr *e, SiftAggCol *out);
/* the statement reads sift.score() or sift.max_score() of a relation other than relid: only the scan of the fact brings scores, and the function itself raises */
extern bool sift_agg_reads_other_score(PlannerInfo *root, Index relid);
extern bool sift_agg_text_qual(AggPlan *p, RestrictInfo *ri);
extern bool sift_agg_compile_text(AggPlan *p);
extern bool sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
extern List *sift_agg_group_exprs_of(PlannerInfo *root);

/* The HAVING of the statement: none below the grouping stage, where extra is NULL */
static inline List *
sift_agg_having(const GroupPathExtraData *extra)
{
	return extra != NULL ? (List *) extra->havingQual : NIL;
}

/* The paths of the one table of the input: the table or each index that holds what the statement reads; extra is NULL below the grouping stage */
extern void sift_agg_scan_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);
/* plan_distinct.c: SELECT DISTINCT of the columns of one table, at the UPPERREL_DISTINCT stage */
extern void sift_agg_distinct_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);

/* The path of the plan for the output relation; a spec with parts reads each of their indexes into the same groups */
extern void sift_agg_add_group_path(AggPlan *p, RelOptInfo *output_rel, List *group_exprs, List *having);
/* plan_topn_rows.c: the path of ORDER BY columns LIMIT K of the rows of one table, at the UPPERREL_ORDERED stage */
extern void sift_agg_add_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
/* the rows of the one table of the statement, all of them in the order of its ORDER BY, from the columns of its store: the input of a node above that reads every row (Sift Distinct On); NULL when the store cannot give them */
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
/* the row Top-N of the one index in hand (a partition's), and its path once the scan is priced: offered are the rows it tests (of the relation, or of its join), fed those of them the scan
 * reads into the heap of the winners; dims are the plans of the dimensions of a join, and what they cost */
extern bool sift_agg_rows_compile(AggPlan *p, uint32 k);
extern Node *sift_agg_rows_window_aggs(Node *expr);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);
extern void sift_agg_rows_add(AggPlan *p, uint32 k, double offered, double fed, Cost scan, List *dims, Cost dims_startup, Cost dims_total);
/* a partitioned table the plan can read as one scan, and the row Top-N over the partitions left after pruning */
extern const AttrNumber *sift_agg_table_attnos(PlannerInfo *root, const RelOptInfo *leaf, const RelOptInfo *top);
extern bool sift_agg_compile_fact_source(AggPlan *p, GroupPathExtraData *extra, Relation rel);
extern List *sift_agg_live_leaves(PlannerInfo *root, const RelOptInfo *parent);
extern AttrNumber sift_agg_leaf_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);
extern AttrNumber sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);
extern IndexOptInfo *sift_agg_index_as_parent(PlannerInfo *root, const RelOptInfo *leaf, Index top, const IndexOptInfo *ix);
extern bool sift_agg_partitioned_rel_ok(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_add_rows_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k);

/* The plan of a sift_table or of an open index: the format that owns it (ops NULL when none does) and, for a table, the schema of its store; false: no format owns the table */
extern bool sift_agg_plan_table(AggPlan *p, Oid relid);
extern void sift_agg_plan_index(AggPlan *p, Relation irel);

/* The relation of the plan as the scan reads it, and the operator family of an attribute of the host */
extern Bitmapset *sift_agg_plan_rows_notnull(const AggPlan *p);
extern SiftAggRel sift_agg_plan_rel(const AggPlan *p);
extern Oid sift_agg_plan_opfamily(const AggPlan *p, int att);

/* plan_qual.c: the quals of the index scan; the index holds every row the statement reads; the quals of the statement compiled into p->spec (false: the scan cannot decide one) */
extern Expr *sift_agg_index_qual(AggPlan *p, Expr *clause);
/* the comparison of one column the clause implies when it is no index qual itself (a row comparison, a coalesce, a nullif, IS NOT DISTINCT FROM), NULL for none (agg/plan/prednorm.c) */
extern Expr *sift_agg_implied_qual(PlannerInfo *root, Expr *clause);
/* a IS DISTINCT FROM a constant as the tests a clause of the scan says: a <> c OR a IS NULL, or a IS NOT NULL for a NULL c; NULL when it is not of that form (agg/plan/prednorm.c) */
extern Expr *sift_agg_distinct_tests(const DistinctExpr *d);
extern bool sift_agg_index_complete(const AggPlan *p);
extern bool sift_agg_compile_quals(AggPlan *p);
/* the refusal of the compile (AggPlan.why, why_at) as the reason of the single arm, with the expression or condition it refused */
extern void sift_agg_single_refused(AggPlan *p);

/* plan_rows_out.c: the columns a row Top-N gives, and the dimensions of its join for EXPLAIN */
extern bool sift_agg_rows_outputs(AggPlan *p);
extern bool sift_agg_float_factor_sum(const Aggref *a);
/* An aggregate the native kernels of the scan fold, not entered in the scan tlist (the caller decides what the node gives it as) */
extern bool sift_agg_agg_kind_with_constant(const Aggref *a, SiftAggCall *g);
extern bool sift_agg_compile_agg_native(AggPlan *p, Aggref *a);

/* plan_tid.c: a WHERE clause that bounds ctid by a constant TID narrows the TID range of the spec; false: not one */
extern bool sift_agg_tid_qual(AggPlan *p, const RestrictInfo *ri);

/* A column of the fact relation that its index holds as a plain leaf of the class of its type */
extern bool sift_agg_plan_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_plan_expr_column(AggPlan *p, const Expr *e, SiftAggCol *out);
/* plan_cols.c: a column the scan reads whatever its form (a leaf, a datum, an index or generated expression), and a key or argument the scan computes from columns (agg/plan/rewrite.h) */
extern bool sift_agg_kind_takes_col(const SiftAggCall *a, bool check_path_avg);
extern bool sift_agg_read_numeric_path(AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_read_of(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_derived_col(AggPlan *p, Expr *e, bool key, SiftAggCol *col);
extern bool sift_agg_piped_keeps_fact(const AggPlan *p);
extern bool sift_agg_gen_raises(const List *aggs);
/* the resolver of the columns of an expression of the scan for agg/plan/rewrite.h */
extern bool sift_agg_resolve_column(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out);
/* A sort key of a row Top-N: a column or an expression of the scan under any collation, since the heap of the best rows compares by the sort operator */
extern bool sift_agg_compile_sort_key(AggPlan *p, Expr *e, SiftAggCol *k);
/* a column the scan holds in a native vector: of the kernels' classes, or the text of a table */
extern bool sift_agg_plan_native_column(AggPlan *p, const Expr *e, SiftAggCol *out);
/* the same for a column the scan reads as any value: the kernels' columns, the text of a table, the datums, and a column of a dimension or of the unnested element (an aggregate of PostgreSQL's own functions reads them) */
extern bool sift_agg_plan_read_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out);
/* a key or argument PostgreSQL's executor computes from columns of the scan, as a column of the scan */
extern bool sift_agg_pg_derived_col(AggPlan *p, Expr *e, bool key, SiftAggCol *col);
/* plan_filter.c: the FILTER clause of an aggregate, as the id (1 on) of a clause of the scan; false when the scan cannot decide it */
extern bool sift_agg_compile_filter(AggPlan *p, Expr *filter, int *fclause);
/* An OR of the WHERE one of whose arms is a test of the elements of the row (p->tests), or IS [NOT] TRUE or FALSE of an AND or OR of such: the AND or OR of the flag of the test and the quals
 * of the other arms, as a FILTER has them (NULL: none) */
extern Expr *sift_agg_tests_bool_qual(AggPlan *p, Expr *clause);

/* n with each placeholder as its expression nulled by the outer joins that null the placeholder: a strict one through its columns, any other NULL where a join keeps a row without its
 * nullable side (CASE WHEN the element of the unnest, or a NOT NULL column of the fact table, is there): false when the scan cannot tell such a row */
extern bool sift_agg_placeholder_values(AggPlan *p, Node *n, Node **out);
/* n is a placeholder sift_agg_placeholder_values leaves as one: the scan computes its expression before the join, which gives NULL where it adds a row no fact row matched */
extern bool sift_agg_placeholder_below_join(const Node *n);
/* n with each such placeholder as its expression */
extern Node *sift_agg_placeholder_strip(Node *n);
/* the same when each such placeholder is NULL where its columns are (a strict expression of them), as where the scan adds a row; NULL: one is not */
extern Node *sift_agg_placeholder_strip_strict(Node *n);
/* n with each such placeholder as a NULL: what n is above the join, besides them */
extern Node *sift_agg_placeholder_above_join(Node *n);
/* the same for a group key, which may also read a placeholder of the fact table that the outer join of a preserved dimension nulls when the scan cannot tell its rows: its expression when
 * the key is strict around it; unmatched says the key reads one (AggPlan.unmatched_null) */
extern bool sift_agg_placeholder_key(AggPlan *p, Node *n, Node **out, bool *unmatched);
/* const_keys.c: the keys of grouping sets that are constants (key_bit -2) numbered past the nexprs keys of the scan; their count */
extern int	sift_agg_const_keys_number(AggPlan *p, int nexprs);
/* the GROUPING() of each constant key, which the scan computes for its output; false (refused) when two constants are one expression, whose GROUPING() would be one */
extern bool sift_agg_const_key_groupings(AggPlan *p, List **out);
extern bool sift_agg_const_keys_as_written(const AggPlan *p);
/* the outputs of tlist and qual with each constant key the scan computes the GROUPING() of (in scan_tlist) nulled in the sets that do not hold it */
extern List *sift_agg_const_keys_output(PlannerInfo *root, List *tlist, List *scan_tlist, List **qual);
/* The first refusal is the one sift_agg_compile_on names for the arm. */
static inline bool
agg_refused_at(AggPlan *p, AggRefusal why, Node *e)
{
	if (p->why == AGG_REFUSE_NONE)
	{
		p->why = why;
		p->why_at = e;
	}
	return false;
}
/* CASE WHEN cond THEN e END */
extern Node *sift_agg_case_when(Node *cond, Node *e);
/* n reads a placeholder an outer join nulls (NULL where the join adds a row with no match, its expression elsewhere), other than of the LEFT JOIN of an unnest, whose pairs say it, or of a
 * relation alone on the nullable side of an outer join, which may be the fact table of a preserved dimension */
extern bool sift_agg_nulled_placeholder(Node *n, PlannerInfo *root);
/* e with the jsonb_typeof(doc -> 'key') of its shredded keys, and with values their `->>` text and its float8 cast, as virtual columns (agg/qual/jsonb.c), for a scan that reads them; e itself when this one cannot */
extern Expr *sift_agg_plan_json_vars(AggPlan *p, const Expr *e, bool values);
/* the plan reads an unnest whose scan reads the presence of the keys of a document (SiftJsonbOps.unnest_keys): its JSON reads are those tests alone, no scan key */
extern bool sift_agg_plan_unnest_keys(const AggPlan *p);
/* the value of the presence leaf of the shredded document doc (agg/plan/qual.c), NULL exactly where the document is SQL NULL, and the column of the index the document is; NULL: no such leaf */
extern Var *sift_agg_doc_present_var(const AggPlan *p, const Expr *doc, int *att);
/* the conjuncts of a clause, its nested ANDs flattened */
extern List *sift_agg_conjuncts(Expr *clause);
/* sift_agg_plan_json_vars of a WHERE or FILTER clause, read for its truth alone (sift_agg_json_vars) */
extern Expr *sift_agg_plan_json_test(AggPlan *p, const Expr *test, bool values);
/* The scan raises the error of a float8 cast of a key of a document for the rows PostgreSQL's own plan raises it for (agg/jsonb_order.c) */
extern bool sift_agg_json_cast_order_ok(AggPlan *p);
/* The statement is one the node may answer, whatever its relations; and the relation is a plain table the node may read (no inheritance, sampling or security quals) */
extern bool sift_agg_plan_query_ok(PlannerInfo *root, RelOptInfo *output_rel);
extern bool sift_agg_plan_fact_ok(PlannerInfo *root, RelOptInfo *rel);
/* The base relations of a join relation: its relids without the joins of the query */
extern Relids sift_agg_plan_base_relids(PlannerInfo *root, RelOptInfo *rel);
/* The path of a join: child_paths are the plans of the dimensions, whose cost and that of the join come on top of the scan's */
extern void sift_agg_add_join_path(AggPlan *p, List *group_exprs, List *having, List *child_paths, Cost extra_startup, Cost extra_total, double pg_rows);
/*
 * The groups the path reports to the plan above. Where PostgreSQL's count of a lookup is a default guess (lift_rows), a plan above that takes one group for one nests loops on a
 * null-safe key and runs the aggregate under it again for each row: the groups are those of the lifted rows, at least the plan's own and at most a thousand more, where more only multiplies in the join
 * above. The price keeps the plan's own count: the choice of the scan does not move.
 */
extern double sift_agg_reported_groups(const AggPlan *p, List *group_exprs, double groups);

/* The columns the planners of joins and unnests answer for plan.c: false when the expression is not one of theirs */
extern bool sift_agg_star_column(AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_star_joined_col(AggPlan *p, Expr *e, bool key, SiftAggCol *out);
/* the class equates expressions of the query: a sort key (GROUP BY, ORDER BY) is a class of its one expression, which joins nothing */
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
extern bool sift_agg_plan_doc_column(const AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_unnest_column(AggPlan *p, const Expr *e, SiftAggCol *out);
/* The pieces of the planner of a star join that the planner of the other joins (agg/join/plan.h) reuses */
extern const Var *sift_agg_plain_var(const Node *n);
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_key_type_ok(Oid typid);
extern bool sift_agg_in_target(const RelOptInfo *rel, const Var *v);
extern bool sift_agg_dim_rel_readable(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
extern bool sift_agg_dim_rel_passes(PlannerInfo *root, RelOptInfo *rel, int ndims, SiftAggJoinMode mode, bool on_pairs);
extern void sift_agg_star_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs, double *charge, Relids cut);
extern void sift_agg_star_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut);
extern bool sift_agg_unnest_ready(AggPlan *p);
extern Aggref *sift_agg_unnest_filter_as_case(const AggPlan *p, Aggref *a);
/* the pieces of it that the planner of an EXISTS over the elements (agg/unnest/exists.h) takes apart: the statement compiles to what the scan of an unnest computes; the quals of the table become those the scan evaluates on its batches and on a row of the heap */
extern bool sift_agg_unnest_compile(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
/* the quals of a relation (RestrictInfo) as the executor of the statement runs them: the cheaper first (a row that fails one is not given to a cast that raises for it), the order of the statement among equals */
extern List *sift_agg_quals_in_order(PlannerInfo *root, List *infos);
extern bool sift_agg_unnest_where(AggPlan *p);
extern bool sift_agg_unnest_matches_native(const AggPlan *p);
/* agg/unnest/exists.c: the qual of the flag of the test a conjunct of a FILTER is (the virtual attribute SIFT_AGG_XFLAG_VATT + the test against true or false); NULL when it is none of the tests of the plan */
extern Expr *sift_agg_unnest_test_qual(const AggPlan *p, const Node *conjunct);
/* the virtual attribute of the flag of the test of the plan e is (SIFT_AGG_XFLAG_VATT + the test), a column an expression of the scan reads; InvalidAttrNumber: none */
extern int	sift_agg_unnest_test_vatt(const AggPlan *p, const Expr *e);
/* e with each containment whose lists of strings the tests of the plan read as the flags of those tests and the containment of its other members, NULL where its document is */
extern Expr *sift_agg_tests_split(const AggPlan *p, const Expr *e);
/* the WHERE clause is a test of the plan, which the scan decides: it is not compiled as a qual of the table */
extern bool sift_agg_unnest_test_ri(const AggPlan *p, const RestrictInfo *ri);
/*
 * A containment doc @> '{..}' whose members include lists of strings the tests of the plan read (agg/unnest/path.h sift_agg_unnest_path_members): the quals of their flags, and in rest the
 * containment of the other members (NULL: none). Of its NOT, IS FALSE or IS NOT TRUE, whose members are all such lists: the qual that one flag is false, and that the document is not NULL where
 * the test needs it. NIL: no such clause, or a test the plan does not read
 */
extern List *sift_agg_tests_contains_quals(AggPlan *p, const Expr *clause, Expr **rest);
/* the rows of the join of the fact rows with their elements, from the lengths of the arrays the index holds (PostgreSQL's own when it has none) */
extern double sift_agg_unnest_rows(const AggPlan *p, double input_rows);

/*
 * The groups of an unnest whose input PostgreSQL takes at the floor it gives a function over a lookup it has no statistics for (at most 100 rows, where the elements of the table are many): the
 * tuples that reach the groups at the geometric mean of the floor and the elements the scan reads, and no more groups than the combinations of the distinct values of the keys' leaves; -1: the
 * estimate of the keys stands (grouping sets, a key no leaf with distinct values gives, more input rows)
 */
extern double sift_agg_unnest_floor_groups(const AggPlan *p, double input_rows);
/* The share of the rows of the table the scan of an unnest reads: the granules the zones of the quals leave, the keys its runs or its scope route read of a join of join_rows */
extern double sift_agg_unnest_read_share(const AggPlan *p, double join_rows);
extern Cost sift_agg_unnest_pairs_cost(const AggPlan *p, const RelOptInfo *input_rel);
extern void sift_agg_unnest_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);

/* What a planner does with a plan bound to one source of a fact: seeds the join of the statement in it and compiles the statement; for a partitioned fact it does so for a source of every partition */
typedef bool (*SiftAggCompileFn) (AggPlan *p, const void *stmt);
/* Adds the path of a plan that compiled: for a partitioned fact the one plan of all its partitions */
typedef void (*SiftAggAddFn) (AggPlan *p, const void *stmt);

/* The fact of a join the plan reads: a plain table that has a source, or a partitioned table */
extern bool sift_agg_join_fact_ok(PlannerInfo *root, RelOptInfo *fact);
/* The paths of the fact of a join: for each source of a plain table, the one plan over the partitions of a partitioned table */
extern void sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt);

/* The paths for a partitioned table: one Sift Aggregate over the live partitions, whose indexes all lay the statement out alike */
extern void sift_agg_partition_cost(const AggPlan *p, double groups, Cost *startup, Cost *total);
/* The price of a scan of every row of the plan's relation, or of all its partitions */
extern void sift_agg_plan_scan_price(const AggPlan *p, Cost *open, Cost *total);
/* the share of the granules a scan reads: those the key the parts are sorted by first keeps of a join of join_rows rows (spec.key_share), and those the scope route keeps */
extern double sift_agg_plan_read_share(const AggPlan *p, double join_rows);
/* the scan of the best K rows of a join of join_rows rows over the granules its keys and its scope route leave */
extern Cost sift_agg_plan_rows_scan_price(const AggPlan *p, double join_rows);
/* arm_note.c: EXPLAIN (SIFT) and sift.explain_why: what the path of the arm of cost scan over a join of join_rows rows was priced from (sift_agg_arm_cost_note) */
extern void sift_agg_arm_plan_note(const char *arm, const AggPlan *p, double scan, double groups, double join_rows);
extern void sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

#endif							/* SIFT_AGG_PLAN_INT_H */
