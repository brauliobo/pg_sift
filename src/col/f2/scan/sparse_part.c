/*
 * col/f2/scan/sparse_part.c - low-I/O sparse-part point-read fast path and L0 slab pruning (col/f2/scan/int.h).
 *
 * When a scope router keeps <= 8 granules in an uncached part, we open only the part header, point-read those K
 * SiftGranuleDesc and SiftZone entries directly, run cheap zone pruning first, and defer SEC_DICTS, SEC_VARIANT_EXC,
 * SEC_SKIP, SEC_TID_INDEX, SEC_DV, and SEC_GRANULE_TSTRIDE until granules survive cheap filtering.
 */
/* check-memory: allow-allocs allocations here are bounded by at most 8 kept granules and one query's predicates */
#include "postgres.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/l0/batch_codec.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/point_dir.h"
#include "col/f2/scan/bridge_core.h"
#include "agg/kern/kern.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "core/cachebudget.h"
#include "col/f2/scope/route.h"
#include "col/f2/view.h"
#include "col/granule/cfilt/str_simd.h"
#include "core/f2/io_stream.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/popcount.h"

#define SPARSE_PART_MAX_GRANULES	8

bool
sift_f2_entry_meets_keys(const SiftPartitionEntry *e, const SiftF2KeySet *ks)
{
	const SiftPartDesc d = {.part_gen = UINT64_MAX};
	bool		hi_inf = true;

	if (!sift_f2_entry_overlaps(e, ks))
		return false;
	if (ks->n_in_vals == 0 && ks->n <= 1)
		return true;
	for (int i = 0; i < SIFT_BOUND_BYTES; i++)
		if (e->key_hi[i] != 0)
		{
			hi_inf = false;
			break;
		}
	if (hi_inf)
	{
		SiftPartDesc open_d = d;

		memcpy(open_d.key_lo, e->key_lo, SIFT_BOUND_BYTES);
		memset(open_d.key_hi, 0xFF, SIFT_BOUND_BYTES);
		if (ks->n_in_vals > 0)
			return sift_f2_part_overlaps(&open_d, ks);
		for (int i = 0; i < ks->n; i++)
		{
			const SiftF2KeyRange *r = ks->n > SIFT_F2_MAX_RANGES ? &ks->overflow[i] : &ks->range[i];

			if (sift_manifest_overlaps(e->key_lo, e->key_hi, r->has_lo ? r->lo : NULL, r->has_hi ? r->hi : NULL))
				return true;
		}
		return false;
	}
	else
	{
		SiftPartDesc closed_d = d;

		memcpy(closed_d.key_lo, e->key_lo, SIFT_BOUND_BYTES);
		memcpy(closed_d.key_hi, e->key_hi, SIFT_BOUND_BYTES);
		return sift_f2_part_overlaps(&closed_d, ks);
	}
}

static bool
slab_href_wanted(Relation rel, const F2Scan *s, const SiftPartitionEntry *e, BlockNumber l0_head)
{
	uint32		n = 0;
	SiftL0HeapRef *refs = sift_l0_href_refs(rel, e->part_id, l0_head, &n);
	const BlockNumber lo_blk = (BlockNumber) (s->tid_lo >> 16);
	const BlockNumber hi_blk = (BlockNumber) ((s->tid_hi - 1) >> 16);
	bool		any = false;

	if (n == 0)
		return false;
	if (s->tid_range && s->tid_lo >= s->tid_hi)
	{
		pfree(refs);
		return false;
	}
	for (uint32 i = 0; i < n; i++)
	{
		const BlockNumber blk = ItemPointerGetBlockNumberNoCheck(&refs[i].ctid);
		const uint64 tid = sift_f2_tid(&refs[i].ctid);
		float4		score;

		if (s->tid_range && (blk < lo_blk || blk > hi_blk))
			continue;
		if (s->bridge != NULL && sift_tidbridge_probe_tid(s->bridge, tid, &score) == SIFT_TIDPROBE_NO)
			continue;
		any = true;
		break;
	}
	pfree(refs);
	return any;
}

