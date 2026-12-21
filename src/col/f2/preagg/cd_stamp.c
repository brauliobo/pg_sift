#include "postgres.h"
#include "core/bounds.h"

#include "access/sysattr.h"
#include "common/hashfn.h"
#include "utils/memutils.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/delvec_v2.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/merge.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/store/schema.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/io.h"

StaticAssertDecl(SEC_PREAGG_CD_STAMPS > SEC_COMPACT_LINEAGE,
				 "column delta stamps must follow compaction lineage in the part tag range");
StaticAssertDecl((SIFT_DERIVED_BATCH_CD & (SIFT_DERIVED_RETAINED | SIFT_DERIVED_PART_PARTIALS)) == 0,
				 "column delta batches require a distinct derived record flag");

static inline int
patch_leaf(const SiftF2Store *store, int16 attnum)
{
	if (attnum <= 0 || store == NULL)
		return -1;
	if (store->host->host_kind == SIFT_F2_HOST_TABLE)
		return attnum <= store->natts ? store->att_first[attnum] : -1;
	return attnum - 1 < store->ncols ? (int) (attnum - 1) : -1;
}

bool
sift_preagg_cd_patch_relevant(const SiftColDeltaPatch *p, uint64 att_bloom,
							  const Bitmapset *inputs, const SiftF2Store *store)
{
	int			leaf;

	if (p->attnum == SIFT_CD_ATT_TID_REMAP || (sift_cd_att_bit(p->attnum) & att_bloom) == 0)
		return false;
	if (inputs == NULL || store == NULL)
		return true;
	leaf = patch_leaf(store, p->attnum);
	if (leaf < 0)
		return false;
	if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) != 0 && store->host->host_kind == SIFT_F2_HOST_TABLE)
	{
		for (int c = leaf; c < store->ncols && store->leaf_attno[c] == p->attnum; c++)
			if (bms_is_member(c, inputs))
				return true;
		return false;
	}
	return bms_is_member(leaf, inputs);
}

SiftPreaggCdDigest *
sift_preagg_cd_begin(const SiftColDeltaPartMap *cd_map, uint32 ng)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, begin_visits, count));
	return cd_map != NULL ? palloc0_array(SiftPreaggCdDigest, Max(ng, 1)) : NULL;
}

SiftPreaggCdDigest
sift_preagg_cd_granule_digest(const SiftColDeltaGranMap *gm, uint64 att_bloom,
							  const Bitmapset *inputs, const SiftF2Store *store)
{
	SiftColDeltaPatchIter it;
	uint64		h0 = SIFT_GSTATE_HASH_SEED0;
	uint64		h1 = SIFT_GSTATE_HASH_SEED1;
	bool		any = false;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, granule_digest_visits, count));

	if (gm == NULL || att_bloom == 0 || (gm->attnum_bloom & att_bloom) == 0)
		return (SiftPreaggCdDigest) {0, 0, 0};
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if (!sift_preagg_cd_patch_relevant(p, att_bloom, inputs, store))
			continue;
		any = true;
		sift_granule_state_digest_patch(&h0, &h1, p);
	}
	sift_granule_state_digest_finish(any, &h0, &h1);
	if (!any)
		return (SiftPreaggCdDigest) {0, 0, 0};
	return (SiftPreaggCdDigest) {.delta_cut = gm->delta_cut, .h0 = h0, .h1 = h1};
}

SiftGranuleStateSec *
sift_preagg_cd_read(Relation index, const SiftDerivedRecord *record, const SiftPart *part)
{
	uint64		len = 0;
	SiftGranuleStateSec *gs;
	SiftPreaggCdLegacySec *legacy;

	sift_phase_visit(sift_resource_id(col_granule_refresh, cd_read_visits, count));
	if (record == NULL || !(record->link.flags & SIFT_DERIVED_BATCH_CD))
		return NULL;
	gs = sift_granule_state_read(index, part);
	if (gs != NULL)
		return gs;
	legacy = sift_part_read_section(index, part, SEC_PREAGG_CD_STAMPS, &len);
	if (legacy == NULL)
		return NULL;
	if (len < offsetof(SiftPreaggCdLegacySec, entries) || legacy->magic != SIFT_PREAGG_CD_MAGIC ||
		(len - offsetof(SiftPreaggCdLegacySec, entries)) != (uint64) legacy->count * sizeof(SiftPreaggCdEntry))
		SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The pre-aggregate column delta stamp section is invalid.");
	gs = palloc(sizeof(SiftGranuleStateHeader) + (Size) legacy->count * sizeof(SiftGranuleState));
	gs->hdr = (SiftGranuleStateHeader) {
		.magic = SIFT_GRANULE_STATE_MAGIC,
		.version = SIFT_GRANULE_STATE_VERSION,
		.flags = SIFT_GSTATE_HDR_APPLIED,
		.count = legacy->count,
		.reserved = 0
	};
	for (uint32 i = 0; i < legacy->count; i++)
		gs->entries[i] = (SiftGranuleState) {
			.slot = legacy->entries[i].slot,
			.flags = SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST,
			.hash_lo = legacy->entries[i].h0,
			.hash_hi = legacy->entries[i].h1,
			.dv_slice = SIFT_GSTATE_NO_DV_SLICE
		};
	pfree(legacy);
	return gs;
}

