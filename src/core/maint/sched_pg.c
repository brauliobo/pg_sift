/*
 * core/maint/sched_pg.c - the server side of maint_sched.h: the table in the dynamic shared memory registry, the host of the queue (clock, pid
 * liveness, dynamic worker start, maint_pacer.c) and the entry points of the launcher and the workers. Not built by the standalone test.
 */
#include "core/maint/sched.h"

#include <dirent.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>

#include "access/xact.h"
#include "access/xlogrecord.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "utils/timestamp.h"
#include "miscadmin.h"
#include "postmaster/bgworker.h"
#include "postmaster/interrupt.h"
#include "storage/condition_variable.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "tcop/tcopprot.h"
#include "utils/guc.h"
#include "utils/guc_tables.h"
#include "utils/wait_event.h"

#include "core/build_guard.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/maint/crash.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/maint/pacer.h"
#include "core/maint/rescan_start.h"
#include "core/quarantine/quarantine.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/shm/manifest.h"
#include "core/sift.h"
#include "core/test_phase.h"
#include "core/waits.h"
#include "core/worker.h"

#define TABLE_NAME		"sift_maint"

static struct
{
	bool		async;
	int			max_workers;
	int			naptime_ms;
}			cfg = {true, 2, 2000};

static SiftMaintShmem *table;
static bool table_tried;
static SiftMaintStepFn stepper;
static bool launcher_registered;
static const char maint_worker_type[] = "sift maintenance";
static const char maint_launcher_type[] = "sift maintenance launcher";
static Oid	worker_db;
static SiftMaintTicket worker_ticket;

StaticAssertDecl(sizeof(SiftMaintTicket) <= SIFT_BGW_BUILD_OFFSET, "bgw_extra holds the reservation and code ID");
StaticAssertDecl(offsetof(SiftMaintShmem, incompatible) == 0, "maintenance startup flag offset is fixed");

static GucSource async_guc_source(void) { struct config_generic *g = find_option("sift.async_maintenance", false, true, LOG); return g != NULL ? g->source : PGC_S_DEFAULT; }
static bool table_made_here;
static void note_dynamic_async(SiftMaintShmem *m, bool async, GucSource src) { if (!launcher_registered && src < PGC_S_USER) pg_atomic_write_u32(&m->launcher_async, async ? 1 : 0); }

static void
table_init(SIFT_DSM_INIT_ARGS)
{
	sift_maint_shmem_init(ptr, sift_tranche_new("SiftMaintShmem"), cfg.max_workers, cfg.naptime_ms);
	pg_atomic_write_u32(&((SiftMaintShmem *) ptr)->launcher_async, cfg.async ? 1 : 0);
	table_made_here = true;
}

/* The first backend of the cluster makes the table; where the registry has no room the backend goes without and asks again only after sift_maint_configure */
SiftMaintShmem *
sift_maint_table(void)
{
	if (table == NULL && !table_tried)
	{
		table_tried = true;
		/* MEM[MEM-SHM-06]: DSM maintenance queue sift_maint (fixed; 65536x128 B slots) */
		if ((table = sift_dsm_try(TABLE_NAME, sift_maint_shmem_size(), table_init)) != NULL)
		{
			uint32		prev = pg_atomic_read_u32(&table->max_workers), prev_async = pg_atomic_read_u32(&table->launcher_async);

			sift_tranche_register(table->tranche, "SiftMaintShmem");
			sift_maint_set_limits(table, cfg.max_workers, cfg.naptime_ms);
			note_dynamic_async(table, cfg.async, async_guc_source());
			sift_standby_horizon_attach(&table->horizon);
			if (table_made_here)
				sift_maint_crash_reap_leftovers(table, &sift_maint_server_host);
			if (table_made_here && cfg.async && !launcher_registered && OidIsValid(MyDatabaseId))
				sift_maint_rescan_database(table, MyDatabaseId);
			if ((prev == 0 || (prev_async == 0 && cfg.async && async_guc_source() < PGC_S_USER)) && cfg.max_workers > 0 && cfg.async && !launcher_registered &&
				IsUnderPostmaster && MyProc != NULL && MyBackendType == B_BACKEND && !sift_maint_idle(table))
				sift_maint_dispatch(table, &sift_maint_server_host, SIFT_MAINT_MODE_DYNAMIC, InvalidOid);
		}
	}
	return table;
}

static void
sift_maint_configure(bool async_maintenance, int max_workers, int naptime_ms, GucSource async_src)
{
	bool		prev_async = cfg.async;
	uint32		prev = table != NULL ? pg_atomic_read_u32(&table->max_workers) : (uint32) cfg.max_workers;

	cfg.async = async_maintenance;
	cfg.max_workers = max_workers;
	cfg.naptime_ms = naptime_ms;
	table_tried = false;
	if (table != NULL) { sift_maint_set_limits(table, max_workers, naptime_ms); note_dynamic_async(table, async_maintenance, async_src); }
	if ((prev == 0 || (!prev_async && async_src < PGC_S_USER)) && max_workers > 0 && async_maintenance && !launcher_registered &&
		IsUnderPostmaster && MyProc != NULL && MyBackendType == B_BACKEND)
	{
		SiftMaintShmem *m = sift_maint_table();

		if (m != NULL && !sift_maint_idle(m))
			sift_maint_dispatch(m, &sift_maint_server_host, SIFT_MAINT_MODE_DYNAMIC, InvalidOid);
	}
}