static bool
slab_batch_chain_wanted(Relation rel, const F2Scan *s, const SiftPartitionEntry *e, BlockNumber l0_head)
{
	bool		any = false;

	for (BlockNumber blk = l0_head; blk != InvalidBlockNumber;)
	{
		Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
		Page		pg = BufferGetPage(buf);
		const SiftL0SlabPageData *sl = (const SiftL0SlabPageData *) SiftPageGetData(pg);
		uint32		used = SiftPageGetUsed(pg);
		uint32		off = sizeof(SiftL0SlabPageData);

		sift_page_expect(rel, pg, blk, SIFT_PT_L0_SLAB, 0, (uint32) e->part_id);
		if (sl->magic != SIFT_L0_SLAB_MAGIC || !sift_l0_slab_sum_ok(pg, false))
		{
			UnlockReleaseBuffer(buf);
			return true;
		}
		for (int i = 0; i < sl->nbatches; i++)
		{
			const SiftL0BatchHeader *b = (const SiftL0BatchHeader *) (SiftPageGetData(pg) + off);
			SiftPartDesc bd = {.part_gen = UINT64_MAX};

			if (off + SIFT_L0_COMPACT_HDR > used || b->bytes % 8 != 0 || off + b->bytes > used || (b->flags & SIFT_L0_BATCH_ROW_COMPACT) != 0)
			{
				UnlockReleaseBuffer(buf);
				return true;
			}
			memcpy(bd.key_lo, b->key_lo, SIFT_BOUND_BYTES);
			memcpy(bd.key_hi, b->key_hi, SIFT_BOUND_BYTES);
			if (sift_f2_part_overlaps(&bd, &s->keys))
			{
				any = true;
				break;
			}
			off += b->bytes;
		}
		if (any)
		{
			UnlockReleaseBuffer(buf);
			break;
		}
		blk = sl->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return any;
}

bool
sift_f2_slab_wanted(Relation rel, const F2Scan *s, const SiftPartitionEntry *e, const SiftPartTailView *tv)
{
	BlockNumber l0_head = tv != NULL ? tv->l0_head : InvalidBlockNumber;

	if (!sift_f2_l0_bounds_wanted(tv, &s->keys, &s->time, sift_f2_spec_key_sig(&sift_f2_rel(rel)->spec)))
		return false;
	if ((s->tid_range || s->bridge != NULL) && !sift_l0_slab_is_dir(rel, e->part_id, l0_head) &&
		sift_l0_slab_is_href(rel, e->part_id, l0_head))
		return slab_href_wanted(rel, s, e, l0_head);
	if ((s->keys.n_in_vals > 0 || s->keys.n > 1 || s->keys.hull.has_lo || s->keys.hull.has_hi) &&
		!sift_l0_slab_is_dir(rel, e->part_id, l0_head) &&
		!sift_l0_slab_is_href(rel, e->part_id, l0_head))
		return slab_batch_chain_wanted(rel, s, e, l0_head);
	return true;
}

static void
f2_deferred_load_leaves(void *ctx, const int *leaves, int nleaves, const uint64 *mask, int n)
{
	F2DeferredLoadCtx *d = ctx;
	MemoryContext old = MemoryContextSwitchTo(d->gcx);
	int		   *chunks;
	int			nc = 0;
	uint16		arows[SIFT_POINT_ROWS_MAX];
	int			nrows = 0;
	const uint16 *rows = NULL;
	bool		any_decoded = false;

	if (nleaves <= 0)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (d->has_cdi)
	{
		const SiftColDeltaGranMap *gm = sift_cdi_map_granule(d->pp->cd_map, d->g);

		if (gm != NULL)
		{
			int		   *extra = palloc(d->schema->ncols * sizeof(int));
			int			nextra = sift_cdi_gran_group_leaves(gm, sift_cdi_schema_parent(d->schema, d->gcx),
															d->schema->ncols, extra, d->schema->ncols);

			if (nextra > 0)
			{
				int		   *merged = palloc((nleaves + nextra) * sizeof(int));

				memcpy(merged, leaves, nleaves * sizeof(int));
				memcpy(merged + nleaves, extra, nextra * sizeof(int));
				leaves = merged;
				nleaves += nextra;
				mask = NULL;
			}
			pfree(extra);
		}
	}
	chunks = palloc(nleaves * sizeof(int));
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		if (leaf >= 0 && d->views[leaf].isnull == NULL && !d->lg->loaded[leaf + 1])
			chunks[nc++] = leaf + 1;
	}
	if (nc > 0)
		sift_lazy_granule_load(d->rel, d->lg, chunks, nc);
	pfree(chunks);
	if (mask != NULL && n == d->n)
	{
		uint32		nlive = 0;

		for (int w = 0; w < (n + 63) / 64; w++)
			nlive += sift_pc64(mask[w]);
		nrows = sift_f2_scan_active_rows(mask, nlive, n, arows);
		rows = nrows > 0 ? arows : NULL;
	}
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];
		bool		want_dict = false;

		if (leaf < 0)
			continue;
		if (d->views[leaf].isnull == NULL)
		{
			if (d->s->sink_dict != NULL)
				for (int j = 0; j < d->s->nsink_leaves; j++)
					if (d->s->sink_leaves[j] == leaf && d->s->sink_dict[j])
					{
						want_dict = true;
						break;
					}
			d->views[leaf] = sift_f2_decode_view(&d->schema->cols[leaf], d->v, leaf, d->n, want_dict, rows, nrows);
			if (d->s->grans != NULL)
				d->s->grans->bytes_decoded += sift_f2_colview_decoded_bytes(&d->views[leaf], d->n, rows, nrows);
			any_decoded = true;
		}
		if (d->schema->cols[leaf].path[0] != '\0' && d->views[leaf].xpay == NULL)
			sift_f2_decode_payloads(d->v, leaf, &d->views[leaf]);
	}
	if (any_decoded && d->has_cdi)
		(void) sift_cdi_map_patch(d->pp->cd_map, d->schema, d->g, d->views, NULL, d->n, d->gcx);
	MemoryContextSwitchTo(old);
}

typedef struct F2GroupLoadCtx
{
	Relation	rel;
	const SiftColSchema *schema;
	SiftLazyGranule *lg;
	const SiftGranuleView *v;
	ColView    *views;
	int			n;
} F2GroupLoadCtx;

static void
load_group_leaves_sparse(void *ctx, const int *leaves, int nleaves)
{
	F2GroupLoadCtx *g = ctx;
	int		   *chunks = palloc(nleaves * sizeof(int));
	int			nc = 0;

	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		if (leaf >= 0 && leaf < g->schema->ncols && g->views[leaf].isnull == NULL && !g->lg->loaded[leaf + 1])
			chunks[nc++] = leaf + 1;
	}
	if (nc > 0)
		sift_lazy_granule_load(g->rel, g->lg, chunks, nc);
	pfree(chunks);
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		if (leaf >= 0 && leaf < g->schema->ncols && g->views[leaf].isnull == NULL)
			g->views[leaf] = sift_f2_decode_view(&g->schema->cols[leaf], g->v, leaf, g->n, false, NULL, 0);
	}
}

