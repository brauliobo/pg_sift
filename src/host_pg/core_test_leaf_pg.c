/*
 * src/host_pg/core_test_leaf_pg.c - Throwing PG leaf ops (fc/rel/maint/par/shm) for core_test.
 */
/*
 * host_pg/core_test_pg.c - Thin PG_FUNCTION_INFO_V1 SQL test trampolines,
 * worker/AM entrypoints, and irreducible `SIFT_HOST_TRY`-guarded PG C-API test
 * leaf primitives (`SIFT_TESTING` only). All 122 SQL test harnesses, loops,
 * state machines, and verification logic live in Rust (`r3_core_ffi::core_test`
 * under `#[cfg(feature = "testing")]`).
 */
#include "postgres.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"

#ifdef SIFT_TESTING

#include <signal.h>
#ifdef __GLIBC__
#include <malloc.h>
#endif
#ifdef __linux__
#include <fcntl.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>
#endif

#include "access/amapi.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/pg_class.h"
#include "catalog/pg_namespace.h"
#include "commands/explain.h"
#include "executor/instrument.h"
#include "funcapi.h"
#include "postmaster/bgworker.h"
#include "storage/buffile.h"
#include "storage/dsm.h"
#include "storage/ipc.h"
#include "storage/proc.h"
#include "storage/shmem.h"
#include "storage/shm_toc.h"
#include "commands/defrem.h"
#include "tcop/tcopprot.h"
#include "utils/lsyscache.h"
#include "utils/array.h"
#include "utils/catcache.h"
#include "utils/inval.h"
#include "utils/jsonb.h"
#include "utils/syscache.h"
#include "utils/wait_event.h"
#include "utils/xid8.h"

#include "agg/par/group.h"
#include "bm25/build/build.h"
#include "bm25/eval/eval.h"
#include "bm25/prefix.h"
#include "col/am.h"
#include "col/f2/compact/par.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/build_stream.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/scope/scope.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/check.h"
#include "core/crash_point.h"
#include "core/damage.h"
#include "core/derived.h"
#include "core/errctx.h"
#include "core/extlock.h"
#include "core/f1/live/live.h"
#include "core/f1/store/test_int.h"
#include "core/f2/fsm/fsm.h"
#include "core/filter.h"
#include "core/inspect.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/pace.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/par/budget.h"
#include "core/par/morsel.h"
#include "core/par/pool.h"
#include "core/parbuild.h"
#include "core/part_lock.h"
#include "core/phase.h"
#include "core/restrict.h"
#include "core/ring.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/shm/lease.h"
#include "core/shm/manifest_int.h"
#include "core/spool_cases.h"
#include "core/test_guc.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "host_pg/ffi_pg.h"
#include "table/f1/table.h"
#include "table/f2/lock/esc.h"
#include "table/f2/tbl.h"

typedef struct SiftCoreTestArgs
{
	void	   *p[6];
	uint64		u[6];
	int64		i[4];
	uint32		n[4];
	bool		b[4];
} SiftCoreTestArgs;

extern SiftStatus sift_rs_core_test_dispatch(uint32 id, void *fcinfo, uint64 *res_out, bool *is_null_out, SiftErrBuf *err);
extern SiftStatus sift_rs_core_test_worker(uint32 which, void *p0, void *p1, SiftErrBuf *err);
extern SiftStatus sift_rs_core_test_am_build(void *heap, void *index, void *info, void **res_out, SiftErrBuf *err);
extern SiftStatus sift_rs_core_test_am_buildempty(void *index, SiftErrBuf *err);
extern void sift_rs_core_test_cb(uint32 id, void *p0, void *p1, int64 i0, uint64 u0);
extern bool sift_rs_core_test_bool_cb(uint32 id, void *p0, void *p1, int64 i0, uint64 u0);
extern bool sift_rs_core_test_guc_check(char **newval, void **extra);
extern void sift_rs_core_test_guc_assign(uint32 which, int newval, const void *extra);
extern int64 sift_rs_parse_rss_anon_kb(const uint8 *buf, size_t len);


extern void sift_core_test_pg_op_a(uint32 op, SiftCoreTestArgs *a);

