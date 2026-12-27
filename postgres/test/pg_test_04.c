#include "postgres.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "agg/ffi.h"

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

#include "agg/par/ffi.h"
#include "bm25/ffi.h"
#include "bm25/runs.h"
#include "bm25/segment/segment.h"
#include "col/ffi.h"
#include "col/f2/f2.h"
#include "col/f2/cube/int.h"
#include "col/f2/journal.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/cube/int.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "core/f1/page.h"
#include "core/f1/lane.h"
#include "core/f2/meta.h"
#include "core/maint/ffi.h"
#include "core/maint/ffi.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "core/maint/ffi.h"
#include "core/scan_types.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "core/sift.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/span.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "col/ffi.h"
#include "table/f1/ffi.h"

extern void sift_rs_core_test_cb(uint32 id, void *p0, void *p1, int64 i0, uint64 u0);
extern bool sift_rs_core_test_bool_cb(uint32 id, void *p0, void *p1, int64 i0, uint64 u0);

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
static bool ct_ahead_next(void *arg, uint64 *off, uint64 *len) { return sift_rs_core_test_bool_cb(1, arg, off, 0, (uint64) (uintptr_t) len); }
static void ct_build_cb(Relation index pg_attribute_unused(), ItemPointer tid pg_attribute_unused(), Datum *values, bool *isnull, bool alive pg_attribute_unused(), void *arg) {
	if (!isnull[0])
		sift_rs_core_test_cb(6, arg, NULL, DatumGetInt32(values[0]), 0);
}

/* ---- Flat SIFT_HOST_TRY-guarded PG test leaf primitives ---- */

