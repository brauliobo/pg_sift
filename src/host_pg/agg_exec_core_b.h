/* host_pg/agg_exec_core_b.h - shared PG leaf dispatcher types for Wave-32 Slice 5B. */
#ifndef SIFT_HOST_PG_AGG_EXEC_CORE_B_H
#define SIFT_HOST_PG_AGG_EXEC_CORE_B_H

#include "postgres.h"
#include "access/table.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_authid_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "executor/nodeAgg.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "port/atomics.h"
#include "rewrite/rewriteManip.h"
#include "utils/acl.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/float.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/partcache.h"
#include "utils/pg_locale.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/syscache.h"
#include "utils/tuplestore.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/agg.h"
#include "agg/col_scan.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/dictseen.h"
#include "agg/distinct/u64.h"
#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/expr/pg.h"
#include "agg/fifo.h"
#include "agg/filter/pg.h"
#include "agg/gen/gen.h"
#include "agg/group/int.h"
#include "agg/ht/rec.h"
#include "agg/ht/spill.h"
#include "agg/part_prune.h"
#include "agg/pg_exec.h"
#include "agg/pipe_int.h"
#include "agg/plan/ast.h"
#include "agg/plan/pg_hooks.h"
#include "agg/plan/shape.h"
#include "agg/plan/unnest.h"
#include "agg/plan_id.h"
#include "agg/qual/bqual.h"
#include "agg/qual/pg.h"
#include "agg/qual/qual.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/sip_int.h"
#include "agg/source_rel.h"
#include "agg/stats.h"
#include "agg/stream.h"
#include "agg/topn/tourn.h"
#include "agg/two/exec_int.h"
#include "agg/unnest/cells_two.h"
#include "agg/vexpr/cal.h"
#include "agg/vexpr/ext.h"
#include "agg/win/datebin_pg.h"
#include "col/hll.h"
#include "core/cpu.h"
#include "core/float4.h"
#include "core/int_key.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/progress.h"
#include "core/shm/dsmreg.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"

typedef struct SiftCoreBArgs {
	void	   *p0, *p1, *p2, *p3, *p4;
	int64		i0, i1;
	uint64		u0, u1, u2;
	double		d0, d1;
	bool		b0, b1;
} SiftCoreBArgs;
typedef struct OwnedWrap {
	SiftRsOwned *own;
	void	   *rs;
} OwnedWrap;
typedef struct RecActC {
	uint32		action;
	bool		has_merge;
	SiftAggSlot64 *slot;
	uint8	   *dst_ext;
	const uint8 *src_ext;
	SiftAggSlot64 src_slot;
} RecActC;
typedef struct VexprExtReq {
	MemoryContext cxt, *batch_cxt;
	SiftVec    *d;
	uint64	   *valid;
	const SiftVec *src_a, *src_b, *reg_a, *reg_b;
	SiftVec    *regs;
	bool	   *own;
	uint64	   (*valid_all)[SIFT_VEC_WORDS];
	uint8	   *bufs, *scratch;
	size_t		reg_bytes;
	const SiftVecOp *op;
	const uint64 *act_v;
	uint64	   *dst_v, *dst_k;
	const uint64 *chk;
	Fail	   *fail;
	uint32		act;
	uint16		n;
} VexprExtReq;
typedef struct CohortPrepReq {
	TwoState   *st;
	SiftTwoSharedArm *sarms;
	TwoFold    *fold;
	TwoHash    *hash;
	SiftTwoCoverage *cov;
	SiftTwoExtPlan *plans;
	SiftAggState *ist0, *ist_a;
	CustomScanState *css_a;
	int			arm, idx, pair_a0, pair_a1;
	bool		disj, cohort_stream_ok, has_pair, share_star, fold_was_null;
} CohortPrepReq;
typedef struct CohortFinReq {
	TwoState   *st;
	SiftTwoSharedArm *sarms;
	SubqueryScanState *sub_a;
	CustomScanState *css_a;
	SiftAggState *ist_a;
	TwoHash    *hash;
	TwoFold    *afold;
	MemoryContext icx;
	List	   *cohort_arms, *cohort_ids, *stream_arms, *stream_ids;
	int			idx;
	uint64		grans0;
	bool		handled, needs_stream, has_l0, used_fallback, disj;
} CohortFinReq;
typedef struct ExplainStateSnap {
	const SiftAggSpec *spec;
	const SiftAggScanStats *stats;
	PlanState  *fallback;
	SiftAggParNode *par;
	SiftAggRows *rows;
	SiftAggTopKRun *topk;
	SiftAggGroup *group;
	SiftAggOrder *order;
	SiftAggStarRun *star;
	uint64		exec_budget_total, exec_budget_peak;
	const uint64 *exec_budget_comp_peak;
	TupleDesc	src0_desc;
	const SiftAggSpec *src0_spec;
	int			nsources, eflags;
	uint32		star_passes, star_shared;
	bool		star_multipass, analyze, verbose, par_ran;
	uint64		par_heap_reread_rows, par_topk_dropped;
} ExplainStateSnap;
struct SiftAggKeyExpr {
	SiftAggPgExpr *x;
	int			nin, col[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
};
typedef struct PruneLevel {
	const PartitionedRelPruneInfo *pi;
	PartitionKey key;
	PartitionDesc desc;
	List	   *steps;
	PartitionPruneContext cx;
	bool		reinit_exprs;
} PruneLevel;
typedef struct PruneKeepCx {
	MemoryContext prune_cxt, scratch, old;
	Const	   *slot;
	Datum	   *values;
	bool	   *nulls;
	int			n;
	Bitmapset  *keep;
} PruneKeepCx;
typedef struct SipEmitReq {
	AttrNumber *attnos;
	Datum	   *fvals;
	bool	   *fnull;
	int		   *slots;
	SiftAggInCol *cols;
	uint64	   *fetches;
	int			nattrs;
} SipEmitReq;
typedef struct RsCScanState {
	CustomScanState css;
	void	   *rs;
} RsCScanState;
typedef struct ApproxHash {
	int			kind;
	Oid			collid;
	FmgrInfo	fn;
} ApproxHash;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) StatsShard {
	pg_atomic_uint64 stat[SIFT_STAT_COUNT];
	pg_atomic_uint64 refused[AGG_REFUSE_COUNT];
	pg_atomic_uint64 limit[SIFT_LIM_COUNT];
} StatsShard;
typedef struct SharedStats {
	StatsShard	shard[32];
} SharedStats;
StaticAssertDecl(sizeof(StatsShard) % PG_CACHE_LINE_SIZE == 0, "StatsShard aligned");