static void ct_dsm_noop(SIFT_DSM_INIT_ARGS) {}
static void ct_dsm_layout(SIFT_DSM_INIT_ARGS) { sift_rs_core_test_cb(0, ptr, NULL, 0, 0); }
static void ct_exit_lease(int code, Datum arg) { sift_rs_core_test_cb(3, NULL, NULL, code, (uint64) arg); }
static TimestampTz ct_delayed_now(void) { return GetCurrentTimestamp() + SIFT_MAINT_DEFER_US + USECS_PER_SEC; }

static bool
ct_par_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch pg_attribute_unused(), SiftParGroupBatch *b, SiftErr *err pg_attribute_unused())
{
	return sift_rs_core_test_bool_cb(0, arg, b, ((int64) lo << 32) | hi, (uint64) worker);
}

static void
ct_par_emit(void *arg, int worker, const SiftParGroupRow *row)
{
	sift_rs_core_test_cb(5, arg, (void *) row, worker, 0);
}

static void
ct_par_overflow(void *arg pg_attribute_unused(), const SiftParRange *left pg_attribute_unused(), uint32 nleft pg_attribute_unused())
{
	elog(ERROR, "sift._test_par_group: the arenas were made too small");	/* check-errors: allow */
}

static bool
ct_ahead_next(void *arg, uint64 *off, uint64 *len)
{
	return sift_rs_core_test_bool_cb(1, arg, off, 0, (uint64) (uintptr_t) len);
}

static void
ct_build_cb(Relation index pg_attribute_unused(), ItemPointer tid pg_attribute_unused(), Datum *values, bool *isnull, bool alive pg_attribute_unused(), void *arg)
{
	if (!isnull[0])
		sift_rs_core_test_cb(6, arg, NULL, DatumGetInt32(values[0]), 0);
}

/* ---- Flat SIFT_HOST_TRY-guarded PG test leaf primitives ---- */