SiftPreaggCdDigest
sift_preagg_cd_slot(const SiftGranuleStateSec *sec, uint32 slot)
{
	const SiftGranuleState *st;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, slot_visits, count));
	st = sift_granule_state_find(sec, slot);
	if (st == NULL || !(st->flags & SIFT_GSTATE_HAS_DELTA))
		return (SiftPreaggCdDigest) {0, 0, 0};
	return (SiftPreaggCdDigest) {.delta_cut = st->delta_cut, .h0 = st->hash_lo, .h1 = st->hash_hi};
}

void *
sift_preagg_cd_serialize(const SiftPreaggCdDigest *digests, const SiftDv *dv, uint64 dv_gen,
						 bool dv_settled, uint32 start, uint32 ng, bool *has_delta, uint64 *len)
{
	uint32		count = 0;
	SiftGranuleState *entries;
	void	   *sec;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, serialize_visits, count));
	*len = 0;
	if (has_delta != NULL)
		*has_delta = false;
	if (ng == 0 || (digests == NULL && dv == NULL))
		return NULL;
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftDvGran *dg = dv != NULL ? sift_dv_granule(dv, start + g) : NULL;
		const bool	has_dv = dg != NULL && dg->ndead > 0;
		const bool	has_cd = digests != NULL && !sift_preagg_cd_is_zero(digests[g]);

		if (has_dv || has_cd)
			count++;
		if (has_cd && has_delta != NULL)
			*has_delta = true;
	}
	if (count == 0)
		return NULL;
	entries = palloc_array(SiftGranuleState, count);
	count = 0;
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftDvGran *dg = dv != NULL ? sift_dv_granule(dv, start + g) : NULL;
		const bool	has_dv = dg != NULL && dg->ndead > 0;
		const bool	has_cd = digests != NULL && !sift_preagg_cd_is_zero(digests[g]);

		if (!has_dv && !has_cd)
			continue;
		entries[count++] = (SiftGranuleState) {
			.slot = g,
			.flags = (has_dv ? SIFT_GSTATE_HAS_DV : 0) |
				(has_dv && dv_settled ? SIFT_GSTATE_DV_SETTLED : 0) |
				(has_cd ? (SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST) : 0),
			.dv_gen = has_dv ? dv_gen : 0,
			.delta_cut = has_cd ? digests[g].delta_cut : 0,
			.hash_lo = has_cd ? digests[g].h0 : 0,
			.hash_hi = has_cd ? digests[g].h1 : 0,
			.ndead = has_dv ? (uint32) dg->ndead : 0,
			.dv_slice = has_dv ? g : SIFT_GSTATE_NO_DV_SLICE
		};
	}
	sec = sift_granule_state_serialize(entries, count, SIFT_GSTATE_HDR_APPLIED, len);
	pfree(entries);
	return sec;
}

bool
sift_preagg_dv_source_aligned(Relation index, const SiftDerivedLedger *previous, const SiftCompactLineageSrc *s)
{
	SiftDerivedRangeIter it;
	uint32		covered = 0;
	uint64		sum_ndead = 0;
	bool		seen_target;

	if (previous == NULL || s == NULL || s->ngranules == 0 ||
		previous->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
		return false;
	seen_target = (s->ndead == 0);
	sift_derived_range_iter_init(&it, previous, s->src_gen);
	while (sift_derived_range_iter_next(&it))
	{
		const SiftDerivedRecord *item = &it.record;
		const SiftDerivedPayloadRange range = it.range;
		SiftPart   *part;

		if (range.payload_id == 0 || range.len == 0 || range.logical_start != covered ||
			(item->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_GRANULE_PAYLOAD)) != 0 ||
			!(item->link.flags & SIFT_DERIVED_BATCH_DV) ||
			item->link.src_dv_gen > s->dv_gen || item->link.src_ndead > s->ndead)
			return false;
		if (item->link.src_dv_gen == s->dv_gen && item->link.src_ndead == s->ndead)
			seen_target = true;
		part = sift_part_open_desc(index, &item->part, SIFT_DERIVED_PART_ID);
		if (sift_part_section(part, SEC_DELVEC) != NULL)
		{
			uint64		len = 0;
			const SiftDvHeaderData *hdr = sift_part_read_section(index, part, SEC_DELVEC, &len);
			uint64		slice_ndead = 0;

			if (hdr == NULL || len < sizeof(*hdr) || len > PG_UINT32_MAX ||
				hdr->part_gen != s->src_gen ||
				hdr->dv_gen == 0 || hdr->dv_gen > s->dv_gen ||
				!(hdr->flags & SIFT_DV_FLAG_ALL_SETTLED) ||
				(hdr->flags & SIFT_DV_FLAG_DELTA_TAIL) ||
				(uint64) range.physical_start + range.len > hdr->ngranules)
			{
				if (hdr != NULL)
					pfree((void *) hdr);
				return false;
			}
			if (range.physical_start == 0 && range.len == hdr->ngranules)
				slice_ndead = hdr->ndead_total;
			else
			{
				uint32		base_len = 0, ent_off = 0;
				const SiftDvGranuleEntry *ents;

				if (sift_dvd_check_stream((const char *) hdr, (uint32) len, s->src_gen, hdr->dv_gen, &base_len) != NULL ||
					sift_dv_cov_check_stream((const char *) hdr, base_len, &ent_off) != NULL)
				{
					pfree((void *) hdr);
					return false;
				}
				ents = (const SiftDvGranuleEntry *) ((const char *) hdr + ent_off);
				for (uint32 i = 0; i < hdr->ndirty_granules; i++)
					if (ents[i].granule_id >= range.physical_start &&
						ents[i].granule_id < range.physical_start + range.len)
						slice_ndead += ents[i].ndead;
			}
			sum_ndead += slice_ndead;
			pfree((void *) hdr);
		}
		covered += range.len;
	}
	return covered == s->ngranules && seen_target && sum_ndead == s->ndead;
}

