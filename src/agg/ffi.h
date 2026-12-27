#ifndef SIFT_AGG_FFI_H
#define SIFT_AGG_FFI_H
#include "access/htup_details.h"
#include "access/transam.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_operator.h"
#include "catalog/pg_type.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "core/host.h"
#include "postgres.h"
#include "nodes/execnodes.h"
#include "nodes/primnodes.h"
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
#include "executor/nodeHash.h"
#include "miscadmin.h"
#include "core/runtime.h"
#include "col/col.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "utils/snapshot.h"
#include "utils/rel.h"
#include "core/store/ops.h"
#include "commands/explain.h"
#include "agg/engine.h"
#include "lib/stringinfo.h"
#include "agg/planning.h"
#include "agg/vec.h"
#include "executor/executor.h"
#include "agg/ext.h"
#include "agg/hybrid/hybrid.h"
#include "utils/relcache.h"
#include "agg/plan/ffi.h"
#include "agg/expr/pg.h"
#include "agg/join/shape.h"
#include "agg/star/star.h"
#include "nodes/bitmapset.h"
#include "catalog/pg_class_d.h"
#include "storage/lockdefs.h"
#include "core/hash.h"
#include "storage/buf.h"
#include "agg/stream_exec.h"
static inline Oid
sift_base_type(Oid typid)
{
	return typid < FirstGenbkiObjectId ? typid : getBaseType(typid);
}
static inline char *
sift_pg_catalog_opname(Oid opno, Oid opfuncid)
{
	HeapTuple	tup;
	Form_pg_operator form;
	Oid			code;
	char	   *name = NULL;
	if (!OidIsValid(opno))
		return NULL;
	tup = SearchSysCache1(OPEROID, ObjectIdGetDatum(opno));
	if (!HeapTupleIsValid(tup))
		return NULL;
	form = (Form_pg_operator) GETSTRUCT(tup);
	code = OidIsValid(opfuncid) ? opfuncid : form->oprcode;
	if (OidIsValid(code) && (code < FirstGenbkiObjectId || get_func_namespace(code) == PG_CATALOG_NAMESPACE))
		name = pstrdup(NameStr(form->oprname));
	ReleaseSysCache(tup);
	return name;
}
static inline bool
sift_const_list(Node *n)
{
	if (!IsA(n, ArrayExpr) || ((ArrayExpr *) n)->multidims)
		return false;
	foreach_ptr(Node, e, ((ArrayExpr *) n)->elements)
		if (!IsA(e, Const))
			return false;
	return true;
}
#define SIFT_SKIP_CONST_LIST(n, ret) \
	do { if (sift_const_list(n)) return ret; } while (0)
