/*
 * core/maint/inspect.c - sift_internal.maint_queue() and sift_internal.maint_pacer(): the support of sift.activity. The first lists the jobs of the background maintenance that run and wait in this
 * database, from a coherent copy of the queue (core/maint/sched.h, sift_maint_snapshot: no lock of the writers is held); the second says what the workers are doing to the server: how many run,
 * how many may, and the pace the pacer last decided (core/maint/pacer.h, sift_pacer_snapshot).
 *
 * The pace is what a maintenance worker last looked at (every 250 ms while one runs): FULL, 0 ms and 0 backends before the first look, and the values of the last one when no worker has run since.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "funcapi.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/maint/sched_pick.h"
#include "core/memtrack.h"
#include "core/progress_internal.h"
#include "core/sql/sql.h"
#include "core/sql/api.h"
#include "table/wal.h"

PG_FUNCTION_INFO_V1(sift_maint_queue);
PG_FUNCTION_INFO_V1(sift_maint_pacer);
PG_FUNCTION_INFO_V1(sift_maint_worker_blocker_sql);
PG_FUNCTION_INFO_V1(sift_maint_blocker);
PG_FUNCTION_INFO_V1(sift_rel_observability);
PG_FUNCTION_INFO_V1(sift_runtime_capabilities);
PG_FUNCTION_INFO_V1(sift_maint_rss);
PG_FUNCTION_INFO_V1(sift_maint_history);

/* columns of sift_internal.maint_queue, in the order of sql/6.0/15-unified-api.sql */
enum QueueCol
{
	MQ_PID,
	MQ_RELATION,
	MQ_PART_ID,
	MQ_JOB,
	MQ_PHASE,
	MQ_PRIORITY,
	MQ_DONE,
	MQ_TOTAL,
	MQ_BYTES_WRITTEN,
	MQ_STARTED_AT,
	MQ_QUEUED,
	MQ_LAST_SKIP,
	MQ_LAST_SQLSTATE,
	MQ_WAL_BYTES,
	MQ_OBJECT_BYTES,
	MQ_POOL,
	MQ_AUX_WORKERS,
	MQ_NEXT_RUN_AT,
	MQ_BLOCKER,
	MQ_BLOCKED_UNTIL,
	MQ_FIRST_DUE,
	MQ_CLAIMS,
	MQ_COMMITTED_STEPS,
	MQ_IDLE_STEPS,
	MQ_COALESCED,
	MQ_RERUNS,
	MQ_LAST_OUTCOME,
	MQ_STEP_WAL_BYTES,
	MQ_NCOLS
};

static const Oid queue_types[MQ_NCOLS] = {
	INT4OID, OIDOID, INT8OID, TEXTOID, TEXTOID, INT4OID, INT8OID, INT8OID, INT8OID, TIMESTAMPTZOID, BOOLOID, TEXTOID, TEXTOID, INT8OID, INT8OID, TEXTOID, INT4OID, TIMESTAMPTZOID,
	TEXTOID, TIMESTAMPTZOID, TIMESTAMPTZOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, TEXTOID, INT8OID
};

/* columns of sift_internal.maint_pacer, in the order of sql/6.0/15-unified-api.sql */
enum PacerCol
{
	MP_WORKERS_ACTIVE,
	MP_WORKERS_MAX,
	MP_PACER_MODE,
	MP_PACER_DELAY_MS,
	MP_OLTP_ACTIVE_BACKENDS,
	MP_NCOLS
};

static const Oid pacer_types[MP_NCOLS] = {INT4OID, INT4OID, TEXTOID, INT4OID, INT4OID};

static const char *const pacer_mode_names[] = {
	[SIFT_PACE_FULL] = "full",
	[SIFT_PACE_MODERATE] = "moderate",
	[SIFT_PACE_THROTTLED] = "throttled",
	[SIFT_PACE_DEFERRED] = "deferred"
};

/* The queue as the server holds it, or nothing where the registry had no room for it */
static int
queue_copy(SiftMaintRow *rows, SiftMaintStatus *status)
{
	SiftMaintShmem *m = sift_maint_table();

	memset(status, 0, sizeof(*status));
	return m == NULL ? 0 : sift_maint_snapshot(m, &sift_maint_server_host, rows, status);
}

