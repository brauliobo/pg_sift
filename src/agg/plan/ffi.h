#ifndef SIFT_AGG_PLAN_FFI_H
#define SIFT_AGG_PLAN_FFI_H

#include "postgres.h"
#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"
#include "nodes/bitmapset.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "core/ffi.h"
#include "core/compat.h"
#include "core/sift_rs_ffi.h"
#include "host_pg/ffi_pg.h"
#include "core/host.h"
#include "agg/vec.h"
#include "agg/join/ffi.h"
#include "agg/win/datebin.h"
#include "agg/filter/ffi.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "core/limits.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/pg_list.h"
#include "utils/hsearch.h"
#include "utils/selfuncs.h"
#include "agg/planning.h"
#include "col/ffi.h"
#include "core/store/ops.h"

typedef struct SiftJoinOrigins SiftJoinOrigins;

extern SiftJoinOrigins *sift_cte_mark_join_origins(Query *query);
extern void sift_cte_restore_join_origins(PlannedStmt *stmt, const SiftJoinOrigins *origins);

struct HTAB;

#define SIFT_CTE_READ_MAX_STEPS	4096

typedef enum SiftCteReaders
{
	SIFT_CTE_READERS_TAKE,
	SIFT_CTE_READERS_TAKE_OR_EVALUATE,
	SIFT_CTE_READERS_UNION,
	SIFT_CTE_READERS_DIMENSION
} SiftCteReaders;

/* top is the statement, owner holds cte, and max_copies caps the expanded reader count (0 omits the cap). On success copies_out receives the expanded count when capped.
 * True when the body raises nowhere but in its output columns (covered by readers) or WHERE (covered by an unconditional reader). */
extern bool sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte, struct HTAB *folded_cache, SiftCteReaders proof, int max_copies, int *copies_out, const List *safe_queries, bool force_where_raises, bool *serial_append_needed, bool *full_join_order_needed, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out);

/* in place, at every level: collapse contiguous runs of homogeneous same-key constant OR equalities into = ANY(...) (agg/plan/prednorm.c) */
extern void sift_agg_normalize_or_membership(Query *q);

/* in place, at every level of a SELECT: the LEFT JOIN LATERAL (.. LIMIT 1) that nothing reads is its left side */
extern void sift_agg_drop_unused_laterals(Query *q);

/* in place, at every level: GROUP BY GROUPING SETS of one non-empty set that no GROUPING() reads is that GROUP BY (agg/plan/gsets.c) */
extern void sift_agg_plain_grouping_sets(Query *q);
/* in place, across CTEs and subqueries: prune grouping sets whose omitted grouping key is strictly demanded non-NULL by every consumer (agg/plan/gsets.c) */
extern bool sift_agg_prune_grouping_sets(Query *q);

/* flat_rewrite.c, for agg/plan/invert.c: a query of one table whose rows only its WHERE and GROUP BY pick, whose WHERE cannot raise */
extern bool sift_agg_one_table(const Query *s);

#define SIFT_LATERAL_UNION_MAX_ARMS		64
#define SIFT_LATERAL_UNION_MAX_DISTINCT	512

/* walk n via expression_tree_mutator / fn while maintaining short-circuiting depth *in_short (skipping lateral_union arm-dispatch CASE) */
extern Node *sift_agg_short_mutator(Node *n, Node *(*fn) (Node *, void *), void *ctx, const PlannerInfo *root, int *in_short);

struct AggPlan;
struct SiftAggAggPrice;

/* What a planner does with a plan bound to one source of a fact: seeds the join of the statement in it and compiles the statement; for a partitioned fact it does so for a source of every partition */
typedef bool (*SiftAggCompileFn) (struct AggPlan *p, const void *stmt);
/* Adds the path of a plan that compiled: for a partitioned fact the one plan of all its partitions */
typedef void (*SiftAggAddFn) (struct AggPlan *p, const void *stmt);

extern bool sift_agg_compile_fact_source(struct AggPlan *p, GroupPathExtraData *extra, Relation rel);
extern AttrNumber sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);

/* The paths of the fact of a join: for each source of a plain table, the one plan over the partitions of a partitioned table */
extern void sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt);