static void
ct_fc_rel_op(uint32 op, SiftCoreTestArgs *a)
{
	if (op == 1)
	{
		FunctionCallInfo fcinfo = (FunctionCallInfo) a->p[0];
		FunctionCallInfo fc = fcinfo;
		int			idx = (int) a->n[1];

		if (a->n[0] == 0)
		{
			a->n[2] = PG_NARGS();
			a->b[0] = idx < PG_NARGS() ? PG_ARGISNULL(idx) : true;
			a->u[0] = (idx < PG_NARGS() && !a->b[0]) ? (uint64) PG_GETARG_DATUM(idx) : 0;
		}
		else if (a->n[0] == 1)
			a->p[1] = text_to_cstring(PG_GETARG_TEXT_PP(idx));
		else if (a->n[0] == 2)
		{
			ArrayType  *arr = PG_GETARG_ARRAYTYPE_P(idx);

			a->p[1] = ARR_DATA_PTR(arr);
			a->i[0] = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
		}
		else if (a->n[0] == 3)
		{
			Datum	   *d = NULL;
			bool	   *n = NULL;
			int			cnt = 0;

			deconstruct_array(PG_GETARG_ARRAYTYPE_P(idx), (Oid) a->n[2], (int) a->i[0], true, (char) a->i[1], &d, &n, &cnt);
			a->p[1] = d;
			a->p[2] = n;
			a->i[2] = cnt;
		}
		else if (a->n[0] == 4)
			a->p[1] = PG_GETARG_JSONB_P(idx);
		else if (a->n[0] == 5)
			a->u[0] = U64FromFullTransactionId(PG_GETARG_FULLTRANSACTIONID(idx));
		else if (a->n[0] == 6)
			a->u[0] = (uint64) CStringGetTextDatum((const char *) a->p[1]);
		else if (a->n[0] == 7)
			a->u[0] = (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) a->p[1], (int) a->u[0]));
		else if (a->n[0] == 8)
			InitMaterializedSRF(fc, 0);
		else if (a->n[0] == 9)
		{
			ReturnSetInfo *rsi = (ReturnSetInfo *) fc->resultinfo;

			tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum *) a->p[1], (bool *) a->p[2]);
		}
		else if (a->n[0] == 10)
			a->u[0] = (uint64) sift_result_row(fc, (Datum *) a->p[1], (bool *) a->p[2]);
		else if (a->n[0] == 11)
		{
			TupleDesc	td;

			if (get_call_result_type(fc, NULL, &td) != TYPEFUNC_COMPOSITE)
				elog(ERROR, "return type must be a row type");
			a->u[0] = (uint64) HeapTupleGetDatum(heap_form_tuple(td, (Datum *) a->p[1], (bool *) a->p[2]));
		}
		else if (a->n[0] == 12)
			a->u[0] = (uint64) PointerGetDatum(construct_array((Datum *) a->p[1], (int) a->i[0], (Oid) a->n[2], (int) a->i[1], true, (char) a->i[2]));
		else if (a->n[0] == 13)
			a->p[1] = ((ReturnSetInfo *) fc->resultinfo)->econtext->ecxt_per_query_memory;
	}
	else if (op == 2)
	{
		if (a->n[0] == 0)
		{
			Oid			relid = sift_rel_must_exist((Oid) a->n[1]);

			if (a->b[0])
				sift_inspect_expect(relid, (const char *) a->p[1], NULL);
			a->p[0] = relation_open(relid, (LOCKMODE) a->i[0]);
			a->n[2] = ((Relation) a->p[0])->rd_rel->relkind;
		}
		else if (a->n[0] == 1)
			relation_close((Relation) a->p[0], (LOCKMODE) a->i[0]);
		else if (a->n[0] == 2)
		{
			Relation	rel = (Relation) a->p[0];

			a->b[0] = strcmp(get_am_name(rel->rd_rel->relam), "sift_store_test") != 0 && sift_meta_is_f2(rel);
		}
		else if (a->n[0] == 3)
		{
			SMgrRelation smgr = RelationGetSmgr((Relation) a->p[0]);

			a->i[0] = smgrexists(smgr, INIT_FORKNUM) ? (int64) smgrnblocks(smgr, INIT_FORKNUM) : -1;
		}
		else if (a->n[0] == 4)
			a->p[1] = sift_sw_begin((SiftWriteTarget *) a->p[0], a->u[0]);
		else if (a->n[0] == 5)
			a->u[0] = sift_sw_tell((SiftStreamWriter *) a->p[0]);
		else if (a->n[0] == 6)
			sift_sw_align((SiftStreamWriter *) a->p[0], a->n[1]);
		else if (a->n[0] == 7)
			sift_sw_write((SiftStreamWriter *) a->p[0], a->p[1], (Size) a->u[0]);
		else if (a->n[0] == 8)
			a->p[1] = sift_sw_finish((SiftStreamWriter *) a->p[0], (int *) &a->i[0]);
		else if (a->n[0] == 9)
			a->n[1] = sift_wt_write_page((SiftWriteTarget *) a->p[0], (Page) a->p[1]);
		else if (a->n[0] == 10)
			a->n[1] = sift_wt_write_seghdr((SiftWriteTarget *) a->p[0], (SiftSegHeaderData *) a->p[1], (const SiftExtent *) a->p[2], a->n[2], a->p[3], a->n[3]);
		else if (a->n[0] == 11)
			sift_store_init_meta((SiftWriteTarget *) a->p[0], sift_index_options((Relation) a->p[1]), 0, "");
		else if (a->n[0] == 12)
			sift_sr_init((SiftStreamReader *) a->p[0], (Relation) a->p[1], (const SiftExtent *) a->p[2], (int) a->i[0], a->u[0]);
		else if (a->n[0] == 13)
			sift_sr_prefetch((SiftStreamReader *) a->p[0], a->u[0], a->u[1]);
		else if (a->n[0] == 14)
			a->p[2] = (void *) sift_sr_get((SiftStreamReader *) a->p[0], a->u[0], (Size) a->u[1], a->p[1]);
		else if (a->n[0] == 15)
			sift_sr_ahead((SiftStreamReader *) a->p[0], ct_ahead_next, a->p[1], a->u[0]);
		else if (a->n[0] == 16)
			sift_sr_release((SiftStreamReader *) a->p[0]);
		else if (a->n[0] == 17)
			a->i[0] = (int64) table_index_build_scan((Relation) a->p[0], (Relation) a->p[1], (IndexInfo *) a->p[2], true, false, ct_build_cb, a->p[3], NULL);
		else if (a->n[0] == 18)
			sift_check_relation(NULL, (Oid) a->n[1], false);
		else if (a->n[0] == 19)
			sift_store_verify((Relation) a->p[0]);
		else if (a->n[0] == 20)
			sift_maint_schedule_f1_retry((Relation) a->p[0], 0);
		else if (a->n[0] == 21)
		{
			sift_meta_memo_inval((Relation) a->p[0]);
			CacheInvalidateRelcache((Relation) a->p[0]);
		}
		else if (a->n[0] == 22)
			sift_cache_discard_all();
		else if (a->n[0] == 23)
			a->b[0] = spool_roundtrip(a->i[0]);
		else if (a->n[0] == 24)
			a->p[0] = sift_spool_begin();
		else if (a->n[0] == 25)
			pg_usleep((long) a->i[0]);
		else if (a->n[0] == 26)
			a->u[0] = (uint64) (pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read);
		else if (a->n[0] == 27)
		{
			a->i[0] = sift_maint_wait_max_us;
			sift_maint_wait_max_us = 0;
		}
		else if (a->n[0] == 28)
			((SiftStreamReader *) a->p[0])->cold = true;
	}
}