static bool
load_decode_payload(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftLazyGranule *lg,
					const SiftGranuleView *v, const uint64 *mask, uint32 nlive, int n,
					uint16 *arows, ColView *views, bool payload_tids, uint64 **tids_out,
					const SiftColDeltaGranMap *gm, const SiftPendDelIndex *px, MemoryContext gcx, MemoryContext outer_cx)
{
	const bool	defer = s->sink != NULL && s->sink_deferred;
	const int	nrows = defer ? 0 : sift_f2_scan_active_rows(mask, nlive, n, arows);
	const uint16 *rows = nrows > 0 ? arows : NULL;
	bool		hit = false;

	if (defer)
	{
		if (payload_tids && !lg->loaded[SIFT_COL_TID_IDX])
		{
			const int	chunk = SIFT_COL_TID_IDX;

			sift_lazy_granule_load(rel, lg, &chunk, 1);
		}
	}
	else
	{
		load_payload_chunks(rel, s, lg, payload_tids);
		sift_f2_scan_decode_payload_views(s, schema, v, n, rows, nrows, views);
	}
	if (payload_tids)
	{
		*tids_out = palloc(n * sizeof(uint64));
		sift_granule_tids_head(v, s->rowwin.fwd && s->cd == NULL ? sift_f2_scan_rows_to(mask, n) : n, *tids_out);
	}
	if (gm != NULL)
	{
		if (defer)
		{
			if (payload_tids)
				sift_cdi_remap_tids(gm, *tids_out, n);
			hit = sift_cdi_gran_remaps(gm) && px != NULL;
		}
		else
		{
			F2GroupLoadCtx gl = {rel, schema, lg, v, views, n};

			sift_cdi_patch_granule(gm, schema->ncols, sift_cdi_schema_parent(schema, gcx), views, payload_tids ? *tids_out : NULL, n, gcx, load_group_leaves_sparse, &gl);
			hit = sift_cdi_gran_remaps(gm) && px != NULL;
		}
	}
	MemoryContextSwitchTo(outer_cx);
	return hit;
}

static void
emit_deferred_batch(Relation rel, F2Scan *s, const SiftPart *part, const PartPreds *pp, const SiftColSchema *schema, SiftLazyGranule *lg,
					SiftGranuleView *v, uint32 g, ColView *views, uint64 *tids,
					uint64 *sink_live, uint64 *sink_maybe, int n, bool has_cdi,
					MemoryContext gcx, MemoryContext outer_cx)
{
	F2DeferredLoadCtx dctx = {rel, s, part, pp, schema, lg, v, g, views, n, has_cdi, gcx, outer_cx};
	SiftF2Batch batch = {.views = views,.tid = tids,.live = sink_live,.maybe = sink_maybe,.scores = s->bscores,.part = s->part,.n = n,
		.load_leaves = s->sink_deferred ? f2_deferred_load_leaves : NULL,
		.load_elems = s->sink_deferred ? sift_f2_deferred_load_elems : NULL,
		.leaf_zone = s->sink_deferred ? sift_f2_deferred_leaf_zone : NULL,
		.load_ctx = s->sink_deferred ? &dctx : NULL};

	sift_f2_call_sink(s, &batch);
}

static void
emit_rows_mask(F2Scan *s, const SiftColSchema *schema, const ColView *views, const uint64 *tids,
			   const uint64 *mask, const uint64 *live_mask, int nwords,
			   bool check_pdel, const SiftPendDelIndex *px)
{
	for (int w = 0; w < nwords; w++)
		for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
		{
			int			r = w * 64 + pg_rightmost_one_pos64(bits);

			if (check_pdel && sift_pdel_idx_has(px, tids[r]))
				continue;
			sift_f2_scan_emit(s, schema, tids[r],
							  live_mask == NULL || ((live_mask[w] >> (r & 63)) & 1) ? V_YES : V_MAYBE,
							  views, r);
		}
}

