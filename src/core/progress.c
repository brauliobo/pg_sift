#include "postgres.h"
#include "core/bounds.h"

#include "executor/instrument.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/spin.h"
#include "utils/builtins.h"
#include "utils/timestamp.h"

#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/dispatch.h"
#include "core/inspect.h"
#include "core/limits.h"
#include "core/meta_peek.h"
#include "core/progress_internal.h"
#include "core/xlog.h"
#include "core/sql/inspect_ops.h"
#include "core/visibility/visibility.h"

#define PROGRESS_NAME "sift_progress_3"
#define PROGRESS_SLOTS 256
#define PROGRESS_DEPTH 8
#define PROGRESS_ATTEMPTS 3
#define PROGRESS_TOTAL 528384
#define PROGRESS_SUMMARY 65536
#define PROGRESS_PAGES 64

typedef union ProgressSlot
{
	struct
	{
		slock_t		lock;
		pg_atomic_uint64 version;
		ProgressRow row;
	} data;
	char		bytes[2048];
} ProgressSlot;

typedef union ProgressHeader
{
	struct
	{
		TimestampTz epoch;
		slock_t		lock;
		uint64		generation;
		pg_atomic_uint64 loss;
	} data;
	char		bytes[4096];
} ProgressHeader;

typedef struct Progress
{
	ProgressHeader header;
	ProgressSlot slots[PROGRESS_SLOTS];
} Progress;

StaticAssertDecl(sizeof(ProgressSlot) == 2048, "progress slot exceeds 2 KiB");
StaticAssertDecl(sizeof(Progress) == PROGRESS_TOTAL, "progress segment exceeds its reservation");
StaticAssertDecl(sizeof(ProgressHistory) <= PROGRESS_SUMMARY, "last operation exceeds 64 KiB");

typedef struct Frame
{
	SubTransactionId sub;
	ProgressSlot *slot;
	ProgressRow row;
	ProgressSample *sample;
	BufferUsage buffers;
	WalUsage	wal;
	uint32		pending;
	uint32		units;
	int			ordinal;
	int			history_start;
	TimestampTz since;
	NameData	name;
	uint64		xlog_pages;
	ProgressSample published;
} Frame;

bool		sift_progress_notices = true;
static Progress *shared;
static Frame frames[PROGRESS_DEPTH];
static Frame *active;
static int	depth;
static int	omitted;
static SubTransactionId overflow_sub;
static ProgressHistory last;

#ifdef SIFT_TESTING
int			sift_test_progress_gate = 0;
bool		sift_test_progress_off = false;
#endif

static void
progress_init(SIFT_DSM_INIT_ARGS)
{
	Progress   *p = ptr;

	memset(p, 0, sizeof(*p));
	p->header.data.epoch = GetCurrentTimestamp();
	SpinLockInit(&p->header.data.lock);
	pg_atomic_init_u64(&p->header.data.loss, 0);
	for (int i = 0; i < PROGRESS_SLOTS; i++)
	{
		SpinLockInit(&p->slots[i].data.lock);
		pg_atomic_init_u64(&p->slots[i].data.version, 0);
	}
}

static Progress *
table(void)
{
	if (!shared)
		/* MEM[MEM-SHM-10]: fixed progress header and operation slots */
		shared = sift_dsm_try(PROGRESS_NAME, sizeof(Progress), progress_init);
	return shared;
}

static bool
same_operation(const ProgressRow *r, SiftProgressHandle key)
{
	return r->handle.generation == key.generation && r->handle.epoch == key.epoch;
}

static void
write_begin(ProgressSlot *s)
{
	pg_atomic_fetch_add_u64(&s->data.version, 1);
	pg_write_barrier();
}

static void
write_end(ProgressSlot *s)
{
	pg_write_barrier();
	pg_atomic_fetch_add_u64(&s->data.version, 1);
}

