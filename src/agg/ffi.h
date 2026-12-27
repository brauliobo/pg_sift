#ifndef SIFT_AGG_FFI_H
#define SIFT_AGG_FFI_H

#include "postgres.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "nodes/extensible.h"
#include "executor/tuptable.h"
#include "utils/tuplestore.h"
#include "nodes/nodes.h"
#include "nodes/pg_list.h"
#include "utils/date.h"
#include "nodes/plannodes.h"
#include "catalog/pg_type_d.h"
#include "nodes/parsenodes.h"
#include "core/compat.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/numeric.h"
#include "core/host.h"
#include "executor/nodeHash.h"
#include "miscadmin.h"
#include "core/u64set.h"
#include "col/like/simd.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "utils/snapshot.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "agg/rescan.h"
#include "core/store/ops.h"
#include "commands/explain.h"
#include "agg/engine.h"
#include "lib/stringinfo.h"
#include "agg/bytes.h"
#include "agg/vec.h"
#include "agg/acc_type.h"
#include "agg/hybrid/sel.h"
#include "executor/executor.h"
#include "agg/ext.h"
#include "utils/relcache.h"
#include "agg/vexpr.h"
#include "agg/plan/int.h"
#include "agg/sip.h"
#include "agg/agg.h"
#include "agg/expr/pg.h"
#include "agg/join/shape.h"
#include "agg/star/star.h"
#include "nodes/bitmapset.h"
#include "catalog/pg_class_d.h"
#include "storage/lockdefs.h"

extern bool agg_builtin_call_raises_queries(const char *name, const char *src, List *args, Oid result, Oid inputcollid, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
extern bool agg_builtin_fid_raises(Oid fid, List *args, Oid result, Oid inputcollid,
								   bool unfolded, int in_body, bool unrun, bool unplanned,
								   Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
/*
 * The volatile builtin of C symbol src neither raises nor has an effect beyond its own value for args: a random number, a clock, a random UUID of no argument. Any other may raise
 * (random of bounds, a file, a large object, a sample) or change what the session sees (a seed, a transaction id)
 */
extern bool agg_volatile_call_quiet(const char *src, List *args);
/* The entry is a scan that raises by itself: a table function, a sampled relation, a materialized view of no data */
extern bool agg_rte_raises_itself(const RangeTblEntry *rte);
/* A value of the type is compared by a comparison of a user's: a range of a user's type, or an array or composite that holds a value of one */
extern bool agg_type_user_compared(Oid type);

extern PGDLLIMPORT const CustomScanMethods sift_agg_col_scan_plan_methods;
extern const CustomPathMethods sift_agg_col_scan_path_methods;

typedef struct SiftAggFifo
{
	MemoryContext row_cx;		/* what one tuple takes to be built, reset by put */
	Tuplestorestate *store;
} SiftAggFifo;

/* The queue, in the memory context of the query */
extern void sift_agg_fifo_open(SiftAggFifo *f, MemoryContext query_cx);
extern void sift_agg_fifo_put(SiftAggFifo *f, TupleDesc desc, const Datum *values, const bool *isnull);
/* The next tuple in the slot, NULL (and an empty queue) when there is none */
extern TupleTableSlot *sift_agg_fifo_get(SiftAggFifo *f, TupleTableSlot *slot);
/* Drops the tuples that are not taken */
extern void sift_agg_fifo_clear(SiftAggFifo *f);

/* n is an integer constant as written (an int4 one widened to bigint) of a value from lo to hi, or a NULL one when null_ok */
extern bool agg_int_const_in(Node *n, int64 lo, int64 hi, bool null_ok);
/* true when DATE expression n stays within [lo, hi] (or is NULL, or infinite when allow_inf) under quals */
extern bool agg_date_in_range(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals, List *rtable);
/* conservative [min_days, max_days] shift bounds for a constant or VALUES INTERVAL expression; false if unbounded */
extern bool agg_interval_day_bounds(Node *n, List *rtable, List *queries, int64 *min_days, int64 *max_days);

/* The names of the nodes, for a plan that a parallel worker reads */
extern void sift_agg_live_register(void);

extern void sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi);

static inline bool
sift_agg_guc_independent_io_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == BOOLOID ||
		t == TEXTOID || t == VARCHAROID || t == BPCHAROID || t == NAMEOID || t == NUMERICOID;
}

