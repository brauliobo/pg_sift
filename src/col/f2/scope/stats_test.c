/*
 * col/f2/scope/stats_test.c - test-only telemetry of the scope summaries this backend built and refreshed (scope.h SIFT_SCOPE_NOTE): the counters of the builders summed over the
 * serial builds and refreshes, the refreshes by mode, the overlays that served without a rewrite, the validation passes of concurrent builds, the mode of the last one, and the
 * per-refresh breakdown (full_builds including internal cube rebuilds, rebuild_reason, decoded_rows_by_partition, metadata_swaps, folded_rows_applied, rebuilt_partitions,
 * dirty_keys, dirty_members, lineage_events_replayed, parallel_workers_launched).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "funcapi.h"
#include "lib/stringinfo.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"

#include "col/f2/compact/compact.h"
#include "access/table.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/derived/derived.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/scope.h"
#include "col/f2/test_int.h"
#include "core/catname.h"
#include "core/horizon.h"
#include "core/host.h"

#define SCOPE_PART_DECODE_CAP 256

typedef struct ScopePartDecode
{
	uint64		part_id;
	int64		rows;
} ScopePartDecode;

typedef struct ScopeRefreshTelemetry
{
	int64		full_builds;
	const char *rebuild_reason;
	const char *pending_reason;
	ScopePartDecode part_decodes[SCOPE_PART_DECODE_CAP];
	int			npart_decodes;
	int64		part_decodes_overflow;
	int64		metadata_swaps;
	int64		folded_rows_applied;
	int64		rebuilt_partitions;
	int64		dirty_keys;
	int64		dirty_members;
	int64		lineage_events_replayed;
	int64		parallel_workers_launched;
	int64		exact_posting_hit_granules;
	int64		granules_after_part_expand;
	int64		granules_after_key_expand;
	int64		em_repair_rows;
} ScopeRefreshTelemetry;

typedef struct ScopeTestStats
{
	SiftScopeBuildStats build;
	SiftF2ScopeRefreshes base;	/* sift_f2_scope_refreshes at the last reset */
	int64		overlay_skipped;
	int64		validated_calls;
	int64		qual_calls;
	int64		map_sort_puts;
	int64		physical_granule_visits;
	const char *last_mode;
} ScopeTestStats;

SiftScopeBuildStats sift_f2_scope_last_build;

static ScopeTestStats totals = {.last_mode = "none"};
static ScopeRefreshTelemetry refresh_totals = {.rebuild_reason = "none"};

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
	{
		if (sift_f2_scope_last_build.internal_full_rebuilds > 0)
		{
			refresh_totals.full_builds += (int64) sift_f2_scope_last_build.internal_full_rebuilds;
			if (sift_f2_scope_last_build.internal_rebuild_reason != NULL)
				refresh_totals.rebuild_reason = sift_f2_scope_last_build.internal_rebuild_reason;
			sift_f2_scope_refreshes.full++;
			if (strcmp(mode, "parts") == 0 && sift_f2_scope_refreshes.parts > 0)
				sift_f2_scope_refreshes.parts--;
			else if (strcmp(mode, "combined") == 0 && sift_f2_scope_refreshes.combined > 0)
				sift_f2_scope_refreshes.combined--;
			mode = "full";
		}
		add_build(&totals.build, &sift_f2_scope_last_build);
		refresh_totals.exact_posting_hit_granules += (int64) sift_f2_scope_last_build.exact_posting_hit_granules;
		refresh_totals.granules_after_part_expand += (int64) sift_f2_scope_last_build.granules_after_part_expand;
		refresh_totals.granules_after_key_expand += (int64) sift_f2_scope_last_build.granules_after_key_expand;
		refresh_totals.em_repair_rows += (int64) sift_f2_scope_last_build.em_repair_rows;
	}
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

