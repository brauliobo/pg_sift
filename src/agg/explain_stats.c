#include "postgres.h"

#include "agg/explain.h"

void
sift_agg_explain_scan_stats(const SiftAggScanStats *s, SiftAggExplainStats *ex)
{
	ex->heap_vet_rows = s->heap_vet_rows;
	ex->heap_vet_blocks = s->heap_vet_blocks;
	ex->heap_rows_dead = s->heap_rows_dead;
	memcpy(ex->heap_vet_why, s->heap_vet_why, sizeof(ex->heap_vet_why));
	ex->log_vet_rows = s->log_vet_rows;
	ex->aio_batches = s->aio_batches;
	ex->aio_blocks = s->aio_blocks;
	ex->grans_scanned = s->grans;
	ex->grans_threaded = s->grans_threaded;
	ex->grans_replayed = s->grans_replayed;
	ex->grans_pruned_zone = s->grans_pruned_zone;
	ex->src_filters = s->src_filters;
	ex->point_rows = s->point_rows;
	ex->grans_pruned_skip = s->grans_pruned_skip;
	ex->grans_pruned_dict = s->grans_pruned_dict;
	ex->grans_pruned_search = s->grans_pruned_search;
	ex->window_granules = s->window_granules;
	ex->window_parts = s->window_parts;
	ex->window_batches = s->window_batches;
	ex->coverage = s->coverage;
	ex->global_rollups_used = s->global_rollups_used;
	ex->unmerged_delta_parts = s->unmerged_delta_parts;
	ex->grans_preagg = s->grans_preagg;
	ex->grans_preagg_delta = s->grans_preagg_delta;
	ex->grans_preagg_super = s->grans_preagg_super;
	ex->grans_preagg_net = s->grans_preagg_net;
	ex->grans_except_read = s->grans_except_read;
	ex->grans_reread = s->grans_reread;
	ex->dict_mat_elems = s->dict_mat_elems;
	ex->xtest_elems_tested = s->xtest_elems_tested;
	ex->dim_probes = s->dim_probes;
}
