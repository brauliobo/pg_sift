#ifndef SIFT_AGG_EXPR_PG_H
#define SIFT_AGG_EXPR_PG_H
extern void (*const sift_vtbl_agg_exec_host[])(void);
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
#include "postgres.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "core/host.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "agg/vec.h"
#include "access/parallel.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "agg/engine.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "agg/ext.h"
#include "core/store/ops.h"
extern PGDLLIMPORT const CustomPathMethods sift_agg_batch_agg_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_batch_agg_plan_methods;
#define sift_agg_batch_agg_paths ((void (*)(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra)) sift_vtbl_agg_plan_host_pg[26])
extern PGDLLIMPORT const CustomScanMethods sift_agg_join_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_agg_asof_plan_methods;
extern bool sift_agg_join_path_info(const CustomPath *cp, JoinType *jointype, List **restrictlist);
typedef enum SiftAsofDir
{
	SIFT_ASOF_BACKWARD			/* r.ts <= l.ts ORDER BY r.ts DESC LIMIT 1; 1 = forward */
} SiftAsofDir;
typedef struct SiftAsofSpec
{
	SiftAsofDir dir;
	bool		strict;			/* r.ts < l.ts, or r.ts > l.ts */
} SiftAsofSpec;
typedef struct SiftAsofBatch
{
	uint32		n;
	const int64 *key;
	const int64 *ts;
	const uint64 *key_valid;
	const uint64 *ts_valid;
	const uint64 *tag;			/* the caller's identifier of the dim row */
} SiftAsofBatch;
typedef bool (*SiftAsofNext) (void *ctx, SiftAsofBatch *out);
typedef void (*SiftAsofRetain) (void *ctx, uint64 tag);
typedef struct SiftAsofHit
{
	bool		found;
	uint64		tag;
	int64		ts;
} SiftAsofHit;
typedef struct SiftAsofStream SiftAsofStream;
extern SiftAsofStream *sift_asof_open(MemoryContext cx, SiftAsofSpec spec, SiftAsofNext next, SiftAsofRetain retain, void *ctx);
extern SiftAsofHit sift_asof_probe(SiftAsofStream *s, int64 key, bool key_null, int64 ts, bool ts_null);
typedef struct SiftGraceStats
{
	uint64		build_rows;
	uint64		probe_rows;
	uint64		spilled_bytes;	/* written to temporary files, both sides */
	uint32		partitions;		/* of the first split */
	uint32		max_level;		/* 0: no spill, 1: one split, more: a partition split again */
	uint32		chunk_passes;	/* scans of a probe file for a chunk of an unsplittable partition */
	uint64		peak_bytes;
} SiftGraceStats;
typedef struct SiftJoinPair
{
	const uint8 *probe;
	uint32		plen;
	const uint8 *build;
	uint32		blen;
} SiftJoinPair;
typedef bool (*SiftJoinMatchFn) (void *ctx, const SiftJoinPair *pair);
#define SIFT_PIPE_MAX_COLS	64
typedef struct SiftPipeBatch
{
	int			ncols;
	uint16		nrows;			/* valid rows in [0, SIFT_VEC_LEN] */
	SiftVec		col[SIFT_PIPE_MAX_COLS];
	void	   *data[SIFT_PIPE_MAX_COLS];
	uint64	   *valid;			/* [ncols * SIFT_VEC_WORDS] */
	Oid			typid[SIFT_PIPE_MAX_COLS];
	int16		typlen[SIFT_PIPE_MAX_COLS];
	bool		typbyval[SIFT_PIPE_MAX_COLS];
	SiftBatchSel *sel;			/* 64-byte aligned via MemoryContextAllocAligned so SiftPipeBatch stays MAXALIGN-safe */
	TupleDesc	desc;
	MemoryContext batch_cx;		/* reset per batch; holds detoasted strings/datums */
} SiftPipeBatch;
_Static_assert(_Alignof(SiftPipeBatch) <= MAXIMUM_ALIGNOF, "SiftPipeBatch must fit in MAXALIGN storage (e.g. CustomScanState newNode)");
typedef bool (*SiftBatchNextFn) (void *ctx, SiftPipeBatch *out);
typedef void (*SiftBatchResetFn) (void *ctx);
extern void sift_batch_register(EState *estate, PlanState *ps, const char *kind, SiftBatchNextFn next, SiftBatchResetFn reset, void *ctx);
extern void sift_pipe_batch_append_slot(SiftPipeBatch *b, TupleTableSlot *slot);
#define SIFT_JPAR_MAGIC		0x534A5032U
typedef struct SiftJoinParDsm
{
	uint32		magic;
	Barrier		build_barrier;
	pg_atomic_uint32 build_claimed;
	pg_atomic_uint32 shared_ready;
	pg_atomic_uint32 error_flag;
	pg_atomic_uint64 build_rows;
	pg_atomic_uint64 probe_rows;
	pg_atomic_uint64 spilled_bytes;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint32 partitions;
	pg_atomic_uint32 participants;
	pg_atomic_uint32 workers;
	uint32		nparticipants;
	uint64		buf_cap;
	uint64		buf_used;
	uint64		rec_count;
} SiftJoinParDsm;
typedef void (*SiftJparBuildFn) (void *arg, bool to_dsm, bool *dsm_ok);
extern PGDLLIMPORT const CustomScanMethods sift_agg_push_plan_methods;
extern const CustomPathMethods *sift_agg_push_methods(void);
typedef struct SiftAggFound SiftAggFound;
typedef struct SiftAggFoundStats
{
	uint32		proofs;
	uint64		keys;
	uint64		probes;
	const char *why;
} SiftAggFoundStats;
typedef struct SiftAggFoundFact
{
	const SiftStoreOps *ops;
	Relation	heap;
	Relation	index;
	Snapshot	snap;
} SiftAggFoundFact;
extern SiftAggCol sift_agg_found_col(const SiftAggFound *f);
extern void sift_agg_found_explain(const SiftAggFoundStats *s, ExplainState *es);
extern void sift_agg_lookup_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);
#ifdef SIFT_TESTING
#define sift_agg_join_test_try_fact_calls ((int64 (*)(bool reset)) sift_vtbl_runtime_host_pg[7])
#endif
extern void sift_agg_lookup_mark(const SiftStarDim *d, const uint32 *dim_row, uint32 n);
extern uint32 sift_agg_lookup_unmatched(const SiftStarDim *d, uint32 *next, uint32 *dim_row, uint32 cap);
typedef struct SiftAggResid SiftAggResid;
extern SiftAggResid *sift_agg_resid_new(MemoryContext cx, const SiftAggExt *x);
extern void sift_agg_resid_free(SiftAggResid *r);
extern bool sift_agg_resid_has(const SiftAggResid *r, int dim);
extern void sift_agg_resid_filter(SiftAggResid *r, int dim, const SiftVec *const *cols, SiftBatchSel *bs);
typedef struct SiftLookupReads
{
	double		read;			/* rows the scans read */
	double		loaded;			/* rows they passed on */
	double		index_scans;
	double		probes;
} SiftLookupReads;
extern bool sift_lookup_reads(PlanState *ps, SiftLookupReads *r);
#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"
#include "nodes/bitmapset.h"
#include "nodes/primnodes.h"
#include "core/ffi.h"
#include "core/compat.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "core/limits.h"
#include "nodes/makefuncs.h"
#include "nodes/pg_list.h"
#include "utils/hsearch.h"
#include "utils/selfuncs.h"
#include "agg/planning.h"
#include "col/ffi.h"
typedef struct SiftJoinOrigins SiftJoinOrigins;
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
#define sift_agg_normalize_or_membership ((void (*)(Query *q)) sift_vtbl_agg_plan_host_pg[176])
#define sift_agg_one_table ((bool (*)(const Query *s)) sift_vtbl_agg_plan_host_pg[181])
#define SIFT_LATERAL_UNION_MAX_ARMS		64
#define SIFT_LATERAL_UNION_MAX_DISTINCT	512
#define sift_agg_short_mutator ((Node *(*)(Node *n, Node *(*fn) (Node *, void *), void *ctx, const PlannerInfo *root, int *in_short)) sift_vtbl_agg_plan_host_pg[266])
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
#define sift_agg_json_cast_order_ok ((bool (*)(struct AggPlan *p)) sift_vtbl_agg_plan_host_pg[145])
extern struct HTAB *sift_cte_folded_cache(void);
#define sift_cte_float_agg_ok ((bool (*)(const Aggref *a, Query *q, bool quiet_args)) sift_vtbl_agg_plan_host_pg[334])
extern PlannedStmt *sift_agg_try_adaptive_key_plan(SIFT_PLANNER_PARAMS, const Query *alt_snap, MemoryContext cx, MemoryContext caller, const PlannedStmt *plain, const PlannedStmt *rewritten, bool (*runs_agg) (const PlannedStmt *));
typedef struct SiftFilterReg SiftFilterReg;
extern SiftFilterReg *sift_freg_create(MemoryContext cx);
extern int	sift_freg_add(SiftFilterReg *r, const void *canon, uint32 len);
extern char *sift_agg_index_advice(Relation base, const SiftAggSpec *spec);
struct SiftAggAggPrice;
extern double sift_agg_preagg_base_scan_rows(PlannerInfo *root, RelOptInfo *rel, Oid baserel, const SiftAggSpec *spec, const struct SiftAggAggPrice *scan);
extern double sift_agg_preagg_choose(PlannerInfo *root, RelOptInfo *rel, Oid baserel, SiftAggSpec *spec, double groups, double rows, Cost normal, Cost emit);
struct SiftAggRelSource;
extern Path *sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel);
extern void sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const struct SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total);
extern double sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks);
struct AggPlan;
#define sift_agg_unnest_column ((bool (*)(struct AggPlan *p, const Expr *e, SiftAggCol *out)) sift_vtbl_agg_plan_host_pg[302])
#define sift_agg_quals_in_order ((List *(*)(PlannerInfo *root, List *infos)) sift_vtbl_agg_plan_host_pg[218])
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
#define sift_agg_compile_snap ((SiftAggCompileSnap (*)(const struct AggPlan *p)) sift_vtbl_agg_plan_host_pg[58])
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
#define sift_agg_join_for_clauses ((bool (*)(PlannerInfo *root, Relids base, bool (*fn) (RestrictInfo *ri, void *arg), void *arg)) sift_vtbl_runtime_host_pg[4])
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
#define sift_agg_limit_of ((uint32 (*)(Query *q)) sift_vtbl_agg_plan_host_pg[164])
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
#define sift_agg_case_when ((Node * (*)(Node *cond, Node *e)) sift_vtbl_agg_plan_host_pg[47])
extern Query *sift_agg_make_query(List *rtable, List *perminfos, List *from, Node *quals, List *tlist);
extern Query *sift_agg_single_rel_query(RangeTblEntry *rte, List *perminfos, Node *quals, List *tlist);
extern SortGroupClause *sift_agg_sort_clause(Query *q, TargetEntry *tle);
extern SortGroupClause *sift_agg_add_sort_clause(TargetEntry *tle, List *tlist, bool need_lt);
#define sift_agg_collect_queries_walker ((bool (*)(Node *n, List **out)) sift_vtbl_agg_plan_host_pg[54])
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
extern bool sift_cte_lateral_share_eligible(const CommonTableExpr *cte, const Query *owner, const Query *top, const CteRead *read);
extern bool sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *cte, const CteRead *read, const CteWalk *w);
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
#define sift_agg_resolve_column ((bool (*)(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out)) sift_vtbl_agg_plan_host_pg[231])
extern bool sift_agg_place_date_shift_key(AggPlan *p, Expr *out, const List *group_exprs, bool (*has_var)(const AggPlan *, const Expr *), void (*add_var)(AggPlan *, Expr *));
#define SIFT_AGG_BQ_RELID	1
typedef struct SiftAggBq SiftAggBq;
struct SiftAggExec;
extern bool sift_agg_bq_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern int	sift_agg_bq_plan_stage(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern int	sift_agg_bq_clause_stage(const SiftAggInput *in, const Expr *clause);
extern bool sift_agg_bq_vx_stable(const SiftAggInput *in, const List *quals);
extern int64 sift_agg_bq_step(const Expr *clause);
extern bool sift_agg_bq_runs_pg(const SiftAggInput *in, const Expr *clause);
typedef const SiftVec *(*SiftAggBqCol) (void *arg, const SiftAggInCol *col);
extern SiftAggBq *sift_agg_bq_open(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered);
extern List *sift_agg_bq_uncast(const List *quals);
extern SiftAggBq *sift_agg_bq_open_uncast(MemoryContext cx, const List *quals, const SiftAggInput *in, SiftAggBqCol col, void *arg, const struct SiftAggExec *exec, bool ordered);
extern void sift_agg_bq_filter(SiftAggBq *bq, SiftBatchSel *bs);
extern void sift_agg_bq_limit_text_pruning(SiftAggBq *bq, int safe_prefix, int nquals);
typedef struct SiftAggStep
{
	int64		us;
	ZoneOff    *zone;
} SiftAggStep;
extern int64 sift_agg_calendar_step(const Node *e, Index relid, const Var **col, bool *local);
extern void sift_agg_step_runs(const SiftAggStep *st, const SiftVec *v, const SiftBatchSel *bs, SiftBatchSel *heads, uint16 *head_of);
#define sift_agg_resolve_tz ((pg_tz * (*)(const char *name)) sift_vtbl_agg_plan_host_pg[232])
extern const char *sift_agg_step_text(int64 us);
extern SiftStrView sift_vx_strview(const uint8 *p, uint32 len);
typedef struct SiftVxOut
{
	SiftVec		vec;
	void	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];	/* a numeric's NaN rows (vec.nan points here when there are any) */
} SiftVxOut;
extern void sift_vx_out_init(SiftVxOut *o, MemoryContext cx);
#define sift_vx_derive ((void (*)(const SiftAggDerive *d, const SiftVec *src, SiftVec *const *cond, const SiftBatchSel *bs, SiftVxOut *out)) sift_vtbl_agg_exec_host[29])
#define sift_vx_affine_check_range ((bool (*)(const SiftVec *key, const SiftBatchSel *bs, int64 lo, int64 hi)) sift_vtbl_agg_exec_host[28])
static inline void
sift_vx_affine_check(const SiftAggSpec *spec, const SiftVec *key, const SiftBatchSel *bs)
{
	if (!sift_vx_affine_check_range(key, bs, spec->aff_lo, spec->aff_hi))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg(spec->aff_type == INT8OID ? "bigint out of range" : "integer out of range")));
}
#define SIFT_VN_MAX_FACTORS	3
#define sift_vn_prefix_of ((bool (*)(const SiftAggDerive *a, const SiftAggDerive *b)) sift_vtbl_agg_plan_host_pg[445])
extern Node *sift_vn_rewrite_aggs_opts(Node *expr, bool rewrite);
#define SIFT_AGG_PGX_RELID		1
typedef struct SiftValSlot
{
	uint64		hash;			/* 0 means empty slot; computed hashes forced nonzero via | 1 */
	int64		ikey;			/* DATE / INT2 / INT4 / INT8 key */
	const char *sptr;			/* TEXT / VARCHAR / BPCHAR key bytes in cache_cx */
	uint32		slen;
	bool		isnull;			/* result is NULL */
	Datum		val;			/* result Datum (if !eval_byval, datumCopy'd in cache_cx) */
} SiftValSlot;
typedef struct SiftValCache
{
	MemoryContext cache_cx;		/* child AllocSet via sift_mem_allocset_create(cx, "sift expr cache") */
	SiftValSlot *slots;
	uint32		cap;			/* power of two: 64 .. 8192 */
	uint32		n_entries;
	size_t		mem_bytes;
	uint32		probes;
	uint32		hits;
	bool		is_text;
	bool		null_valid;
	bool		null_isnull;
	Datum		null_val;
	bool		frozen;			/* cap or byte budget reached: still read hits, stop inserting */
	bool		disabled;		/* <10% hit rate after 4096 probes: free on next batch & bypass */
} SiftValCache;
typedef struct SiftAggPgIn
{
	Oid			typid;
	int			scale;
} SiftAggPgIn;
typedef struct SiftCoalesceArg
{
	bool		is_const;
	bool		constisnull;
	int			in_idx;
	Datum		constval;
} SiftCoalesceArg;
typedef struct SiftCoalescePlan
{
	bool		active;
	bool		all_simple;
	int			nargs;
	SiftCoalesceArg arg[SIFT_AGG_MAX_COLS];
} SiftCoalescePlan;
typedef struct SiftAggPgExpr
{
	MemoryContext cx;
	MemoryContext result_cx;
	Oid			restype;		/* the base type of the result of a derivation (sift_agg_pgexpr_bind) */
	Oid			res_of;			/* the restype the next three were resolved for, the first time a derivation ran (the length of a type no native vector holds) */
	bool		res_native;
	int16		eval_typlen;
	bool		eval_byval;
	int16		res_typlen;
	bool		res_typbyval;
	ExprState  *state;
	ExprContext *econtext;
	TupleTableSlot *slot;
	int			nin;
	SiftAggPgIn	in[SIFT_AGG_MAX_COLS];
	SiftAggStep	step;			/* an expression of the calendar step of its one timestamp input (agg/qual/bqual.h): evaluated for the first row of each run of one step */
	SiftValCache *val_cache;	/* memoization cache for pure or hashed-subplan 1-input scalar/text expressions */
	SiftCoalescePlan coal;
	Datum		vals[SIFT_VEC_LEN];
	bool		isnull[SIFT_VEC_LEN];
} SiftAggPgExpr;
struct SiftAggDerived
{
	const SiftAggDerive *d;
	const SiftVec *src;
	SiftVec    *cond[SIFT_AGG_MAX_CASE];
	const SiftAggDerived *prefix;	/* SVD_NUM_EXPR: the derivation of the first factors of this one, whose vector it multiplies */
	SiftAggPgExpr *pg;			/* SVD_PG_EXPR: the evaluator, and the vectors of the columns it reads */
	const SiftVec *pgin[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
};
extern bool sift_agg_pgexpr_plan_ok(PlannerInfo *root, const Expr *e);
extern bool sift_agg_pgexpr_exec(const Node *e);
extern SiftAggPgExpr *sift_agg_pgexpr_open(MemoryContext cx, PlanState *ps, Expr *e, int nin, const SiftAggPgIn *in);
extern void sift_agg_pgexpr_reset_cache(SiftAggPgExpr *x);
extern void sift_agg_pgexpr_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs);
extern void sift_agg_pgexpr_eval_one(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r);
extern void sift_agg_pgexpr_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out);
extern SiftAggPgExpr *sift_agg_pgexpr_bind(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, SiftAggBqCol col, void *arg, const SiftVec **in);
typedef struct SiftAggPgItem
{
	Expr	   *expr;
	Oid			restype;
	int			nin;
	SiftAggCol	col[SIFT_AGG_MAX_COLS];
} SiftAggPgItem;
extern SiftAggPgExpr *sift_agg_pgexpr_of(MemoryContext cx, const SiftAggSpec *s, const SiftAggDerive *d, const SiftAggPgItem *it, const SiftAggPgIn *pin);
extern bool sift_agg_pgexpr_sourceless(const SiftAggSpec *s, const SiftAggDerive *d);
extern void sift_agg_pgexpr_item(const SiftAggSpec *s, const SiftAggDerive *d, SiftAggPgItem *out);
extern SiftVecType sift_agg_derive_vec_type(const SiftAggSpec *s, const SiftAggDerive *d);
extern void sift_agg_pgexpr_item_at(const SiftAggSpec *s, int at, SiftAggPgItem *out);
extern bool sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars);
extern Expr *sift_agg_pgexpr_renumber(const Expr *e, Index relid, Index elem_relid, const List *vars);
#include "utils/memutils.h"
#include "col/col.h"
#pragma GCC visibility push(hidden)
extern void vx_ext_num_arith(MemoryContext bcx, SiftVec *d, uint64 *buf, const SiftVec *a, const SiftVec *b, SiftVecOpCode code, const uint64 *chk, uint16 n, Fail *f);
extern void vx_ext_cast_to_datum(MemoryContext bcx, SiftVec *d, const SiftVec *a, SiftVecType from, int scale_from, const uint64 *chk, uint16 n);
extern void vx_ext_cmp_str(const SiftVec *a, const SiftVec *b, const SiftStrView *bc, bool bk, SiftCmpOp cmp, Oid collid, const uint64 *act, uint16 n, uint64 *true_out);
extern void vx_ext_cmp_numeric(const SiftVec *a, const SiftVec *b, SiftCmpOp cmp, const uint64 *act, uint16 n, uint64 *true_out);
#define vx_ext_op_run ((void (*)(MemoryContext bcx, SiftVec *regs, bool *own, uint64 (*valid)[SIFT_VEC_WORDS], uint8 *bufs, uint8 *scratch, size_t reg_bytes, const SiftVecOp *op, const uint64 *act, uint16 n, uint64 *m_v, uint64 *m_k, Fail *f)) sift_vtbl_agg_plan_host_pg[451])
#pragma GCC visibility pop
#include "access/skey.h"
#include "utils/rel.h"
#include "nodes/params.h"
extern int	sift_agg_calendar_grains(const Node *e, Index relid);
extern int	sift_agg_qual_private_strategy(Oid opno, Oid opfamily);
extern void sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt);
extern void sift_agg_json_append_scankeys(List *jsonqual, Oid reloid, bool is_table, ScanKey keys, int *nkeys);
#define JQ_LENGTH	3
struct SiftAggSpec;
extern bool sift_agg_expr_has_jsonb(Node *n);
extern bool sift_agg_qual_specialize_optional(struct SiftAggSpec *spec, Relation index, bool allow_ext_where);
extern bool sift_agg_qual_plan_optional(const struct SiftAggSpec *spec, Relation index, List **indexqual_out, List **vqual_out, int *prune_n_out);
typedef struct SiftTimeBound
{
	int			attno;			/* attribute number of Var (on SIFT_AGG_BQ_RELID) */
	Oid			vartype;		/* DATEOID, TIMESTAMPOID, or TIMESTAMPTZOID */
	bool		empty;			/* true: unsatisfiable (0 matching rows) */
	bool		has_lo;			/* true: col >= lo (inclusive) */
	bool		has_hi;			/* true: col < hi (exclusive) */
	int64		lo;				/* inclusive lower bound in column's int64 representation */
	int64		hi;				/* exclusive upper bound in column's int64 representation */
	bool		exact;			/* true: exact equivalence on non-raising domain */
	bool		tz_dependent;	/* true: depends on session_timezone */
	bool		may_raise;		/* true: requires domain proof [safe_lo, safe_hi] before pruning/preagg */
	bool		safe_allow_inf; /* true: +/-infinity does not raise */
	int64		safe_lo;		/* minimum finite column value that cannot raise */
	int64		safe_hi;		/* maximum finite column value that cannot raise */
} SiftTimeBound;
extern bool sift_agg_time_bound_of(const Node *clause, Index relid, ParamListInfo params, SiftTimeBound *out);
extern bool sift_agg_pgqual_plan_ok(PlannerInfo *root, const SiftAggInput *in, const Expr *clause);
extern SiftAggPgExpr *sift_agg_pgqual_prepare(MemoryContext cx, PlanState *ps, const List *quals, bool ordered);
#include "fmgr.h"
#include "utils/jsonb.h"
#include "core/cpu.h"
#include "datatype/timestamp.h"
#define SIFT_AGG_ELEM_VATT	(1 << 13)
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
extern bool sift_agg_unnest_exists_rte(const RangeTblEntry *rte, const SubPlan *sp, SiftAggElemRte *out);
extern bool sift_agg_unnest_array_ok(PlannerInfo *root, const RelOptInfo *fact, const Expr *e);
extern SiftAggCol sift_agg_elem_vatt_col(int attno, Oid typid);
extern int	sift_agg_unnest_group_of(const SiftAggLeaves *r, int att, const char *key);
#define sift_agg_elem_col_vec ((SiftVec (*)(const SiftAggXElem *e, int c, SiftVecType type, const void *data, const uint64 *valid, uint32 n, MemoryContext cx)) sift_vtbl_agg_plan_host_pg[70])
extern void sift_agg_unnest_array_rte(const Expr *array, SiftAggElemRte *out);
extern bool sift_agg_json_text_unambiguous(const char *s);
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
#define sift_agg_recfn_new ((SiftAggRecFn *(*)(MemoryContext cx, const SiftAggXElem *e, const List *names)) sift_vtbl_agg_plan_host_pg[225])
#define sift_agg_recfn_call ((uint32 (*)(SiftAggRecFn *f, Datum doc, MemoryContext cx, SiftVec *ev, ErrorData **err)) sift_vtbl_agg_plan_host_pg[223])
#define sift_agg_recfn_open ((void (*)(SiftAggRecFn *f, Datum doc, MemoryContext cx, ErrorData **err)) sift_vtbl_agg_plan_host_pg[227])
#define sift_agg_recfn_next ((uint32 (*)(SiftAggRecFn *f, MemoryContext cx, SiftVec *ev, uint32 max)) sift_vtbl_agg_plan_host_pg[226])
#define sift_agg_recfn_values ((void (*)(SiftAggRecFn *f, const uint64 *keep, MemoryContext cx, SiftVec *ev, uint32 n, ErrorData **late)) sift_vtbl_agg_plan_host_pg[228])
#define sift_agg_recfn_free ((void (*)(SiftAggRecFn *f)) sift_vtbl_agg_plan_host_pg[224])
#define sift_agg_exists_has_subplan_param ((bool (*)(const Node *n, const SubPlan *sp)) sift_vtbl_agg_plan_host_pg[78])
#define sift_agg_unnest_path_bounds ((List *(*)(const SiftAggExt *x)) sift_vtbl_agg_plan_host_pg[304])
struct SiftUnnestIn;
struct SiftAggStarRun;
struct SiftPred;
typedef struct SiftAggElemEval SiftAggElemEval;
extern SiftAggElemEval *sift_agg_elem_eval_open(MemoryContext cx, const List *quals);
#define sift_agg_elem_eval_where_mask ((bool (*)(const SiftAggElemEval *ee, int col, bool (*pred_mask) (const struct SiftPred *p, const void *ctx, uint8 *mask_out), const void *ctx, uint8 *mask_out)) sift_vtbl_agg_plan_host_pg[74])
extern bool sift_agg_elem_eval_where_eq_str(const SiftAggElemEval *ee, int col, const char **val_out, uint32 *len_out);
extern void sift_agg_elem_eval(SiftAggElemEval *ee, const SiftVec *ev, uint32 lo, uint32 hi, const struct SiftUnnestIn *rows, uint64 *keep);
typedef struct SiftAggRowTests SiftAggRowTests;
extern SiftAggRowTests *sift_agg_row_tests_open_exec(MemoryContext cx, const SiftAggSpec *spec);
typedef int (*SiftAggTestColumnSlot) (void *arg, const SiftAggCol *col);
extern void sift_agg_row_tests_bind_dims(SiftAggRowTests *t, const struct SiftAggStarRun *star, SiftAggTestColumnSlot slot, void *arg);
typedef struct SiftAggStreamIn
{
	const SiftArrayLayout *lay;
	const uint64 *doc_valid;
	const SiftVec *ev;
} SiftAggStreamIn;
extern void sift_agg_row_tests_eval(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint64 yes[][SIFT_VEC_WORDS], uint64 known[][SIFT_VEC_WORDS]);
extern void sift_agg_row_tests_eval_mask(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint32 test_mask, uint64 yes[][SIFT_VEC_WORDS], uint64 known[][SIFT_VEC_WORDS]);
extern bool sift_agg_row_test_one(SiftAggRowTests *t, int k, const SiftVec *ev, uint32 nel, const SiftVec *outer, const SiftVec *col, uint32 row, ErrorData *const *late, ErrorData **err);
extern List *sift_agg_ext_required_elems(const SiftAggExt *x, int s, bool *calls);
extern bool sift_agg_elem_leaf_pred(const SiftAggXElem *el, const OpExpr *eq, SiftColPred *p, SiftColValue *v);
typedef struct SiftAggLateProbe SiftAggLateProbe;
extern SiftAggLateProbe *sift_agg_late_probe_open(const List *items, const List *where, EState *estate, const SiftAggRecFn *rec);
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
extern bool sift_agg_elem_cells_ok(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims);
extern bool sift_agg_elem_cells_ok_f2(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims, bool allow_vqual, bool allow_month);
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
extern bool sift_agg_month_expr_derive(const SiftAggSpec *spec, int derive_idx, int rdim, SiftMonthUnit *unit_out, SiftAggCol *date_col_out, int *iv_pay_out, Interval *const_iv_out);
extern bool sift_agg_month_invariant_derive(const SiftAggSpec *spec, int derive_idx);
#define sift_agg_cells_pgexpr_ok ((bool (*)(const Node *e)) sift_vtbl_agg_plan_host_pg[48])
extern bool sift_agg_month_expr_jexpr(const SiftAggSpec *spec, int jexpr_idx, int rdim, bool check_iv_bound, SiftMonthUnit *unit_out, int *date_rcol_out, int *iv_pay_out, Interval *const_iv_out);
#define sift_agg_rdim_shift_interval ((bool (*)(const SiftStarDim *dim, int pay, uint32 row, Interval *out)) sift_vtbl_agg_exec_host_pg[67])
#endif /* SIFT_AGG_EXPR_PG_H */
