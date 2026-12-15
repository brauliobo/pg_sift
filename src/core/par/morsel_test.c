/*
 * core/par/morsel_test.c - test-only SQL function of the guided work queue (core/par/morsel.c), compiled only with SIFT_TESTING and
 * registered by the pg_sift_test extension: the leader and 0, 1, 2, 4 or 8 workers take every granule of a list of parts whose sizes
 * are as skewed as a Zipf law (the first part holds half of the granules, the next a quarter, and so on, some parts hold none) and
 * count the visits of each granule in the shared segment. Every granule must be visited once, every claim must lie within one part
 * and have the guided length, and the last claim of the list is one granule. The participants start together: each waits at a gate
 * until the leader has seen every launched worker arrive. Every call also checks that the lane of a participant is guided by the participants
 * that read it (check_lane_runs).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/xact.h"
#include "core/par/morsel.h"
#include "miscadmin.h"
#include "storage/s_lock.h"
#include "storage/shm_toc.h"
#include "utils/array.h"

PG_FUNCTION_INFO_V1(sift_test_morsel_par);
PG_FUNCTION_INFO_V1(sift_test_morsel_weighted);
PGDLLEXPORT void sift_morsel_test_worker(dsm_segment *seg, shm_toc *toc);

#define KEY_SHARED	UINT64CONST(0x5200000000000003)

typedef struct Shared
{
	uint32		parts;
	uint32		total;
	uint32		participants;
	bool		weighted;
	pg_atomic_uint32 arrived pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 go pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 claims pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 local_claims;
	pg_atomic_uint64 stolen_claims;
	pg_atomic_uint64 bad_claims;
	pg_atomic_uint32 max_run;
	pg_atomic_uint32 tail_run;	/* the length of the claim that ends the list */
	uint32		sizes[FLEXIBLE_ARRAY_MEMBER];	/* the granules of each part, then the queue, then the visits */
} Shared;

static Size
queue_off(uint32 parts)
{
	return TYPEALIGN(SIFT_PAR_SHM_ALIGN, offsetof(Shared, sizes) + sizeof(uint32) * parts);
}

static Size
visits_off(uint32 parts)
{
	return queue_off(parts) + TYPEALIGN(SIFT_PAR_SHM_ALIGN, sift_morsel_size(parts));
}

static Size
shared_size(uint32 parts, uint32 total)
{
	return SIFT_PAR_SHM_ALIGN + visits_off(parts) + (Size) total * sizeof(pg_atomic_uint32);
}

static SiftMorselQueue *
queue_of(Shared *s)
{
	return (SiftMorselQueue *) ((char *) s + queue_off(s->parts));
}

static pg_atomic_uint32 *
visits_of(Shared *s)
{
	return (pg_atomic_uint32 *) ((char *) s + visits_off(s->parts));
}

/* The sizes of the parts: half of the granules, a quarter, an eighth..., every fifth part empty, the list turned by seed */
static void
part_sizes(uint32 *sizes, uint32 parts, uint32 granules, uint64 seed)
{
	uint32		left = granules;

	for (uint32 k = 0; k < parts; k++)
	{
		const uint32 g = k % 5 == 3 ? 0 : (k == parts - 1 ? left : left / 2);

		sizes[(k + seed) % parts] = g;
		left -= g;
	}
}

static Shared *
shared_init(void *raw, uint32 parts, uint32 granules, uint64 seed, uint32 participants)
{
	Shared	   *s = (Shared *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, raw);
	uint32		total = 0;

	memset(s, 0, offsetof(Shared, sizes));
	s->parts = parts;
	part_sizes(s->sizes, parts, granules, seed);
	for (uint32 k = 0; k < parts; k++)
		total += s->sizes[k];
	s->total = total;
	s->participants = participants;
	pg_atomic_init_u32(&s->arrived, 0);
	pg_atomic_init_u32(&s->go, 0);
	pg_atomic_init_u64(&s->claims, 0);
	pg_atomic_init_u64(&s->local_claims, 0);
	pg_atomic_init_u64(&s->stolen_claims, 0);
	pg_atomic_init_u64(&s->bad_claims, 0);
	pg_atomic_init_u32(&s->max_run, 0);
	pg_atomic_init_u32(&s->tail_run, 0);
	sift_morsel_init(queue_of(s), parts, s->sizes, participants);
	for (uint32 g = 0; g < total; g++)
		pg_atomic_init_u32(&visits_of(s)[g], 0);
	return s;
}