static void
claim(Frame *f)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, claim_visits, count));
	Progress   *p = table();
	int			n = (int) sift_limit(progress_slots, PROGRESS_SLOTS);
	ProgressRow *r = &f->row;

	r->handle.slot = -1;
	if (!p)
	{
		f->sample->loss = PROGRESS_UNAVAILABLE;
		return;
	}
	r->handle.epoch = p->header.data.epoch;
	SpinLockAcquire(&p->header.data.lock);
	if (p->header.data.generation < PG_INT64_MAX)
		r->handle.generation = ++p->header.data.generation;
	SpinLockRelease(&p->header.data.lock);
	if (!r->handle.generation)
	{
		f->sample->loss = PROGRESS_OVERFLOW;
		return;
	}
	for (int k = 0; k < n; k++)
	{
		int			i = (MyProcPid + k) % n;
		ProgressSlot *s = &p->slots[i];

		SpinLockAcquire(&s->data.lock);
		if (!s->data.row.handle.generation)
		{
			r->handle.slot = i;
			f->slot = s;
			write_begin(s);
			s->data.row = *r;
			write_end(s);
		}
		SpinLockRelease(&s->data.lock);
		if (f->slot)
			return;
	}
	pg_atomic_fetch_add_u64(&p->header.data.loss, 1);
	f->sample->loss = PROGRESS_SATURATED;
}

static bool
snapshot(Progress *p, ProgressSlot *s, ProgressRow *row)
{
	sift_phase_visit(sift_resource_id(core_progress_read, snapshot_visits, count));
	for (int attempt = 0; attempt < PROGRESS_ATTEMPTS; attempt++)
	{
		uint64		version = pg_atomic_read_u64(&s->data.version);

		if (version & 1)
			continue;
		pg_read_barrier();
		bool		occupied = s->data.row.handle.generation != 0;

		if (occupied)
			*row = s->data.row;
		pg_read_barrier();
		if (version == pg_atomic_read_u64(&s->data.version))
			return occupied && row->handle.epoch == p->header.data.epoch;
	}
	pg_atomic_fetch_add_u64(&p->header.data.loss, 1);
	return false;
}

void
sift_progress_visit(void (*visit) (const ProgressRow *, void *), void *arg, uint64 *loss, TimestampTz *epoch)
{
	sift_phase_visit(sift_resource_id(core_progress_read, progress_visit_visits, count));
	Size		size;
	Progress   *p = epoch ? table() : sift_dsm_find(PROGRESS_NAME, &size);
	ProgressRow row;

	if (!p || (!epoch && size != sizeof(*p)))
		return;
	for (int i = 0; i < PROGRESS_SLOTS; i++)
		if (snapshot(p, &p->slots[i], &row) && row.db == MyDatabaseId)
			visit(&row, arg);
	if (epoch)
	{
		*epoch = p->header.data.epoch;
		*loss = pg_atomic_read_u64(&p->header.data.loss);
	}
}

typedef enum ProgressPublication
{
	CHECKPOINT_ONLY,
	FREEZE_PHASE,
	RETIRE_OPERATION
} ProgressPublication;

static void
publish(Frame *f, ProgressPublication mode)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, publish_visits, count));
	ProgressSlot *s = f->slot;
	ProgressRow *r;
	uint64		phase_io[IO_COUNT];

	f->sample->updated = GetCurrentTimestamp();
	f->sample->seq++;
	f->pending = f->units = 0;
	if (!s)
	{
		f->row.seq++;
		return;
	}
	if (f->ordinal)
		for (int i = 0; i < IO_COUNT; i++)
			phase_io[i] = f->sample->io[i] - f->published.io[i];
	r = &s->data.row;
	SpinLockAcquire(&s->data.lock);
	if (f->ordinal && r->phase_seq != f->row.phase_seq && same_operation(r, f->row.handle))
	{
		f->row.phase_seq = r->phase_seq;
		memcpy(f->row.label, r->label, sizeof(r->label));
		f->sample->done -= f->published.done;
		f->sample->bytes -= f->published.bytes;
		memcpy(f->sample->io, phase_io, sizeof(phase_io));
		f->sample->spills = 0;
	}
	if (same_operation(r, f->row.handle) &&
		r->participants[f->ordinal].seq < f->sample->seq)
	{
		write_begin(s);
		if (!f->ordinal)
		{
			f->row.seq = r->seq + 1;
			if (r->phase_seq != f->row.phase_seq)
				memset(r->participants, 0, sizeof(r->participants));
			memcpy(r, &f->row, offsetof(ProgressRow, participants));
		}
		else
		{
			f->published = *f->sample;
			r->seq++;
		}
		r->participants[f->ordinal] = *f->sample;
		if (mode != CHECKPOINT_ONLY)
			f->row = *r;
		if (mode == RETIRE_OPERATION)
			r->handle.generation = 0;
		write_end(s);
	}
	SpinLockRelease(&s->data.lock);
}