/* Why a queued job waits now and until when, and what its claims came to since it entered the queue: claims = committed_steps + idle_steps + the one in flight */
static void
queue_tally(const SiftMaintRow *q, Datum *v, bool *nulls)
{
	const SiftMaintTally *t = &q->tally;
	uint64		committed = (uint64) t->outcome[SIFT_MSTEP_DONE] + t->outcome[SIFT_MSTEP_MORE];
	uint64		ended = 0;

	for (int o = 0; o < SIFT_MAINT_OUTCOMES; o++)
		ended += t->outcome[o];
	nulls[MQ_BLOCKER] = !q->queued || q->blocker == SIFT_SKIP_NONE;
	v[MQ_BLOCKER] = CStringGetTextDatum(sift_maint_skip_name(q->blocker));
	nulls[MQ_BLOCKED_UNTIL] = q->blocked_until == 0;
	v[MQ_BLOCKED_UNTIL] = TimestampTzGetDatum(q->blocked_until);
	nulls[MQ_FIRST_DUE] = q->first_due == 0;
	v[MQ_FIRST_DUE] = TimestampTzGetDatum(q->first_due);
	v[MQ_CLAIMS] = Int64GetDatum((int64) t->claims);
	v[MQ_COMMITTED_STEPS] = Int64GetDatum((int64) committed);
	v[MQ_IDLE_STEPS] = Int64GetDatum((int64) (ended - committed));
	v[MQ_COALESCED] = Int64GetDatum((int64) t->coalesced);
	v[MQ_RERUNS] = Int64GetDatum((int64) t->reruns);
	nulls[MQ_LAST_OUTCOME] = ended == 0;
	v[MQ_LAST_OUTCOME] = CStringGetTextDatum(sift_maint_outcome_name(t->last));
	v[MQ_STEP_WAL_BYTES] = Int64GetDatum((int64) t->wal_bytes);
}

Datum
sift_maint_queue(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftMaintRow *rows = palloc(SIFT_MAINT_SLOTS * sizeof(SiftMaintRow));
	SiftMaintStatus status;
	int			n;

	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, queue_types, MQ_LAST_SKIP, MQ_NCOLS);	/* the release candidate of 6.0 has neither last_skip nor last_sqlstate */
	n = queue_copy(rows, &status);
	for (int i = 0; i < n; i++)
	{
		const SiftMaintRow *q = &rows[i];
		Datum		v[MQ_NCOLS] = {0};
		bool		nulls[MQ_NCOLS] = {false};

		if (q->db != MyDatabaseId || !sift_may_inspect_rel(q->rel))
			continue;
		nulls[MQ_PID] = q->pid == 0;
		v[MQ_PID] = Int32GetDatum(q->pid);
		v[MQ_RELATION] = ObjectIdGetDatum(q->rel);
		v[MQ_PART_ID] = Int64GetDatum((int64) q->part_id);
		v[MQ_JOB] = CStringGetTextDatum(sift_maint_job_name(q->kind, q->tier));
		v[MQ_PHASE] = CStringGetTextDatum(sift_maint_phase_name(q->phase));
		v[MQ_PRIORITY] = Int32GetDatum((int32) q->priority);
		v[MQ_DONE] = Int64GetDatum((int64) q->done);
		v[MQ_TOTAL] = Int64GetDatum((int64) q->total);
		v[MQ_BYTES_WRITTEN] = Int64GetDatum((int64) q->bytes_written);
		v[MQ_STARTED_AT] = TimestampTzGetDatum(q->started_at);
		v[MQ_QUEUED] = BoolGetDatum(q->queued);
		nulls[MQ_LAST_SKIP] = q->last_skip == SIFT_SKIP_NONE;
		v[MQ_LAST_SKIP] = CStringGetTextDatum(sift_maint_skip_name(q->last_skip));
		nulls[MQ_LAST_SQLSTATE] = q->last_sqlstate == 0;
		v[MQ_LAST_SQLSTATE] = CStringGetTextDatum(unpack_sql_state((int) q->last_sqlstate));
		v[MQ_WAL_BYTES] = Int64GetDatum((int64) q->live.wal_bytes);
		v[MQ_OBJECT_BYTES] = Int64GetDatum((int64) q->live.object_bytes);
		v[MQ_POOL] = CStringGetTextDatum((q->pid != 0 ? q->live.pool == 0 : q->tier == SIFT_TIER_P0) ? "fast" : "heavy");
		v[MQ_AUX_WORKERS] = Int32GetDatum(q->live.aux_workers);
		nulls[MQ_NEXT_RUN_AT] = q->not_before == 0;
		v[MQ_NEXT_RUN_AT] = TimestampTzGetDatum(q->not_before);
		queue_tally(q, v, nulls);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum) 0;
}

Datum
sift_maint_blocker(PG_FUNCTION_ARGS)
{
	const char *blocker = sift_maint_blocker_reason();

	if (blocker != NULL)
		PG_RETURN_TEXT_P(cstring_to_text(blocker));
	if (sift_maint_standby_blocks_tail())
		PG_RETURN_TEXT_P(cstring_to_text(sift_maint_skip_name(SIFT_SKIP_STANDBY_STREAM)));
	PG_RETURN_NULL();
}