SIFT_PG_LEAF(sift_test_pg_argument, (void *arg_p0, uint32 arg_n1, uint32 arg_n0, uint32 *arg_n2, bool *arg_b0, uint64 *arg_u0, void **arg_p1, int64 *arg_i0, int64 arg_i1, void **arg_p2, int64 *arg_i2, SiftErrBuf *err)) {
	FunctionCallInfo fcinfo = (FunctionCallInfo) arg_p0;
	FunctionCallInfo fc = fcinfo;
	int			idx = (int) arg_n1;

	if (arg_n0 == 0) {
		(*arg_n2) = PG_NARGS();
		(*arg_b0) = idx < PG_NARGS() ? PG_ARGISNULL(idx) : true;
		(*arg_u0) = (idx < PG_NARGS() && !(*arg_b0)) ? (uint64) PG_GETARG_DATUM(idx) : 0;
	}
	else if (arg_n0 == 1)
		(*arg_p1) = text_to_cstring(PG_GETARG_TEXT_PP(idx));
	else if (arg_n0 == 2) {
		ArrayType  *arr = PG_GETARG_ARRAYTYPE_P(idx);

		(*arg_p1) = ARR_DATA_PTR(arr);
		(*arg_i0) = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
	}
	else if (arg_n0 == 3) {
		Datum	   *d = NULL;
		bool	   *n = NULL;
		int			cnt = 0;

		deconstruct_array(PG_GETARG_ARRAYTYPE_P(idx), (Oid) (*arg_n2), (int) (*arg_i0), true, (char) arg_i1, &d, &n, &cnt);
		(*arg_p1) = d;
		(*arg_p2) = n;
		(*arg_i2) = cnt;
	}
	else if (arg_n0 == 4)
		(*arg_p1) = PG_GETARG_JSONB_P(idx);
	else if (arg_n0 == 5)
		(*arg_u0) = U64FromFullTransactionId(PG_GETARG_FULLTRANSACTIONID(idx));
	else if (arg_n0 == 6)
		(*arg_u0) = (uint64) CStringGetTextDatum((const char *) (*arg_p1));
	else if (arg_n0 == 7)
		(*arg_u0) = (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) (*arg_p1), (int) (*arg_u0)));
	else if (arg_n0 == 8)
		InitMaterializedSRF(fc, 0);
	else if (arg_n0 == 9) {
		ReturnSetInfo *rsi = (ReturnSetInfo *) fc->resultinfo;

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum *) (*arg_p1), (bool *) (*arg_p2));
	}
	else if (arg_n0 == 10)
		(*arg_u0) = (uint64) sift_result_row(fc, (Datum *) (*arg_p1), (bool *) (*arg_p2));
	else if (arg_n0 == 11) {
		TupleDesc	td;

		if (get_call_result_type(fc, NULL, &td) != TYPEFUNC_COMPOSITE)
			elog(ERROR, "return type must be a row type");
		(*arg_u0) = (uint64) HeapTupleGetDatum(heap_form_tuple(td, (Datum *) (*arg_p1), (bool *) (*arg_p2)));
	}
	else if (arg_n0 == 12)
		(*arg_u0) = (uint64) PointerGetDatum(construct_array((Datum *) (*arg_p1), (int) (*arg_i0), (Oid) (*arg_n2), (int) arg_i1, true, (char) (*arg_i2)));
	else if (arg_n0 == 13)
		(*arg_p1) = ((ReturnSetInfo *) fc->resultinfo)->econtext->ecxt_per_query_memory;
} SIFT_PG_END
SIFT_PG_LEAF(sift_test_pg_relation, (uint32 arg_n0, uint32 *arg_n1, bool *arg_b0, void **arg_p1, void **arg_p0, int64 *arg_i0, uint32 *arg_n2, uint64 *arg_u0, void **arg_p2, void *arg_p3, uint32 arg_n3, uint64 arg_u1, SiftErrBuf *err)) {
	if (arg_n0 == 0) {
		Oid			relid = sift_rel_must_exist((Oid) (*arg_n1));

		if ((*arg_b0))
			sift_inspect_expect(relid, (const char *) (*arg_p1), NULL);
		(*arg_p0) = relation_open(relid, (LOCKMODE) (*arg_i0));
		(*arg_n2) = ((Relation) (*arg_p0))->rd_rel->relkind;
	}
	else if (arg_n0 == 1)
		relation_close((Relation) (*arg_p0), (LOCKMODE) (*arg_i0));
	else if (arg_n0 == 2) {
		Relation	rel = (Relation) (*arg_p0);

		(*arg_b0) = strcmp(get_am_name(rel->rd_rel->relam), "sift_store_test") != 0 && sift_meta_is_f2(rel);
	}
	else if (arg_n0 == 3) {
		SMgrRelation smgr = RelationGetSmgr((Relation) (*arg_p0));

		(*arg_i0) = smgrexists(smgr, INIT_FORKNUM) ? (int64) smgrnblocks(smgr, INIT_FORKNUM) : -1;
	}
	else if (arg_n0 == 4)
		(*arg_p1) = sift_sw_begin((SiftWriteTarget *) (*arg_p0), (*arg_u0));
	else if (arg_n0 == 5)
		(*arg_u0) = sift_sw_tell((SiftStreamWriter *) (*arg_p0));
	else if (arg_n0 == 6)
		sift_sw_align((SiftStreamWriter *) (*arg_p0), (*arg_n1));
	else if (arg_n0 == 7)
		sift_sw_write((SiftStreamWriter *) (*arg_p0), (*arg_p1), (Size) (*arg_u0));
	else if (arg_n0 == 8)
		(*arg_p1) = sift_sw_finish((SiftStreamWriter *) (*arg_p0), (int *) &(*arg_i0));
	else if (arg_n0 == 9)
		(*arg_n1) = sift_wt_write_page((SiftWriteTarget *) (*arg_p0), (Page) (*arg_p1));
	else if (arg_n0 == 10)
		(*arg_n1) = sift_wt_write_seghdr((SiftWriteTarget *) (*arg_p0), (SiftSegHeaderData *) (*arg_p1), (const SiftExtent *) (*arg_p2), (*arg_n2), arg_p3, arg_n3);
	else if (arg_n0 == 11)
		sift_store_init_meta((SiftWriteTarget *) (*arg_p0), sift_index_options((Relation) (*arg_p1)), 0, "");
	else if (arg_n0 == 12)
		sift_sr_init((SiftStreamReader *) (*arg_p0), (Relation) (*arg_p1), (const SiftExtent *) (*arg_p2), (int) (*arg_i0), (*arg_u0));
	else if (arg_n0 == 13)
		sift_sr_prefetch((SiftStreamReader *) (*arg_p0), (*arg_u0), arg_u1);
	else if (arg_n0 == 14)
		(*arg_p2) = (void *) sift_sr_get((SiftStreamReader *) (*arg_p0), (*arg_u0), (Size) arg_u1, (*arg_p1));
	else if (arg_n0 == 15)
		sift_sr_ahead((SiftStreamReader *) (*arg_p0), ct_ahead_next, (*arg_p1), (*arg_u0));
	else if (arg_n0 == 16)
		sift_sr_release((SiftStreamReader *) (*arg_p0));
	else if (arg_n0 == 17)
		(*arg_i0) = (int64) table_index_build_scan((Relation) (*arg_p0), (Relation) (*arg_p1), (IndexInfo *) (*arg_p2), true, false, ct_build_cb, arg_p3, NULL);
	else if (arg_n0 == 18)
		sift_check_relation(NULL, (Oid) (*arg_n1), false);
	else if (arg_n0 == 19)
		sift_store_verify((Relation) (*arg_p0));
	else if (arg_n0 == 20)
		sift_maint_schedule_f1_retry((Relation) (*arg_p0), 0);
	else if (arg_n0 == 21) {
		sift_meta_memo_inval((Relation) (*arg_p0));
		CacheInvalidateRelcache((Relation) (*arg_p0));
	}
	else if (arg_n0 == 22)
		sift_cache_discard_all();
	else if (arg_n0 == 23)
		(*arg_b0) = spool_roundtrip((*arg_i0));
	else if (arg_n0 == 24)
		(*arg_p0) = sift_spool_begin();
	else if (arg_n0 == 25)
		pg_usleep((long) (*arg_i0));
	else if (arg_n0 == 26)
		(*arg_u0) = (uint64) (pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read);
	else if (arg_n0 == 27) {
		(*arg_i0) = sift_maint_wait_max_us;
		sift_maint_wait_max_us = 0;
	}
	else if (arg_n0 == 28)
		((SiftStreamReader *) (*arg_p0))->cold = true;
} SIFT_PG_END

