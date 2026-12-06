/*
 * col/cache_stats.c - sift.cache_stats(): what the shared memory pools (core/shm/budget.h) and the caches of this backend (core/cachebudget.h) hold, and how often a read found
 * what it looked for there. Only a member of pg_read_all_stats reads the pools; the caches of the backend are the caller's own.
 */
#include "postgres.h"

#include "catalog/pg_type.h"
#include "funcapi.h"
#include "utils/builtins.h"

#include "core/cachebudget.h"
#include "core/inspect.h"
#include "core/shm/budget.h"
#include "core/shm/manifest.h"
#include "core/sql/api.h"
#include "col/dictshm/dictshm.h"
#include "core/shm/dsmreg.h"
#include "col/leafshm.h"

PG_FUNCTION_INFO_V1(sift_cache_stats);

#define NCOLS	8

static const Oid cache_types[NCOLS] = {TEXTOID, TEXTOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID};

typedef struct CacheRow
{
	const char *scope;
	const char *name;
	bool		counted;
	uint64		hits;
	uint64		misses;
	uint64		evictions;
	bool		sized;
	uint64		bytes_used;
	uint64		bytes_budget;
	bool		standby;
	uint64		standby_bypassed;
} CacheRow;

static void
put_row(ReturnSetInfo *rsi, const CacheRow *r)
{
	Datum		v[NCOLS] = {
		CStringGetTextDatum(r->scope), CStringGetTextDatum(r->name), Int64GetDatum((int64) r->hits), Int64GetDatum((int64) r->misses),
		Int64GetDatum((int64) r->evictions), Int64GetDatum((int64) r->bytes_used), Int64GetDatum((int64) r->bytes_budget), Int64GetDatum((int64) r->standby_bypassed)
	};
	bool		nulls[NCOLS] = {false, false, !r->counted, !r->counted, false, !r->sized, false, !r->standby};

	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
}

/* the reads of a pool that found what they looked for and that did not: the pins of the manifest snapshots, the reads of the dictionary and leaf rings */
static void
pool_counts(SiftShmPoolId pool, CacheRow *r)
{
	SiftShmStat st = {0};

	if (pool == SIFT_SHM_MANIFEST)
		sift_shm_manifest_pin_totals(&r->hits, &r->misses);
	else if (pool == SIFT_SHM_COL_DICT ? sift_dictshm_stat(&st) : sift_col_leafshm_stat(&st))
	{
		r->hits = (uint64) st.hits;
		r->misses = (uint64) st.misses;
	}
}

static void
shared_rows(ReturnSetInfo *rsi)
{
	for (int pool = 0; pool < SIFT_SHM_NPOOL; pool++)
	{
		SiftShmPoolStat st;
		CacheRow	r = {.scope = "shared",.name = sift_shm_pool_name(pool),.counted = true,.sized = true,.standby = true};

		sift_shm_pool_stat(pool, &st);
		pool_counts(pool, &r);
		r.evictions = st.evictions;
		r.bytes_used = st.used_bytes;
		r.bytes_budget = st.limit_bytes;
		r.standby_bypassed = st.standby_bypassed;
		put_row(rsi, &r);
	}
}

/* the caches this backend has made, in the order it made them: one that the backend has not used yet has no row */
static void
backend_rows(ReturnSetInfo *rsi)
{
	const SiftCacheKind *k;
	uint64		evicted;

	for (int i = 0; (k = sift_cache_kind_at(i, &evicted)) != NULL; i++)
	{
		CacheRow	r = {.scope = "backend",.name = k->name,.counted = k->counts != NULL,.evictions = evicted,.sized = k->bytes != NULL,
		.bytes_budget = sift_cache_limit_bytes()};

		if (r.counted)
			r.hits = k->counts->hits, r.misses = k->counts->misses;
		if (r.sized)
			r.bytes_used = k->bytes(k->ctx);
		put_row(rsi, &r);
	}
}

Datum
sift_cache_stats(PG_FUNCTION_ARGS)
{
	const char *scope = text_to_cstring(PG_GETARG_TEXT_PP(0));
	bool		all = strcmp(scope, "all") == 0;
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	bool		shared = all || strcmp(scope, "shared") == 0;
	bool		backend = all || strcmp(scope, "backend") == 0;

	if (!shared && !backend)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift.cache_stats: scope must be 'all', 'shared' or 'backend', not \"%s\"", scope)));
	if (!all && shared)
		sift_require_stats_reader("sift.cache_stats('shared')");
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, cache_types, NCOLS, NCOLS);
	if (shared && sift_may_read_stats())
		shared_rows(rsi);
	if (backend)
		backend_rows(rsi);
	return (Datum) 0;
}