extern void sift_hybrid_init(void);
extern void sift_agg_cte_init(void);
extern void sift_agg_order_init(void);
typedef struct AggAcc
{
	int64		n;				/* the values folded: a count, or 0 for an empty state */
	uint64		v0;				/* the low half of an integer sum, a double sum, a minimum or maximum; COUNT(DISTINCT): the distinct values counted so far */
	int64		v1;				/* the high half of an integer sum */
	int64		aux;			/* sift.arg_max, sift.arg_min: 1 when the best val is NULL; COUNT, SUM, AVG, MIN, MAX of a numeric: the rows whose value is NaN (COUNT DISTINCT: 1 when there is one) */
} AggAcc;
StaticAssertDecl(sizeof(AggAcc) == 32, "an accumulator is 32 bytes");
extern void sift_agg_rescan_child(PlanState *node, PlanState *child);
extern void sift_agg_rescan_propagate(CustomScanState *node);
extern bool agg_builtin_call_raises_queries(const char *name, const char *src, List *args, Oid result, Oid inputcollid, Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
extern bool agg_builtin_fid_raises(Oid fid, List *args, Oid result, Oid inputcollid,
								   bool unfolded, int in_body, bool unrun, bool unplanned,
								   Node *quals, List *rtable, List *queries, bool ignore_bc_trunc);
/*
 * The volatile builtin of C symbol src neither raises nor has an effect beyond its own value for args: a random number, a clock, a random UUID of no argument. Any other may raise
 * (random of bounds, a file, a large object, a sample) or change what the session sees (a seed, a transaction id)
 */
extern bool agg_volatile_call_quiet(const char *src, List *args);
extern bool agg_rte_raises_itself(const RangeTblEntry *rte);
extern bool agg_type_user_compared(Oid type);
extern PGDLLIMPORT const CustomScanMethods sift_agg_col_scan_plan_methods;
extern const CustomPathMethods sift_agg_col_scan_path_methods;
typedef struct SiftAggFifo
{
	MemoryContext row_cx;		/* what one tuple takes to be built, reset by put */
	Tuplestorestate *store;
} SiftAggFifo;
extern void sift_agg_fifo_open(SiftAggFifo *f, MemoryContext query_cx);
extern void sift_agg_fifo_put(SiftAggFifo *f, TupleDesc desc, const Datum *values, const bool *isnull);
extern TupleTableSlot *sift_agg_fifo_get(SiftAggFifo *f, TupleTableSlot *slot);
extern void sift_agg_fifo_clear(SiftAggFifo *f);
extern bool agg_int_const_in(Node *n, int64 lo, int64 hi, bool null_ok);
extern bool agg_date_in_range(Node *n, int32 lo, int32 hi, bool allow_inf, Node *quals, List *rtable);
extern bool agg_interval_day_bounds(Node *n, List *rtable, List *queries, int64 *min_days, int64 *max_days);
extern void sift_agg_live_register(void);
extern void sift_agg_pct_positions(double fraction, int64 n, int64 *lo, int64 *hi);
static inline bool
sift_agg_guc_independent_io_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == BOOLOID ||
		t == TEXTOID || t == VARCHAROID || t == BPCHAROID || t == NAMEOID || t == NUMERICOID;
}
extern bool sift_agg_session_dependent(Node *n);
extern bool sift_agg_packed_has_volatile(Node *n);
extern bool agg_sort_raises(List *clauses, List *tlist);
extern bool agg_aggref_raises(const Aggref *a);
extern bool agg_window_frame_raises(int frameOptions, const Node *startOffset, const Node *endOffset);
typedef struct SiftAggKey
{
	const Node *expr;
	Oid			opno;
	Oid			collid;
	bool		null_safe;
} SiftAggKey;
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
extern bool jsonb_lit(const JsonbValue *v, Lit *lit);
extern int	jsonpath_cmp_op(JsonPathItemType t);
extern bool jsonpath_lit(JsonPathItem *v, const Jsonb *vars, Lit *lit);
extern char *jsonpath_key(JsonPathItem *v);
extern const Jsonb *jsonpath_vars(Node *vars, bool *ok);
typedef struct SiftDictSeen SiftDictSeen;
typedef struct SiftGjBits SiftGjBits;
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
typedef struct SiftTextQual
{
	bool		like;			/* LIKE, NOT LIKE; else = and <> */
	bool		negate;			/* <> and NOT LIKE */
	SiftLikeShape shape;
	const uint8 *bytes;			/* the text constant, or the literal of the pattern */
	uint32		len;
	SiftLikeNeedle needle;		/* the literal of a LIKE pattern, over bytes */
} SiftTextQual;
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
/*
 * Where an executor starts to read a source, opened by sift_agg_source_open: a plan made before the index went out of service is refused with SQLSTATE 40001 and planned again without it
 * (core/quarantine/ffi.h), the scan counts in pg_stat_user_indexes (an index) or pg_stat_user_tables (a sift_table), and a SERIALIZABLE transaction takes the read lock of the whole table the scan reads, which a writer of another transaction is told about
 */