bool sift_maint_check_async(bool *newval pg_attribute_unused(), void **extra, GucSource src) { GucSource *p = guc_malloc(LOG, sizeof(*p)); if (p == NULL) return false; *p = src; *extra = p; return true; }
void sift_maint_assign_async(bool newval, void *extra) { sift_maint_configure(newval, cfg.max_workers, cfg.naptime_ms, extra != NULL ? *(GucSource *) extra : async_guc_source()); }
void sift_maint_assign_max_workers(int newval, void *extra pg_attribute_unused()) { sift_maint_configure(cfg.async, newval, cfg.naptime_ms, async_guc_source()); }
void sift_maint_assign_naptime(int newval, void *extra pg_attribute_unused()) { sift_maint_configure(cfg.async, cfg.max_workers, newval, async_guc_source()); }
void sift_maint_set_stepper(SiftMaintStepFn step) { stepper = step; }

static TimestampTz host_now(void) { return GetCurrentTimestamp(); }
static int host_self_pid(void) { return MyProcPid; }
static bool host_pid_alive(int pid) { return BackendPidGetProc(pid) != NULL; }
static void host_wake(int procno) { sift_shm_wake(procno); }

static bool
host_spawn(Oid db, SiftMaintTicket t)
{
	char		name[BGW_MAXLEN];

	t.session_launched = sift_worker_in_queue() ? worker_ticket.session_launched :
		MyBackendType == B_BACKEND ? (cfg.async && async_guc_source() >= PGC_S_USER) : !cfg.async;
	snprintf(name, sizeof(name), "sift maintenance of database %u", db);
	return sift_maint_spawn_dynamic("sift_maint_sched_worker_main", name, maint_worker_type, db, &t);
}

static bool
host_defer_cold(Oid db)
{
	return !sift_pacer_cold_ready(db, SIFT_TIER_P2, InvalidOid);
}

static void
host_note_starved(SiftPacerTier tier, Oid db, TimestampTz now)
{
	sift_pacer_note_starved(tier, db, now);
}

static void
host_clear_starved(SiftPacerTier tier, Oid db, TimestampTz now)
{
	sift_pacer_clear_starved(tier, db, now);
}

static bool reload_config(void);

static bool
host_should_yield(SiftPacerTier tier, TimestampTz now)
{
	reload_config();
	if (!sift_maint_async_enabled() ||
		(table != NULL && pg_atomic_read_u32(&table->active_workers) > pg_atomic_read_u32(&table->max_workers)) ||
		(table != NULL && worker_ticket.worker > 0 && sift_pacer_throttled(MyDatabaseId) &&
		 sift_maint_worker_has_earlier(table, worker_ticket.worker, MyDatabaseId)))
		return true;
	return sift_pacer_should_yield(tier, InvalidOid, now);
}

static bool step_last_yielded;

/* A step is one unit of the pace of its tier, whatever it wrote: the steps that a stream of triggers asks for do not take the CPU of the clients */
static void
host_pace(SiftPacerTier tier pg_attribute_unused())
{
	reload_config();
	if (!sift_maint_async_enabled() || step_last_yielded)
	{
		step_last_yielded = false;
		return;
	}
	sift_f2_pace_pages(SIFT_F2_PACE_UNIT_PAGES);
	sift_f2_pace_pay();
}

static int
host_other_workers(void)
{
	return sift_worker_legacy_active();
}

static bool
other_bgworker(const SiftBackendActivity *backend, void *arg pg_attribute_unused())
{
	const char *type;

	if (backend->type != B_BG_WORKER || (proc_exit_inprogress && backend->pid == MyProcPid))
		return false;
	type = GetBackgroundWorkerTypeByPid(backend->pid);
	return type != NULL && strcmp(type, maint_worker_type) != 0 && strcmp(type, maint_launcher_type) != 0;
}

static int
count_other_bgworkers(void)
{
	return sift_backends_visit(other_bgworker, NULL);
}

static int server_effective_max(SiftMaintShmem *m);

const SiftMaintHost sift_maint_server_host = {
	.now = host_now, .self_pid = host_self_pid, .pid_alive = host_pid_alive, .spawn = host_spawn, .wake = host_wake,
	.defer_cold = host_defer_cold, .note_starved = host_note_starved, .clear_starved = host_clear_starved, .should_yield = host_should_yield, .pace = host_pace,
	.other_workers = host_other_workers, .effective_max = server_effective_max,
};

/* The bgworkers that are not ours are counted by a walk over every backend: once a second is soon enough for a soft cap (RegisterDynamicBackgroundWorker enforces the hard one) */
#define SIFT_BGW_SAMPLE_TTL_US	((int64) 1 * USECS_PER_SEC)