void
sift_f2_scan_run_granule(Relation rel, F2Scan *s, const SiftColSchema *schema, const SiftPart *part, const PartPreds *pp, const SiftDvGran *dg,
						  const SiftPendDelIndex *px, Snapshot snap, MemoryContext gcx, uint32 g, SiftLazyGranule *lg,
						  bool *decided, const bool *exceptions, const uint64 *mask, int ncand, const uint16 *cand, bool pend_hit,
						  const SiftZone *stride_zone, MemoryContext outer_cx)
{
	SiftGranuleView v = sift_granule_open_part(rel, part, lg->rec, lg->gd.data_len, &lg->gd);
	int			n = lg->gd.nrows;
	uint64		dead[SIFT_DV_MASK_WORDS],
				active[SIFT_CFILT_WORDS + 2] = {0},
				sink_live[SIFT_CFILT_WORDS + 2] = {0},
				sink_maybe[SIFT_CFILT_WORDS + 2] = {0};
	uint32		live;
	uint16		arows[SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
	int			nrows;
	const uint16 *rows;
	ColView    *views;
	uint64	   *tids;
	bool		any_dead = false,
				few;

	if (ncand >= 0 && s->cands != NULL)
	{
		const int	chunk = s->cands->pred->col + 1;
		uint64		bytes = sift_lazy_granule_load(rel, lg, &chunk, 1);

		if (s->grans != NULL)
			s->grans->bytes_compressed += bytes;
		ncand = sift_point_cands_verify(s->cands, &v, (uint16 *) cand, ncand);
		decided[s->cands->pred_idx] = true;
		if (s->grans != NULL)
			s->grans->point_rows += ncand;
	}
	if (ncand >= 0)
		for (int i = 0; i < ncand; i++)
			active[cand[i] >> 6] |= UINT64CONST(1) << (cand[i] & 63);
	else
	{
		memset(active, 0xFF, n / 64 * sizeof(uint64));
		if (n & 63)
			active[n / 64] = (UINT64CONST(1) << (n & 63)) - 1;
	}
	sift_scan_mask_intersect(mask, active, n);
	if (stride_zone != NULL)
	{
		if (sift_part_section(part, SEC_GRANULE_TSTRIDE) != NULL &&
			!sift_f2_exc_has(pp->exc, pp->nexc, g, pp->stride_leaf) &&
			!(stride_zone->min >= pp->stride_lo && stride_zone->max <= pp->stride_hi))
		{
			SiftTimeStride *strides;
			int			ns;

			strides = sift_part_read_tstride(rel, part, g, &ns);
			if (ns != (n + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride count does not match granule %u.", g);
			for (int i = 0; i < ns; i++)
				if (!sift_time_meets(strides[i].time_min, strides[i].time_max, pp->stride_lo, pp->stride_hi))
				{
					uint64	   *words = active + i * (SIFT_TSTRIDE_ROWS / 64);

					F2_STAT_ADD(strides_pruned, sift_col_bits_any(words, SIFT_TSTRIDE_ROWS));
					memset(words, 0, SIFT_TSTRIDE_ROWS / 8);
				}
			pfree(strides);
		}
	}
	else
		sift_f2_scan_stride_mask(rel, part, pp, g, n, active);
	{
		bool		dv_done = false;
		const int	nwords = (n + 63) / 64;
		bool		all_decided = true;
		const bool	need_tids = !(s->tids_unneeded && !pend_hit);
		const SiftColDeltaGranMap *gm = sift_cdi_map_granule(pp->cd_map, g);
		const bool	has_cdi = gm != NULL;

		tids = NULL;
		live = sift_f2_scan_bridge_probe(rel, s, pp->cd_map, g, lg, &v, dg, px, pend_hit, snap, active, &tids, dead, &any_dead, &dv_done) == 0
			? 0 : sift_f2_filter_chunks(rel, s, g, lg, &v, pp, exceptions, decided, active);
		if (live == 0)
		{
			F2_STAT(late_skipped);
			return;
		}
		if (s->rowwin.hi != 0 && (live = sift_f2_scan_window(s, active, n)) == 0)
			return;
		few = s->heap_decide && s->bridge != NULL && sift_f2_scan_few_rows(active, n);
		if (sift_f2_scan_bitmap_answers(s, decided, pend_hit, few))
		{
			sift_f2_scan_sink_bitmap(s, schema, dg, snap, active, n);
			return;
		}
		for (int k = 0; k < s->npreds; k++)
			if (!decided[k])
			{
				all_decided = false;
				break;
			}
		if (!dv_done && dg != NULL)
			any_dead = sift_dv_mask64(dg, snap, dead) > 0;
		if (any_dead)
			f2_note_dirty_granule(s, (uint32) n);
		if (any_dead && !dv_done)
		{
			uint32		alive = 0;

			for (int w = 0; w < nwords; w++)
			{
				active[w] &= ~dead[w];
				alive += sift_pc64(active[w]);
			}
			live = alive;
			if (live == 0)
			{
				F2_STAT(late_skipped);
				return;
			}
		}
		views = palloc0(schema->ncols * sizeof(ColView));
		if (few)
		{
			const Verdict hv = sift_f2_heap_verdict(s, decided);

			MemoryContextSwitchTo(outer_cx);
			if (s->sink != NULL)
			{
				if (hv == V_MAYBE && !s->sink_maybe)
					sift_f2_sink_verdict(s, V_MAYBE, sink_live, sink_maybe, 0);
				memcpy(hv == V_YES ? sink_live : sink_maybe, active, nwords * sizeof(uint64));
				emit_deferred_batch(rel, s, part, pp, schema, lg, &v, g, views, tids, sink_live, sink_maybe, n, has_cdi, gcx, outer_cx);
			}
			else if (hv != V_NO)
				for (int w = 0; w < nwords; w++)
					for (uint64 bits = active[w]; bits != 0; bits &= bits - 1)
						sift_f2_scan_emit(s, schema, tids[w * 64 + pg_rightmost_one_pos64(bits)], hv, views, w * 64 + pg_rightmost_one_pos64(bits));
			return;
		}
		if (all_decided)
		{
			const bool	payload_tids = need_tids && tids == NULL;

			pend_hit |= load_decode_payload(rel, s, schema, lg, &v, active, live, n, arows,
											views, payload_tids, &tids, gm, px, gcx, outer_cx);
			if (s->sink != NULL)
			{
				memcpy(sink_live, active, nwords * sizeof(uint64));
				if (pend_hit && !dv_done)
					for (int w = 0; w < nwords; w++)
						for (uint64 bits = sink_live[w]; bits != 0; bits &= bits - 1)
						{
							int			r = w * 64 + pg_rightmost_one_pos64(bits);

							if (sift_pdel_idx_has(px, tids[r]))
								sink_live[w] &= ~(UINT64CONST(1) << (r & 63));
						}
				emit_deferred_batch(rel, s, part, pp, schema, lg, &v, g, views, tids, sink_live, sink_maybe, n, has_cdi, gcx, outer_cx);
			}
			else
				emit_rows_mask(s, schema, views, tids, active, NULL, nwords, pend_hit && !dv_done, px);
			return;
		}
		/* Two-stage late materialization: evaluate residual predicates before loading or decoding payload columns */
		load_pred_chunks(rel, s, schema, lg, decided);
		nrows = sift_f2_scan_active_rows(active, live, n, arows);
		rows = nrows > 0 ? arows : NULL;
		sift_f2_scan_decode_pred_views(s, schema, &v, decided, n, rows, nrows, views);
		if (gm != NULL)
		{
			F2GroupLoadCtx gl = {rel, schema, lg, &v, views, n};

			sift_cdi_patch_granule(gm, schema->ncols, sift_cdi_schema_parent(schema, gcx), views, NULL, n, gcx, load_group_leaves_sparse, &gl);
			pend_hit |= sift_cdi_gran_remaps(gm) && px != NULL;
		}
		{
			uint64		res_active[SIFT_CFILT_WORDS + 2] = {0};
			uint32		res_n = 0;
			bool		has_maybe = false,
						payload_tids;

			for (int w = 0; w < nwords; w++)
				for (uint64 bits = active[w]; bits != 0; bits &= bits - 1)
				{
					int			r = w * 64 + pg_rightmost_one_pos64(bits);
					Verdict		verdict = sift_f2_row_verdict(schema, s, views, decided, r);

					if (verdict == V_NO)
						continue;
					sink_live[w] |= (uint64) (verdict == V_YES) << (r & 63);
					sink_maybe[w] |= (uint64) (verdict == V_MAYBE) << (r & 63);
					has_maybe |= verdict == V_MAYBE;
					res_active[w] |= UINT64CONST(1) << (r & 63);
					res_n++;
				}
			if (res_n == 0)
			{
				F2_STAT(late_skipped);
				return;
			}
			payload_tids = (need_tids || pend_hit || has_maybe) && tids == NULL;
			pend_hit |= load_decode_payload(rel, s, schema, lg, &v, res_active, res_n, n, arows,
											views, payload_tids, &tids, gm, px, gcx, outer_cx);
			if (pend_hit && !dv_done)
				for (int w = 0; w < nwords; w++)
					for (uint64 bits = res_active[w]; bits != 0; bits &= bits - 1)
					{
						int			r = w * 64 + pg_rightmost_one_pos64(bits);

						if (sift_pdel_idx_has(px, tids[r]))
						{
							sink_live[w] &= ~(UINT64CONST(1) << (r & 63));
							sink_maybe[w] &= ~(UINT64CONST(1) << (r & 63));
							res_active[w] &= ~(UINT64CONST(1) << (r & 63));
						}
					}
			if (s->sink != NULL)
			{
				if (!s->sink_maybe)
					for (int w = 0; w < nwords; w++)
						if (sink_maybe[w] != 0)
							sift_f2_sink_verdict(s, V_MAYBE, sink_live, sink_maybe, w * 64 + pg_rightmost_one_pos64(sink_maybe[w]));
				emit_deferred_batch(rel, s, part, pp, schema, lg, &v, g, views, tids, sink_live, sink_maybe, n, has_cdi, gcx, outer_cx);
			}
			else
				emit_rows_mask(s, schema, views, tids, res_active, sink_live, nwords, false, NULL);
		}
	}
}

static bool
point_zone(Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, int col, uint32 g, SiftZone *out)
{
	if (zs == NULL || col < 0 || (uint32) col >= part->hdr.ncols ||
		zs->len != (uint64) part->hdr.ncols * part->hdr.ngranules * sizeof(SiftZone))
		return false;
	sift_part_read_section_bytes(rel, part, zs, ((uint64) col * part->hdr.ngranules + g) * sizeof(SiftZone), sizeof(SiftZone), out);
	return true;
}

static void
ensure_exc(Relation rel, F2Scan *s, const SiftColDeltaPartMap *cd_map, const SiftColSchema *schema,
		   const SiftPart *part, bool *exc_loaded, const SiftVariantExcSummary **exc, int *nexc)
{
	uint64		len;

	if (*exc_loaded)
		return;
	*exc = sift_part_read_section(rel, part, SEC_VARIANT_EXC, &len);
	*nexc = *exc != NULL ? (int) (len / sizeof(SiftVariantExcSummary)) : 0;
	*exc = sift_cdi_map_exceptions(s, cd_map, schema, *exc, nexc);
	*exc_loaded = true;
}

static void
sparse_prefetch_granules(Relation rel, F2Scan *s, const SiftPart *part, const SiftGranuleDesc *gds, const int *surv, int nsurv)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint64		pages[SPARSE_PART_MAX_GRANULES * 16];
	uint32		np = 0;

	if (s->survey || gs == NULL || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) || part->remote != NULL || part->wide != NULL || nsurv == 0)
		return;
	for (int i = 0; i < nsurv && np < lengthof(pages); i++)
	{
		const SiftGranuleDesc *gd = &gds[surv[i]];
		uint64		first,
					last;

		if (gd->data_len == 0)
			continue;
		first = SIFT_PAYLOAD_PAGE(gs->off + gd->data_off);
		last = SIFT_PAYLOAD_PAGE(gs->off + gd->data_off + gd->data_len - 1);
		for (uint64 k = 0, cnt = last - first + 1; k < cnt && np < lengthof(pages); k++)
		{
			const uint64 p = first + k;

			if (np > 0 && p <= pages[np - 1])
				continue;
			if (np > 0 && p <= pages[np - 1] + SIFT_PF_MAX_GAP_PAGES)
				while (pages[np - 1] < p && np < lengthof(pages))
				{
					const uint64 next = pages[np - 1] + 1;

					pages[np++] = next;
				}
			else
				pages[np++] = p;
		}
	}
	if (np < SIFT_PF_MIN_PAGES)
		return;
	{
		SiftBlockReq *reqs = palloc(np * sizeof(SiftBlockReq));
		SiftExtentReadStream ios;
		SiftIoBufMeta meta;
		Buffer		buf;

		for (uint32 i = 0; i < np; i++)
			reqs[i] = (SiftBlockReq) {.blkno = sift_part_page_block(part, pages[i]),.logical_page = (uint32) pages[i]};
		sift_ios_begin_reqs(&ios, rel, reqs, np, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, SIFT_IOS_SELECTIVE);
		while ((buf = sift_ios_next(&ios, &meta)) != InvalidBuffer)
			UnlockReleaseBuffer(buf);
		sift_ios_end(&ios);
		pfree(reqs);
	}
	F2_STAT_ADD(prefetched, np);
	if (s->grans != NULL)
	{
		s->grans->aio_batches++;
		s->grans->aio_blocks += np;
	}
}

bool
sift_f2_sparse_part_scan(Relation rel, F2Scan *s, const SiftF2Rel *f, const SiftColSchema *schema, const SiftPartitionEntry *e,
						 const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPartDesc *d, const SiftPendDelIndex *px, Snapshot snap)
{
	uint32		gids[SPARSE_PART_MAX_GRANULES];
	uint32		ng;
	MemoryContext old;

	if (s->router == NULL || d->ngranules == 0 || s->preloaded != NULL || s->cands != NULL ||
		(s->npreds == 0 && (s->part_dict_sink != NULL || s->zone_sink != NULL)) ||
		(sift_cache_limit_bytes() > 0 && sift_f2_pin_is_cached(rel, sift_f2_store_open(rel), d)))
		return false;
	ng = sift_scope_router_part_granules(s->router, d->part_gen, d->ngranules, gids, SPARSE_PART_MAX_GRANULES);
	if (ng > SPARSE_PART_MAX_GRANULES)
		return false;
	if (ng == 0)
		return true;

	old = CurrentMemoryContext;
	MemoryContextSwitchTo(s->part_cx != NULL ? s->part_cx : (s->part_cx = sift_mem_allocset_create(s->cx, "sift f2 scan part")));
	MemoryContextReset(s->part_cx);
	PG_TRY();
	{
		SiftPart   *part = sift_part_open_desc(rel, d, (uint32) e->part_id);
		const SiftSecDirEntry *zs = sift_part_section(part, SEC_ZONES);
		const SiftSecDirEntry *ts = sift_f2_bridge_needs_tix(px != NULL, s->bridge, s->tid_range) ? sift_part_section(part, SEC_TID_INDEX) : NULL;
		const bool	patched = tv != NULL ? tv->has_col_delta : false;
		bool		exc_loaded = sift_part_section(part, SEC_VARIANT_EXC) == NULL && !patched;
		const SiftVariantExcSummary *exc = NULL;
		int			nexc = 0;
		SiftGranuleDesc gds[SPARSE_PART_MAX_GRANULES];
		SiftTidIndexEntry tix[SPARSE_PART_MAX_GRANULES];
		bool		has_tix[SPARSE_PART_MAX_GRANULES] = {false};
		const size_t np = Max(s->npreds, 1);
		bool	   *decided = palloc0((Size) SPARSE_PART_MAX_GRANULES * np);
		bool	   *exceptions = palloc0((Size) SPARSE_PART_MAX_GRANULES * np);
		SiftZone   *pred_z = palloc0((Size) SPARSE_PART_MAX_GRANULES * np * sizeof(SiftZone));
		bool	   *has_pred_z = palloc0((Size) SPARSE_PART_MAX_GRANULES * np);
		int			surv[SPARSE_PART_MAX_GRANULES];
		int			nsurv = 0;
		PartPreds	pp = {0};
		bool		pp_ok = true;
		SiftDv	   *dv = NULL;
		bool		dv_loaded = d->dv_blk == InvalidBlockNumber;
		int			stride_pred = -1;
		int			stride_leaf = -1;
		int64		stride_lo = 0,
					stride_hi = 0;
		MemoryContext gcx;

		s->part = d;
		s->tids_unneeded = false;
		pp.cd_map = sift_cdi_scan_begin_part(s, NULL, rel, schema, e, tv, snap_manifest_ver, part, snap);
		F2_STAT(parts_read);
		part->read_page = palloc0(sizeof(SiftPartReadPage));

		for (uint32 i = 0; i < ng; i++)
			gds[i] = sift_part_read_gdesc(rel, part, gids[i]);
		sift_f2_sparse_preload_zones(rel, part, zs, schema, s->preds, s->npreds, gids, ng, pred_z, has_pred_z);
		SiftZone  **zone_by_leaf = s->nzones > 0 ? sift_f2_prune_preload_zones(rel, s->zones, s->nzones, part, zs, NULL) : NULL;

		for (uint32 i = 0; i < ng; i++)
		{
			const uint32 g = gids[i];
			const uint64 *mask = s->row_mask != NULL ? s->row_mask->rows(s->row_mask->arg, s->part->part_gen, g) : NULL;
			bool		skip = false;

			CHECK_FOR_INTERRUPTS();
			if (mask != NULL && sift_scan_mask_empty(mask, gds[i].nrows))
			{
				F2_GRANS(s, pruned_tid);
				continue;
			}
			if (s->bound != NULL && s->bound->active)
			{
				SiftZone	bz;

				if (point_zone(rel, part, zs, s->sink_leaves[s->bound_sink_leaf], g, &bz))
				{
					bool		bexc;

					if (!exc_loaded)
						ensure_exc(rel, s, pp.cd_map, schema, part, &exc_loaded, &exc, &nexc);
					bexc = sift_f2_exc_has(exc, nexc, g, s->sink_leaves[s->bound_sink_leaf]);
					if (sift_f2_bound_excludes(s->bound, &bz, bexc))
					{
						F2_STAT(zone_skipped);
						F2_GRANS(s, pruned_zone);
						continue;
					}
				}
			}
			if (s->nzones > 0)
			{
				if (!exc_loaded)
					ensure_exc(rel, s, pp.cd_map, schema, part, &exc_loaded, &exc, &nexc);
				if (sift_f2_zones_exclude_part(rel, s, schema, part, zs, (const SiftZone *const *) zone_by_leaf, g, gds[i].nrows, exc, nexc))
				{
					F2_STAT(zone_skipped);
					F2_GRANS(s, pruned_zone);
					continue;
				}
			}
			/* Cheap numeric/int/date/float predicates first; defer string/exc reads until needed. */
			for (int pass = 0; pass < 2 && !skip; pass++)
				for (int k = 0; k < s->npreds && !skip; k++)
				{
					const int	col = s->preds[k].col;
					const bool	cheap = schema->cols[col].store != SIFT_COLS_STR;

					if ((pass == 0) != cheap)
						continue;
					if (!has_pred_z[i * np + k] && !(has_pred_z[i * np + k] = point_zone(rel, part, zs, col, g, &pred_z[i * np + k])))
						continue;
					{
						ZoneVerdict zv = sift_f2_zone_verdict(&schema->cols[col], &s->preds[k], &pred_z[i * np + k], gds[i].nrows, false, &s->psets[k]);

						if (zv == Z_NONE || zv == Z_ALL)
						{
							if (!exc_loaded)
								ensure_exc(rel, s, pp.cd_map, schema, part, &exc_loaded, &exc, &nexc);
							exceptions[i * np + k] = patched ? sift_f2_exc_has(exc, nexc, g, col)
								: sift_f2_exc_blocks_pred(rel, NULL, part, &schema->cols[col], &s->preds[k], exc, nexc, g, col);
							if (!exceptions[i * np + k])
							{
								skip = zv == Z_NONE;
								decided[i * np + k] = zv == Z_ALL;
							}
						}
					}
				}
			if (skip)
			{
				F2_STAT(zone_skipped);
				F2_GRANS(s, pruned_zone);
				continue;
			}
			if (ts != NULL && ts->len == (uint64) part->hdr.ngranules * sizeof(SiftTidIndexEntry))
			{
				sift_part_read_section_bytes(rel, part, ts, (uint64) g * sizeof(SiftTidIndexEntry), sizeof(SiftTidIndexEntry), &tix[i]);
				has_tix[i] = true;
				if (sift_f2_bridge_granule_excluded(s->bridge, sift_cdi_map_remaps(pp.cd_map, g), tix[i].tid_min, tix[i].tid_max, tix[i].blk_bloom))
				{
					F2_GRANS(s, pruned_search);
					if (s->bridge_skipped)
						(*s->bridge_skipped)++;
					continue;
				}
				if (s->bridge_seen)
					(*s->bridge_seen)++;
				if (s->tid_range && sift_f2_tid_range_excludes(s->tid_lo, s->tid_hi, sift_cdi_map_remaps(pp.cd_map, g), tix[i].tid_min, tix[i].tid_max))
				{
					F2_GRANS(s, pruned_tid);
					continue;
				}
			}
			else if (s->bridge_seen)
				(*s->bridge_seen)++;
			if (nsurv < SPARSE_PART_MAX_GRANULES)
				surv[nsurv++] = (int) i;
		}
		if (nsurv == 0)
			goto done_part;

		if (!exc_loaded)
			ensure_exc(rel, s, pp.cd_map, schema, part, &exc_loaded, &exc, &nexc);
		if (nexc > 0)
			for (int j = 0; j < nsurv; j++)
		{
			const int	i = surv[j];
			const uint32 g = gids[i];

			for (int k = 0; k < s->npreds; k++)
			{
				exceptions[i * np + k] = patched ? sift_f2_exc_has(exc, nexc, g, s->preds[k].col)
					: sift_f2_exc_blocks_pred(rel, NULL, part, &schema->cols[s->preds[k].col], &s->preds[k], exc, nexc, g, s->preds[k].col);
				if (exceptions[i * np + k])
					decided[i * np + k] = false;
			}
		}

		pp.exc = exc;
		pp.nexc = nexc;
		pp_ok = sift_f2_scan_part_preds(rel, s, schema, part, exc, nexc, &pp);
		if (!pp_ok)
		{
			F2_STAT(part_pruned);
			if (s->grans != NULL)
				s->grans->pruned_dict += nsurv;
			goto done_part;
		}
		if (s->lf.af.granules_seen == 0)
			sift_f2_seed_filter(rel, part, d, s->preds, s->npreds, &s->lf.af);
		if (s->npreds > 0 && s->part_sink != NULL)
			sift_f2_call_part_sink(s, s->part, false, &s->tids_unneeded);
		s->tids_unneeded &= !patched;

		if (s->npreds > 0 && sift_part_section(part, SEC_GRANULE_TSTRIDE) != NULL)
		{
			bool		use = false;

			stride_leaf = f->spec.time_col - 1;
			if (stride_leaf >= 0 && sift_f2_time_window_leaf(stride_leaf, s->preds, s->npreds, &use, &stride_lo, &stride_hi) && use)
			{
				pp.stride_leaf = stride_leaf;
				pp.stride_lo = stride_lo;
				pp.stride_hi = stride_hi;
				for (int k = 0; k < s->npreds; k++)
					if (s->preds[k].col == stride_leaf)
						stride_pred = k;
			}
		}

		if (pp.skip != NULL)
		{
			int			kept = 0;

			for (int j = 0; j < nsurv; j++)
			{
				const int	i = surv[j];
				const uint32 g = gids[i];
				bool		ok = true;

				for (int k = 0; k < s->npreds; k++)
					if (pp.sq[k] != NULL && !decided[i * np + k] && !exceptions[i * np + k])
					{
						SiftSkipVerdict sv;
						SiftSkipKind kind = 0;

						F2_STAT(skip_probed);
						sv = sift_skip_probe_kind(rel, part, pp.skip, pp.sq[k], g, has_pred_z[i * np + k] && pred_z[i * np + k].nnull == 0, &kind);
						if (sv == SIFT_SKIP_PRUNE)
						{
							F2_STAT(skip_pruned);
							if (sift_skip_kind_is_bloom(kind))
								F2_GRANS(s, pruned_bloom);
							else
								F2_GRANS(s, pruned_skip);
							ok = false;
							break;
						}
						if (sv == SIFT_SKIP_ALL_MATCH)
							decided[i * np + k] = true;
					}
				if (ok)
					surv[kept++] = i;
			}
			nsurv = kept;
		}
		if (nsurv == 0)
			goto done_part;

		if (s->survey)
		{
			s->survey_granules += nsurv;
			goto done_part;
		}

		sparse_prefetch_granules(rel, s, part, gds, surv, nsurv);

		gcx = sift_mem_allocset_create(s->cx, "sift f2 granule");
		for (int j = 0; j < nsurv; j++)
		{
			const int	i = surv[j];
			const uint32 g = gids[i];
			const uint64 *mask = s->row_mask != NULL ? s->row_mask->rows(s->row_mask->arg, s->part->part_gen, g) : NULL;
			bool		pend_hit = sift_f2_pending_granule(pp.cd_map, g, px, has_tix[i] ? &tix[i] : NULL);
			const SiftDvGran *dg;
			MemoryContext gold;
			uint16		cand[SIFT_GRANULE_ROWS / SIFT_NULL_SPARSE_MAX_DIV + 1];
			int			ncand;
			SiftLazyGranule lg;
			const SiftZone *szp = NULL;
			bool	   *gdec;

			CHECK_FOR_INTERRUPTS();
			if (!dv_loaded)
			{
				SiftGranuleDesc *all_dir = sift_part_granule_dir(rel, part);
				uint16	   *rows = palloc(sizeof(uint16) * part->hdr.ngranules);

				for (uint32 gg = 0; gg < part->hdr.ngranules; gg++)
					rows[gg] = all_dir[gg].nrows;
				dv = sift_dv_read(rel, d, (uint32) e->part_id, rows);
				pfree(rows);
				pfree(all_dir);
				dv_loaded = true;
			}
			dg = dv != NULL ? sift_dv_granule(dv, g) : NULL;
			if (mask == NULL && s->gran_sink != NULL && s->bridge == NULL)
			{
				const SiftZone *offer_zones[SIFT_KEY_COLS_MAX + 32];
				bool		offer_exc[SIFT_KEY_COLS_MAX + 32];
				const SiftZone **oz = (size_t) s->npreds <= lengthof(offer_zones) ? offer_zones : palloc(np * sizeof(SiftZone *));
				bool	   *oe = (size_t) s->npreds <= lengthof(offer_exc) ? offer_exc : palloc(np);
				MemoryContext call_old;
				bool		answered;

				for (int k = 0; k < s->npreds; k++)
				{
					if (!has_pred_z[i * np + k])
						has_pred_z[i * np + k] = point_zone(rel, part, zs, s->preds[k].col, g, &pred_z[i * np + k]);
					oz[k] = has_pred_z[i * np + k] ? &pred_z[i * np + k] : NULL;
					oe[k] = exceptions[i * np + k];
				}
				call_old = s->caller_cx != NULL ? MemoryContextSwitchTo(s->caller_cx) : CurrentMemoryContext;
				answered = s->gran_sink(s->gran_arg, &(SiftF2GranOffer) {.rel = rel,.part = part,.desc = d,.schema = schema,.g = g,.gd = &gds[i],
									   .dead = dg,.snap = snap,.preds = s->preds,.psets = s->psets,.npreds = s->npreds,.decided = &decided[i * np],
									   .zones = oz,.exceptions = oe,.pend_hit = pend_hit,.patch = sift_cdi_map_granule(pp.cd_map, g),.px = px,.vis = SIFT_GVIS_HEAP});
				if (s->caller_cx != NULL) MemoryContextSwitchTo(call_old);
				if (oz != offer_zones) pfree(oz);
				if (oe != offer_exc) pfree(oe);
				if (answered) continue;
			}
			if (stride_pred >= 0 && gds[i].data_len > BLCKSZ && has_pred_z[i * np + stride_pred]) szp = &pred_z[i * np + stride_pred];
			gold = MemoryContextSwitchTo(gcx);
			sift_cfstr_memo_open(gcx);
			gdec = memcpy(palloc((Size) np), &decided[i * np], (Size) np);
			F2_STAT(read);
			ncand = sift_f2_scan_sparse_rows(rel, s, schema, part, &gds[i], &exceptions[i * np], gdec, cand);
			if (ncand >= 0) F2_STAT(sparse);
			sift_lazy_granule_open_desc(rel, part, g, &gds[i], &lg);
			sift_f2_scan_run_granule(rel, s, schema, part, &pp, dg, px, snap, gcx, g, &lg, gdec, &exceptions[i * np], mask, ncand, cand, pend_hit, szp, gold);
			MemoryContextSwitchTo(gold);
			MemoryContextReset(gcx);
		}
		MemoryContextDelete(gcx);
done_part:
		;
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		MemoryContextReset(s->part_cx);
	}
	PG_END_TRY();
	return true;
}