static void
add_usage(uint64 *value, uint64 delta)
{
	if (delta > PG_UINT64_MAX - *value)
		active->sample->loss = PROGRESS_OVERFLOW;
	else
		*value += delta;
}

void
sift_progress_resume(void)
{
	if (active)
	{
		active->xlog_pages = sift_xlog_pages_written;
		active->buffers = pgBufferUsage;
		active->wal = pgWalUsage;
	}
}

void
sift_progress_pause(void)
{
	if (!active)
		return;
	if (sift_progress_in_build())
		add_usage(&active->sample->bytes, (sift_xlog_pages_written - active->xlog_pages) * BLCKSZ);
#define X(name) add_usage(&active->sample->io[IO_##name], (uint64) pgBufferUsage.name - active->buffers.name);
	PROGRESS_BUFFERS(X)
#undef X
#define X(name) add_usage(&active->sample->io[IO_##name], (uint64) pgWalUsage.name - active->wal.name);
	PROGRESS_WAL(X)
#undef X
}

void
sift_progress_checkpoint(void)
{
	if (!active)
		return;
	sift_progress_pause();
	publish(active, CHECKPOINT_ONLY);
	sift_progress_resume();
}

void
sift_progress_inputs(SiftPhaseId phase, uint32 units)
{
	if (!active || active->row.phase != phase)
		return;
	active->units += units;
	if (active->units >= SIFT_PROGRESS_UNITS)
		sift_progress_checkpoint();
}

void
sift_progress_pass(SiftPhaseId phase)
{
	if (active && active->row.phase == phase)
	{
		add_usage(&active->row.pass, 1);
		if (active->row.pass % SIFT_PROGRESS_UNITS == 0)
			sift_progress_checkpoint();
	}
}

void
sift_progress_page(void)
{
	if (!active)
		return;
	add_usage(&active->sample->io[IO_PAGES], 1);
	if (++active->pending >= PROGRESS_PAGES)
		sift_progress_checkpoint();
}

void
sift_progress_requests(uint64 count)
{
	if (active)
		add_usage(&active->sample->io[IO_REQUESTS], count);
}

static void
remember(Frame *f)
{
	if (last.count < PROGRESS_HISTORY)
		last.rows[last.count++] = f->row;
	else
	{
		last.truncated = true;
		if (depth == 1)
			last.rows[PROGRESS_HISTORY - 1] = f->row;
	}
}

static void
release(bool success)
{
	Frame	   *f = active;

	if (omitted)
	{
		if (--omitted == 0)
		{
			active = &frames[depth - 1];
			sift_progress_resume();
		}
		return;
	}
	if (!f)
		return;
	sift_progress_pause();
	f->sample->state = success ? PROGRESS_COMPLETE : PROGRESS_FAILED;
	publish(f, f->ordinal ? CHECKPOINT_ONLY : RETIRE_OPERATION);
	if (success && !f->ordinal && f->row.label[0] && f->row.phase == SIFT_PHASE_COUNT)
		sift_progress_notice(&f->row, NameStr(f->name), f->since, NULL);
	if (!success)
		last.count = f->history_start;
	else if (!f->ordinal)
		remember(f);
	active = --depth ? &frames[depth - 1] : NULL;
	sift_progress_resume();
}

static void
progress_exit(int code, Datum arg)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, progress_exit_visits, count));
	while (depth)
		release(false);
}

static void
progress_xact(XactEvent event, void *arg)
{
	if (!sift_xact_is_end(event))
		return;
	progress_exit(0, 0);
	if (last.sub && event == XACT_EVENT_ABORT)
		last.count = 0;
	last.sub = InvalidSubTransactionId;
}