Datum
sift_maint_pacer(PG_FUNCTION_ARGS)
{
	TupleDesc	desc;
	SiftMaintStatus status;
	SiftMaintDiag diag;
	SiftPacerSnapshot pace;
	Datum		v[MP_NCOLS] = {0};
	bool		nulls[MP_NCOLS] = {false};
	TypeFuncClass kind = get_call_result_type(fcinfo, NULL, &desc);

	SIFT_INVARIANT(kind == TYPEFUNC_COMPOSITE, "sift_internal.maint_pacer must return a row");
	sift_api_check_desc(desc, pacer_types, MP_NCOLS, MP_NCOLS);
	if (!sift_may_read_stats())
	{
		memset(nulls, true, sizeof(nulls));
		return sift_result_row(fcinfo, v, nulls);
	}
	(void) queue_copy(NULL, &status);
	sift_pacer_snapshot(&pace);
	diag = sift_maint_diag();
	v[MP_WORKERS_ACTIVE] = Int32GetDatum((int32) status.workers_active);
	v[MP_WORKERS_MAX] = Int32GetDatum(diag.mode >= SIFT_MAINT_MODE_DYNAMIC ? diag.effective_max : 0);
	v[MP_PACER_MODE] = CStringGetTextDatum(pacer_mode_names[pace.mode]);
	v[MP_PACER_DELAY_MS] = Int32GetDatum(pace.delay_ms);
	v[MP_OLTP_ACTIVE_BACKENDS] = Int32GetDatum((int32) pace.active_oltp);
	return sift_result_row(fcinfo, v, nulls);
}

static const char *
capacity_blocker(const SiftMaintDiag *diag)
{
	if (diag->configured_max == 0)
		return "sift.max_maint_workers is 0";
	if (diag->mode == SIFT_MAINT_MODE_LOCAL)
		return "shared maintenance queue unavailable";
	if (diag->effective_max == 0 && diag->async_on && !RecoveryInProgress())
	{
		if (diag->legacy_workers >= diag->configured_max)
			return psprintf("sift.max_maint_workers = %d leaves 0 maintenance worker slots (%d legacy workers)",
								diag->configured_max, diag->legacy_workers);
		return psprintf("max_worker_processes = %d leaves 0 maintenance worker slots (sift.max_maint_workers = %d, other_bgworkers = %d)",
						max_worker_processes, diag->configured_max, diag->other_bgworkers);
	}
	return NULL;
}

const char *
sift_maint_worker_blocker(const SiftMaintDiag *diag)
{
	if (RecoveryInProgress())
		return NULL;
	if (!diag->async_on)
		return "sift.async_maintenance is off";
	return capacity_blocker(diag);
}

Datum
sift_maint_worker_blocker_sql(PG_FUNCTION_ARGS)
{
	SiftMaintDiag diag;
	const char *reason;

	if (!sift_may_read_stats())
		PG_RETURN_NULL();
	diag = sift_maint_diag();
	reason = sift_maint_worker_blocker(&diag);
	if (reason == NULL)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(cstring_to_text(reason));
}

int
sift_maint_collect_blockers(Relation rel, Datum *out)
{
	SiftMaintDiag diag = sift_maint_diag();
	const char *reason = capacity_blocker(&diag);
	int			n = 0;

	if (!diag.async_on)
		out[n++] = CStringGetTextDatum("sift.async_maintenance is off");
	if (RecoveryInProgress())
		out[n++] = CStringGetTextDatum("standby");
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		out[n++] = CStringGetTextDatum("temporary table");
	if (reason != NULL)
		out[n++] = CStringGetTextDatum(reason);
	return n;
}

StaticAssertDecl(sizeof(SiftMaintRelObs) == 128, "rel_obs entry is two cache lines");

static const char *
sift_derived_trigger_name(SiftDerivedTrigger trigger)
{
	static const char *const names[] = {
		[SIFT_DTRIG_NONE] = NULL,
		[SIFT_DTRIG_BASE_DV] = "base_dv",
		[SIFT_DTRIG_BASE_L0] = "base_l0",
		[SIFT_DTRIG_LOOKUP_JOURNAL] = "lookup_journal",
		[SIFT_DTRIG_SCOPE_PAIRS] = "scope_pairs",
		[SIFT_DTRIG_MANUAL] = "manual"
	};

	return (unsigned) trigger < lengthof(names) ? names[trigger] : NULL;
}

static SiftMaintRelObs *
rel_obs_find_locked(SiftMaintShmem *m, Oid db, Oid rel, bool create)
{
	int			empty = -1;

	sift_phase_visit(sift_resource_id(core_maint_inspect, rel_obs_find_locked_visits, count));
	for (int i = 0; i < SIFT_MAINT_REL_OBS; i++)
	{
		if (m->rel_obs[i].db == db && m->rel_obs[i].rel == rel)
			return &m->rel_obs[i];
		if (empty < 0 && !OidIsValid(m->rel_obs[i].db))
			empty = i;
	}
	if (!create)
		return NULL;
	if (empty < 0)
		empty = (int) SIFT_RING_SLOT(m->rel_obs_next, SIFT_MAINT_REL_OBS);
	memset(&m->rel_obs[empty], 0, sizeof(m->rel_obs[empty]));
	m->rel_obs[empty].db = db;
	m->rel_obs[empty].rel = rel;
	return &m->rel_obs[empty];
}