static inline bool
sift_agg_guc_independent_in_type(Oid t)
{
	return sift_agg_guc_independent_io_type(t) || t == FLOAT4OID || t == FLOAT8OID;
}

extern bool sift_agg_session_dependent(Node *n);
extern bool sift_agg_packed_has_volatile(Node *n);

/* A sort or grouping of expressions of tlist may raise: one of a type but a builtin scalar one (a record, array or range compares its members by their own operators), or by a user's operator */
extern bool agg_sort_raises(List *clauses, List *tlist);
/* The aggregate may raise for its rows: by its function, its order or a numeric sum whose column has no bounded precision */
extern bool agg_aggref_raises(const Aggref *a);
/* A window frame offset may raise: any but a constant ROWS or GROUPS count of 0 or more (a NULL, a negative count, a RANGE offset NaN or negative) */
extern bool agg_window_frame_raises(int frameOptions, const Node *startOffset, const Node *endOffset);

/*
 * a key of a unique test: a column or an expression of the table, and the equality the statement compares it with (opno, under collid). The index
 * proves the key only when that equality is one of its column's: a btree equality of its operator family, under its collation, none, or a deterministic
 * one (whose equal values are equal under any collation); a coarser equality (a nondeterministic collation) matches several rows of a unique column.
 */
typedef struct SiftAggKey
{
	const Node *expr;
	Oid			opno;
	Oid			collid;
	bool		null_safe;
} SiftAggKey;

/*
 * does a usable unique index of the table hold only keys (nkey compared with `=`, then nord of an ORDER BY, NOT NULL columns where the index holds them: it takes NULLs
 * for different)? A key is a column or an expression of the table as range table entry varno; an expression matches an expression of the index by its tree. Then a row
 * is the only one with its values of them.
 */
extern bool sift_agg_unique_key(Oid relid, Index varno, int nkey, int nord, const SiftAggKey *keys);

extern bool sift_agg_unique_column(Oid relid, AttrNumber attno, Oid opno);

typedef struct Lit
{
	char		kind;			/* 's', 'n', 'b', 'z' (JSON null) */
	const char *s;
	int			len;
	Numeric		num;
	bool		b;
} Lit;

/* a JSON string, number, boolean or null as a literal an element leaf is compared with */
extern bool jsonb_lit(const JsonbValue *v, Lit *lit);
/* the pieces of a filter `@.key <op> literal` of a jsonpath: the SCMP_ operator of a comparison item (-1: not one), a literal or a variable of the vars constant, the name of the member @.key, the vars of a call (NULL: none; not ok: not a constant object) */
extern int	jsonpath_cmp_op(JsonPathItemType t);
extern bool jsonpath_lit(JsonPathItem *v, const Jsonb *vars, Lit *lit);
extern char *jsonpath_key(JsonPathItem *v);
extern const Jsonb *jsonpath_vars(Node *vars, bool *ok);

static inline List *
func_args(Node *n)
{
	return IsA(n, FuncExpr) ? ((FuncExpr *) n)->args : IsA(n, OpExpr) ? ((OpExpr *) n)->args : NIL;
}

/* A dictionary of more codes, or of more bytes, is not taken: the caller reads its rows as strings */

typedef struct SiftDictSeen SiftDictSeen;

typedef struct SiftGjBits SiftGjBits;

/* All bits clear, in a file that is closed with the bits */
extern SiftGjBits *sift_gj_bits_open(MemoryContext cx);
extern bool sift_gj_bits_get(SiftGjBits *b, uint64 ord);
extern void sift_gj_bits_set(SiftGjBits *b, uint64 ord);
extern void sift_gj_bits_close(SiftGjBits *b);

static inline uint64
sift_work_budget(void)
{
	return (uint64) Max(work_mem, 1) * 1024;
}

static inline uint64
sift_hash_budget(void)
{
	return (uint64) get_hash_memory_limit();
}

/* Unified execution memory budget shared across groups, dims, DISTINCT, decode, expr caches, and spill workspaces. */
typedef enum SiftAggMemComp
{
	SIFT_AMEM_GROUP = 0,
	SIFT_AMEM_DIST,
	SIFT_AMEM_DIM,
	SIFT_AMEM_DECODE,
	SIFT_AMEM_EXPR,
	SIFT_AMEM_SPILL,
	SIFT_AMEM_COUNT
} SiftAggMemComp;

