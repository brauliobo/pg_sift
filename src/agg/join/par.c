/*
 * agg/join/par.c - Parallel DSM coordination with PostgreSQL Barrier and bounded
 * per-worker build budget for Sift Hash Join (agg/join/par.h).
 */
#include "core/shm/budget.h"
#include "postgres.h"

#include "miscadmin.h"
#include "storage/ipc.h"
#include "utils/wait_event.h"

#include "agg/budget.h"
#include "agg/join/par.h"
#include "agg/stats.h"

#define SIFT_JPAR_MIN_WORKER_MEM	((uint64) 64 * 1024)

static uint32
jpar_barrier_event(void)
{
	static uint32 ev;
	uint32		e = __atomic_load_n(&ev, __ATOMIC_RELAXED);

	if (e == 0)
	{
		e = WaitEventExtensionNew("SiftJoinParBarrier");
		__atomic_store_n(&ev, e, __ATOMIC_RELAXED);
	}
	return e;
}

static uint64
jpar_worker_budget(uint32 nparticipants)
{
	const uint64 total = sift_hash_budget();
	const uint32 denom = Max(nparticipants, (uint32) 1);

	return Max(total / denom, SIFT_JPAR_MIN_WORKER_MEM);
}

static uint64
jpar_buf_cap(uint64 est_build_bytes, uint32 nparticipants)
{
	const uint64 lim = Min(jpar_worker_budget(nparticipants), (uint64) SIFT_JPAR_MAX_DSM);

	if (est_build_bytes == 0)
		return Min((uint64) (512 * 1024), lim);
	if (est_build_bytes > lim)
		return 0;				/* large spill: skip DSM buffer, go straight to bounded Grace */
	return MAXALIGN(Min(Max(est_build_bytes * 2, (uint64) (64 * 1024)), lim));
}

static inline uint8 *
jpar_data(SiftJoinParDsm *dsm)
{
	return (uint8 *) dsm + MAXALIGN(sizeof(SiftJoinParDsm));
}

static inline const uint8 *
jpar_cdata(const SiftJoinParDsm *dsm)
{
	return (const uint8 *) dsm + MAXALIGN(sizeof(SiftJoinParDsm));
}

Size
sift_jpar_dsm_estimate(uint64 est_build_bytes, int nworkers)
{
	const uint32 npart = (uint32) Max(nworkers + 1, 1);

	return MAXALIGN(sizeof(SiftJoinParDsm)) + jpar_buf_cap(est_build_bytes, npart);
}

static void
jpar_reset_header(SiftJoinParDsm *dsm, uint64 cap, uint32 npart)
{
	memset(dsm, 0, MAXALIGN(sizeof(SiftJoinParDsm)));
	dsm->magic = SIFT_JPAR_MAGIC;
	BarrierInit(&dsm->build_barrier, 0);
	pg_atomic_init_u32(&dsm->build_claimed, 0);
	pg_atomic_init_u32(&dsm->shared_ready, 0);
	pg_atomic_init_u32(&dsm->error_flag, 0);
	pg_atomic_init_u64(&dsm->build_rows, 0);
	pg_atomic_init_u64(&dsm->probe_rows, 0);
	pg_atomic_init_u64(&dsm->spilled_bytes, 0);
	pg_atomic_init_u64(&dsm->peak_bytes, 0);
	pg_atomic_init_u32(&dsm->partitions, 0);
	pg_atomic_init_u32(&dsm->participants, 0);
	pg_atomic_init_u32(&dsm->workers, 0);
	dsm->nparticipants = npart;
	dsm->buf_cap = cap;
}

void
sift_jpar_dsm_init(void *coordinate, uint64 est_build_bytes, int nworkers)
{
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) coordinate;
	const uint32 npart = (uint32) Max(nworkers + 1, 1);

	jpar_reset_header(dsm, jpar_buf_cap(est_build_bytes, npart), npart);
}

void
sift_jpar_dsm_reinit(void *coordinate)
{
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) coordinate;
	const uint64 cap = dsm->buf_cap;
	const uint32 npart = dsm->nparticipants;

	jpar_reset_header(dsm, cap, npart);
}

uint64
sift_jpar_worker_work_mem(const SiftJoinParDsm *dsm)
{
	return jpar_worker_budget(dsm != NULL ? dsm->nparticipants : 1);
}

int
sift_jpar_attach(SiftJoinParDsm *dsm, bool *attached)
{
	int			phase;

	Assert(dsm != NULL && dsm->magic == SIFT_JPAR_MAGIC);
	phase = BarrierAttach(&dsm->build_barrier);
	*attached = true;
	return phase;
}