extern Plan *sift_col_scan_plan_path_rs(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);
extern void sift_col_scan_begin_rs(CustomScanState *node, EState *estate, int eflags);
extern TupleTableSlot *sift_col_scan_next_rs(ScanState *ss);
extern void sift_col_scan_end_rs(CustomScanState *node);
extern void sift_col_scan_rescan_rs(CustomScanState *node);
extern void sift_col_scan_explain_rs(CustomScanState *node, List *ancestors, ExplainState *es);
extern Plan *sift_agg_stream_plan_path_rs(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);
extern void sift_stream_begin_rs(CustomScanState *node, EState *estate, int eflags);
extern TupleTableSlot *sift_stream_next_rs(ScanState *ss);
extern void sift_stream_end_rs(CustomScanState *node);
extern void sift_stream_rescan_rs(CustomScanState *node);
extern void sift_stream_explain_rs(CustomScanState *node, List *ancestors, ExplainState *es);
extern SiftStatus sift_rs_sql_stats_rows(FunctionCallInfo fcinfo, bool local, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_stats_reset(SiftErrBuf *err);
extern SiftStatus sift_rs_sql_col_rollup_misses(FunctionCallInfo fcinfo, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_suggest_indexes(FunctionCallInfo fcinfo, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_approx_trans(FunctionCallInfo fcinfo, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_approx_combine(FunctionCallInfo fcinfo, uint64 *out, bool *isnull_out, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_approx_serial(FunctionCallInfo fcinfo, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_approx_deserial(FunctionCallInfo fcinfo, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_sql_approx_final(FunctionCallInfo fcinfo, int64 *out, SiftErrBuf *err);
extern Datum sift_approx_trans(PG_FUNCTION_ARGS);
extern void *sift_host_current_mcxt(void);
extern void *sift_host_alloc_huge(void *cx, size_t bytes, size_t align, bool zero, SiftErrBuf *err);
extern void *sift_host_realloc_huge(void *ptr, size_t new_bytes, SiftErrBuf *err);
extern void sift_host_mem_release_os(uint64_t bytes);
extern int	sift_host_numeric_cmp(uintptr_t a, uintptr_t b);
extern uint32_t sift_host_numeric_hash(uintptr_t a);
extern bool sift_par_host_ordering_desc(Oid sortop);
extern int	sift_pg_qual_var_count(List *indexqual, List *vqual);
extern SiftStatus sift_cb_osa_round(void *ctx, uint32 op, uint64 a, uint64 b, int64 c, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_col_scan_pg_cb(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err);
extern SiftHll *sift_host_approx_ensure_acc(AggGenAgg *ga, AggAcc *acc);
extern Oid	sift_host_approx_arg0_typid(const AggGenAgg *ga);
extern void sift_cb_pipe_invoke_sink(const void *sink, void *arg, SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
extern SiftStatus sift_cb_core_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_two_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_explain_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_pipe_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_prune_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_scan_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftStatus sift_cb_sql_stream_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);

#endif
