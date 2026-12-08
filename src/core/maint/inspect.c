/*
 * core/maint/inspect.c - sift_internal.maint_queue() and sift_internal.maint_pacer(): the support of sift.activity. The first lists the jobs of the background maintenance that run and wait in this
 * database, from a coherent copy of the queue (core/maint/sched.h, sift_maint_snapshot: no lock of the writers is held); the second says what the workers are doing to the server: how many run,
 * how many may, and the pace the pacer last decided (core/maint/pacer.h, sift_pacer_snapshot).
 *
 * The pace is what a maintenance worker last looked at (every 250 ms while one runs): FULL, 0 ms and 0 backends before the first look, and the values of the last one when no worker has run since.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/rel.h"

#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/sql/sql.h"
#include "core/sql/api.h"

PG_FUNCTION_INFO_V1(sift_maint_queue);
PG_FUNCTION_INFO_V1(sift_maint_pacer);
PG_FUNCTION_INFO_V1(sift_maint_worker_blocker_sql);
PG_FUNCTION_INFO_V1(sift_maint_blocker);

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
	MQ_NCOLS
};

static const Oid queue_types[MQ_NCOLS] = {
	INT4OID, OIDOID, INT8OID, TEXTOID, TEXTOID, INT4OID, INT8OID, INT8OID, INT8OID, TIMESTAMPTZOID, BOOLOID, TEXTOID, TEXTOID, INT8OID, INT8OID, TEXTOID, INT4OID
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
	if (!diag->async_on)
		return "sift.async_maintenance is off";
	if (RecoveryInProgress())
		return "standby";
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