static void
progress_subxact(SubXactEvent event, SubTransactionId sub, SubTransactionId parent, void *arg)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, progress_subxact_visits, count));
	if (event == SUBXACT_EVENT_ABORT_SUB)
	{
		if (omitted && overflow_sub == sub)
		{
			omitted = 0;
			active = &frames[depth - 1];
			sift_progress_resume();
		}
		while (depth && frames[depth - 1].sub == sub)
			release(false);
		if (last.sub == sub)
			last.count = 0;
	}
	else if (event == SUBXACT_EVENT_COMMIT_SUB)
	{
		if (omitted && overflow_sub == sub)
			overflow_sub = parent;
		for (int i = depth - 1; i >= 0 && frames[i].sub == sub; i--)
			frames[i].sub = parent;
		if (last.sub == sub)
			last.sub = parent;
	}
}

static Frame *
push(int ordinal)
{
	static bool hooked;
	Frame	   *f;

	if (!hooked)
	{
		sift_shm_register_before_exit(progress_exit, (Datum) 0);
		sift_xact_callback(progress_xact, NULL);
		sift_subxact_callback(progress_subxact, NULL);
		hooked = true;
	}
	sift_xact_touch();
	sift_progress_checkpoint();
	if (depth == PROGRESS_DEPTH)
	{
		if (!omitted)
			overflow_sub = GetCurrentSubTransactionId();
		omitted++;
		last.truncated = true;
		active = NULL;
		return NULL;
	}
	f = &frames[depth++];
	memset(f, 0, sizeof(*f));
	f->sub = GetCurrentSubTransactionId();
	if (!active)
	{
		last.count = 0;
		last.truncated = false;
		last.sub = f->sub;
	}
	else
		f->row.parent = active->row.handle.generation;
	f->history_start = last.count;
	f->ordinal = ordinal;
	active = f;
	sift_progress_resume();
	return f;
}

static Frame *
start(Relation rel, SiftJob job, SiftPhaseId phase)
{
	Frame	   *f;
	ProgressRow *r;

#ifdef SIFT_TESTING
	if (!depth && sift_test_progress_off)
		return NULL;
#endif
	f = push(0);
	if (!f)
		return NULL;
	r = &f->row;
	r->db = MyDatabaseId;
	r->role = GetUserId();
	r->session = GetSessionUserId();
	r->rel = RelationGetRelid(rel);
	r->heap = rel->rd_index ? rel->rd_index->indrelid : r->rel;
	r->file = rel->rd_locator.relNumber;
	r->leader = MyProcPid;
	r->proc = MyProcNumber;
	r->leader_start = MyStartTimestamp;
	f->since = r->started = GetCurrentTimestamp();
	f->name = rel->rd_rel->relname;
	r->job = job;
	r->phase = phase;
	f->sample = &r->participants[0];
	f->sample->pid = MyProcPid;
	f->sample->updated = r->started;
	claim(f);
	sift_progress_resume();
	return f;
}

const ProgressHistory *
sift_progress_last(void)
{
	return depth == 0 ? &last : NULL;
}

bool
sift_progress_begin(Relation index, SiftJob job)
{
	start(index, job, SIFT_PHASE_COUNT);
	return true;
}

void
sift_progress_wait(uint32 event)
{
	if (!active)
		return;
	active->sample->state = event ? PROGRESS_WAITING : PROGRESS_RUNNING;
	active->sample->wait_event = event;
	sift_progress_checkpoint();
}

void
sift_progress_spill(bool spilling)
{
	if (!active)
		return;
	active->sample->state = spilling ? PROGRESS_SPILLING : PROGRESS_RUNNING;
	sift_progress_checkpoint();
}

#ifdef SIFT_TESTING
static void
wait_at_gate(int key)
{
	active->sample->state = PROGRESS_WAITING;
	sift_progress_checkpoint();
	sift_test_wait(key);
	active->sample->state = PROGRESS_RUNNING;
	sift_progress_checkpoint();
}
#endif

