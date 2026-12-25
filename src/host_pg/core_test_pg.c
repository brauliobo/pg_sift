/*
 * host_pg/core_test_pg.c - Thin PG_FUNCTION_INFO_V1 SQL test trampolines,
 * worker/AM entrypoints, and irreducible `SIFT_HOST_TRY`-guarded PG C-API test
 * leaf primitives (`SIFT_TESTING` only). All 122 SQL test harnesses, loops,
 * state machines, and verification logic live in Rust (`r3_core_ffi::core_test`
 * under `#[cfg(feature = "testing")]`).
 */
#include "postgres.h"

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
#include "tcop/tcopprot.h"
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
#include "col/f1/build.h"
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
#include "core/format_ux.h"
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
#include "core/progress_internal.h"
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

int			sift_test_tail_wait_gate = 0;
uint32_t	sift_ring_test_start;
uint64_t	sift_backend_visits[SIFT_RESOURCE_COUNT];
uint64		sift_lease_block0_x_locks[SIFT_B0_SITES];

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

SiftStatus	sift_core_test_pg_op(uint32 op, SiftCoreTestArgs *a, SiftErrBuf *err);
void	   *sift_core_test_guc_var(uint32 id);

static void *volatile leak_sink;
static char *crash_point_setting = NULL;
static bool ct_mem_check = true;
static bool ct_mem_kinds = false;
static bool ct_mem_trace = false;
static double ct_mem_budget_scale = 1.0;

void *
sift_core_test_guc_var(uint32 id)
{
	static void *const vars[] = {
		/* 0..45 bool GUCs: handler (41) + store (5) */
		&sift_test_bitmap_no_visible, &sift_test_load_reap_late, &sift_test_create_format1, &sift_test_headered_strings,
		&sift_test_quiet_build_notice, &sift_test_lookup_reverse_dims, &sift_test_no_supersede, &sift_test_tombs_at_once,
		&sift_test_no_log_reap, &sift_test_no_log_hide, &sift_test_no_heapfree, &sift_test_hf_ignore_tombs,
		&sift_test_hf_ignore_stamp, &sift_test_supersede_scan, &sift_test_no_track, &sift_test_wbuf_narrow,
		&sift_test_no_roots, &sift_test_no_chain_root, &sift_test_progress_off, &sift_test_check_gate,
		&sift_test_alter_gate, &sift_test_step_gate, &sift_test_repair_gate, &sift_test_count_gate,
		&sift_test_cleanup_gate, &sift_test_stay_gate, &sift_test_shrink_gate, &sift_test_merge_gate,
		&sift_test_worker_gate, &sift_test_release_gate, &sift_test_export_gate, &sift_test_drop_gate,
		&sift_test_build_gate, &sift_test_par_gate, &sift_test_rebuild_gate, &sift_test_intern_gate,
		&sift_test_ahead_cold, &sift_test_space_error, &sift_test_scope_fail_cold_contrib, &sift_test_absorb_live_row,
		&sift_test_scope_force_dense, &sift_test_no_heap_positions, &sift_test_run_gap, &sift_test_crash_chain,
		&sift_test_crash_worker, &sift_test_cut_with_standby,
		/* 46..50 bool GUCs: btree (1) + memtrack (3) + cache_stress (1) */
		&sift_test_col_btree_gate_open, &ct_mem_kinds, &ct_mem_trace, &ct_mem_check, &sift_cache_stress,
		/* 51..115 int GUCs: handler (40) + store (11) + btree (14) */
		&sift_grouped_min_df, &sift_test_segfmt, &sift_prefix_gather_kb, &sift_test_rank_mode,
		&sift_docdir_min_sb, &sift_test_run_docs, &sift_test_compact_parallel_workers, &sift_test_par_workers,
		&sift_test_range_pieces, &sift_test_build_worker_postings, &sift_test_range_bytes, &sift_test_bitmap_bulk_rows,
		&sift_test_load_publish, &sift_test_load_unit_bytes, &sift_test_load_segment_kb, &sift_test_vacuum_batch_bytes,
		&sift_test_fanin, &sift_test_segment_postings, &sift_test_vis_pause, &sift_test_clog_horizon,
		&sift_test_mutant, &sift_test_tail_wait_gate, &sift_test_bulkdelete_gate, &sift_test_vis_jitter_us,
		&sift_test_blob_max, &sift_test_dict_max, &sift_test_pool_blocks, &sift_test_page_text,
		&sift_test_fail_merge, &sift_test_fail_who, &sift_test_progress_gate, &sift_test_worker_lease_ms,
		&sift_test_space_crash, &sift_test_phase_gate, &sift_test_dead_windows, &sift_test_build_peak,
		&sift_test_esc_buckets, &sift_test_fail_contrib_level, &sift_test_preagg_cancel_runs, &sift_test_fail_relink_rewrite,
		&sift_test_fail_pages, &sift_test_disk_blocks, &sift_test_merge_max_kb, &sift_test_room_segments,
		&sift_test_crash_dir, &sift_test_crash_kind, &sift_test_crash_clear, &sift_test_dir_flat_max,
		&sift_test_dir_leaf_max, &sift_test_dir_root_max, &sift_test_max_extents, &sift_test_col_build_btree,
		&sift_test_col_build_source_used, &sift_test_col_build_spill_said, &sift_test_col_choose_mutant, &sift_test_col_btree_entries,
		&sift_test_col_btree_visible, &sift_test_col_btree_blocks, &sift_test_col_pick_cache_blocks, &sift_test_col_pick_entries,
		&sift_test_col_pick_blocks, &sift_test_col_pick_reads, &sift_test_col_pick_random, &sift_test_col_pick_spool_bytes,
		&sift_test_col_pick_walk_bytes,
		/* 116..118 real GUCs + 119 string GUC + 120..123 misc test globals */
		&sift_test_col_pick_random_us, &sift_test_col_pick_seq_us, &ct_mem_budget_scale, &crash_point_setting,
		&sift_test_dir_updates, &sift_test_clears, &sift_test_sr_demand, &sift_test_sr_ahead
	};

	return id < lengthof(vars) ? vars[id] : NULL;
}