void
sift_jpar_detach(SiftJoinParDsm *dsm, bool *attached)
{
	if (dsm == NULL || !*attached)
		return;
	*attached = false;
	BarrierDetach(&dsm->build_barrier);
}

/* Process-exit guard so FATAL exits detach from the build barrier and wake peers */
typedef struct JparGuard
{
	SiftJoinParDsm *dsm;
	bool	   *attached;
	bool		is_builder;
	struct JparGuard *outer;
} JparGuard;

static JparGuard *jpar_guards;
static JparGuard jpar_guard_stack[16];
static int	jpar_guard_depth;

static void
jpar_guard_exit(int code, Datum arg)
{
	while (jpar_guards != NULL)
	{
		JparGuard  *g = jpar_guards;

		jpar_guards = g->outer;
		if (g->is_builder)
			sift_jpar_mark_error(g->dsm);
		sift_jpar_detach(g->dsm, g->attached);
	}
	jpar_guard_depth = 0;
}

void
sift_jpar_guard_push(SiftJoinParDsm *dsm, bool *attached, bool is_builder)
{
	static bool hooked;
	JparGuard  *g;

	if (!hooked)
	{
		sift_shm_register_before_exit(jpar_guard_exit, 0);
		hooked = true;
	}
	if (jpar_guard_depth >= lengthof(jpar_guard_stack))
		return;
	g = &jpar_guard_stack[jpar_guard_depth++];
	*g = (JparGuard) {.dsm = dsm, .attached = attached, .is_builder = is_builder, .outer = jpar_guards};
	jpar_guards = g;
}

void
sift_jpar_guard_pop(void)
{
	if (jpar_guards != NULL)
	{
		jpar_guards = jpar_guards->outer;
		if (jpar_guard_depth > 0)
			jpar_guard_depth--;
	}
}

bool
sift_jpar_try_claim_build(SiftJoinParDsm *dsm)
{
	uint32		expected = 0;

	if (dsm == NULL)
		return false;
	return pg_atomic_compare_exchange_u32(&dsm->build_claimed, &expected, 1);
}

void
sift_jpar_mark_error(SiftJoinParDsm *dsm)
{
	if (dsm == NULL)
		return;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->error_flag, 1);
}

bool
sift_jpar_has_error(const SiftJoinParDsm *dsm)
{
	return dsm != NULL && pg_atomic_read_u32(&((SiftJoinParDsm *) dsm)->error_flag) != 0;
}

bool
sift_jpar_buf_append(SiftJoinParDsm *dsm, const void *key, uint32 klen, bool key_null,
					 const void *payload, uint32 plen)
{
	const uint64 need = MAXALIGN(sizeof(SiftJoinParRec) + (uint64) klen + (uint64) plen);
	uint8	   *dst;
	SiftJoinParRec hdr = {.klen = klen, .plen = plen, .key_null = key_null ? 1 : 0};

	if (dsm == NULL || dsm->buf_used + need > dsm->buf_cap)
		return false;
	dst = jpar_data(dsm) + dsm->buf_used;
	memcpy(dst, &hdr, sizeof(hdr));
	if (klen > 0)
		memcpy(dst + sizeof(hdr), key, klen);
	if (plen > 0)
		memcpy(dst + sizeof(hdr) + klen, payload, plen);
	dsm->buf_used += need;
	dsm->rec_count++;
	return true;
}

void
sift_jpar_publish(SiftJoinParDsm *dsm, bool shared_ok)
{
	if (dsm == NULL)
		return;
	pg_write_barrier();
	pg_atomic_write_u32(&dsm->shared_ready, shared_ok ? 1 : 0);
}

SiftJoinParState
sift_jpar_arrive_and_wait(SiftJoinParDsm *dsm, int phase)
{
	if (dsm == NULL)
		return SJPAR_LOCAL_FALLBACK;
	if (sift_jpar_has_error(dsm))
		return SJPAR_ABORTED;
	if (phase == 0)
		BarrierArriveAndWait(&dsm->build_barrier, jpar_barrier_event());
	pg_read_barrier();
	if (sift_jpar_has_error(dsm))
		return SJPAR_ABORTED;
	return pg_atomic_read_u32(&dsm->shared_ready) != 0 ? SJPAR_SHARED_READY : SJPAR_LOCAL_FALLBACK;
}