static void
sift_maint_obs_note_run(SiftMaintShmem *m, Oid db, Oid rel, uint64 bytes_written, uint64 elapsed_ms,
						uint64 reused_batches, uint64 rebuilt_batches, SiftDerivedTrigger trigger)
{
	SiftMaintRelObs *e;

	sift_shm_lock(&m->lock);
	e = rel_obs_find_locked(m, db, rel, true);
	e->runs++;
	e->total_bytes_written += bytes_written;
	e->last_bytes_written = bytes_written;
	e->total_ms += elapsed_ms;
	e->reused_batches += reused_batches;
	e->rebuilt_batches += rebuilt_batches;
	if (trigger != SIFT_DTRIG_NONE)
		e->last_trigger = (uint8) trigger;
	sift_shm_unlock(&m->lock);
}

static void
sift_maint_obs_note_trigger(SiftMaintShmem *m, Oid db, Oid rel, SiftDerivedTrigger trigger)
{
	SiftMaintRelObs *e;

	if (trigger == SIFT_DTRIG_NONE)
		return;
	sift_shm_lock(&m->lock);
	e = rel_obs_find_locked(m, db, rel, true);
	e->last_trigger = (uint8) trigger;
	sift_shm_unlock(&m->lock);
}

static void
sift_maint_obs_note_preagg(SiftMaintShmem *m, Oid db, Oid rel, uint64 scans, uint64 delta_rows, uint64 fallbacks)
{
	SiftMaintRelObs *e;

	sift_shm_lock(&m->lock);
	e = rel_obs_find_locked(m, db, rel, true);
	e->preagg_scans += scans;
	e->delta_rows_overlaid += delta_rows;
	e->base_fallbacks += fallbacks;
	sift_shm_unlock(&m->lock);
}

bool
sift_maint_obs_read(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintRelObs *out, TimestampTz *next_run_at)
{
	const SiftMaintRelObs *e;
	TimestampTz next = 0;

	sift_phase_visit(sift_resource_id(core_maint_inspect, maint_obs_read_visits, count));
	memset(out, 0, sizeof(*out));
	sift_shm_lock(&m->lock);
	e = rel_obs_find_locked(m, db, rel, false);
	if (e != NULL)
		*out = *e;
	for (int i = m->rel_head[sift_maint_rel_bucket(db, rel)]; i >= 0; i = m->slot[i].rel_next)
	{
		const SiftMaintSlot *s = &m->slot[i];

		if (s->db == db && s->rel == rel && s->state == SIFT_SLOT_QUEUED && s->not_before > 0 &&
			(next == 0 || s->not_before < next))
			next = s->not_before;
	}
	sift_shm_unlock(&m->lock);
	if (next_run_at != NULL)
		*next_run_at = next;
	return e != NULL;
}

void
sift_maint_rel_obs_note_run(Oid db, Oid rel, uint64 bytes_written, uint64 elapsed_ms,
							uint64 reused_batches, uint64 rebuilt_batches, SiftDerivedTrigger trigger)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && OidIsValid(db) && OidIsValid(rel))
		sift_maint_obs_note_run(m, db, rel, bytes_written, elapsed_ms, reused_batches, rebuilt_batches, trigger);
}

void
sift_maint_rel_obs_note_trigger(Oid db, Oid rel, SiftDerivedTrigger trigger)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && OidIsValid(db) && OidIsValid(rel))
		sift_maint_obs_note_trigger(m, db, rel, trigger);
}

void
sift_maint_rel_obs_note_preagg(Oid db, Oid rel, uint64 scans, uint64 delta_rows, uint64 fallbacks)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && OidIsValid(db) && OidIsValid(rel))
		sift_maint_obs_note_preagg(m, db, rel, scans, delta_rows, fallbacks);
}

void
sift_maint_rel_obs_note_synced(Oid db, Oid rel, Oid index_relnum, Oid base_relnum, uint64 synced_ver)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintRelObs *e;

	if (m == NULL || !OidIsValid(db) || !OidIsValid(rel) || synced_ver == 0)
		return;
	sift_shm_lock(&m->lock);
	e = rel_obs_find_locked(m, db, rel, true);
	if (e->synced_index_relnum != index_relnum || e->synced_base_relnum != base_relnum ||
		synced_ver > e->synced_base_ver)
	{
		e->synced_index_relnum = index_relnum;
		e->synced_base_relnum = base_relnum;
		e->synced_base_ver = synced_ver;
	}
	sift_shm_unlock(&m->lock);
}