/* the price of the scan of the index of the plan, bound once its pruning and route are fixed, which every arm of the candidate reads; NULL for a table or partitions */
extern const struct SiftAggAggPrice *sift_agg_plan_bound_scan(struct AggPlan *p);
/* the share of the granules a scan reads: those the key the parts are sorted by first keeps of a join of join_rows rows (spec.key_share), and those the scope route keeps */
extern double sift_agg_plan_read_share(const struct AggPlan *p, double join_rows);
extern void sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

struct AggPlan;

extern Expr *sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri);

/* JSON vars & tests */
extern Expr *sift_agg_plan_json_vars(struct AggPlan *p, const Expr *e, bool values);
/* agg/jsonb_order.c */
extern bool sift_agg_json_cast_order_ok(struct AggPlan *p);

extern struct HTAB *sift_cte_folded_cache(void);
extern bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args);

/*
 * When a multi-arm aggregate over a materialized key CTE was collapsed to a one-pass
 * Sift Aggregate alternative that lost to the original probe plan on estimated cost,
 * build and plan a Query that evaluates the key CTE once and routes at runtime based on
 * actual key cardinality vs expected probe cost. Returns NULL if adaptive routing does
 * not apply or does not retain a Sift Aggregate scan.
 */
extern PlannedStmt *sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS,
												   const Query *alt_snap,
												   MemoryContext cx,
												   MemoryContext caller,
												   const PlannedStmt *plain,
												   const PlannedStmt *rewritten,
												   bool (*runs_agg) (const PlannedStmt *));

typedef struct SiftFilterReg SiftFilterReg;

extern SiftFilterReg *sift_freg_create(MemoryContext cx);
/* The number of the clause whose canonical bytes are given (the same bytes: the same number), -1 when it would be the 65th distinct clause */
extern int	sift_freg_add(SiftFilterReg *r, const void *canon, uint32 len);

extern char *sift_agg_index_advice(Relation base, const SiftAggSpec *spec);

struct SiftAggAggPrice;

extern double sift_agg_preagg_base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
											 const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern double sift_agg_preagg_choose(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
									 SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit);

struct SiftAggRelSource;

/* the rows of the one table of the statement, all of them in the order of its ORDER BY, from the columns of its store: the input of a node above that reads every row (Sift Distinct On); NULL when the store cannot give them */
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const struct SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);

struct AggPlan;

extern bool sift_agg_unnest_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
/* the quals of a relation (RestrictInfo) as the executor of the statement runs them */
extern List *sift_agg_quals_in_order(PlannerInfo *root, List *infos);
extern bool sift_agg_unnest_test_ri(const struct AggPlan *p, const RestrictInfo *ri);

struct AggPlan;

/* The base relations of a join relation: its relids without the joins of the query */
extern Relids sift_agg_plan_base_relids(PlannerInfo *root, RelOptInfo *rel);

typedef struct SiftAggCompileSnap
{
	int			nderive;
	bool		derive_raises;
	int			nfcols;
	int			nfilters;
	int			nfreg;
	int			npgexpr;
	int			njmembers;
	int			njexpr;
	bool		jexpr_row;
	int			nrcol;
	SiftAggXElem elem;
	int			elem_nnames;
	int			nstreams;
	SiftAggXElem streams[SIFT_AGG_XSTREAMS - 1];
	int			stream_nnames[SIFT_AGG_XSTREAMS - 1];
	int			npay[SIFT_STAR_MAX_DIMS];
	int			jexpr_last_order;
	bool		jexpr_unordered;
	bool		heap_rows;
} SiftAggCompileSnap;

extern SiftAggCompileSnap sift_agg_compile_snap(const struct AggPlan *p);
/* the class equates expressions of the query: a sort key (GROUP BY, ORDER BY) is a class of its one expression, which joins nothing */
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
/* The pieces of the planner of a star join that the planner of the other joins (agg/join/ffi.h) reuses */
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
extern bool sift_agg_join_for_clauses(PlannerInfo *root, Relids base, bool (*fn) (RestrictInfo *ri, void *arg), void *arg);
extern const OpExpr *sift_agg_join_key_op(const RestrictInfo *ri, bool *null_safe);

