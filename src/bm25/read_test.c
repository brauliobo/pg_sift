/*
 * bm25/read_test.c - test-only SQL function sift._test_read_stats, compiled only with SIFT_TESTING and
 * registered by the pg_sift_test extension: what the read side of this backend allocated and did since
 * the last reset (term blob and cursor memory, passes of wide prefixes).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "utils/builtins.h"

#include "access/genam.h"
#include "bm25/dict/dict.h"
#include "bm25/facet/f2_facet.h"
#include "core/maint/maint.h"
#include "bm25/wbuf.h"
#include "bm25/semi_cache.h"
#include "bm25/posting/posting.h"
#include "bm25/segment/segment.h"
#include "core/cachebudget.h"
#include "bm25/prefix.h"
#include "bm25/eval/eval.h"
#include "core/inspect.h"
#include "core/reads.h"
#include "core/f1/store/store.h"

PG_FUNCTION_INFO_V1(sift_test_read_stats);
PG_FUNCTION_INFO_V1(sift_test_wbuf_reads);
PG_FUNCTION_INFO_V1(sift_test_bm25_wbuf_seal);

Datum
sift_test_bm25_wbuf_seal(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_index_am(PG_GETARG_OID(0), RowExclusiveLock, "sift");
	bool		sealed = sift_wbuf_seal(index, true) != 0;

	index_close(index, RowExclusiveLock);
	PG_RETURN_BOOL(sealed);
}

/* (reset bool) returns setof (key text, value int8) */
Datum
sift_test_read_stats(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	uint64		uniq_stores = 0,
				uniq_hits = 0;

	sift_uniq_persist_stats(&uniq_stores, &uniq_hits);
	const struct
	{
		const char *key;
		uint64		value;
	}			stats[] = {
		{"dict_block_probes", sift_dict_probes},
		{"dict_scan_blocks", sift_dict_scan_blocks},
		{"dict_fst_queries", sift_dict_fst_queries},
		{"dict_fst_bytes", sift_dict_fst_bytes_seen},
#define FACET_STAT(name) {"facet_" #name, sift_facet_stats.name},
		SIFT_FACET_STATS(FACET_STAT)
#undef FACET_STAT
		{"f2_facets", sift_facet_f2_hits},
		{"f2_facet_fallbacks", sift_facet_f2_fallbacks},
		{"uniq_bloom_stores", uniq_stores},
		{"uniq_bloom_hits", uniq_hits},
		{"docdir_loads", sift_docdir_stats.loads},
		{"docdir_hits", sift_docdir_stats.hits},
		{"docdir_bytes_read", sift_docdir_stats.bytes_read},
		{"cursors", sift_post_stats.cursors},
		{"cursor_buffer_bytes", sift_post_stats.curbuf_bytes},
		{"blobs", sift_post_stats.blobs},
		{"blob_bytes", sift_post_stats.blob_bytes},
		{"blob_hits", sift_post_stats.blob_hits},
		{"inverted_segs", sift_rank_stats.inverted_segs},
		{"bridge_docmap_skips", sift_rank_stats.bridge_docmap_skips},
		{"tail_settled", sift_rank_stats.tail_settled},
		{"tail_widened", sift_rank_stats.tail_widened},
		{"tail_direct", sift_rank_stats.tail_direct},
		{"tail_unioned", sift_rank_stats.tail_unioned},
		{"tail_trimmed", sift_rank_stats.tail_trimmed},
		{"floor_searches", sift_rank_stats.floor_searches},
		{"bmw_window_skips", sift_rank_stats.bmw_window_skips},
		{"bmw_unit_skips", sift_rank_stats.bmw_unit_skips},
		{"bmw_kid_skips", sift_rank_stats.bmw_kid_skips},
		{"pos_ckpt_bytes", sift_post_stats.pos_ckpt_bytes},
		{"stream_groups", sift_post_stats.stream_groups},
		{"stream_docs", sift_post_stats.stream_docs},
		{"zone_drops", sift_rank_stats.zone_drops},
		{"semi_cache_hits", sift_semi_cache_hits},
		{"group_tf", sift_post_stats.group_tf},
		{"rank_streams", sift_post_stats.rank_streams},
		{"metadata_groups", sift_post_stats.metadata_groups},
		{"metadata_windows", sift_post_stats.metadata_windows},
		{"metadata_bytes", sift_post_stats.metadata_bytes},
		{"resident_groups", sift_post_stats.resident_groups},
		{"stream_cursor_bytes", sift_post_stats.stream_cursor_bytes},
		{"block_tf", sift_post_stats.block_tf},
		{"tf_decoded_postings", sift_post_stats.tf_decoded_postings},
		{"segcache_bytes", sift_segcache_bytes()},
		{"cache_bytes", sift_cache_total_bytes()},
		{"segcache_evicted", sift_segcache_stats.evicted},
		{"segcache_refused", sift_segcache_stats.refused},
		{"prefix_passes", sift_prefix_stats.passes},
		{"prefix_dict_scans", sift_prefix_stats.dict_scans},
		{"prefix_windows", sift_prefix_stats.windows},
		{"prefix_direct", sift_prefix_stats.direct},
		{"prefix_peak_postings", sift_prefix_stats.peak},
		{"preagg_source_traversals", sift_preagg_read_stats.source_traversals},
		{"preagg_gran_reads", sift_preagg_read_stats.gran_reads},
		{"preagg_payload_cache_hits", sift_preagg_read_stats.payload_cache_hits},
		{"preagg_cell_allocs", sift_preagg_read_stats.cell_allocs},
		{"preagg_cell_borrows", sift_preagg_read_stats.cell_borrows},
		{"preagg_fold_scratch_allocs", sift_preagg_read_stats.fold_scratch_allocs},
		{"preagg_whole_part_folds", sift_preagg_read_stats.whole_part_folds},
		{"preagg_lookup_qual_parses", sift_preagg_read_stats.lookup_qual_parses},
		{"preagg_lookup_qual_hits", sift_preagg_read_stats.lookup_qual_hits},
		{"preagg_stored_opens", sift_preagg_read_stats.stored_opens},
		{"preagg_stored_reuses", sift_preagg_read_stats.stored_reuses},
		{"preagg_shared_pass_hits", sift_preagg_read_stats.shared_pass_hits},
		{"preagg_shared_dim_hits", sift_preagg_read_stats.shared_dim_hits},
		{"preagg_shared_dist_hits", sift_preagg_read_stats.shared_dist_hits},
		{"preagg_shared_comp_hits", sift_preagg_read_stats.shared_comp_hits},
		{"preagg_cell_pass_evals", sift_preagg_read_stats.cell_pass_evals},
		{"preagg_worker_reduced_cells", sift_preagg_read_stats.worker_reduced_cells},
		{"preagg_worker_reduced_groups", sift_preagg_read_stats.worker_reduced_groups},
		{"preagg_spine_probe_hits", sift_preagg_read_stats.spine_probe_hits},
		{"preagg_spine_probe_misses", sift_preagg_read_stats.spine_probe_misses},
		{"preagg_rank_sort_skips", sift_preagg_read_stats.rank_sort_skips},
		{"preagg_soa_cells_decoded", sift_preagg_read_stats.soa_cells_decoded},
		{"preagg_rollup_priced", sift_preagg_read_stats.rollup_priced},
		{"preagg_rollup_priced_pages", sift_preagg_read_stats.rollup_priced_pages},
	};

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < lengthof(stats); i++)
	{
		Datum		values[2] = {CStringGetTextDatum(stats[i].key), Int64GetDatum(stats[i].value)};
		bool		nulls[2] = {false, false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
	}
	if (PG_GETARG_BOOL(0))
	{
		memset(&sift_prefix_stats, 0, sizeof(sift_prefix_stats));
		memset(&sift_post_stats, 0, sizeof(sift_post_stats));
		memset(&sift_rank_stats, 0, sizeof(sift_rank_stats));
		sift_semi_cache_hits = 0;
		sift_dict_probes = 0;
		sift_dict_scan_blocks = 0;
		sift_dict_fst_queries = 0;
		sift_dict_fst_bytes_seen = 0;
		memset(&sift_facet_stats, 0, sizeof(sift_facet_stats));
		sift_facet_f2_hits = 0;
		sift_facet_f2_fallbacks = 0;
		memset(&sift_docdir_stats, 0, sizeof(sift_docdir_stats));
		memset(&sift_segcache_stats, 0, sizeof(sift_segcache_stats));
		memset(&sift_preagg_read_stats, 0, sizeof(sift_preagg_read_stats));
	}
	return (Datum) 0;
}

/* (index regclass) -> (walked, ndocs, due, format): the documents queries walked in the open write buffer of a sift index, the documents it holds and whether their reads have paid for its promotion, and the format of the buffer */
Datum
sift_test_wbuf_reads(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_index_am(PG_GETARG_OID(0), AccessShareLock, "sift");
	SiftDirSnapshot *snap;
	TupleDesc	tupdesc;
	Datum		values[4] = {0, 0, 0, 0};
	bool		nulls[4] = {false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");	/* check-errors: allow */
	snap = sift_dir_read(index);
	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_WBUF_OPEN)
		{
			uint64		ndocs,
						sum_dl,
						npages;

			sift_wbuf_summary(index, &snap->segs[i], &ndocs, &sum_dl, &npages);
			values[0] = Int64GetDatum(sift_cwbuf_decoded(index, &snap->meta, snap->segs[i].gen));
			values[1] = Int64GetDatum(ndocs);
			values[3] = Int32GetDatum(snap->segs[i].format);
		}
	values[2] = BoolGetDatum(sift_maint_wbuf_read_due(index));
	index_close(index, AccessShareLock);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}

#endif							/* SIFT_TESTING */
