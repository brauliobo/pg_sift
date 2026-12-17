/*
 * col/f2/preagg/stats_test.c - test-only incremental refresh counters for
 * sift_preagg (erased completely in release builds without SIFT_TESTING).
 */
#include "postgres.h"
#include "core/steps.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "utils/builtins.h"

#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/store/store.h"
#include "col/f2/test_int.h"
#include "core/sift.h"

SiftPreaggRefreshStats sift_preagg_refresh_stats;

PG_FUNCTION_INFO_V1(sift_test_f2_preagg_refresh_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_build_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_dir_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_contrib_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_storage_breakdown);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_soa_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_soa_info);
PG_FUNCTION_INFO_V1(sift_test_f2_lookup_plan_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_contrib_tree_state);
PG_FUNCTION_INFO_V1(sift_test_f2_derived_granule_coverage);

Datum
sift_test_return_i64_row(FunctionCallInfo fcinfo, const int64 *vals, int n)
{
	Datum		dvals[16];
	bool		isnull[16] = {false};
	TupleDesc	tupdesc;

	Assert(n <= 16);
	for (int i = 0; i < n; i++)
		dvals[i] = Int64GetDatum(vals[i]);
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, dvals, isnull)));
}

static Datum
return_stats_ptrs(FunctionCallInfo fcinfo, int64 *const *ptrs, int n)
{
	int64		vals[16];

	Assert(n <= 16);
	for (int i = 0; i < n; i++)
		vals[i] = *ptrs[i];
	if (PG_GETARG_BOOL(0))
		for (int i = 0; i < n; i++)
			*ptrs[i] = 0;
	return sift_test_return_i64_row(fcinfo, vals, n);
}

Datum
sift_test_f2_preagg_refresh_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	const int64 vals[8] = {
		snap.base_granules_decoded, snap.summary_granules_reused,
		snap.lookup_exact_matches, snap.summary_only_compaction_merges,
		snap.payload_bytes_written, snap.dep_postings_decoded,
		snap.logical_slices_changed, snap.intermediate_cube_remaps
	};

	if (PG_GETARG_BOOL(0))
		memset(&sift_preagg_refresh_stats, 0, sizeof(sift_preagg_refresh_stats));
	return sift_test_return_i64_row(fcinfo, vals, 8);
}

Datum
sift_test_f2_preagg_build_stats(PG_FUNCTION_ARGS)
{
	int64	   *ptrs[4] = {
		&sift_preagg_refresh_stats.dict_reverse_lookups,
		&sift_preagg_engine_probes,
		&sift_preagg_refresh_stats.pred_measure_decodes_skipped,
		&sift_preagg_refresh_stats.pred_measure_decodes_unnecessary
	};

	return return_stats_ptrs(fcinfo, ptrs, 4);
}

Datum
sift_test_f2_preagg_dir_stats(PG_FUNCTION_ARGS)
{
	int64	   *ptrs[4] = {
		&sift_preagg_refresh_stats.prior_payload_opens,
		&sift_preagg_refresh_stats.base_rows_rescanned,
		&sift_preagg_refresh_stats.payload_bytes_written,
		&sift_preagg_refresh_stats.summary_granules_reused
	};

	return return_stats_ptrs(fcinfo, ptrs, 4);
}

Datum
sift_test_f2_preagg_contrib_stats(PG_FUNCTION_ARGS)
{
	int64	   *ptrs[4] = {
		&sift_preagg_refresh_stats.contrib_children_merged,
		&sift_preagg_refresh_stats.unchanged_payload_bytes_rewritten,
		&sift_preagg_refresh_stats.base_granules_decoded,
		&sift_preagg_refresh_stats.payload_bytes_written
	};

	return return_stats_ptrs(fcinfo, ptrs, 4);
}

typedef struct PreaggBreakdownAgg
{
	int32		parts;
	int64		rows;
	int32		version;
	bool		compressed;
	int64		stored_bytes;
	int64		raw_bytes;
	int64		header_bytes;
	int64		cell_bytes;
	int64		dist_bytes;
} PreaggBreakdownAgg;