typedef struct SiftAggResolver
{
	/* e is a column of the index the scan reads: its SiftAggCol (the planner's column_of) */
	bool		(*column) (void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out);
	void	   *ctx;
	bool		arith_ok;		/* the scan computes SVD_ARITH (the batches of an unnest do) */
	Index		elem_relid;		/* the relation of the elements of an unnest, whose columns an expression may read beside the table's (0: none) */
} SiftAggResolver;

#define SIFT_ARITH_MAX_TOKENS	32
#define SIFT_ARITH_MAX_STACK	8

extern const Expr *sift_agg_date_trunc_source(const Expr *expr, int64 *stride_us);

#define SIFT_LOCK_MAX_K	4096
/* the K of GROUP BY .. LIMIT K with no ORDER BY, HAVING or DISTINCT (0: the query is not one, or K is over SIFT_LOCK_MAX_K) */
extern uint32 sift_agg_limit_of(Query *q);

/* The derivations, the derived key and argument columns and the affine range of a spec as ints after those of sift_agg_spec_pack, and back from position at */
extern List *sift_agg_derive_pack(List *ints, const SiftAggSpec *s);
extern void sift_agg_derive_unpack(SiftAggSpec *s, const List *ints, int at);

static inline RangeTblRef *
sift_agg_rtr(Index rtindex)
{
	RangeTblRef *ref = makeNode(RangeTblRef);

	ref->rtindex = rtindex;
	return ref;
}

static inline TargetEntry *
sift_agg_tlist_add(List **tlist, Expr *expr, char *name, bool resjunk)
{
	TargetEntry *te = makeTargetEntry(expr, list_length(*tlist) + 1, name, resjunk);

	*tlist = lappend(*tlist, te);
	return te;
}

static inline List *
sift_agg_arg_list(Expr *expr)
{
	return list_make1(makeTargetEntry(expr, 1, NULL, false));
}

static inline CustomPath *
sift_agg_copy_custom_path(const CustomPath *cp)
{
	CustomPath *copy = makeNode(CustomPath);

	*copy = *cp;
	return copy;
}

/* The plain level-0 Var inside any RelabelType or empty-nulling PlaceHolderVar wrapper; NULL if not one */
extern const Var *sift_agg_plain_var(const Node *n);
/* CASE WHEN cond THEN e END (NULL else) */
extern Node *sift_agg_case_when(Node *cond, Node *e);

/* SELECT Query with QSRC_ORIGINAL, canSetTag = true, and MakeFromExpr(from, quals) */
extern Query *sift_agg_make_query(List *rtable, List *perminfos, List *from, Node *quals, List *tlist);
/* Single-RTE SELECT Query (rtindex = 1) */
extern Query *sift_agg_single_rel_query(RangeTblEntry *rte, List *perminfos, Node *quals, List *tlist);

/* SortGroupClause for tle using type cache (returns NULL when lt/eq operators are absent) */
extern SortGroupClause *sift_agg_sort_clause(Query *q, TargetEntry *tle);
/* SortGroupClause for tle using get_sort_group_operators and assignSortGroupRef against tlist */
extern SortGroupClause *sift_agg_add_sort_clause(TargetEntry *tle, List *tlist, bool need_lt);

extern bool sift_agg_collect_queries_walker(Node *n, List **out);

#define SIFT_U64_PTR(p) ((uint64) (uintptr_t) (p))
#define SIFT_OUT2(o, a, b) do { (o)[0] = (a); (o)[1] = (b); } while (0)
#define SIFT_OUT3(o, a, b, c) do { (o)[0] = (a); (o)[1] = (b); (o)[2] = (c); } while (0)
#define SIFT_OUT4(o, a, b, c, d) do { (o)[0] = (a); (o)[1] = (b); (o)[2] = (c); (o)[3] = (d); } while (0)

typedef struct CteKey
{
	const Query *owner;
	const CommonTableExpr *cte;
} CteKey;

typedef struct CteName
{
	const Query *owner;
	char		name[NAMEDATALEN];
} CteName;

typedef struct CteRead
{
	CteKey		key;
	bool		scannable;
	bool		mat_agg_producer;
	bool		inlined;
	int			copies;
	int			expanded_copies;
	HTAB	   *body_copy_index;
	List	   *body_copies;
	bool		raises_below;
	bool		raises;
	List	   *deps;
} CteRead;

typedef struct CteCopies
{
	CteRead	   *read;
	int			copies;
} CteCopies;