typedef struct SiftAggBudget
{
	uint64		total;
	uint64		reserved;
	uint64		peak_total;
	uint64		comp_cur[SIFT_AMEM_COUNT];
	uint64		comp_peak[SIFT_AMEM_COUNT];
} SiftAggBudget;

static inline void
sift_agg_budget_init(SiftAggBudget *b, uint64 total)
{
	memset(b, 0, sizeof(*b));
	b->total = total;
}

typedef struct SiftTextQual
{
	bool		like;			/* LIKE, NOT LIKE; else = and <> */
	bool		negate;			/* <> and NOT LIKE */
	SiftLikeShape shape;
	const uint8 *bytes;			/* the text constant, or the literal of the pattern */
	uint32		len;
	SiftLikeNeedle needle;		/* the literal of a LIKE pattern, over bytes */
} SiftTextQual;

/* clause is `column op 'literal'` over a text or varchar column of relid (the literal is not NULL): its qual, in the current memory context, and the column */
extern bool sift_text_qual_of(const Node *clause, Index relid, SiftTextQual *q, const Var **column);

struct SiftAggSpec;

typedef struct SiftAggScanSrc
{
	const struct SiftAggSpec *spec;	/* the plan as this relation reads it: a partition's batch quals name its own attributes */
	Relation	heap;
	Relation	index;			/* a sift_col index; NULL for a sift_table, which heap is */
	const struct SiftScopeRouter *router;
	ScanKey		keys;
	int			nkeys;
	IndexRuntimeKeyInfo *rtkeys;
	int			nrt;
	const SiftStoreOps *ops;	/* the format of the index, or of the sift_table */
	struct SiftStoreQuals *quals;	/* a sift_table: the keys and the predicates of its scan, made by its format */
	IndexFetchTableData *fetch;	/* a row Top-N: the winners of the source are fetched from its heap */
	TupleTableSlot *fetch_slot;
	SiftRowsKeep keep;			/* what the format keeps of a row Top-N from one run of the node to the next */
} SiftAggScanSrc;

/* Build a complete scan source for an already-opened index (index != NULL) or sift_table (index == NULL). */
static inline SiftAggScanSrc
sift_agg_scan_src_make(const struct SiftAggSpec *spec, Relation heap, Relation index, const SiftStoreOps *ops)
{
	Assert(spec != NULL && heap != NULL && ops != NULL);
	return (SiftAggScanSrc) {.spec = spec, .heap = heap, .index = index, .ops = ops};
}

/*
 * Where an executor starts to read a source, opened by sift_agg_source_open: a plan made before the index went out of service is refused with SQLSTATE 40001 and planned again without it
 * (core/quarantine/ffi.h), the scan counts in pg_stat_user_indexes (an index) or pg_stat_user_tables (a sift_table), and a SERIALIZABLE transaction takes the read lock of the whole table the scan reads, which a writer of another transaction is told about
 */
extern void sift_agg_source_enter(Relation source, bool is_table, Snapshot snap);

/*
 * The conditions that choose the rows of a scan node: conds the plan's (its quals, the index conditions of an index scan, on the index columns with their rechecks and order of an
 * index-only scan), pred the predicate of a partial index (on the relation's attributes, varno 1). False for a node other than a sequential, index or index-only scan
 */
extern bool sift_agg_plan_scan_quals(const PlanState *ps, List **conds, List **pred);

/* What the device took: the run it made (NULL when the query has no shape for the device) and the generations of the parts the CPU scan leaves out, ascending */
typedef struct SiftAggGpu
{
	struct SiftGpuRun *run;
	uint64	   *skip;
	int			nskip;
	const struct SiftScanRowMask *cpu_rows;
} SiftAggGpu;

/* The lines of EXPLAIN; nothing when the device was not asked */
extern void sift_agg_gpu_explain(const SiftAggGpu *gpu, ExplainState *es);

extern void sift_agg_part_prune_exec(SiftAggSpec *spec, PlanState *ps, int eflags);
/* the steps of spec as a node list, and back (NIL: none) */
extern List *sift_agg_part_prune_pack(const SiftAggSpec *spec);
extern void sift_agg_part_prune_unpack(List *packed, SiftAggSpec *spec);
/* do the values of the parameters pick the partitions as the scan begins? Else it reads every live partition, at each rescan too (a parameter of the execution prunes nothing) */
extern bool sift_agg_part_prune_at_start(const SiftAggSpec *spec);
/* the share of nparts partitions the parameters keep as the scan begins: one for an equality on the key, a third for a range (DEFAULT_INEQ_SEL); 1 without pruning at start */
extern double sift_agg_part_prune_start_share(PlannerInfo *root, const SiftAggSpec *spec, int nparts);

