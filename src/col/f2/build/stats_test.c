/*
 * col/f2/build/stats_test.c - test-only telemetry of the most recent Format 2 CREATE INDEX of the backend (serial or parallel): its staging, spill, merge and sampling counters.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "col/f2/build/par.h"
#include "col/f2/build/stage.h"
#include "col/f2/lookup/build.h"
#include "core/f2/progress.h"
#include "core/host.h"

typedef struct BuildStats
{
	int64		ambuild_temp_bytes;
	int64		ambuild_temp_files;
	int32		partitions;
	int32		parts_written;
	int32		workers_launched;
	int64		peak_stage_bytes;
	int64		spilled_slices;
	int64		buf_file_seeks;
	int64		chunks_encoded;
	int64		chunks_decoded;
	int64		evictions;
	int64		reduce_passes;
	bool		sample_monotonic;
	int32		first_claim;
} BuildStats;

static BuildStats last_build_stats;
static int64 unique_stats[4];

bool sift_f2_stage_in_validation;

SiftF2StageStats *sift_f2_stage_stats_cur = NULL;
int			sift_test_derived_entity_batches = 0;

void
sift_f2_build_stats_reset(void)
{
	memset(&last_build_stats, 0, sizeof(last_build_stats));
	memset(unique_stats, 0, sizeof(unique_stats));
	sift_f2_stage_in_validation = false;
	sift_f2_stage_stats_cur = NULL;
	sift_test_derived_entity_batches = 0;
}

void
sift_f2_build_stats_monotonic(void)
{
	last_build_stats.sample_monotonic = true;
}

static int64
stat_of(const pg_atomic_uint64 *v)
{
	return (int64) pg_atomic_read_u64(unconstify(pg_atomic_uint64 *, v));
}

static void
set_unique_stats(const SiftF2StageStats *stage, bool failed)
{
	unique_stats[0] = stat_of(&stage->validation_payload_bytes_decoded);
	unique_stats[1] = stat_of(&stage->validation_temp_bytes);
	unique_stats[2] = stat_of(&stage->write_payload_rows);
	unique_stats[3] = failed ? stat_of(&stage->stream_parts_written) : 0;
}

void
sift_f2_build_unique_stats_error(const SiftF2StageStats *stage)
{
	set_unique_stats(stage, true);
}

PG_FUNCTION_INFO_V1(sift_test_build_unique_stats);

Datum
sift_test_build_unique_stats(PG_FUNCTION_ARGS)
{
	TupleDesc desc;
	Datum values[lengthof(unique_stats)];
	bool nulls[lengthof(unique_stats)] = {false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	for (int i = 0; i < lengthof(unique_stats); i++)
		values[i] = Int64GetDatum(unique_stats[i]);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, values, nulls)));
}

void
sift_f2_build_set_derived_parts(int32 partitions, int32 parts_written)
{
	last_build_stats.partitions = partitions;
	last_build_stats.parts_written = parts_written;
}

void
sift_f2_build_add_derived_temp(uint64 bytes)
{
	last_build_stats.ambuild_temp_bytes += bytes;
	last_build_stats.ambuild_temp_files++;
}

void
sift_f2_build_set_derived_workers(int32 workers_launched)
{
	last_build_stats.workers_launched = workers_launched;
}

void
sift_f2_build_set_stats(const SiftF2StageStats *stage, int32 partitions, int32 parts_written, int32 workers_launched)
{
	set_unique_stats(stage, false);
	last_build_stats.ambuild_temp_bytes = stat_of(&stage->temp_bytes);
	last_build_stats.ambuild_temp_files = stat_of(&stage->temp_files);
	last_build_stats.partitions = partitions;
	last_build_stats.parts_written = parts_written;
	last_build_stats.workers_launched = workers_launched;
	last_build_stats.peak_stage_bytes = stat_of(&stage->peak_bytes);
	last_build_stats.spilled_slices = stat_of(&stage->spilled_slices);
	last_build_stats.buf_file_seeks = stat_of(&stage->buf_file_seeks);
	last_build_stats.chunks_encoded = stat_of(&stage->chunks_encoded);
	last_build_stats.chunks_decoded = stat_of(&stage->chunks_decoded);
	last_build_stats.evictions = stat_of(&stage->evictions);
	last_build_stats.reduce_passes = stat_of(&stage->reduce_passes);
	last_build_stats.first_claim = (int32) stat_of(&stage->first_claim);
}

PG_FUNCTION_INFO_V1(sift_test_build_stats);

Datum
sift_test_build_stats(PG_FUNCTION_ARGS)
{
	const BuildStats *s = &last_build_stats;
	TupleDesc	desc;
	Datum		values[14];
	bool		nulls[14] = {false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	values[0] = Int64GetDatum(s->ambuild_temp_bytes);
	values[1] = Int64GetDatum(s->ambuild_temp_files);
	values[2] = Int32GetDatum(s->partitions);
	values[3] = Int32GetDatum(s->parts_written);
	values[4] = Int32GetDatum(s->workers_launched);
	values[5] = Int64GetDatum(s->peak_stage_bytes);
	values[6] = Int64GetDatum(s->spilled_slices);
	values[7] = Int64GetDatum(s->buf_file_seeks);
	values[8] = Int64GetDatum(s->chunks_encoded);
	values[9] = Int64GetDatum(s->chunks_decoded);
	values[10] = Int64GetDatum(s->evictions);
	values[11] = Int64GetDatum(s->reduce_passes);
	values[12] = BoolGetDatum(s->sample_monotonic);
	values[13] = Int32GetDatum(s->first_claim);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, values, nulls)));
}

#endif							/* SIFT_TESTING */