void
sift_f2_scope_note_fallback_reason(const char *reason)
{
	if (reason != NULL && strcmp(reason, "write_fallback") == 0 && refresh_totals.pending_reason != NULL)
		return;
	refresh_totals.pending_reason = reason;
}

void
sift_f2_scope_note_full_build(const char *reason)
{
	refresh_totals.full_builds++;
	if (refresh_totals.pending_reason != NULL)
	{
		refresh_totals.rebuild_reason = refresh_totals.pending_reason;
		refresh_totals.pending_reason = NULL;
	}
	else if (reason != NULL)
		refresh_totals.rebuild_reason = reason;
	else
		refresh_totals.rebuild_reason = "full";
}

void
sift_f2_scope_note_decoded(uint64 part_id, uint64 nrows)
{
	if (nrows == 0)
		return;
	for (int i = 0; i < refresh_totals.npart_decodes; i++)
	{
		if (refresh_totals.part_decodes[i].part_id == part_id)
		{
			refresh_totals.part_decodes[i].rows += (int64) nrows;
			return;
		}
	}
	if (refresh_totals.npart_decodes < SCOPE_PART_DECODE_CAP)
	{
		refresh_totals.part_decodes[refresh_totals.npart_decodes++] = (ScopePartDecode) {
			.part_id = part_id,
			.rows = (int64) nrows
		};
	}
	else
		refresh_totals.part_decodes_overflow += (int64) nrows;
}

void
sift_f2_scope_note_metadata_swap(void)
{
	refresh_totals.metadata_swaps++;
}

void
sift_f2_scope_note_folded_rows(uint64 nrows)
{
	refresh_totals.folded_rows_applied += (int64) nrows;
}

void
sift_f2_scope_note_rebuilt_partitions(uint64 nparts)
{
	refresh_totals.rebuilt_partitions += (int64) nparts;
}

uint64
sift_f2_scope_decoded_partition_count(void)
{
	return (uint64) refresh_totals.npart_decodes;
}

void
sift_f2_scope_note_dirty(uint64 nkeys, uint64 nmembers)
{
	refresh_totals.dirty_keys += (int64) nkeys;
	refresh_totals.dirty_members += (int64) nmembers;
}

void
sift_f2_scope_note_lineage_replay(uint64 nevents)
{
	refresh_totals.lineage_events_replayed += (int64) nevents;
}

void
sift_f2_scope_note_par_workers(int nworkers)
{
	if (nworkers > 0)
		refresh_totals.parallel_workers_launched += (int64) nworkers;
}

void
sift_f2_scope_note_map_sort_put(void)
{
	totals.map_sort_puts++;
}

void
sift_f2_scope_note_granule_visits(uint64 n)
{
	totals.physical_granule_visits += (int64) n;
}

static int
cmp_part_decode(const void *a, const void *b)
{
	const ScopePartDecode *x = (const ScopePartDecode *) a;
	const ScopePartDecode *y = (const ScopePartDecode *) b;

	return x->part_id < y->part_id ? -1 : x->part_id > y->part_id;
}

static Datum
format_decoded_by_partition(void)
{
	ScopePartDecode sorted[SCOPE_PART_DECODE_CAP];
	StringInfoData out;
	bool		first = true;

	initStringInfo(&out);
	appendStringInfoChar(&out, '{');
	if (refresh_totals.npart_decodes > 0)
	{
		memcpy(sorted, refresh_totals.part_decodes, (Size) refresh_totals.npart_decodes * sizeof(ScopePartDecode));
		qsort(sorted, (Size) refresh_totals.npart_decodes, sizeof(ScopePartDecode), cmp_part_decode);
		for (int i = 0; i < refresh_totals.npart_decodes; i++)
		{
			if (!first)
				appendStringInfoChar(&out, ',');
			first = false;
			appendStringInfo(&out, "\"%llu\":%lld",
							 (unsigned long long) sorted[i].part_id,
							 (long long) sorted[i].rows);
		}
	}
	if (refresh_totals.part_decodes_overflow > 0)
	{
		if (!first)
			appendStringInfoChar(&out, ',');
		appendStringInfo(&out, "\"overflow\":%lld",
						 (long long) refresh_totals.part_decodes_overflow);
	}
	appendStringInfoChar(&out, '}');
	return DirectFunctionCall1(jsonb_in, CStringGetDatum(out.data));
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_build_stats);

