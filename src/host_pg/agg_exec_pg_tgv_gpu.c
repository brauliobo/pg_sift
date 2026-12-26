/*
 * host_pg/agg_exec_pg_tgv_gpu.c - thin PG C-API leaf primitives for Wave-32
 * Slice 4 (GPU GUCs/bgworker/scan leaves and fuse safety callbacks).
 */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include "utils/timestamp.h"
#include <math.h>
#include <signal.h>
#include <sys/mman.h>
#include <unistd.h>
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "postmaster/bgworker.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/lsyscache.h"
#include "utils/wait_event.h"
#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/exec/int.h"
#include "agg/expr/pg.h"
#include "agg/fuse/keys.h"
#include "agg/fuse/safety_int.h"
#include "agg/gpu.h"
#include "agg/gpu/dict.h"
#include "agg/gpu/emit.h"
#include "agg/gpu/shm.h"
#include "agg/gpu/slot.h"
#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "agg/topn/topn.h"
#include "core/build_guard.h"
#include "core/collation.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "host_pg/ffi_pg.h"

typedef struct TgvIo
{
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		f[2];
	bool		b[6];
} TgvIo;

typedef struct CFuseIo
{
	const void *p[4];
	int64		i[4];
	uint32		u[4];
	bool		b[4];
} CFuseIo;

typedef struct FuseCtx
{
	const SiftAggSpec *spec;
	const SiftAggScanSrc *sources, *fact;
	PlanState  *arm;
	EState	   *estate;
	const Plan *arm_plan;
	int			eflags;
} FuseCtx;

typedef struct CGpuAccSlot
{
	int64		n;
	uint64		v0;
	int64		v1;
} CGpuAccSlot;

extern bool sift_tgv_gpu_built(void);
extern SiftStatus sift_tgv_gpu_op(uint32 op, TgvIo *io, SiftErrBuf *err);
extern SiftStatus sift_tgv_fuse_cb(int op, const void *vctx, void *vio, SiftErrBuf *err);
extern void sift_tgv_gpu_worker_main(void);


static const struct config_enum_entry gpu_mode_options[] = {
	{"off", SIFT_GPU_OFF, false}, {"auto", SIFT_GPU_AUTO, false}, {"on", SIFT_GPU_ON, false},
	{"true", SIFT_GPU_ON, true}, {"false", SIFT_GPU_OFF, true}, {NULL, 0, false}
};
int			sift_gpu_mode = SIFT_GPU_OFF, sift_gpu_min_rows = 1000000, sift_gpu_cache_mb = 256;
char	   *sift_gpu_device = NULL;

void
sift_gpu_agg_init_gucs(void)
{
	DefineCustomEnumVariable("sift.gpu", "Runs aggregates and top-N scans on a Vulkan device: off, auto (when it is cheaper) or on.", "A build without Vulkan (make VULKAN=1) runs on the CPU.", &sift_gpu_mode, SIFT_GPU_OFF, gpu_mode_options, PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.gpu_min_rows", "Rows below which sift.gpu = auto runs on the CPU without asking what the device would cost.", NULL, &sift_gpu_min_rows, 1000000, 0, INT_MAX, PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomStringVariable("sift.gpu_device", "The Vulkan device sift.gpu uses: its index, a PCI bus and device (BB:DD), or a part of its name. Empty: the best one.", NULL, &sift_gpu_device, "", PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.gpu_cache_mb", "Device memory, in MB, for the decoded column chunks that stay on the Vulkan device between queries (shared by the server).", NULL, &sift_gpu_cache_mb, 256, 16, 1 << 20, PGC_SUSET, GUC_UNIT_MB, NULL, NULL, NULL);
}

bool
sift_tgv_gpu_built(void)
{
#ifdef SIFT_VULKAN
	return true;
#else
	return false;
#endif
}

PGDLLEXPORT void
sift_gpu_worker_main(pg_attribute_unused() Datum main_arg)
{
	sift_tgv_gpu_worker_main();
}