bool
sift_preagg_cd_folded_matches(Relation index, const SiftDerivedRecord *r, const SiftCompactLineageSrc *s,
							  uint32 src_gran_base, uint32 start_g, uint32 span,
							  const SiftGranuleStateSec *folded_gs, bool relevant_fold, bool dv_aligned)
{
	const SiftDerivedPayloadRange range = r != NULL ? sift_derived_payload_range(r) : (SiftDerivedPayloadRange) {0};
	SiftGranuleStateSec *applied_gs = NULL;
	uint32		phys_base;
	bool		ok = true;

	sift_phase_visit(sift_resource_id(col_granule_refresh, folded_matches_visits, count));
	if (r == NULL || range.payload_id == 0 ||
		(r->link.flags & (SIFT_DERIVED_SRC_PATCHED | SIFT_DERIVED_UNSETTLED_DV)) != 0)
		return false;
	if (sift_derived_is_slice(r) &&
		(start_g < range.logical_start || (uint64) start_g + span > (uint64) sift_derived_range_end(range)))
		return false;
	if (r->link.src_dv_gen != s->dv_gen || r->link.src_ndead != s->ndead)
	{
		if (!dv_aligned || !(r->link.flags & SIFT_DERIVED_BATCH_DV) ||
			r->link.src_dv_gen > s->dv_gen || r->link.src_ndead > s->ndead)
			return false;
	}
	if (!relevant_fold)
		return (r->link.flags & SIFT_DERIVED_BATCH_CD) == 0;
	if (folded_gs == NULL)
		return false;
	if ((r->link.flags & SIFT_DERIVED_BATCH_CD) != 0)
	{
		SiftPart   *part = sift_part_open_desc(index, &r->part, SIFT_DERIVED_PART_ID);

		applied_gs = sift_granule_state_read(index, part);
		if (applied_gs == NULL)
			return false;
	}
	phys_base = range.physical_start + (start_g >= range.logical_start ? start_g - range.logical_start : 0);
	for (uint32 k = 0; k < span; k++)
	{
		const SiftGranuleState *f = sift_granule_state_find(folded_gs, src_gran_base + start_g + k);
		const SiftGranuleState *a = applied_gs != NULL ?
			sift_granule_state_find(applied_gs, phys_base + k) : NULL;
		const bool	f_has = f != NULL && (f->flags & SIFT_GSTATE_HAS_DELTA) != 0;
		const bool	a_has = a != NULL && (a->flags & SIFT_GSTATE_HAS_DELTA) != 0;

		if (!f_has && !a_has)
			continue;
		if (f_has != a_has ||
			!(f->flags & SIFT_GSTATE_EXACT_DIGEST) || !(a->flags & SIFT_GSTATE_EXACT_DIGEST) ||
			f->delta_cut == 0 || a->delta_cut == 0 || f->delta_cut < a->delta_cut ||
			f->hash_lo != a->hash_lo || f->hash_hi != a->hash_hi)
		{
			ok = false;
			break;
		}
	}
	if (applied_gs != NULL)
		pfree(applied_gs);
	return ok;
}