static int
cached_other_bgworkers(SiftMaintShmem *m)
{
	TimestampTz now = GetCurrentTimestamp();
	TimestampTz at = (TimestampTz) pg_atomic_read_u64(&m->bgw_sample_ts_us);
	int			other;

	pg_read_barrier();
	if (at != 0 && now >= at && now - at < SIFT_BGW_SAMPLE_TTL_US)
		return (int) pg_atomic_read_u32(&m->bgw_other_cached);
	other = count_other_bgworkers();
	pg_atomic_write_u32(&m->bgw_other_cached, (uint32) other);
	pg_write_barrier();
	pg_atomic_write_u64(&m->bgw_sample_ts_us, (uint64) now);
	return other;
}

static SiftMaintMode
maint_mode(SiftMaintShmem *m)
{
	int configured = m != NULL ? (int) pg_atomic_read_u32(&m->max_workers) : cfg.max_workers;
	int limit = sift_maint_effective_max(configured, max_worker_processes, 0);
	bool available = m != NULL && !sift_maint_worker_starts_blocked(m);

	return sift_maint_mode((cfg.async || sift_worker_in_queue()) && !RecoveryInProgress(), launcher_registered, available, limit);
}

static SiftMaintDiag
worker_capacity(SiftMaintShmem *m)
{
	int			configured = m != NULL ? (int) pg_atomic_read_u32(&m->max_workers) : cfg.max_workers;
	int			others = m != NULL ? cached_other_bgworkers(m) : 0;
	int			legacy = m != NULL ? host_other_workers() : 0;
	int			cap = sift_maint_effective_max(configured, max_worker_processes, others);

	return (SiftMaintDiag) {
		.mode = maint_mode(m),
		.configured_max = configured,
		.effective_max = m != NULL ? Max(0, Min(cap, configured - legacy)) : 0,
		.other_bgworkers = others,
		.legacy_workers = legacy,
		.async_on = cfg.async,
	};
}

static int
server_effective_max(SiftMaintShmem *m)
{
	int configured = (int) pg_atomic_read_u32(&m->max_workers);
	int other = count_other_bgworkers();
	int cap = sift_maint_effective_max(configured, max_worker_processes, other);

	return Max(0, Min(cap, configured - host_other_workers()));
}

int sift_maint_other_bgworkers(void) { SiftMaintShmem *m = sift_maint_table(); return m != NULL ? cached_other_bgworkers(m) : count_other_bgworkers(); }
int sift_maint_active_workers(void) { SiftMaintShmem *m = sift_maint_table(); return m != NULL ? (int) pg_atomic_read_u32(&m->active_workers) : 0; }

SiftMaintDiag sift_maint_diag(void) { return worker_capacity(sift_maint_table()); }
bool sift_maint_here_available(void) { return maint_mode(sift_maint_table()) >= SIFT_MAINT_MODE_DYNAMIC; }

bool sift_maint_workers_disabled(void) { return cfg.max_workers == 0; }
bool sift_maint_async_enabled(void) { return cfg.max_workers > 0 && (!OidIsValid(worker_db) || worker_ticket.session_launched || cfg.async); }

const char *
sift_maint_blocker_reason(void)
{
	SiftMaintShmem *m;

	if (cfg.max_workers == 0)
		return "workers_disabled";
	m = sift_maint_table();
	if (m == NULL || (launcher_registered && pg_atomic_read_u32(&m->launcher) == 0))
		return "launcher_unavailable";
	if (launcher_registered ? !pg_atomic_read_u32(&m->launcher_async) :
		strcmp(GetConfigOptionResetString("sift.async_maintenance"), "off") == 0)
		return "async_disabled";
	if (sift_maint_effective_max(cfg.max_workers, max_worker_processes, cached_other_bgworkers(m)) <= 0)
		return "worker_capacity";
	return NULL;
}

TimestampTz
sift_maint_last_run(Oid rel, SiftMaintKind kind)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintRecent r;

	if (m == NULL)
		return 0;
	sift_shm_lock(&m->lock);
	r = *sift_maint_recent(m, MyDatabaseId, rel, kind);
	sift_shm_unlock(&m->lock);
	return r.db == MyDatabaseId && r.rel == rel && r.kind == kind ? r.at : 0;
}

void
sift_maint_record_build(Oid rel)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m == NULL)
		return;
	sift_maint_begin(m);
	*sift_maint_recent(m, MyDatabaseId, rel, SIFT_MK_BUILD) =
		(SiftMaintRecent) {MyDatabaseId, rel, GetCurrentTimestamp(), SIFT_MK_BUILD, SIFT_SKIP_NONE};
	sift_maint_end(m);
}

static bool
note_launcher_session(SiftMaintShmem *m)
{
	if (!launcher_registered || m == NULL || !cfg.async || async_guc_source() < PGC_S_DATABASE)
		return false;
	pg_atomic_fetch_add_u32(&m->session_gen, 1);
	return true;
}