/* (reset): the totals since the last reset, which a true reset starts again after reading */
Datum
sift_test_f2_scope_build_stats(PG_FUNCTION_ARGS)
{
	const SiftScopeBuildStats *b = &totals.build;
	const SiftF2ScopeRefreshes *r = &sift_f2_scope_refreshes;
	TupleDesc	desc;
	Datum		v[25];
	bool		nulls[25] = {false};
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
	v[24] = Int64GetDatum(totals.physical_granule_visits);
	tup = heap_form_tuple(desc, v, nulls);
	if (PG_GETARG_BOOL(0))
		totals = (ScopeTestStats) {.base = sift_f2_scope_refreshes,.last_mode = "none"};
	PG_RETURN_DATUM(HeapTupleGetDatum(tup));
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_refresh_stats);

/* (reset): refresh telemetry since the last reset, resetting after reading when true */
Datum
sift_test_f2_scope_refresh_stats(PG_FUNCTION_ARGS)
{
	TupleDesc	desc;
	Datum		v[14];
	bool		nulls[14] = {false};
	HeapTuple	tup;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	v[0] = Int64GetDatum(refresh_totals.full_builds);
	v[1] = CStringGetTextDatum(refresh_totals.rebuild_reason != NULL ? refresh_totals.rebuild_reason : "none");
	v[2] = format_decoded_by_partition();
	v[3] = Int64GetDatum(refresh_totals.metadata_swaps);
	v[4] = Int64GetDatum(refresh_totals.folded_rows_applied);
	v[5] = Int64GetDatum(refresh_totals.rebuilt_partitions);
	v[6] = Int64GetDatum(refresh_totals.dirty_keys);
	v[7] = Int64GetDatum(refresh_totals.dirty_members);
	v[8] = Int64GetDatum(refresh_totals.lineage_events_replayed);
	v[9] = Int64GetDatum(refresh_totals.parallel_workers_launched);
	v[10] = Int64GetDatum(refresh_totals.exact_posting_hit_granules);
	v[11] = Int64GetDatum(refresh_totals.granules_after_part_expand);
	v[12] = Int64GetDatum(refresh_totals.granules_after_key_expand);
	v[13] = Int64GetDatum(refresh_totals.em_repair_rows);
	tup = heap_form_tuple(desc, v, nulls);
	if (PG_GETARG_BOOL(0))
		refresh_totals = (ScopeRefreshTelemetry) {.rebuild_reason = "none"};
	PG_RETURN_DATUM(HeapTupleGetDatum(tup));
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_drop_lineage);

/* (rel, part_id): drop shared-memory compaction bridge lineage entries for one base partition */
Datum
sift_test_f2_scope_drop_lineage(PG_FUNCTION_ARGS)
{
	Oid			relid = PG_GETARG_OID(0);
	uint64		part_id = (uint64) PG_GETARG_INT64(1);
	Relation	rel = relation_open(sift_rel_must_exist(relid), AccessShareLock);
	int			dropped = sift_f2s_bridge_drop_part(rel, part_id);

	relation_close(rel, AccessShareLock);
	PG_RETURN_INT32(dropped);
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_compact_bridged);

