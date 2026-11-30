/*
 * col/f1_engine/store_ops_bridge.c - the rows of a Format 1 source that the hits of a text query keep (col/f1/store_src.h). A text index has no entry for the version a HOT update of a
 * sift_table made: the bridge holds that row by the root of its chain, so the rows of a batch are looked up by their roots, and keep their own tags for the fetch.
 */
#include "postgres.h"

#include "col/f1/store_src.h"
#include "table/f1/table.h"

void
sift_f1_src_bridge_begin(SiftF1Src *s, const SiftTidBridge *bridge)
{
	s->bridge = bridge;
	s->hot = bridge != NULL && s->in.is_table ? sift_tbl_chains(s->rels.heap) : NULL;
}

bool
sift_f1_src_bridge_narrow(SiftF1Src *s, SiftAggBatch *b)
{
	const int	words = (b->n + 63) / 64;
	uint64		live[SIFT_VEC_WORDS],
				root[SIFT_VEC_LEN];
	int			kept;

	memset(live, 0xFF, words * sizeof(uint64));
	if (b->n & 63)
		live[words - 1] = (UINT64CONST(1) << (b->n & 63)) - 1;
	kept = sift_tidbridge_probe_vec(s->bridge, sift_tomb_hot_roots(s->hot, b->tag, b->n, root), live, b->n, s->kept, s->score);
	s->rows_bridge += kept;
	if (kept == 0)
		return false;
	if (s->score_col >= 0)
	{
		for (int r = 0; r < b->n; r++)
			((double *) s->data[s->score_col])[r] = s->score[r];
		memcpy(s->valid[s->score_col], live, words * sizeof(uint64));
	}
	b->mask = s->kept;
	return true;
}

bool
sift_f1_src_bridge_unit(SiftF1Src *s)
{
	if (s->bridge == NULL || s->rd->unit_bridge == NULL || s->rd->unit_bridge(s->src, &s->unit, s->bridge))
		return true;
	s->units_search++;
	return false;
}