/* The entry of every trigger (a commit, a delete, a scan that finds maintenance due) */
SiftMaintEnq
sift_maint_enqueue_here(const SiftMaintReq *req)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintMode mode = maint_mode(m);
	SiftMaintEnq res;

	if (mode < SIFT_MAINT_MODE_DYNAMIC)
		return SIFT_ENQ_UNAVAILABLE;
	if ((res = sift_maint_enqueue(m, &sift_maint_server_host, req)) != SIFT_ENQ_UNAVAILABLE)
	{
		bool		session = note_launcher_session(m);

		if (mode == SIFT_MAINT_MODE_DYNAMIC || res != SIFT_ENQ_COALESCED || session)
			sift_maint_dispatch(m, &sift_maint_server_host, mode, InvalidOid);
	}
	return res;
}

void
sift_maint_wake_here(void)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintMode mode = maint_mode(m);

	if (mode >= SIFT_MAINT_MODE_DYNAMIC && !sift_maint_idle(m))
	{
		(void) note_launcher_session(m);
		sift_maint_dispatch(m, &sift_maint_server_host, mode, InvalidOid);
	}
}

static bool worker_connected;
static int worker_connect_sqlstate;
static volatile sig_atomic_t worker_terminated;

/* SIGTERM of the administrator or of a statement that drops or copies the database: the worker ends and its claim goes back to the queue as one that never ran */
static void
worker_term(SIGNAL_ARGS)
{
	worker_terminated = true;
#if PG_VERSION_NUM >= 190000
	die(postgres_signal_arg, pg_siginfo);
#else
	die(postgres_signal_arg);
#endif
}

/* Capture the startup error even when it is suppressed by the server's log settings. */
static void
worker_connect_error(void *arg pg_attribute_unused())
{
	worker_connect_sqlstate = geterrcode();
}

static SiftMaintUnconnected
unconnected_why(void)
{
	if (worker_terminated)
		return SIFT_UNCONNECTED_TERMINATED;
	/* InitPostgres reports a missing or invalid pg_database row before assigning MyDatabaseId, and checks datallowconn (also 55000) afterwards. */
	if (!OidIsValid(MyDatabaseId) &&
		(worker_connect_sqlstate == ERRCODE_UNDEFINED_DATABASE || worker_connect_sqlstate == ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE))
		return SIFT_UNCONNECTED_DB_GONE;
	return SIFT_UNCONNECTED_FAILED;
}

/* Runs at exit, where an error would skip the exit callbacks after it: an error of the kick (out of memory) is dropped, and the launcher starts the waiting workers at its next nap */
static void
worker_exit_cb(int code, Datum arg pg_attribute_unused())
{
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		if (!worker_connected)
		{
			SiftMaintUnconnected why = unconnected_why();

			sift_maint_worker_unconnected(table, &sift_maint_server_host, worker_ticket, worker_db, why);
			if (why == SIFT_UNCONNECTED_DB_GONE)
				sift_shm_manifest_invalidate_db(worker_db);
		}
		else
		{
			sift_maint_release_pid(table, &sift_maint_server_host, MyProcPid, code != 0 && !worker_terminated);
			sift_maint_worker_exit(table, worker_ticket.worker, MyProcPid);
			if (sift_maint_async_enabled())
				sift_maint_dispatch(table, &sift_maint_server_host, launcher_registered ? SIFT_MAINT_MODE_LAUNCHER : SIFT_MAINT_MODE_DYNAMIC,
									worker_terminated ? worker_db : InvalidOid);
		}
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

static void launcher_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) { pg_atomic_write_u32(&table->launcher, 0); }

static bool
nap(long ms)
{
	int			events = WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, ms, sift_wait_event(SIFT_WAIT_NAP));

	CHECK_FOR_INTERRUPTS();
	return (events & WL_TIMEOUT) != 0;
}

/* Until a request, a reload or a signal sets the latch: the launcher of a table with nothing in it has no timer to keep */
static void
sleep_until_woken(void)
{
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_EXIT_ON_PM_DEATH, -1, sift_wait_event(SIFT_WAIT_NAP));
	CHECK_FOR_INTERRUPTS();
}

/* A reload of the configuration (pg_reload_conf) reaches the settings of the scheduler and of the pacer in the processes that run it, between two of their rounds */
static bool
reload_config(void)
{
	if (!ConfigReloadPending || IsInParallelMode())
		return false;
	ConfigReloadPending = false;
	ProcessConfigFile(PGC_SIGHUP);
	return true;
}

/* The claim whose step runs now (stepping), and the reason it gave for its end (sift_maint_skip) */
static SiftMaintClaim step_claim;
static bool stepping;
static bool step_accounting;
static bool step_cut;
static bool step_write_deferred;
static bool step_oversize_admitted;
static bool step_budget_exhausted;
static SiftMaintSkip step_skip;
static uint64 step_unsettled_horizon;
static SiftMaintPhase step_phase;
static uint64 step_done;
static uint64 step_total;
static uint64 step_written;
static uint64 step_objects;
static uint64 step_wal_at;
static TimestampTz step_started_at;
static int step_aux_workers;
#ifdef SIFT_TESTING
static int step_peak_aux_workers;
#endif

