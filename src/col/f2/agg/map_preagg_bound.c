/*
 * col/f2/agg/map_preagg.c - Sift Aggregate answering granules of a map or an array from the cubes of its elements (col/f2/agg/map_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the aggregates of one statement or the keys of one granule, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/settings.h"
#include "agg/stats.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/store/schema.h"
#include "core/cmp.h"
#include "core/popcount.h"



static inline bool
map_set_miss(const char **reason_out, bool *fixable_out, const char *reason, bool fixable)
{ *reason_out = reason; *fixable_out = fixable; return false; }

static uint64
map_elements(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	uint64		n = 0;

	for (uint32 c = 0; c < gran->ncells; c++)
		n += sift_pag_group(cd, gran->cells, c)->row_count;
	return n;
}

void
sift_agg_map_release_bound(SiftAggMapPreagg *m, MapCombineSpan *sp)
{
	if (sp->gran.span != NULL)
	{
		sift_preagg_span_unref(sp->gran.span);
		sp->gran.span = NULL;
	}
	if (sp->has_plan)
	{
		sift_agg_budget_release(m->u->budget, SIFT_AMEM_SPILL, sp->plan.reserved);
		sp->has_plan = false;
	}
}

void
sift_agg_map_apply_bound(SiftAggMapPreagg *m, const SiftF2GranOffer *o, MapCombineSpan *sp)
{
	const SiftPreaggCubeDesc *cd;
	MapBind    *pb = &m->pb;

	*pb = sp->pb;
	pb->record = sp->has_record ? &sp->record : NULL;
	m->use_vq_cells = sp->use_vq_cells;
	m->use_month_cells = sp->use_month_cells;
	m->has_const_month = sp->has_const_month;
	m->const_month = sp->const_month;
	if (sp->pruned)
		return;
	cd = &pb->pp->cube[pb->cube];
	if ((sp->need_live || sp->whole) && !sp->gran.pruned_all)
	{
		m->members_read += map_elements(cd, &sp->gran);
		m->member_rows_read += o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	}
	if (!sp->gran.pruned_all && sp->gran.ncells > 0)
	{
		MemoryContext old = MemoryContextSwitchTo(m->gcx);
		if (m->range_dim < 0 || m->use_month_cells)
		{
			sift_agg_map_fold_cells(m, cd, &sp->gran, &sp->plan);
			if (pb->has_dist)
				sift_agg_map_fold_dist_cells(m, o, cd, &sp->gran, &sp->plan);
		}
		else
		{
			const uint32 *rows = sp->match_rows != NULL ? sp->match_rows : m->match_rows;

			for (uint32 p = 0; p < sp->nmatch; p++)
			{
				m->period_row = rows[p];
				sift_agg_preagg_range_set_period(m->u->pipe->dim[m->range_dim], rows[p], m->rpay, m->spec->nkeys, m->rvec, m->rvalid);
				sift_agg_map_fold_cells(m, cd, &sp->gran, &sp->plan);
				if (pb->has_dist)
					sift_agg_map_fold_dist_cells(m, o, cd, &sp->gran, &sp->plan);
			}
		}
		MemoryContextSwitchTo(old);
	}
	sift_agg_map_release_bound(m, sp);
}

static bool
try_bound_internal(SiftAggMapPreagg *m, const SiftF2GranOffer *o, MapCombineSpan *sp,
				   const char **miss_reason, bool *miss_fixable)
{
	MapBind    *pb = &m->pb;
	const SiftPreaggCubeDesc *cd;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint32		nmatch = 1;
	MemoryContext old;
	SiftPreaggGran gran;
	ZoneVerdict absence;
	bool		pruned, need_live, whole, done = false;

	if (sp != NULL)
		memset(sp, 0, sizeof(*sp));

	if (o->patch != NULL && pb->stored == NULL)
		return map_set_miss(miss_reason, miss_fixable, "col_delta_patch", false);
	if (!pb->usable || (pb->stored != NULL && o->vis == SIFT_GVIS_PER_ROW))
		return false;
	if (pb->derived != NULL && !sift_derived_list_gran_ok(pb->derived, &pb->pbind, o))
		return map_set_miss(miss_reason, miss_fixable, "variant_exception", true);
	if (pb->derived != NULL && !sift_derived_list_granule_current(&m->list_bind, pb->derived, o, pb->record))
		return map_set_miss(miss_reason, miss_fixable, "lookup_stale", true);
	cd = &pb->pp->cube[pb->cube];
	if (!m->preds_checked &&
		!sift_agg_preagg_preds_pass_dims(o, m->bcx, m->u->ps.pred, m->u->ps.npred, m->psets, pb->eb.pred_dim, cd, &pb->pbind))
		return map_set_miss(miss_reason, miss_fixable, "pred_not_in_cube", true);
	if (!sift_agg_preagg_rows_known(&m->u->vet, &m->u->vis, o))
		return map_set_miss(miss_reason, miss_fixable, "unsettled_visibility", true);
	if ((pb->stored == NULL ||
		 (pb->stored->granularity != SIFT_PREAGG_GRANULE && !sift_preagg_dead_baked(pb->stored, pb->record, o))) &&
		sift_preagg_dead_rows(o, dead) != 0)
		return map_set_miss(miss_reason, miss_fixable, "dead_rows_in_granule", true);
	absence = sift_agg_preagg_vqual_absence(pb->eb.vq, o);
	pruned = absence == Z_NONE;
	if (absence == Z_MAYBE ||
		(!pruned && !sift_agg_preagg_elem_post_vis_ok(o, m->bcx, cd,
													m->range_dim >= 0 ? m->u->pipe->dim[m->range_dim] : NULL,
													m->range_leaf, m->month_leaf, m->has_count_rows,
													m->has_count_rows ? m->dist_rpay : m->rpay,
													m->spec->nkeys, &pb->pbind, &pb->eb,
													&m->use_vq_cells, &m->use_month_cells,
													&m->has_const_month, &m->const_month, &pruned,
													&m->match_rows, &m->match_cap, &nmatch)) ||
		(!pruned && !sift_agg_map_dim_gran_ok(m, o, &pruned)))
		return map_set_miss(miss_reason, miss_fixable, "pred_not_in_cube", true);
	if (pruned)
	{
		if (sp != NULL)
		{
			sp->pb = *pb;
			if (pb->record != NULL)
			{
				sp->record = *pb->record;
				sp->has_record = true;
			}
			sp->pruned = true;
			sp->done = true;
			sp->use_vq_cells = m->use_vq_cells;
			sp->use_month_cells = m->use_month_cells;
			sp->has_const_month = m->has_const_month;
			sp->const_month = m->const_month;
		}
		else
			sift_preagg_note_elem_hit(pb->stored, o, pb->cube, m->u->stats);
		return true;
	}
	need_live = sift_preagg_gran_live_dirty(pb->stored, pb->record, o, pb->cd_att_bloom, pb->cd_inputs);
	if (sift_agg_map_dense_rejects(m, o, cd, &whole))
		return map_set_miss(miss_reason, miss_fixable, "cube_cost_exceeds_raw", false);
	if (sp == NULL)
		MemoryContextReset(m->gcx);
	old = MemoryContextSwitchTo(m->gcx);
	if (!need_live && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA)
	{
		if (!sift_agg_map_read_soa_gran(m, o, cd, &gran))
		{
			MemoryContextSwitchTo(old);
			return map_set_miss(miss_reason, miss_fixable, "cube_cost_exceeds_raw", false);
		}
	}
	else
	{
		if (need_live && sift_agg_map_live_budget_rejects(m, o, cd))
		{
			MemoryContextSwitchTo(old);
			return map_set_miss(miss_reason, miss_fixable, "cube_cost_exceeds_raw", false);
		}
		sift_preagg_gran_read_view(pb->stored != NULL ? pb->stored->index : o->rel, pb->pp, pb->cube,
								   sift_preagg_stored_slot(pb->record, o->g), &gran);
	}
	if (sp == NULL && (need_live || whole) && !gran.pruned_all)
	{
		m->members_read += map_elements(cd, &gran);
		m->member_rows_read += o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	}
	if (gran.pruned_all)
		done = true;
	else if (gran.ncells > 0 && need_live)
	{
		SiftPreaggReads reads = sift_agg_preagg_reads_for_aggs(cd, m->spec->agg, m->spec->naggs,
															   pb->meas, pb->nn_meas, pb->bcol >= 0,
															   pb->has_dist, pb->is_per_fact);
		if (!sift_preagg_elem_live_subtract(pb->stored, pb->record, o, cd, pb->dict, &reads,
											pb->cd_att_bloom, pb->cd_inputs, &gran))
		{
			(void) map_set_miss(miss_reason, miss_fixable, "col_delta_patch", true);
			gran.ncells = 0;
		}
	}
	if (!done && gran.ncells > 0)
	{
		if (!sift_agg_preagg_elem_verify_cells(o, m->u->ps.pred, m->u->ps.npred, cd, pb->dict, &gran, &pb->pbind, &pb->eb,
											   m->psets, pb->key_dim, pb->is_per_fact, m->use_vq_cells,
											   m->month_key_idx >= 0 && !m->has_const_month) ||
			!sift_agg_map_dim_verify_shift(m, o, cd, &gran, nmatch, sift_agg_map_cell_passes))
			(void) map_set_miss(miss_reason, miss_fixable, "pred_not_in_cube", true);
		else if (m->has_count_rows && m->dim_ctx.kdim >= 0 &&
				 !sift_agg_map_dim_kmap_gran_injective(m, o, cd, &gran, nmatch, &sift_agg_map_kmap_ops))
			(void) map_set_miss(miss_reason, miss_fixable, "kmap_collision", false);
		else
		{
			MapCellPlan plan;

			m->has_period_row = false;
			if (!sift_agg_map_build_cell_plan(m, o, cd, &gran, &plan))
			{
				*miss_reason = "scope_weight_unscalable";
				*miss_fixable = false;
			}
			else if (pb->has_dist && !sift_agg_map_dist_gran_ok(m, o, cd, &gran, plan.cells, plan.ncells))
			{
				*miss_reason = "dist_overflow";
				*miss_fixable = false;
			}
			else
			{
				if (sp != NULL)
				{
					sp->pb = *pb;
					if (pb->record != NULL)
					{
						sp->record = *pb->record;
						sp->has_record = true;
					}
					sp->gran = gran;
					sift_preagg_span_ref(sp->gran.span);
					sp->plan = plan;
					sp->nmatch = nmatch;
					if (m->range_dim >= 0 && !m->use_month_cells && nmatch > 0)
					{
						sp->match_rows = MemoryContextAlloc(m->gcx, sizeof(uint32) * nmatch);
						memcpy(sp->match_rows, m->match_rows, sizeof(uint32) * nmatch);
					}
					sp->need_live = need_live;
					sp->whole = whole;
					sp->done = true;
					sp->has_plan = true;
					sp->use_vq_cells = m->use_vq_cells;
					sp->use_month_cells = m->use_month_cells;
					sp->has_const_month = m->has_const_month;
					sp->const_month = m->const_month;
				}
				else
				{
					if (m->range_dim < 0 || m->use_month_cells)
					{
						sift_agg_map_fold_cells(m, cd, &gran, &plan);
						if (pb->has_dist)
							sift_agg_map_fold_dist_cells(m, o, cd, &gran, &plan);
					}
					else
						for (uint32 p = 0; p < nmatch; p++)
						{
							m->period_row = m->match_rows[p];
							sift_agg_preagg_range_set_period(m->u->pipe->dim[m->range_dim], m->match_rows[p], m->rpay, m->spec->nkeys, m->rvec, m->rvalid);
							sift_agg_map_fold_cells(m, cd, &gran, &plan);
							if (pb->has_dist)
								sift_agg_map_fold_dist_cells(m, o, cd, &gran, &plan);
						}
				}
				done = true;
			}
			if (sp == NULL || !done)
				sift_agg_budget_release(m->u->budget, SIFT_AMEM_SPILL, plan.reserved);
		}
	}
	else if (done && sp != NULL)
	{
		sp->pb = *pb;
		sp->gran = gran;
		sp->nmatch = nmatch;
		sp->need_live = need_live;
		sp->whole = whole;
		sp->done = true;
		sp->use_vq_cells = m->use_vq_cells;
		sp->use_month_cells = m->use_month_cells;
		sp->has_const_month = m->has_const_month;
		sp->const_month = m->const_month;
	}
	else if (!done && *miss_reason == NULL)
	{
		*miss_reason = "granule_skipped";
		*miss_fixable = false;
	}
	MemoryContextSwitchTo(old);
	if (done && sp == NULL)
		sift_preagg_note_elem_hit(pb->stored, o, pb->cube, m->u->stats);
	return done;
}

bool
sift_agg_map_try_bound(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const char **miss_reason, bool *miss_fixable)
{
	return try_bound_internal(m, o, NULL, miss_reason, miss_fixable);
}

bool
sift_agg_map_prepare_bound(SiftAggMapPreagg *m, const SiftF2GranOffer *o, MapCombineSpan *sp,
						   const char **miss_reason, bool *miss_fixable)
{
	return try_bound_internal(m, o, sp, miss_reason, miss_fixable);
}

static void
map_cd_mark_leaf(Bitmapset **used, const SiftF2Store *store, int leaf)
{
	int			first;
	int			n;

	if (leaf < 0 || leaf >= store->ncols)
		return;
	first = store->att_first[store->leaf_attno[leaf]];
	n = sift_f2_store_attr_leaves(store, store->leaf_attno[leaf]);
	*used = bms_add_range(*used, first, first + n - 1);
}

static bool
map_cd_mark_attnos(const SiftPreaggStored *stored, const Bitmapset *attnos, Bitmapset **used)
{
	for (int bit = -1; (bit = bms_next_member(attnos, bit)) >= 0;)
	{
		const int	att = bit + FirstLowInvalidHeapAttributeNumber;

		if (att <= 0 || stored->binding.leaf == NULL)
			return false;
		if (stored->binding.leaf[att] >= 0)
			map_cd_mark_leaf(used, stored->binding.store, stored->binding.leaf[att]);
	}
	return true;
}

static void
map_cd_mark_cube(const SiftPreaggCubeDesc *cd, const SiftF2Store *store, Bitmapset **used, bool *bail)
{
	if (cd->nsketches > 0)
	{
		*bail = true;
		return;
	}
	for (int i = 0; i < cd->nmeasures; i++)
		map_cd_mark_leaf(used, store, cd->meas_leaf[i]);
	for (int i = 0; i < cd->ndistinct; i++)
		map_cd_mark_leaf(used, store, cd->dist_leaf[i]);
	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
		map_cd_mark_leaf(used, store, cd->enum_leaf);
}

void
sift_agg_map_cd_filter(const SiftAggMapPreagg *m, const SiftF2GranOffer *o,
					   const SiftPreaggStored *stored, const SiftPreaggCubeDesc *cd,
					   const MapBind *pb, uint64 *att_bloom_out, const Bitmapset **inputs_out)
{
	const SiftF2Store *store;
	Bitmapset  *used = NULL;
	Bitmapset  *attnos = NULL;
	Bitmapset  *rel;
	List	   *indpred;
	bool		bail = false;

	*att_bloom_out = stored != NULL ? stored->att_bloom : 0;
	*inputs_out = stored != NULL ? stored->inputs : NULL;
	if (stored == NULL || stored->inputs == NULL || stored->binding.store == NULL ||
		stored->has_lookup || m->u->table || (o != NULL && o->phys != NULL))
		return;
	if (pb == NULL && m->spec->vqual != NIL)
		return;
	store = stored->binding.store;

	if (cd != NULL)
		map_cd_mark_cube(cd, store, &used, &bail);
	else
		for (int k = 0; k < stored->plan_layout.ncubes && !bail; k++)
			map_cd_mark_cube(&stored->plan_layout.cube[k], store, &used, &bail);
	if (bail)
	{
		bms_free(used);
		return;
	}
	for (int i = 0; i < m->u->ncols; i++)
		map_cd_mark_leaf(&used, store, m->u->cols[i].leaf);
	for (int p = 0; p < m->u->ps.npred; p++)
		map_cd_mark_leaf(&used, store, m->u->ps.pred[p].col);
	map_cd_mark_leaf(&used, store, m->range_leaf);
	map_cd_mark_leaf(&used, store, m->month_leaf);
	map_cd_mark_leaf(&used, store, m->dim_ctx.mem_leaf);
	for (int i = 0; i < m->dim_ctx.nreq; i++)
		map_cd_mark_leaf(&used, store, m->dim_ctx.req[i].raw_leaf);
	for (int k = 0; k < m->nfdims; k++)
		map_cd_mark_leaf(&used, store, m->fdims[k].raw_leaf);
	if (m->spec->scope_weights != NULL && m->u->scope_col >= 0 && m->u->scope_col < m->u->ncols)
		map_cd_mark_leaf(&used, store, m->u->cols[m->u->scope_col].leaf);

	indpred = RelationGetIndexPredicate(stored->index);
	if (indpred != NIL)
		pull_varattnos((Node *) indpred, 1, &attnos);
	if (m->spec->fact_quals != NIL)
		pull_varattnos((Node *) m->spec->fact_quals, 1, &attnos);
	if (attnos != NULL)
	{
		const bool	ok = map_cd_mark_attnos(stored, attnos, &used);

		bms_free(attnos);
		if (!ok)
		{
			bms_free(used);
			return;
		}
	}
	if (pb != NULL && cd != NULL)
	{
		uint32		dmask = 0;

		if (pb->key_dim >= 0)
			dmask |= UINT32_C(1) << pb->key_dim;
		if (pb->nn_dim >= 0)
			dmask |= UINT32_C(1) << pb->nn_dim;
		for (int c = 0; c < m->u->nel; c++)
			if (pb->cdim[c] >= 0)
				dmask |= UINT32_C(1) << pb->cdim[c];
		if (pb->pbind.nf_dim >= 0)
			dmask |= UINT32_C(1) << pb->pbind.nf_dim;
		if (pb->scope.mode != SIFT_PSCOPE_NONE && pb->scope.scope_dim >= 0)
			dmask |= UINT32_C(1) << pb->scope.scope_dim;
		for (int p = 0; p < m->u->ps.npred; p++)
			if (pb->eb.pred_dim != NULL && pb->eb.pred_dim[p] >= 0)
				dmask |= UINT32_C(1) << pb->eb.pred_dim[p];
		if (pb->eb.vq != NULL)
		{
			map_cd_mark_leaf(&used, store, pb->eb.vq->leaf);
			for (int k = 0; k < pb->eb.vq->nexcl; k++)
			{
				map_cd_mark_leaf(&used, store, pb->eb.vq->excl[k].col);
				if (pb->eb.excl_dim[k] >= 0)
					dmask |= UINT32_C(1) << pb->eb.excl_dim[k];
			}
			for (int k = 0; k < pb->eb.vq->ndpred; k++)
			{
				map_cd_mark_leaf(&used, store, pb->eb.vq->dpred[k].col);
				if (pb->eb.dpred_dim[k] >= 0)
					dmask |= UINT32_C(1) << pb->eb.dpred_dim[k];
			}
		}
		if (pb->eb.vq_month_dim >= 0)
			dmask |= UINT32_C(1) << pb->eb.vq_month_dim;
		if (pb->eb.range_month_dim >= 0)
			dmask |= UINT32_C(1) << pb->eb.range_month_dim;
		if (pb->eb.month_key_dim >= 0)
			dmask |= UINT32_C(1) << pb->eb.month_key_dim;
		for (int k = 0; k < pb->eb.nfdims; k++)
			if (pb->eb.fdim_cube[k] >= 0)
				dmask |= UINT32_C(1) << pb->eb.fdim_cube[k];
		for (int i = 0; i < m->dim_ctx.nreq; i++)
		{
			if (pb->db.req[i].dim >= 0)
				dmask |= UINT32_C(1) << pb->db.req[i].dim;
			else
				map_cd_mark_leaf(&used, store, pb->db.req[i].phys_leaf);
		}
		for (int j = 0; j < m->spec->naggs; j++)
		{
			if (pb->meas[j] <= -2 && pb->meas[j] > MAP_DIST_ONLY)
				dmask |= UINT32_C(1) << (-2 - pb->meas[j]);
			if (pb->dist_mode[j] == DIST_SRC_DIM && pb->dist[j] >= 0)
				dmask |= UINT32_C(1) << pb->dist[j];
			else if (pb->dist_mode[j] == DIST_SRC_ZONE_CONST && pb->dist[j] >= 0)
				map_cd_mark_leaf(&used, store, pb->dist[j]);
		}
		for (int d = 0; d < cd->ndims; d++)
			if ((dmask >> d) & 1)
				map_cd_mark_leaf(&used, store, cd->dim_leaf[d]);
	}

	rel = bms_copy(stored->inputs);
	for (int leaf = -1; (leaf = bms_next_member(stored->inputs, leaf)) >= 0;)
	{
		if (leaf < store->ncols &&
			store->schema->cols[leaf].parent < 0 &&
			sift_f2_store_attr_leaves(store, store->leaf_attno[leaf]) == 1 &&
			!bms_is_member(leaf, used))
			rel = bms_del_member(rel, leaf);
	}
	bms_free(used);
	if (bms_equal(rel, stored->inputs))
	{
		bms_free(rel);
		return;
	}
	*att_bloom_out = sift_preagg_inputs_att_bloom(rel, store);
	*inputs_out = rel;
}