/* The type is one of the native vectors: its values are not Datums in a batch (the base type of a domain counts) */
extern bool sift_agg_type_native(Oid typid);

/*
 * The Datum of row r of a native vector, as a value of the base type typid (scale: the digits after the point of a numeric the vector holds as scaled integers); a value passed by reference is made in the
 * current memory context. The vector is of the class of typid: a numeric of NUM64 or NUM128 or of the scaled integers of an INT64 column, an integer of any width, a float, a string view or dictionary code, a uuid or an interval.
 */
extern Datum sift_agg_native_datum(const SiftVec *v, uint16 r, Oid typid, int scale);

extern Datum sift_agg_numeric_nan(void);
/* The same (typid a base type) for a row that may be NULL or a NaN (a numeric whose NaN the vector marks and calls invalid): *isnull says NULL, and a NaN is the datum PostgreSQL has for it */
extern Datum sift_agg_vec_datum(const SiftVec *v, uint16 r, Oid typid, int scale, bool *isnull);
/* A NaN of v that no use of its column folds (a count of the distinct values, an argument of sift.arg_max) is not left out as a NULL would be: a NaN of a row bs keeps refuses the statement */
extern void sift_agg_refuse_nan(const SiftVec *v, const SiftBatchSel *bs);

/* The result d of a PostgreSQL expression of the native base type typid, into row r of the data of a native vector: an integer, a double or a string view of the bytes of the datum */
extern void sift_agg_result_put(Oid typid, void *data, uint16 r, Datum d);
/* The value d of typid (a domain counts as its base type) into row n of v, a native vector of its class or a SVEC_DATUM, made valid there: a value passed by reference is copied into the current memory context */
extern void sift_agg_vec_put_datum(SiftVec *v, uint32 n, Oid typid, Datum d);

/*
 * The generic keys of the groups of a statement (SiftAggGroup): the keys whose type the table does not group by its bytes (sift_agg_key_generic), each with an interner. The batch of such a key goes to the
 * table as its vector of codes, an int8 key like any other (sift_agg_genkeys_apply), and the group leaves with the value of its code (sift_agg_genkeys_resolve). The spec the groups run on is a copy of the
 * statement's in which those keys are int8, so that the packing, the hashing, the compact table and the spill of the group see integers.
 */
typedef struct SiftAggGenKeys SiftAggGenKeys;

/* NULL when no key of the spec is generic */
extern SiftAggGenKeys *sift_agg_genkeys_new(MemoryContext cx, const SiftAggSpec *spec, bool code_text);
/* keyvec with the keys that are generic replaced by their codes for the active rows of bs; valid until the next call (insert false: lookup only, 0 on miss) */
extern SiftVec *const *sift_agg_genkeys_apply(SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, bool insert);
/* The next rows of the batch from it whose generic keys intern into at most cap bytes (at least one row) as out: false once the batch is done */
extern bool sift_agg_genkeys_slice(const SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, uint64 cap, struct SiftBatchIter *it, SiftBatchSel *out);
extern int64 sift_agg_genkeys_intern(SiftAggGenKeys *g, int k, Datum d);
/*
 * Key k as a value that leaves the interner, for the record of a group that goes to a spill: is key k generic; the hash of the value of a code (equal values share it, whatever the codes of the interner
 * they have); the value of a code serialized onto out; and the code of the value serialized at *p (a value this interner meets for the first time gets a new one), *p after it. The interner emptied
 * (sift_agg_genkeys_reset): no table holds a code of it.
 */
extern bool sift_agg_genkeys_is(const SiftAggGenKeys *g, int k);
extern Oid	sift_agg_genkeys_typid(const SiftAggGenKeys *g, int k);

/* An argument of a sum or an average that is mul * x + add of an integer column x, computed as PostgreSQL does in type (x + k, x - k, k - x, x * k, k * x of int2, int4 or int8 operators) */
typedef struct SiftAggLinear
{
	int64		mul;
	int64		add;
	Oid			type;
} SiftAggLinear;