static void
transition(Frame *f, const char *phase, SiftBoundValue goal)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, transition_visits, count));
	ProgressRow *r = &f->row;

	if (r->phase_seq)
	{
		sift_progress_pause();
		publish(f, FREEZE_PHASE);
		f->sample->state = PROGRESS_COMPLETE;
		remember(f);
	}
	sift_progress_notice(r, NameStr(f->name), f->since, phase);
	if (r->phase_seq)
	{
		ProgressSample sum = sift_progress_sum(r);
		bool		workers_active = false;

		for (int i = 1; i < PROGRESS_PARTICIPANTS; i++)
			workers_active |= r->participants[i].pid && r->participants[i].state != PROGRESS_COMPLETE;

		r->prior_bytes += sum.bytes;
		r->prior_temp += sum.io[IO_temp_blks_written];
		r->prior_spills += sum.spills;
		memset(&r->participants[1], 0, sizeof(r->participants) - sizeof(*f->sample));
		memset(f->sample->io, 0, sizeof(f->sample->io));
		f->sample->done = f->sample->bytes = f->sample->spills = f->sample->mem_bytes = f->sample->mem_budget = 0;
		r->copied = r->carried = 0;
		if (!workers_active)
			r->planned = r->launched = 0;
	}
	f->since = GetCurrentTimestamp();
	f->sample->state = PROGRESS_RUNNING;
	r->goal = goal;
	r->phase_seq++;
	strlcpy(r->label, phase, sizeof(r->label));
	publish(f, CHECKPOINT_ONLY);
	sift_progress_resume();
}

void
sift_progress_phase(Relation index, const char *phase)
{
	const SiftInspectOps *ops;

	if (!active || active->row.job == SIFT_JOB_NONE)
		return;
	ops = sift_meta_inspect_ops(sift_meta_peek_format(index), false);
	transition(active, phase, ops ? sift_bound_value(ops->progress_total(index, strcmp(phase, "promote") == 0)) : sift_bound_unknown());
#ifdef SIFT_TESTING
	if (sift_test_progress_gate == active->row.phase_seq && MyBackendType == B_BG_WORKER)
		wait_at_gate(12);
#endif
}

void
sift_progress_phase_total(Relation index, const char *phase, uint64 total)
{
	(void) index;
	if (!active || active->row.job == SIFT_JOB_NONE)
		return;
	transition(active, phase, total ? sift_bound_value(total) : sift_bound_unknown());
#ifdef SIFT_TESTING
	if (sift_test_progress_gate == active->row.phase_seq && MyBackendType == B_BG_WORKER)
		wait_at_gate(12);
#endif
}

void
sift_progress_step(int64 done, uint64 bytes)
{
	if (!active || active->row.job == SIFT_JOB_NONE)
		return;
	add_usage(&active->sample->done, done);
	add_usage(&active->sample->bytes, bytes);
	sift_progress_checkpoint();
}

void
sift_progress_end_more(bool began, bool more)
{
	SIFT_TEST_MUTANT(1, return);
	if (!began) return;
	if (active && !active->ordinal) active->row.step_more = more;
	release(true);
}

void sift_progress_end(bool began) { sift_progress_end_more(began, false); }

bool
sift_progress_in_build(void)
{
	return active && active->row.phase == SIFT_PHASE_COUNT &&
		(active->row.job == SIFT_JOB_NONE || active->row.job == SIFT_JOB_ROLLUP);
}

static void
build_gate(int key)
{
#ifdef SIFT_TESTING
	if (active && sift_test_progress_gate == 10)
		wait_at_gate(key);
#endif
}

void
sift_progress_build(Relation rel, Relation index, const char *phase)
{
	Frame	   *f = start(rel, SIFT_JOB_NONE, SIFT_PHASE_COUNT);

	if (!f)
		return;
	f->name = index->rd_rel->relname;
	f->row.am = index->rd_rel->relam;
	sift_progress_build_phase(phase, 0);
}

void sift_progress_build_inputs(uint64 published, uint64 remaining)
{
	if (!sift_progress_in_build() || active->ordinal) return;
	active->row.inputs_published = published; active->row.inputs_remaining = remaining; active->row.inputs_recorded = true;
	sift_progress_checkpoint();
}

void
sift_progress_build_rows(uint32 rows)
{
	if (!sift_progress_in_build() || strcmp(active->row.label, "scan") != 0 || !rows)
		return;
	add_usage(&active->sample->done, rows);
	sift_progress_checkpoint();
	if (active->sample->done == rows)
		build_gate(31);
}