SIFT_PG_LEAF(sift_test_pg_maintenance,
			 (uint32 arg_n0, int64 *arg_i0, int64 *arg_i1, bool *arg_b0, uint64 *arg_u0, uint64 *arg_u1,
			  void **arg_p0, uint32 *arg_n1, uint32 *arg_n2, uint32 *arg_n3, void **arg_p1, bool *arg_b1,
			  int64 *arg_i2, SiftErrBuf *err))
{
	if (arg_n0 == 0)
		sift_pacer_note_starved((int) (*arg_i0), MyDatabaseId, (*arg_i1));
	else if (arg_n0 == 1)
		(*arg_b0) = sift_pacer_should_yield((int) (*arg_i0), InvalidOid, (*arg_i1));
	else if (arg_n0 == 2)
		sift_pacer_test_note_foreground((*arg_i0));
	else if (arg_n0 == 3)
		sift_pacer_test_state(&(*arg_u0), &(*arg_u1));
	else if (arg_n0 == 4)
		sift_pacer_snapshot((SiftPacerSnapshot *) (*arg_p0));
	else if (arg_n0 == 5)
		sift_pacer_test_reset();
	else if (arg_n0 == 6) {
		(*arg_i0) = sift_pacer_wal_rate_kbps();
		(*arg_i1) = (int64) sift_f2_step_budget();
		(*arg_n1) = MyDatabaseId;
		(*arg_n2) = (uint32) MyProcPid;
		(*arg_n3) = (uint32) MyProcNumber;
	}
	else if (arg_n0 == 7) {
		if ((*arg_n1) == 0)
			InvalidateCatalogSnapshot();
		else if ((*arg_n1) == 1)
			sift_test_phase_wait_id((int) (*arg_i0));
		else if ((*arg_n1) == 2)
			(*arg_b0) = ActiveSnapshotSet();
	}
	else if (arg_n0 == 8) {
		SiftMaintShmem *m = sift_maint_table();
		SiftMaintHost h = sift_maint_server_host;

		(*arg_p0) = m;
		if (m != NULL && (*arg_n1) == 1)
			(*arg_i0) = (int64) sift_maint_enqueue(m, &h, (const SiftMaintReq *) (*arg_p1));
		else if (m != NULL && (*arg_n1) == 2)
			(*arg_b0) = sift_maint_claim(m, &h, MyDatabaseId, (*arg_b0), (SiftMaintClaim *) (*arg_p1));
		else if (m != NULL && (*arg_n1) == 3) {
			h.now = ct_delayed_now;
			(*arg_b0) = sift_maint_complete(m, &h, (const SiftMaintClaim *) (*arg_p1), SIFT_MSTEP_FAILED);
		}
		else if ((*arg_n1) == 4)
			sift_maint_wake_here();
		else if ((*arg_n1) == 5)
			(*arg_i0) = (int64) sift_maint_enqueue_here((const SiftMaintReq *) (*arg_p1));
		else if (m != NULL && (*arg_n1) == 6)
			(void) sift_maint_snapshot(m, &h, NULL, (SiftMaintStatus *) (*arg_p1));
		else if ((*arg_n1) == 7)
			(*arg_i0) = (int64) sift_maint_kind_of_name((const char *) (*arg_p1));
		else if (m != NULL && (*arg_n1) == 8) {
			sift_shm_lock(&m->lock);
			if ((*arg_b0))
				m->test_watch = *(const SiftMaintTestWatch *) (*arg_p1);
			*(SiftMaintTestWatch *) (*arg_p1) = m->test_watch;
			(*arg_u0) = m->stats.coalesced;
			sift_shm_unlock(&m->lock);
		}
		else if (m != NULL && (*arg_n1) == 9)
			sift_maint_heat_note(m, (Oid) (*arg_n2));
		else if (m != NULL && (*arg_n1) == 10) {
			sift_maint_begin(m);
			sift_maint_db_mark_rescan(m, MyDatabaseId);
			sift_maint_end(m);
		}
		else if (m != NULL && (*arg_n1) == 11) {
			SiftMaintTicket tk = sift_maint_worker_reserve(m, &h, MyDatabaseId, SIFT_TIER_P0);

			*(SiftMaintTicket *) (*arg_p1) = tk;
			if (tk.worker >= 0)
				(void) sift_maint_worker_started(m, tk, MyDatabaseId, MyProcPid, MyProcNumber);
		}
		else if (m != NULL && (*arg_n1) == 12)
			sift_maint_worker_exit(m, (int) (*arg_i0), MyProcPid);
	}
	else if (arg_n0 == 9) {
		if ((*arg_n1) == 0) {
			(*arg_b0) = strlcpy(sift_dsm_test_build, (const char *) (*arg_p0), sizeof(sift_dsm_test_build)) < sizeof(sift_dsm_test_build);
		}
		else if ((*arg_n1) == 1)
			(*arg_p0) = ShmemAllocNoError((Size) (*arg_u0));
		else if ((*arg_n1) == 2) {
			BackgroundWorker bw = {0};
			BackgroundWorkerHandle *handle;
			pid_t		pid = 0;

			bw.bgw_flags = BGWORKER_SHMEM_ACCESS | ((*arg_b0) ? BGWORKER_BACKEND_DATABASE_CONNECTION : 0);
			bw.bgw_start_time = BgWorkerStart_RecoveryFinished;
			bw.bgw_restart_time = BGW_NEVER_RESTART;
			bw.bgw_main_arg = ObjectIdGetDatum(MyDatabaseId);
			bw.bgw_notify_pid = MyProcPid;
			strlcpy(bw.bgw_library_name, "pg_sift", BGW_MAXLEN);
			strlcpy(bw.bgw_function_name, "sift_test_maint_pg_worker_main", BGW_MAXLEN);
			strlcpy(bw.bgw_name, "sift test slot holder", BGW_MAXLEN);
			strlcpy(bw.bgw_type, bw.bgw_name, BGW_MAXLEN);
			(*arg_b1) = RegisterDynamicBackgroundWorker(&bw, &handle) && WaitForBackgroundWorkerStartup(handle, &pid) == BGWH_STARTED;
			(*arg_i0) = pid;
		}
		else if ((*arg_n1) == 3) {
			pqsignal(SIGTERM, die);
			BackgroundWorkerUnblockSignals();
			if (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION)
				BackgroundWorkerInitializeConnectionByOid((Oid) (*arg_u0), InvalidOid, 0);
			for (;;) {
				ResetLatch(MyLatch);
				CHECK_FOR_INTERRUPTS();
				(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_EXIT_ON_PM_DEATH, -1, PG_WAIT_EXTENSION);
			}
		}
		else if ((*arg_n1) == 4) {
			(void) sift_maint_step_begin();
			(*arg_u0) = pgWalUsage.wal_bytes;
		}
		else if ((*arg_n1) == 5) {
			if ((*arg_b0))
				pgWalUsage.wal_bytes = (*arg_u0);
			else
				pgWalUsage.wal_bytes += (*arg_u0);
			(*arg_u1) = pgWalUsage.wal_bytes;
		}
		else if ((*arg_n1) == 6)
			sift_maint_written((*arg_u0));
		else if ((*arg_n1) == 7)
			(*arg_b0) = sift_maint_step_can_write_est((*arg_u0), (*arg_u1), (*arg_b1));
		else if ((*arg_n1) == 8)
			sift_maint_step_end();
		else if ((*arg_n1) == 9) {
			LockRelationOid((Oid) (*arg_n2), AccessExclusiveLock);
			(*arg_u0) = pgWalUsage.wal_bytes;
		}
		else if ((*arg_n1) == 10) {
			sift_worker_queue_tier((int) (*arg_i0));
			(*arg_b0) = sift_maint_step_spent((int) (*arg_i1));
			sift_worker_queue_leave();
		}
		else if ((*arg_n1) == 11) {
			SiftMaintClaim *cl = (SiftMaintClaim *) (*arg_p0);

			if (cl->kind == SIFT_MK_DERIVED_REFRESH)
				(*arg_i0) = (int64) sift_derived_step(cl->rel);
			else {
				Relation	r = sift_open_target(cl->rel, ShareUpdateExclusiveLock, ACL_MAINTAIN);

				(*arg_i0) = (int64) sift_maint_relation_step(r, cl);
				relation_close(r, NoLock);
			}
			(*arg_u0) = sift_maint_step_bytes();
			(*arg_u1) = pgWalUsage.wal_bytes;
		}
		else if ((*arg_n1) == 12) {
			(*arg_i0) = sift_worker_test_hold((int) (*arg_i0));
			(*arg_i1) = sift_worker_legacy_active();
			(*arg_i2) = sift_maint_active_workers();
		}
	}
}
SIFT_PG_END
SIFT_PG_LEAF(sift_test_pg_parallel, (uint32 arg_n0, void **arg_p0, int64 *arg_i0, uint64 *arg_u0, void **arg_p1, void **arg_p2, bool *arg_b0, uint32 arg_n1, uint32 *arg_n2, uint32 *arg_n3, bool *arg_b1, SiftErrBuf *err)) {
	/* Parallel, Morsel, Barrier, DSM, and Lease leaves. */
	if (arg_n0 == 0) {
		ParallelContext *pcxt;

		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", (const char *) (*arg_p0), (int) (*arg_i0));
		shm_toc_estimate_keys(&pcxt->estimator, 1);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size) (*arg_u0));
		InitializeParallelDSM(pcxt);
		if (pcxt->seg == NULL)
			elog(ERROR, "no shared memory for the parallel test");
		(*arg_p1) = pcxt;
		(*arg_p2) = shm_toc_allocate(pcxt->toc, (Size) (*arg_u0));
	}
	else if (arg_n0 == 1)
		shm_toc_insert(((ParallelContext *) (*arg_p0))->toc, (*arg_u0), (*arg_p1));
	else if (arg_n0 == 2)
		(*arg_p1) = shm_toc_lookup((shm_toc *) (*arg_p0), (*arg_u0), false);
	else if (arg_n0 == 3) {
		ParallelContext *pcxt = (ParallelContext *) (*arg_p0);

		LaunchParallelWorkers(pcxt);
		if ((*arg_b0))
			WaitForParallelWorkersToAttach(pcxt);
		(*arg_i0) = pcxt->nworkers_launched;
	}
	else if (arg_n0 == 4)
		WaitForParallelWorkersToFinish((ParallelContext *) (*arg_p0));
	else if (arg_n0 == 5) {
		DestroyParallelContext((ParallelContext *) (*arg_p0));
		ExitParallelMode();
	}
	else if (arg_n0 == 6) {
		if (arg_n1 == 0)
			(*arg_u0) = sift_morsel_size((*arg_n2));
		else if (arg_n1 == 1)
			sift_morsel_init((SiftMorselQueue *) (*arg_p0), (*arg_n2), (const uint32 *) (*arg_p1), (*arg_n3));
		else if (arg_n1 == 2)
			sift_morsel_init_weighted((SiftMorselQueue *) (*arg_p0), (*arg_n2), (const uint32 *) (*arg_p1), (const uint64 *) (*arg_p2), (*arg_n3));
		else if (arg_n1 == 3)
			(*arg_b0) = sift_morsel_claim((SiftMorselQueue *) (*arg_p0), (uint32) (ParallelWorkerNumber + 1), (SiftMorsel *) (*arg_p1));
		else if (arg_n1 == 4)
			(*arg_i0) = ParallelWorkerNumber;
	}
	else if (arg_n0 == 7) {
		if (arg_n1 == 0)
			ConditionVariableInit((ConditionVariable *) (*arg_p0));
		else if (arg_n1 == 1)
			ConditionVariableBroadcast((ConditionVariable *) (*arg_p0));
		else if (arg_n1 == 2) {
			ConditionVariablePrepareToSleep((ConditionVariable *) (*arg_p0));
			while (pg_atomic_read_u32((pg_atomic_uint32 *) (*arg_p1)) == 0)
				ConditionVariableSleep((ConditionVariable *) (*arg_p0), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
			ConditionVariableCancelSleep();
		}
		else if (arg_n1 == 3) {
			QueryCancelPending = true;
			InterruptPending = true;
			SetLatch(MyLatch);
		}
		else if (arg_n1 == 4)
			sift_par_barrier_init((SiftParBarrier *) (*arg_p0));
		else if (arg_n1 == 5)
			sift_par_barrier_join((SiftParMember *) (*arg_p0), (SiftParBarrier *) (*arg_p1), (ParallelContext *) (*arg_p2));
		else if (arg_n1 == 6)
			(*arg_b0) = sift_par_barrier_arrive((SiftParMember *) (*arg_p0), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (arg_n1 == 7)
			sift_par_barrier_await((SiftParMember *) (*arg_p0), (*arg_n2), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (arg_n1 == 8)
			sift_par_barrier_lead((SiftParMember *) (*arg_p0), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (arg_n1 == 9)
			sift_par_barrier_finish((SiftParMember *) (*arg_p0));
		else if (arg_n1 == 10)
			sift_par_barrier_leave((SiftParMember *) (*arg_p0));
	}
	else if (arg_n0 == 8) {
		if (arg_n1 == 0)
			(*arg_i0) = sift_par_pool_threads();
		else if (arg_n1 == 1) {
			const SiftParGroupSpec sp = {.nk = 1, .nsum = 1};
			const SiftParGroupHooks hooks = {.fill = ct_par_fill, .emit = ct_par_emit, .overflow = ct_par_overflow, .arg = (*arg_p0)};
			MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "par test run", ALLOCSET_SMALL_SIZES);
			MemoryContext old = MemoryContextSwitchTo(cx);
			int			w = (int) (*arg_i0);
			uint32		rows = (*arg_n2);
			SiftParArenas *ar = sift_par_arenas_create(cx, w, 1 << 20, (size_t) rows * 64 / w + (32 << 20), 64 << 20);
			SiftErr		se = {0};
			SiftParGroup *g = sift_par_group_create(ar, &sp, (*arg_b0), rows, &hooks, &se);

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
	else if (arg_n0 == 9) {
		if (arg_n1 == 0)
			(*arg_p0) = (void *) sift_dsm_deferred;
		else if (arg_n1 == 1)
			sift_dsm_test_register((const char *) (*arg_p0), (Size) (*arg_i0), ct_dsm_noop);
		else if (arg_n1 == 2)
			(*arg_p1) = sift_dsm_join((const char *) (*arg_p0), (Size) (*arg_i0), (*arg_b0) ? ct_dsm_layout : ct_dsm_noop);
		else if (arg_n1 == 3) {
			bool		failed = false;

			(*arg_b0) = sift_dsm_attach((const char *) (*arg_p0), (Size) (*arg_i0), ct_dsm_noop, &failed, "the test tables", NULL, false) != NULL;
		}
		else if (arg_n1 == 4)
			(*arg_i0) = (int64) sift_dsm_test_magic((*arg_n2));
		else if (arg_n1 == 5) {
			const char *nm = NULL;
			const char *bd = NULL;
			uint64		sz = 0;
			dsm_handle	h = DSM_HANDLE_INVALID;
			uint32		us = 0;

			(*arg_b1) = sift_dsm_entry((int) (*arg_i0), (*arg_b0), &nm, &bd, &sz, &h, &us);
			(*arg_p0) = (void *) nm;
			(*arg_p1) = (void *) bd;
			(*arg_u0) = sz;
			(*arg_n2) = (uint32) h;
			(*arg_n3) = us;
		}
		else if (arg_n1 == 6) {
			dsm_segment *seg = dsm_attach((dsm_handle) (*arg_u0));

			if (seg != NULL)
				dsm_detach(seg);
			(*arg_b0) = seg != NULL;
		}
		else if (arg_n1 == 7)
			(*arg_p0) = sift_shm_registry();
		else if (arg_n1 == 8)
			sift_shm_register_before_exit(ct_exit_lease, Int32GetDatum((int32) (*arg_i0)));
	}
} SIFT_PG_END

#endif /* SIFT_TESTING */

/*
 * host_pg/test_ffi.c - Phase 0 SQL smoke tests exercising the C <-> Rust FFI boundary.
 *
 * Compiled only under SIFT_TESTING=1. Verifies:
 *   1. C -> Rust -> C roundtrip + baseline SWAR popcount
 *   2. Rust panic caught by catch_unwind -> SIFT_INVARIANT (no postmaster crash)
 *   3. PG ReadBuffer error caught by SIFT_HOST_TRY -> Rust RAII Drop -> exact PG rethrow
 *   4. MemoryContextCallback (SiftRsOwned) cleanup on transaction/subtransaction abort
 */


int			sift_agg_par_min_rows = 80000;

#ifdef SIFT_TESTING

#include "access/htup_details.h"
#include "access/relation.h"
#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/lock.h"
#include "storage/lockdefs.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "core/runtime.h"
#include "core/ffi.h"
#include "core/span.h"
#include "postgres/ffi.h"

PG_FUNCTION_INFO_V1(sift_test_rs_roundtrip);
PG_FUNCTION_INFO_V1(sift_test_rs_panic);
PG_FUNCTION_INFO_V1(sift_test_rs_host_err);
PG_FUNCTION_INFO_V1(sift_test_rs_handle_abort);
PG_FUNCTION_INFO_V1(sift_test_card_est);

typedef struct SiftRsCardTestOut {
	double		est_rows;
	double		selectivity;
	double		g_eff;
	double		g_total;
	double		confidence;
	bool		exact_zero;
	bool		used_scope_l2;
	double		ndv_c1;
} SiftRsCardTestOut;

extern SiftStatus sift_rs_test_card_est(uint32 nrows,
										const int64 *c0, const bool *n0,
										const int64 *c1, const bool *n1,
										const int64 *c2, const bool *n2,
										const bool *doc_null, const bool *present,
										const char *pred_text,
										int32 granule_rows, int32 granules_per_part, int32 sample_want,
										SiftRsCardTestOut *out, SiftErrBuf *err);

Datum sift_test_rs_roundtrip(PG_FUNCTION_ARGS) {
	int64		x = PG_GETARG_INT64(0);
	uint64_t	out = 0;

	SIFT_RS_CALL(NULL, sift_rs_selftest_roundtrip((uint64_t) x, &out, &_sift_eb));
	PG_RETURN_INT64((int64) out);
}
Datum sift_test_rs_panic(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_selftest_panic(&_sift_eb));
	PG_RETURN_VOID();
}
Datum sift_test_rs_host_err(PG_FUNCTION_ARGS) {
	Oid			relid = PG_GETARG_OID(0);
	Relation	rel = relation_open(sift_rel_must_exist(relid), AccessShareLock);
	uint64_t	before_drops = 0;
	uint64_t	after_drops = 0;

	sift_rs_selftest_counts(NULL, NULL, &before_drops);
	PG_TRY();
	{
		SIFT_RS_CALL(rel, sift_rs_selftest_host_err((HostRel *) rel, (uint32_t) 0x7FFFFFFEU, &_sift_eb));
	}
	PG_FINALLY();
	{
		relation_close(rel, AccessShareLock);
	}
	PG_END_TRY();
	sift_rs_selftest_counts(NULL, NULL, &after_drops);
	(void) before_drops;
	(void) after_drops;
	PG_RETURN_VOID();
}

/*
 * Allocates a heap-backed Rust handle owned by a child memory context (which we
 * either delete immediately or leave to abort via an explicit PG ERROR when
 * fail=true), and returns the live-handle count observed after cleanup.
 * When fail=true, the caller wraps this in a SAVEPOINT / EXCEPTION block and
 * calls again with fail=false to confirm live == 0 and dropped incremented.
 */
Datum
sift_test_rs_handle_abort(PG_FUNCTION_ARGS)
{
	MemoryContext tmp_cx;
	SiftFfiFrame frame;
	SiftErrBuf	eb;
	void	   *handle;
	uint64_t	live = 0;
	uint64_t	dropped = 0;
	uint64_t	unwind_drops = 0;

	tmp_cx = AllocSetContextCreate(CurTransactionContext,
								   "sift rs handle abort test",
								   ALLOCSET_SMALL_SIZES);
	eb.status = SIFT_STATUS_OK;
	eb.msg[0] = '\0';
	eb.detail[0] = '\0';
	eb.hint[0] = '\0';
	eb.msg_len = 0;
	eb.detail_len = 0;
	eb.hint_len = 0;
	sift_ffi_frame_push(&frame, NULL);
	handle = sift_rs_selftest_handle_new(42, &eb);
	sift_ffi_frame_pop(&frame);
	if (handle == NULL)
		sift_pg_raise_status(&frame, (SiftStatus) eb.status, &eb);

	(void) sift_rs_own(tmp_cx, handle, sift_rs_selftest_handle_drop);

	/* Delete the context (simulating normal reset/abort callback firing) and check counts. */
	MemoryContextDelete(tmp_cx);
	sift_rs_selftest_counts(&live, &dropped, &unwind_drops);

	/* Also verify that an outer abort cleans up a CurTransactionContext-owned handle. */
	if (PG_NARGS() > 0 && !PG_ARGISNULL(0) && PG_GETARG_BOOL(0)) {
		sift_ffi_frame_push(&frame, NULL);
		handle = sift_rs_selftest_handle_new(99, &eb);
		sift_ffi_frame_pop(&frame);
		if (handle == NULL)
			sift_pg_raise_status(&frame, (SiftStatus) eb.status, &eb);
		(void) sift_rs_own(CurTransactionContext, handle, sift_rs_selftest_handle_drop);
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("intentional abort after registering Rust handle")));
	}

	PG_RETURN_INT64((int64) (live == 0 && dropped > 0 ? (int64) dropped : -1));
}

/* ---- Aggregate testing GUCs & advisory gates (agg/ffi.h) ---- */

static bool test_agg_wait;
static int	test_item_gate;

void
sift_agg_test_wait(void)
{
	LOCKTAG		tag;

	if (!test_agg_wait)
		return;
	SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F7, 1, 2);
	(void) LockAcquire(&tag, ShareLock, false, false);
	LockRelease(&tag, ShareLock, false);
}
void sift_agg_test_item_gate(void) { sift_test_hold(test_item_gate); }
static const SiftTestBoolGuc agg_bool_gucs[] = {
	{"sift.test_agg_wait", "Testing: a top-N scan waits, once its source is open and before it reads a unit, and an aggregate scan before it offers a part, for the advisory lock (20983, 1) to be free.", &test_agg_wait},
};