/* mul * x + add stays in the type for every x of [lo, hi]: PostgreSQL's operator raises no error on a row of them */
extern bool sift_agg_linear_fits(const SiftAggLinear *lin, int64 lo, int64 hi);
/* mul * sum + add * n, the sum of the line over n values whose sum is sum: false when it leaves 128 bits */
extern bool sift_agg_linear_sum(const SiftAggLinear *lin, SiftI128 sum, int64 n, SiftI128 *out);

/* Per-granule cube eligibility when a snapshot-qualified granule selection covers scope, predicates, and text postings (SIFT_GSEL_EMPTY or SIFT_GSEL_ALL). */
extern bool sift_agg_preagg_star_ok(const SiftAggSpec *spec);

/* The partial state of that aggregate a stored sketch (sift_hll_check passed) is, in cx: it joins the state of a group through the aggregate's combine function, as a worker's would */
extern void sift_agg_sketch_acc(const uint8 *blob, MemoryContext cx, AggAcc *out);

typedef struct SiftDimTry SiftDimTry;
typedef struct SiftKeyedDim SiftKeyedDim;

extern char *sift_dimcache_keyed_identity(const PlanState *scan, const List *params);

typedef struct SiftAggSweepLead
{
	int			key;			/* the key of the groups a row is routed by; -1: the argument of aggregate agg */
	int			agg;
	AttrNumber	attno;			/* the column of the index the key or argument is (or the bin of) */
	const SiftAggBin *bin;		/* the key bins the column: the zones are binned too; NULL: the column itself */
	bool		desc;
	bool		nulls_first;
	double		value_rows;		/* the rows of the most common value of the lead (0: not known): the groups of a value are final once every unit that holds it is read, so a value of more rows than a unit holds keeps the groups of several units in one band */
} SiftAggSweepLead;

typedef struct SiftAggSweep SiftAggSweep;

/* The sweep of the one source of the node, NULL when the source keeps no zone of the column or the zones overlap too much for the bands to stay few */
extern SiftAggSweep *sift_agg_sweep_begin(const SiftAggSpec *spec, const SiftAggScanSrc *src, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc, const SiftAggSweepLead *lead);
/* The groups of the next band that holds any, finished, in the order of the lead; NULL after the last. The caller hands them back with sift_agg_sweep_done */
extern SiftAggGroup *sift_agg_sweep_next(SiftAggSweep *w);
extern void sift_agg_sweep_done(SiftAggSweep *w, SiftAggGroup *g);
/* The rows of the units, the units read and the spills of the group tables of the bands so far */
extern uint64 sift_agg_sweep_spills(const SiftAggSweep *w);
extern void sift_agg_sweep_end(SiftAggSweep *w);

/* Distinct: the units of the sweep and whether it was given up */
extern void sift_agg_explain_dist_sweep(const SiftAggScanStats *stats, ExplainState *es);

/*
 * The counters of a run of the Format 2.0 engine for EXPLAIN (ANALYZE): every worker counts in a struct of its own, with no atomic in a loop, and the leader merges
 * them once at the end of the scan; sift_agg_explain prints them as the compact lines of the plan.
 */