static void
accum_preagg_section(Relation rel, const SiftPart *part, uint16 tag, PreaggBreakdownAgg *agg)
{
	const SiftSecDirEntry *sec = sift_part_section(part, tag);
	uint64		raw_len = 0;
	char	   *raw;
	SiftPreaggSecHdr hdr;
	uint64		dist_bytes;
	uint64		cell_bytes = 0;
	uint32		cd_size;

	if (sec == NULL)
		return;
	agg->parts++;
	agg->rows += part->hdr.nrows;
	agg->stored_bytes += (int64) sec->len;
	if (sec->flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED))
		agg->compressed = true;
	raw = sift_part_read_section(rel, part, tag, &raw_len);
	if (raw == NULL || raw_len < sizeof(hdr))
		return;
	SiftPreaggWireLayout layout = sift_preagg_wire_layout_buf(raw, raw_len);

	memcpy(&hdr, raw, sizeof(hdr));
	agg->version = (int32) hdr.version;
	agg->raw_bytes += (int64) raw_len;
	dist_bytes = hdr.dist_off != 0 && hdr.dist_off <= raw_len ? raw_len - hdr.dist_off : 0;
	cd_size = sift_preagg_layout_cube_desc_size(layout);
	for (int k = 0; k < hdr.ncubes; k++)
	{
		SiftPreaggCubeDesc cd;
		uint32		last = 0;

		sift_preagg_layout_cube_desc_unpack(layout, raw + hdr.cubes_off + (uint64) k * cd_size, &cd);
		memcpy(&last, raw + cd.gran_dir_off + (uint64) hdr.ngranules * sizeof(uint32), sizeof(last));
		cell_bytes += !sift_pag_layout_is_byte_dir(layout) ?
			(uint64) last * sift_pag_layout_wire_cell_size(&cd, layout) : (uint64) last;
	}
	agg->dist_bytes += (int64) dist_bytes;
	agg->cell_bytes += (int64) cell_bytes;
	agg->header_bytes += (int64) (raw_len - cell_bytes - dist_bytes);
	pfree(raw);
}

typedef void (*PreaggPartVisitFn) (Relation rel, const SiftPart *part, uint16 tag, int t, void *arg);
typedef void (*PreaggPartEmitFn) (ReturnSetInfo *rsi, const char *name, int t, const void *arg);

static void
visit_part_preagg_tags(Relation rel, const SiftPartDesc *pd, uint32 part_id, PreaggPartVisitFn visit, void *arg)
{
	SiftPart   *part = sift_part_open_desc(rel, pd, part_id);

	visit(rel, part, SEC_PREAGG, 0, arg);
	visit(rel, part, SEC_PREAGG_ROLLUP, 1, arg);
}

void
sift_test_for_each_manifest_part(Relation rel,
								 void (*fn) (Relation rel, uint32 part_id, const SiftPartDesc *pd, void *arg),
								 void *arg)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		int			np = 0;
		SiftPartDesc *pd = sift_manifest_read_parts(rel, &mr.entries[i], &np);
		SIFT_DISJOINT_WALK(part_w, (uint64) np);

		for (int j = 0; j < np; j++)
		{
			SIFT_WALK_STEP(part_w);
			fn(rel, (uint32) mr.entries[i].part_id, &pd[j], arg);
		}
	}
}

typedef struct PreaggSectionVisitCtx
{
	PreaggPartVisitFn visit;
	void	   *arg;
} PreaggSectionVisitCtx;

static void
visit_manifest_preagg_part(Relation rel, uint32 part_id, const SiftPartDesc *pd, void *arg)
{
	PreaggSectionVisitCtx *ctx = arg;

	visit_part_preagg_tags(rel, pd, part_id, ctx->visit, ctx->arg);
}

static Datum
run_preagg_section_srf(FunctionCallInfo fcinfo, PreaggPartVisitFn visit, PreaggPartEmitFn emit, void *arg)
{
	static const char *const names[2] = {"SEC_PREAGG", "SEC_PREAGG_ROLLUP"};
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);

	if (meta.common.am_kind == SIFT_AM_PREAGG)
	{
		SiftDerivedLedger ledger = {0};
		uint32		pid = sift_derived_part_id(rel);

		sift_derived_ledger_read(rel, &meta, &ledger, false);
		for (int i = 0; i < ledger.n; i++)
		{
			SiftDerivedRecord rec;

			sift_derived_get(&ledger, i, &rec);
			if (rec.link.derived_gen != 0)
				visit_part_preagg_tags(rel, &rec.part, pid, visit, arg);
		}
	}
	else
	{
		PreaggSectionVisitCtx ctx = {.visit = visit, .arg = arg};

		sift_test_for_each_manifest_part(rel, visit_manifest_preagg_part, &ctx);
	}
	for (int t = 0; t < 2; t++)
		emit(rsi, names[t], t, arg);
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

static void
emit_srf_datums(ReturnSetInfo *rsi, const Datum *vals, int n)
{
	bool		nulls[12] = {false};

	Assert(n <= 12);
	f2t_srf_put(rsi, (Datum *) vals, nulls);
}