extern void sift_agg_source_enter(Relation source, bool is_table, Snapshot snap);
extern bool sift_agg_plan_scan_quals(const PlanState *ps, List **conds, List **pred);
typedef struct SiftAggGpu
{
	struct SiftGpuRun *run;
	uint64	   *skip;
	int			nskip;
	const struct SiftScanRowMask *cpu_rows;
} SiftAggGpu;
extern void sift_agg_gpu_explain(const SiftAggGpu *gpu, ExplainState *es);
extern void sift_agg_part_prune_exec(SiftAggSpec *spec, PlanState *ps, int eflags);
extern List *sift_agg_part_prune_pack(const SiftAggSpec *spec);
extern void sift_agg_part_prune_unpack(List *packed, SiftAggSpec *spec);
extern bool sift_agg_part_prune_at_start(const SiftAggSpec *spec);
extern double sift_agg_part_prune_start_share(PlannerInfo *root, const SiftAggSpec *spec, int nparts);
extern bool sift_agg_type_native(Oid typid);
extern Datum sift_agg_native_datum(const SiftVec *v, uint16 r, Oid typid, int scale);
extern Datum sift_agg_numeric_nan(void);
extern Datum sift_agg_vec_datum(const SiftVec *v, uint16 r, Oid typid, int scale, bool *isnull);
extern void sift_agg_refuse_nan(const SiftVec *v, const SiftBatchSel *bs);
extern void sift_agg_result_put(Oid typid, void *data, uint16 r, Datum d);
extern void sift_agg_vec_put_datum(SiftVec *v, uint32 n, Oid typid, Datum d);
typedef struct SiftAggGenKeys SiftAggGenKeys;
extern SiftAggGenKeys *sift_agg_genkeys_new(MemoryContext cx, const SiftAggSpec *spec, bool code_text);
extern SiftVec *const *sift_agg_genkeys_apply(SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, bool insert);
extern bool sift_agg_genkeys_slice(const SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, uint64 cap, struct SiftBatchIter *it, SiftBatchSel *out);
extern int64 sift_agg_genkeys_intern(SiftAggGenKeys *g, int k, Datum d);
extern bool sift_agg_genkeys_is(const SiftAggGenKeys *g, int k);
extern Oid	sift_agg_genkeys_typid(const SiftAggGenKeys *g, int k);
typedef struct SiftAggLinear
{
	int64		mul;
	int64		add;
	Oid			type;
} SiftAggLinear;
extern bool sift_agg_linear_fits(const SiftAggLinear *lin, int64 lo, int64 hi);
extern bool sift_agg_linear_sum(const SiftAggLinear *lin, SiftI128 sum, int64 n, SiftI128 *out);
extern bool sift_agg_preagg_star_ok(const SiftAggSpec *spec);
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
extern SiftAggSweep *sift_agg_sweep_begin(const SiftAggSpec *spec, const SiftAggScanSrc *src, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc, const SiftAggSweepLead *lead);
extern SiftAggGroup *sift_agg_sweep_next(SiftAggSweep *w);
extern void sift_agg_sweep_done(SiftAggSweep *w, SiftAggGroup *g);
extern uint64 sift_agg_sweep_spills(const SiftAggSweep *w);
extern void sift_agg_sweep_end(SiftAggSweep *w);
extern void sift_agg_explain_dist_sweep(const SiftAggScanStats *stats, ExplainState *es);
typedef struct SiftAggExplainStats
{
	uint64		parts_scanned, parts_pruned_key, parts_pruned_time, l0_slabs_read;
	SiftDeltaStats coverage;
	uint64		global_rollups_used, unmerged_delta_parts;
	uint64 grans_scanned, grans_pruned_zone, grans_pruned_bloom, grans_pruned_skip, grans_pruned_search,
		grans_pruned_dict, grans_pruned_tid, grans_pruned_router, grans_preagg, grans_preagg_delta,
		grans_preagg_super, grans_preagg_net, grans_except_read, grans_reread, src_filters, point_rows;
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
	int64		dict_shared_hits, dict_shared_misses;	/* VERBOSE: the segment dictionaries the backend copied from shared memory, and parsed itself, while the node ran (agg/ffi.h) */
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
extern bool sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c);
extern bool sift_agg_json_check_vatt_safe(const AggPlan *p, int attno);
extern Node *sift_agg_strip_safe_json_casts(AggPlan *p, Node *node);
extern const char *sift_agg_jsonb_srf_want_type(Oid funcid);
extern bool sift_agg_jsonb_expr_typeof_checked(PlannerInfo *root, const RelOptInfo *fact, Index fact_varno, const Expr *expr, const char *want_type);
extern PGDLLIMPORT const CustomScanMethods sift_agg_sip_plan_methods;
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
extern ExprContext *sift_agg_exec_context(const SiftAggSpec *spec);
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
extern bool sift_agg_base_rel_ok(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_source_usable(const SiftAggRelSource *s);
extern void sift_agg_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, AttrNumber key, Cost *open, Cost *total);
extern void sift_agg_source_filter_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, AttrNumber key, Cost *open, Cost *total);
extern AttrNumber sift_agg_table_lead(Oid relid);
extern void sift_agg_table_spec_cost(PlannerInfo *root, RelOptInfo *rel, Oid relid, const SiftAggSpec *spec, double groups, Cost *startup, Cost *total);
extern SiftAggRelSource *sift_agg_rel_sources_alloc(PlannerInfo *root, RelOptInfo *rel, int *n);
extern Relation sift_agg_source_open(Oid reloid, bool is_table, LOCKMODE lockmode, SiftAggInput *in_out);
extern void sift_agg_source_close(Relation rel, bool is_table, LOCKMODE lockmode);
extern PGDLLIMPORT int sift_agg_par_min_rows;
#ifdef SIFT_TESTING
extern void sift_agg_define_test_gucs(void);
extern void sift_agg_test_wait(void);
extern void sift_agg_test_item_gate(void);
#else
#define sift_agg_test_item_gate() ((void) 0)
#define sift_agg_test_wait() ((void) 0)
#endif
#define SIFT_GATHER_NONE	UINT32_MAX
extern size_t sift_gather_width(SiftVecType t);
extern void sift_vec_gather(SiftVec *out, uint64 *out_valid, void *out_data, const SiftVec *src, const uint32 *idx, uint32 n);
static inline Node *
sift_cscan_create_state(Size size, const CustomExecMethods *methods, const CustomScan *cscan, const TupleTableSlotOps *slot_ops)
{
	CustomScanState *css = (CustomScanState *) newNode(size, T_CustomScanState);
	css->methods = methods;
	css->flags = cscan->flags;
	css->slotOps = slot_ops;
	return (Node *) css;
}
#define SIFT_CSCAN_CREATE_STATE(fn, state_type, exec_methods, slot_ops_expr) \
	static Node * \
	fn(CustomScan *cscan) \
	{ \
		return sift_cscan_create_state(sizeof(state_type), &(exec_methods), cscan, (slot_ops_expr)); \
	}