SiftColDeltaPartMap *
sift_preagg_cd_load_part(Relation base, const SiftPlanSnapshot *plan, uint32 part_id,
						 uint64 part_gen, uint32 ngranules, uint64 att_bloom)
{
	Snapshot	snap;
	SiftTblVis	vis;
	SiftColDeltaPrune prune = {.part_gen = part_gen, .attnum_bloom = att_bloom};

	sift_phase_visit(sift_resource_id(col_preagg_refresh, load_part_visits, count));

	if (plan == NULL || plan->tails == NULL || att_bloom == 0)
		return NULL;
	for (int i = 0; i < plan->npartitions; i++)
	{
		if ((uint32) plan->partitions[i].part_id != part_id)
			continue;
		if (!plan->tails[i].has_col_delta)
			return NULL;
		snap = sift_vacuum_maint_snap(true);
		if (snap == NULL)
			return NULL;
		sift_tbl_f2_vis_begin(&vis, base, snap);
		return sift_col_delta_load_map_pruned(base, &plan->partitions[i], &plan->tails[i],
											  &prune, ngranules, &vis, plan->manifest_version, NULL);
	}
	return NULL;
}

static bool
prior_cd_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	return sift_vis_inserted_cached((SiftXidCache *) ctx, xmin, cid);
}

SiftColDeltaPartMap *
sift_preagg_cd_prior_granule(Relation base, const SiftPartitionEntry *entry, const SiftPartTailView *tail,
							 uint64 version, uint64 part_gen, uint32 ngranules, uint32 g, Snapshot snap,
							 uint64 att_bloom, const Bitmapset *inputs, const SiftF2Store *store,
							 SiftPreaggCdDigest applied)
{
	SiftColDeltaPrune prune = {.part_gen = part_gen, .attnum_bloom = att_bloom};
	SiftColDeltaChain chain;
	SiftXidCache xc;
	SiftColDeltaOps ops;
	SiftColDeltaPartMap *map;
	const char *why = NULL;

	if (applied.delta_cut == 0 || entry == NULL || tail == NULL || !tail->has_col_delta || snap == NULL || att_bloom == 0)
		return NULL;
	if (!sift_col_delta_read_captured_chain(base, entry, tail, version, &prune, &chain))
		return NULL;
	sift_xid_cache_init(&xc, snap);
	sift_col_delta_ops_make(&ops, &xc, prior_cd_visible);
	map = sift_col_delta_build_gran_map_at_cut(&chain, part_gen, ngranules, g, applied.delta_cut, &ops, &why);
	if (why != NULL || map == NULL)
	{
		sift_col_delta_part_map_free(map);
		return NULL;
	}
	if (!sift_preagg_cd_equal(sift_preagg_cd_granule_digest(sift_col_delta_gran_map(map, g), att_bloom, inputs, store), applied))
	{
		sift_col_delta_part_map_free(map);
		return NULL;
	}
	return map;
}

typedef struct RowBufGroupPatchCtx
{
	SiftRowBuf *rb;
	const bool *want;
	uint16		row;
	uint32		nrows;
	int16		elem_pcol;
	uint32		elem_off;
	uint32		elem_old_cnt;
	uint32		elem_new_cnt;
	uint32		elem_total;
	bool		elem_span_set;
} RowBufGroupPatchCtx;