uint64
sift_maint_rel_obs_synced_ver(Oid db, Oid rel, Oid index_relnum, Oid base_relnum)
{
	SiftMaintShmem *m = sift_maint_table();
	const SiftMaintRelObs *e;
	uint64		ver = 0;

	if (m == NULL || !OidIsValid(db) || !OidIsValid(rel))
		return 0;
	sift_shm_lock(&m->lock);
	e = rel_obs_find_locked(m, db, rel, false);
	if (e != NULL && e->synced_index_relnum == index_relnum && e->synced_base_relnum == base_relnum)
		ver = e->synced_base_ver;
	sift_shm_unlock(&m->lock);
	return ver;
}

static const Oid rel_obs_types[11] = {
	INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, TEXTOID, TIMESTAMPTZOID, INT8OID, INT8OID, INT8OID
};

Datum
sift_rel_observability(PG_FUNCTION_ARGS)
{
	Oid			relid = PG_GETARG_OID(0);
	TupleDesc	desc;
	TypeFuncClass kind = get_call_result_type(fcinfo, NULL, &desc);
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintRelObs obs = {0};
	TimestampTz next_run_at = 0;
	const char *trig;
	Datum		v[11] = {0};
	bool		nulls[11] = {false};

	sift_phase_visit(sift_resource_id(core_maint_inspect, rel_observability_visits, count));
	SIFT_INVARIANT(kind == TYPEFUNC_COMPOSITE, "sift_internal.rel_observability must return a row");
	sift_api_check_desc(desc, rel_obs_types, 11, 11);
	if (!sift_may_inspect_rel(relid))
	{
		memset(nulls, true, sizeof(nulls));
		return sift_result_row(fcinfo, v, nulls);
	}
	if (m != NULL)
		(void) sift_maint_obs_read(m, MyDatabaseId, relid, &obs, &next_run_at);
	trig = sift_derived_trigger_name((SiftDerivedTrigger) obs.last_trigger);
	v[0] = Int64GetDatum((int64) obs.runs);
	v[1] = Int64GetDatum((int64) obs.total_bytes_written);
	v[2] = Int64GetDatum((int64) obs.last_bytes_written);
	v[3] = Int64GetDatum((int64) obs.total_ms);
	v[4] = Int64GetDatum((int64) obs.reused_batches);
	v[5] = Int64GetDatum((int64) obs.rebuilt_batches);
	nulls[6] = trig == NULL;
	if (trig != NULL)
		v[6] = CStringGetTextDatum(trig);
	nulls[7] = next_run_at == 0;
	if (next_run_at != 0)
		v[7] = TimestampTzGetDatum(next_run_at);
	v[8] = Int64GetDatum((int64) obs.preagg_scans);
	v[9] = Int64GetDatum((int64) obs.delta_rows_overlaid);
	v[10] = Int64GetDatum((int64) obs.base_fallbacks);
	return sift_result_row(fcinfo, v, nulls);
}

static const Oid runtime_cap_types[6] = {
	BOOLOID, BOOLOID, BOOLOID, BOOLOID, BOOLOID, BOOLOID
};

Datum
sift_runtime_capabilities(PG_FUNCTION_ARGS)
{
	TupleDesc	desc;
	TypeFuncClass kind = get_call_result_type(fcinfo, NULL, &desc);
	bool		preloaded = sift_maint_launcher_preloaded();
	bool		vm_rmgr = sift_vm_rmgr_active();
	bool		tbl_rmgr = sift_tbl_rmgr_active();
	Datum		v[6] = {
		BoolGetDatum(preloaded),
		BoolGetDatum(vm_rmgr && tbl_rmgr),
		BoolGetDatum(vm_rmgr),
		BoolGetDatum(tbl_rmgr),
		BoolGetDatum(preloaded),
		BoolGetDatum(RecoveryInProgress())
	};
	bool		nulls[6] = {false};

	SIFT_INVARIANT(kind == TYPEFUNC_COMPOSITE, "sift_internal.runtime_capabilities must return a row");
	sift_api_check_desc(desc, runtime_cap_types, 6, 6);
	return sift_result_row(fcinfo, v, nulls);
}

static void
atomic_max_u64(pg_atomic_uint64 *dst, uint64 val)
{
	uint64		cur = pg_atomic_read_u64(dst);

	while (val > cur && !pg_atomic_compare_exchange_u64(dst, &cur, val))
		;
}

