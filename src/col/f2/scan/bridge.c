/*
 * col/f2/scan/bridge.c - a scan of an index of format major 2 that has a TID bridge or predicates of a hybrid scan (agg/hybrid/hybrid.h), bound to the scan of f2_scan.c: the part and the slab the
 * bridge misses are not read, the _tid chunk of a granule is probed before any other chunk is loaded, and the predicates of a faceted search (f2_pred_ext.h) join those of the index quals.
 * The rules are in bridge_core.c.
 */
#include "postgres.h"

#include "col/f2/del/delvec.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/pend.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/scan/int.h"
#include "core/f2/manifest/manifest.h"

static bool
pend_dead(void *arg, uint64 tid)
{
	return sift_pdel_idx_has(arg, tid);
}

bool
sift_f2_scan_bridge_part_skip(F2Scan *s, bool has_col_delta, const SiftPartDesc *d)
{
	if (s->bridge == NULL || !sift_f2_bridge_part_excluded(s->bridge, d->tid_min, d->tid_max, has_col_delta))
		return false;
	if (s->bridge_parts_skipped)
		(*s->bridge_parts_skipped)++;
	return true;
}

bool
sift_f2_scan_bridge_granule_miss(F2Scan *s, const SiftColDeltaPartMap *cd_map, uint32 g, const SiftTidIndexEntry *tix)
{
	if (tix == NULL || !sift_f2_bridge_granule_excluded(s->bridge, sift_cdi_map_remaps(cd_map, g), tix[g].tid_min, tix[g].tid_max, tix[g].blk_bloom))
		return false;
	F2_GRANS(s, pruned_search);
	if (s->bridge_skipped)
		(*s->bridge_skipped)++;
	return true;
}

bool
sift_f2_scan_tid_part_skip(const F2Scan *s, bool has_col_delta, const SiftPartDesc *d)
{
	return s->tid_range && sift_f2_tid_range_excludes(s->tid_lo, s->tid_hi, has_col_delta, d->tid_min, d->tid_max);
}

bool
sift_f2_scan_tid_granule_miss(const F2Scan *s, const SiftColDeltaPartMap *cd_map, uint32 g, const SiftTidIndexEntry *tix)
{
	return s->tid_range && sift_f2_tid_range_excludes(s->tid_lo, s->tid_hi, sift_cdi_map_remaps(cd_map, g), tix[g].tid_min, tix[g].tid_max);
}

int
sift_f2_scan_bridge_probe(Relation rel, F2Scan *s, const SiftColDeltaPartMap *cd_map, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const SiftDvGran *dg, const SiftPendDelIndex *px, bool pend_hit, Snapshot snap,
						  uint64 *active, uint64 **tids_out, uint64 *dead_out, bool *any_dead_out, bool *dv_done_out)
{
	int			n = lg->gd.nrows,
				kept;
	uint64		dead_local[SIFT_DV_MASK_WORDS];
	uint64	   *dead = dead_out != NULL ? dead_out : dead_local;
	uint64	   *tids;
	bool		any_dead = false;
	int			chunk = SIFT_COL_TID_IDX;

	if (tids_out != NULL)
		*tids_out = NULL;
	if (any_dead_out != NULL)
		*any_dead_out = false;
	if (dv_done_out != NULL)
		*dv_done_out = false;
	if (s->bridge == NULL)
	{
		if (s->preloaded == NULL)
			F2_GRANS(s, scanned);
		return n;
	}
	tids = palloc(Max(n, 1) * sizeof(uint64));
	{
		uint64		bytes = sift_lazy_granule_load(rel, lg, &chunk, 1);

		if (s->grans != NULL)
			s->grans->bytes_compressed += bytes;
	}
	sift_granule_tids(v, tids);
	sift_cdi_map_remap_tids(cd_map, g, tids, n);
	if (dg != NULL)
		any_dead = sift_dv_mask64(dg, snap, dead) > 0;
	if (any_dead_out != NULL)
		*any_dead_out = any_dead;
	if (dv_done_out != NULL)
		*dv_done_out = true;
	s->bscores = palloc(Max(n, 1) * sizeof(float4));
	kept = sift_f2_bridge_probe_rows(s->bridge, tids, n, any_dead ? dead : NULL, pend_hit ? pend_dead : NULL, (void *) px, active, s->bscores);
	if (s->grans != NULL)
		s->grans->bridge_rows += kept;
	if (kept > 0)
		F2_GRANS(s, scanned);
	else
		F2_GRANS(s, pruned_search);
	if (kept == 0 && s->bridge_skipped)
		(*s->bridge_skipped)++;
	if (kept > 0 && tids_out != NULL)
		*tids_out = tids;
	else
		pfree(tids);
	return kept;
}

uint64 *
sift_f2_scan_slab_bridge(F2Scan *s, const uint64 *tids, int n)
{
	uint64	   *mask;

	if (s->bridge == NULL)
		return NULL;
	mask = MemoryContextAlloc(s->cx, ((n + 63) / 64 + 1) * sizeof(uint64));
	s->bscores = MemoryContextAlloc(s->cx, Max(n, 1) * sizeof(float4));
	sift_f2_bridge_slab_rows(s->bridge, tids, n, mask, s->bscores);
	return mask;
}

int
sift_f2_scan_append_ext(F2Scan *s, int kept)
{
	if (s->n_ext_preds > 0)
		memcpy(s->preds + kept, s->ext_preds, s->n_ext_preds * sizeof(SiftColPred));
	return kept + s->n_ext_preds;
}

void
sift_f2_scan_set_ext_preds(IndexScanDesc scan, const SiftColPred *preds, int npreds, uint64 *parts_skipped)
{
	F2Scan	   *s = scan->opaque;

	s->ext_preds = preds;
	s->n_ext_preds = npreds;
	s->bridge_parts_skipped = parts_skipped;
}

void
sift_f2_scan_set_ext_recheck(IndexScanDesc scan)
{
	((F2Scan *) scan->opaque)->ext_recheck = true;
}

void
sift_f2_scan_set_heap_decide(IndexScanDesc scan)
{
	((F2Scan *) scan->opaque)->heap_decide = true;
}