typedef struct SiftAggExplainStats
{
	uint64		parts_scanned, parts_pruned_key, parts_pruned_time, l0_slabs_read;
	SiftDeltaStats coverage;
	uint64		global_rollups_used, unmerged_delta_parts;
	uint64		grans_scanned, grans_pruned_zone, grans_pruned_bloom, grans_pruned_skip, grans_pruned_search, grans_pruned_dict, grans_pruned_tid, grans_pruned_router, grans_preagg, grans_preagg_delta, grans_preagg_super, grans_preagg_net, grans_except_read, grans_reread, src_filters, point_rows;
	uint64		bytes_compressed, bytes_decoded;
	SiftScanCacheStats cache;
	Oid			planned_preagg_oid, actual_preagg_oid;
	int16		actual_preagg_cube;
	bool		derived_preagg_used, actual_preagg_cube_set;
	uint64		cfilt_grans_total, cfilt_grans_hit;
	uint64		cfilt_dict, cfilt_rle, cfilt_forbit, cfilt_delta, cfilt_fsst, cfilt_alp;
	uint64		late_mat_early_exits, late_mat_saved_bytes, sparse_decodes, adapt_reorders;
	uint64		window_granules, window_parts, window_batches;
	uint64		grans_threaded, grans_replayed;
	uint64		aio_batches, aio_blocks;
	uint64		sip_probes, sip_passed, sip_grans_pruned, sip_bytes;
	uint64		bm25_hits, hybrid_col_grans;
	uint64		peak_mem_bytes, budget_mem_bytes, spill_count, spill_bytes, spill_partitions;
	uint64		mem_comp_peak[SIFT_AMEM_COUNT];
	uint64		scope_l2_hits, scope_topk_ring_rows, scope_topk_spill_rows, heap_vet_rows, log_vet_rows;
	uint64		heap_vet_blocks, heap_rows_dead, heap_vet_why[SIFT_VET_NWHY];	/* EXPLAIN (SIFT): what the rows checked against the heap read and why */
	const char *group_mode;		/* Grouping method measured during execution */
	const char *par_strategy;	/* a parallel node: the strategy the planner chose; the counters are those of the participants once the node has shut down (par_ran) */
	uint64		par_morsels_stolen, par_radix_parts, par_partial_recs, par_partial_bytes;
	bool		par_ran, par_escalated;
	const char *fallback_reason;	/* NULL, or why a faster path was not taken */
	int64		dict_shared_hits, dict_shared_misses;	/* VERBOSE: the segment dictionaries the backend copied from shared memory, and parsed itself, while the node ran (agg/stats.h) */
	uint64		dict_mat_elems, xtest_elems_tested, dim_probes;	/* VERBOSE: unnest work counters */
} SiftAggExplainStats;

extern void sift_agg_explain(ExplainState *es, const SiftAggExplainStats *st, const char *simd, int workers_launched, int workers_planned);
/* EXPLAIN (SIFT): the heap blocks, dead rows and reasons of the rows a scan checked against the heap, as the property Heap Checks (text) or one property each */
extern void sift_agg_explain_heap_checks(ExplainState *es, uint64 blocks, uint64 dead, const uint64 *why);

typedef struct SiftAggSplitQuals
{
	SiftAggVexpr machine;		/* the clauses the machine runs, over the columns of the input */
	bool		has_machine;
	List	   *text;			/* the clauses over text columns, as Vars of varno SIFT_AGG_BQ_RELID */
} SiftAggSplitQuals;

/*
 * True for a numeric leaf rechecked at execution or a float leaf with a validated CHECK and no unheld exceptions.
 */
extern bool sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c);
extern bool sift_agg_json_check_vatt_safe(const AggPlan *p, int attno);

extern Node *sift_agg_strip_safe_json_casts(AggPlan *p, Node *node);

/* Expected jsonb_typeof() result ("array" or "object") for a JSONB element SRF, or NULL for any other function. */
extern const char *sift_agg_jsonb_srf_want_type(Oid funcid);
/* True when a validated, enforced, inherited-safe CHECK constraint on fact guarantees expr is NULL or has jsonb_typeof() = want_type. */
extern bool sift_agg_jsonb_expr_typeof_checked(PlannerInfo *root, const RelOptInfo *fact, Index fact_varno, const Expr *expr, const char *want_type);

extern PGDLLIMPORT const CustomScanMethods sift_agg_sip_plan_methods;

/* set_rel_pathlist_hook: the path of the fact table of a join with a filter of its dimension */
extern void sift_agg_sip_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte);
extern Plan *sift_agg_sip_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

enum
{
	SIFT_SIP_PRIV_INTS = 0,		/* source oid, fact rti, dimension relid, dimension rti, fact key attno, dimension key attno, estimated dimension rows, is_table, covered */
	SIFT_SIP_PRIV_FACT_QUALS = 1,
	SIFT_SIP_PRIV_DIM_QUALS = 2
};

extern int sift_agg_sip_read_attrs(Relation heap, const List *exprs, Index relid, AttrNumber *atts);
extern CustomScan *sift_agg_sip_plan_init(RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses,
										  const CustomScanMethods *methods, int priv_a, int priv_b);
extern void sift_agg_sip_begin_attrs(Relation rel, const CustomScan *cs, AttrNumber **attnos, int *nattrs, Datum **fvals, bool **fnull);
extern TupleTableSlot *sift_agg_sip_emit_row(TupleTableSlot *slot, SiftAggSource *src, const SiftAggBatch *b, uint16 *pos,
											 const AttrNumber *attnos, int nattrs, Datum *fvals, bool *fnull,
											 const int *slots, const SiftAggInCol *cols, MemoryContext per_tuple_mcx,
											 uint64 *fetches);