static const SiftTestIntGuc agg_int_gucs[] = {
	{"sift.test_item_gate", "Testing: the participants of a parallel aggregate wait for the advisory lock of this number before each item (0 = none).", &test_item_gate},
	{"sift.test_agg_par_min_rows", "Testing: rows below which an aggregate scan takes no workers (0 = the workers the settings allow, whatever they save).", &sift_agg_par_min_rows, 80000},
};

void sift_agg_define_test_gucs(void) {
	SIFT_TEST_REG_BOOLS(agg_bool_gucs);
	SIFT_TEST_REG_INTS(agg_int_gucs);
}

static void
load_i64_col(ArrayType *a, int expected_n, int64 **vals_out, bool **nulls_out)
{
	Datum	   *d;
	bool	   *nl;
	int			n;
	int64	   *vals;

	deconstruct_array(a, INT8OID, 8, true, 'd', &d, &nl, &n);
	if (n != expected_n)
		ereport(ERROR, (errmsg("the column arrays differ in length")));
	vals = palloc(sizeof(int64) * Max(n, 1));
	for (int i = 0; i < n; i++)
		vals[i] = nl[i] ? 0 : DatumGetInt64(d[i]);
	*vals_out = vals;
	*nulls_out = nl;
}
Datum sift_test_card_est(PG_FUNCTION_ARGS) {
	ArrayType  *a0 = PG_GETARG_ARRAYTYPE_P(0);
	int			n = ArrayGetNItems(ARR_NDIM(a0), ARR_DIMS(a0));
	int64	   *cols[3];
	bool	   *nulls[3];
	Datum	   *dd;
	Datum	   *pd;
	bool	   *dn;
	bool	   *pn;
	bool	   *present;
	int			n2;
	char	   *pred_text = text_to_cstring(PG_GETARG_TEXT_PP(5));
	TupleDesc	tupdesc;
	SiftRsCardTestOut est;
	Datum		v[8];
	bool		vnull[8] = {false};

	load_i64_col(a0, n, &cols[0], &nulls[0]);
	load_i64_col(PG_GETARG_ARRAYTYPE_P(1), n, &cols[1], &nulls[1]);
	load_i64_col(PG_GETARG_ARRAYTYPE_P(2), n, &cols[2], &nulls[2]);
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(3), BOOLOID, 1, true, 'c', &dd, &dn, &n2);
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(4), BOOLOID, 1, true, 'c', &pd, &pn, &n2);
	present = palloc(sizeof(bool) * Max(n, 1));
	for (int i = 0; i < n; i++)
		present[i] = !pn[i] && DatumGetBool(pd[i]);
	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	SIFT_RS_CALL(NULL, sift_rs_test_card_est((uint32) n,
											 cols[0], nulls[0],
											 cols[1], nulls[1],
											 cols[2], nulls[2],
											 dn, present, pred_text,
											 PG_GETARG_INT32(6),
											 PG_GETARG_INT32(7),
											 PG_GETARG_INT32(8),
											 &est, &_sift_eb));
	v[0] = Float8GetDatum(est.est_rows);
	v[1] = Float8GetDatum(est.selectivity);
	v[2] = Float8GetDatum(est.g_eff);
	v[3] = Float8GetDatum(est.g_total);
	v[4] = Float8GetDatum(est.confidence);
	v[5] = BoolGetDatum(est.exact_zero);
	v[6] = BoolGetDatum(est.used_scope_l2);
	v[7] = Float8GetDatum(est.ndv_c1);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, v, vnull)));
}

#endif							/* SIFT_TESTING */