static inline void
sift_cscan_rescan(CustomScanState *node)
{
	sift_agg_rescan_propagate(node);
	ExecScanReScan(&node->ss);
}
typedef struct SiftSpillSet SiftSpillSet;
extern SiftSpillSet *sift_spill_create(MemoryContext cx, uint32 nparts);
extern void sift_spill_put(SiftSpillSet *s, uint32 part, uint64 tag, const void *bytes, uint32 len);
extern void sift_spill_rewind(SiftSpillSet *s, uint32 part);
extern bool sift_spill_get(SiftSpillSet *s, uint32 part, uint64 *tag, uint8 **buf, uint32 *cap, uint32 *len);
extern void sift_spill_drop(SiftSpillSet *s, uint32 part);
extern void sift_spill_free(SiftSpillSet *s);
typedef struct SiftAggVet
{
	Relation	heap;
	Snapshot	snap;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;		/* the row the last fetch found */
	Buffer		vmbuf;
	BlockNumber vm_blk;
	bool		vm_visible;
	FullTransactionId heard_xmin;	/* valid: the index was told of every delete the snapshot sees, and the xmin of the snapshot */
	SiftAggScanStats *stats;
	bool		(*vm_trusted) (void *arg);	/* asked after the map was read: whether what it said of the rows holds (NULL: always) */
	void	   *vm_arg;
} SiftAggVet;
extern void sift_agg_vet_begin(SiftAggVet *v, Relation heap, Snapshot snap, SiftAggScanStats *stats);
extern void sift_agg_vet_end(SiftAggVet *v);
extern uint16 sift_agg_vet_mask(SiftAggVet *v, const uint64 *tid, int off, SiftVetWhy why, int n, SiftBatchSel *bs);
/* Clears the rows of bs whose heap row's ctid is not in the keys [lo, hi) (block << 16 | offset): the index holds the address of the root of a HOT chain, and the ctid is the visible version's, on the same page, so the rows of the blocks between those of lo and of hi pass and the rows of those two are fetched; a row the snapshot does not see is cleared. Without a heap (a sift_table) the TID is the row's ctid */
extern uint16 sift_agg_tid_mask(SiftAggVet *v, uint64 lo, uint64 hi, const uint64 *tid, int off, int n, SiftBatchSel *bs);
extern bool sift_agg_vet_fetch_tid(IndexFetchTableData *fetch, Snapshot snap, TupleTableSlot *slot, uint64 addr);
extern bool sift_agg_vet_fetch(SiftAggVet *v, uint64 addr);
typedef struct SiftAggStreamVal
{
	int			slot;
	int			filter;
	Oid			typid;
	int			scale;			/* of a numeric column */
	bool		is_f64;
} SiftAggStreamVal;
typedef struct SiftAggStreamAgg
{
	SiftAggKind	kind;			/* SAGG_COUNT_STAR, SAGG_COUNT, SAGG_SUM, SAGG_AVG, SAGG_MIN or SAGG_MAX */
	Oid			restype;
	int			val;			/* the slot it reads, -1: the rows of the group */
} SiftAggStreamAgg;
typedef struct SiftAggStreamBin
{
	int			key;
	int64		stride_us;
	int64		origin;
} SiftAggStreamBin;
typedef struct SiftAggStreamSpec
{
	Oid			indexoid;
	Index		rti;
	int			nkeys;
	int			*key_slot;	/* the column of the key (the timestamp of a bucket) */
	Oid			*key_typid;
	int			nbins;
	SiftAggStreamBin *bin;
	int			nfilters;
	const Node **filter;
	int			nvals;
	SiftAggStreamVal *val;
	int			naggs;
	SiftAggStreamAgg *agg;
} SiftAggStreamSpec;
extern PGDLLIMPORT const CustomScanMethods sift_agg_stream_plan_methods;
extern void sift_agg_stream_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
#define SIFT_STATS(X) \
	X(SCANS, "scans", "Custom Scan (SiftAgg) scans that ended (the arms of one fused pass are one)") \
	X(WORKERS, "workers_launched", "parallel workers those scans launched") \
	X(UNITS, "units", "units the scans read or answered (not the pruned ones)") \
	X(UNITS_PRUNED_ZONE, "units_pruned_zone", "units skipped before they were read: their zone maps hold no match") \
	X(UNITS_PRUNED_SET, "units_pruned_set", "units skipped before they were read: only their summary of key_columns holds no match") \
	X(UNITS_PRUNED_SEARCH, "units_pruned_search", "units skipped before they were read: none of their rows is in the search selection") \
	X(UNITS_PREAGG, "units_preagg", "of the units, those answered from their pre-aggregates") \
	X(ROWS_DECODED, "rows_decoded", "rows of the units that were scanned") \
	X(ROWS_VETTED, "rows_vetted", "rows checked against the heap for visibility") \
	X(ROWS_RECHECKED, "rows_rechecked", "rows of dirty units read again from the heap") \
	X(UNITS_RECHECKED, "units_rechecked", "units that had such rows") \
	X(ROWS_DIRTY, "rows_dirty_units", "rows of units with a dead row that were read as units (what a rewrite of the index would spare the reads)") \
	X(MAINT_ASKS, "maintenance_asks", "promotions and folds this backend asked a worker for because its reads or writes owed them") \
	X(UNITS_NO_ROLLUP, "units_no_rollup", "exact units scanned for lack of their rollup") \
	X(UNITS_ROLLUP_COST, "units_rollup_cost", "exact units scanned because their rollup cost more than their elements") \
	X(LOOKUP_HITS, "lookup_cache_hits", "lookup tables taken from the cache of an earlier query") \
	X(LOOKUP_MISSES, "lookup_cache_misses", "lookup tables the cache could have held and that were loaded") \
	X(VERDICT_HITS, "verdict_cache_hits", "statements with a shared CTE planned as the cached choice between it and its inline plan said, without the others") \
	X(VERDICT_MISSES, "verdict_cache_misses", "statements with a shared CTE planned in full for the choice (no verdict cached, or one due to be checked)") \
	X(VERDICT_FLIPS, "verdict_cache_flips", "of those, the plans in full that chose the other plan than the cached verdict") \
	X(VERDICT_SHARED, "verdict_cache_shared_hits", "of the hits, those on a verdict that another backend made (sift.verdict_cache_kb)") \
	X(LEAF_BUILT, "leaf_stats_built", "indexes whose leaf statistics this backend folded from the zones of the units (the first plan over an index, or after it changed)") \
	X(LEAF_SHARED, "leaf_stats_shared", "indexes whose leaf statistics this backend took from another backend (sift.col_leaf_cache_kb)") \
	X(LEAF_CHECKED, "leaf_stats_checked", "indexes whose leaf statistics this backend validated against the directory of the index (once for each index in a planning)") \
	X(LEAF_DIR_READ, "leaf_stats_dir_read", "of those, the indexes whose metapage and directory this backend read in full because the version of the directory was not the one the statistics were made for (the others took one peek at the directory page)") \
	X(QUAL_ESTIMATED, "qual_selectivity_estimated", "conditions whose selectivity the planning of a scan estimated itself because the planner had kept none (a condition of HAVING, or one the scan made); the others take the planner's own") \
	X(DICT_SHARED_HITS, "dict_shared_hits", "segment dictionaries this backend copied from shared memory, parsed by another backend") \
	X(DICT_SHARED_MISSES, "dict_shared_misses", "segment dictionaries big enough to share that this backend parsed from the segment because no other backend had (EXPLAIN (ANALYZE, VERBOSE) of Sift Aggregate: Shared Dictionaries, those of the run of the node)") \
	X(DICT_SHARED_HELD, "dict_shared_held", "of those, the dictionaries not kept for other backends because the shared memory was throwing out more than other backends found in it") \
	X(GROUP_SPILLS, "group_table_spills", "times a group table went to partitions on disk because it outgrew hash memory (a node that groups rows counts once if it wrote partitions)") \
	X(STATEMENTS_RERUN, "statements_rerun", "statements that ran again as PostgreSQL plans them because the groups of a node that cannot spill outgrew hash memory") \
	X(BASE_ROWS_RESCANNED, "base_rows_rescanned", "compressed base rows decoded to build or refresh derived index parts") \
	X(GLOBAL_ROLLUP_INPUTS, "global_rollup_inputs", "stored parts folded to write global preaggregate summaries") \
	X(PREAGG_DICT_MERGE_VALUES, "preagg_dict_merge_values", "input values streamed from sorted preaggregate dictionaries") \
	X(PREAGG_DICT_SORT_VALUES, "preagg_dict_sort_values", "unsorted image values sorted to build preaggregate dictionaries") \
	X(CHECKS_INCOMPLETE, "checks_incomplete", "Format 2.0 relations whose sift.check left a pass out, which its NOTICE names: a check with no problem row is complete only when this did not grow")