static void
visit_breakdown_part(Relation rel, const SiftPart *part, uint16 tag, int t, void *arg)
{
	accum_preagg_section(rel, part, tag, &((PreaggBreakdownAgg *) arg)[t]);
}

static void
emit_breakdown_row(ReturnSetInfo *rsi, const char *name, int t, const void *arg)
{
	const PreaggBreakdownAgg *a = &((const PreaggBreakdownAgg *) arg)[t];

	if (a->parts == 0)
		return;
	{
		const Datum vals[10] = {
			CStringGetTextDatum(name), Int32GetDatum(a->parts), Int64GetDatum(a->rows),
			Int32GetDatum(a->version), BoolGetDatum(a->compressed), Int64GetDatum(a->stored_bytes),
			Int64GetDatum(a->raw_bytes), Int64GetDatum(a->header_bytes),
			Int64GetDatum(a->cell_bytes), Int64GetDatum(a->dist_bytes)
		};

		emit_srf_datums(rsi, vals, 10);
	}
}

Datum
sift_test_f2_preagg_storage_breakdown(PG_FUNCTION_ARGS)
{
	PreaggBreakdownAgg agg[2] = {{0}};

	return run_preagg_section_srf(fcinfo, visit_breakdown_part, emit_breakdown_row, agg);
}

Datum
sift_test_f2_preagg_soa_stats(PG_FUNCTION_ARGS)
{
	int64	   *ptrs[4] = {
		&sift_preagg_refresh_stats.blocks_read,
		&sift_preagg_refresh_stats.blocks_pruned,
		&sift_preagg_refresh_stats.stream_bytes_decoded,
		&sift_preagg_refresh_stats.svec_dict32_batches
	};

	return return_stats_ptrs(fcinfo, ptrs, 4);
}

Datum
sift_test_f2_lookup_plan_stats(PG_FUNCTION_ARGS)
{
	int64	   *ptrs[4] = {
		&sift_preagg_refresh_stats.raw_cube_reads,
		&sift_preagg_refresh_stats.deps_sec_validations,
		&sift_preagg_refresh_stats.rdep_payload_evals,
		&sift_preagg_refresh_stats.rdep_parts_written
	};

	return return_stats_ptrs(fcinfo, ptrs, 4);
}

typedef struct PreaggSoaInfoAgg
{
	int32		parts;
	int32		version;
	int64		total_blocks;
	int64		total_cells;
	int64		soa_bytes;
	int64		row_bytes;
} PreaggSoaInfoAgg;

static void
accum_soa_section(Relation rel, const SiftPart *part, uint16 tag, PreaggSoaInfoAgg *agg)
{
	const SiftSecDirEntry *sec = sift_part_section(part, tag);
	uint64		raw_len = 0;
	char	   *raw;
	SiftPreaggSecHdr hdr;
	SiftPreaggWireLayout layout;
	uint32		cd_size;

	if (sec == NULL)
		return;
	raw = sift_part_read_section(rel, part, tag, &raw_len);
	if (raw == NULL || raw_len < sizeof(hdr))
		return;
	layout = sift_preagg_wire_layout_buf(raw, raw_len);
	memcpy(&hdr, raw, sizeof(hdr));
	agg->parts++;
	agg->version = (int32) hdr.version;
	cd_size = sift_preagg_layout_cube_desc_size(layout);
	for (int k = 0; k < hdr.ncubes; k++)
	{
		SiftPreaggCubeDesc cd;

		sift_preagg_layout_cube_desc_unpack(layout, raw + hdr.cubes_off + (uint64) k * cd_size, &cd);
		for (uint32 g = 0; g < hdr.ngranules; g++)
		{
			uint32		g0 = 0,
						g1 = 0;

			memcpy(&g0, raw + cd.gran_dir_off + (uint64) g * sizeof(uint32), sizeof(g0));
			memcpy(&g1, raw + cd.gran_dir_off + (uint64) (g + 1) * sizeof(uint32), sizeof(g1));
			if (g0 == g1)
				continue;
			if (layout == SIFT_PAG_WIRE_SOA)
			{
				uint32		nb = 0,
							nc = 0;
				uint64		sb = 0,
							rb = 0;

				sift_preagg_soa_gran_inspect(&cd, raw + cd.cells_off + g0, g1 - g0, &nb, &nc, &sb, &rb);
				agg->total_blocks += nb;
				agg->total_cells += nc;
				agg->soa_bytes += (int64) sb;
				agg->row_bytes += (int64) rb;
			}
			else if (layout == SIFT_PAG_WIRE_COMPACT)
			{
				SiftSpan	sp = sift_span_make(raw + cd.cells_off + g0, g1 - g0);
				uint32		nc = 0;

				if (sift_span_try_read_varint32(&sp, &nc))
					agg->total_cells += nc;
				agg->total_blocks += 1;
				agg->row_bytes += (int64) (g1 - g0);
			}
			else
			{
				agg->total_blocks += 1;
				agg->total_cells += (int64) (g1 - g0);
				agg->row_bytes += (int64) (g1 - g0) * sift_pag_layout_wire_cell_size(&cd, layout);
			}
		}
	}
	pfree(raw);
}

