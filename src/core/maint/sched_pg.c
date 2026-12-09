/*
 * core/maint/sched_pg.c - the server side of maint_sched.h: the table in the dynamic shared memory registry, the host of the queue (clock, pid
 * liveness, dynamic worker start, maint_pacer.c) and the entry points of the launcher and the workers. Not built by the standalone test.
 */
#include "core/maint/sched.h"

#include "access/relation.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "miscadmin.h"
#include "postmaster/bgworker.h"
#include "postmaster/interrupt.h"
#include "storage/condition_variable.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "tcop/tcopprot.h"
#include "utils/guc.h"
#include "utils/wait_event.h"

#include "core/shm/dsmreg.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/maint/pace.h"
#include "core/maint/pacer.h"
#include "core/quarantine/quarantine.h"
#include "core/sift.h"
#include "core/waits.h"
#include "core/worker.h"

#define TABLE_NAME		"sift_maint"

static struct
{
	bool		async;
	int			max_workers;
	int			naptime_ms;
}			cfg = {true, 4, 2000};

static SiftMaintShmem *table;
static bool table_tried;
static SiftMaintStepFn stepper;
static bool launcher_registered;
static const char maint_worker_type[] = "sift maintenance";
static const char maint_launcher_type[] = "sift maintenance launcher";
static Oid	worker_db;
static SiftMaintTicket worker_ticket;

StaticAssertDecl(sizeof(SiftMaintTicket) <= BGW_EXTRALEN, "bgw_extra holds the reservation of a worker");

static void
table_init(SIFT_DSM_INIT_ARGS)
{
	int			tranche = sift_tranche_new("SiftMaintShmem");

	sift_maint_shmem_init(ptr, tranche, cfg.max_workers, cfg.naptime_ms);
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
			sift_tranche_register(table->tranche, "SiftMaintShmem");
			sift_standby_horizon_attach(&table->horizon);
		}
	}
	return table;
}

static void
sift_maint_configure(bool async_maintenance, int max_workers, int naptime_ms)
{
	cfg.async = async_maintenance;
	cfg.max_workers = max_workers;
	cfg.naptime_ms = naptime_ms;
	if (table != NULL)
		sift_maint_set_limits(table, max_workers, naptime_ms);
}

void
sift_maint_assign_async(bool newval, void *extra pg_attribute_unused())
{
	sift_maint_configure(newval, cfg.max_workers, cfg.naptime_ms);
}

void
sift_maint_assign_max_workers(int newval, void *extra pg_attribute_unused())
{
	sift_maint_configure(cfg.async, newval, cfg.naptime_ms);
}

void
sift_maint_assign_naptime(int newval, void *extra pg_attribute_unused())
{
	sift_maint_configure(cfg.async, cfg.max_workers, newval);
}

void
sift_maint_set_stepper(SiftMaintStepFn step)
{
	stepper = step;
}

static TimestampTz
host_now(void)
{
	return GetCurrentTimestamp();
}

static int
host_self_pid(void)
{
	return MyProcPid;
}

static bool
host_pid_alive(int pid)
{
	return BackendPidGetProc(pid) != NULL;
}

static void
host_wake(int procno)
{
	sift_shm_wake(procno);
}

static bool
host_spawn(Oid db, SiftMaintTicket t)
{
	BackgroundWorker bw = {0};

	bw.bgw_flags = BGWORKER_SHMEM_ACCESS | BGWORKER_BACKEND_DATABASE_CONNECTION;
#ifdef BGWORKER_INTERRUPTIBLE
	bw.bgw_flags |= BGWORKER_INTERRUPTIBLE;
#endif
	bw.bgw_start_time = BgWorkerStart_RecoveryFinished;
	bw.bgw_restart_time = BGW_NEVER_RESTART;
	snprintf(bw.bgw_library_name, BGW_MAXLEN, "pg_sift");
	snprintf(bw.bgw_function_name, BGW_MAXLEN, "sift_maint_sched_worker_main");
	snprintf(bw.bgw_name, BGW_MAXLEN, "sift maintenance of database %u", db);
	strlcpy(bw.bgw_type, maint_worker_type, BGW_MAXLEN);
	bw.bgw_main_arg = ObjectIdGetDatum(db);
	memcpy(bw.bgw_extra, &t, sizeof(t));
	return RegisterDynamicBackgroundWorker(&bw, NULL);
}