static void
rowbuf_group_cell_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	RowBufGroupPatchCtx *g = arg;
	SiftRowBuf *rb = g->rb;
	uint32		idx;
	uint32		arr_len;

	if (leaf_idx >= rb->ncols || !g->want[leaf_idx] || rb->isnull[leaf_idx] == NULL)
		return;
	if (is_elem)
	{
		int16		pcol = sift_rowbuf_elem_parent(rb, leaf_idx);

		if (pcol < 0)
			return;
		if (elem_idx == 0)
		{
			uint32		off = rb->estart[pcol][g->row];
			uint32		old_cnt = rb->estart[pcol][g->row + 1] - off;
			uint32		total = rb->estart[pcol][g->nrows];
			uint32		new_total = total - old_cnt + elem_count;

			if (!g->elem_span_set)
			{
				g->elem_pcol = pcol;
				g->elem_off = off;
				g->elem_old_cnt = old_cnt;
				g->elem_new_cnt = elem_count;
				g->elem_total = total;
				g->elem_span_set = true;
			}
			if (elem_count != old_cnt)
			{
				rb->isnull[leaf_idx] = sift_cdi_resize_elem_arr(rb->isnull[leaf_idx], sizeof(bool), off, old_cnt, elem_count, total, rb->cx);
				if (rb->tag[leaf_idx] != NULL)
					rb->tag[leaf_idx] = sift_cdi_resize_elem_arr(rb->tag[leaf_idx], sizeof(uint8), off, old_cnt, elem_count, total, rb->cx);
				if (rb->kinds[leaf_idx] == SIFT_CELL_INT)
					rb->i[leaf_idx] = sift_cdi_resize_elem_arr(rb->i[leaf_idx], sizeof(int64), off, old_cnt, elem_count, total, rb->cx);
				else if (rb->kinds[leaf_idx] == SIFT_CELL_F8)
					rb->f[leaf_idx] = sift_cdi_resize_elem_arr(rb->f[leaf_idx], sizeof(double), off, old_cnt, elem_count, total, rb->cx);
				else
				{
					rb->s[leaf_idx] = sift_cdi_resize_elem_arr(rb->s[leaf_idx], sizeof(const char *), off, old_cnt, elem_count, total, rb->cx);
					rb->slen[leaf_idx] = sift_cdi_resize_elem_arr(rb->slen[leaf_idx], sizeof(uint32), off, old_cnt, elem_count, total, rb->cx);
				}
				if (rb->xpay[leaf_idx] != NULL)
				{
					rb->xpay[leaf_idx] = sift_cdi_resize_elem_arr(rb->xpay[leaf_idx], sizeof(const char *), off, old_cnt, elem_count, total, rb->cx);
					rb->xplen[leaf_idx] = sift_cdi_resize_elem_arr(rb->xplen[leaf_idx], sizeof(uint32), off, old_cnt, elem_count, total, rb->cx);
				}
				rb->nelem[leaf_idx] = new_total;
				rb->ecap[leaf_idx] = new_total;
			}
			arr_len = new_total;
		}
		else
			arr_len = g->elem_total - g->elem_old_cnt + g->elem_new_cnt;
		if (elem_count == 0)
			return;
		idx = g->elem_off + elem_idx;
	}
	else
	{
		if (elem_idx != 0)
			return;
		idx = g->row;
		arr_len = (uint32) rb->max;
	}
	rb->isnull[leaf_idx][idx] = cell->isnull;
	if (cell->tag != 0 && rb->tag[leaf_idx] == NULL)
		rb->tag[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(arr_len, 1));
	if (rb->tag[leaf_idx] != NULL)
		rb->tag[leaf_idx][idx] = cell->tag;
	switch (kind)
	{
		case SIFT_CELL_INT:
			rb->i[leaf_idx][idx] = cell->isnull ? 0 : cell->i;
			break;
		case SIFT_CELL_F8:
			rb->f[leaf_idx][idx] = cell->isnull ? 0.0 : cell->f;
			break;
		default:
			rb->slen[leaf_idx][idx] = cell->isnull ? 0 : cell->slen;
			if (cell->isnull)
				rb->s[leaf_idx][idx] = NULL;
			else
			{
				MemoryContext prev = MemoryContextSwitchTo(rb->cx);

				rb->s[leaf_idx][idx] = pnstrdup(cell->s, cell->slen);
				MemoryContextSwitchTo(prev);
			}
			break;
	}
	if (cell->xp != NULL)
	{
		if (rb->xpay[leaf_idx] == NULL)
		{
			rb->xpay[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(arr_len, 1) * sizeof(const char *));
			rb->xplen[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(arr_len, 1) * sizeof(uint32));
		}
		rb->xpay[leaf_idx][idx] = cell->xp;
		rb->xplen[leaf_idx][idx] = cell->xplen;
	}
	else if (rb->xpay[leaf_idx] != NULL)
	{
		rb->xpay[leaf_idx][idx] = NULL;
		rb->xplen[leaf_idx][idx] = 0;
	}
}

static void
rowbuf_apply_group(SiftRowBuf *rb, const bool *want, const SiftColDeltaPatch *p, uint32 nrows)
{
	RowBufGroupPatchCtx ctx = {
		.rb = rb,
		.want = want,
		.row = p->row_ordinal,
		.nrows = nrows,
		.elem_pcol = -1,
	};

	sift_cdi_walk_group(p, rowbuf_group_cell_cb, &ctx);
	if (ctx.elem_span_set && ctx.elem_new_cnt != ctx.elem_old_cnt)
	{
		int64		delta = (int64) ctx.elem_new_cnt - (int64) ctx.elem_old_cnt;
		uint32	   *es = rb->estart[ctx.elem_pcol];

		for (uint32 i = ctx.row + 1; i <= nrows; i++)
			es[i] = (uint32) ((int64) es[i] + delta);
		rb->nelem[ctx.elem_pcol] = es[nrows];
	}
}

bool
sift_preagg_cd_only_group_replace(const SiftColDeltaGranMap *gm, uint64 att_bloom,
								  const Bitmapset *inputs, const SiftF2Store *store)
{
	SiftColDeltaPatchIter it;

	if (gm == NULL)
		return true;
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if (p->attnum == SIFT_CD_ATT_TID_REMAP)
			continue;
		if (att_bloom != 0 && !sift_preagg_cd_patch_relevant(p, att_bloom, inputs, store))
			continue;
		if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) == 0)
			return false;
	}
	return true;
}

static int
cmp_u16(const void *a, const void *b)
{
	const uint16 x = *(const uint16 *) a;
	const uint16 y = *(const uint16 *) b;

	return (x > y) - (x < y);
}