static void (*gpu_dsm_cb) (void *, size_t) = NULL;
static void
gpu_dsm_init_tramp(SIFT_DSM_INIT_ARGS)
{
	if (gpu_dsm_cb)
		gpu_dsm_cb(ptr, 0);
}

static void
tgv_gpu_serve_try_fn(TgvIo *io)
{
	MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
	SiftStatus	(*fn) (void *, SiftErrBuf *) = (SiftStatus (*) (void *, SiftErrBuf *)) io->p[1];

	SIFT_PG_TRY_QUIET();
	{
		io->b[0] = fn(io->p[2], (SiftErrBuf *) io->p[3]) != SIFT_STATUS_OK;
	}
	SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo((MemoryContext) io->p[0]);
		io->p[4] = CopyErrorData()->message;
		FlushErrorState();
		io->b[0] = true;
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(old);
}

SiftStatus
sift_tgv_gpu_op(uint32 op, TgvIo *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	if (op == 14)
	{
		io->i[0] = GetCurrentTimestamp();
		return SIFT_STATUS_OK;
	}
	if (op == 15)
	{
		io->b[0] = io->i[0] == 0 ? (QueryCancelPending || ProcDiePending) : ProcDiePending;
		return SIFT_STATUS_OK;
	}
	if (op == 20)
		proc_exit((int) io->i[0]);
	SIFT_HOST_TRY(err, st)
	{
		switch (op)
		{
			case 1:
				{
					Relation	rel = (Relation) io->p[0];
					const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), io->b[0]);
					SiftStoreStats stats;

					io->b[1] = ops && ops->gpu && ops->schema(RelationGetRelid(rel), io->b[0], (SiftStoreSchema *) io->p[1]) && ops->stats(RelationGetRelid(rel), io->b[0], &stats);
					if (io->b[1])
					{
						io->p[2] = unconstify(SiftGpuOps *, ops->gpu);
						io->f[0] = stats.live_rows;
					}
				}
				break;
			case 2:
				SIFT_OUT2(io->i, get_op_opfamily_strategy((Oid) io->u[0], (Oid) io->u[1]), get_op_opfamily_strategy(get_negator((Oid) io->u[0]), (Oid) io->u[1]));
				break;
			case 3:
				{
					Oid			opf, opc;
					SiftCmpStrategy cmpt = 0;

					SIFT_OUT2(io->b, get_ordering_op_properties((Oid) io->u[0], &opf, &opc, &cmpt), OidIsValid((Oid) io->u[1]) && sift_collate_is_c((Oid) io->u[1]));
					io->i[0] = (int) cmpt;
				}
				break;
			case 4:
				{
					SiftGpuPlan *p = (SiftGpuPlan *) io->p[0];

					if (io->i[0] == 0)
						io->p[2] = ((const SiftGpuQuery *) io->p[0])->ops->plan((const SiftGpuQuery *) io->p[0], (MemoryContext) io->p[1]);
					else if (io->i[0] == 1)
						p->ops->free(p);
					else if (io->i[0] == 2)
						p->ops->keys(p, (SiftVkKey *) io->p[1]);
					else if (io->i[0] == 3)
					{
						uint32		g1 = (uint32) io->u[0];
						const char *why = NULL;

						io->b[0] = p->ops->load(p, (uint32) io->u[0], (uint32) io->u[1], io->u[2], (const uint8 *) io->p[1], &g1, &why);
						io->u[3] = g1;
						io->p[2] = unconstify(char *, why);
					}
					else if (io->i[0] == 4)
						p->ops->tab_key(p, (uint32) io->u[0], (uint32) io->u[1], (SiftVkTabKey *) io->p[1]);
					else if (io->i[0] == 5)
						p->ops->unload(p);
					else
					{
						uint32		pid = 0, g = 0;
						uint64		pgen = 0;

						p->ops->locate(p, (uint32) io->u[0], &pid, &pgen, &g);
						SIFT_OUT3(io->u + 1, pid, pgen, g);
					}
				}
				break;
			case 5:
				{
					const char *w = NULL;

					io->p[3] = sift_gpu_units((const SiftGpuQuery *) io->p[0], (const SiftGpuPlan *) io->p[1], (MemoryContext) io->p[2], &w);
					io->p[4] = unconstify(char *, w);
				}
				break;
			case 6:
				{
					const SiftGpuQuery *q = (const SiftGpuQuery *) io->p[0];
					SiftAggGroup *g = (SiftAggGroup *) (uintptr_t) io->i[0];
					SiftAggAccIn in[SIFT_VK_MAXAGGS];
					SiftAggStrIn str[SIFT_VK_MAXKEYS];
					const CGpuAccSlot *accs = (const CGpuAccSlot *) io->p[5];

					if (!g)
						g = sift_agg_group_new(q->spec, (MemoryContext) (uintptr_t) io->u[4], (TupleDesc) (uintptr_t) io->u[5]);
					for (uint32 i = 0; i < (uint32) io->u[1]; i++)
						in[i] = (SiftAggAccIn) {.n = accs[i].n, .v0 = accs[i].v0, .v1 = accs[i].v1};
					sift_agg_group_fold_rec(g, (const int64 *) io->p[4], sift_gpu_key_strings(q, (const SiftGpuPlan *) io->p[1], (const SiftGpuUnits *) io->p[2], (const SiftGpuUnit *) io->p[3], (uint32) io->u[2], ((const SiftGpuEmit *) (uintptr_t) io->u[3])->key_slot, (const int64 *) io->p[4], io->u[0], str), io->u[0], in);
					if (io->b[0])
						CHECK_FOR_INTERRUPTS();
					io->i[0] = (int64) (uintptr_t) g;
				}
				break;
			case 7:
				if (io->i[0] == 0)
					io->p[3] = sift_agg_group_new((const SiftAggSpec *) io->p[0], (MemoryContext) io->p[1], (TupleDesc) io->p[2]);
				else
					sift_agg_group_free((SiftAggGroup *) io->p[0]);
				break;
			case 8:
				ereport(WARNING, (errmsg("sift.gpu: %s; the scan runs on the CPU", (const char *) io->p[0])));
				break;
			case 9:
				ereport(ERROR, (errcode(io->u[0] == 2 ? ERRCODE_DIVISION_BY_ZERO : io->u[0] == 3 ? ERRCODE_DATETIME_VALUE_OUT_OF_RANGE : ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("%s", (const char *) io->p[0])));
				break;
			case 10:
				gpu_dsm_cb = (void (*) (void *, size_t)) io->p[0];
				io->p[1] = sift_dsm_try(SIFT_GPU_SHM_NAME, SIFT_GPU_SHM_BYTES, gpu_dsm_init_tramp);
				break;
			case 11:
				io->p[0] = sift_dsm_find(SIFT_GPU_SHM_NAME, NULL);
				break;
			case 12:
				{
					BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS, .bgw_start_time = BgWorkerStart_ConsistentState, .bgw_restart_time = BGW_NEVER_RESTART, .bgw_notify_pid = MyProcPid, .bgw_library_name = "pg_sift", .bgw_function_name = "sift_gpu_worker_main", .bgw_name = "sift gpu worker", .bgw_type = "sift gpu"};
					BackgroundWorkerHandle *h;
					pid_t		pid;

					memcpy(bw.bgw_extra, io->p[0], (size_t) io->u[0]);
					sift_bgw_stamp_build(&bw);
					io->b[0] = RegisterDynamicBackgroundWorker(&bw, &h) && WaitForBackgroundWorkerStartup(h, &pid) == BGWH_STARTED;
				}
				break;
			case 13:
				if (io->i[0] == 0)
					ResetLatch(MyLatch);
				else
				{
					(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (long) io->i[1], PG_WAIT_EXTENSION);
					if (io->i[0] == 2)
						ResetLatch(MyLatch);
				}
				break;
			case 16:
				{
					const Size	pg = sysconf(_SC_PAGESIZE);

					for (int i = 0; i < SIFT_GPU_SLOTS; i++)
						if ((io->u[0] >> i) & 1)
							(void) madvise((void *) TYPEALIGN(pg, sift_gpu_stage((SiftGpuShm *) io->p[0], i)), SIFT_GPU_STAGE_BYTES - pg, MADV_DONTNEED);
					sift_mem_trim_os();
				}
				break;
			case 17:
				if (io->i[0] == 0)
					io->u[0] = (uint32) MyProcPid;
				else if (io->i[0] == 1)
				{
					sift_bgw_check_build();
					memcpy(io->p[0], MyBgworkerEntry->bgw_extra, (size_t) io->u[0]);
					pqsignal(SIGTERM, die);
					BackgroundWorkerUnblockSignals();
					io->u[0] = (uint32) MyProcPid;
					io->i[1] = MyProcNumber;
					io->p[1] = CurrentMemoryContext;
				}
				else
					sift_shm_register_before_exit((pg_on_exit_callback) io->p[0], PointerGetDatum(io->p[1]));
				break;
			case 18:
				tgv_gpu_serve_try_fn(io);
				break;
			case 19:
				ereport(LOG, (errmsg("sift: GPU worker: %s", (const char *) io->p[0])));
				break;
			case 21:
				if (io->p[0])
					MemoryContextSwitchTo((MemoryContext) io->p[0]);
				if (io->b[0])
					sift_mem_release_os(MemoryContextMemAllocated((MemoryContext) io->p[1], true));
				MemoryContextDelete((MemoryContext) io->p[1]);
				break;
			case 22:
				(void) sift_rs_own((MemoryContext) io->p[0], io->p[1], (void (*) (void *)) io->p[2]);
				break;
			case 23:
				{
					const SiftAggTopNSpec *s = (const SiftAggTopNSpec *) io->p[0];

					SIFT_OUT2(io->i, s->nkeys, s->key[0].attno);
					SIFT_OUT3(io->b, s->with_ties, s->order[0].desc, s->order[0].nulls_first);
					SIFT_OUT2(io->u, s->key[0].typid, s->rows);
				}
				break;
			case 24:
				{
					const List *args = io->i[0] == 0 ? ((const OpExpr *) io->p[0])->args : ((const ScalarArrayOpExpr *) io->p[0])->args;

					io->b[0] = list_length(args) == 2 && IsA(linitial(args), Var) && IsA(lsecond(args), Const) && !((const Const *) lsecond(args))->constisnull;
					if (io->b[0])
					{
						const Var  *v = linitial(args);
						const Const *k = lsecond(args);

						io->p[1] = unconstify(Var *, v);
						io->i[1] = v->varattno;
						SIFT_OUT4(io->u, io->i[0] == 0 ? ((const OpExpr *) io->p[0])->opno : ((const ScalarArrayOpExpr *) io->p[0])->opno, io->i[0] == 0 ? ((const OpExpr *) io->p[0])->inputcollid : InvalidOid, v->vartype, k->consttype);
						io->u[4] = (uint64) k->constvalue;
						io->b[1] = io->i[0] == 1 && ((const ScalarArrayOpExpr *) io->p[0])->useOr;
					}
				}
				break;
			case 25:
				{
					const NullTest *nt = (const NullTest *) io->p[0];

					io->b[0] = IsA(nt->arg, Var);
					if (io->b[0])
					{
						io->p[1] = nt->arg;
						io->i[0] = ((const Var *) nt->arg)->varattno;
						io->u[0] = ((const Var *) nt->arg)->vartype;
						io->b[1] = nt->nulltesttype == IS_NULL;
					}
				}
				break;
			case 26:
				{
					ArrayType  *arr = DatumGetArrayTypeP((Datum) io->u[0]);
					Datum	   *el = NULL;
					bool	   *nl = NULL;
					int			n = 0;

					io->u[1] = ARR_ELEMTYPE(arr);
					sift_agg_array_elems(arr, &el, &nl, &n);
					SIFT_OUT2(io->p, el, nl);
					io->i[0] = n;
				}
				break;
			case 27:
				io->u[0] = ((Relation) io->p[0])->rd_opfamily[(int) io->i[0] - 1];
				break;
			case 28:
				io->i[0] = IsA(io->p[0], ScalarArrayOpExpr) ? 1 : IsA(io->p[0], OpExpr) ? 2 : IsA(io->p[0], NullTest) ? 3 : 0;
				break;
			case 29:
				{
					const EState *es = (const EState *) io->p[0];
					const bool	pv = PortalIsValid(ActivePortal);

					io->u[0] = (agg_eflags_rescannable((int) io->i[0]) ? 1U : 0U) | (es && agg_eflags_rescannable(es->es_top_eflags) ? 2U : 0U) | (pv ? 4U : 0U) |
						(pv && (!es || (ActivePortal->queryDesc && ActivePortal->queryDesc->estate == es)) ? 8U : 0U) |
						(pv && ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ? 16U : 0U) | (pv && ActivePortal->name && ActivePortal->name[0] ? 32U : 0U) |
						(pv && (ActivePortal->cursorOptions & (CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD | CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY)) ? 64U : 0U);
				}
				break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

static Bitmapset *
tgv_ints_to_bms(const int *v, int n)
{
	Bitmapset  *b = NULL;

	for (int i = 0; i < n; i++)
		b = bms_add_member(b, v[i]);
	return b;
}

static bool
tgv_gen_agg_raises(PlannerInfo *r, const Aggref *a, bool rv)
{
	const bool	bad = rv ? (sift_agg_fuse_expr_may_raise(r, (const Node *) a->args) || sift_agg_fuse_expr_may_raise(r, (const Node *) a->aggdirectargs) || sift_agg_fuse_expr_may_raise(r, (const Node *) a->aggfilter)) :
		(sift_agg_fuse_virtual_expr_may_raise(r, (const Node *) a->args) || sift_agg_fuse_virtual_expr_may_raise(r, (const Node *) a->aggdirectargs) || sift_agg_fuse_virtual_expr_may_raise(r, (const Node *) a->aggfilter));

	if (bad || agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_STRING_AGG_TEXT_TEXT || a->aggfnoid == F_STRING_AGG_BYTEA_BYTEA)
		return false;
	if ((a->aggfnoid == F_PERCENTILE_CONT_FLOAT8_FLOAT8 || a->aggfnoid == F_PERCENTILE_DISC_FLOAT8_ANYELEMENT) && a->aggkind == AGGKIND_ORDERED_SET && list_length(a->aggdirectargs) == 1)
	{
		const Const *c = linitial(a->aggdirectargs);

		if (IsA(c, Const) && !c->constisnull && c->consttype == FLOAT8OID && !isnan(DatumGetFloat8(c->constvalue)) && DatumGetFloat8(c->constvalue) >= 0.0 && DatumGetFloat8(c->constvalue) <= 1.0)
			return false;
	}
	return agg_aggref_raises(a);
}

SiftStatus
sift_tgv_fuse_cb(int op, const void *vctx, void *vio, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	CFuseIo    *io = (CFuseIo *) vio;

	SIFT_HOST_TRY(err, st)
	{
		const FuseCtx *cx = (const FuseCtx *) vctx;
		const SiftAggSpec *s = cx->spec;
		const SiftAggExt *x = s ? s->ext : NULL;

		switch (op)
		{
			case 0:
				{
					PlannerInfo *r = (PlannerInfo *) unconstify(void *, io->p[0]);
					const Node *nd = (const Node *) io->p[1];
					bool		bad = false, dr = false;

					if (io->i[0] == 0)
						bad = sift_agg_fuse_expr_may_raise(r, nd);
					else if (io->i[0] == 1)
						bad = sift_agg_fuse_virtual_expr_may_raise(r, nd);
					else if (io->i[0] == 3)
						foreach_node(Aggref, a, (const List *) nd)
							bad |= tgv_gen_agg_raises(r, a, io->b[0]);
					else if (io->i[0] == 4)
						foreach_ptr(List, tq, (const List *) nd)
						{
							bad |= sift_agg_fuse_expr_may_raise(r, (const Node *) lsecond(tq));
							foreach_ptr(List, ql, (const List *) linitial(tq))
								foreach_ptr(Node, q, ql)
									bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *) q) : q);
							foreach_ptr(List, al, (const List *) lthird(tq))
								foreach_ptr(Node, q, al)
									bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *) q) : q);
						}
					else if (io->i[0] == 5)
						foreach_ptr(Node, q, (const List *) nd)
							bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *) q) : q);
					else if (io->i[0] == 6)
						foreach_ptr(List, it, (const List *) nd)
						{
							if (linitial(it) && agg_planned_virtual_expr_may_raise_opt(r, linitial(it), true))
								bad = true;
							else if (sift_agg_fuse_virtual_expr_may_raise(r, linitial(it)))
								dr = true;
						}
					SIFT_OUT2(io->b, bad, dr);
				}
				break;
			case 1:
				{
					const List *oe = (const List *) io->p[0];
					const Node *ex = io->i[0] < list_length(oe) ? (const Node *) list_nth(oe, (int) io->i[0]) : NULL;
					const Oid	ty = ex ? exprType(ex) : (Oid) io->u[1];

					SIFT_OUT2(io->u + 1, OidIsValid(io->u[0]) ? get_opcode(io->u[0]) : InvalidOid, ty);
					io->b[0] = OidIsValid(ty) && agg_type_user_compared(ty);
				}
				break;
			case 2:
				io->b[0] = OidIsValid(s->relid) && sift_store_ops_for_oid(s->relid, s->is_table) != NULL;
				if (cx->arm)
				{
					PlanRaiseWalk w = {.estate = cx->arm->state, .planned = cx->arm->state ? cx->arm->state->es_plannedstmt : NULL};

					io->b[1] = sift_agg_fuse_session_dependent(cx->arm);
					io->b[2] = false;
					if (!io->b[1] && !s->may_raise && IsA(cx->arm->plan, CustomScan) && x)
						foreach_ptr(Plan, cp, ((const CustomScan *) cx->arm->plan)->custom_plans)
							io->b[2] |= sift_agg_fuse_plan_may_raise(&w, cp, 0);
					io->b[3] = w.planned != NULL;
					io->u[0] = sift_agg_fuse_cursor_exec(cx->arm->state, cx->eflags) ? 1U : 0U;
				}
				break;
			case 3:
				{
					SiftAggPgItem it;
					SiftAggCol *dst = (SiftAggCol *) unconstify(void *, io->p[0]);
					int			n = 0;

					sift_agg_pgexpr_item(s, &s->derive[io->i[0]], &it);
					for (int c = 0; c < it.nin && n < io->i[1]; c++)
						if (it.col[c].src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(it.col[c].attno))
							dst[n++] = sift_agg_spec_vatt_col(s, it.col[c].attno, it.col[c].typid, it.col[c].scale);
					io->i[0] = n;
				}
				break;
			case 4:
				{
					const int	si = (int) io->i[0];
					const SiftStoreOps *ops = si < 0 ? sift_store_ops_for_oid(s->relid, s->is_table) : cx->sources[si].ops;
					const bool	is_tbl = si < 0 ? s->is_table : (cx->sources[si].index == NULL);
					Relation	host = si < 0 ? relation_open(s->relid, AccessShareLock) : (cx->sources[si].index ? cx->sources[si].index : cx->sources[si].heap);
					Bitmapset  *f8b = tgv_ints_to_bms((const int *) io->p[0], (int) io->i[1]), *exb = tgv_ints_to_bms((const int *) io->p[1], (int) io->i[2]);
					const bool	not_cheap = si < 0 && ops->jsonb && ops->jsonb->paths_plan_cheap && !ops->jsonb->paths_plan_cheap(host, is_tbl);
					const bool	has_f8 = ops->jsonb && ops->jsonb->float8_paths_bounded;
					volatile bool f8_ok = true, ex_ok = true;

					if (!not_cheap)
					{
						const bool	cp = sift_col_plan_begin();

						PG_TRY();
						{
							if (f8b && has_f8)
								f8_ok = ops->jsonb->float8_paths_bounded(host, is_tbl, f8b, 0x1p400);
							if (exb && (!f8b || (has_f8 && f8_ok)))
								ex_ok = ops->jsonb && ops->jsonb->paths_exact && ops->jsonb->paths_exact(host, is_tbl, exb);
						}
						PG_FINALLY();
						{
							sift_col_plan_end(cp);
						}
						PG_END_TRY();
					}
					if (si < 0)
						relation_close(host, AccessShareLock);
					bms_free(f8b);
					bms_free(exb);
					SIFT_OUT4(io->b, not_cheap, has_f8, f8_ok, ex_ok);
				}
				break;
			case 5:
				{
					EState	   *es = cx->arm ? cx->arm->state : cx->estate;
					PlanRaiseWalk w = {.estate = es, .planned = es ? es->es_plannedstmt : NULL, .target_mask = (uint8) io->u[0]};

					io->b[0] = w.planned && sift_agg_fuse_plan_exec_unconditional(&w, w.planned->planTree, cx->arm ? cx->arm->plan : cx->arm_plan, (uint8) io->u[0], io->b[0]);
				}
				break;
			case 6:
				{
					const SiftAggScanSrc *f = cx->fact;

					io->b[0] = s->relid == RelationGetRelid(f->index ? f->index : f->heap) && s->is_table == (f->index == NULL) && f->ops->jsonb->recordset_exact && equal(x->elem_names, f->spec->ext->elem_names);
				}
				break;
			case 7:
				{
					Bitmapset  *paths = tgv_ints_to_bms((const int *) io->p[0], (int) io->i[0]);

					io->b[0] = cx->fact->ops->jsonb->recordset_exact(cx->fact->index ? cx->fact->index : cx->fact->heap, s->is_table, x->elem.group_leaf, paths);
					bms_free(paths);
				}
				break;
			case 8:
				SIFT_OUT2(io->p, cx->estate->es_plannedstmt->planTree, cx->arm_plan->extParam);
				break;
			case 9:
				{
					const Plan *p = (const Plan *) io->p[0];
					const List *kids = IsA(p, Append) ? ((const Append *) p)->appendplans : IsA(p, MergeAppend) ? ((const MergeAppend *) p)->mergeplans : IsA(p, CustomScan) ? ((const CustomScan *) p)->custom_plans : NIL;

					SIFT_OUT4(io->p, IsA(p, SubqueryScan) ? ((const SubqueryScan *) p)->subplan : p->lefttree, IsA(p, SubqueryScan) ? p->lefttree : IsA(p, NestLoop) ? NULL : p->righttree, kids, p->initPlan);
					SIFT_OUT2(io->i, list_length(p->initPlan), list_length(kids));
				}
				break;
			case 10:
				{
					uint32	   *dst = (uint32 *) unconstify(void *, io->p[1]);
					int			skip = (int) io->i[0], cap = (int) io->i[1], got = 0, seen = 0, m = -1;

					if (io->b[0])
					{
						foreach_int(pid, (const List *) io->p[0])
							if (seen++ >= skip && got < cap)
								dst[got++] = (uint32) pid;
					}
					else
						while ((m = bms_next_member((const Bitmapset *) io->p[0], m)) >= 0)
							if (seen++ >= skip && got < cap)
								dst[got++] = (uint32) m;
					io->b[0] = seen > skip + got;
					io->i[0] = got;
				}
				break;
			case 11:
				if (!io->b[0])
					io->p[0] = list_nth((const List *) io->p[0], (int) io->i[0]);
				else
				{
					const SubPlan *sp = list_nth_node(SubPlan, (const List *) io->p[0], (int) io->i[0]);
					const PlannedStmt *pl = cx->estate->es_plannedstmt;
					const Plan *sub = !sp->parParam && !sp->args && sp->plan_id >= 1 && sp->plan_id <= list_length(pl->subplans) ? list_nth(pl->subplans, sp->plan_id - 1) : NULL;

					io->b[0] = sub != NULL;
					SIFT_OUT2(io->p, sub ? sub->extParam : NULL, sub ? sp->setParam : NIL);
				}
				break;
			case 12:
				io->p[0] = ((const SiftAggScanSrc *) io->p[0])->spec;
				break;
			case 13:
				SIFT_OUT2(io->b, cx->arm_plan && cx->arm_plan->extParam, cx->estate && cx->estate->es_plannedstmt);
				break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