static bool
host_defer_cold(Oid db)
{
	return sift_pacer_defer_db(db, SIFT_TIER_P2, InvalidOid);
}

static void
host_note_starved(SiftPacerTier tier, TimestampTz now)
{
	sift_pacer_note_starved(tier, now);
}

static bool
host_should_yield(SiftPacerTier tier, TimestampTz now)
{
	return sift_pacer_should_yield(tier, now);
}

/* A step is one unit of the pace of its tier, whatever it wrote: the steps that a stream of triggers asks for do not take the CPU of the clients */
static void
host_pace(SiftPacerTier tier pg_attribute_unused())
{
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
	.defer_cold = host_defer_cold, .note_starved = host_note_starved, .should_yield = host_should_yield, .pace = host_pace,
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

	return sift_maint_mode((cfg.async || sift_worker_in_queue()) && !RecoveryInProgress(), launcher_registered, m != NULL, limit);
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

int
sift_maint_other_bgworkers(void)
{
	SiftMaintShmem *m = sift_maint_table();

	return m != NULL ? cached_other_bgworkers(m) : count_other_bgworkers();
}

int
sift_maint_active_workers(void)
{
	SiftMaintShmem *m = sift_maint_table();

	return m != NULL ? (int) pg_atomic_read_u32(&m->active_workers) : 0;
}

SiftMaintDiag
sift_maint_diag(void)
{
	return worker_capacity(sift_maint_table());
}

bool
sift_maint_here_available(void)
{
	return maint_mode(sift_maint_table()) >= SIFT_MAINT_MODE_DYNAMIC;
}

/* The entry of every trigger (a commit, a delete, a scan that finds maintenance due) */
SiftMaintEnq
sift_maint_enqueue_here(const SiftMaintReq *req)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintMode mode = maint_mode(m);

	if (mode < SIFT_MAINT_MODE_DYNAMIC)
		return SIFT_ENQ_UNAVAILABLE;
	return sift_maint_request(m, &sift_maint_server_host, mode, req);
}

#define REL_HELD_MAX	16

typedef struct HeldRel
{
	Oid			db;
	Oid			rel;
	SubTransactionId subxid;
	uint64		sweep_seq;
	bool		settled;
} HeldRel;

static HeldRel rel_held[REL_HELD_MAX];
static int	n_rel_held;

void
sift_maint_wake_here(void)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintMode mode = maint_mode(m);

	if (mode >= SIFT_MAINT_MODE_DYNAMIC && !sift_maint_idle(m))
		sift_maint_dispatch(m, &sift_maint_server_host, mode, InvalidOid);
}

static void
rel_hold_release_all_quiet(bool committed)
{
	SiftMaintShmem *m = table;

	if (n_rel_held == 0)
		return;
	if (m == NULL)
	{
		n_rel_held = 0;
		return;
	}
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		while (n_rel_held > 0)
		{
			HeldRel		h = rel_held[--n_rel_held];

			if (committed && h.settled)
				sift_maint_rel_purge_vacuum(m, h.db, h.rel, h.sweep_seq);
			sift_maint_rel_release(m, &sift_maint_server_host, h.db, h.rel);
		}
		sift_maint_wake_here();
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

static void
rel_hold_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	rel_hold_release_all_quiet(false);
}

static void
rel_hold_xact_cb(XactEvent event, void *arg pg_attribute_unused())
{
	if (n_rel_held == 0 || (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE))
		return;
	rel_hold_release_all_quiet(event == XACT_EVENT_COMMIT);
}