bool
sift_maint_worker_rss_check(SiftMaintShmem *m, SiftRssReleaseReport *report_out)
{
	const uint64 budget = (uint64) sift_mem_maint_kb() * 1024;
	const uint64 soft_limit = (budget / 100) * SIFT_MEM_SOFT_PCT;
	const uint64 rss_before = sift_mem_rss_anon_bytes();
	const Size	cache_bytes = sift_cache_total_bytes();
	const bool	full_trim = (soft_limit > 0 && rss_before >= soft_limit) ||
		(budget > 0 && (uint64) cache_bytes > budget / 4) ||
		(rss_before == 0 && soft_limit > 0 && (uint64) cache_bytes >= soft_limit);
	const Size	heap_thresh = Max((Size) (1024 * 1024), (Size) Min(budget / 8, (uint64) (64 * 1024 * 1024)));
	const bool	heap_trim = !full_trim && budget > 0 && sift_mem_heap_free_bytes() >= heap_thresh;
	const bool	trimmed = full_trim || heap_trim;
	uint64		rss_after;
	SiftRssReleaseReport rep;

	if (full_trim)
	{
		sift_cache_discard_all();
		sift_mem_trim_os();
	}
	else if (heap_trim)
		sift_mem_trim_os();
	rss_after = trimmed ? sift_mem_rss_anon_bytes() : rss_before;
	rep = (SiftRssReleaseReport) {
		.rss_before_bytes = rss_before,
		.rss_after_bytes = rss_after,
		.released_bytes = rss_before > rss_after ? rss_before - rss_after : 0,
		.budget_bytes = budget,
		.trimmed = trimmed
	};
	if (m != NULL)
	{
		pg_atomic_fetch_add_u64(&m->rss.checks, 1);
		pg_atomic_write_u64(&m->rss.last_budget_bytes, rep.budget_bytes);
		atomic_max_u64(&m->rss.peak_rss_bytes, Max(rep.rss_before_bytes, rep.rss_after_bytes));
		if (trimmed)
		{
			pg_atomic_fetch_add_u64(&m->rss.trim_count, 1);
			pg_atomic_fetch_add_u64(&m->rss.released_bytes, rep.released_bytes);
			pg_atomic_write_u64(&m->rss.last_rss_before, rep.rss_before_bytes);
			pg_atomic_write_u64(&m->rss.last_rss_after, rep.rss_after_bytes);
			elog(DEBUG1, "sift maintenance worker rss trim: before=" UINT64_FORMAT " after=" UINT64_FORMAT " released=" UINT64_FORMAT " budget=" UINT64_FORMAT,
				 rep.rss_before_bytes, rep.rss_after_bytes, rep.released_bytes, rep.budget_bytes);
		}
	}
	if (report_out != NULL)
		*report_out = rep;
	return trimmed;
}

static const Oid maint_rss_types[7] = {
	INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID
};

Datum
sift_maint_rss(PG_FUNCTION_ARGS)
{
	TupleDesc	desc;
	TypeFuncClass kind = get_call_result_type(fcinfo, NULL, &desc);
	SiftMaintShmem *m = sift_maint_table();
	Datum		v[7] = {0};
	bool		nulls[7] = {false};

	SIFT_INVARIANT(kind == TYPEFUNC_COMPOSITE, "sift_internal.maint_rss must return a row");
	sift_api_check_desc(desc, maint_rss_types, 7, 7);
	if (!sift_may_read_stats())
	{
		memset(nulls, true, sizeof(nulls));
		return sift_result_row(fcinfo, v, nulls);
	}
	if (m != NULL)
	{
		v[0] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.checks));
		v[1] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.trim_count));
		v[2] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.released_bytes));
		v[3] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.peak_rss_bytes));
		v[4] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.last_rss_before));
		v[5] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.last_rss_after));
		v[6] = Int64GetDatum((int64) pg_atomic_read_u64(&m->rss.last_budget_bytes));
	}
	return sift_result_row(fcinfo, v, nulls);
}

StaticAssertDecl(sizeof(SiftMaintHistoryEntry) == 128, "maint_history entry is two cache lines");

enum HistoryCol
{
	MH_RELATION,
	MH_AM,
	MH_JOB,
	MH_STATUS,
	MH_TRIGGER_REASON,
	MH_STARTED_AT,
	MH_FINISHED_AT,
	MH_DURATION_MS,
	MH_SCANNED_ROWS,
	MH_COPIED_ROWS,
	MH_CARRIED_ROWS,
	MH_BYTES_WRITTEN,
	MH_WAL_BYTES,
	MH_BLOCKS_BEFORE,
	MH_BLOCKS_AFTER,
	MH_BLOCKS_SHRUNK,
	MH_REBUILD_REASONS,
	MH_SHRINK_SKIP_REASON,
	MH_SQLSTATE,
	MH_NCOLS
};

static const Oid history_types[MH_NCOLS] = {
	REGCLASSOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID,
	TIMESTAMPTZOID, TIMESTAMPTZOID, INT8OID,
	INT8OID, INT8OID, INT8OID, INT8OID, INT8OID,
	INT8OID, INT8OID, INT8OID,
	TEXTOID, TEXTOID, TEXTOID
};