typedef enum SiftStat
{
#define SIFT_STAT_ID(id, name, text) SIFT_STAT_##id,
	SIFT_STATS(SIFT_STAT_ID)
#undef SIFT_STAT_ID
	SIFT_STAT_COUNT
} SiftStat;
extern int64 sift_stat_v[SIFT_STAT_COUNT];
extern void sift_stats_share(SiftStat s, int64 n);
static inline void
sift_stat_add(SiftStat s, int64 n)
{
	sift_stat_v[s] += n;
	sift_stats_share(s, n);
}
extern void sift_stats_index_advice(Oid rel, const char *slug, int64 units, const char *ddl);
#define AGGW_NAN		PG_INT64_MIN
extern _Noreturn void sift_agg_wide_overflow(void);
static inline bool
acc_wide_is_nan(const AggAcc *a)
{
	return a->aux == AGGW_NAN;
}
static inline void
acc_wide_set_nan(AggAcc *a)
{
	a->aux = AGGW_NAN;
}
static inline void
acc_wide_add(AggAcc *a, uint64 l0, uint64 l1, int64 l2)
{
	const unsigned __int128 lo = ((unsigned __int128) (uint64) a->v1 << 64) | a->v0;
	const unsigned __int128 sum = lo + (((unsigned __int128) l1 << 64) | l0);
	int64		top;
	if (acc_wide_is_nan(a))
		return;
	if (__builtin_add_overflow(a->aux, l2, &top) || __builtin_add_overflow(top, (int64) (sum < lo), &top) || top == AGGW_NAN)
		sift_agg_wide_overflow();
	a->v0 = (uint64) sum;
	a->v1 = (int64) (sum >> 64);
	a->aux = top;
}
static inline void
acc_wide_add_i64(AggAcc *a, int64 x)
{
	acc_wide_add(a, (uint64) x, (uint64) (x >> 63), x >> 63);
}
static inline void
acc_wide_add_i128(AggAcc *a, SiftI128 x)
{
	acc_wide_add(a, x.lo, (uint64) x.hi, x.hi >> 63);
}
static inline void
acc_wide_combine(AggAcc *d, const AggAcc *s)
{
	d->n += s->n;
	if (acc_wide_is_nan(s))
		acc_wide_set_nan(d);
	else
		acc_wide_add(d, s->v0, (uint64) s->v1, s->aux);
}
extern void sift_pg_propagate_params(PlanState *child, Bitmapset *params);
extern bool sift_pg_expr_nonstrict(Node *expr);
#include "access/attnum.h"
#define SIFT_AGG_FIRST_MAX_COLS	32
typedef struct SiftAggFirstKeys
{
	int			nkey;
	AttrNumber	key_att[SIFT_AGG_FIRST_MAX_COLS];
	Oid			key_eqop[SIFT_AGG_FIRST_MAX_COLS];
	Oid			key_coll[SIFT_AGG_FIRST_MAX_COLS];
	Oid			key_sortop[SIFT_AGG_FIRST_MAX_COLS];
	bool		key_nulls_first[SIFT_AGG_FIRST_MAX_COLS];
	int			nord;
	AttrNumber	ord_att[SIFT_AGG_FIRST_MAX_COLS];
	Oid			ord_sortop[SIFT_AGG_FIRST_MAX_COLS];
	Oid			ord_coll[SIFT_AGG_FIRST_MAX_COLS];
	bool		ord_nulls_first[SIFT_AGG_FIRST_MAX_COLS];
	int			nsort;
	AttrNumber	sort_att[SIFT_AGG_FIRST_MAX_COLS];
	Oid			sort_op[SIFT_AGG_FIRST_MAX_COLS];
	Oid			sort_coll[SIFT_AGG_FIRST_MAX_COLS];
	bool		sort_nulls_first[SIFT_AGG_FIRST_MAX_COLS];
} SiftAggFirstKeys;
extern PGDLLIMPORT const CustomScanMethods sift_agg_first_plan_methods;
extern void sift_agg_first_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
#include "access/tupdesc.h"
#include "utils/sortsupport.h"
#include "varatt.h"
typedef struct SiftBlockSort SiftBlockSort;
typedef int (*SiftBsRawCmp) (const uint8 *a, uint32 alen, uint64 ak0,
							 const uint8 *b, uint32 blen, uint64 bk0, void *arg);
