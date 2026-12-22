#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_class.h"
#include "catalog/pg_collation_d.h"
#include "commands/explain.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/numeric.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/wait_event.h"

#include "core/compat.h"
#include "core/inspect.h"
#include "core/format_ux.h"
#include "core/sift.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/progress_internal.h"
#include "core/shm/dsmreg.h"

PG_FUNCTION_INFO_V1(sift_resource_usage);
PG_FUNCTION_INFO_V1(sift_resource_bounds);

static const struct
{
	const char *reduction;
	const char *role;
} labels[SIFT_RESOURCE_COUNT] = {
#define X(key, phase, unit, kind, reduction, role, ...) [SIFT_RESOURCE_##key] = {#reduction, #role},
	SIFT_RESOURCES(X)
#undef X
};

static const char *const states[] = {"starting", "running", "waiting", "spilling", "complete", "failed"};
static const char *const losses[] = {NULL, "saturated", "unavailable", "truncated", "overflow", "missing worker", "partial checkpoint"};

static Datum
number(uint64 value)
{
	if (value <= PG_INT64_MAX)
		return NumericGetDatum(int64_to_numeric(value));
	return DirectFunctionCall3(numeric_in, CStringGetDatum(psprintf(UINT64_FORMAT, value)), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

static Datum
limit_ids(const SiftResource *resource)
{
	return DirectFunctionCall2Coll(text_to_array, C_COLLATION_OID, CStringGetTextDatum(resource->limits), CStringGetTextDatum(","));
}

static Datum
limit_defaults(const SiftResource *resource, const SiftPhaseInputs *defaults)
{
	sift_phase_visit(sift_resource_id(core_progress_read, limit_defaults_visits, count));
	ArrayBuildState *values = initArrayResult(INT8OID, CurrentMemoryContext, false);
	char	   *ids = pstrdup(resource->limits);
	char	   *next;

	for (char *id = ids; *id; id = next)
	{
		next = strchr(id, ',');
		if (next)
			*next++ = '\0';
		else
			next = id + strlen(id);
#define X(name) if (strcmp(id, #name) == 0) \
		accumArrayResult(values, Int64GetDatum(defaults->lim_##name.value), false, INT8OID, CurrentMemoryContext);
		SIFT_BOUND_LIMITS(X)
#undef X
	}
	return makeArrayResult(values, CurrentMemoryContext);
}

Datum
sift_resource_bounds(PG_FUNCTION_ARGS)
{
	sift_phase_visit(sift_resource_id(core_progress_read, resource_bounds_visits, count));
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftPhaseInputs inputs = sift_phase_inputs();
	SiftPhaseInputs defaults = inputs;

#ifdef SIFT_TESTING
#define X(name) defaults.lim_##name = sift_bound_value(sift_limit_default[SIFT_LIM_##name]);
	SIFT_BOUND_LIMITS(X)
#undef X
#endif

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < SIFT_RESOURCE_COUNT; i++)
	{
		const SiftResource *r = &sift_resources[i];
		SiftBoundValue b = sift_resource_bound(i, &inputs);
		Datum		v[19];
		bool		nulls[19] = {false};
		const SiftPhase *p = sift_resource_identity(i, v, &v[4]);

		v[2] = CStringGetTextDatum(p->operation);
		v[3] = CStringGetTextDatum(p->variant);
		v[8] = CStringGetTextDatum(labels[i].reduction);
		v[9] = CStringGetTextDatum(p->source);
		nulls[10] = !r->expression;
		if (r->expression)
			v[10] = CStringGetTextDatum(r->expression);
		v[11] = limit_ids(r);
		v[12] = CStringGetTextDatum(r->action);
		v[13] = CStringGetTextDatum(r->site);
		v[14] = CStringGetTextDatum(p->test_id);
		v[15] = CStringGetTextDatum("declared");
		nulls[16] = !b.known;
		if (b.known)
			v[16] = number(b.value);
		v[17] = CStringGetTextDatum(labels[i].role);
		v[18] = limit_defaults(r, &defaults);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	PG_RETURN_NULL();
}

typedef struct Reading
{
	const char *id;
	const char *unit;
	const char *state;
	const char *bound_state;
	const char *reason;
	SiftBoundValue bound;
	SiftBoundValue value;
	SiftBoundValue peak;
	SiftBoundValue reserved;
	bool		gauge;
	bool		exceeded;
	const SiftResource *resource;
} Reading;

static Reading
declared(const ProgressRow *r, const ProgressSample *s, int i)
{
	const SiftResource *d = &sift_resources[r->ids[i]];
	Reading		m = {.id = d->id,.unit = d->unit_name,.bound = r->bounds[i],.resource = d,
		.gauge = d->reduction == SIFT_REDUCE_gauge,.state = "unavailable"};

	m.bound_state = m.bound.known ? "finite" : d->kind == SIFT_BOUND_observed ? "observed_only" :
		d->kind == SIFT_BOUND_unbounded ? "unbounded" : "pending";
	if (s->measured & (1 << i))
	{
		m.state = "measured";
		m.value = sift_bound_value(s->value[i]);
		m.exceeded = m.bound.known && s->peak[i] > m.bound.value;
		if (m.gauge)
			m.peak = sift_bound_value(s->peak[i]);
		if (s->grants & (1 << i))
			m.reserved = sift_bound_value(s->reserved[i]);
	}
	return m;
}

static const char *
operation(const ProgressRow *r)
{
	if (r->phase != SIFT_PHASE_COUNT)
		return sift_phases[r->phase].operation;
	if (r->job != SIFT_JOB_NONE)
		return sift_job_name(r->job);
	if (r->am == sift_catalog()->am)
		return "bm25.build";
	if (r->am == sift_catalog()->scope_am)
		return "scope.build";
	if (r->am == sift_catalog()->preagg_am)
		return "preagg.build";
	return "col.f2.build";
}

static bool
visible(const ProgressRow *r, bool local)
{
	HeapTuple	tuple;
	bool		ok;

	if (r->db != MyDatabaseId || (local && r->session != GetSessionUserId()) ||
		(r->role != GetUserId() && (local || !sift_may_read_stats())))
		return false;
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(r->rel));
	if (!HeapTupleIsValid(tuple))
		return false;
	ok = ((Form_pg_class) GETSTRUCT(tuple))->relfilenode == r->file;
	ReleaseSysCache(tuple);
	return ok && sift_may_inspect_rel(r->rel) && sift_may_inspect(r->heap);
}

typedef struct Report
{
	ReturnSetInfo *rsi;
	ExplainState *es;
	MemoryContext scratch;
	bool		local;
	bool		truncated;
	int			attached;
	int			finished;
} Report;

typedef struct Fields
{
	Datum		v[50];
	bool		nulls[50];
} Fields;

static void
put(Fields *f, int i, Datum value)
{
	f->v[i] = value;
	f->nulls[i] = false;
}

static void
label(Fields *f, int i, const char *str)
{
	if (str)
		put(f, i, CStringGetTextDatum(str));
}

static void
quantity(Fields *f, int i, SiftBoundValue value)
{
	if (value.known)
		put(f, i, number(value.value));
}

static void
identity(Fields *f, TimestampTz epoch, const char *source)
{
	memset(f->nulls, true, sizeof(f->nulls));
	put(f, 0, Int32GetDatum(SIFT_BOUNDS_VERSION));
	label(f, 1, SIFT_BOUNDS_DIGEST);
	if (epoch)
		label(f, 2, psprintf("%s/" INT64_FORMAT, sift_dsm_code_id(), epoch));
	label(f, 3, source);
	put(f, 4, ObjectIdGetDatum(MyDatabaseId));
}

static void
context_fields(Fields *f, Report *out, const ProgressRow *r, const ProgressSample *s, int ordinal)
{
	const SiftPhase *p = r->phase == SIFT_PHASE_COUNT ? NULL : &sift_phases[r->phase];

	identity(f, r->handle.epoch, out->local ? "last" : "live");
	put(f, 5, ObjectIdGetDatum(r->rel));
	put(f, 6, ObjectIdGetDatum(r->heap));
	label(f, 7, operation(r));
	if (r->handle.generation)
		put(f, 8, Int64GetDatum(r->handle.generation));
	if (r->parent)
		put(f, 9, Int64GetDatum(r->parent));
	if (p)
		label(f, 10, p->variant);
	put(f, 11, Int32GetDatum(r->leader));
	put(f, 12, TimestampTzGetDatum(r->leader_start));
	if (ordinal >= 0)
	{
		put(f, 13, Int32GetDatum(ordinal));
		put(f, 14, Int32GetDatum(s->pid));
	}
	label(f, 15, ordinal < 0 ? "aggregate" : "participant");
	put(f, 16, Int32GetDatum(r->planned));
	if (r->launched >= 0)
		put(f, 17, Int32GetDatum(r->launched));
	put(f, 18, Int32GetDatum(out->attached));
	put(f, 19, Int32GetDatum(out->finished));
	label(f, 21, p ? p->id : r->label);
	put(f, 22, Int64GetDatum(r->phase_seq));
	if (r->pass)
		put(f, 23, Int64GetDatum(r->pass));
	if (!p && r->phase_seq && (r->job != SIFT_JOB_NONE || strcmp(r->label, "scan") == 0 || r->goal.known))
	{
		put(f, 36, number(s->done));
		if (ordinal <= 0)
			quantity(f, 37, r->goal);
		label(f, 38, strcmp(r->label, "scan") == 0 ? "rows" : "segments");
	}
	if (s->state == PROGRESS_WAITING)
	{
		const char *wait = s->wait_event ? pgstat_get_wait_event(s->wait_event) : "AdvisoryLock";

		label(f, 44, wait);
		if (!s->wait_event)
			label(f, 45, "advisory");
		if (wait && strcmp(wait, "SiftMaintenancePace") == 0)
			label(f, 43, "maintenance pace");
	}
	if (s->state == PROGRESS_SPILLING)
		label(f, 42, "build staging");
	put(f, 47, TimestampTzGetDatum(r->started));
	put(f, 48, TimestampTzGetDatum(s->updated));
	put(f, 49, Int64GetDatum(ordinal < 0 ? r->seq : s->seq));
}

static bool
has_remaining(const Reading *m)
{
	return m->resource && m->resource->kind == SIFT_BOUND_hard && m->bound.known && m->value.known;
}

static void
resource_fields(Fields *f, const Reading *m)
{
	const SiftResource *d = m->resource;

	label(f, 24, m->id);
	label(f, 25, m->unit);
	label(f, 26, d ? d->kind_name : "observed");
	label(f, 41, m->bound_state);
	quantity(f, m->gauge ? 31 : 34, m->value);
	quantity(f, 32, m->reserved);
	quantity(f, 33, m->peak);
	if (!d)
		return;
	label(f, 20, d->site);
	label(f, 27, sift_phases[d->phase].source);
	put(f, 28, limit_ids(d));
	quantity(f, 29, m->bound);
	label(f, 30, d->action);
	if (has_remaining(m))
		put(f, 35, DirectFunctionCall2(numeric_sub, f->v[29], m->reserved.known ? f->v[32] : number(m->value.value)));
}

static void explain_reading(ExplainState *es, const ProgressRow *r, Reading m);

static void
emit(Report *out, const ProgressRow *r, const ProgressSample *s, int ordinal, Reading m)
{
	Fields		f;
	MemoryContext old;
	ProgressLoss loss = out->truncated ? PROGRESS_TRUNCATED : s->loss;

	if (out->es)
	{
		explain_reading(out->es, r, m);
		return;
	}
	old = MemoryContextSwitchTo(out->scratch);
	context_fields(&f, out, r, s, ordinal);
	resource_fields(&f, &m);
	label(&f, 39, m.exceeded ? "exceeded" : states[s->state]);
	label(&f, 40, loss ? "incomplete" : m.state);
	label(&f, 46, loss ? losses[loss] : m.reason);
	tuplestore_putvalues(out->rsi->setResult, out->rsi->setDesc, f.v, f.nulls);
	MemoryContextSwitchTo(old);
	MemoryContextReset(out->scratch);
}

static Reading
observation(const char *id, const char *unit, uint64 value)
{
	return (Reading) {.id = id,.unit = unit,.value = sift_bound_value(value),.state = "measured",.bound_state = "observed_only"};
}

static const char *
format_reason_mask(uint16 mask, const char *const *names, int n, StringInfo buf)
{
	if (mask == 0)
		return "none";
	resetStringInfo(buf);
	for (int i = 0; i < n; i++)
	{
		if ((mask & (1U << i)) == 0)
			continue;
		if (buf->len > 0)
			appendStringInfoChar(buf, '+');
		appendStringInfoString(buf, names[i]);
	}
	return buf->len > 0 ? buf->data : "none";
}

static const char *const rebuild_reason_names[] = {
	"new_part", "dv", "unsettled_dv", "col_delta",
	"lookup", "lineage", "dict_or_meta", "full_part"
};

static const char *const defer_reason_names[] = {
	"budget", "lock_waiter", "cursor", "unsettled_carry"
};

static Reading
reason_observation(const char *id, uint16 mask, const char *reason)
{
	uint64		cnt = 0;

	for (uint16 m = mask; m != 0; m &= (uint16) (m - 1))
		cnt++;
	return (Reading) {.id = id, .unit = "count", .value = sift_bound_value(cnt),
		.state = "measured", .bound_state = "observed_only", .reason = reason};
}

static void
sample_rows(Report *out, const ProgressRow *r, const ProgressSample *s, int ordinal)
{
	sift_phase_visit(sift_resource_id(core_progress_read, sample_rows_visits, count));
	static const char *const names[] = {
#define X(name) #name,
		PROGRESS_BUFFERS(X)
		PROGRESS_WAL(X)
#undef X
		"range.requests", "pages.delivered", "cache.hits"
	};

	if (r->phase == SIFT_PHASE_COUNT)
	{
		bool		build = r->job == SIFT_JOB_NONE;
		bool		scan = (build || r->job == SIFT_JOB_ROLLUP) && strcmp(r->label, "scan") == 0;
		Reading		m = observation(scan ? "rows.done" : "segments.done", scan ? "rows" : "segments", s->done);

		m.bound_state = "undeclared";
		if (!r->phase_seq || (build && !scan && !r->goal.known))
		{
			m.id = "coverage";
			m.unit = "count";
			m.value = sift_bound_unknown();
			m.state = "unavailable";
		}
		emit(out, r, s, ordinal, m);
		if (scan && ordinal < 0 && r->job == SIFT_JOB_ROLLUP)
		{
			emit(out, r, s, ordinal, observation("rows.copied", "rows", r->copied));
			emit(out, r, s, ordinal, observation("rows.carried", "rows", r->carried));
			if (r->refresh_recorded)
			{
				StringInfoData rbuf;

				initStringInfo(&rbuf);
				emit(out, r, s, ordinal, observation("granules.candidate", "granules", r->candidate_granules));
				emit(out, r, s, ordinal, observation("granules.decoded", "granules", r->decoded_granules));
				emit(out, r, s, ordinal, observation("rows.candidate", "rows", r->goal.known ? r->goal.value : 0));
				emit(out, r, s, ordinal, observation("bytes.candidate", "bytes", r->candidate_bytes));
				emit(out, r, s, ordinal, observation("bytes.decoded", "bytes", r->decoded_bytes));
				emit(out, r, s, ordinal, observation("payload.bytes.written", "bytes", r->unique_written_bytes));
				emit(out, r, s, ordinal, reason_observation("refresh.rebuild", r->rebuild_reasons,
					format_reason_mask(r->rebuild_reasons, rebuild_reason_names, lengthof(rebuild_reason_names), &rbuf)));
				emit(out, r, s, ordinal, reason_observation("refresh.defer", r->defer_reasons,
					format_reason_mask(r->defer_reasons, defer_reason_names, lengthof(defer_reason_names), &rbuf)));
				pfree(rbuf.data);
			}
		}
		if (ordinal < 0 && r->job == SIFT_JOB_ROLLUP && r->inputs_recorded &&
			(strcmp(r->label, "checkpoint") == 0 || strcmp(r->label, "publish") == 0))
		{
			emit(out, r, s, ordinal, observation("inputs.published", "inputs", r->inputs_published));
			emit(out, r, s, ordinal, observation("inputs.remaining", "inputs", r->inputs_remaining));
		}
		emit(out, r, s, ordinal, observation("bytes.written", "bytes", s->bytes));
	}
	for (int i = 0; i < r->ncells; i++)
		emit(out, r, s, ordinal, declared(r, s, i));
	for (int i = 0; i < IO_COUNT; i++)
	{
		const char *unit = i == IO_wal_bytes ? "bytes" : i < IO_wal_records || i == IO_PAGES ? "pages" : "count";

		emit(out, r, s, ordinal, observation(names[i], unit, s->io[i]));
	}
	static const char *const bytes[] = {
		[IO_shared_blks_read] = "shared.read.bytes", [IO_shared_blks_written] = "shared.written.bytes",
		[IO_local_blks_read] = "local.read.bytes", [IO_local_blks_written] = "local.written.bytes",
		[IO_temp_blks_read] = "temp.read.bytes", [IO_temp_blks_written] = "temp.written.bytes"
	};

	for (int i = 0; i < lengthof(bytes); i++)
	{
		if (!bytes[i])
			continue;
		Reading		m = observation(bytes[i], "bytes", 0);

		m.value = sift_bound_mul(sift_bound_value(s->io[i]), sift_bound_value(BLCKSZ));
		if (!m.value.known)
			m.state = "incomplete";
		emit(out, r, s, ordinal, m);
	}
}

static void
merge_counter(ProgressSample *sum, uint64 *v, uint64 add)
{
	if (PG_UINT64_MAX - *v < add)
		sum->loss = PROGRESS_OVERFLOW;
	else
		*v += add;
}

ProgressSample
sift_progress_sum(const ProgressRow *r)
{
	sift_phase_visit(sift_resource_id(core_progress_read, progress_sum_visits, count));
	ProgressSample sum = r->participants[0];

	for (int i = 1; i < PROGRESS_PARTICIPANTS; i++)
	{
		const ProgressSample *s = &r->participants[i];

		if (!s->pid)
			continue;
		merge_counter(&sum, &sum.bytes, s->bytes);
		merge_counter(&sum, &sum.mem_bytes, s->mem_bytes);
		merge_counter(&sum, &sum.mem_budget, s->mem_budget);
		merge_counter(&sum, &sum.spills, s->spills);
		sum.updated = Max(sum.updated, s->updated);
		merge_counter(&sum, &sum.done, s->done);
		for (int j = 0; j < IO_COUNT; j++)
			merge_counter(&sum, &sum.io[j], s->io[j]);
		if (s->loss)
			sum.loss = s->loss;
	}
	return sum;
}

static void
report_row(const ProgressRow *r, void *arg)
{
	sift_phase_visit(sift_resource_id(core_progress_read, report_row_visits, count));
	Report	   *out = arg;
	ProgressSample sum = sift_progress_sum(r);

	if (!visible(r, out->local))
		return;
	out->attached = out->finished = 0;
	for (int i = 1; i < PROGRESS_PARTICIPANTS; i++)
	{
		const ProgressSample *s = &r->participants[i];

		if (!s->pid)
			continue;
		out->attached++;
		out->finished += s->state == PROGRESS_COMPLETE;
	}
	if (!sum.loss && r->launched != out->finished)
		sum.loss = out->local ? PROGRESS_MISSING : PROGRESS_PARTIAL;
	sample_rows(out, r, &sum, -1);
	for (int i = 0; i < PROGRESS_PARTICIPANTS; i++)
		if (r->participants[i].pid)
			sample_rows(out, r, &r->participants[i], i);
}

static void
registry(Report *out, TimestampTz epoch, uint64 loss)
{
	Fields		f;

	identity(&f, epoch, "registry");
	label(&f, 24, "lost.checkpoints");
	label(&f, 25, "count");
	label(&f, 39, !epoch ? "unavailable" : loss ? "saturated" : "available");
	label(&f, 40, !epoch ? "unavailable" : loss ? "incomplete" : "measured");
	if (epoch)
		put(&f, 34, number(loss));
	tuplestore_putvalues(out->rsi->setResult, out->rsi->setDesc, f.v, f.nulls);
}

Datum
sift_resource_usage(PG_FUNCTION_ARGS)
{
	sift_phase_visit(sift_resource_id(core_progress_read, resource_usage_visits, count));
	Report		out = {.rsi = (ReturnSetInfo *) fcinfo->resultinfo};
	const ProgressHistory *history = sift_progress_last();
	uint64		loss = 0;
	TimestampTz epoch = 0;

	InitMaterializedSRF(fcinfo, 0);
	out.scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift resource row");
	sift_progress_visit(report_row, &out, &loss, &epoch);
	if (!epoch || sift_may_read_stats())
		registry(&out, epoch, loss);
	if (history)
	{
		out.local = true;
		out.truncated = history->truncated;
		for (int i = 0; i < history->count; i++)
			report_row(&history->rows[i], &out);
	}
	MemoryContextDelete(out.scratch);
	PG_RETURN_NULL();
}

static void
explain_number(ExplainState *es, const char *name, SiftBoundValue v)
{
	if (v.known)
		ExplainPropertyUInteger(name, NULL, v.value, es);
}

static void
explain_reading(ExplainState *es, const ProgressRow *r, Reading m)
{
	const ProgressSample *s = &r->participants[0];
	const SiftPhase *phase = &sift_phases[r->phase];

	ExplainOpenGroup("Resource", NULL, true, es);
	if (m.resource)
	{
		sift_explain_resource(es, m.resource - sift_resources);
		ExplainPropertyText("Action", m.resource->action, es);
		ExplainPropertyText("Owner ID", m.resource->site, es);
		ExplainPropertyText("Bound Source", phase->source, es);
	}
	else
	{
		ExplainPropertyInteger("Schema Version", NULL, SIFT_BOUNDS_VERSION, es);
		ExplainPropertyText("Schema Digest", SIFT_BOUNDS_DIGEST, es);
		ExplainPropertyText("Operation ID", phase->operation, es);
		ExplainPropertyText("Phase ID", phase->id, es);
		ExplainPropertyText("Resource ID", m.id, es);
		ExplainPropertyText("Unit", m.unit, es);
		ExplainPropertyText("Kind", "observed", es);
	}
	ExplainPropertyText("Path ID", phase->variant, es);
	if (r->handle.generation)
		ExplainPropertyUInteger("Generation", NULL, r->handle.generation, es);
	ExplainPropertyUInteger("Update Sequence", NULL, r->seq, es);
	ExplainPropertyUInteger("Phase Sequence", NULL, r->phase_seq, es);
	if (r->pass)
		ExplainPropertyUInteger("Pass", NULL, r->pass, es);
	ExplainPropertyText("Scope", "aggregate", es);
	ExplainPropertyText("Status", m.exceeded ? "exceeded" : states[s->state], es);
	ExplainPropertyText("Measurement State", s->loss ? "incomplete" : m.state, es);
	ExplainPropertyText("Bound State", m.bound_state, es);
	explain_number(es, "Effective Bound", m.bound);
	explain_number(es, m.gauge ? "Current Value" : "Total", m.value);
	explain_number(es, "Concurrent Peak", m.peak);
	explain_number(es, "Reserved", m.reserved);
	if (has_remaining(&m))
	{
		uint64		used = m.reserved.known ? m.reserved.value : m.value.value;

		if (used <= m.bound.value)
			ExplainPropertyUInteger("Remaining", NULL, m.bound.value - used, es);
		else if (used - m.bound.value <= PG_INT64_MAX)
			ExplainPropertyInteger("Remaining", NULL, -(int64) (used - m.bound.value), es);
		else
			ExplainPropertyText("Remaining", psprintf("-" UINT64_FORMAT, used - m.bound.value), es);
	}
	if (s->loss)
		ExplainPropertyText("Reason", losses[s->loss], es);
	ExplainCloseGroup("Resource", NULL, true, es);
}

void
sift_progress_explain(ExplainState *es, SiftPhaseId phase, const ProgressRow *row)
{
	sift_phase_visit(sift_resource_id(core_progress_read, progress_explain_visits, count));
	if (es->format == EXPLAIN_FORMAT_TEXT)
		return;
	ExplainOpenGroup("Sift Resources", "Sift Resources", false, es);
	if (row)
	{
		Report		out = {.es = es};

		sample_rows(&out, row, &row->participants[0], -1);
	}
	else
		for (int i = 0; i < SIFT_RESOURCE_COUNT; i++)
		{
			if (sift_resources[i].phase != phase)
				continue;
			ExplainOpenGroup("Resource", NULL, true, es);
			sift_explain_resource(es, i);
			ExplainCloseGroup("Resource", NULL, true, es);
		}
	ExplainCloseGroup("Sift Resources", "Sift Resources", false, es);
}

void
sift_progress_legacy(const ProgressRow *r, void *arg)
{
	ReturnSetInfo *rsi = arg;
	ProgressSample sum;
	Datum		v[17] = {0};
	bool		nulls[17] = {false};
	StringInfoData rbuf = {0};
	StringInfoData dbuf = {0};

	if ((r->job == SIFT_JOB_NONE && r->phase != SIFT_PHASE_COUNT) || !sift_may_inspect_rel(r->rel))
		return;
	sum = sift_progress_sum(r);
	v[0] = Int32GetDatum(r->leader);
	v[1] = ObjectIdGetDatum(r->rel);
	v[2] = CStringGetTextDatum(r->job != SIFT_JOB_NONE ? sift_job_name(r->job) : "build");
	nulls[3] = !r->label[0];
	v[3] = CStringGetTextDatum(r->label);
	v[4] = Int64GetDatum(sum.done);
	v[5] = Int64GetDatum(r->goal.value);
	v[6] = Int64GetDatum(sum.bytes + r->prior_bytes);
	v[7] = TimestampTzGetDatum(r->started);
	nulls[8] = sum.mem_budget == 0 && sum.mem_bytes == 0;
	v[8] = Int64GetDatum((int64) sum.mem_bytes);
	nulls[9] = sum.mem_budget == 0;
	v[9] = Int64GetDatum((int64) sum.mem_budget);
	v[10] = Int64GetDatum(r->prior_spills + sum.spills);
	v[11] = Int64GetDatum((r->prior_temp + sum.io[IO_temp_blks_written]) * BLCKSZ);
	nulls[12] = !r->subphase[0];
	if (!nulls[12])
		v[12] = CStringGetTextDatum(r->subphase);
	v[13] = Int64GetDatum((int64) r->copied);
	v[14] = Int64GetDatum((int64) r->carried);
	nulls[15] = !r->refresh_recorded && r->rebuild_reasons == 0;
	if (!nulls[15])
	{
		initStringInfo(&rbuf);
		v[15] = CStringGetTextDatum(format_reason_mask(r->rebuild_reasons, rebuild_reason_names,
													   lengthof(rebuild_reason_names), &rbuf));
	}
	nulls[16] = !r->refresh_recorded && r->defer_reasons == 0;
	if (!nulls[16])
	{
		initStringInfo(&dbuf);
		v[16] = CStringGetTextDatum(format_reason_mask(r->defer_reasons, defer_reason_names,
													   lengthof(defer_reason_names), &dbuf));
	}
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	if (rbuf.data != NULL)
		pfree(rbuf.data);
	if (dbuf.data != NULL)
		pfree(dbuf.data);
}

void
sift_progress_notice(const ProgressRow *r, const char *name, TimestampTz since, const char *next)
{
	const bool	build = r->job == SIFT_JOB_NONE;
	const char *job = build ? "build" : sift_job_name(r->job);
	char		elapsed[SIFT_UX_QUANTITY], amount[SIFT_UX_QUANTITY], line[SIFT_UX_LINE];
	ProgressSample sum;
	TimestampTz now;

	if (!sift_progress_notices || !message_level_is_interesting(NOTICE))
		return;
	if (!r->phase_seq)
	{
		ereport(NOTICE, (errmsg("sift: %s %s: starting %s", name, job, next)));
		return;
	}
	now = GetCurrentTimestamp();
	sum = sift_progress_sum(r);
	snprintf(line, sizeof(line), "%s done (", r->label);
	if (r->inputs_recorded && (strcmp(r->label, "checkpoint") == 0 || strcmp(r->label, "publish") == 0))
	{
		char		total_buf[SIFT_UX_QUANTITY], rem_buf[SIFT_UX_QUANTITY];

		snprintf(line + strlen(line), sizeof(line) - strlen(line), "%s/%s inputs, %s remaining, ",
				 sift_fmt_count(amount, sizeof(amount), r->inputs_published),
				 sift_fmt_count(total_buf, sizeof(total_buf), r->inputs_published + r->inputs_remaining),
				 sift_fmt_count(rem_buf, sizeof(rem_buf), r->inputs_remaining));
	}
	else if (sum.done || strcmp(r->label, "scan") == 0)
		snprintf(line + strlen(line), sizeof(line) - strlen(line), "%s %s, ",
				 sift_fmt_count(amount, sizeof(amount), sum.done), strcmp(r->label, "scan") == 0 ? "rows" : sum.done == 1 ? "unit" : "units");
	if (strcmp(r->label, "scan") == 0 && r->copied)
		snprintf(line + strlen(line), sizeof(line) - strlen(line), "%s copied, ",
				 sift_fmt_count(amount, sizeof(amount), r->copied));
	if (strcmp(r->label, "scan") == 0 && r->carried)
		snprintf(line + strlen(line), sizeof(line) - strlen(line), "%s carried, ",
				 sift_fmt_count(amount, sizeof(amount), r->carried));
	if (sum.spills)
		snprintf(line + strlen(line), sizeof(line) - strlen(line), UINT64_FORMAT " spills, ", sum.spills);
	if (sum.io[IO_temp_blks_written])
		snprintf(line + strlen(line), sizeof(line) - strlen(line), "%s temp, ",
				 sift_fmt_bytes(amount, sizeof(amount), sum.io[IO_temp_blks_written] * BLCKSZ));
	if (sum.bytes)
		snprintf(line + strlen(line), sizeof(line) - strlen(line), "%s written, ",
				 sift_fmt_bytes(amount, sizeof(amount), sum.bytes));
	strlcat(line, sift_fmt_duration(elapsed, sizeof(elapsed), now - since), sizeof(line));
	if (next)
		ereport(NOTICE, (errmsg("sift: %s %s: %s); starting %s", name, job, line, next)));
	else
		ereport(NOTICE, (errmsg("sift: %s %s: %s); %s (%s written, %s total)", name, job, line,
								r->step_more ? "more" : "finished",
								sift_fmt_bytes(amount, sizeof(amount), sum.bytes + r->prior_bytes),
								sift_fmt_duration(elapsed, sizeof(elapsed), now - r->started))));
}

PG_FUNCTION_INFO_V1(sift_progress_rows);

Datum
sift_progress_rows(PG_FUNCTION_ARGS)
{
	sift_phase_visit(sift_resource_id(core_progress_read, progress_rows_visits, count));
	InitMaterializedSRF(fcinfo, 0);
	sift_progress_visit(sift_progress_legacy, fcinfo->resultinfo, NULL, NULL);
	PG_RETURN_NULL();
}

#ifdef SIFT_TESTING
#include "access/relation.h"
#include "core/catname.h"

PG_FUNCTION_INFO_V1(sift_test_progress_frames);

Datum
sift_test_progress_frames(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	SiftPhaseInputs in = sift_phase_inputs();
	SiftResourceId id = sift_resource_id(agg_group_hash_admit, grant_bytes, bytes);
	SiftProgressHandle stale, cur;
	bool		idle, rejected;
	int			ordinal;
	uint64		before, seq;
	int			count = PG_GETARG_INT32(1);

	in.budget = sift_bound_value(8192);
	in.shared = in.active = in.leader = sift_bound_value(0);
	in.consumers = sift_bound_value(1);
	if (count < 0 || count > PROGRESS_HISTORY + 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid progress frame count")));
	sift_progress_test_state(&idle, NULL, NULL, NULL);
	if (sift_test_progress_off || !idle)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("progress reporting must be enabled and idle"),
						errhint("Turn off sift.test_progress_off and finish any active operation.")));
	sift_progress_build(rel, rel, "scan");
	sift_progress_test_state(NULL, &stale, NULL, NULL);
	sift_progress_build_end();
	sift_progress_build(rel, rel, "scan");
	sift_progress_attach(stale, 1);
	sift_progress_test_state(NULL, &cur, &ordinal, NULL);
	rejected = ordinal == 0 && cur.slot == stale.slot && cur.generation != stale.generation;
	sift_progress_detach();
	sift_progress_build_rows(7);
	sift_progress_test_state(NULL, NULL, NULL, &before);

	for (int page = 0; page < 63; page++) sift_progress_page();
	sift_progress_test_state(NULL, NULL, NULL, &seq);
	rejected &= seq == before;
	sift_progress_page();
	sift_progress_test_state(NULL, NULL, NULL, &seq);
	rejected &= seq == before + 1;
	sift_progress_inputs(SIFT_PHASE_COUNT, 4095);
	sift_progress_test_state(NULL, NULL, NULL, &seq);
	rejected &= seq == before + 1;
	sift_progress_inputs(SIFT_PHASE_COUNT, 1);
	sift_progress_test_state(NULL, NULL, NULL, &seq);
	rejected &= seq == before + 2;
	for (int i = 0; i < count; i++) {
		sift_progress_enter(rel, SIFT_PHASE_agg_group_hash_admit, &in);
		sift_progress_reservation(id, 8000, i ? 8193 : 8192);
		sift_progress_reservation(id, 0, 0);
		sift_progress_end(true);
	}
	sift_progress_build_rows(9);
	sift_progress_build_end();
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(rejected);
}
#endif