int
sift_preagg_cd_group_rows(const SiftColDeltaGranMap *gm, uint64 att_bloom,
						  const Bitmapset *inputs, const SiftF2Store *store,
						  uint16 *rows, int max_rows)
{
	SiftColDeltaPatchIter it;
	int			n = 0;

	if (gm == NULL)
		return 0;
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if (p->attnum == SIFT_CD_ATT_TID_REMAP)
			continue;
		if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) == 0)
		{
			if (att_bloom != 0 && !sift_preagg_cd_patch_relevant(p, att_bloom, inputs, store))
				continue;
			return -1;
		}
		if (att_bloom != 0 && !sift_preagg_cd_patch_relevant(p, att_bloom, inputs, store))
			continue;
		if (n >= max_rows)
			return -1;
		rows[n++] = p->row_ordinal;
	}
	if (n > 1)
	{
		int			w = 1;

		qsort(rows, (size_t) n, sizeof(uint16), cmp_u16);
		for (int i = 1; i < n; i++)
			if (rows[i] != rows[w - 1])
				rows[w++] = rows[i];
		n = w;
	}
	return n;
}

bool
sift_preagg_cd_apply_rowbuf(SiftRowBuf *rb, const SiftF2Store *store, const SiftColDeltaGranMap *gm,
							const bool *want, uint32 nrows)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, apply_rowbuf_visits, count));
	if (gm == NULL)
		return true;
	{
		SiftColDeltaPatchIter git;

		sift_col_delta_patches_all(&git, gm);
		for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&git)) != NULL;)
		{
			if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) == 0)
				continue;
			if (p->row_ordinal >= nrows)
				return false;
			rowbuf_apply_group(rb, want, p, nrows);
		}
	}
	for (int leaf = 0; leaf < rb->ncols; leaf++)
	{
		SiftColDeltaPatchIter it;
		int16		attnum;

		if (!want[leaf])
			continue;
		attnum = sift_f2_delta_attnum(store, leaf);
		if ((gm->attnum_bloom & sift_cd_att_bit(attnum)) == 0)
			continue;
		sift_col_delta_patches_of(&it, gm, attnum);
		for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
		{
			const uint16 r = p->row_ordinal;
			const bool	isnull = (p->flags & SIFT_CDCOL_IS_NULL) != 0;

			if (r >= nrows)
				return false;
			if ((p->flags & SIFT_CDCOL_GROUP_REPLACE) != 0)
				continue;
			if (rb->parent != NULL && rb->parent[leaf] >= 0)
				return false;
			if (!isnull && SIFT_CDCOL_KIND(p->flags) != rb->kinds[leaf])
				return false;
			rb->isnull[leaf][r] = isnull;
			if (p->tag != 0 && rb->tag[leaf] == NULL)
				rb->tag[leaf] = MemoryContextAllocZero(rb->cx, rb->max);
			if (rb->tag[leaf] != NULL)
				rb->tag[leaf][r] = p->tag;
			switch (rb->kinds[leaf])
			{
				case SIFT_CELL_INT:
					rb->i[leaf][r] = isnull ? 0 : p->val.i;
					break;
				case SIFT_CELL_F8:
					rb->f[leaf][r] = isnull ? 0.0 : p->val.f;
					break;
				default:
					rb->slen[leaf][r] = isnull ? 0 : p->vlen;
					if (isnull)
						rb->s[leaf][r] = NULL;
					else
					{
						MemoryContext prev = MemoryContextSwitchTo(rb->cx);

						rb->s[leaf][r] = pnstrdup(p->val.s, p->vlen);
						MemoryContextSwitchTo(prev);
					}
					break;
			}
		}
	}
	return true;
}

bool
sift_preagg_cd_record_current(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							  const SiftDerivedRecord *record, const SiftColDeltaPartMap *cd_map,
							  uint32 start, uint32 ng)
{
	MemoryContext cx;
	MemoryContext old_cx;
	SiftPart   *part;
	SiftGranuleStateSec *sec;
	bool		ok = true;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, record_current_visits, count));

	if (!(record->link.flags & SIFT_DERIVED_BATCH_CD))
	{
		if (cd_map == NULL)
			return true;
		for (uint32 g = start; g < start + ng; g++)
		{
			const SiftColDeltaGranMap *gm = sift_col_delta_gran_map(cd_map, g);

			if (!sift_preagg_cd_is_zero(sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store)))
				return false;
		}
		return true;
	}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg cd check");
	old_cx = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(index, &record->part, SIFT_DERIVED_PART_ID);
	sec = sift_preagg_cd_read(index, record, part);
	for (uint32 g = start; g < start + ng; g++)
	{
		const SiftColDeltaGranMap *gm = cd_map != NULL ? sift_col_delta_gran_map(cd_map, g) : NULL;
		const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store);
		const SiftPreaggCdDigest applied = sift_preagg_cd_slot(sec, sift_derived_payload_slot(record, g));

		if (!sift_preagg_cd_equal(cur, applied))
		{
			ok = false;
			break;
		}
	}
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(cx);
	return ok;
}