void
sift_jpar_run_build(SiftJoinParDsm *dsm, SiftGraceJoin *gj, MemoryContext cx,
					SiftJparBuildFn build_fn, void *arg, bool *is_builder)
{
	bool		attached = false;
	int			phase = sift_jpar_attach(dsm, &attached);
	bool		claimed = (phase == 0) && !sift_jpar_has_error(dsm) && sift_jpar_try_claim_build(dsm);
	SiftJoinParState pstate = SJPAR_LOCAL_FALLBACK;

	sift_jpar_guard_push(dsm, &attached, claimed);
	PG_TRY();
	{
		if (claimed)
		{
			bool		dsm_ok = dsm->buf_cap > 0;

			*is_builder = true;
			build_fn(arg, dsm_ok, &dsm_ok);
			sift_jpar_publish(dsm, dsm_ok);
		}
		pstate = sift_jpar_arrive_and_wait(dsm, phase);
	}
	PG_CATCH();
	{
		if (claimed)
			sift_jpar_mark_error(dsm);
		sift_jpar_guard_pop();
		sift_jpar_detach(dsm, &attached);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_jpar_guard_pop();
	sift_jpar_detach(dsm, &attached);
	if (pstate == SJPAR_ABORTED)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED),
						errmsg("parallel hash join build aborted by peer worker")));
	if (!claimed)
	{
		if (pstate == SJPAR_SHARED_READY)
		{
			MemoryContext old = MemoryContextSwitchTo(cx);

			sift_jpar_replay_into(dsm, gj);
			MemoryContextSwitchTo(old);
		}
		else
		{
			bool		unused = false;

			*is_builder = !IsParallelWorker();
			build_fn(arg, false, &unused);
		}
	}
}

void
sift_jpar_replay_into(const SiftJoinParDsm *dsm, SiftGraceJoin *gj)
{
	const uint8 *base = jpar_cdata(dsm);
	uint64		off = 0;

	for (uint64 i = 0; i < dsm->rec_count && off < dsm->buf_used; i++)
	{
		SiftJoinParRec hdr;
		const uint8 *key;
		const uint8 *pay;

		CHECK_FOR_INTERRUPTS();
		memcpy(&hdr, base + off, sizeof(hdr));
		key = base + off + sizeof(hdr);
		pay = key + hdr.klen;
		sift_gjoin_build(gj, key, hdr.klen, hdr.key_null != 0, pay, hdr.plen);
		off += MAXALIGN(sizeof(SiftJoinParRec) + (uint64) hdr.klen + (uint64) hdr.plen);
	}
}

static void
atomic_max_u64(pg_atomic_uint64 *dst, uint64 val)
{
	uint64		cur = pg_atomic_read_u64(dst);

	while (val > cur && !pg_atomic_compare_exchange_u64(dst, &cur, val))
		;
}

static void
atomic_max_u32(pg_atomic_uint32 *dst, uint32 val)
{
	uint32		cur = pg_atomic_read_u32(dst);

	while (val > cur && !pg_atomic_compare_exchange_u32(dst, &cur, val))
		;
}

void
sift_jpar_record_stats(SiftJoinParDsm *dsm, const SiftGraceStats *st, bool is_builder)
{
	if (dsm == NULL)
		return;
	pg_atomic_fetch_add_u32(&dsm->participants, 1);
	if (is_builder)
		atomic_max_u64(&dsm->build_rows, st->build_rows);
	pg_atomic_fetch_add_u64(&dsm->probe_rows, st->probe_rows);
	pg_atomic_fetch_add_u64(&dsm->spilled_bytes, st->spilled_bytes);
	atomic_max_u64(&dsm->peak_bytes, st->peak_bytes);
	atomic_max_u32(&dsm->partitions, st->partitions);
}

void
sift_jpar_read_stats(const SiftJoinParDsm *dsm, SiftGraceStats *out)
{
	if (dsm == NULL)
		return;
	out->build_rows = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->build_rows);
	out->probe_rows = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->probe_rows);
	out->spilled_bytes = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->spilled_bytes);
	out->peak_bytes = pg_atomic_read_u64(&((SiftJoinParDsm *) dsm)->peak_bytes);
	out->partitions = pg_atomic_read_u32(&((SiftJoinParDsm *) dsm)->partitions);
}

SiftJoinParDsm *
sift_jpar_worker_attach(void *coordinate)
{
	SiftJoinParDsm *dsm = (SiftJoinParDsm *) coordinate;

	if (dsm != NULL)
		pg_atomic_fetch_add_u32(&dsm->workers, 1);
	return dsm;
}

void
sift_jpar_finish_stats(const SiftJoinParDsm *dsm, SiftGraceStats *out)
{
	uint32		workers;

	if (dsm == NULL)
		return;
	sift_jpar_read_stats(dsm, out);
	workers = pg_atomic_read_u32(&((SiftJoinParDsm *) dsm)->workers);
	if (workers > 0)
		sift_stat_add(SIFT_STAT_WORKERS, (int64) workers);
}