/* (index, part_id, key_lo, gens): compact parts on one partition with bridge lineage publishing enabled */
Datum
sift_test_f2_scope_compact_bridged(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);
	ArrayType  *a = PG_GETARG_ARRAYTYPE_P(3);
	int			ng = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
	uint64	   *gens = palloc(Max(ng, 1) * sizeof(*gens));
	uint8		lo[SIFT_BOUND_BYTES];
	SiftCompactResult res;
	bool		done;

	memcpy(gens, ARR_DATA_PTR(a), (Size) ng * sizeof(*gens));
	done = sift_partition_compact_opts(rel, (uint64) PG_GETARG_INT64(1), f2t_arg_bound(fcinfo, 2, lo),
									   gens, ng, &sift_f2_rel(rel)->spec, sift_f2_rel_cut(sift_f2_rel(rel)),
									   sift_horizon(rel), SIFT_COMPACT_TRY_JOIN, false, false, true, &res);
	pfree(gens);
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_BOOL(done);
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_v3_info);

/* (index, scope_ord): inspect Format 2.3 native ScopeRootV3 sections, unreachable bytes, and compat bit */
Datum
sift_test_f2_scope_v3_info(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	SiftScopeMeta meta = {0};
	TupleDesc	td;
	Datum		v[12];
	bool		nulls[12] = {0};
	uint64		part_local = 0;
	bool		compat_v3 = false;
	HeapTuple	tup;

	bool		opened = false;

	if (rel->rd_rel->relam == sift_catalog()->scope_am)
	{
		Relation	heap = table_open(rel->rd_index->indrelid, AccessShareLock);
		Oid			base_oid = sift_derived_base_oid(heap, RelationGetRelid(rel));
		Relation	base = OidIsValid(base_oid) ? relation_open(base_oid, AccessShareLock) : NULL;

		if (base != NULL)
		{
			const SiftScopeStorage storage = {.base = base, .summaries = rel};

			opened = sift_scope_storage_open(&storage, PG_GETARG_INT32(1), &meta, 0);
			relation_close(base, AccessShareLock);
		}
		table_close(heap, AccessShareLock);
	}
	else
		opened = sift_f2s_object(rel, PG_GETARG_INT32(1), &meta, 0);
	if (!opened)
	{
		relation_close(rel, AccessShareLock);
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND),
						errmsg("index \"%s\" has no summary for scope %d",
							   RelationGetRelationName(rel), PG_GETARG_INT32(1))));
	}
	if (RelationGetNumberOfBlocks(rel) > 0 && sift_meta_is_f2(rel))
		compat_v3 = (sift_col_meta_read(rel).common.compat_flags & SIFT_F23_SCOPE_NATIVE) != 0;
	if (sift_scope_is_native_v3(&meta) && meta.hdr.nparts > 0)
	{
		SiftScopePartMapEntry pe;
		uint64		pgen = 0;
		uint32		pgran = 0;

		sift_v3_part_at(&meta, 0, &pe);
		(void) sift_v3_resolve_local(&meta, sift_v3_part_owner_at(&meta, 0),
									 (uint64) pe.base_granule_idx, &pgen, &pgran);
	}
	for (uint32 k = 0; k < meta.hdr.nkeys; k++)
	{
		const SiftScopeL2Root *r = sift_scope_root_at(&meta, k, &(SiftScopeL2Root) {0});

		if ((r->flags & SIFT_L2_PART_LOCAL) != 0)
			part_local++;
	}
	if (get_call_result_type(fcinfo, NULL, &td) != TYPEFUNC_COMPOSITE)
	{
		sift_scope_meta_close(&meta);
		relation_close(rel, AccessShareLock);
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("return type must be a row type")));
	}
	v[0] = Int32GetDatum((int32) meta.hdr.version);
	v[1] = BoolGetDatum(sift_scope_is_native_v3(&meta));
	v[2] = Int64GetDatum((int64) meta.root_v3.npartitions);
	v[3] = Int64GetDatum((int64) meta.root_v3.live_granules);
	v[4] = Int64GetDatum((int64) meta.part_dir.len);
	v[5] = Int64GetDatum((int64) meta.part_cubes.len);
	v[6] = Int64GetDatum((int64) meta.key_part_route.len);
	v[7] = Int64GetDatum((int64) meta.l2.len);
	v[8] = Int64GetDatum((int64) sift_v3_unreachable_bytes(&meta));
	v[9] = Int64GetDatum((int64) part_local);
	v[10] = Int64GetDatum((int64) meta.len);
	v[11] = BoolGetDatum(compat_v3);
	tup = heap_form_tuple(td, v, nulls);
	sift_scope_meta_close(&meta);
	relation_close(rel, AccessShareLock);
	PG_RETURN_DATUM(HeapTupleGetDatum(tup));
}

