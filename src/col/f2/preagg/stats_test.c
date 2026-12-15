/*
 * col/f2/preagg/stats_test.c - test-only incremental refresh counters for
 * sift_preagg (erased completely in release builds without SIFT_TESTING).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "utils/builtins.h"

#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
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

Datum
sift_test_f2_preagg_refresh_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	Datum		vals[8] = {
		Int64GetDatum(snap.base_granules_decoded),
		Int64GetDatum(snap.summary_granules_reused),
		Int64GetDatum(snap.lookup_exact_matches),
		Int64GetDatum(snap.summary_only_compaction_merges),
		Int64GetDatum(snap.payload_bytes_written),
		Int64GetDatum(snap.dep_postings_decoded),
		Int64GetDatum(snap.logical_slices_changed),
		Int64GetDatum(snap.intermediate_cube_remaps)
	};
	bool		isnull[8] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
		memset(&sift_preagg_refresh_stats, 0, sizeof(sift_preagg_refresh_stats));
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

Datum
sift_test_f2_preagg_build_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	const int64 probes = sift_preagg_engine_probes;
	Datum		vals[4] = {
		Int64GetDatum(snap.dict_reverse_lookups),
		Int64GetDatum(probes),
		Int64GetDatum(snap.pred_measure_decodes_skipped),
		Int64GetDatum(snap.pred_measure_decodes_unnecessary)
	};
	bool		isnull[4] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
	{
		sift_preagg_refresh_stats.dict_reverse_lookups = 0;
		sift_preagg_refresh_stats.pred_measure_decodes_skipped = 0;
		sift_preagg_refresh_stats.pred_measure_decodes_unnecessary = 0;
		sift_preagg_engine_probes = 0;
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

Datum
sift_test_f2_preagg_dir_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	Datum		vals[4] = {
		Int64GetDatum(snap.prior_payload_opens),
		Int64GetDatum(snap.base_rows_rescanned),
		Int64GetDatum(snap.payload_bytes_written),
		Int64GetDatum(snap.summary_granules_reused)
	};
	bool		isnull[4] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
	{
		sift_preagg_refresh_stats.prior_payload_opens = 0;
		sift_preagg_refresh_stats.base_rows_rescanned = 0;
		sift_preagg_refresh_stats.payload_bytes_written = 0;
		sift_preagg_refresh_stats.summary_granules_reused = 0;
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

Datum
sift_test_f2_preagg_contrib_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	Datum		vals[4] = {
		Int64GetDatum(snap.contrib_children_merged),
		Int64GetDatum(snap.unchanged_payload_bytes_rewritten),
		Int64GetDatum(snap.base_granules_decoded),
		Int64GetDatum(snap.payload_bytes_written)
	};
	bool		isnull[4] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
	{
		sift_preagg_refresh_stats.contrib_children_merged = 0;
		sift_preagg_refresh_stats.unchanged_payload_bytes_rewritten = 0;
		sift_preagg_refresh_stats.base_granules_decoded = 0;
		sift_preagg_refresh_stats.payload_bytes_written = 0;
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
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

Datum
sift_test_f2_preagg_storage_breakdown(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	static const uint16 tags[2] = {SEC_PREAGG, SEC_PREAGG_ROLLUP};
	static const char *const names[2] = {"SEC_PREAGG", "SEC_PREAGG_ROLLUP"};
	PreaggBreakdownAgg agg[2] = {{0}};

	if (meta.common.am_kind == SIFT_AM_PREAGG)
	{
		SiftDerivedLedger ledger = {0};

		sift_derived_ledger_read(rel, &meta, &ledger, false);
		for (int i = 0; i < ledger.n; i++)
		{
			SiftDerivedRecord rec;
			SiftPart   *part;

			sift_derived_get(&ledger, i, &rec);
			if (rec.link.derived_gen == 0)
				continue;
			part = sift_part_open_desc(rel, &rec.part, sift_derived_part_id(rel));
			for (int t = 0; t < 2; t++)
				accum_preagg_section(rel, part, tags[t], &agg[t]);
		}
	}
	else
	{
		SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

		for (int i = 0; i < mr.n; i++)
		{
			int			np = 0;
			SiftPartDesc *pd = sift_manifest_read_parts(rel, &mr.entries[i], &np);

			for (int j = 0; j < np; j++)
			{
				SiftPart   *part = sift_part_open_desc(rel, &pd[j], (uint32) mr.entries[i].part_id);

				for (int t = 0; t < 2; t++)
					accum_preagg_section(rel, part, tags[t], &agg[t]);
			}
		}
	}
	for (int t = 0; t < 2; t++)
	{
		Datum		vals[10];
		bool		nulls[10] = {false};

		if (agg[t].parts == 0)
			continue;
		vals[0] = CStringGetTextDatum(names[t]);
		vals[1] = Int32GetDatum(agg[t].parts);
		vals[2] = Int64GetDatum(agg[t].rows);
		vals[3] = Int32GetDatum(agg[t].version);
		vals[4] = BoolGetDatum(agg[t].compressed);
		vals[5] = Int64GetDatum(agg[t].stored_bytes);
		vals[6] = Int64GetDatum(agg[t].raw_bytes);
		vals[7] = Int64GetDatum(agg[t].header_bytes);
		vals[8] = Int64GetDatum(agg[t].cell_bytes);
		vals[9] = Int64GetDatum(agg[t].dist_bytes);
		f2t_srf_put(rsi, vals, nulls);
	}
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

Datum
sift_test_f2_preagg_soa_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	Datum		vals[4] = {
		Int64GetDatum(snap.blocks_read),
		Int64GetDatum(snap.blocks_pruned),
		Int64GetDatum(snap.stream_bytes_decoded),
		Int64GetDatum(snap.svec_dict32_batches)
	};
	bool		isnull[4] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
	{
		sift_preagg_refresh_stats.blocks_read = 0;
		sift_preagg_refresh_stats.blocks_pruned = 0;
		sift_preagg_refresh_stats.stream_bytes_decoded = 0;
		sift_preagg_refresh_stats.svec_dict32_batches = 0;
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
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

Datum
sift_test_f2_preagg_soa_info(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	static const uint16 tags[2] = {SEC_PREAGG, SEC_PREAGG_ROLLUP};
	static const char *const names[2] = {"SEC_PREAGG", "SEC_PREAGG_ROLLUP"};
	PreaggSoaInfoAgg agg[2] = {{0}};

	if (meta.common.am_kind == SIFT_AM_PREAGG)
	{
		SiftDerivedLedger ledger = {0};

		sift_derived_ledger_read(rel, &meta, &ledger, false);
		for (int i = 0; i < ledger.n; i++)
		{
			SiftDerivedRecord rec;
			SiftPart   *part;

			sift_derived_get(&ledger, i, &rec);
			if (rec.link.derived_gen == 0)
				continue;
			part = sift_part_open_desc(rel, &rec.part, sift_derived_part_id(rel));
			for (int t = 0; t < 2; t++)
				accum_soa_section(rel, part, tags[t], &agg[t]);
		}
	}
	else
	{
		SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

		for (int i = 0; i < mr.n; i++)
		{
			int			np = 0;
			SiftPartDesc *pd = sift_manifest_read_parts(rel, &mr.entries[i], &np);

			for (int j = 0; j < np; j++)
			{
				SiftPart   *part = sift_part_open_desc(rel, &pd[j], (uint32) mr.entries[i].part_id);

				for (int t = 0; t < 2; t++)
					accum_soa_section(rel, part, tags[t], &agg[t]);
			}
		}
	}
	for (int t = 0; t < 2; t++)
	{
		Datum		vals[6];
		bool		nulls[6] = {false};

		if (agg[t].parts == 0)
			continue;
		vals[0] = CStringGetTextDatum(names[t]);
		vals[1] = Int32GetDatum(agg[t].version);
		vals[2] = Int64GetDatum(agg[t].total_blocks);
		vals[3] = Int64GetDatum(agg[t].total_cells);
		vals[4] = Int64GetDatum(agg[t].soa_bytes);
		vals[5] = Int64GetDatum(agg[t].row_bytes);
		f2t_srf_put(rsi, vals, nulls);
	}
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

#endif							/* SIFT_TESTING */
