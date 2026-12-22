#include "postgres.h"

#include "col/f2/agg/colstat.h"
#include "col/f2/agg/scan_int.h"
#include "agg/vet.h"

void
sift_f2_agg_sink(void *arg, const SiftF2Batch *b)
{
	AggScan	   *s = arg;
	const bool	visible = sift_f2_agg_batch_visible(s, b);
	const uint64 noted = s->stat != NULL && visible ? sift_agg_colstat_note(s->stat, b) : UINT64_MAX;

	if (noted != UINT64_MAX)
	{
		s->stats->batches += (b->n + SIFT_VEC_LEN - 1) / SIFT_VEC_LEN;
		s->stats->rows += noted;
		return;
	}
	sift_f2_agg_batch_begin(s, b);
	if (s->group != NULL && s->pipe == NULL && s->emit == NULL)
		sift_agg_group_set_filter_all_true(s->group, s->batch_filter_all_true);
	for (int off = 0; off < b->n; off += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, b->n - off);

		s->stats->batches++;
		if (sift_f2_agg_vet_slice(s, b->part, b->live, b->tid, sift_agg_vet_why(visible, b->part != NULL), off, n) == 0)
			continue;
		sift_f2_agg_fold_slice(s, b->views, b->scores, b->tid, b->part != NULL ? b->part->part_gen : 0, off, n);
	}
	if (s->group != NULL && s->pipe == NULL && s->emit == NULL)
		sift_agg_group_set_filter_all_true(s->group, 0);
	s->batch_filter_all_true = 0;
	s->cur_batch = NULL;
}

void
sift_f2_agg_flush_grans(AggScan *s)
{
	s->stats->grans += s->grans.scanned;
	s->stats->grans_pruned_zone += s->grans.pruned_zone;
	s->stats->grans_pruned_bloom += s->grans.pruned_bloom;
	s->stats->grans_pruned_skip += s->grans.pruned_skip;
	s->stats->grans_pruned_dict += s->grans.pruned_dict;
	s->stats->grans_pruned_search += s->grans.pruned_search;
	s->stats->grans_pruned_tid += s->grans.pruned_tid;
	s->stats->grans_pruned_router += s->grans.pruned_router;
	s->stats->l0_slabs_read += s->grans.l0_slabs_read;
	s->stats->bytes_compressed += s->grans.bytes_compressed;
	s->stats->bytes_decoded += s->grans.bytes_decoded; s->stats->bridge_rows += s->grans.bridge_rows;
	s->stats->point_rows += s->grans.point_rows; s->stats->aio_batches += s->grans.aio_batches;
	s->stats->aio_blocks += s->grans.aio_blocks; s->stats->dirty_rows += s->grans.dirty_rows;
	s->stats->sparse_decodes += s->grans.sparse_decodes;
	for (int i = 0; i < SIFT_CACHE_CLS_COUNT; i++) { s->stats->cache.hits[i] += s->grans.cache.hits[i]; s->stats->cache.misses[i] += s->grans.cache.misses[i]; }
	s->grans = (SiftF2GranCounts) {0};
}

int *
sift_f2_agg_scan_leaves(const AggScan *s, int *nleaves)
{
	int		   *leaves = palloc(Max(s->ncols, 1) * sizeof(int));
	int			n = 0;

	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].leaf >= 0)
			leaves[n++] = s->cols[i].leaf;
	*nleaves = n;
	return leaves;
}

bool
sift_f2_agg_can_part_dict(const AggScan *s)
{
	if (s->emit != NULL || s->pipe != NULL || s->rows != NULL || s->gate != NULL || s->group == NULL ||
		s->bq != NULL || s->bq_uncast != NULL || s->spec->ext != NULL ||
		s->scope_member != NULL || s->router != NULL || s->spec->cpu_rows != NULL || s->spec->tid_range ||
		s->nbins != 0 || s->nderived != 0 || s->ncols <= 0 || s->ncols > SC_DICT_COLS ||
		!group_dist_dict_only(s->group))
		return false;
	for (int i = 0; i < s->ncols; i++)
		if (s->cols[i].leaf < 0 || !col_dict_ok(&s->cols[i]) || !(s->cols[i].dict_caps & AGG_DCAP_DIST))
			return false;
	return true;
}