static void
rel_hold_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	SiftMaintShmem *m = table;
	bool		released = false;

	if (n_rel_held == 0 || (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB))
		return;
	if (event == SUBXACT_EVENT_COMMIT_SUB)
	{
		for (int i = 0; i < n_rel_held; i++)
			if (rel_held[i].subxid >= mySubid)
				rel_held[i].subxid = parentSubid;
		return;
	}
	if (m == NULL)
	{
		for (int i = n_rel_held - 1; i >= 0; i--)
			if (rel_held[i].subxid >= mySubid)
				rel_held[i] = rel_held[--n_rel_held];
		return;
	}
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		for (int i = n_rel_held - 1; i >= 0; i--)
			if (rel_held[i].subxid >= mySubid)
			{
				HeldRel		h = rel_held[i];

				rel_held[i] = rel_held[--n_rel_held];
				sift_maint_rel_release(m, &sift_maint_server_host, h.db, h.rel);
				released = true;
			}
		if (released)
			sift_maint_wake_here();
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

static int
held_relation(Oid relid)
{
	for (int i = n_rel_held - 1; i >= 0; i--)
		if (rel_held[i].db == MyDatabaseId && rel_held[i].rel == relid)
			return i;
	return -1;
}

bool
sift_maint_rel_vacuum_begin(Oid relid, bool capture_cutoff)
{
	static bool hooked;
	SiftMaintShmem *m;
	int held;

	if (!OidIsValid(relid) || RecoveryInProgress() || IsParallelWorker())
		return false;
	if (held_relation(relid) >= 0)
		return true;
	if ((m = sift_maint_table()) == NULL)
		return false;
	if (!hooked)
	{
		before_shmem_exit(rel_hold_exit_cb, (Datum) 0);
		sift_xact_callback(rel_hold_xact_cb, NULL);
		sift_subxact_callback(rel_hold_subxact_cb, NULL);
		hooked = true;
	}
	sift_xact_touch();
	if (n_rel_held >= REL_HELD_MAX)
		return false;
	if (!sift_maint_rel_hold(m, &sift_maint_server_host, MyDatabaseId, relid, MyProcNumber))
	{
		(void) sift_maint_reap(m, &sift_maint_server_host);
		if (!sift_maint_rel_hold(m, &sift_maint_server_host, MyDatabaseId, relid, MyProcNumber))
			return false;
	}
	held = n_rel_held++;
	rel_held[held] = (HeldRel) {.db = MyDatabaseId,.rel = relid,.subxid = GetCurrentSubTransactionId()};
	PG_TRY();
	{
		while (sift_maint_rel_claimed(m, MyDatabaseId, relid))
		{
			CHECK_FOR_INTERRUPTS();
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH,
							 5, sift_wait_event(SIFT_WAIT_NAP));
			ResetLatch(MyLatch);
			(void) sift_maint_reap(m, &sift_maint_server_host);
		}
	}
	PG_CATCH();
	{
		sift_maint_rel_vacuum_end(relid, false, false);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (capture_cutoff)
		rel_held[held].sweep_seq = sift_maint_request_seq(m);
	return true;
}

void
sift_maint_rel_vacuum_compacted(Oid relid, const struct SiftU64Set *parts)
{
	int held = held_relation(relid);

	if (held >= 0)
		sift_maint_part_purge_vacuum(table, MyDatabaseId, relid, parts, rel_held[held].sweep_seq);
}

void
sift_maint_rel_vacuum_end(Oid relid, bool succeeded, bool keep_hold)
{
	SiftMaintShmem *m = table;

	if (!OidIsValid(relid) || n_rel_held == 0)
		return;
	for (int i = n_rel_held - 1; i >= 0; i--)
	{
		if (rel_held[i].db == MyDatabaseId && rel_held[i].rel == relid)
		{
			uint64 sweep_seq = rel_held[i].sweep_seq;

			if (keep_hold)
			{
				rel_held[i].settled = succeeded;
				return;
			}
			rel_held[i] = rel_held[--n_rel_held];
			if (m != NULL)
			{
				if (succeeded)
					sift_maint_rel_purge_vacuum(m, MyDatabaseId, relid, sweep_seq);
				sift_maint_rel_release(m, &sift_maint_server_host, MyDatabaseId, relid);
				sift_maint_wake_here();
			}
			break;
		}
	}
}