static void
step_progress(SiftMaintPhase phase)
{
	SiftMaintLive live = {.wal_bytes = pgWalUsage.wal_bytes - step_wal_at,.object_bytes = step_objects,.aux_workers = step_aux_workers};

	sift_maint_progress(table, &step_claim, phase, step_done, step_total, step_written, &live);
}

void
sift_maint_stage(SiftMaintPhase phase, uint64 done, uint64 total)
{
	if (!stepping)
		return;
	step_phase = phase;
	step_done = done;
	step_total = total;
	step_progress(phase);
#ifdef SIFT_TESTING
	if (sift_test_phase_gate && done > 0 && step_claim.kind == SIFT_MK_DERIVED_REFRESH)
	{
		if (phase == SIFT_PHASE_SCOPE_REFRESH)
			sift_test_phase_wait(SIFT_F2_GATE_SCOPE);
		sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_PART);
	}
#endif
}

void
sift_maint_set_phase(SiftMaintPhase phase)
{
	if (!stepping)
		return;
	step_phase = phase;
	step_progress(phase);
}

void sift_maint_written(uint64 bytes) { if (step_accounting) step_written += bytes; }
void sift_maint_step_note_cut(void) { step_cut = step_accounting; }
void sift_maint_objects(uint64 bytes) { if (stepping) { step_objects += bytes; step_progress(step_phase); } }
void
sift_maint_note_tail_deferred(Oid db)
{
	SiftMaintShmem *m = sift_maint_table();
	uint32		launcher;

	if (sift_maint_db_mark_tail_deferred(m, db) && (launcher = pg_atomic_read_u32(&m->launcher)) != 0)
		sift_maint_server_host.wake((int) launcher - 1);
}

void
sift_maint_aux_workers(int change)
{
	if (!step_accounting || change == 0)
		return;
	step_aux_workers += change;
	Assert(step_aux_workers >= 0);
#ifdef SIFT_TESTING
	step_peak_aux_workers = Max(step_peak_aux_workers, step_aux_workers);
#endif
	if (stepping)
		step_progress(step_phase);
}

bool
sift_maint_step_begin(void)
{
	if (step_accounting)
		return false;
	step_accounting = true;
	step_cut = false;
	step_write_deferred = step_oversize_admitted = step_budget_exhausted = false;
	step_wal_at = pgWalUsage.wal_bytes;
	step_written = step_objects = 0;
	step_aux_workers = 0;
	sift_maint_step_lock_reset();
#ifdef SIFT_TESTING
	step_peak_aux_workers = 0;
#endif
	sift_f2_pace_begin();
	return true;
}

void
sift_maint_step_end(void)
{
#ifdef SIFT_TESTING
	if (step_accounting && AmAutoVacuumWorkerProcess())
		elog(DEBUG1, "sift test: autovacuum step peak aux_workers=%d", step_peak_aux_workers);
#endif
	step_accounting = false;
	sift_maint_step_lock_reset();
	sift_pacer_reset_options();
}

bool sift_maint_step_active(void) { return step_accounting; }
bool sift_maint_step_progressed(void) { return step_written > 0 || step_cut || step_done > 0; }
uint64 sift_maint_step_bytes(void) { return step_written + (pgWalUsage.wal_bytes - step_wal_at); }

/* WAL uses the byte budget, but lock records alone do not count as progress. */
bool
sift_maint_step_spent(uint64 budget)
{
	if (!step_accounting) return false;
	if (step_write_deferred || sift_maint_step_bytes() >= budget) { step_budget_exhausted = true; return true; }
	return sift_maint_step_lock_waiter() || sift_maint_step_cap_yield() || (sift_maint_step_progressed() && sift_worker_should_yield(MyDatabaseId));
}

static bool
step_can_write(uint64 budget, uint64 bytes, bool indivisible, uint64 started, bool commit)
{
	const uint64 spent = sift_maint_step_bytes();

	if (!step_accounting) return true;
	if (step_write_deferred || step_oversize_admitted || spent >= budget) { step_budget_exhausted = true; return false; }
	if (bytes <= budget - spent) return true;
	if (indivisible && !step_oversize_admitted && started == 0)
	{
		if (commit) step_oversize_admitted = true;
		return true;
	}
	step_write_deferred = step_budget_exhausted = true;
	return false;
}

bool sift_maint_step_can_write_est(uint64 budget, uint64 bytes, bool indivisible) { return step_can_write(budget, bytes, indivisible, sift_maint_step_bytes(), true); }
bool sift_maint_step_can_write_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started) { return step_can_write(budget, bytes, indivisible, started, true); }
bool sift_maint_step_can_reserve_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started) { return step_can_write(budget, bytes, indivisible, started, false); }

uint64
sift_maint_page_write_cost(Relation rel, uint64 pages)
{
	const uint64 image = BLCKSZ + SizeOfXLogRecord + MaxSizeOfXLogRecordBlockHeader;
	const bool	wal = rel == NULL || RelationNeedsWAL(rel);

	return pages * (BLCKSZ + (wal ? image : 0));
}

void
sift_maint_waiting_pace(bool waiting)
{
	if (stepping)
		step_progress(waiting ? SIFT_PHASE_WAITING_PACE : step_phase);
}