static void
history_fill_progress(Oid rel, SiftMaintHistoryEntry *e)
{
	const ProgressHistory *h = sift_progress_last();
	int64		prog_written = 0;

	sift_phase_visit(sift_resource_id(core_maint_inspect, history_fill_progress_visits, count));
	if (h == NULL)
		return;
	for (int i = 0; i < h->count; i++)
	{
		const ProgressRow *r = &h->rows[i];

		if (r->rel != rel || (e->started_at != 0 && r->started < e->started_at))
			continue;
		if (r->phase == SIFT_PHASE_COUNT)
		{
			ProgressSample s = sift_progress_sum(r);

			if (strcmp(r->label, "scan") == 0)
			{
				e->scanned_rows += (int64) s.done;
				e->copied_rows += (int64) r->copied;
				e->carried_rows += (int64) r->carried;
				e->rebuild_reasons |= r->rebuild_reasons;
				prog_written += (int64) (r->refresh_recorded && r->unique_written_bytes > 0 ? r->unique_written_bytes : s.bytes);
			}
			else
				prog_written += (int64) s.bytes;
		}
	}
	if (e->bytes_written == 0 && prog_written > 0)
		e->bytes_written = prog_written;
}

void
sift_maint_history_note_step(Oid db, Oid rel, SiftMaintKind kind, SiftPacerTier tier,
							 SiftMaintStep step, SiftDerivedTrigger trigger, uint8 flags,
							 TimestampTz started_at, int64 bytes_written, int64 wal_bytes,
							 int64 blocks_before, int64 blocks_after, uint16 shrink_blocked,
							 uint32 sqlstate)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintHistoryEntry e = {0};
	TimestampTz finished_at = GetCurrentTimestamp();
	SiftApiAm	am;

	if (m == NULL || !OidIsValid(db) || !OidIsValid(rel))
		return;
	e.db = db;
	e.rel = rel;
	e.started_at = started_at != 0 ? started_at : finished_at;
	e.finished_at = finished_at;
	e.duration_ms = e.finished_at > e.started_at ? (e.finished_at - e.started_at) / 1000 : 0;
	e.bytes_written = Max(bytes_written, 0);
	e.wal_bytes = Max(wal_bytes, 0);
	e.blocks_before = Max(blocks_before, 0);
	e.blocks_after = Max(blocks_after, 0);
	e.blocks_shrunk = e.blocks_before > e.blocks_after ? e.blocks_before - e.blocks_after : 0;
	e.sqlstate = sqlstate;
	e.shrink_blocked = shrink_blocked;
	e.kind = (uint8) kind;
	e.tier = (uint8) tier;
	e.step = (uint8) step;
	e.trigger = (uint8) trigger;
	e.flags = flags;
	if (IsTransactionState() && sift_api_am_by_oid(sift_relid_relam(rel), &am))
		e.am = (uint8) (am + 1);
	history_fill_progress(rel, &e);
	sift_shm_lock(&m->lock);
	if (kind == SIFT_MK_DERIVED_REFRESH && (e.trigger == SIFT_DTRIG_NONE || e.bytes_written == 0))
	{
		const SiftMaintRelObs *obs = rel_obs_find_locked(m, db, rel, false);

		if (obs != NULL)
		{
			if (e.trigger == SIFT_DTRIG_NONE)
				e.trigger = obs->last_trigger;
			if (e.bytes_written == 0)
				e.bytes_written = (int64) obs->last_bytes_written;
		}
	}
	e.seq = ++m->history_seq;
	m->history[SIFT_RING_SLOT(m->history_next, SIFT_MAINT_HISTORY_SLOTS)] = e;
	sift_shm_unlock(&m->lock);
}

static int
history_cmp_desc(const void *a, const void *b)
{
	const SiftMaintHistoryEntry *ea = a;
	const SiftMaintHistoryEntry *eb = b;

	return ea->seq < eb->seq ? 1 : ea->seq > eb->seq ? -1 : 0;
}

static char *
history_rebuild_reasons(uint16 mask)
{
	static const char *const names[] = {
		"new_part", "dv", "unsettled_dv", "col_delta",
		"lookup", "lineage", "dict_or_meta", "full_part"
	};
	StringInfoData buf;

	sift_phase_visit(sift_resource_id(core_maint_inspect, history_rebuild_reasons_visits, count));
	if (mask == 0)
		return NULL;
	initStringInfo(&buf);
	for (unsigned i = 0; i < lengthof(names); i++)
	{
		if ((mask & (1U << i)) == 0)
			continue;
		if (buf.len > 0)
			appendStringInfoChar(&buf, ',');
		appendStringInfoString(&buf, names[i]);
	}
	return buf.len > 0 ? buf.data : NULL;
}