Relation
sift_maint_open(Oid relid, LOCKMODE lock)
{
	for (;;)
	{
		Oid			heapoid = IndexGetRelation(relid, true);
		Relation	rel;

		SIFT_POINT("sift-maint-f2-before-table-lock");
		if (OidIsValid(heapoid))
			LockRelationOid(heapoid, lock);
		SIFT_POINT("sift-maint-f2-after-table-lock");
		rel = try_relation_open(relid, lock);
		if (rel == NULL || !OidIsValid(heapoid) || rel->rd_index->indrelid == heapoid)
			return rel;
		relation_close(rel, lock);
	}
}

static bool worker_connected;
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

/* Runs at exit, where an error would skip the exit callbacks after it: an error of the kick (out of memory) is dropped, and the launcher starts the waiting workers at its next nap */
static void
worker_exit_cb(int code, Datum arg pg_attribute_unused())
{
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		if (!worker_connected)
			sift_maint_worker_unconnected(table, &sift_maint_server_host, worker_ticket, worker_db, worker_terminated);
		else
		{
			sift_maint_release_pid(table, &sift_maint_server_host, MyProcPid, code != 0 && !worker_terminated);
			sift_maint_worker_exit(table, worker_ticket.worker, MyProcPid);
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

static void
launcher_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	pg_atomic_write_u32(&table->launcher, 0);
}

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
static void
reload_config(void)
{
	if (!ConfigReloadPending)
		return;
	ConfigReloadPending = false;
	ProcessConfigFile(PGC_SIGHUP);
}

/* The claim whose step runs now (stepping), and the reason it gave for its end (sift_maint_skip) */
static SiftMaintClaim step_claim;
static bool stepping;
static SiftMaintSkip step_skip;

void
sift_maint_set_cursor(const SiftMaintClaim *claim, const SiftMaintCursor *cursor)
{
	const SiftMaintSlot *slot;

	if (!stepping)
		return;
	sift_maint_begin(table);
	slot = &table->slot[claim->slot];
	if (slot->state == SIFT_SLOT_CLAIMED && slot->pid == MyProcPid && slot->gen == claim->gen && !slot->rerun)
		table->cursor[claim->slot] = *cursor;
	sift_maint_end(table);
}

void
sift_maint_skip(SiftMaintSkip why)
{
	step_skip = why;
}

static SiftMaintSkip
skip_of(SiftMaintStep r)
{
	if (step_skip != SIFT_SKIP_NONE)
		return step_skip;
	return r == SIFT_MSTEP_BUSY ? SIFT_SKIP_LOCK_BUSY : r == SIFT_MSTEP_DEFERRED ? SIFT_SKIP_PACER_OLTP : r == SIFT_MSTEP_FAILED ? SIFT_SKIP_ERROR : SIFT_SKIP_NONE;
}

/* The pages a step reads and writes are paced at the tier of its claim (core/maint/pace.c); the slot keeps why the step ended as it did */
static SiftMaintStep
paced_step(const SiftMaintClaim *claim, void *arg)
{
	SiftMaintStep r;

	if (TransactionIdIsValid(claim->prepared_xid) && TransactionIdIsInProgress(claim->prepared_xid))
	{
		sift_maint_note_skip(table, claim, MyProcPid, SIFT_SKIP_PREPARED_XACT, 0);
		return SIFT_MSTEP_BUSY;
	}
	sift_worker_queue_tier(claim->tier);
	sift_pacer_queue_relation(claim->rel);
	sift_f2_pace_begin();
	step_claim = *claim;
	step_skip = SIFT_SKIP_NONE;
	stepping = true;
	r = stepper(claim, arg);
	stepping = false;
	sift_maint_note_skip(table, claim, MyProcPid, skip_of(r), 0);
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

		stepping = false;
		MemoryContextSwitchTo(cx);
		err = CopyErrorData();
		recover_from_error(cx);
		sift_f2_pace_reset();
		if (was_stepping)
			sift_maint_note_skip(m, &step_claim, MyProcPid, SIFT_SKIP_ERROR, (uint32) err->sqlerrcode);
		sift_maint_release_pid(m, &sift_maint_server_host, MyProcPid, true);
		if (was_stepping && ERRCODE_TO_CATEGORY(err->sqlerrcode) != ERRCODE_OPERATOR_INTERVENTION && !sift_damage_caught(err))
			note_step_failed(cx, err);
		FreeErrorData(err);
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

/* A dynamic worker drains the highest priority requests of its database and leaves after SIFT_MAINT_IDLE_NAPS naps with nothing to do and nothing due soon */
void
sift_maint_sched_worker_main(Datum main_arg)
{
	Oid			db = DatumGetObjectId(main_arg);
	SiftMaintShmem *m;
	bool		yielded = false;

	memcpy(&worker_ticket, MyBgworkerEntry->bgw_extra, sizeof(worker_ticket));
	worker_db = db;
	pqsignal(SIGTERM, worker_term);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	if ((m = sift_maint_table()) == NULL)
		proc_exit(0);
	before_shmem_exit(worker_exit_cb, (Datum) 0);
	BackgroundWorkerInitializeConnectionByOid(db, InvalidOid, 0);
	worker_connected = true;
	sift_worker_queue_enter();
	sift_maint_db_connected(m, db);
	if (!sift_maint_worker_started(m, worker_ticket, db, MyProcPid, MyProcNumber))
		proc_exit(0);
	Assert(stepper != NULL);
	for (int idle = 0;;)
	{
		int			ran;

		ResetLatch(MyLatch);
		reload_config();
		ran = run_guarded(m, db, &yielded);
		if (ran > 0 || sift_maint_due_soon(m, &sift_maint_server_host, db))
			idle = 0;
		else if (sift_maint_take_rescan(m, db))
		{
			rescan_guarded();
			idle = 0;
			continue;
		}
		if (launcher_registered)
			sift_maint_reap_due(m, &sift_maint_server_host, GetCurrentTimestamp());
		if ((idle >= SIFT_MAINT_IDLE_NAPS || yielded) &&
			(launcher_registered || sift_maint_worker_handoff(m, &sift_maint_server_host, &worker_ticket, db, MyProcPid, MyProcNumber, GetCurrentTimestamp(), yielded)))
		{
			if (!launcher_registered && !sift_maint_idle(m))
				sift_maint_dispatch(m, &sift_maint_server_host, SIFT_MAINT_MODE_DYNAMIC, yielded ? db : InvalidOid);
			break;
		}
		if (!launcher_registered && !sift_maint_idle(m))
			sift_maint_dispatch(m, &sift_maint_server_host, SIFT_MAINT_MODE_DYNAMIC, db);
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

/*
 * Sleeps on its latch with no timer while the queue is empty and no worker runs: it looks at nothing, so it counts nothing; a request or a reload wakes it, and it starts the worker of the
 * database that has the best request waiting. Whether a request is queued is the setting of the session that asks (sift.async_maintenance), not the launcher's
 */
void
sift_maint_sched_launcher_main(Datum main_arg pg_attribute_unused())
{
	SiftMaintShmem *m;

	pqsignal(SIGTERM, die);
	pqsignal(SIGHUP, SignalHandlerForConfigReload);
	BackgroundWorkerUnblockSignals();
	if ((m = sift_maint_table()) == NULL)
		proc_exit(0);
	pg_atomic_write_u32(&m->launcher, MyProcNumber + 1);
	before_shmem_exit(launcher_exit_cb, 0);
	for (;;)
	{
		ResetLatch(MyLatch);
		reload_config();
		sift_standby_horizon_heartbeat();
		if (sift_maint_idle(m))
		{
			if (sift_standby_horizon_streaming())
				(void) nap(SIFT_HORIZON_SAMPLE_SECS * 1000);
			else
				sleep_until_woken();
			continue;
		}
		while (sift_maint_kick(m, &sift_maint_server_host) == SIFT_KICK_SPAWNED)
			;
		(void) nap(m->naptime_ms);
	}
}
