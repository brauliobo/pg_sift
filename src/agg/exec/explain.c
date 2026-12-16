#include "postgres.h"

#include "executor/executor.h"
#include "utils/rel.h"

#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/ext.h"
#include "agg/group/topk.h"
#include "agg/stats.h"
#include "agg/topn/topn.h"
#include "core/cpu.h"

/* the groups the heaps of the top-N left out: the node's, or those of every participant of a parallel run */
static uint64
topk_dropped(const SiftAggState *st, const SiftAggParSummary *ps)
{
	return ps->ran ? ps->topk_dropped : st->topk != NULL ? sift_agg_topk_run_dropped(st->topk) : 0;
}

void
exec_agg_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	SiftAggState    *st = (SiftAggState *) node;
	SiftAggExplainStats ex = {0};
	SiftAggParSummary ps = {0};
	uint64		heap_reread_rows;
	uint32		dim_hits,
				dim_built;

	if (st->fallback != NULL && (es->analyze || !(st->eflags & EXEC_FLAG_EXPLAIN_ONLY)))
	{
		ExplainPropertyText("Aggregate Source", "PostgreSQL", es);
		return;
	}

	if (es->analyze && st->par != NULL)
		sift_agg_par_node_summary(st->par, &ps);
	heap_reread_rows = st->stats.heap_reread_rows + ps.heap_reread_rows;
	sift_agg_explain_index(es, sift_agg_spec_part_oid(st->spec, 0), sift_agg_spec_part_is_table(st->spec, 0));
	sift_agg_explain_parts(st->spec, es);
	if (st->nsources > 0)
		sift_agg_explain_reads(st->sources[0].spec, st->sources[0].heap, st->sources[0].index, es);
	if (st->spec->rows)
		sift_agg_rows_explain(es, st->spec);
	if (es->analyze && st->stats.global_order_reads > 0)
	{
		ExplainPropertyText("Read Order", "Global index order", es);
		sift_agg_topn_explain_fetches(es, st->stats.global_order_fetches);
	}
	if (es->analyze && st->stats.run_heads > 0)
		ExplainPropertyUInteger("Storage Units Answered From Ordered Run Heads", NULL, st->stats.run_heads, es);
	if (es->analyze && st->rows != NULL && sift_agg_rows_coded_out(st->rows) > 0)
		ExplainPropertyUInteger("Rows Skipped Using Encoded Sort Keys", NULL, sift_agg_rows_coded_out(st->rows), es);
	if (es->analyze && es->verbose && st->rows != NULL && sift_agg_rows_simd_pruned(st->rows) > 0)
		ExplainPropertyUInteger("Top-N SIMD Pruned Rows", NULL, sift_agg_rows_simd_pruned(st->rows), es);
	if (!st->spec->rows)
	{
		sift_agg_explain_group_keys(node, ancestors, sift_agg_spec_of_source(st->spec, 0), es);
		sift_agg_explain_sets(st->spec, es);
		if (st->spec->topk > 0)
			sift_agg_explain_topn_groups(st->spec, es);
		sift_agg_explain_pushed_aggs(node, ancestors, es);
		if (es->verbose && !st->star_multipass)
			sift_agg_explain_rows_counted(st->spec, es);
		if (es->analyze && (st->topk != NULL || (st->par != NULL && st->spec->topk > 0)))
			ExplainPropertyUInteger("Groups Dropped By Top-N", NULL, topk_dropped(st, &ps), es);
	}
	if (OidIsValid(st->spec->text_indexoid) && es->analyze)
	{
		ExplainPropertyInteger("Candidate Row Batches", NULL, st->stats.chunks, es);
		ExplainPropertyInteger("Candidate Tuple IDs", NULL, st->stats.bridge_tids, es);
		ExplainPropertyInteger("Candidate Rows Read", NULL, st->stats.bridge_rows, es);
	}
	if (es->analyze && ((st->spec->ext != NULL && st->spec->ext->unnest) || st->spec->jmembers != NIL || heap_reread_rows > 0))
		ExplainPropertyUInteger("Rows Reread From Heap", NULL, heap_reread_rows, es);
	sift_agg_fuse_explain(&st->arm, es);
	sift_agg_explain_preagg(st->spec, &st->stats, es);
	if (st->group != NULL)
	{
		ex.group_mode = sift_agg_group_mode(st->group);
		ex.peak_mem_bytes = sift_agg_group_bytes(st->group);
		ex.budget_mem_bytes = sift_agg_group_budget(st->group);
		sift_agg_group_spill_stats(st->group, &ex.spill_count, &ex.spill_bytes);
		ex.spill_partitions = sift_agg_group_spill_parts(st->group);
	}
	if (st->exec_budget != NULL && st->exec_budget->peak_total > 0)
	{
		ex.peak_mem_bytes = Max(ex.peak_mem_bytes, st->exec_budget->peak_total);
		if (st->exec_budget->total > 0 && st->exec_budget->total != UINT64_MAX)
			ex.budget_mem_bytes = st->exec_budget->total;
		memcpy(ex.mem_comp_peak, st->exec_budget->comp_peak, sizeof(ex.mem_comp_peak));
	}
	sift_agg_explain_groups(st->spec, st->order, ex.spill_count, es);
	sift_agg_explain_dist_sweep(&st->stats, es);
	if (st->spec->ext != NULL && st->spec->ext->ndims > 0)
	{
		if (es->verbose)
			ExplainPropertyInteger("Lookup Relation Count", NULL, st->spec->ext->ndims, es);
		sift_agg_explain_lookup_joins(&st->css, st->spec->ext, st->par != NULL ? sift_agg_par_node_lookup_rows(st->par) : 0, es);
	}
	if (st->nsources > 0)
		sift_agg_explain_doc_reads(st->sources[0].spec, RelationGetDescr(st->sources[0].index != NULL ? st->sources[0].index : st->sources[0].heap), es);
	if (st->star_passes > 1)
		ExplainPropertyInteger("Lookup Passes", NULL, st->star_passes, es);
	if (st->star != NULL && sift_agg_star_key_filters(st->star) > 0)
		ExplainPropertyInteger("Join Key Filters", NULL, sift_agg_star_key_filters(st->star), es);
	if (st->star != NULL && sift_agg_star_cache(st->star, &dim_hits, &dim_built))
		ExplainPropertyText("Lookup Cache", psprintf("%u hit, %u built", dim_hits, dim_built), es);
	if (st->star_shared > 0)
		ExplainPropertyInteger("Shared Lookup Relations", NULL, st->star_shared, es);
	if (st->star != NULL)
		sift_agg_found_explain(sift_agg_star_found_stats(st->star), es);
	if (st->star != NULL && sift_agg_star_leaf_reads(st->star) > 0)
		ExplainPropertyInteger("Parent Index Leaf Reads", NULL, (int64) sift_agg_star_leaf_reads(st->star), es);
	sift_agg_gpu_explain(&st->gpu, es);
	sift_agg_explain_scan_stats(&st->stats, &ex);
	ex.planned_preagg_oid = st->spec->derived_preagg;
	if (st->par != NULL)
	{
		sift_agg_par_node_explain(st->par, &ex);
		ex.par_strategy = sift_agg_explain_parallel_strategy(st->spec->par_strategy);
	}
	ex.dict_shared_hits = (int64) ex.cache.hits[SIFT_CACHE_CLS_DICT];
	ex.dict_shared_misses = (int64) ex.cache.misses[SIFT_CACHE_CLS_DICT];
	if (st->par != NULL)
		ExplainPropertyText("Parallel Strategy", sift_agg_explain_parallel_strategy(st->spec->par_strategy), es);
	if (es->verbose && st->spec->serial_because != NULL)
		ExplainPropertyText("Parallel Restriction", st->spec->serial_because, es);
	if (es->analyze)
		sift_agg_explain(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0);
}
