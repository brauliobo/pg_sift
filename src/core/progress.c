/*
 * core/progress.c - see progress.h
 *
 * The slots are a table of the directory of the shared memory (col/dsmreg.c), made by the first job that reports, so a server that never runs a maintenance job has none.
 * A backend owns at most one slot, claimed locklessly via per-slot atomics and read via a per-slot seqlock; it clears the slot when its job ends, when the subtransaction
 * that began the job (or the one it went to on commit) aborts and when it exits; the layout is in the name of the table.
 */
#include "postgres.h"

#include "access/xact.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "storage/s_lock.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"

#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/dispatch.h"
#include "core/inspect.h"
#include "core/limits.h"
#include "core/meta_peek.h"
#include "core/progress.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/visibility/visibility.h"

PG_FUNCTION_INFO_V1(sift_progress_rows);

#define PROGRESS_NAME	"sift_progress_2"
#define PROGRESS_SLOTS	256
#define PHASE_LEN		24

typedef struct ProgressSlot
{
	pg_atomic_uint32 seq;		/* even = stable, odd = writer updating */
	pg_atomic_uint32 pid;		/* 0: free */
	Oid			db;
	Oid			index;
	int			job;
	char		phase[PHASE_LEN];
	pg_atomic_uint64 done;
	pg_atomic_uint64 total;
	pg_atomic_uint64 bytes;
	TimestampTz started;
} ProgressSlot;

typedef struct ProgressRow
{
	int			pid;
	Oid			db;
	Oid			index;
	int			job;
	char		phase[PHASE_LEN];
	int64		done;
	int64		total;
	uint64		bytes;
	TimestampTz started;
} ProgressRow;

typedef struct Progress
{
	ProgressSlot slot[PROGRESS_SLOTS];
} Progress;

static Progress *shared;
static bool unavailable;
static ProgressSlot *mine;
static SubTransactionId mine_subid; /* the subtransaction the job of mine belongs to */
static bool hooked;

#ifdef SIFT_TESTING
int			sift_test_progress_gate = 0;
static int	phases_entered;
#endif

static void
progress_init(SIFT_DSM_INIT_ARGS)
{
	Progress   *p = ptr;

	memset(p, 0, sizeof(*p));
	for (int i = 0; i < PROGRESS_SLOTS; i++)
	{
		pg_atomic_init_u32(&p->slot[i].seq, 0);
		pg_atomic_init_u32(&p->slot[i].pid, 0);
		pg_atomic_init_u64(&p->slot[i].done, 0);
		pg_atomic_init_u64(&p->slot[i].total, 0);
		pg_atomic_init_u64(&p->slot[i].bytes, 0);
	}
}

static Progress *
table(void)
{
	if (shared == NULL && !unavailable)
		/* MEM[MEM-SHM-10]: DSM maintenance progress table (~20 kB fixed; 256 lockless per-slot atomic slots) */
		unavailable = (shared = sift_dsm_try(PROGRESS_NAME, sizeof(Progress), progress_init)) == NULL;
	return shared;
}

static inline uint32
slot_write_begin(ProgressSlot *s)
{
	uint32		seq = pg_atomic_read_u32(&s->seq);

	pg_atomic_write_u32(&s->seq, seq + 1);
	pg_write_barrier();
	return seq;
}

static inline void
slot_write_end(ProgressSlot *s, uint32 seq)
{
	pg_write_barrier();
	pg_atomic_write_u32(&s->seq, seq + 2);
}

static void
release(void)
{
	uint32		seq;

	if (mine == NULL)
		return;
	SIFT_TEST_MUTANT(1, return);
	seq = slot_write_begin(mine);
	mine->db = InvalidOid;
	mine->index = InvalidOid;
	mine->job = 0;
	mine->phase[0] = '\0';
	pg_atomic_write_u64(&mine->done, 0);
	pg_atomic_write_u64(&mine->total, 0);
	pg_atomic_write_u64(&mine->bytes, 0);
	mine->started = 0;
	slot_write_end(mine, seq);
	pg_write_barrier();
	pg_atomic_write_u32(&mine->pid, 0);
	mine = NULL;
}

static void
progress_exit(int code, Datum arg)
{
	release();
}

static void
progress_xact(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_ABORT)
		release();
}

static void
progress_subxact(SubXactEvent event, SubTransactionId sub, SubTransactionId parent, void *arg)
{
	if (mine == NULL || sub != mine_subid)
		return;
	if (event == SUBXACT_EVENT_ABORT_SUB)
		release();
	else if (event == SUBXACT_EVENT_COMMIT_SUB)
		mine_subid = parent;
}

static int64
phase_total(Relation rel, const char *phase)
{
	const SiftInspectOps *ops = sift_meta_inspect_ops(sift_meta_peek_format(rel), false);

	return ops != NULL ? ops->progress_total(rel, strcmp(phase, "promote") == 0) : 0;
}

