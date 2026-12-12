/*
 * col/f2/scope/stats_test.c - test-only telemetry of the scope summaries this backend built and refreshed (scope.h SIFT_SCOPE_NOTE): the counters of the builders summed over the
 * serial builds and refreshes, the refreshes by mode, the overlays that served without a rewrite, the validation passes of concurrent builds, and the mode of the last one.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "utils/builtins.h"

#include "col/f2/scope/scope.h"
#include "core/host.h"

typedef struct ScopeTestStats
{
	SiftScopeBuildStats build;
	SiftF2ScopeRefreshes base;	/* sift_f2_scope_refreshes at the last reset */
	int64		overlay_skipped;
	int64		validated_calls;
	int64		qual_calls;
	const char *last_mode;
} ScopeTestStats;

SiftScopeBuildStats sift_f2_scope_last_build;

static ScopeTestStats totals = {.last_mode = "none"};

static void
add_build(SiftScopeBuildStats *to, const SiftScopeBuildStats *s)
{
	to->granules += s->granules;
	to->skipped += s->skipped;
	to->pure += s->pure;
	to->impure += s->impure;
	to->cube_reads += s->cube_reads;
	to->tail_reads += s->tail_reads;
	to->route_granules += s->route_granules;
	to->row_decodes += s->row_decodes;
	to->l1_flushes += s->l1_flushes;
	to->evictions += s->evictions;
	to->l2_spills += s->l2_spills;
	to->l2_spill_bytes += s->l2_spill_bytes;
	to->runs += s->runs;
	to->peak_live = Max(to->peak_live, s->peak_live);
}

void
sift_f2_scope_note(const char *mode, bool built)
{
	if (built)
		add_build(&totals.build, &sift_f2_scope_last_build);
	memset(&sift_f2_scope_last_build, 0, sizeof(sift_f2_scope_last_build));
	if (strcmp(mode, "overlay_skipped") == 0)
		totals.overlay_skipped++;
	totals.last_mode = mode;
}

void
sift_f2_scope_note_validated(void)
{
	totals.validated_calls++;
}

void
sift_f2_scope_note_qual(void)
{
	totals.qual_calls++;
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_build_stats);

/* (reset): the totals since the last reset, which a true reset starts again after reading */
Datum
sift_test_f2_scope_build_stats(PG_FUNCTION_ARGS)
{
	const SiftScopeBuildStats *b = &totals.build;
	const SiftF2ScopeRefreshes *r = &sift_f2_scope_refreshes;
	TupleDesc	desc;
	Datum		v[24];
	bool		nulls[24] = {false};
	HeapTuple	tup;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	v[0] = Int64GetDatum((int64) b->granules);
	v[1] = Int64GetDatum((int64) b->skipped);
	v[2] = Int64GetDatum((int64) b->pure);
	v[3] = Int64GetDatum((int64) b->impure);
	v[4] = Int64GetDatum((int64) b->cube_reads);
	v[5] = Int64GetDatum((int64) b->tail_reads);
	v[6] = Int64GetDatum((int64) b->route_granules);
	v[7] = Int64GetDatum((int64) b->row_decodes);
	v[8] = Int64GetDatum((int64) b->l1_flushes);
	v[9] = Int64GetDatum((int64) b->evictions);
	v[10] = Int64GetDatum((int64) b->l2_spills);
	v[11] = Int64GetDatum((int64) b->l2_spill_bytes);
	v[12] = Int64GetDatum((int64) b->peak_live);
	v[13] = Int32GetDatum(r->full - totals.base.full);
	v[14] = Int32GetDatum(r->parts - totals.base.parts);
	v[15] = Int32GetDatum(r->dirty - totals.base.dirty);
	v[16] = Int32GetDatum(r->combined - totals.base.combined);
	v[17] = Int64GetDatum(totals.overlay_skipped);
	v[18] = Int64GetDatum(totals.validated_calls);
	v[19] = CStringGetTextDatum(totals.last_mode);
	v[20] = Int32GetDatum(r->fused_sources);
	v[21] = Int64GetDatum(r->merge_peak_bytes);
	v[22] = Int64GetDatum((int64) b->runs);
	v[23] = Int64GetDatum(totals.qual_calls);
	tup = heap_form_tuple(desc, v, nulls);
	if (PG_GETARG_BOOL(0))
		totals = (ScopeTestStats) {.base = sift_f2_scope_refreshes,.last_mode = "none"};
	PG_RETURN_DATUM(HeapTupleGetDatum(tup));
}

#endif							/* SIFT_TESTING */