void
sift_progress_build_reused(uint64 copied, uint64 carried)
{
	if (!sift_progress_in_build() || active->ordinal || strcmp(active->row.label, "scan") != 0 || (!copied && !carried))
		return;
	add_usage(&active->row.copied, copied);
	add_usage(&active->row.carried, carried);
	sift_progress_checkpoint();
}

void
sift_progress_build_refresh(const SiftRefreshTelemetry *t)
{
	if (!sift_progress_in_build() || active->ordinal || strcmp(active->row.label, "scan") != 0 || t == NULL)
		return;
	active->row.goal = sift_bound_value(t->candidate_rows);
	active->row.candidate_granules = t->candidate_granules;
	active->row.decoded_granules = t->decoded_granules;
	active->row.candidate_bytes = t->candidate_bytes;
	active->row.decoded_bytes = t->decoded_bytes;
	active->row.unique_written_bytes = t->unique_written_bytes;
	active->row.rebuild_reasons = t->rebuild_reasons;
	active->row.defer_reasons = t->defer_reasons;
	active->row.refresh_recorded = true;
	sift_progress_checkpoint();
}

void
sift_progress_build_pages(uint32 pages)
{
	if (!sift_progress_in_build()) return;
	add_usage(&active->sample->bytes, (uint64) pages * BLCKSZ);
	if ((active->pending += pages) >= PROGRESS_PAGES) sift_progress_checkpoint();
}

void
sift_progress_build_count(uint64 done, uint64 total)
{
	if (!sift_progress_in_build()) return;
	active->row.goal = sift_bound_value(total);
	active->sample->done = done;
	sift_progress_checkpoint();
}

void
sift_progress_build_unit(void)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, progress_build_unit_visits, count));
	if (!sift_progress_in_build()) return;
	add_usage(&active->sample->done, 1);
	if (++active->units >= PROGRESS_PAGES || active->sample->done == active->row.goal.value) sift_progress_checkpoint();
}

void
sift_progress_build_mem(uint64 mem_bytes, uint64 mem_budget, uint64 spills)
{
	bool		bump;

	if (!active) return;
	bump = spills != active->sample->spills || (active->sample->mem_budget == 0 && mem_budget > 0);
	active->sample->mem_bytes = mem_bytes;
	active->sample->mem_budget = mem_budget;
	active->sample->spills = spills;
	if (bump || ++active->pending >= PROGRESS_PAGES) sift_progress_checkpoint();
}

void
sift_progress_build_phase(const char *phase, uint64 total)
{
	Frame	   *f = active;
	ProgressRow *r;

	if (!sift_progress_in_build() || f->ordinal) return;
	r = &f->row;
	if (strcmp(phase, r->label) == 0)
	{
		if (total) { r->goal = sift_bound_value(total); sift_progress_checkpoint(); }
		return;
	}
#ifdef SIFT_TESTING
	if (strcmp(r->label, "scan") == 0) build_gate(32);
	else if (strcmp(r->label, "spill_merge") == 0) build_gate(33);
	else if (strcmp(r->label, "summaries") == 0) build_gate(34);
	else if (strcmp(r->label, "write") == 0) build_gate(35);
#endif
	transition(f, phase, total ? sift_bound_value(total) : sift_bound_unknown());
	if (strcmp(phase, "scan") == 0) build_gate(30);
}

void
sift_progress_build_end(void) { release(true); }

SiftProgressHandle
sift_progress_plan(int workers)
{
	if (!sift_progress_in_build()) return (SiftProgressHandle) {.slot = -1};
	active->row.planned = workers;
	active->row.launched = -1;
	sift_progress_checkpoint();
	return active->row.handle;
}

void
sift_progress_launched(int workers)
{
	if (!sift_progress_in_build())
		return;
	active->row.launched = workers;
	if (workers >= PROGRESS_PARTICIPANTS)
		active->sample->loss = PROGRESS_TRUNCATED;
	sift_progress_checkpoint();
}

void
sift_progress_attach(SiftProgressHandle handle, int participant)
{
	ProgressRow row;
	ProgressSlot *slot;
	Frame	   *f;

	if (handle.slot < 0 || participant >= PROGRESS_PARTICIPANTS || !table())
		return;
	slot = &shared->slots[handle.slot];
	SpinLockAcquire(&slot->data.lock);
	row = slot->data.row;
	SpinLockRelease(&slot->data.lock);
	if (!same_operation(&row, handle) || row.handle.epoch != shared->header.data.epoch)
		return;
	f = push(participant);
	if (!f)
		return;
	f->row = row;
	f->slot = slot;
	f->sample = &f->row.participants[participant];
	f->sample->pid = MyProcPid;
	f->sample->state = PROGRESS_RUNNING;
	sift_progress_checkpoint();
}