extern void sift_core_test_pg_op_a(uint32 op, SiftCoreTestArgs *a);

/* ---- Irreducible C callbacks & Linux signal-handler RSS sampler ---- */

#ifdef __linux__
static int	rss_fd = -1;
static timer_t rss_timer;
static bool rss_running;
static volatile int64 rss_peak_kb;

static int64
rss_anon_kb(void)
{
	uint8		buf[4096];
	ssize_t		n = pread(rss_fd, buf, sizeof(buf), 0);

	return n > 0 ? sift_rs_parse_rss_anon_kb(buf, (size_t) n) : 0;
}

static void
rss_handler(int signo pg_attribute_unused())
{
	int			saved = errno;
	int64		kb = rss_anon_kb();

	if (kb > rss_peak_kb)
		rss_peak_kb = kb;
	errno = saved;
}
#endif

static void ct_crash_dir_assign(int newval, void *extra) { sift_rs_core_test_guc_assign(0, newval, extra); }
static void ct_crash_clear_assign(int newval, void *extra) { sift_rs_core_test_guc_assign(1, newval, extra); }
static bool ct_cp_check(char **nv, void **ex, GucSource src pg_attribute_unused()) { return sift_rs_core_test_guc_check(nv, ex); }
static void ct_cp_assign(const char *nv pg_attribute_unused(), void *ex) { sift_rs_core_test_guc_assign(2, 0, ex); }
static void ct_exit_leak(int code, Datum arg) { sift_rs_core_test_cb(1, NULL, NULL, code, (uint64) arg); }
static void ct_exit_marks(int code, Datum arg) { sift_rs_core_test_cb(2, NULL, NULL, code, (uint64) arg); }
static void ct_serial_rel(void *arg) { sift_rs_core_test_cb(4, arg, NULL, 0, 0); }
static void ct_burn_inval(Datum arg pg_attribute_unused(), Oid relid pg_attribute_unused()) {}
static uint64 ct_dummy_oldest(void *c pg_attribute_unused()) { return UINT64_MAX; }
static bool ct_dummy_evict(void *c pg_attribute_unused()) { return false; }
static const SiftCacheKind ct_dummy_kind = {.name = "test_dummy", .oldest = ct_dummy_oldest, .evict_one = ct_dummy_evict};

static void
ct_set_in_vacuum(bool on)
{
	LWLockAcquire(ProcArrayLock, LW_EXCLUSIVE);
	if (on)
		MyProc->statusFlags |= PROC_IN_VACUUM;
	else
		MyProc->statusFlags &= ~PROC_IN_VACUUM;
	ProcGlobal->statusFlags[MyProc->pgxactoff] = MyProc->statusFlags;
	LWLockRelease(ProcArrayLock);
}