bool
sift_preagg_cd_source_current(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							  const SiftPlanSnapshot *plan, const SiftDerivedLedger *ledger,
							  const SiftDerivedSourcePart *source)
{
	const uint64 gen = source->part.part_gen;
	const bool	by_granule = ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	SiftColDeltaPartMap *cd_map;
	int			pos = sift_derived_lower(ledger, gen);
	SiftDerivedRecord item;
	bool		ok = true;

	if (base == NULL || spec == NULL || plan == NULL)
		return false;
	sift_phase_visit(sift_resource_id(col_preagg_refresh, source_current_visits, count));
	cd_map = sift_preagg_cd_load_part(base->rel, plan, source->part_id, gen, source->part.ngranules, spec->att_bloom);
	while (sift_derived_next_record(ledger, gen, &pos, &item))
	{
		const uint32 start = by_granule ? item.granule : 0;
		const uint32 ng = by_granule ? sift_derived_granule_span(&item) : source->part.ngranules;

		if (item.link.derived_gen == 0 ||
			!sift_preagg_cd_record_current(index, base, spec, &item, cd_map, start, ng))
		{
			ok = false;
			break;
		}
		if (!by_granule)
			break;
	}
	if (cd_map != NULL)
		sift_col_delta_part_map_free(cd_map);
	return ok;
}

uint32
sift_preagg_cd_dirty_granules(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							  const SiftPlanSnapshot *plan, const SiftDerivedLedger *ledger,
							  const SiftDerivedSourcePart *source, uint64 *dirty_bits)
{
	const uint64 gen = source->part.part_gen;
	const bool	by_granule = ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	SiftColDeltaPartMap *cd_map;
	int			pos = sift_derived_lower(ledger, gen);
	SiftDerivedRecord item;
	uint32		dirty = 0;

	if (base == NULL || spec == NULL || plan == NULL)
		return Max(source->part.ngranules, 1);
	sift_phase_visit(sift_resource_id(col_preagg_refresh, dirty_granules_visits, count));
	cd_map = sift_preagg_cd_load_part(base->rel, plan, source->part_id, gen, source->part.ngranules, spec->att_bloom);
	while (sift_derived_next_record(ledger, gen, &pos, &item))
	{
		const uint32 start = by_granule ? item.granule : 0;
		const uint32 ng = by_granule ? sift_derived_granule_span(&item) : source->part.ngranules;
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg cd dirty");
		MemoryContext old_cx = MemoryContextSwitchTo(cx);
		SiftGranuleStateSec *sec = NULL;

		if (item.link.derived_gen != 0 && (item.link.flags & SIFT_DERIVED_BATCH_CD))
		{
			SiftPart   *part = sift_part_open_desc(index, &item.part, SIFT_DERIVED_PART_ID);

			sec = sift_preagg_cd_read(index, &item, part);
		}
		for (uint32 g = start; g < start + ng; g++)
		{
			const SiftColDeltaGranMap *gm = cd_map != NULL ? sift_col_delta_gran_map(cd_map, g) : NULL;
			const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, base->store);
			const SiftPreaggCdDigest applied = sift_preagg_cd_slot(sec, sift_derived_payload_slot(&item, g));

			if (!sift_preagg_cd_equal(cur, applied))
			{
				dirty++;
				if (dirty_bits != NULL)
					dirty_bits[g / 64] |= UINT64_C(1) << (g % 64);
			}
		}
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		if (!by_granule)
			break;
	}
	if (cd_map != NULL)
		sift_col_delta_part_map_free(cd_map);
	return dirty;
}

void *
sift_preagg_rollup_partials(Relation index, const SiftPreaggIndexSpec *spec, const SiftDictEnc *const *dicts,
							uint32 ng, uint64 rows, uint32 granule_rows, uint8 level,
							SiftSecInput partials, uint64 *out_len)
{
	const SiftPreaggSectionOpener opener = {.index = index, .ncols = spec->plan.ncols, .level = level, .granule_rows = granule_rows};
	SiftPreaggMergePart mp;
	const SiftPreaggMergeDicts dictionaries = {.base = dicts, .ncols = spec->plan.ncols};

	*out_len = 0;
	if (partials.data == NULL || partials.len == 0)
		return NULL;
	mp = (SiftPreaggMergePart) {.rel = index, .part = sift_preagg_section_open(&opener, partials.data, partials.len, rows, ng)};
	if (mp.part == NULL)
		return NULL;
	return sift_preagg_merge_parts(&mp, 1, SIFT_PREAGG_PART, &dictionaries, out_len);
}