void
sift_progress_detach(void)
{
	if (active && active->ordinal)
		release(true);
}

void
sift_progress_enter(Relation rel, SiftPhaseId phase, const SiftPhaseInputs *inputs)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, progress_enter_visits, count));
	Frame	   *f = start(rel, SIFT_JOB_NONE, phase);
	ProgressRow *r;

	if (!f)
		return;
	r = &f->row;
	r->phase_seq = 1;
	for (int i = 0; i < SIFT_RESOURCE_COUNT; i++)
	{
		if (sift_resources[i].phase != phase)
			continue;
		if (r->ncells == PROGRESS_CELLS)
		{
			f->sample->loss = PROGRESS_TRUNCATED;
			break;
		}
		r->ids[r->ncells] = i;
		r->bounds[r->ncells++] = sift_resource_bound(i, inputs);
	}
	f->sample->state = PROGRESS_RUNNING;
	sift_progress_checkpoint();
}

static void
record_value(SiftResourceId id, uint64 value, SiftBoundValue reserved)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, record_value_visits, count));
	ProgressSample *s;

	if (!active || active->row.phase != sift_resources[id].phase)
		return;
	s = active->sample;
	for (int i = 0; i < active->row.ncells; i++)
	{
		SiftBoundValue bound = active->row.bounds[i];

		if (active->row.ids[i] != id)
			continue;
		s->measured |= 1 << i;
		s->value[i] = value;
		if (reserved.known)
		{
			s->grants |= 1 << i;
			s->reserved[i] = reserved.value;
		}
		uint64		peak = Max(value, reserved.value);
		bool		breach = bound.known && s->peak[i] <= bound.value && peak > bound.value;

		s->peak[i] = Max(s->peak[i], peak);
		if (breach || reserved.known)
			sift_progress_checkpoint();
		return;
	}
}

void sift_progress_value(SiftResourceId id, uint64 value) { record_value(id, value, sift_bound_unknown()); }
void sift_progress_reservation(SiftResourceId id, uint64 current, uint64 reserved) { record_value(id, current, sift_bound_value(reserved)); }

ProgressRow *
sift_progress_finish(MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(core_progress_publish, progress_finish_visits, count));
	Frame	   *f = active;

	release(true);
	if (f && cx)
	{
		ProgressRow *copy = MemoryContextAlloc(cx, sizeof(*copy));

		*copy = f->row;
		return copy;
	}
	return NULL;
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
	SiftProgressHandle stale;
	bool		rejected;
	int			count = PG_GETARG_INT32(1);

	in.budget = sift_bound_value(8192);
	in.shared = in.active = in.leader = sift_bound_value(0);
	in.consumers = sift_bound_value(1);
	if (count < 0 || count > PROGRESS_HISTORY + 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid progress frame count")));
	if (sift_test_progress_off || depth)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("progress reporting must be enabled and idle"),
						errhint("Turn off sift.test_progress_off and finish any active operation.")));
	sift_progress_build(rel, rel, "scan");
	stale = active->row.handle;
	sift_progress_build_end();
	sift_progress_build(rel, rel, "scan");
	sift_progress_attach(stale, 1);
	rejected = active->ordinal == 0 && active->row.handle.slot == stale.slot &&
		active->row.handle.generation != stale.generation;
	sift_progress_detach();
	sift_progress_build_rows(7);
	uint64		before = active->sample->seq;

	for (int page = 0; page < 63; page++) sift_progress_page();
	rejected &= active->sample->seq == before;
	sift_progress_page();
	rejected &= active->sample->seq == before + 1;
	sift_progress_inputs(SIFT_PHASE_COUNT, 4095);
	rejected &= active->sample->seq == before + 1;
	sift_progress_inputs(SIFT_PHASE_COUNT, 1);
	rejected &= active->sample->seq == before + 2;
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