void
sift_maint_set_cursor(const SiftMaintClaim *claim, const SiftMaintCursor *cursor)
{
	const SiftMaintSlot *slot;

	if (!stepping)
		return;
	sift_maint_begin(table);
	slot = &table->slot[claim->slot];
	if (slot->state == SIFT_SLOT_CLAIMED && slot->pid == MyProcPid && slot->gen == claim->gen)
		sift_maint_cursor_save(slot, &table->cursor[claim->slot], cursor);
	sift_maint_end(table);
}

void sift_maint_skip(SiftMaintSkip why) { sift_maint_skip_until(why, 0); }
void sift_maint_skip_until(SiftMaintSkip why, uint64 horizon) { step_skip = why; step_unsettled_horizon = horizon; }

static SiftMaintSkip
skip_of(SiftMaintStep r)
{
	if (step_skip != SIFT_SKIP_NONE)
		return step_skip;
	if (step_budget_exhausted && (r == SIFT_MSTEP_MORE || r == SIFT_MSTEP_DEFERRED))
		return SIFT_SKIP_BUDGET_EXHAUSTED;
	return r == SIFT_MSTEP_BUSY ? SIFT_SKIP_LOCK_BUSY : r == SIFT_MSTEP_FAILED ? SIFT_SKIP_ERROR : SIFT_SKIP_NONE;
}

/* The pages a step reads and writes are paced at the tier of its claim (core/maint/pace.c); the slot keeps why the step ended as it did */
static SiftMaintStep
paced_step(const SiftMaintClaim *claim, void *arg)
{
	SiftMaintStep r;
	TimestampTz start = GetCurrentTimestamp();

	if (TransactionIdIsValid(claim->prepared_xid) && TransactionIdIsInProgress(claim->prepared_xid))
	{
		sift_maint_note_skip(table, claim, MyProcPid, SIFT_SKIP_PREPARED_XACT, 0);
		return SIFT_MSTEP_BUSY;
	}
	if (claim->kind == SIFT_MK_DERIVED_REFRESH && TransactionIdIsValid(claim->prepared_xid) && TransactionIdDidAbort(claim->prepared_xid))
		return SIFT_MSTEP_DONE;
	sift_worker_queue_tier(claim->tier);
	sift_pacer_queue_relation(claim->rel);
	(void) sift_maint_step_begin();
	step_claim = *claim;
	step_started_at = start;
	step_skip = SIFT_SKIP_NONE;
	step_unsettled_horizon = 0;
	step_last_yielded = false;
	stepping = true;
	sift_maint_crash_begin(worker_ticket.worker, claim);
	sift_maint_stage(SIFT_PHASE_SCAN, 0, 0);
	r = stepper(claim, arg);
	sift_maint_crash_end(worker_ticket.worker);
	if (r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE)
		sift_maint_crash_count_delete(claim->db, claim->rel, claim->kind);
	if (!sift_maint_step_lock_yielded() && !sift_maint_step_cap_yielded())
		sift_f2_pace_pay();
	else
		sift_f2_pace_reset();
	step_last_yielded = sift_maint_step_lock_yielded() || sift_maint_step_cap_yielded();
	if (sift_maint_step_lock_yielded() && (r == SIFT_MSTEP_MORE || r == SIFT_MSTEP_DEFERRED))
		r = SIFT_MSTEP_BUSY;
	if (r == SIFT_MSTEP_FAILED && sift_maint_skip_is_transient(step_skip))
		r = step_skip == SIFT_SKIP_LOCK_BUSY ? SIFT_MSTEP_BUSY : SIFT_MSTEP_DEFERRED;
	step_progress(step_phase);
	if (claim->kind != SIFT_MK_DERIVED_REFRESH)
	{
		if (step_written > 0 && (r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE))
			sift_maint_rel_obs_note_run(claim->db, claim->rel, step_written,
										(uint64) Max(0, (GetCurrentTimestamp() - start) / 1000),
										0, 0, SIFT_DTRIG_NONE);
		sift_maint_history_note_step(claim->db, claim->rel, claim->kind, claim->tier, r, SIFT_DTRIG_NONE, 0, start,
									 (int64) step_written, (int64) (pgWalUsage.wal_bytes >= step_wal_at ? pgWalUsage.wal_bytes - step_wal_at : 0),
									 0, 0, 0, 0);
	}
	sift_maint_step_end();
	stepping = false;
	sift_maint_note_skip(table, claim, MyProcPid, skip_of(r), 0);
	if (step_unsettled_horizon != 0)
		sift_maint_note_unsettled(table, claim, MyProcPid, step_unsettled_horizon);
	(void) sift_maint_worker_rss_check(table, NULL);
	return r;
}

/*
 * The recovery of the main loop of a PostgreSQL background worker from an ERROR, in or out of a transaction: its lightweight locks, sleep and wait event let go before the report
 * (which may wait), the transaction aborted, and the error state flushed once nothing refers to it; the loop goes on in its own context cx
 */