typedef struct RelRead
{
	Oid			oid;
	bool		scannable;
} RelRead;

typedef struct ScanMemo
{
	HTAB	   *ctes;
	HTAB	   *rels;
	HTAB	   *names;
	List	   *with_queries;
} ScanMemo;

typedef struct CteWalk
{
	Query	   *top;
	ScanMemo   *memo;
	MemoryContext proof_cx;
	HTAB	   *folded_cache;
	List	   *safe_queries;
	List	   *hoist_reads;
	List	   *keep_materialized;
	List	   *fence_rtes;
	List	   *deferred_fence_rtes;
	bool		scope_dimensions;
	bool		plain_dimension;
	bool		scope_only;
	int			found;
	int			scope_keys;
	int			hoisted;
	bool		serial_append_needed, full_join_order_needed, union_collapsed, union_exact_bounded, materialized_agg;
	bool		share_lateral, materialized_lateral, lateral_share_eligible;
	List	   *shared_lateral_names;
	const SiftJoinOrigins *join_origins;
	List	   *union_raising_rels;
} CteWalk;

typedef struct ScanWalk
{
	ScanMemo   *memo;
	CteWalk    *rewrite;
	void		(*mark_cte)(Query *q, CommonTableExpr *cte, CteRead *read, CteWalk *w);
	List	   *outer;
	bool		scannable;
	bool		mat_agg_producer;
	int			copies;
	CteRead    *body;
	bool		raises;
	List	   *deps;
	const List *hoist_quals;
	bool		skip_copies;
} ScanWalk;

typedef struct ScanDiscovery
{
	ScanMemo   *memo;
	bool		scannable;
	bool		has_cte;
} ScanDiscovery;

extern HTAB *sift_cte_scan_memo_table(const char *name, Size key, Size entry);
extern bool sift_cte_discover_scans(Node *n, ScanDiscovery *d);
extern bool sift_cte_reads_scannable_walker(Node *n, ScanWalk *w);
extern bool sift_cte_lateral_share_eligible(const CommonTableExpr *cte, const Query *owner, const Query *top,
											const CteRead *read);

/* Keep multi-table non-scope dimension CTEs materialized across lateral/unnest consumers. */
extern bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *cte, const CteRead *read, const CteWalk *w);

extern bool sift_cte_probe_once_open(void);
extern void sift_cte_probe_once_end(bool opened_before);

/* The leaves an unnest reads the arrays of a relation by: those of a sift_col index, or of the store of a sift_table whose format reads its elements (SiftJsonbOps.table_elems); schema NULL: none.
 * Attribute att (of the index or the table) is held by the leaves that name it among the nleaves[att] from first[att] (SiftStoreSchema); json[att]: it is a jsonb document */
typedef struct SiftAggLeaves
{
	const SiftColSchema *schema;
	const int  *first;
	const int  *nleaves;
	const bool *json;
} SiftAggLeaves;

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
	Node	   *pair_src[SIFT_AGG_RESID_COLS];	/* the Var or the expression of the fact table each column xseed->rcol[i] of the pairs is (agg/join/shape.h) */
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
	List	   *cuts;			/* the aggregates the statement reads only as slices, carrying their cut (agg/order/ffi.h) */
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

/* Compiles the keys, aggregates and quals of the statement against p->index; false when the index does not hold what they read */
extern bool sift_agg_compile_on(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);

extern bool sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
extern List *sift_agg_group_exprs_of(PlannerInfo *root);

extern void sift_agg_scan_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

/* The plan of a sift_table or of an open index */
extern bool sift_agg_plan_table(AggPlan *p, Oid relid);
extern void sift_agg_plan_index(AggPlan *p, Relation irel);

extern SiftAggRel sift_agg_plan_rel(const AggPlan *p);

extern bool sift_agg_resolve_column(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out);

/*
 * Place an injective date-shift GROUP BY key after the day reduction when safe.
 * Returns true if compiled via underlying DATE base (and optional VALUES shift Var).
 */
extern bool sift_agg_place_date_shift_key(AggPlan *p, Expr *out, const List *group_exprs,
										  bool (*has_var)(const AggPlan *, const Expr *),
										  void (*add_var)(AggPlan *, Expr *));

#endif	/* SIFT_AGG_PLAN_FFI_H */