bool
sift_progress_begin(Relation index, SiftJob job)
{
	Progress   *p;
	TimestampTz now;
	uint32		start;
	uint32		pid;

	if (mine != NULL || (p = table()) == NULL)
		return false;
	if (!hooked)
	{
		sift_shm_register_before_exit(progress_exit, (Datum) 0);
		sift_xact_callback(progress_xact, NULL);
		sift_subxact_callback(progress_subxact, NULL);
		hooked = true;
	}
	sift_xact_touch();
	now = GetCurrentTimestamp();
	pid = (uint32) MyProcPid;
	if (pid == 0)
		return false;
	const int	max_slots = (int) sift_limit(progress_slots, PROGRESS_SLOTS);

	if (max_slots <= 0)
		return false;
	start = pid % (uint32) max_slots;
	for (int k = 0; k < max_slots; k++)
	{
		int			i = (int) ((start + (uint32) k) % (uint32) max_slots);
		uint32		expected = 0;

		if (pg_atomic_read_u32(&p->slot[i].pid) != 0)
			continue;
		if (pg_atomic_compare_exchange_u32(&p->slot[i].pid, &expected, pid))
		{
			ProgressSlot *s = &p->slot[i];
			uint32		seq = slot_write_begin(s);

			s->db = MyDatabaseId;
			s->index = RelationGetRelid(index);
			s->job = job;
			s->phase[0] = '\0';
			pg_atomic_write_u64(&s->done, 0);
			pg_atomic_write_u64(&s->total, 0);
			pg_atomic_write_u64(&s->bytes, 0);
			s->started = now;
			slot_write_end(s, seq);
			mine = s;
			break;
		}
	}
	mine_subid = GetCurrentSubTransactionId();
#ifdef SIFT_TESTING
	phases_entered = 0;
#endif
	return mine != NULL;
}

void
sift_progress_phase(Relation index, const char *phase)
{
	int64		total;
	uint32		seq;

	if (mine == NULL)
		return;
	total = phase_total(index, phase);
	seq = slot_write_begin(mine);
	strlcpy(mine->phase, phase, PHASE_LEN);
	pg_atomic_write_u64(&mine->done, 0);
	pg_atomic_write_u64(&mine->total, (uint64) total);
	slot_write_end(mine, seq);
#ifdef SIFT_TESTING
	if (sift_test_progress_gate > 0 && ++phases_entered == sift_test_progress_gate && MyBackendType == B_BG_WORKER)
		sift_test_wait(12);
#endif
}

void
sift_progress_step(int64 done, uint64 bytes)
{
	if (mine == NULL)
		return;
	pg_atomic_write_u64(&mine->done, (uint64) ((int64) pg_atomic_read_u64(&mine->done) + done));
	pg_atomic_write_u64(&mine->bytes, pg_atomic_read_u64(&mine->bytes) + bytes);
}

void
sift_progress_abort(void)
{
	release();
}

void
sift_progress_end(bool began)
{
	if (began)
		release();
}

/* sift._progress(): the jobs of the database that run now (the view sift.progress shows the ones of indexes the caller may look at) */
Datum
sift_progress_rows(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Progress   *p;
	ProgressRow *copy;
	int			n = 0;

	InitMaterializedSRF(fcinfo, 0);
	if ((p = sift_dsm_find(PROGRESS_NAME, NULL)) == NULL)
		return (Datum) 0;
	copy = (ProgressRow *) palloc(PROGRESS_SLOTS * sizeof(*copy));
	for (int i = 0; i < PROGRESS_SLOTS; i++)
	{
		if (pg_atomic_read_u32(&p->slot[i].pid) == 0)
			continue;
		for (int tries = 0; tries < 64; tries++)
		{
			uint32		s1 = pg_atomic_read_u32(&p->slot[i].seq);
			uint32		pid;
			ProgressRow r;

			if ((s1 & 1u) != 0)
			{
				pg_spin_delay();
				continue;
			}
			pg_read_barrier();
			pid = pg_atomic_read_u32(&p->slot[i].pid);
			if (pid == 0)
				break;
			r.pid = (int) pid;
			r.db = p->slot[i].db;
			r.index = p->slot[i].index;
			r.job = p->slot[i].job;
			memcpy(r.phase, p->slot[i].phase, PHASE_LEN);
			r.phase[PHASE_LEN - 1] = '\0';
			r.done = (int64) pg_atomic_read_u64(&p->slot[i].done);
			r.total = (int64) pg_atomic_read_u64(&p->slot[i].total);
			r.bytes = pg_atomic_read_u64(&p->slot[i].bytes);
			r.started = p->slot[i].started;
			pg_read_barrier();
			if (pg_atomic_read_u32(&p->slot[i].seq) == s1 &&
				pg_atomic_read_u32(&p->slot[i].pid) == pid)
			{
				if (r.db == MyDatabaseId && n < PROGRESS_SLOTS)
					copy[n++] = r;
				break;
			}
		}
	}
	for (int i = 0; i < n; i++)
	{
		Datum		v[8];
		bool		nulls[8] = {false};

		if (!sift_may_inspect_rel(copy[i].index))
			continue;
		v[0] = Int32GetDatum(copy[i].pid);
		v[1] = ObjectIdGetDatum(copy[i].index);
		v[2] = CStringGetTextDatum(sift_job_name(copy[i].job));
		nulls[3] = copy[i].phase[0] == '\0';
		v[3] = CStringGetTextDatum(copy[i].phase);
		v[4] = Int64GetDatum(copy[i].done);
		v[5] = Int64GetDatum(copy[i].total);
		v[6] = Int64GetDatum((int64) copy[i].bytes);
		v[7] = TimestampTzGetDatum(copy[i].started);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	pfree(copy);
	return (Datum) 0;
}