static void
recover_from_error(MemoryContext cx)
{
	HOLD_INTERRUPTS();
	LWLockReleaseAll();
	ConditionVariableCancelSleep();
	pgstat_report_wait_end();
	EmitErrorReport();
	AbortOutOfAnyTransaction();
	MemoryContextSwitchTo(cx);
	FlushErrorState();
	RESUME_INTERRUPTS();
}

/* A failure to record the failure of a step (its own ERROR) is reported and dropped: the slot keeps the error */
static void
note_step_failed(MemoryContext cx, const ErrorData *err)
{
	PG_TRY();
	{
		sift_maint_step_failed(&step_claim, err);
	}
	PG_CATCH();
	{
		recover_from_error(cx);
	}
	PG_END_TRY();
}

/* An ERROR of a step ends the transaction of the worker and hands its claim back as a failed step: the worker lives on */
static int
run_guarded(SiftMaintShmem *m, Oid db, bool *yielded)
{
	MemoryContext cx = CurrentMemoryContext;
	int volatile n = 0;

	PG_TRY();
	{
		n = sift_maint_run(m, &sift_maint_server_host, db, 16, paced_step, NULL, yielded);
	}
	PG_CATCH();
	{
		ErrorData  *err;
		bool		was_stepping = stepping;

		sift_maint_crash_end(worker_ticket.worker);
		sift_maint_step_end();
		stepping = false;
		MemoryContextSwitchTo(cx);
		err = CopyErrorData();
		recover_from_error(cx);
		sift_f2_pace_reset();
		if (was_stepping)
			sift_maint_history_note_step(step_claim.db, step_claim.rel, step_claim.kind, step_claim.tier, SIFT_MSTEP_FAILED,
										 SIFT_DTRIG_NONE, 0, step_started_at, (int64) step_written,
										 (int64) (pgWalUsage.wal_bytes >= step_wal_at ? pgWalUsage.wal_bytes - step_wal_at : 0),
										 0, 0, 0, (uint32) err->sqlerrcode);
		if (sift_maint_handle_step_error(m, &sift_maint_server_host, &step_claim, MyProcPid, was_stepping, err))
			note_step_failed(cx, err);
		FreeErrorData(err);
		(void) sift_maint_worker_rss_check(m, NULL);
	}
	PG_END_TRY();
	sift_pacer_queue_relation(InvalidOid);
	return n;
}

/* A rescan of the database that fails is reported: the worker lives on, and the next request asks for it again */
static void
rescan_guarded(void)
{
	MemoryContext cx = CurrentMemoryContext;

	PG_TRY();
	{
		sift_maint_rescan_db();
	}
	PG_CATCH();
	{
		recover_from_error(cx);
	}
	PG_END_TRY();
}

static void
lower_worker_priority(void)
{
	int			prio;

	/* Keep background maintenance from preempting foreground OLTP backends on wakeup. */
#ifdef SCHED_BATCH
	struct sched_param sp = {0};

	(void) sched_setscheduler(0, SCHED_BATCH, &sp);
#endif
	errno = 0;
	prio = getpriority(PRIO_PROCESS, 0);
	(void) setpriority(PRIO_PROCESS, 0, (prio != -1 || errno == 0) ? Min(19, prio + 10) : 10);
}

/* A dynamic worker can retire after its database no longer needs it to wake deferred work. */
void
sift_maint_sched_worker_main(Datum main_arg)
{
	Oid			db = DatumGetObjectId(main_arg);
	ErrorContextCallback connect_error = {.previous = error_context_stack, .callback = worker_connect_error};
	SiftMaintShmem *m;
	bool		yielded = false, worked = false, rescan_only = false;

	memcpy(&worker_ticket, MyBgworkerEntry->bgw_extra, sizeof(worker_ticket));
	worker_db = db;
	lower_worker_priority();
	pqsignal(SIGTERM, worker_term);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	sift_maint_check_worker_build();
	if ((m = sift_maint_table()) == NULL)
		proc_exit(0);
	sift_shm_register_before_exit(worker_exit_cb, (Datum) 0);
	error_context_stack = &connect_error;
	BackgroundWorkerInitializeConnectionByOid(db, InvalidOid, 0);
	error_context_stack = connect_error.previous;
	sift_shm_exit_after_connect();
	worker_connected = true;
	sift_worker_queue_enter();
	sift_maint_db_connected(m, db);
	if (!sift_maint_worker_started(m, worker_ticket, db, MyProcPid, MyProcNumber))
		proc_exit(0);
	Assert(stepper != NULL);
	for (int idle = 0; sift_maint_async_enabled();)
	{
		int			ran;

		ResetLatch(MyLatch);
		reload_config();
		if (!sift_maint_async_enabled() || sift_maint_worker_retire_excess(m, worker_ticket.worker, MyProcPid) ||
			(sift_pacer_throttled(db) && sift_maint_worker_retire_throttled(m, worker_ticket.worker, MyProcPid)))
			break;
		ran = run_guarded(m, db, &yielded);
		reload_config();
		if (!sift_maint_async_enabled() || sift_maint_worker_retire_excess(m, worker_ticket.worker, MyProcPid) ||
			(sift_pacer_throttled(db) && sift_maint_worker_retire_throttled(m, worker_ticket.worker, MyProcPid)))
			break;
		if (m->tail_deferred && !sift_maint_standby_blocks_tail())
			sift_maint_db_promote_tail_deferred(m);
		if (ran > 0 || sift_maint_due_soon(m, &sift_maint_server_host, db))
		{
			worked |= (ran > 0);
			rescan_only = false;
			idle = 0;
		}
		else if (sift_maint_take_rescan(m, db))
		{
			rescan_guarded();
			rescan_only = !worked;
			idle = 0;
			continue;
		}
		if (launcher_registered)
			sift_maint_reap_due(m, &sift_maint_server_host, GetCurrentTimestamp());
		if ((idle >= SIFT_MAINT_IDLE_NAPS || yielded || rescan_only) &&
			(launcher_registered || sift_maint_worker_handoff(m, &sift_maint_server_host, &worker_ticket, db, MyProcPid, MyProcNumber, yielded)))
		{
			if (!launcher_registered && !sift_maint_idle(m))
				sift_maint_dispatch(m, &sift_maint_server_host, SIFT_MAINT_MODE_DYNAMIC, yielded ? db : InvalidOid);
			break;
		}
		if (!launcher_registered && !sift_maint_idle(m))
			sift_maint_dispatch(m, &sift_maint_server_host, SIFT_MAINT_MODE_DYNAMIC, db);
#ifdef SIFT_TESTING
		if (ran == 0)
			pg_atomic_fetch_add_u64(&m->test_watch.idle_rounds, 1);
#endif
		if (ran == 0 && !sift_maint_async_enabled())
			break;
		if (ran == 0 && nap(m->naptime_ms))
		{
			sift_f2_pace_reset();
			idle++;
		}
		else if (ran == 0)
			sift_f2_pace_reset();
	}
	proc_exit(0);
}