static void
ct_mem_root_op(uint32 op, SiftCoreTestArgs *a)
{
	if (op == 5)
	{
		/* Leak, RSS, Memtrack, and GUC registration leaves. */
		if (a->n[0] == 0)
			on_proc_exit(a->n[1] == 0 ? ct_exit_leak : ct_exit_marks, 0);
		else if (a->n[0] == 1)
		{
			MemoryContext p = (MemoryContext) (a->p[0] ? a->p[0] : TopMemoryContext);

			a->p[1] = p ? p->firstchild : NULL;
			a->p[2] = p ? p->nextchild : NULL;
			a->p[3] = p ? (void *) p->name : NULL;
			a->b[0] = p == MessageContext;
			a->u[0] = p ? (uint64) MemoryContextMemAllocated(p, a->b[1]) : 0;
			a->p[4] = p ? MemoryContextGetParent(p) : NULL;
		}
		else if (a->n[0] == 2)
		{
			Oid			relid = (Oid) a->n[2];

			if (a->n[1] == 1)
			{
				Relation	r = relation_open(relid, AccessShareLock);

				(void) ReadBuffer(r, 0);
				relation_close(r, NoLock);
			}
			else if (a->n[1] == 2)
				(void) RelationIdGetRelation(relid);
			else if (a->n[1] == 3)
			{
				TupleDesc	td = CreateTemplateTupleDesc(1);

				TupleDescInitEntry(td, 1, "leaked", INT4OID, -1, 0);
				sift_tupdesc_finalize(td);
				td->tdrefcount = 1;
				PinTupleDesc(td);
			}
			else if (a->n[1] == 4)
				(void) RegisterSnapshot(GetLatestSnapshot());
			else if (a->n[1] == 5)
			{
				Relation	r = relation_open(relid, AccessShareLock);

				UnlockPage(r, 0, ExclusiveLock);
				relation_close(r, AccessShareLock);
			}
			else if (a->n[1] == 6)
				(void) BufFileCreateTemp(false);
			else if (a->n[1] == 7)
				(void) dsm_create(4096, 0);
			else if (a->n[1] == 8)
				sift_dsm_test_leak_user();
			else if (a->n[1] == 9)
				(void) AllocSetContextCreate(TopMemoryContext, "sift leaked", ALLOCSET_SMALL_SIZES);
			else if (a->n[1] == 10)
			{
				leak_sink = MemoryContextAlloc(TopMemoryContext, 100);
				leak_sink = NULL;
			}
			else if (a->n[1] == 11)
			{
				for (int i = 0; i < 256; i++)
					leak_sink = malloc(1000 + i);
				leak_sink = NULL;
			}
		}
		else if (a->n[0] == 3)
		{
#ifdef __GLIBC__
			struct mallinfo2 mi;

			if (a->b[0])
				malloc_trim(0);
			mi = mallinfo2();
			a->u[0] = mi.arena;
			a->u[1] = mi.uordblks;
			a->u[2] = mi.fordblks;
			a->u[3] = mi.hblkhd;
			a->b[1] = true;
#else
			a->b[1] = false;
#endif
		}
		else if (a->n[0] == 4)
		{
#ifdef PR_SET_THP_DISABLE
			if (prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0) != 0)
				elog(ERROR, "could not disable transparent huge pages: %m");
#endif
		}
		else if (a->n[0] == 5)
		{
#ifdef __linux__
			if (!a->b[0])
			{
				struct sigevent ev = {0};
				struct sigaction sa = {0};
				struct itimerspec its = {{0, 100000}, {0, 100000}};

				if (rss_running)
					elog(ERROR, "the memory peak is already measured");
				if (rss_fd < 0 && (rss_fd = open("/proc/self/status", O_RDONLY | O_CLOEXEC)) < 0)
					elog(ERROR, "could not open /proc/self/status: %m");
				rss_peak_kb = rss_anon_kb();
				sa.sa_handler = rss_handler;
				sa.sa_flags = SA_RESTART;
				sigemptyset(&sa.sa_mask);
				if (sigaction(SIGRTMIN, &sa, NULL) != 0)
					elog(ERROR, "could not install the sampling handler: %m");
				ev.sigev_notify = SIGEV_SIGNAL;
				ev.sigev_signo = SIGRTMIN;
				if (timer_create(CLOCK_MONOTONIC, &ev, &rss_timer) != 0 || timer_settime(rss_timer, 0, &its, NULL) != 0)
					elog(ERROR, "could not start the sampling timer: %m");
				rss_running = true;
				a->i[0] = rss_peak_kb;
			}
			else if (!rss_running)
				a->i[0] = 0;
			else
			{
				int64		kb;

				timer_delete(rss_timer);
				rss_running = false;
				kb = rss_anon_kb();
				if (kb > rss_peak_kb)
					rss_peak_kb = kb;
				a->i[0] = rss_peak_kb;
			}
#else
			elog(ERROR, "the memory peak is measured on Linux only");
#endif
		}
		else if (a->n[0] == 6)
		{
			/* Memtrack / admission / RSS probe leaves. */
			if (a->n[1] == 0)
				sift_mem_init((SiftMemTracker *) a->p[0], (const char *) a->p[1], CurrentMemoryContext, true, (SiftBudgetClass) a->n[2], (int) a->i[0], (int) a->i[1]);
			else if (a->n[1] == 1)
				a->p[1] = sift_mem_alloc((SiftMemTracker *) a->p[0], ((SiftMemTracker *) a->p[0])->root_cx, (Size) a->u[0]);
			else if (a->n[1] == 2)
			{
				volatile bool ok = false;
				SiftMemTracker *t = (SiftMemTracker *) a->p[0];

				SIFT_PG_TRY_QUIET();
				{
					char	   *nx = sift_mem_alloc(t, t->root_cx, (Size) a->u[0]);

					memset(nx, 1, (Size) a->u[0]);
					ok = true;
				}
				SIFT_PG_CATCH_QUIET();
				{
					if (geterrcode() != ERRCODE_PROGRAM_LIMIT_EXCEEDED)
						PG_RE_THROW();
					FlushErrorState();
				}
				SIFT_PG_END_TRY_QUIET();
				a->b[0] = ok;
			}
			else if (a->n[1] == 3)
				a->b[0] = sift_mem_would_exceed((SiftMemTracker *) a->p[0], (Size) a->u[0]);
			else if (a->n[1] == 4)
			{
				SiftParMemBudget *sh = (SiftParMemBudget *) a->p[0];

				a->b[0] = sift_par_budget_init(sh, a->u[0], a->u[1]);
				a->u[2] = a->b[0] ? sift_par_budget_worker_limit(sh, 4, SIFT_PAR_BUDGET_MIN_SLICE) : 0;
				a->u[3] = pg_atomic_read_u64(&sh->reserved_bytes);
			}
			else if (a->n[1] == 5)
			{
				a->u[0] = (uint64) sift_shm_mem_admitted();
				a->u[1] = (uint64) get_hash_memory_limit();
				a->u[2] = (uint64) sift_mem_used((SiftMemTracker *) a->p[0]);
			}
			else if (a->n[1] == 6)
			{
				MemoryContextCallback *cb = MemoryContextAlloc(TopTransactionContext, sizeof(*cb));

				cb->func = ct_serial_rel;
				cb->arg = a->p[0];
				MemoryContextRegisterResetCallback((MemoryContext) a->p[0], cb);
			}
			else if (a->n[1] == 7)
				(void) sift_maint_worker_rss_check(sift_maint_table(), (SiftRssReleaseReport *) a->p[0]);
		}
		else if (a->n[0] == 7)
		{
			/* Register custom test GUC from Rust table. */
			const char *name = (const char *) a->p[0];
			const char *desc = (const char *) a->p[1];
			void	   *var = sift_core_test_guc_var(a->n[2]);

			if (a->n[1] == 0)
				DefineCustomBoolVariable(name, desc, NULL, (bool *) var, a->b[0], PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
			else if (a->n[1] == 1)
				DefineCustomIntVariable(name, desc, NULL, (int *) var, (int) a->i[0], (int) a->i[1], (int) a->i[2], PGC_USERSET,
										GUC_NOT_IN_SAMPLE | (int) a->n[3], NULL,
										a->u[0] == 1 ? ct_crash_dir_assign : (a->u[0] == 2 ? ct_crash_clear_assign : NULL), NULL);
			else if (a->n[1] == 2)
			{
				double		boot;
				double		lo;
				double		hi;

				memcpy(&boot, &a->u[0], 8);
				memcpy(&lo, &a->u[1], 8);
				memcpy(&hi, &a->u[2], 8);
				DefineCustomRealVariable(name, desc, NULL, (double *) var, boot, lo, hi, PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
			}
			else if (a->n[1] == 3)
				DefineCustomStringVariable(name, desc, NULL, (char **) var, "", PGC_USERSET, GUC_NOT_IN_SAMPLE, ct_cp_check, ct_cp_assign, NULL);
		}
	}
	else if (op == 6)
	{
		/* Root tests: cache, filter, phase, part_lock, restrict, wal_conflict, errctx, extlock. */
		if (a->n[0] == 0)
		{
			a->u[0] = (uint64) sift_cache_total_bytes();
			a->u[1] = (uint64) sift_shm_backend_cache_reserved();
			a->u[2] = (uint64) sift_shm_server_memory_used();
			a->u[3] = (uint64) sift_shm_server_memory_limit();
			a->n[1] = SIFT_CACHE_MAX_KINDS;
		}
		else if (a->n[0] == 1)
		{
			if (a->n[1] == 0)
				a->b[0] = sift_cache_commit();
			else if (a->n[1] == 1)
				a->b[0] = sift_cache_room((Size) a->u[0]);
			else if (a->n[1] == 2)
				a->b[0] = sift_shm_mem_admit((Size) a->u[0]);
			else if (a->n[1] == 3)
				sift_shm_mem_release((Size) a->u[0]);
			else if (a->n[1] == 4)
				sift_cache_register(&ct_dummy_kind);
		}
		else if (a->n[0] == 2)
		{
			TIDBitmap  *tbm = tbm_create(64 * 1024 * 1024, NULL);
			int			ntid = (int) a->i[0];
			int			nlossy = (int) a->i[1];
			int64	   *blks = (int64 *) a->p[1];

			if (ntid > 0)
				tbm_add_tuples(tbm, (ItemPointer) a->p[0], ntid, false);
			for (int i = 0; i < nlossy; i++)
				tbm_add_page(tbm, (BlockNumber) blks[i]);
			a->p[2] = sift_filter_build(tbm, (Size) a->i[2], CurrentMemoryContext);
			tbm_free(tbm);
		}
		else if (a->n[0] == 3)
			a->i[0] = (int64) sift_meta_peek_format((Relation) a->p[0]).major * (sift_meta_peek_format((Relation) a->p[0]).status == SIFT_FMT_EMPTY ? 0 : 1);
		else if (a->n[0] == 4)
		{
			RelFileLocator loc = {.spcOid = 1, .dbOid = 2, .relNumber = (RelFileNumber) a->n[2]};

			if (a->n[1] == 0)
				a->i[0] = (int64) sift_part_lock_stripe(&loc, (int32) a->i[0]);
			else if (a->n[1] == 1)
				a->b[0] = sift_part_lock_conditional(&loc, (int32) a->i[0], a->b[0] ? LW_EXCLUSIVE : LW_SHARED);
			else if (a->n[1] == 2)
				sift_part_unlock(&loc, (int32) a->i[0]);
			else if (a->n[1] == 3)
				sift_part_lock_pair(&loc, (int32) a->i[0], (int32) a->i[1]);
			else if (a->n[1] == 4)
				sift_part_unlock_pair(&loc, (int32) a->i[0], (int32) a->i[1]);
		}
		else if (a->n[0] == 5)
		{
			/* `sift._test_phases` (uses X-macro `SIFT_BOUND_INPUTS` and `sift_resources[]`). */
			ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;
			Jsonb	   *inputs = (Jsonb *) a->p[1];
			SiftPhaseInputs in = sift_phase_inputs();

			if (!JB_ROOT_IS_OBJECT(inputs))
				ereport(ERROR, (errmsg("expected an object of phase inputs")));
#define X(name) do { \
	JsonbValue _v; \
	if (getKeyJsonValueFromContainer(&inputs->root, #name, strlen(#name), &_v)) { \
		char *_s; char *_e; uint64 _n; \
		if (_v.type != jbvNumeric) ereport(ERROR, (errmsg("expected an unsigned integer for %s", #name))); \
		_s = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(_v.val.numeric))); \
		errno = 0; _n = strtoull(_s, &_e, 10); \
		if (*_s == '-' || *_e || errno) ereport(ERROR, (errmsg("expected an unsigned integer for %s", #name))); \
		in.name = sift_bound_value(_n); \
	} \
} while (0);
			SIFT_BOUND_INPUTS(X)
#undef X
			InitMaterializedSRF((FunctionCallInfo) a->p[0], 0);
			for (int i = 0; i < SIFT_RESOURCE_COUNT; i++)
			{
				SiftBoundValue bnd = sift_resource_bound(i, &in);
				Datum		vals[10];
				bool		nuls[10] = {false};
				const SiftPhase *p = sift_resource_identity(i, vals, &vals[2]);
				ExplainState *es = NewExplainState();

				es->format = EXPLAIN_FORMAT_JSON;
				ExplainBeginOutput(es);
				ExplainOpenGroup("Sift Resource", NULL, true, es);
				sift_explain_resource(es, i);
				ExplainCloseGroup("Sift Resource", NULL, true, es);
				ExplainEndOutput(es);
				vals[6] = CStringGetTextDatum(p->test_id);
				nuls[7] = !bnd.known;
				if (bnd.known)
					vals[7] = DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf(UINT64_FORMAT, bnd.value)), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
				vals[8] = DirectFunctionCall1(jsonb_in, CStringGetDatum(es->str->data));
				nuls[9] = sift_resources[i].role != SIFT_ROLE_visit;
				vals[9] = Int64GetDatum(sift_backend_visits[i]);
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, vals, nuls);
			}
		}
		else if (a->n[0] == 6)
		{
			/* `sift._test_catalog_write` with PG_TRY restoring PROC_IN_VACUUM. */
			Oid			oa = (Oid) a->n[2];
			Oid			ob = (Oid) a->n[3];
			int			k = (int) a->n[1];
			ObjectAddress from;
			ObjectAddress to;

			ObjectAddressSet(from, RelationRelationId, oa);
			ObjectAddressSet(to, RelationRelationId, ob);
			if (a->b[0])
				ct_set_in_vacuum(true);
			PG_TRY();
			{
				if (k == 0)
				{
					Relation	pgc = table_open(RelationRelationId, RowExclusiveLock);
					HeapTuple	tup = SearchSysCacheCopy1(RELOID, ObjectIdGetDatum(oa));

					sift_cat_update(pgc, tup);
					table_close(pgc, RowExclusiveLock);
				}
				else if (k == 1)
					sift_cat_insert(NULL, NULL);
				else if (k == 2)
					sift_cat_delete(NULL, NULL);
				else if (k == 3)
					sift_depend(&from, &to, DEPENDENCY_NORMAL);
				else if (k == 4)
					sift_undepend(RelationRelationId, oa, DEPENDENCY_NORMAL, RelationRelationId, ob);
				else if (k == 5)
					(void) sift_create_trigger(NULL, oa, ob);
				else
					sift_drop_object(&from);
			}
			PG_FINALLY();
			{
				if (a->b[0])
					ct_set_in_vacuum(false);
			}
			PG_END_TRY();
		}
		else if (a->n[0] == 7)
		{
			if (a->n[1] == 0)
				a->b[0] = sift_wal_snapshot_conflict((Relation) a->p[0], InvalidBlockNumber, FullTransactionIdFromU64(a->u[0]));
			else if (a->n[1] == 1)
				sift_errctx_push((SiftErrCtx *) a->p[0], (Oid) a->n[2]);
			else if (a->n[1] == 2)
				sift_errctx_pop((SiftErrCtx *) a->p[0]);
			else if (a->n[1] == 3)
				ereport(LOG_SERVER_ONLY, (errhidestmt(true), errmsg_internal("sift test: a report under the error context of an index")));
			else if (a->n[1] == 4)
			{
				CatalogCacheFlushCatalog(RelationRelationId);
				CatalogCacheFlushCatalog(NamespaceRelationId);
			}
			else if (a->n[1] == 5)
				sift_extension_lock((Relation) a->p[0]);
			else if (a->n[1] == 6)
				sift_extension_unlock((Relation) a->p[0]);
			else if (a->n[1] == 7)
				sift_extension_prepare((Relation) a->p[0]);
			else if (a->n[1] == 8)
				sift_extension_release((Relation) a->p[0]);
			else if (a->n[1] == 9)
				CacheRegisterRelcacheCallback(ct_burn_inval, (Datum) 0);
			else if (a->n[1] == 10)
			{
				const char *m = (const char *) a->p[1];

				if (a->n[2] == 0)
					SIFT_DAMAGE_INDEX((Relation) a->p[0], errmsg("%s", m));
				else if (a->n[2] == 1)
					SIFT_DAMAGE_DATA((Relation) a->p[0], errmsg("%s", m));
				else if (a->n[2] == 2)
					SIFT_DAMAGE_OTHER_DATA(errmsg("%s", m));
				else if (a->n[2] == 3)
					SIFT_DAMAGE_OTHER_INDEX(errmsg("%s", m));
			}
		}
	}
}

SiftStatus
sift_core_test_pg_op(uint32 op, SiftCoreTestArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		if (op <= 4)
			sift_core_test_pg_op_a(op, a);
		else
			ct_mem_root_op(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- Worker entrypoints, sift_store_test IndexAmRoutine, and 121 SQL trampolines ---- */

PGDLLEXPORT void sift_test_maint_pg_worker_main(Datum main_arg);
PGDLLEXPORT void sift_morsel_test_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_test_par_barrier_worker(dsm_segment *seg, shm_toc *toc);

void sift_test_maint_pg_worker_main(Datum main_arg)
{
	SIFT_RS_CALL(NULL, sift_rs_core_test_worker(0, (void *) (uintptr_t) main_arg, NULL, &_sift_eb));
}
void sift_morsel_test_worker(dsm_segment *seg, shm_toc *toc)
{
	SIFT_RS_CALL(NULL, sift_rs_core_test_worker(1, seg, toc, &_sift_eb));
}
void sift_test_par_barrier_worker(dsm_segment *seg, shm_toc *toc)
{
	SIFT_RS_CALL(NULL, sift_rs_core_test_worker(2, seg, toc, &_sift_eb));
}

static IndexBuildResult *ct_ambuild(Relation h, Relation i, IndexInfo *info)
{
	void	   *res = NULL;

	SIFT_RS_CALL(i, sift_rs_core_test_am_build(h, i, info, &res, &_sift_eb));
	return (IndexBuildResult *) res;
}
static void ct_ambuildempty(Relation i)
{
	SIFT_RS_CALL(i, sift_rs_core_test_am_buildempty(i, &_sift_eb));
}
static bool ct_aminsert(Relation i pg_attribute_unused(), Datum *v pg_attribute_unused(), bool *n pg_attribute_unused(), ItemPointer t pg_attribute_unused(), Relation h pg_attribute_unused(), IndexUniqueCheck c pg_attribute_unused(), bool u pg_attribute_unused(), IndexInfo *in pg_attribute_unused()) { return false; }
static IndexBulkDeleteResult *ct_ambulkdelete(IndexVacuumInfo *i pg_attribute_unused(), IndexBulkDeleteResult *s, IndexBulkDeleteCallback cb pg_attribute_unused(), void *st pg_attribute_unused()) { return s ? s : palloc0(sizeof(IndexBulkDeleteResult)); }
static IndexBulkDeleteResult *ct_amvacuumcleanup(IndexVacuumInfo *i pg_attribute_unused(), IndexBulkDeleteResult *s) { return s; }
static void ct_amcostestimate(struct PlannerInfo *r pg_attribute_unused(), struct IndexPath *p pg_attribute_unused(), double l pg_attribute_unused(), Cost *s, Cost *t, Selectivity *sel, double *c, double *pg)
{
	*s = *t = 1.0e10;
	*sel = 1.0;
	*c = 0.0;
	*pg = 1.0;
}
static bytea *ct_amoptions(Datum r pg_attribute_unused(), bool v pg_attribute_unused()) { return NULL; }
static bool ct_amvalidate(Oid o pg_attribute_unused()) { return true; }
static IndexScanDesc ct_ambeginscan(Relation i pg_attribute_unused(), int nk pg_attribute_unused(), int no pg_attribute_unused())
{
	elog(ERROR, "sift_store_test indexes cannot be scanned");
	pg_unreachable();
}
static void ct_amrescan(IndexScanDesc s pg_attribute_unused(), ScanKey k pg_attribute_unused(), int nk pg_attribute_unused(), ScanKey o pg_attribute_unused(), int no pg_attribute_unused()) {}
static void ct_amendscan(IndexScanDesc s pg_attribute_unused()) {}

PG_FUNCTION_INFO_V1(sift_test_am_handler);
Datum
sift_test_am_handler(PG_FUNCTION_ARGS)
{
	IndexAmRoutine *am = makeNode(IndexAmRoutine);

	am->amstrategies = 1;
	am->amkeytype = InvalidOid;
	am->ambuild = ct_ambuild;
	am->ambuildempty = ct_ambuildempty;
	am->aminsert = ct_aminsert;
	am->ambulkdelete = ct_ambulkdelete;
	am->amvacuumcleanup = ct_amvacuumcleanup;
	am->amcostestimate = ct_amcostestimate;
	am->amoptions = ct_amoptions;
	am->amvalidate = ct_amvalidate;
	am->ambeginscan = ct_ambeginscan;
	am->amrescan = ct_amrescan;
	am->amendscan = ct_amendscan;
	PG_RETURN_POINTER(am);
}

static Datum
core_test_dispatch(uint32 id, FunctionCallInfo fcinfo)
{
	uint64		res = 0;
	bool		is_null = false;

	SIFT_RS_CALL(NULL, sift_rs_core_test_dispatch(id, fcinfo, &res, &is_null, &_sift_eb));
	if (is_null)
		PG_RETURN_NULL();
	return (Datum) res;
}

#define SIFT_CT_SQL(fn, id) \
	PG_FUNCTION_INFO_V1(fn); \
	Datum fn(PG_FUNCTION_ARGS) { return core_test_dispatch((id), fcinfo); }

SIFT_CT_SQL(sift_test_dir_edit, 1)
SIFT_CT_SQL(sift_test_dir_list, 2)
SIFT_CT_SQL(sift_test_dir_info, 3)
SIFT_CT_SQL(sift_test_dir_check, 4)
SIFT_CT_SQL(sift_test_dir_read_stale, 5)
SIFT_CT_SQL(sift_test_dir_parts, 6)
SIFT_CT_SQL(sift_test_dir_blocks, 7)
SIFT_CT_SQL(sift_test_dir_part_bounds, 8)
SIFT_CT_SQL(sift_test_dir_nest, 9)
SIFT_CT_SQL(sift_test_dir_nested, 10)
SIFT_CT_SQL(sift_test_dir_prefix, 11)
SIFT_CT_SQL(sift_test_live_repair, 12)
SIFT_CT_SQL(sift_test_seg_write, 14)
SIFT_CT_SQL(sift_test_f1_check_header, 15)
SIFT_CT_SQL(sift_test_seg_read, 16)
SIFT_CT_SQL(sift_test_seg_drop, 17)
SIFT_CT_SQL(sift_test_segments, 18)
SIFT_CT_SQL(sift_test_segment_reads, 19)
SIFT_CT_SQL(sift_test_journal_work, 20)
SIFT_CT_SQL(sift_test_pjdir_info, 21)
SIFT_CT_SQL(sift_test_pjdir_corrupt_crc, 22)
SIFT_CT_SQL(sift_test_pacer_starve, 23)
SIFT_CT_SQL(sift_test_pacer_yield, 24)
SIFT_CT_SQL(sift_test_pacer_foreground, 25)
SIFT_CT_SQL(sift_test_pacer_reset, 26)
SIFT_CT_SQL(sift_test_pacer_snapshot, 27)
SIFT_CT_SQL(sift_test_pacer_wal_rate, 28)
SIFT_CT_SQL(sift_test_f2_step_budget, 29)
SIFT_CT_SQL(sift_test_maint_enqueue, 30)
SIFT_CT_SQL(sift_test_maint_enqueue_ex, 31)
SIFT_CT_SQL(sift_test_maint_enqueue_part, 32)
SIFT_CT_SQL(sift_test_maint_idle_diag, 33)
SIFT_CT_SQL(sift_test_maint_stats, 34)
SIFT_CT_SQL(sift_test_maint_rel_stats, 35)
SIFT_CT_SQL(sift_test_maint_part_attempts, 36)
SIFT_CT_SQL(sift_test_maint_can_write, 37)
SIFT_CT_SQL(sift_test_maint_budgeted_step, 38)
SIFT_CT_SQL(sift_test_maint_step_spent, 39)
SIFT_CT_SQL(sift_test_maint_queue_diag, 40)
SIFT_CT_SQL(sift_test_worker_slots, 41)
SIFT_CT_SQL(sift_test_maint_workers_hold, 42)
SIFT_CT_SQL(sift_test_maint_workers, 43)
SIFT_CT_SQL(sift_test_maint_rescan, 44)
SIFT_CT_SQL(sift_test_maint_delay, 45)
SIFT_CT_SQL(sift_test_maint_build, 46)
SIFT_CT_SQL(sift_test_exhaust_main_shmem, 47)
SIFT_CT_SQL(sift_test_maint_pg_worker, 48)
SIFT_CT_SQL(sift_test_leak, 49)
SIFT_CT_SQL(sift_test_malloc_stats, 50)
SIFT_CT_SQL(sift_test_thp_disable, 51)
SIFT_CT_SQL(sift_test_rss_peak_start, 52)
SIFT_CT_SQL(sift_test_rss_peak_stop, 53)
SIFT_CT_SQL(sift_test_errctx_report, 54)
SIFT_CT_SQL(sift_test_mem_highwater, 55)
SIFT_CT_SQL(sift_test_mem_kinds_fn, 56)
SIFT_CT_SQL(sift_test_mem_trace_fn, 57)
SIFT_CT_SQL(sift_test_mem_admitted, 58)
SIFT_CT_SQL(sift_test_mem_admission, 59)
SIFT_CT_SQL(sift_test_maint_rss_probe, 60)
SIFT_CT_SQL(sift_test_morsel_par, 61)
SIFT_CT_SQL(sift_test_morsel_weighted, 62)
SIFT_CT_SQL(sift_test_par_group, 63)
SIFT_CT_SQL(sift_test_par_barrier, 64)
SIFT_CT_SQL(sift_test_dsm_deferred, 65)
SIFT_CT_SQL(sift_test_dsm_register, 66)
SIFT_CT_SQL(sift_test_dsm_join, 67)
SIFT_CT_SQL(sift_test_dsm_layout, 68)
SIFT_CT_SQL(sift_test_dsm_attach, 69)
SIFT_CT_SQL(sift_test_dsm_magic, 70)
SIFT_CT_SQL(sift_test_dsm_entries, 71)
SIFT_CT_SQL(sift_test_dsm_alive, 72)
SIFT_CT_SQL(sift_test_lease_block0_x, 73)
SIFT_CT_SQL(sift_test_lease_maint, 74)
SIFT_CT_SQL(sift_test_tid_lease_claiming, 75)
SIFT_CT_SQL(sift_test_tid_lease_claims, 76)
SIFT_CT_SQL(sift_test_cache_kinds_max, 77)
SIFT_CT_SQL(sift_test_cache_register_dummies, 78)
SIFT_CT_SQL(sift_test_cache_stress, 79)
SIFT_CT_SQL(sift_test_cache_credit, 80)
SIFT_CT_SQL(sift_test_cache_reservation, 81)
SIFT_CT_SQL(sift_test_filter, 82)
SIFT_CT_SQL(sift_test_index_format, 83)
SIFT_CT_SQL(sift_test_phase, 84)
SIFT_CT_SQL(sift_test_part_lock_stripe, 85)
SIFT_CT_SQL(sift_test_part_lock_try, 86)
SIFT_CT_SQL(sift_test_part_unlock, 87)
SIFT_CT_SQL(sift_test_part_lock_pair, 88)
SIFT_CT_SQL(sift_test_part_unlock_pair, 89)
SIFT_CT_SQL(sift_test_phases, 90)
SIFT_CT_SQL(sift_test_catalog_write, 91)
SIFT_CT_SQL(sift_test_ring_start, 92)
SIFT_CT_SQL(sift_test_ring_sites, 93)
SIFT_CT_SQL(sift_test_ring_walk, 94)
SIFT_CT_SQL(sift_test_wal_conflict, 95)
SIFT_CT_SQL(sift_test_alloc, 96)
SIFT_CT_SQL(sift_test_recycle, 97)
SIFT_CT_SQL(sift_test_check, 98)
SIFT_CT_SQL(sift_test_sweep, 99)
SIFT_CT_SQL(sift_test_truncate, 100)
SIFT_CT_SQL(sift_test_space, 101)
SIFT_CT_SQL(sift_test_info, 102)
SIFT_CT_SQL(sift_test_maint_failures, 103)
SIFT_CT_SQL(sift_test_meta_note, 104)
SIFT_CT_SQL(sift_test_meta_stamp, 105)
SIFT_CT_SQL(sift_test_meta_size, 106)
SIFT_CT_SQL(sift_test_maint_wait_us, 107)
SIFT_CT_SQL(sift_test_freelist, 108)
SIFT_CT_SQL(sift_test_page, 109)
SIFT_CT_SQL(sift_test_poke, 110)
SIFT_CT_SQL(sift_test_raise, 111)
SIFT_CT_SQL(sift_test_raise_extending, 112)
SIFT_CT_SQL(sift_test_release_other_extension, 113)
SIFT_CT_SQL(sift_test_live_clear, 114)
SIFT_CT_SQL(sift_test_live2_clear, 115)
SIFT_CT_SQL(sift_test_spool, 116)
SIFT_CT_SQL(sift_test_write, 117)
SIFT_CT_SQL(sift_test_seghdr, 118)
SIFT_CT_SQL(sift_test_churn, 119)
SIFT_CT_SQL(sift_test_dir_updates_count, 120)
SIFT_CT_SQL(sift_test_flush_wal, 121)
SIFT_CT_SQL(sift_test_relcache_burn, 122)

#endif /* SIFT_TESTING */