typedef struct SiftAggExec
{
	PlanState  *ps;
	SiftAggPgExpr *qual;			/* the clauses of SiftAggSpec.vqual that need the executor, as one conjunction (NULL: none) */
	SiftAggPgExpr *qual_uncast;
	SiftAggPgExpr **item;		/* of each item of SiftAggSpec.pgexpr, its expression when it needs the executor, else NULL */
	ExprState  *heap_qual;		/* SiftAggExt.heap_where, the test of a row an unnest reads again from the heap (NULL: none) */
	struct SiftAggKeyExpr **joined;	/* of each expression of the joined rows (SiftAggExt.jexpr), the same; NULL when none needs it */
	SiftAggPgExpr **map_joined;		/* cached ExecutorState expressions for map_preagg (SiftAggExt.jexpr) across rescans */
	SiftAggPgExpr **map_resid;		/* cached ExecutorState expressions for map_preagg (SiftAggExt.resid) across rescans */
} SiftAggExec;

/* An expression context of the node, which heap_qual is evaluated in: its sub-plans and the outputs of its InitPlans are the node's (FreeExprContext when the scan ends) */
extern ExprContext *sift_agg_exec_context(const SiftAggSpec *spec);

/*
 * The dimension of the lateral relation of home, as relation relid of root. home is root, or the planner of an EXISTS sub-select of root, whose relations map (indexed by their relid in home)
 * names in root; unread: one with no row, which a LEFT JOIN whose outputs no one reads keeps every row through. false when the sub-select is not of the shape above.
 */

extern void sift_agg_lateral_register(PlannerInfo *root, RelOptInfo *dim, Plan *plan);

typedef Query *(*SiftAggLatSupersetFn) (const Bitmapset *attrs, void *arg);

typedef struct SiftAggRelSource
{
	Oid			reloid;			/* what the scan reads: the sift_table, or the sift_col index */
	Oid			heapoid;		/* the table of the base relation */
	bool		is_table;
	Index		scan_relid;		/* the range table index of the base relation */
	SiftAggInput input;			/* its columns, as the batches of the scan give them */
	IndexOptInfo *ix;			/* the index; NULL for a sift_table */
	const AttrNumber *part_att;	/* a sift_table partition that numbers its columns otherwise than its partitioned table: its attribute for each of the table's (part_att[attno - 1], 0: none); NULL: the same */
} SiftAggRelSource;

/* The plan of an operator over the sources of a relation: the relation is a plain table read as a base relation, and has one */
extern bool sift_agg_base_rel_ok(PlannerInfo *root, RelOptInfo *rel);

/* An operator may scan the source: a table holds every row of itself, an index when it has no predicate the query does not imply */
extern bool sift_agg_source_usable(const SiftAggRelSource *s);

/* The price of reading the columns a scan of the source needs: of an index sift_agg_scan_price, of a sift_table the decode of those columns over the granules its quals leave (sift_agg_scan_cost) */
extern void sift_agg_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, AttrNumber key, Cost *open, Cost *total);

/* The price of a scan of the source that decodes only the key and the columns of the quals, and fetches the columns of the rows it keeps by their tags (the fetches are the caller's) */
extern void sift_agg_source_filter_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, AttrNumber key, Cost *open, Cost *total);

/* The attribute of the sift_table relid that sorts its rows first (0: none) */
extern AttrNumber sift_agg_table_lead(Oid relid);
/* The price of the compiled statement over the sift_table relid as its aggregate scan runs it: the columns of spec decoded over the granules the quals of rel leave, into groups */
extern void sift_agg_table_spec_cost(PlannerInfo *root, RelOptInfo *rel, Oid relid, const SiftAggSpec *spec, double groups, Cost *startup, Cost *total);

/* The sources of the relation, the table first, then its indexes; out has room for max_out (SIFT_AGG_REL_SOURCE_CAP); the number of them */
extern SiftAggRelSource *sift_agg_rel_sources_alloc(PlannerInfo *root, RelOptInfo *rel, int *n);

/* The relation of a source: the table or the index, with its input made when in_out is given; closed by sift_agg_source_close with the kind it was opened as */
extern Relation sift_agg_source_open(Oid reloid, bool is_table, LOCKMODE lockmode, SiftAggInput *in_out);
extern void sift_agg_source_close(Relation rel, bool is_table, LOCKMODE lockmode);

#endif