static uint32
flat_start(const Shared *s, uint32 part)
{
	uint32		at = 0;

	for (uint32 k = 0; k < part; k++)
		at += s->sizes[k];
	return at;
}

static uint32
lanes_of(uint32 participants)
{
	return Min(participants, SIFT_MORSEL_LANES);
}

static uint32
sharers_of(uint32 participants)
{
	return Max(1U, (participants + lanes_of(participants) - 1) / lanes_of(participants));
}

/* The granules from flat to the end of the lane that holds it */
static uint32
lane_left(uint32 total, uint32 participants, uint32 flat)
{
	const uint32 lanes = lanes_of(participants);
	uint32		l = 0;

	while (l + 1 < lanes && (uint64) total * (l + 1) / lanes <= flat)
		l++;
	return (uint32) ((uint64) total * (l + 1) / lanes) - flat;
}

/* Is the claim within its part, and no longer than the guided run of the granules its lane has left, shared by the participants of the lane */
static bool
claim_ok(const Shared *s, const SiftMorsel *m, uint32 flat)
{
	if (m->part >= s->parts || m->n < 1 || m->first + m->n > s->sizes[m->part])
		return false;
	if (s->weighted)
		return true;
	return m->n <= sift_morsel_run(lane_left(s->total, s->participants, flat), sharers_of(s->participants));
}

#define LANE_CHECK_GRANULES		244
#define LANE_CHECK_PARTICIPANTS	8

/* A lane is shared by the participants that read it, not by all of them: 8 participants on 8 lanes of 30 granules start with runs of 4, and the list ends in a granule */
static void
check_lane_runs(void)
{
	const uint32 granules = LANE_CHECK_GRANULES;
	SiftMorselQueue *q = MemoryContextAllocAligned(CurrentMemoryContext, sift_morsel_size(1), SIFT_PAR_SHM_ALIGN, 0);
	SiftMorsel	m;
	uint32		first_run = 0,
				last_run = 0;

	sift_morsel_init(q, 1, &granules, LANE_CHECK_PARTICIPANTS);
	for (uint32 claims = 0; sift_morsel_claim(q, 0, &m); claims++)
	{
		first_run = claims == 0 ? m.n : first_run;
		last_run = m.n;
	}
	if (first_run < 4 || last_run != 1)
		elog(ERROR, "a lane of %u granules read by one of %u participants starts with a run of %u (4 or more wanted) and ends with %u (1 wanted)",
			 granules / LANE_CHECK_PARTICIPANTS, (uint32) LANE_CHECK_PARTICIPANTS, first_run, last_run);
	pfree(q);
}

static void
participant(Shared *s)
{
	SiftMorsel	m;

	while (sift_morsel_claim(queue_of(s), (uint32) (ParallelWorkerNumber + 1), &m))
	{
		const uint32 flat = m.part < s->parts ? flat_start(s, m.part) + m.first : 0;

		pg_atomic_fetch_add_u64(&s->claims, 1);
		pg_atomic_fetch_add_u64(m.stolen ? &s->stolen_claims : &s->local_claims, 1);
		if (!claim_ok(s, &m, flat))
		{
			pg_atomic_fetch_add_u64(&s->bad_claims, 1);
			continue;
		}
		for (uint32 g = 0; g < m.n; g++)
			pg_atomic_fetch_add_u32(&visits_of(s)[flat + g], 1);
		while (m.n > pg_atomic_read_u32(&s->max_run))
			pg_atomic_write_u32(&s->max_run, m.n);
		if (flat + m.n == s->total)
			pg_atomic_write_u32(&s->tail_run, m.n);
	}
}

void
sift_morsel_test_worker(dsm_segment *seg, shm_toc *toc)
{
	Shared	   *s = shm_toc_lookup(toc, KEY_SHARED, false);

	pg_atomic_fetch_add_u32(&s->arrived, 1);
	while (pg_atomic_read_u32(&s->go) == 0)
	{
		CHECK_FOR_INTERRUPTS();
		SPIN_DELAY();
	}
	participant(s);
}

