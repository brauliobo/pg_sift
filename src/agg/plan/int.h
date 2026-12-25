/*
 * agg/plan/int.h - core AggPlan state and single-relation scan/aggregate planning declarations for Sift Aggregate.
 * Sub-domains live in agg/plan/{ast,join,part,qual,rows,unnest}.h.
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
	RelOptInfo *pg_input;		/* join/unnest input rel for PostgreSQL fallback path (NULL: rel) */
	RelOptInfo *out;
	Path	   *numeric_fallback;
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
	bool		in_filter_case; /* compiling an unnest FILTER rewritten into CASE WHEN filter THEN expr ELSE NULL END (sift_agg_unnest_filter_as_case) */
	bool		pg_derive;		/* a key or argument that PostgreSQL's evaluator computes is not computed by the native derivations: the partitions of one table compile to one plan whichever kinds of relation they are */
	AggRefusal	why;			/* the first reason the compile gave up for, which sift_agg_compile_on names for the arm, and the expression of the statement it refused (NULL: no one) */
	Node	   *why_at;
	bool		batch_ok;		/* the quals no scan key says may be run over the batches of the scan (SiftAggSpec.vqual): the scan of one relation that no other operator reads the rows of, or the unnest of its array by a store that runs them (SiftJsonbOps.row_quals) */
	struct SiftAggExt *xseed;	/* the dimensions or the unnest the join of the statement makes of its relations (agg/ext.h); NULL for a scan of the fact relation alone */
	Node	   *pair_src[SIFT_AGG_RESID_COLS];	/* the Var or the expression of the fact table each column xseed->rcol[i] of the pairs is (agg/join/pairs.h) */
	List	   *dim_rels;		/* the RelOptInfo of each dimension, in the order of xseed->dim */
	Expr	   *dim_pexpr[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_PAY];	/* hoisted dimension-only payload expressions per dim */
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
	List	   *text_queries;	/* the arms of their search (SiftAggSpec.text_queries) */
	const RestrictInfo *sub_qual;	/* the EXISTS over the elements of an array that the scan joins the dimensions of its elements for and decides itself (agg/exists_plan.h): no clause of the table is compiled for it */
	List	   *key_quals;		/* the clauses that are scan keys of a key column of the index: an unnest tests its rows by them before it reads their elements (col/f2/agg/unnest/where.c) */
	List	   *batch_quals;	/* the clauses that are batch quals (SiftAggSpec.vqual) */
	List	   *tests;			/* the tests of the elements of an array (EXISTS, jsonpath) that the scan decides itself (agg/unnest/exists.h): no clause of the table is compiled for those of a WHERE, a FILTER reads their flags */
	const List *test_dims;		/* EXISTS with lookup dims beside an outer unnest (SiftAggExistsTestDim, agg/exists_plan.h) */
	const int  *elem_map;		/* the element column of the union of the tests' (SiftAggElemRte) that column i of the relation of the test being built is; NULL: its own */
	int			elem_stream;	/* the stream of the Ext (sift_agg_ext_stream) whose elements are the columns of elem_rel */
	bool		heap_rows;		/* the unnest of a sift_table reads every row again by its address: a qual or a test of the statement only the row itself decides (sift_agg_unnest_ready) */
	bool		unmatched_null;	/* the key being compiled reads a placeholder the outer join of a preserved dimension nulls (sift_agg_placeholder_key): a derivation, NULL in its unmatched rows */
	bool		derive_raises;	/* a pre-join derivation compiled so far may raise */
	bool		kexpr_raises;	/* a probe key or series bound expression in xseed->kexpr may raise */
	int			jexpr_order;	/* current evaluation position in (targetList, having) while compiling keys/aggs; 0 when unknown */
	int			jexpr_last_order;	/* jexpr_order of the last raising jexpr added */
	bool		jexpr_unordered;	/* a raising jexpr was added out of PostgreSQL's (targetList, having) order */
	bool		ext_on_keeps_fact;	/* a fact-preserving join has an ON filter on pairs (expand_on interleaves matched and unmatched pairs of a fact row) */
	bool		ext_no_fanout;		/* every joined dim in xseed is proven to match at most one row per probe */
	bool		rows_from_store;	/* the columns a row Top-N gives are those its scan decodes, which it carries beside the sort columns: no heap row is fetched (sift_agg_rows_store_path) */
	List	   *cuts;			/* the aggregates the statement reads only as slices, carrying their cut (agg/order/cut.h) */
	double		lift_rows;		/* the rows a join of lookups PostgreSQL only guesses passes (sift_agg_lookups_guess), whose groups the path reports to the plan above; 0: its own count */
	const char *route_why;		/* EXPLAIN (SIFT): why the scope route the join names was not taken (NULL: none refused) */
	bool		no_rewrite;		/* skip target/HAVING rewrites so outputs stay as written for Gather/hybrid */
	bool		par_only;		/* only add the parallel Gather path (serial path already added) */
	int			dead_dim_idx;	/* index of deferred list_lookup dim (-1: none) */
	Cost		dead_dim_startup;
	Cost		dead_dim_total;
	const struct SiftAggAggPrice *scan;	/* the price of the scan of its index, bound once its pruning and route are fixed (sift_agg_plan_bound_scan); NULL until then */
} AggPlan;

