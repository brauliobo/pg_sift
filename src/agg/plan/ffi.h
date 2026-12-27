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
extern bool sift_cte_readers_raise_alike(Query *top, const Query *owner, const CommonTableExpr *cte,
										 struct HTAB *folded_cache, SiftCteReaders proof, int max_copies,
										 int *copies_out, const List *safe_queries, bool force_where_raises,
										 bool *serial_append_needed, bool *full_join_order_needed,
										 List **mat_barriers_out, List **fence_rtes_out,
										 List **deferred_fence_rtes_out);
extern void sift_agg_normalize_or_membership(Query *q);
extern void sift_agg_drop_unused_laterals(Query *q);
extern void sift_agg_plain_grouping_sets(Query *q);
extern bool sift_agg_prune_grouping_sets(Query *q);
extern bool sift_agg_one_table(const Query *s);
#define SIFT_LATERAL_UNION_MAX_ARMS		64
#define SIFT_LATERAL_UNION_MAX_DISTINCT	512
extern Node *sift_agg_short_mutator(Node *n, Node *(*fn) (Node *, void *), void *ctx, const PlannerInfo *root, int *in_short);
struct AggPlan;
struct SiftAggAggPrice;
typedef bool (*SiftAggCompileFn) (struct AggPlan *p, const void *stmt);
typedef void (*SiftAggAddFn) (struct AggPlan *p, const void *stmt);
extern bool sift_agg_compile_fact_source(struct AggPlan *p, GroupPathExtraData *extra, Relation rel);
extern AttrNumber sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno);
extern void sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt);
extern const struct SiftAggAggPrice *sift_agg_plan_bound_scan(struct AggPlan *p);
extern double sift_agg_plan_read_share(const struct AggPlan *p, double join_rows);
extern void sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);
struct AggPlan;
extern Expr *sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri);
extern Expr *sift_agg_plan_json_vars(struct AggPlan *p, const Expr *e, bool values);
extern bool sift_agg_json_cast_order_ok(struct AggPlan *p);
extern struct HTAB *sift_cte_folded_cache(void);
extern bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args);
extern PlannedStmt *sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS,
												   const Query *alt_snap,
												   MemoryContext cx,
												   MemoryContext caller,
												   const PlannedStmt *plain,
												   const PlannedStmt *rewritten,
												   bool (*runs_agg) (const PlannedStmt *));
typedef struct SiftFilterReg SiftFilterReg;
extern SiftFilterReg *sift_freg_create(MemoryContext cx);
extern int	sift_freg_add(SiftFilterReg *r, const void *canon, uint32 len);
extern char *sift_agg_index_advice(Relation base, const SiftAggSpec *spec);
struct SiftAggAggPrice;
extern double sift_agg_preagg_base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
											 const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern double sift_agg_preagg_choose(PlannerInfo *root, RelOptInfo *rel, Oid baserel,
									 SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit);
struct SiftAggRelSource;
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const struct SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);
struct AggPlan;
extern bool sift_agg_unnest_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
extern List *sift_agg_quals_in_order(PlannerInfo *root, List *infos);
extern bool sift_agg_unnest_test_ri(const struct AggPlan *p, const RestrictInfo *ri);
struct AggPlan;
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
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
extern bool sift_agg_join_for_clauses(PlannerInfo *root, Relids base, bool (*fn) (RestrictInfo *ri, void *arg), void *arg);
extern const OpExpr *sift_agg_join_key_op(const RestrictInfo *ri, bool *null_safe);
typedef struct SiftAggResolver
{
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
static inline CustomPath *
sift_agg_copy_custom_path(const CustomPath *cp)
{
	CustomPath *copy = makeNode(CustomPath);
	*copy = *cp;
	return copy;
}
extern const Var *sift_agg_plain_var(const Node *n);
extern Node *sift_agg_case_when(Node *cond, Node *e);
extern Query *sift_agg_make_query(List *rtable, List *perminfos, List *from, Node *quals, List *tlist);
extern Query *sift_agg_single_rel_query(RangeTblEntry *rte, List *perminfos, Node *quals, List *tlist);
extern SortGroupClause *sift_agg_sort_clause(Query *q, TargetEntry *tle);
extern SortGroupClause *sift_agg_add_sort_clause(TargetEntry *tle, List *tlist, bool need_lt);
extern bool sift_agg_collect_queries_walker(Node *n, List **out);
#define SIFT_U64_PTR(p) ((uint64) (uintptr_t) (p))
#define SIFT_OUT2(o, a, b) do { (o)[0] = (a); (o)[1] = (b); } while (0)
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
extern bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *cte, const CteRead *read, const CteWalk *w);
extern bool sift_cte_probe_once_open(void);
extern void sift_cte_probe_once_end(bool opened_before);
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
extern bool sift_agg_index_owned(const IndexOptInfo *ix);
extern bool sift_agg_compile_on(AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
extern bool sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
extern List *sift_agg_group_exprs_of(PlannerInfo *root);
extern void sift_agg_scan_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);
extern bool sift_agg_plan_table(AggPlan *p, Oid relid);
extern void sift_agg_plan_index(AggPlan *p, Relation irel);
extern SiftAggRel sift_agg_plan_rel(const AggPlan *p);
extern bool sift_agg_resolve_column(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out);
extern bool sift_agg_place_date_shift_key(AggPlan *p, Expr *out, const List *group_exprs,
										  bool (*has_var)(const AggPlan *, const Expr *),
										  void (*add_var)(AggPlan *, Expr *));
#endif	/* SIFT_AGG_PLAN_FFI_H */