const SiftDv *
sift_preagg_cd_part_dv(Relation index, const SiftDerivedRecord *old, const SiftGranuleDesc *dir, uint32 ng)
{
	SiftPart   *old_part;
	uint64		len = 0;
	const SiftDvHeaderData *hdr;
	SiftDvHorizon hz;
	const char *why = NULL;
	uint16	   *rows;

	sift_phase_visit(sift_resource_id(col_preagg_refresh, part_dv_visits, count));

	if (old == NULL || old->link.derived_gen == 0 || old->link.src_dv_gen == 0 ||
		(old->link.flags & SIFT_DERIVED_UNSETTLED_DV))
		return NULL;
	old_part = sift_part_open_desc(index, &old->part, SIFT_DERIVED_PART_ID);
	hdr = sift_part_read_section(index, old_part, SEC_DELVEC, &len);
	if (hdr == NULL || len < sizeof(*hdr) || len > PG_UINT32_MAX || hdr->ngranules != ng ||
		hdr->part_gen != old->link.src_gen || hdr->dv_gen == 0 || hdr->dv_gen > old->link.src_dv_gen)
		return NULL;
	rows = palloc_array(uint16, Max(ng, 1));
	for (uint32 g = 0; g < ng; g++)
		rows[g] = dir[g].nrows;
	sift_dvd_horizon_open(&hz);
	return sift_dvd_deserialize((const char *) hdr, (uint32) len, old->link.src_gen, hdr->dv_gen, rows, &hz.ops, &why);
}

static bool
same_dictionary(const SiftPartDict *stored, const SiftDictEnc *base)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, same_dictionary_visits, count));
	if (stored == NULL || base == NULL)
		return stored == NULL && base == NULL;
	if (stored->n != base->n)
		return false;
	for (uint32 i = 0; i < stored->n; i++)
	{
		const uint32 len = stored->off[i + 1] - stored->off[i];

		if (len != base->len[i] || memcmp(stored->bytes + stored->off[i], base->p[i], len) != 0)
			return false;
	}
	return true;
}

bool
sift_preagg_dicts_match(Relation index, const SiftDerivedRecord *old, const SiftPart *part,
						const SiftPreaggIndexSpec *spec, const Bitmapset *local, const SiftDictEnc *const *dicts)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, dicts_match_visits, count));
	if (local != NULL && (old->link.flags & SIFT_DERIVED_BASE_DICT_REF))
		return false;
	for (int leaf = -1; !(old->link.flags & SIFT_DERIVED_BASE_DICT_REF) &&
		 (leaf = bms_next_member(spec->dict_leaves, leaf)) >= 0;)
		if (!bms_is_member(leaf, local) &&
			!same_dictionary(sift_part_dict_load(index, part, leaf, SIFT_DICT_KIND_STR), dicts[leaf]))
			return false;
	return true;
}

bool
sift_preagg_image_deletes_preserved(Relation index, const SiftDerivedRecord *old_rec, const SiftPart *part,
									const SiftDv *old, uint32 base_g, const SiftDv *dv,
									const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
									const SiftColDeltaPartMap *cd_map, const Bitmapset *local_dicts,
									const Bitmapset *pred_attrs, uint32 start, uint32 stop)
{
	sift_phase_visit(sift_resource_id(col_preagg_refresh, image_deletes_visits, count));
	for (int i = 0; old != NULL && i < old->ndirty; i++)
	{
		const SiftDvGran *a = &old->gran[i];
		const uint32 g = base_g + a->granule_id;
		const SiftDvGran *b;
		int			row = 0;

		if (g < start || g >= stop)
			continue;
		b = dv != NULL ? sift_dv_granule(dv, g) : NULL;
		if (b == NULL)
			return false;
		for (int j = 0; j < b->ndead && row < a->ndead; j++)
			row += b->rows[j] == a->rows[row];
		if (row != a->ndead)
			return false;
	}
	if (cd_map != NULL)
	{
		const SiftF2Store *store = base->store;
		uint64		watch = 0;
		const SiftGranuleStateSec *old_cd;

		for (int leaf = -1; (leaf = bms_next_member(local_dicts, leaf)) >= 0;)
		{
			const int16 att = sift_f2_delta_attnum(store, leaf);

			if (att > 0)
				watch |= sift_cd_att_bit(att);
		}
		for (int bit = -1; (bit = bms_next_member(pred_attrs, bit)) >= 0;)
		{
			const int	first = base->leaf[bit + FirstLowInvalidHeapAttributeNumber];
			const int	end = first + sift_f2_store_attr_leaves(store, store->leaf_attno[first]);

			for (int leaf = first; leaf < end; leaf++)
			{
				const int16 att = sift_f2_delta_attnum(store, leaf);

				if (att > 0)
					watch |= sift_cd_att_bit(att);
			}
		}
		if (watch != 0)
		{
			old_cd = sift_preagg_cd_read(index, old_rec, part);
			for (uint32 g = start; g < stop; g++)
			{
				const SiftColDeltaGranMap *gm = sift_col_delta_gran_map(cd_map, g);

				if (gm == NULL || (gm->attnum_bloom & watch) == 0)
					continue;
				if (!sift_preagg_cd_equal(sift_preagg_cd_granule_digest(gm, spec->att_bloom, spec->input_leaves, store),
										  sift_preagg_cd_slot(old_cd, sift_derived_payload_slot(old_rec, g))))
					return false;
			}
		}
	}
	return true;
}