/* (seed, workers, parts, granules): the launched workers, the claims, the granules, the granules not visited exactly once, the claims out of protocol, the longest claim, the length of the last claim */
Datum
sift_test_morsel_par(PG_FUNCTION_ARGS)
{
	const int	workers = PG_GETARG_INT32(1);
	const uint32 parts = PG_GETARG_INT32(2),
				granules = PG_GETARG_INT32(3);
	const Size	size = shared_size(parts, granules);
	ParallelContext *pcxt = NULL;
	Shared	   *s;
	int			launched = 0;
	int64		wrong = 0;
	TupleDesc	tupdesc;
	Datum		values[7];
	bool		nulls[7] = {false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	check_lane_runs();
	if (workers == 0)
		s = shared_init(palloc(size), parts, granules, PG_GETARG_INT64(0), 1);
	else
	{
		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", "sift_morsel_test_worker", workers);
		shm_toc_estimate_chunk(&pcxt->estimator, size);
		shm_toc_estimate_keys(&pcxt->estimator, 1);
		InitializeParallelDSM(pcxt);
		if (pcxt->seg == NULL)
			elog(ERROR, "no shared memory for the parallel test");
		s = shared_init(shm_toc_allocate(pcxt->toc, size), parts, granules, PG_GETARG_INT64(0), workers + 1);
		shm_toc_insert(pcxt->toc, KEY_SHARED, s);
		LaunchParallelWorkers(pcxt);
		launched = pcxt->nworkers_launched;
		while (pg_atomic_read_u32(&s->arrived) < launched)
		{
			CHECK_FOR_INTERRUPTS();
			SPIN_DELAY();
		}
		pg_atomic_write_u32(&s->go, 1);
	}
	participant(s);
	if (pcxt)
		WaitForParallelWorkersToFinish(pcxt);
	for (uint32 g = 0; g < s->total; g++)
		wrong += pg_atomic_read_u32(&visits_of(s)[g]) != 1;
	values[0] = Int32GetDatum(launched);
	values[1] = Int64GetDatum((int64) pg_atomic_read_u64(&s->claims));
	values[2] = Int64GetDatum(s->total);
	values[3] = Int64GetDatum(wrong);
	values[4] = Int64GetDatum((int64) pg_atomic_read_u64(&s->bad_claims));
	values[5] = Int32GetDatum((int32) pg_atomic_read_u32(&s->max_run));
	values[6] = Int32GetDatum((int32) pg_atomic_read_u32(&s->tail_run));
	if (pcxt)
	{
		DestroyParallelContext(pcxt);
		ExitParallelMode();
	}
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}

static uint64
lane_work_sum(const SiftMorselQueue *q, const uint32 *sizes, const uint64 *weights, uint32 n_parts, uint32 lo, uint32 hi)
{
	uint64		sum = 0;

	for (uint32 p = 0; p < n_parts; p++)
	{
		const uint32 ps = q->part_start[p];
		const uint32 pe = ps + sizes[p];
		const uint32 ov_lo = Max(lo, ps);
		const uint32 ov_hi = Min(hi, pe);

		if (ov_lo < ov_hi && sizes[p] > 0)
		{
			const uint64 pw = weights[p] > 0 ? weights[p] : (uint64) sizes[p];

			sum += (uint64) ((double) pw * (double) (ov_hi - ov_lo) / (double) sizes[p] + 0.5);
		}
	}
	return sum;
}

Datum
sift_test_morsel_weighted(PG_FUNCTION_ARGS)
{
	const int	workers = PG_GETARG_INT32(0);
	ArrayType  *g_arr = PG_GETARG_ARRAYTYPE_P(1);
	ArrayType  *w_arr = PG_GETARG_ARRAYTYPE_P(2);
	Datum	   *gd,
			   *wd;
	bool	   *gn,
			   *wn;
	int			ng = 0,
				nw = 0;
	uint32	   *sizes;
	uint64	   *weights;
	uint32		total = 0;
	Size		size;
	ParallelContext *pcxt = NULL;
	Shared	   *s;
	SiftMorselQueue *q;
	int			launched = 0;
	int64		wrong = 0;
	uint64		min_lw = UINT64_MAX,
				max_lw = 0;
	uint32		first_lane_g = 0;
	TupleDesc	tupdesc;
	Datum		values[8];
	bool		nulls[8] = {false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	deconstruct_array(g_arr, INT4OID, sizeof(int32), true, TYPALIGN_INT, &gd, &gn, &ng);
	deconstruct_array(w_arr, INT8OID, sizeof(int64), true, TYPALIGN_DOUBLE, &wd, &wn, &nw);
	if (ng <= 0 || ng != nw)
		elog(ERROR, "granules and weights must have the same positive length");
	sizes = palloc(sizeof(uint32) * ng);
	weights = palloc(sizeof(uint64) * ng);
	for (int i = 0; i < ng; i++)
	{
		sizes[i] = gn[i] ? 0 : (uint32) Max(DatumGetInt32(gd[i]), 0);
		weights[i] = wn[i] ? 0 : (uint64) Max(DatumGetInt64(wd[i]), (int64) 0);
		total += sizes[i];
	}
	size = shared_size((uint32) ng, total);
	if (workers == 0)
		s = (Shared *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, palloc(size));
	else
	{
		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", "sift_morsel_test_worker", workers);
		shm_toc_estimate_chunk(&pcxt->estimator, size);
		shm_toc_estimate_keys(&pcxt->estimator, 1);
		InitializeParallelDSM(pcxt);
		if (pcxt->seg == NULL)
			elog(ERROR, "no shared memory for the parallel test");
		s = (Shared *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, shm_toc_allocate(pcxt->toc, size));
		shm_toc_insert(pcxt->toc, KEY_SHARED, s);
	}
	memset(s, 0, offsetof(Shared, sizes));
	s->parts = (uint32) ng;
	s->total = total;
	s->participants = (uint32) (workers + 1);
	s->weighted = true;
	memcpy(s->sizes, sizes, sizeof(uint32) * ng);
	pg_atomic_init_u32(&s->arrived, 0);
	pg_atomic_init_u32(&s->go, 0);
	pg_atomic_init_u64(&s->claims, 0);
	pg_atomic_init_u64(&s->local_claims, 0);
	pg_atomic_init_u64(&s->stolen_claims, 0);
	pg_atomic_init_u64(&s->bad_claims, 0);
	pg_atomic_init_u32(&s->max_run, 0);
	pg_atomic_init_u32(&s->tail_run, 0);
	q = queue_of(s);
	sift_morsel_init_weighted(q, (uint32) ng, sizes, weights, (uint32) (workers + 1));
	for (uint32 g = 0; g < total; g++)
		pg_atomic_init_u32(&visits_of(s)[g], 0);
	first_lane_g = q->lanes[0].end - pg_atomic_read_u32(&q->lanes[0].cursor);
	for (uint32 l = 0; l < q->n_lanes; l++)
	{
		const uint32 lo = pg_atomic_read_u32(&q->lanes[l].cursor);
		const uint32 hi = q->lanes[l].end;
		const uint64 lw = lane_work_sum(q, sizes, weights, (uint32) ng, lo, hi);

		if (lo < hi && lw < min_lw)
			min_lw = lw;
		if (lw > max_lw)
			max_lw = lw;
	}
	if (min_lw == UINT64_MAX)
		min_lw = 0;
	if (pcxt != NULL)
	{
		LaunchParallelWorkers(pcxt);
		launched = pcxt->nworkers_launched;
		while (pg_atomic_read_u32(&s->arrived) < launched)
		{
			CHECK_FOR_INTERRUPTS();
			SPIN_DELAY();
		}
		pg_atomic_write_u32(&s->go, 1);
	}
	participant(s);
	if (pcxt != NULL)
		WaitForParallelWorkersToFinish(pcxt);
	for (uint32 g = 0; g < s->total; g++)
		wrong += pg_atomic_read_u32(&visits_of(s)[g]) != 1;
	values[0] = Int32GetDatum(launched);
	values[1] = Int64GetDatum(s->total);
	values[2] = Int64GetDatum(wrong);
	values[3] = Int64GetDatum((int64) pg_atomic_read_u64(&s->local_claims));
	values[4] = Int64GetDatum((int64) pg_atomic_read_u64(&s->stolen_claims));
	values[5] = Int64GetDatum((int64) min_lw);
	values[6] = Int64GetDatum((int64) max_lw);
	values[7] = Int32GetDatum((int32) first_lane_g);
	if (pcxt != NULL)
	{
		DestroyParallelContext(pcxt);
		ExitParallelMode();
	}
	pfree(sizes);
	pfree(weights);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}

#endif							/* SIFT_TESTING */