static void
ct_maint_par_op(uint32 op, SiftCoreTestArgs *a)
{
	if (op == 3)
	{
		if (a->n[0] == 0)
			sift_pacer_note_starved((int) a->i[0], MyDatabaseId, a->i[1]);
		else if (a->n[0] == 1)
			a->b[0] = sift_pacer_should_yield((int) a->i[0], InvalidOid, a->i[1]);
		else if (a->n[0] == 2)
			sift_pacer_test_note_foreground(a->i[0]);
		else if (a->n[0] == 3)
			sift_pacer_test_state(&a->u[0], &a->u[1]);
		else if (a->n[0] == 4)
			sift_pacer_snapshot((SiftPacerSnapshot *) a->p[0]);
		else if (a->n[0] == 5)
			sift_pacer_test_reset();
		else if (a->n[0] == 6)
		{
			a->i[0] = sift_pacer_wal_rate_kbps();
			a->i[1] = (int64) sift_f2_step_budget();
			a->n[1] = MyDatabaseId;
			a->n[2] = (uint32) MyProcPid;
			a->n[3] = (uint32) MyProcNumber;
		}
		else if (a->n[0] == 7)
		{
			if (a->n[1] == 0)
				InvalidateCatalogSnapshot();
			else if (a->n[1] == 1)
				sift_test_phase_wait((int) a->i[0]);
			else if (a->n[1] == 2)
				a->b[0] = ActiveSnapshotSet();
		}
		else if (a->n[0] == 8)
		{
			SiftMaintShmem *m = sift_maint_table();
			SiftMaintHost h = sift_maint_server_host;

			a->p[0] = m;
			if (m != NULL && a->n[1] == 1)
				a->i[0] = (int64) sift_maint_enqueue(m, &h, (const SiftMaintReq *) a->p[1]);
			else if (m != NULL && a->n[1] == 2)
				a->b[0] = sift_maint_claim(m, &h, MyDatabaseId, a->b[0], (SiftMaintClaim *) a->p[1]);
			else if (m != NULL && a->n[1] == 3)
			{
				h.now = ct_delayed_now;
				a->b[0] = sift_maint_complete(m, &h, (const SiftMaintClaim *) a->p[1], SIFT_MSTEP_FAILED);
			}
			else if (a->n[1] == 4)
				sift_maint_wake_here();
			else if (a->n[1] == 5)
				a->i[0] = (int64) sift_maint_enqueue_here((const SiftMaintReq *) a->p[1]);
			else if (m != NULL && a->n[1] == 6)
				(void) sift_maint_snapshot(m, &h, NULL, (SiftMaintStatus *) a->p[1]);
			else if (a->n[1] == 7)
				a->i[0] = (int64) sift_maint_kind_of_name((const char *) a->p[1]);
			else if (m != NULL && a->n[1] == 8)
			{
				sift_shm_lock(&m->lock);
				if (a->b[0])
					m->test_watch = *(const SiftMaintTestWatch *) a->p[1];
				*(SiftMaintTestWatch *) a->p[1] = m->test_watch;
				a->u[0] = m->stats.coalesced;
				sift_shm_unlock(&m->lock);
			}
			else if (m != NULL && a->n[1] == 9)
				sift_maint_heat_note(m, (Oid) a->n[2]);
			else if (m != NULL && a->n[1] == 10)
			{
				sift_maint_begin(m);
				sift_maint_db_mark_rescan(m, MyDatabaseId);
				sift_maint_end(m);
			}
			else if (m != NULL && a->n[1] == 11)
			{
				SiftMaintTicket tk = sift_maint_worker_reserve(m, &h, MyDatabaseId, SIFT_TIER_P0);

				*(SiftMaintTicket *) a->p[1] = tk;
				if (tk.worker >= 0)
					(void) sift_maint_worker_started(m, tk, MyDatabaseId, MyProcPid, MyProcNumber);
			}
			else if (m != NULL && a->n[1] == 12)
				sift_maint_worker_exit(m, (int) a->i[0], MyProcPid);
		}
		else if (a->n[0] == 9)
		{
			if (a->n[1] == 0)
			{
				a->b[0] = strlcpy(sift_dsm_test_build, (const char *) a->p[0], sizeof(sift_dsm_test_build)) < sizeof(sift_dsm_test_build);
			}
			else if (a->n[1] == 1)
				a->p[0] = ShmemAllocNoError((Size) a->u[0]);
			else if (a->n[1] == 2)
			{
				BackgroundWorker bw = {0};
				BackgroundWorkerHandle *handle;
				pid_t		pid = 0;

				bw.bgw_flags = BGWORKER_SHMEM_ACCESS | (a->b[0] ? BGWORKER_BACKEND_DATABASE_CONNECTION : 0);
				bw.bgw_start_time = BgWorkerStart_RecoveryFinished;
				bw.bgw_restart_time = BGW_NEVER_RESTART;
				bw.bgw_main_arg = ObjectIdGetDatum(MyDatabaseId);
				bw.bgw_notify_pid = MyProcPid;
				strlcpy(bw.bgw_library_name, "pg_sift", BGW_MAXLEN);
				strlcpy(bw.bgw_function_name, "sift_test_maint_pg_worker_main", BGW_MAXLEN);
				strlcpy(bw.bgw_name, "sift test slot holder", BGW_MAXLEN);
				strlcpy(bw.bgw_type, bw.bgw_name, BGW_MAXLEN);
				a->b[1] = RegisterDynamicBackgroundWorker(&bw, &handle) && WaitForBackgroundWorkerStartup(handle, &pid) == BGWH_STARTED;
				a->i[0] = pid;
			}
			else if (a->n[1] == 3)
			{
				pqsignal(SIGTERM, die);
				BackgroundWorkerUnblockSignals();
				if (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION)
					BackgroundWorkerInitializeConnectionByOid((Oid) a->u[0], InvalidOid, 0);
				for (;;)
				{
					ResetLatch(MyLatch);
					CHECK_FOR_INTERRUPTS();
					(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_EXIT_ON_PM_DEATH, -1, PG_WAIT_EXTENSION);
				}
			}
			else if (a->n[1] == 4)
			{
				(void) sift_maint_step_begin();
				a->u[0] = pgWalUsage.wal_bytes;
			}
			else if (a->n[1] == 5)
			{
				if (a->b[0])
					pgWalUsage.wal_bytes = a->u[0];
				else
					pgWalUsage.wal_bytes += a->u[0];
				a->u[1] = pgWalUsage.wal_bytes;
			}
			else if (a->n[1] == 6)
				sift_maint_written(a->u[0]);
			else if (a->n[1] == 7)
				a->b[0] = sift_maint_step_can_write_est(a->u[0], a->u[1], a->b[1]);
			else if (a->n[1] == 8)
				sift_maint_step_end();
			else if (a->n[1] == 9)
			{
				LockRelationOid((Oid) a->n[2], AccessExclusiveLock);
				a->u[0] = pgWalUsage.wal_bytes;
			}
			else if (a->n[1] == 10)
			{
				sift_worker_queue_tier((int) a->i[0]);
				a->b[0] = sift_maint_step_spent((int) a->i[1]);
				sift_worker_queue_leave();
			}
			else if (a->n[1] == 11)
			{
				SiftMaintClaim *cl = (SiftMaintClaim *) a->p[0];

				if (cl->kind == SIFT_MK_DERIVED_REFRESH)
					a->i[0] = (int64) sift_derived_step(cl->rel);
				else
				{
					Relation	r = sift_open_target(cl->rel, ShareUpdateExclusiveLock, ACL_MAINTAIN);

					a->i[0] = (int64) sift_maint_relation_step(r, cl);
					relation_close(r, NoLock);
				}
				a->u[0] = sift_maint_step_bytes();
				a->u[1] = pgWalUsage.wal_bytes;
			}
			else if (a->n[1] == 12)
			{
				a->i[0] = sift_worker_test_hold((int) a->i[0]);
				a->i[1] = sift_worker_legacy_active();
				a->i[2] = sift_maint_active_workers();
			}
		}
	}
	else if (op == 4)
	{
		/* Parallel, Morsel, Barrier, DSM, and Lease leaves. */
		if (a->n[0] == 0)
		{
			ParallelContext *pcxt;

			EnterParallelMode();
			pcxt = CreateParallelContext("pg_sift", (const char *) a->p[0], (int) a->i[0]);
			shm_toc_estimate_keys(&pcxt->estimator, 1);
			shm_toc_estimate_chunk(&pcxt->estimator, (Size) a->u[0]);
			InitializeParallelDSM(pcxt);
			if (pcxt->seg == NULL)
				elog(ERROR, "no shared memory for the parallel test");
			a->p[1] = pcxt;
			a->p[2] = shm_toc_allocate(pcxt->toc, (Size) a->u[0]);
		}
		else if (a->n[0] == 1)
			shm_toc_insert(((ParallelContext *) a->p[0])->toc, a->u[0], a->p[1]);
		else if (a->n[0] == 2)
			a->p[1] = shm_toc_lookup((shm_toc *) a->p[0], a->u[0], false);
		else if (a->n[0] == 3)
		{
			ParallelContext *pcxt = (ParallelContext *) a->p[0];

			LaunchParallelWorkers(pcxt);
			if (a->b[0])
				WaitForParallelWorkersToAttach(pcxt);
			a->i[0] = pcxt->nworkers_launched;
		}
		else if (a->n[0] == 4)
			WaitForParallelWorkersToFinish((ParallelContext *) a->p[0]);
		else if (a->n[0] == 5)
		{
			DestroyParallelContext((ParallelContext *) a->p[0]);
			ExitParallelMode();
		}
		else if (a->n[0] == 6)
		{
			if (a->n[1] == 0)
				a->u[0] = sift_morsel_size(a->n[2]);
			else if (a->n[1] == 1)
				sift_morsel_init((SiftMorselQueue *) a->p[0], a->n[2], (const uint32 *) a->p[1], a->n[3]);
			else if (a->n[1] == 2)
				sift_morsel_init_weighted((SiftMorselQueue *) a->p[0], a->n[2], (const uint32 *) a->p[1], (const uint64 *) a->p[2], a->n[3]);
			else if (a->n[1] == 3)
				a->b[0] = sift_morsel_claim((SiftMorselQueue *) a->p[0], (uint32) (ParallelWorkerNumber + 1), (SiftMorsel *) a->p[1]);
			else if (a->n[1] == 4)
				a->i[0] = ParallelWorkerNumber;
		}
		else if (a->n[0] == 7)
		{
			if (a->n[1] == 0)
				ConditionVariableInit((ConditionVariable *) a->p[0]);
			else if (a->n[1] == 1)
				ConditionVariableBroadcast((ConditionVariable *) a->p[0]);
			else if (a->n[1] == 2)
			{
				ConditionVariablePrepareToSleep((ConditionVariable *) a->p[0]);
				while (pg_atomic_read_u32((pg_atomic_uint32 *) a->p[1]) == 0)
					ConditionVariableSleep((ConditionVariable *) a->p[0], WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
				ConditionVariableCancelSleep();
			}
			else if (a->n[1] == 3)
			{
				QueryCancelPending = true;
				InterruptPending = true;
				SetLatch(MyLatch);
			}
			else if (a->n[1] == 4)
				sift_par_barrier_init((SiftParBarrier *) a->p[0]);
			else if (a->n[1] == 5)
				sift_par_barrier_join((SiftParMember *) a->p[0], (SiftParBarrier *) a->p[1], (ParallelContext *) a->p[2]);
			else if (a->n[1] == 6)
				a->b[0] = sift_par_barrier_arrive((SiftParMember *) a->p[0], WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
			else if (a->n[1] == 7)
				sift_par_barrier_await((SiftParMember *) a->p[0], a->n[2], WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
			else if (a->n[1] == 8)
				sift_par_barrier_lead((SiftParMember *) a->p[0], WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
			else if (a->n[1] == 9)
				sift_par_barrier_finish((SiftParMember *) a->p[0]);
			else if (a->n[1] == 10)
				sift_par_barrier_leave((SiftParMember *) a->p[0]);
		}
		else if (a->n[0] == 8)
		{
			if (a->n[1] == 0)
				a->i[0] = sift_par_pool_threads();
			else if (a->n[1] == 1)
			{
				const SiftParGroupSpec sp = {.nk = 1, .nsum = 1};
				const SiftParGroupHooks hooks = {.fill = ct_par_fill, .emit = ct_par_emit, .overflow = ct_par_overflow, .arg = a->p[0]};
				MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "par test run", ALLOCSET_SMALL_SIZES);
				MemoryContext old = MemoryContextSwitchTo(cx);
				int			w = (int) a->i[0];
				uint32		rows = a->n[2];
				SiftParArenas *ar = sift_par_arenas_create(cx, w, 1 << 20, (size_t) rows * 64 / w + (32 << 20), 64 << 20);
				SiftErr		se = {0};
				SiftParGroup *g = sift_par_group_create(ar, &sp, a->b[0], rows, &hooks, &se);

				if (g == NULL)
					sift_err_rethrow(NULL, &se);
				PG_TRY();
				{
					if (!sift_par_run(&(SiftParCfg) {.nthreads = w, .items = rows}, &sift_par_group_ops, g, ar, NULL))
						elog(ERROR, "sift._test_par_group: the run overflowed");	/* check-errors: allow */
				}
				PG_FINALLY();
				{
					MemoryContextSwitchTo(old);
					MemoryContextDelete(cx);
				}
				PG_END_TRY();
			}
		}
		else if (a->n[0] == 9)
		{
			if (a->n[1] == 0)
				a->p[0] = (void *) sift_dsm_deferred;
			else if (a->n[1] == 1)
				sift_dsm_test_register((const char *) a->p[0], (Size) a->i[0], ct_dsm_noop);
			else if (a->n[1] == 2)
				a->p[1] = sift_dsm_join((const char *) a->p[0], (Size) a->i[0], a->b[0] ? ct_dsm_layout : ct_dsm_noop);
			else if (a->n[1] == 3)
			{
				bool		failed = false;

				a->b[0] = sift_dsm_attach((const char *) a->p[0], (Size) a->i[0], ct_dsm_noop, &failed, "the test tables", NULL, false) != NULL;
			}
			else if (a->n[1] == 4)
				a->i[0] = (int64) sift_dsm_test_magic(a->n[2]);
			else if (a->n[1] == 5)
			{
				const char *nm = NULL;
				const char *bd = NULL;
				uint64		sz = 0;
				dsm_handle	h = DSM_HANDLE_INVALID;
				uint32		us = 0;

				a->b[1] = sift_dsm_entry((int) a->i[0], a->b[0], &nm, &bd, &sz, &h, &us);
				a->p[0] = (void *) nm;
				a->p[1] = (void *) bd;
				a->u[0] = sz;
				a->n[2] = (uint32) h;
				a->n[3] = us;
			}
			else if (a->n[1] == 6)
			{
				dsm_segment *seg = dsm_attach((dsm_handle) a->u[0]);

				if (seg != NULL)
					dsm_detach(seg);
				a->b[0] = seg != NULL;
			}
			else if (a->n[1] == 7)
				a->p[0] = sift_shm_registry();
			else if (a->n[1] == 8)
				sift_shm_register_before_exit(ct_exit_lease, Int32GetDatum((int32) a->i[0]));
		}
	}
}


void
sift_core_test_pg_op_a(uint32 op, SiftCoreTestArgs *a)
{
	if (op <= 2)
		ct_fc_rel_op(op, a);
	else
		ct_maint_par_op(op, a);
}

#endif /* SIFT_TESTING */