/*
 * Raw-byte block sort: stores caller-formatted records with a 64-bit leading key k0.
 * If parallel_safe is true, in-memory runs sort in parallel on sift_par_pool threads.
 * bound > 0 keeps only the top `bound` rows (in-memory pruning + run truncation).
 */
extern SiftBlockSort *sift_bsort_begin_raw(MemoryContext parent, uint64 budget, int64 bound,
										   bool random_access, bool parallel_safe,
										   SiftBsRawCmp cmp, void *cmp_arg);
extern void sift_bsort_put_raw(SiftBlockSort *s, uint64 k0, const void *data, uint32 len);
extern bool sift_bsort_next_raw(SiftBlockSort *s, const uint8 **out, uint32 *out_len);
/*
 * PostgreSQL TupleDesc / SortSupport block sort: stores compact MinimalTuples in the block
 * arena and caches by-value leading key k0 in the 24-byte index entry to avoid tuple deforming.
 */
extern SiftBlockSort *sift_bsort_begin_tuple(MemoryContext parent, TupleDesc desc, int nkeys,
											 const AttrNumber *attnos, const Oid *sortops,
											 const Oid *collations, const bool *nulls_first,
											 uint64 budget, int64 bound, bool random_access);
extern void sift_bsort_put_slot(SiftBlockSort *s, TupleTableSlot *slot);
extern bool sift_bsort_get_slot(SiftBlockSort *s, bool forward, TupleTableSlot *slot);
extern void sift_bsort_finish(SiftBlockSort *s);
extern bool sift_bsort_skip(SiftBlockSort *s, int64 n);
extern void sift_bsort_rescan(SiftBlockSort *s);
extern void sift_bsort_mark(SiftBlockSort *s);
extern void sift_bsort_restore(SiftBlockSort *s);
extern void sift_bsort_end(SiftBlockSort *s);
extern bool sift_bsort_spilled(const SiftBlockSort *s);
extern uint64 sift_bsort_nrows(const SiftBlockSort *s);
extern uint64 sift_bsort_spilled_bytes(const SiftBlockSort *s);
typedef enum SiftCutKind
{
	SIFT_CUT_NONE,
	SIFT_CUT_ROWS,				/* the first n inputs */
	SIFT_CUT_RANK,				/* the inputs of rank <= n */
	SIFT_CUT_DENSE				/* the inputs of dense_rank <= n */
} SiftCutKind;
typedef struct SiftCut
{
	SiftCutKind kind;
	int32		n;
} SiftCut;
extern void sift_agg_cut_mark(Aggref *a, SiftCut cut);
extern void sift_agg_cut_desc(StringInfo buf, const Aggref *a);
extern void sift_agg_rank_sorts(PlannedStmt *stmt);
extern PGDLLIMPORT const CustomScanMethods sift_agg_rank_plan_methods;
typedef enum RankKeyKind
{
	RK_RANKED = 0,
	RK_DIRECT_I32,
	RK_DIRECT_I64,
	RK_DIRECT_U64,
	RK_RAW
} RankKeyKind;
#endif	/* SIFT_AGG_FFI_H */