static void
visit_soa_part(Relation rel, const SiftPart *part, uint16 tag, int t, void *arg)
{
	accum_soa_section(rel, part, tag, &((PreaggSoaInfoAgg *) arg)[t]);
}

static void
emit_soa_row(ReturnSetInfo *rsi, const char *name, int t, const void *arg)
{
	const PreaggSoaInfoAgg *a = &((const PreaggSoaInfoAgg *) arg)[t];

	if (a->parts == 0)
		return;
	{
		const Datum vals[6] = {
			CStringGetTextDatum(name), Int32GetDatum(a->version), Int64GetDatum(a->total_blocks),
			Int64GetDatum(a->total_cells), Int64GetDatum(a->soa_bytes), Int64GetDatum(a->row_bytes)
		};

		emit_srf_datums(rsi, vals, 6);
	}
}

Datum
sift_test_f2_preagg_soa_info(PG_FUNCTION_ARGS)
{
	PreaggSoaInfoAgg agg[2] = {{0}};

	return run_preagg_section_srf(fcinfo, visit_soa_part, emit_soa_row, agg);
}

Datum
sift_test_f2_preagg_contrib_tree_state(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	const SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftDerivedLedger ledger = {0};
	int64		vals[7] = {0};

	sift_derived_ledger_read(rel, &meta, &ledger, false);
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];

		if (r->link.src_gen == SIFT_DERIVED_GLOBAL_GEN)
		{
			vals[0] = 1;
			if (sift_derived_is_contrib_node(r))
			{
				vals[1] = 1;
				vals[2] = (int64) sift_contrib_node_level(r);
			}
		}
		if (sift_derived_is_contrib_node(r))
		{
			vals[3]++;
			vals[5] = Max(vals[5], (int64) sift_contrib_node_nchildren(r));
		}
		else if (!sift_derived_is_synthetic_gen(r->link.src_gen))
			vals[4]++;
	}
	vals[6] = sift_preagg_refresh_stats.contrib_tree_fallbacks;
	if (ledger.records != NULL)
	{
		pfree(ledger.records);
		pfree(ledger.blocks);
	}
	index_close(rel, AccessShareLock);
	return sift_test_return_i64_row(fcinfo, vals, 7);
}

Datum
sift_test_f2_derived_granule_coverage(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	const uint64 target_gen = (uint64) PG_GETARG_INT64(1);
	const SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftDerivedLedger ledger = {0};
	uint32		max_end = 0;
	int64		vals[6] = {0};

	sift_derived_ledger_read(rel, &meta, &ledger, false);
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];

		if (r->link.src_gen != target_gen)
			continue;
		vals[0]++;
		{
			const SiftDerivedPayloadRange rng = sift_derived_payload_range(r);

			max_end = Max(max_end, rng.logical_start + rng.len);
		}
	}
	if (max_end > 0)
	{
		uint32	   *cov = palloc0_array(uint32, max_end);

		for (int i = 0; i < ledger.n; i++)
		{
			const SiftDerivedRecord *r = &ledger.records[i];

			if (r->link.src_gen != target_gen)
				continue;
			{
				const SiftDerivedPayloadRange rng = sift_derived_payload_range(r);

				for (uint32 g = rng.logical_start; g < rng.logical_start + rng.len; g++)
					cov[g]++;
			}
		}
		vals[1] = (int64) max_end;
		vals[5] = (int64) cov[0];
		for (uint32 g = 0; g < max_end; g++)
		{
			if (cov[g] > 1)
				vals[2]++;
			else if (cov[g] == 0)
				vals[3]++;
			vals[4] = Max(vals[4], (int64) cov[g]);
			vals[5] = Min(vals[5], (int64) cov[g]);
		}
		pfree(cov);
	}
	if (ledger.records != NULL)
	{
		pfree(ledger.records);
		pfree(ledger.blocks);
	}
	index_close(rel, AccessShareLock);
	return sift_test_return_i64_row(fcinfo, vals, 6);
}

#endif							/* SIFT_TESTING */