bool sift_maint_launcher_preloaded(void) { return launcher_registered; }
void
sift_maint_launcher_register(void)
{
	BackgroundWorker bw = {0};

	launcher_registered = true;
	bw.bgw_flags = BGWORKER_SHMEM_ACCESS;
	bw.bgw_start_time = BgWorkerStart_RecoveryFinished;
	bw.bgw_restart_time = 10;
	snprintf(bw.bgw_library_name, BGW_MAXLEN, "pg_sift");
	snprintf(bw.bgw_function_name, BGW_MAXLEN, "sift_maint_sched_launcher_main");
	snprintf(bw.bgw_name, BGW_MAXLEN, "sift maintenance launcher");
	strlcpy(bw.bgw_type, maint_launcher_type, BGW_MAXLEN);
	RegisterBackgroundWorker(&bw);
}

static void
spawn_startup_rescan(SiftMaintShmem *m)
{
	if (cfg.async && !sift_maint_worker_starts_blocked(m))
		(void) sift_maint_spawn_dynamic("sift_maint_startup_rescan_main", "sift maintenance startup rescan", maint_worker_type, InvalidOid, NULL);
}

	/*
	 * Sleeps on its latch when no standby can connect; otherwise polls at SIFT_HORIZON_SAMPLE_SECS so newly-connected standbys start the horizon heartbeat promptly.
	 */
void
sift_maint_sched_launcher_main(Datum main_arg pg_attribute_unused())
{
	SiftMaintShmem *m;
	uint32		cleared_gen = 0;

	pqsignal(SIGTERM, die);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	if ((m = sift_maint_table()) == NULL)
		proc_exit(0);
	pg_atomic_write_u32(&m->launcher_async, cfg.async);
	pg_atomic_write_u32(&m->launcher, MyProcNumber + 1);
	sift_shm_register_before_exit(launcher_exit_cb, 0);
	spawn_startup_rescan(m);
	for (;;)
	{
		bool		prev_async = cfg.async;
		uint32		gen;

		ResetLatch(MyLatch);
		if (reload_config())
		{
			pg_atomic_write_u32(&m->launcher_async, cfg.async);
			if (!prev_async && cfg.async)
				spawn_startup_rescan(m);
			else if (prev_async && !cfg.async)
				cleared_gen = pg_atomic_read_u32(&m->session_gen);
		}
		sift_standby_horizon_heartbeat();
		if (m->tail_deferred && !sift_maint_standby_blocks_tail())
			sift_maint_db_promote_tail_deferred(m);
		gen = pg_atomic_read_u32(&m->session_gen);
		pg_read_barrier();
		if (sift_maint_idle(m))
			cleared_gen = gen;
		if (sift_maint_worker_starts_blocked(m) || (!cfg.async && gen == cleared_gen) || sift_maint_idle(m))
		{
			if (m->tail_deferred || sift_standby_horizon_streaming() || sift_standby_horizon_watchable())
				(void) nap(m->tail_deferred ? m->naptime_ms : SIFT_HORIZON_SAMPLE_SECS * 1000);
			else
				sleep_until_woken();
			continue;
		}
		while (sift_maint_kick(m, &sift_maint_server_host) == SIFT_KICK_SPAWNED);
		(void) nap(m->naptime_ms);
	}
}