Datum
sift_maint_history(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Oid			filter_rel = PG_ARGISNULL(0) ? InvalidOid : PG_GETARG_OID(0);
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintHistoryEntry *rows;
	int			n = 0;

	sift_phase_visit(sift_resource_id(core_maint_inspect, maint_history_visits, count));
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, history_types, MH_NCOLS, MH_NCOLS);
	if (m == NULL)
		return (Datum) 0;
	rows = palloc(SIFT_MAINT_HISTORY_SLOTS * sizeof(*rows));	/* check-memory: allow fixed-size ring buffer copy (SIFT_MAINT_HISTORY_SLOTS = 256) */
	sift_shm_lock(&m->lock);
	for (int i = 0; i < SIFT_MAINT_HISTORY_SLOTS; i++)
	{
		const SiftMaintHistoryEntry *e = &m->history[i];

		if (e->seq != 0 && e->db == MyDatabaseId &&
			(!OidIsValid(filter_rel) || e->rel == filter_rel))
			rows[n++] = *e;
	}
	sift_shm_unlock(&m->lock);
	if (n > 1)
		qsort(rows, (size_t) n, sizeof(*rows), history_cmp_desc);
	for (int i = 0; i < n; i++)
	{
		const SiftMaintHistoryEntry *e = &rows[i];
		Datum		v[MH_NCOLS] = {0};
		bool		nulls[MH_NCOLS] = {false};
		const char *am_name = NULL;
		const char *trig;
		const char *shrink_skip;
		char	   *rebuild;
		SiftApiAm	am;

		if (!SearchSysCacheExists1(RELOID, ObjectIdGetDatum(e->rel)) || !sift_may_inspect_rel(e->rel))
			continue;
		if (e->am > 0)
			am_name = sift_api_am_name((SiftApiAm) (e->am - 1));
		else if (sift_api_am_by_oid(sift_relid_relam(e->rel), &am))
			am_name = sift_api_am_name(am);
		trig = sift_derived_trigger_name((SiftDerivedTrigger) e->trigger);
		rebuild = history_rebuild_reasons(e->rebuild_reasons);
		shrink_skip = sift_api_shrink_blocked_by(e->shrink_blocked);
		v[MH_RELATION] = ObjectIdGetDatum(e->rel);
		nulls[MH_AM] = am_name == NULL;
		if (am_name != NULL)
			v[MH_AM] = CStringGetTextDatum(am_name);
		v[MH_JOB] = CStringGetTextDatum((e->flags & SIFT_MHIST_MANUAL) ? "maintain" :
										sift_maint_job_name((SiftMaintKind) e->kind, (SiftPacerTier) e->tier));
		v[MH_STATUS] = CStringGetTextDatum(sift_maint_outcome_name((int) e->step));
		nulls[MH_TRIGGER_REASON] = trig == NULL;
		if (trig != NULL)
			v[MH_TRIGGER_REASON] = CStringGetTextDatum(trig);
		v[MH_STARTED_AT] = TimestampTzGetDatum(e->started_at);
		v[MH_FINISHED_AT] = TimestampTzGetDatum(e->finished_at);
		v[MH_DURATION_MS] = Int64GetDatum(e->duration_ms);
		v[MH_SCANNED_ROWS] = Int64GetDatum(e->scanned_rows);
		v[MH_COPIED_ROWS] = Int64GetDatum(e->copied_rows);
		v[MH_CARRIED_ROWS] = Int64GetDatum(e->carried_rows);
		v[MH_BYTES_WRITTEN] = Int64GetDatum(e->bytes_written);
		v[MH_WAL_BYTES] = Int64GetDatum(e->wal_bytes);
		if ((e->flags & SIFT_MHIST_HAS_BLOCKS) != 0)
		{
			v[MH_BLOCKS_BEFORE] = Int64GetDatum(e->blocks_before);
			v[MH_BLOCKS_AFTER] = Int64GetDatum(e->blocks_after);
			v[MH_BLOCKS_SHRUNK] = Int64GetDatum(e->blocks_shrunk);
		}
		else
			nulls[MH_BLOCKS_BEFORE] = nulls[MH_BLOCKS_AFTER] = nulls[MH_BLOCKS_SHRUNK] = true;
		nulls[MH_REBUILD_REASONS] = rebuild == NULL;
		if (rebuild != NULL)
			v[MH_REBUILD_REASONS] = CStringGetTextDatum(rebuild);
		nulls[MH_SHRINK_SKIP_REASON] = shrink_skip == NULL;
		if (shrink_skip != NULL)
			v[MH_SHRINK_SKIP_REASON] = CStringGetTextDatum(shrink_skip);
		nulls[MH_SQLSTATE] = e->sqlstate == 0;
		if (e->sqlstate != 0)
			v[MH_SQLSTATE] = CStringGetTextDatum(unpack_sql_state((int) e->sqlstate));
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
		if (rebuild != NULL)
			pfree(rebuild);
	}
	pfree(rows);
	return (Datum) 0;
}
