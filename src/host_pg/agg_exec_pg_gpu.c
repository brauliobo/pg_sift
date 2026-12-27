/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/filter/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/gpu/scan.h"
#include "agg/order/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "core/bounds.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/ffi_pg.h"
typedef struct CGpuAccSlot
{
	int64 n;
	uint64 v0;
	int64 v1;
} CGpuAccSlot;
static void (*gpu_dsm_cb)(void *, size_t) = NULL;
static void
gpu_dsm_init_tramp(SIFT_DSM_INIT_ARGS)
{
	(void)(gpu_dsm_cb ? (gpu_dsm_cb(ptr, 0), 0) : 0);
}
static char *
sift_gpu_stage(SiftGpuShm *shm, int slot)
{
	return (char *)shm + TYPEALIGN(64, sizeof(SiftGpuShm)) + (Size)slot * SIFT_GPU_STAGE_BYTES;
}

extern SiftStatus sift_gpu_pg_format(Relation rel, bool table, SiftStoreSchema *schema, bool *supported,
									 const SiftGpuOps **gpu, double *rows, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_format(Relation rel, bool table, SiftStoreSchema *schema, bool *supported, const SiftGpuOps **gpu,
				   double *rows, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), table);
		SiftStoreStats stats;
		*supported = ops && ops->gpu && ops->schema(RelationGetRelid(rel), table, schema) &&
					 ops->stats(RelationGetRelid(rel), table, &stats);
		if (*supported)
		{
			*gpu = ops->gpu;
			*rows = stats.live_rows;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_strategy(uint64 op, uint64 family, int64 *strategy, int64 *negated,
									   SiftErrBuf *err);
SiftStatus
sift_gpu_pg_strategy(uint64 op, uint64 family, int64 *strategy, int64 *negated, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*strategy = get_op_opfamily_strategy(op, family);
		*negated = get_op_opfamily_strategy(get_negator(op), family);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_order(uint64 op, uint64 collation, bool *valid, bool *binary, int64 *strategy,
									SiftErrBuf *err);
SiftStatus
sift_gpu_pg_order(uint64 op, uint64 collation, bool *valid, bool *binary, int64 *strategy, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Oid family, type;
		SiftCmpStrategy cmp = 0;
		*valid = get_ordering_op_properties(op, &family, &type, &cmp);
		*binary = OidIsValid(collation) && sift_collate_is_c(collation);
		*strategy = cmp;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_plan(const SiftGpuQuery *q, MemoryContext ctx, SiftGpuPlan **plan,
								   SiftErrBuf *err);
SiftStatus
sift_gpu_pg_plan(const SiftGpuQuery *q, MemoryContext ctx, SiftGpuPlan **plan, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*plan = q->ops->plan(q, ctx);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_free(SiftGpuPlan *plan, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_free(SiftGpuPlan *plan, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		plan->ops->free(plan);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_keys(SiftGpuPlan *plan, SiftVkKey *keys, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_keys(SiftGpuPlan *plan, SiftVkKey *keys, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		plan->ops->keys(plan, keys);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_load(SiftGpuPlan *plan, uint64 start, uint64 max_group, uint64 limit,
								   const uint8 *resident, bool *ok, uint64 *end, const char **reason,
								   SiftErrBuf *err);
SiftStatus
sift_gpu_pg_load(SiftGpuPlan *plan, uint64 start, uint64 max_group, uint64 limit, const uint8 *resident,
				 bool *ok, uint64 *end, const char **reason, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		uint32 next = start;
		*ok = plan->ops->load(plan, start, max_group, limit, resident, &next, reason);
		*end = next;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_tab_key(SiftGpuPlan *plan, uint64 first, uint64 last, SiftVkTabKey *key,
									  SiftErrBuf *err);
SiftStatus
sift_gpu_pg_tab_key(SiftGpuPlan *plan, uint64 first, uint64 last, SiftVkTabKey *key, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		plan->ops->tab_key(plan, first, last, key);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_unload(SiftGpuPlan *plan, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_unload(SiftGpuPlan *plan, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		plan->ops->unload(plan);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_locate(SiftGpuPlan *plan, uint64 index, uint64 *pid, uint64 *generation,
									 uint64 *group, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_locate(SiftGpuPlan *plan, uint64 index, uint64 *pid, uint64 *generation, uint64 *group,
				   SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		uint32 id = 0, g = 0;
		plan->ops->locate(plan, index, &id, generation, &g);
		*pid = id;
		*group = g;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_units(const SiftGpuQuery *q, const SiftGpuPlan *plan, MemoryContext ctx,
									SiftGpuUnits **units, const char **reason, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_units(const SiftGpuQuery *q, const SiftGpuPlan *plan, MemoryContext ctx, SiftGpuUnits **units,
				  const char **reason, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*units = sift_gpu_units(q, plan, ctx, reason);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_fold(const SiftGpuQuery *q, const SiftGpuPlan *plan, const SiftGpuUnits *units,
								   const SiftGpuUnit *unit, const int64 *keys, const CGpuAccSlot *accs,
								   uint64 nulls, uint32 count, uint32 row, const SiftGpuEmit *emit,
								   MemoryContext ctx, TupleDesc desc, SiftAggGroup **group, bool interrupts,
								   SiftErrBuf *err);
SiftStatus
sift_gpu_pg_fold(const SiftGpuQuery *q, const SiftGpuPlan *plan, const SiftGpuUnits *units,
				 const SiftGpuUnit *unit, const int64 *keys, const CGpuAccSlot *accs, uint64 nulls,
				 uint32 count, uint32 row, const SiftGpuEmit *emit, MemoryContext ctx, TupleDesc desc,
				 SiftAggGroup **group, bool interrupts, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftAggGroup *g = *group;
		SiftAggAccIn in[SIFT_VK_MAXAGGS];
		SiftAggStrIn str[SIFT_VK_MAXKEYS];
		if (!g)
			g = sift_agg_group_new(q->spec, ctx, desc);
		for (uint32 i = 0; i < count; i++)
			in[i] = (SiftAggAccIn){.n = accs[i].n, .v0 = accs[i].v0, .v1 = accs[i].v1};
		sift_agg_group_fold_rec(
			g, keys, sift_gpu_key_strings(q, plan, units, unit, row, emit->key_slot, keys, nulls, str), nulls,
			in);
		if (interrupts)
			CHECK_FOR_INTERRUPTS();
		*group = g;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_group_new(const SiftAggSpec *spec, MemoryContext ctx, TupleDesc desc,
										SiftAggGroup **group, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_group_new(const SiftAggSpec *spec, MemoryContext ctx, TupleDesc desc, SiftAggGroup **group,
					  SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*group = sift_agg_group_new(spec, ctx, desc);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_group_free(SiftAggGroup *group, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_group_free(SiftAggGroup *group, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_agg_group_free(group);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_warn(const char *message, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_warn(const char *message, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ereport(WARNING, (errmsg("sift.gpu: %s; the scan runs on the CPU", message)));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_error(const char *message, uint64 code, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_error(const char *message, uint64 code, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ereport(ERROR, (errcode(code == 2	? ERRCODE_DIVISION_BY_ZERO
								: code == 3 ? ERRCODE_DATETIME_VALUE_OUT_OF_RANGE
											: ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg("%s", message)));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_log(const char *message, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_log(const char *message, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ereport(LOG, (errmsg("sift: GPU worker: %s", message)));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_attach(void *init, void **shm, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_attach(void *init, void **shm, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		gpu_dsm_cb = (void (*)(void *, size_t))init;
		*shm = sift_dsm_try(SIFT_GPU_SHM_NAME, SIFT_GPU_SHM_BYTES, gpu_dsm_init_tramp);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_find(void **shm, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_find(void **shm, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*shm = sift_dsm_find(SIFT_GPU_SHM_NAME, NULL);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_register(const void *extra, uint64 bytes, bool *started, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_register(const void *extra, uint64 bytes, bool *started, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS,
							   .bgw_start_time = BgWorkerStart_ConsistentState,
							   .bgw_restart_time = BGW_NEVER_RESTART,
							   .bgw_notify_pid = MyProcPid,
							   .bgw_library_name = "pg_sift",
							   .bgw_function_name = "sift_gpu_worker_main",
							   .bgw_name = "sift gpu worker",
							   .bgw_type = "sift gpu"};
		BackgroundWorkerHandle *h;
		pid_t pid;
		memcpy(bw.bgw_extra, extra, bytes);
		sift_bgw_stamp_build(&bw);
		*started = RegisterDynamicBackgroundWorker(&bw, &h) &&
				   WaitForBackgroundWorkerStartup(h, &pid) == BGWH_STARTED;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_reset(void);
SiftStatus
sift_gpu_pg_reset(void)
{
	ResetLatch(MyLatch);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_wait(int64 timeout, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_wait(int64 timeout, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(void)WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, timeout, PG_WAIT_EXTENSION);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_wait_reset(int64 timeout, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_wait_reset(int64 timeout, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(void)WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, timeout, PG_WAIT_EXTENSION);
		ResetLatch(MyLatch);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_now(int64 *now);
SiftStatus
sift_gpu_pg_now(int64 *now)
{
	*now = GetCurrentTimestamp();
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_cancelled(int64 die_only, bool *cancelled);
SiftStatus
sift_gpu_pg_cancelled(int64 die_only, bool *cancelled)
{
	*cancelled = ProcDiePending || (!die_only && QueryCancelPending);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_idle(SiftGpuShm *shm, uint64 mask);
SiftStatus
sift_gpu_pg_idle(SiftGpuShm *shm, uint64 mask)
{
	const Size pg = sysconf(_SC_PAGESIZE);
	for (int i = 0; i < SIFT_GPU_SLOTS; i++)
		if ((mask >> i) & 1)
			(void)madvise((void *)TYPEALIGN(pg, sift_gpu_stage(shm, i)), SIFT_GPU_STAGE_BYTES - pg,
						  MADV_DONTNEED);
	sift_mem_trim_os();
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_pid(uint64 *pid);
SiftStatus
sift_gpu_pg_pid(uint64 *pid)
{
	*pid = MyProcPid;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_worker(void *extra, uint64 bytes, uint64 *pid, int64 *number,
									 MemoryContext *ctx, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_worker(void *extra, uint64 bytes, uint64 *pid, int64 *number, MemoryContext *ctx, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_bgw_check_build();
		memcpy(extra, MyBgworkerEntry->bgw_extra, bytes);
		pqsignal(SIGTERM, die);
		BackgroundWorkerUnblockSignals();
		*pid = MyProcPid;
		*number = MyProcNumber;
		*ctx = CurrentMemoryContext;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_on_exit(void *fn, void *arg, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_on_exit(void *fn, void *arg, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_shm_register_before_exit((pg_on_exit_callback)fn, PointerGetDatum(arg));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_serve(MemoryContext ctx, void *callback, void *arg, SiftErrBuf *error,
									char **message, bool *failed);
SiftStatus
sift_gpu_pg_serve(MemoryContext ctx, void *callback, void *arg, SiftErrBuf *error, char **message,
				  bool *failed)
{
	MemoryContext old = MemoryContextSwitchTo(ctx);
	SiftStatus (*fn)(void *, SiftErrBuf *) = (SiftStatus (*)(void *, SiftErrBuf *))callback;
	SIFT_PG_TRY_QUIET();
	{
		*failed = fn(arg, error) != SIFT_STATUS_OK;
	}
	SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo(ctx);
		*message = CopyErrorData()->message;
		FlushErrorState();
		*failed = true;
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(old);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_exit(int64 code);
SiftStatus
sift_gpu_pg_exit(int64 code)
{
	proc_exit(code);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_release(MemoryContext old, MemoryContext ctx, bool trim, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_release(MemoryContext old, MemoryContext ctx, bool trim, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (old)
			MemoryContextSwitchTo(old);
		if (trim)
			sift_mem_release_os(MemoryContextMemAllocated(ctx, true));
		MemoryContextDelete(ctx);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_own(MemoryContext ctx, void *ptr, void *release, SiftErrBuf *err);
SiftStatus
sift_gpu_pg_own(MemoryContext ctx, void *ptr, void *release, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(void)sift_rs_own(ctx, ptr, (void (*)(void *))release);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_topn(const SiftAggTopNSpec *spec, int64 *keys, int64 *att, bool *ties,
								   bool *desc, bool *nulls, uint64 *type, uint64 *rows);
SiftStatus
sift_gpu_pg_topn(const SiftAggTopNSpec *spec, int64 *keys, int64 *att, bool *ties, bool *desc, bool *nulls,
				 uint64 *type, uint64 *rows)
{
	*keys = spec->nkeys;
	*att = spec->key[0].attno;
	*ties = spec->with_ties;
	*desc = spec->order[0].desc;
	*nulls = spec->order[0].nulls_first;
	*type = spec->key[0].typid;
	*rows = spec->rows;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_predicate(const Node *node, bool *valid, const Var **var, int64 *att,
										uint64 *value, bool *any, uint64 *op, uint64 *collation, uint64 *type,
										uint64 *constant);
SiftStatus
sift_gpu_pg_predicate(const Node *node, bool *valid, const Var **var, int64 *att, uint64 *value, bool *any,
					  uint64 *op, uint64 *collation, uint64 *type, uint64 *constant)
{
	bool array = IsA(node, ScalarArrayOpExpr);
	const List *args = array ? ((const ScalarArrayOpExpr *)node)->args : ((const OpExpr *)node)->args;
	*valid = list_length(args) == 2 && IsA(linitial(args), Var) && IsA(lsecond(args), Const) &&
			 !((const Const *)lsecond(args))->constisnull;
	if (*valid)
	{
		const Var *v = linitial(args);
		const Const *k = lsecond(args);
		*var = v;
		*att = v->varattno;
		*value = k->constvalue;
		*any = array && ((const ScalarArrayOpExpr *)node)->useOr;
		*op = array ? ((const ScalarArrayOpExpr *)node)->opno : ((const OpExpr *)node)->opno;
		*collation = array ? InvalidOid : ((const OpExpr *)node)->inputcollid;
		*type = v->vartype;
		*constant = k->consttype;
	}
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_null_test(const NullTest *test, bool *valid, Expr **var, int64 *att,
										uint64 *type, bool *is_null);
SiftStatus
sift_gpu_pg_null_test(const NullTest *test, bool *valid, Expr **var, int64 *att, uint64 *type, bool *is_null)
{
	*valid = IsA(test->arg, Var);
	if (*valid)
	{
		*var = test->arg;
		*att = ((const Var *)test->arg)->varattno;
		*type = ((const Var *)test->arg)->vartype;
		*is_null = test->nulltesttype == IS_NULL;
	}
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_elements(uint64 value, uint64 *type, Datum **elems, bool **nulls, int64 *count,
									   SiftErrBuf *err);
SiftStatus
sift_gpu_pg_elements(uint64 value, uint64 *type, Datum **elems, bool **nulls, int64 *count, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ArrayType *arr = DatumGetArrayTypeP(value);
		int n = 0;
		*type = ARR_ELEMTYPE(arr);
		sift_agg_array_elems(arr, elems, nulls, &n);
		*count = n;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_gpu_pg_family(Relation rel, int64 index, uint64 *family);
SiftStatus
sift_gpu_pg_family(Relation rel, int64 index, uint64 *family)
{
	*family = rel->rd_opfamily[index - 1];
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_gpu_pg_tag(const Node *node, int64 *tag);
SiftStatus
sift_gpu_pg_tag(const Node *node, int64 *tag)
{
	*tag = IsA(node, ScalarArrayOpExpr) ? 1 : IsA(node, OpExpr) ? 2 : IsA(node, NullTest) ? 3 : 0;
	return SIFT_STATUS_OK;
}

extern uint32 sift_gpu_pg_cursor(const EState *es, int eflags);
uint32
sift_gpu_pg_cursor(const EState *es, int eflags)
{
	bool pv = PortalIsValid(ActivePortal);
	return (agg_eflags_rescannable(eflags) ? 1U : 0U) |
		   (es && agg_eflags_rescannable(es->es_top_eflags) ? 2U : 0U) | (pv ? 4U : 0U) |
		   (pv && (!es || (ActivePortal->queryDesc && ActivePortal->queryDesc->estate == es)) ? 8U : 0U) |
		   (pv && ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ? 16U : 0U) |
		   (pv && ActivePortal->name && ActivePortal->name[0] ? 32U : 0U) |
		   (pv && (ActivePortal->cursorOptions &
				   (CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD | CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY))
				? 64U
				: 0U);
}