/* An index of format major 2 with no expression; usable also has no predicate (a partial index serves a statement that implies it, which only plan.c judges) */
extern bool sift_agg_index_owned(const IndexOptInfo *ix);
extern bool sift_agg_index_usable(const IndexOptInfo *ix);
extern Path *sift_agg_postgres_join_path(AggPlan *p);
/* The copies of the unordered serial group paths of out that leave their groups sorted for the window, the DISTINCT or the ORDER BY of the statement (agg/plan/order.c) */
extern void sift_agg_order_paths(PlannerInfo *root, RelOptInfo *out);
/* The push path of a join in the orders the statement and the GroupAggregate of its own plan sort the groups by */
extern void sift_agg_order_push_paths(PlannerInfo *root, RelOptInfo *out, const CustomPath *cp);
/* Adds the distinct-aggregate per-group sort cost to PostgreSQL's own AggPaths on the grouping relation */
extern void sift_agg_price_distinct_sorts(PlannerInfo *root, RelOptInfo *out);

/* Compiles the keys, aggregates and quals of the statement against p->index; false when the index does not hold what they read */
extern bool sift_agg_compile_on(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
/*
 * Whether a plan that read members (p->members) is compiled again without them: the format reads the member of a row its leaves cannot hold from the document (no SiftJsonbOps.exact_values), and
 * the plan failed with members or integer casts of keys, or a member read may raise before a batch qual, a FILTER, a join or a text bridge can exclude its row
 */
/* The group path of the statement over one source: compiled with the members of a map as columns of the scan, and again without them when the plan drops rows after the source (plan_hybrid.c) */
extern void sift_agg_source_group_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, const struct SiftAggRelSource *s, GroupPathExtraData *extra, List *group_exprs);
extern bool sift_agg_compile_head(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
extern bool sift_agg_outputs_as_written(const AggPlan *p, const Node *having);
extern SiftAggExt *sift_agg_spec_ext(AggPlan *p);

/* plan_hybrid.c */
extern bool sift_agg_score_col(AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_reads_other_score(PlannerInfo *root, Index relid);
extern bool sift_agg_text_qual(AggPlan *p, RestrictInfo *ri);
extern bool sift_agg_compile_text(AggPlan *p);
extern bool sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
extern List *sift_agg_group_exprs_of(PlannerInfo *root);

static inline List *
sift_agg_having(const GroupPathExtraData *extra)
{
	return extra != NULL ? (List *) extra->havingQual : NIL;
}

extern void sift_agg_scan_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);
extern void sift_agg_distinct_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
extern void sift_agg_add_group_path(AggPlan *p, RelOptInfo *output_rel, List *group_exprs, List *having);

/* The plan of a sift_table or of an open index */
extern bool sift_agg_plan_table(AggPlan *p, Oid relid);
extern void sift_agg_plan_index(AggPlan *p, Relation irel);

/* The relation of the plan as the scan reads it, and the operator family of an attribute of the host */
extern Bitmapset *sift_agg_plan_rows_notnull(const AggPlan *p);
extern SiftAggRel sift_agg_plan_rel(const AggPlan *p);
extern Oid sift_agg_plan_opfamily(const AggPlan *p, int att);
extern void sift_agg_single_refused(AggPlan *p);

extern bool sift_agg_float_factor_sum(const Aggref *a);
extern bool sift_agg_agg_kind_with_constant(const Aggref *a, SiftAggCall *g);
extern bool sift_agg_compile_agg_native(AggPlan *p, Aggref *a);

/* plan/cols.c */
extern bool sift_agg_plan_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_plan_expr_column(AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_kind_takes_col(const SiftAggCall *a, bool check_path_avg);
extern bool sift_agg_read_numeric_path(AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_read_of(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_derived_col(AggPlan *p, Expr *e, bool key, SiftAggCol *col);
extern bool sift_agg_piped_keeps_fact(const AggPlan *p);
extern bool sift_agg_gen_raises(const List *aggs);
extern bool sift_agg_resolve_column(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_plan_read_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_pg_derived_col(AggPlan *p, Expr *e, bool key, SiftAggCol *col);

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

extern bool sift_agg_plan_query_ok(PlannerInfo *root, RelOptInfo *output_rel);
extern bool sift_agg_plan_fact_ok(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_mapped_distinct_cells(const AggPlan *p);
extern void sift_agg_plan_scan_cost(AggPlan *p, double groups, Cost *startup, Cost *total);

#endif							/* SIFT_AGG_PLAN_INT_H */