static Datum
return_int64_row(PG_FUNCTION_ARGS, const int64 *vals, int n)
{
	TupleDesc	desc;
	Datum		v[8];
	bool		nulls[8] = {false};

	SIFT_INVARIANT(n <= 8 && get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	for (int i = 0; i < n; i++)
		v[i] = Int64GetDatum(vals[i]);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, v, nulls)));
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_stream_stats);

/* (reset): Format 2.3 optional stream (0x041E / 0x0421) read/packed telemetry since last reset */
Datum
sift_test_f2_scope_stream_stats(PG_FUNCTION_ARGS)
{
	const int64 vals[6] = {
		sift_f2_scope_opt_stats.dset_stream_reads,
		sift_f2_scope_opt_stats.dset_stream_bytes,
		sift_f2_scope_opt_stats.lazy_group_reads,
		sift_f2_scope_opt_stats.lazy_group_bytes,
		sift_f2_scope_opt_stats.dset_packed_bytes,
		sift_f2_scope_opt_stats.lazy_group_packed_bytes,
	};

	if (PG_GETARG_BOOL(0))
		sift_f2_scope_opt_stats = (SiftScopeOptStreamStats) {0};
	return return_int64_row(fcinfo, vals, 6);
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_map_infer_puts);

/* (reset): map-inference tuplesort entries emitted in this backend since last reset */
Datum
sift_test_f2_scope_map_infer_puts(PG_FUNCTION_ARGS)
{
	const int64 puts = totals.map_sort_puts;

	if (PG_GETARG_BOOL(0))
		totals.map_sort_puts = 0;
	PG_RETURN_INT64(puts);
}

PG_FUNCTION_INFO_V1(sift_test_f2_scope_fanout_stats);

/* (reset): fan-out run & per-member fold telemetry since last reset */
Datum
sift_test_f2_scope_fanout_stats(PG_FUNCTION_ARGS)
{
	TupleDesc	desc;
	Datum		v[2];
	bool		nulls[2] = {false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	v[0] = Int64GetDatum(sift_f2_scope_opt_stats.fanout_folds);
	v[1] = Int64GetDatum(sift_f2_scope_opt_stats.membership_spills);
	if (PG_GETARG_BOOL(0))
	{
		sift_f2_scope_opt_stats.fanout_folds = 0;
		sift_f2_scope_opt_stats.membership_spills = 0;
	}
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, v, nulls)));
}

SiftScopeProjEmTestStats sift_f2_scope_proj_em_stats;

PG_FUNCTION_INFO_V1(sift_test_f2_scope_proj_em_stats);

/* (reset): member-first projection and entity-month liveness/cache telemetry since last reset */
Datum
sift_test_f2_scope_proj_em_stats(PG_FUNCTION_ARGS)
{
	const int64 vals[5] = {
		sift_f2_scope_proj_em_stats.non_member_payload_decodes,
		sift_f2_scope_proj_em_stats.member_first_skips,
		sift_f2_scope_proj_em_stats.em_post_sparse_cube_reads,
		sift_f2_scope_proj_em_stats.em_sparse_drops,
		sift_f2_scope_proj_em_stats.em_slot_cache_hits,
	};

	if (PG_GETARG_BOOL(0))
		sift_f2_scope_proj_em_stats = (SiftScopeProjEmTestStats) {0};
	return return_int64_row(fcinfo, vals, 5);
}

#endif							/* SIFT_TESTING */
