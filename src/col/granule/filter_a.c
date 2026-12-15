/*
 * col/granule/filter_a.c - the filters of a granule as a worker thread runs them: each takes the arena and the error of the call (core/par/arena.h), and answers false, with the error filled, for a
 * damaged chunk or an arena that is full. The caller rewinds the arena between granules; a memo of strings (col/granule/cfilt/str_simd.h) lives in it and is zeroed with it.
 */
#include "postgres.h"

#ifdef SIFT_TESTING
#include "funcapi.h"
#include "port/atomics.h"
#include "core/shm/dsmreg.h"
#include "core/sift.h"
#endif

#include "col/granule/cfilt/cc.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/granule/filter.h"

bool
sift_cf_cc_filter_a(SiftArena *a, SiftErr *err, const SiftCc *cc, const SiftCfTest *t, uint64 *dense, bool *handled)
{
	SIFT_ARENA_TRY(a, err)
		*handled = sift_cf_cc_filter(cc, t, dense);
	SIFT_ARENA_END
}

bool
sift_cfstr_bits_live_a(SiftArena *a, SiftErr *err, SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense, bool *handled)
{
	SIFT_ARENA_TRY(a, err)
		*handled = sift_cfstr_bits_live_in(m, cp, c, dense_live, live_nn, dense);
	SIFT_ARENA_END
}

bool
sift_granule_filter_compressed_live_a(SiftArena *a, SiftErr *err, SiftStrMemo *memo, const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, SiftCfiltResult *res)
{
	SIFT_ARENA_TRY(a, err)
		*res = sift_granule_filter_in(memo, v, cp, live, out_mask);
	SIFT_ARENA_END
}

#ifdef SIFT_TESTING
typedef struct SiftCfiltShm
{
	pg_atomic_uint64 v[SIFT_CFSTAT_COUNT];
} SiftCfiltShm;

static SiftCfiltShm *cfilt_shm;
static bool cfilt_shm_tried;

static void
cfilt_shm_init(SIFT_DSM_INIT_ARGS)
{
	SiftCfiltShm *s = ptr;

	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++)
		pg_atomic_init_u64(&s->v[i], 0);
}

static void
cfilt_shm_hook(SiftCfiltStatId id, uint64 delta)
{
	if (cfilt_shm != NULL && (uint32) id < SIFT_CFSTAT_COUNT)
		pg_atomic_fetch_add_u64(&cfilt_shm->v[id], delta);
}

void
sift_cfilt_shm_ensure(void)
{
	if (cfilt_shm != NULL || cfilt_shm_tried || sift_arena_scoped())
		return;
	cfilt_shm_tried = true;
	cfilt_shm = sift_dsm_try("sift_cfilt_test_1", sizeof(SiftCfiltShm), cfilt_shm_init);
	if (cfilt_shm != NULL)
		sift_cfilt_stat_set_hook(cfilt_shm_hook);
}

PG_FUNCTION_INFO_V1(sift_test_cfilt_stats);

Datum
sift_test_cfilt_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	uint64		loc[SIFT_CFSTAT_COUNT];
	Datum		vals[SIFT_CFSTAT_COUNT];
	bool		isnull[SIFT_CFSTAT_COUNT] = {false};
	TupleDesc	tupdesc;

	sift_cfilt_shm_ensure();
	sift_cfilt_stat_read_local(loc, reset);
	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++)
	{
		uint64		v = loc[i];

		if (cfilt_shm != NULL)
			v += reset ? pg_atomic_exchange_u64(&cfilt_shm->v[i], 0) : pg_atomic_read_u64(&cfilt_shm->v[i]);
		vals[i] = Int64GetDatum((int64) v);
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}
#endif							/* SIFT_TESTING */
