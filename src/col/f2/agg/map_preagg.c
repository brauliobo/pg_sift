/*
 * col/f2/agg/map_preagg.c - Sift Aggregate answering granules of a map or an array from the cubes of its elements (col/f2/agg/map_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the aggregates of one statement or the keys of one granule, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/settings.h"
#include "agg/stats.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/distinct.h"
#include "core/cmp.h"
#include "core/popcount.h"

SiftAggMapPreagg *
sift_agg_map_preagg_begin(UnRun *u)
{
	const SiftAggSpec *spec = u->spec;
	SiftAggMapPreagg *m;
	const int	nn_col = sift_agg_map_notnull_col(spec);
	SiftAggElemEval *eev = nn_col < 0 ? u->eev : NULL;
	SiftTwoExtPlan list_ext = {0};
	bool		is_list_lookup = false;
	uint64		dims;
	uint32		common_mask = ~UINT32_C(0);

	if (u->where_empty || (u->pipe->sink != NULL && u->pipe->sink != sift_f2_unnest_scope_sink) || u->pipe->rows != NULL ||
		(u->x->where != NIL && !u->where_preds))
		return NULL;
	if (!sift_agg_map_preagg_spec_ok(spec, eev, &dims))
	{
		if (!sift_agg_map_list_lookup_init(u, spec, eev, &dims, &list_ext))
			return NULL;
		is_list_lookup = true;
	}
	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	m = palloc0(sizeof(SiftAggMapPreagg));
	*m = (SiftAggMapPreagg) {.u = u,.spec = spec,.dims = dims,.fonly = is_list_lookup ? 0 : sift_agg_elem_filter_only(spec, eev),.eev = eev,.nn_col = nn_col,
		.range_dim = -1,.range_leaf = -1,.month_key_idx = -1,.month_leaf = -1};
	if (is_list_lookup)
	{
		m->list_ext = palloc(sizeof(SiftTwoExtPlan));
		*m->list_ext = list_ext;
		if (m->list_ext->mapped_elem_quals != NIL)
		{
			m->mapped_eev = sift_agg_elem_eval_open(CurrentMemoryContext, m->list_ext->mapped_elem_quals);
			m->mapped_eev_cols = sift_agg_elem_eval_cols(m->mapped_eev);
		}
		sift_mem_init(&m->validation_mem, "sift map lookup validation", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
		m->list_bind = (SiftDerivedListBindCtx) {
			.u = u, .ext = m->list_ext, .cache_cx = CurrentMemoryContext,
			.validation_mem = &m->validation_mem
		};
	}
	for (int j = 0; j < spec->naggs; j++)
		m->has_count_rows |= spec->agg[j].kind == SAGG_COUNT_ROWS;
	for (int d = 0; d < u->x->ndims; d++)
		if (u->x->dim[d].mode == SAGG_J_RANGE_SMALL)
		{
			m->range_dim = d;
			m->range_leaf = u->cols[u->pipe->fslot[d][0]].leaf;
			break;
		}
	for (int i = 0; i < spec->nkeys; i++)
	{
		m->rpay[i] = (m->range_dim >= 0 && spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_DIM && spec->key[i].dim == m->range_dim) ? spec->key[i].slot : -1;
		m->dist_rpay[i] = (spec->nsets == 0 || ((common_mask >> i) & 1)) ? m->rpay[i] : -1;
		if (m->rpay[i] >= 0 && m->has_count_rows && sift_agg_key_generic(spec, &spec->key[i]))
		{
			pfree(m);
			return NULL;
		}
	}
	if (!sift_agg_map_dim_init(m))
	{
		if (m->list_ext != NULL)
			sift_mem_end(&m->validation_mem);
		sift_agg_map_dim_close(m);
		pfree(m);
		return NULL;
	}
	m->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	m->argvec = palloc0(Max(sift_agg_spec_nvec(spec), 1) * sizeof(SiftVec *));
	if (m->range_dim >= 0)
	{
		const SiftStarDim *dim = u->pipe->dim[m->range_dim];

		for (int i = 0; i < spec->nkeys; i++)
			if (m->rpay[i] >= 0)
			{
				const SiftVecType vt = sift_agg_preagg_star_vec_type(dim, m->rpay[i]);

				m->rvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
				m->rvec[i] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
					.valid = m->rvalid[i],.dense = true,.type = vt};
			}
	}
	if (u->ps.npred > 0)
		m->psets = sift_f2_pred_sets_new(CurrentMemoryContext, u->ps.npred);
	for (int c = 0; c < u->nel; c++)
		m->ev[c] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),.dense = true,.type = u->st[0].etype[c]};
	m->dv = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,.dense = true};
	m->acc = palloc(SIFT_VEC_LEN * Max(spec->naggs, 1) * sizeof(AggAcc));
	m->dist_aggs = palloc(Max(spec->naggs, 1) * sizeof(int));
	m->dist_seen = palloc(Max(spec->naggs, 1) * sizeof(bool));
	m->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg part");
	m->bcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg binding");
	m->payload_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg payload");
	m->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg granule");
	sift_agg_map_open_stored(m);
	return m;
}

void
sift_agg_map_preagg_end(SiftAggMapPreagg *m)
{
	sift_preagg_report_misses(&m->misses);
	if (m->cur_derived != NULL)
	{
		sift_derived_list_unlock(m->cur_derived);
		sift_derived_list_close(m->cur_derived);
		m->cur_derived = NULL;
	}
	for (int i = 0; i < m->part_cache_n; i++)
		if (m->part_cache[i].derived != NULL)
		{
			sift_derived_list_unlock(m->part_cache[i].derived);
			sift_derived_list_close(m->part_cache[i].derived);
			m->part_cache[i].derived = NULL;
		}
	if (m->list_ext != NULL)
	{
		sift_derived_list_close_validations(m->list_bind.validations);
		sift_derived_list_close_mvcc_cache(m->list_bind.mvcc_cache);
		sift_mem_end(&m->validation_mem);
	}
	foreach_ptr(SiftPreaggStored, stored, m->stored)
		sift_preagg_stored_close(stored);
	sift_agg_map_dim_close(m);
	MemoryContextDelete(m->pcx);
	MemoryContextDelete(m->bcx);
	MemoryContextDelete(m->payload_cx);
	MemoryContextDelete(m->gcx);
}

/* The values of the dimensions of cell grp as row n of the element columns */
static void
cell_dims(SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const MapBind *pb = &m->pb;

	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] >= 0)
		{
			const int	d = pb->cdim[c];
			const bool	null = (grp->dim_null_mask >> d) & 1;

			if (null)
				continue;
			sift_agg_preagg_dict_str_vec(&m->ev[c], &pb->dict[d], grp->keys[d], n);
			m->ev[c].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	if (m->month_key_idx >= 0 && !m->dim_ctx.month_shifted)
	{
		const int	slot = m->u->pipe->key_slot[m->month_key_idx];

		sift_agg_preagg_month_vec_put(m->u->em.out_data[slot], m->u->em.out_valid[slot], false, &m->pb.pp->cube[m->pb.cube],
									  &m->pb.eb, m->has_const_month, m->const_month, grp, n);
	}
	if (m->has_period_row)
		sift_agg_preagg_range_set_period_row(m->u->pipe->dim[m->range_dim], m->period_row,
											 m->rpay, m->spec->nkeys, m->rvec, m->rvalid, n);
	sift_agg_map_dim_cell(m, grp, n);
}

/* The state of aggregate j from n elements of cell grp, nv of them with a value of the bin measure; whole: the measures of the whole cell go with them */
static void
cell_acc(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int j, uint64 n, uint64 nv, bool whole, AggAcc *out)
{
	const int	meas = m->pb.meas[j];

	*out = (AggAcc) {0};
	if (meas == MAP_DIST_ONLY)
		return;
	if (meas == MAP_ROWS_ONLY)
		out->n = m->pb.nn_meas >= 0 && m->pb.nn_dim < 0 && !m->pb.enum_direct
			? sift_pag_measure(cd, grp, m->pb.nn_meas)->count_nonnull : n;
	else if (meas == MAP_ROWS_COUNT)
	{
		out->n = n;
		if (n > 0)
		{
			const uint64 tag = ((UINT64CONST(0xD6E8FEB86659FD93) ^
				(((uint64) MyProcPid << 32) ^ (++m->rows_tag * UINT64CONST(0x9E3779B97F4A7C15)))) |
				UINT64CONST(0xC000000000000000)) & ~UINT64CONST(1);

			out->v0 = tag;
			out->v1 = (int64) (tag | 1ULL);
		}
	}
	else if (meas == MAP_BIN_COUNT)
		out->n = nv;
	else if (meas < MAP_ROWS_ONLY)
		out->n = ((grp->dim_null_mask >> (MAP_DIM_COUNT(0) - meas)) & 1) ? 0 : n;
	else if (whole)
		sift_agg_preagg_meas_acc(&m->spec->agg[j], sift_pag_measure(cd, grp, meas), out);
	if (m->scope_mult > 1 && meas != MAP_ROWS_COUNT)
		(void) sift_agg_scope_scale_acc(&m->spec->agg[j], out, m->scope_mult);
}

static void
prep_batch(SiftAggMapPreagg *m, uint32 n, bool eval_derives)
{
	const SiftUnEmit *em = &m->u->em;
	SiftBatchSel *bs = em->obs;

	memset(m->keep, 0, sizeof(m->keep));
	for (int c = 0; c < m->u->nel; c++)
		m->ev[c].len = (uint16) n;
	if (m->eev != NULL && !(m->pb.bin_direct && m->pb.where_bin_mask != 0x3F) && !m->pb.enum_where)
		sift_agg_elem_eval(m->eev, m->ev, 0, n, NULL, m->keep);
	else
		for (uint32 i = 0; i < n; i++)
			m->keep[i >> 6] |= UINT64CONST(1) << (i & 63);
	if (m->month_key_idx >= 0 && !m->dim_ctx.month_shifted)
	{
		const int	slot = m->u->pipe->key_slot[m->month_key_idx];

		*em->out[slot] = (SiftVec) {.data = em->out_data[slot],.valid = em->out_valid[slot],
			.len = (uint16) n,.dense = true,.type = SVEC_I64};
	}
	sift_agg_map_dim_emit_prep(m, n);
	for (uint32 i = 0; i < n; i++)
		em->eidx[i] = i;
	for (int c = 0; c < em->nel; c++)
		if (em->eused[c])
			sift_vec_gather(em->out[em->ncols + c], em->out_valid[em->ncols + c], em->out_data[em->ncols + c], &m->ev[c], em->eidx, n);
	*bs = (SiftBatchSel) {.n_raw = (uint16) n};
	for (uint32 w = 0; w < (n + 63) / 64; w++)
		bs->n_active += (uint16) sift_pc64(bs->mask[w] = m->keep[w]);
	bs->all_active = bs->n_active == n;
	if (!eval_derives)
		return;
	if (m->dim_ctx.has_ldim_derive)
	{
		for (int k = 0; k < m->spec->nderive; k++)
			if (m->dim_ctx.derive_on[k])
			{
				if (m->spec->derive[k].kind == SVD_PG_EXPR)
					sift_un_emit_pg_pairs(em, k);
				else
					sift_un_emit_arith_pairs(em, k, n);
			}
	}
	else
		sift_un_emit_derive_pairs(em, n);
	if (bs->n_active == 0)
		return;
	sift_agg_map_dim_eval_jexpr(m, bs, n);
	sift_agg_map_dim_build_keys(m, n);
}

/* The n cells in the element columns and the states, through the quals of the element, on to the groups */
static void
emit_cells(SiftAggMapPreagg *m, int ndist, uint32 n)
{
	const SiftUnEmit *em = &m->u->em;
	SiftAggPipe *p = em->pipe;
	SiftBatchSel *bs = em->obs;

	prep_batch(m, n, true);
	if (bs->n_active == 0)
		return;
	for (int j = 0; j < sift_agg_spec_nvec(m->spec); j++)
		m->argvec[j] = p->arg_slot[j] < 0 ? NULL : em->out[p->arg_slot[j]];
	if (ndist > 0)
	{
		m->dv.len = (uint16) n;
		for (int i = 0; i < ndist; i++)
			m->argvec[m->dist_aggs[i]] = &m->dv;
		sift_agg_group_update_dist_batch(p->group, m->dist_aggs, ndist, bs, m->keyvec, m->argvec, !m->pb.bin_direct);
	}
	else
		sift_agg_group_update_cells(p->group, bs, m->keyvec, (m->pb.bin_direct || m->pb.enum_direct) ? NULL : m->argvec, m->acc);
}

static void emit_batch(SiftAggMapPreagg *m, uint32 n) { emit_cells(m, 0, n); }

static void
batch_reset(SiftAggMapPreagg *m)
{
	for (int c = 0; c < m->u->nel; c++)
		memset(m->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (m->month_key_idx >= 0 && !m->dim_ctx.month_shifted)
		memset(m->u->em.out_valid[m->u->pipe->key_slot[m->month_key_idx]], 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (m->use_month_cells)
		for (int i = 0; i < m->spec->nkeys; i++)
			if (m->rpay[i] >= 0)
			{
				m->rvec[i].all_valid = false;
				memset(m->rvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
			}
	sift_agg_map_dim_batch_reset(m);
}

/* Row n of the bin column: a value of bin b (SIFT_PAG_NBINS: NULL), which every predicate bin_pred takes compares with the cuts as the values of the bin do */
static void
bin_value(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int b, uint32 n)
{
	SiftVec    *v = &m->ev[m->pb.bcol];

	if (b == SIFT_PAG_NBINS)
		return;
	if (v->type == SVEC_F64)
		((double *) v->data)[n] = sift_pag_bin_rep_f8(cd->bin_cut, b);
	else
		((int64 *) v->data)[n] = sift_pag_bin_rep_i64(cd->bin_cut, b);
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

/* One more cell in the batch: the batch goes on when it is full */
static uint32
batch_push(SiftAggMapPreagg *m, uint32 n)
{
	if (++n < SIFT_VEC_LEN)
		return n;
	emit_batch(m, n);
	batch_reset(m);
	return 0;
}

/* The cell as one cell of each bin that holds elements, then one of the elements whose value is NULL; the measures of the cell go with the first */
static uint32
push_bins(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const SiftPreaggBins *bins = sift_pag_bins(cd, grp);
	uint64		left = grp->row_count;
	bool		whole = true;

	for (int b = 0; b <= SIFT_PAG_NBINS; b++)
	{
		const uint64 cnt = b < SIFT_PAG_NBINS ? bins->n[b] : left;

		left -= b < SIFT_PAG_NBINS ? cnt : 0;
		if (cnt == 0)
			continue;
		cell_dims(m, grp, n);
		bin_value(m, cd, b, n);
		for (int j = 0; j < m->spec->naggs; j++)
			cell_acc(m, cd, grp, j, cnt, b < SIFT_PAG_NBINS ? cnt : 0, whole, &m->acc[n * m->spec->naggs + j]);
		whole = false;
		n = batch_push(m, n);
	}
	return n;
}

/* Every needed distinct set of the surviving cells is exact (no overflow) and matches the aggregate's type */
static bool
dist_gran_ok(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
			 const SiftPreaggGran *gran, const uint32 *cells, uint32 ncells)
{
	return sift_agg_preagg_dist3_cells_ok(o, m->bcx, cd, gran, cells, ncells, m->spec->naggs, m->pb.dist_mode, m->pb.dist,
										  m->pb.dist_str, m->pb.bin_direct ? m->pb.bin_mask : NULL,
										  &m->pb.pbind, m->pb.dist_zones, m->pb.dist_zones_done);
}

static bool
mapped_where_passes(const SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp)
{
	SiftVec		ev1[SIFT_AGG_XELEM_COLS] = {0};
	SiftStrView buf1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		valid1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		keep[SIFT_VEC_WORDS] = {0};

	for (uint64 mask = m->mapped_eev_cols; mask != 0; mask &= mask - 1)
	{
		const int	c = pg_rightmost_one_pos64(mask);
		const int	d = m->pb.cdim[c];

		if (d < 0)
			return false;
		ev1[c] = (SiftVec) {.data = &buf1[c], .valid = &valid1[c], .len = 1, .dense = true, .type = m->ev[c].type};
		if (!((grp->dim_null_mask >> d) & 1))
		{
			sift_agg_preagg_dict_str_vec(&ev1[c], &m->pb.dict[d], grp->keys[d], 0);
			valid1[c] = 1;
		}
	}
	sift_agg_elem_eval(m->mapped_eev, ev1, 0, 1, NULL, keep);
	return (keep[0] & 1) != 0;
}

static bool
cell_passes(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	if (m->list_ext != NULL)
	{
		for (uint64 mask = m->list_ext->mapped_notnull_elem_mask; mask != 0; mask &= mask - 1)
		{
			const int	c = pg_rightmost_one_pos64(mask);
			const int	d = m->pb.cdim[c];

			if (d < 0 || ((grp->dim_null_mask >> d) & 1))
				return false;
		}
		for (uint64 mask = m->list_ext->mapped_null_elem_mask; mask != 0; mask &= mask - 1)
		{
			const int	c = pg_rightmost_one_pos64(mask);
			const int	d = m->pb.cdim[c];

			if (d < 0 || !((grp->dim_null_mask >> d) & 1))
				return false;
		}
		if (m->mapped_eev != NULL && !mapped_where_passes(m, grp))
			return false;
	}
	return sift_agg_map_cell_notnull(&m->pb, cd, grp) &&
		(m->pb.scope.mode == SIFT_PSCOPE_NONE ||
		 sift_agg_preagg_scope_cell_mult(&m->pb.scope, cd, m->pb.dict, grp) > 0) &&
		sift_agg_preagg_elem_cell_passes(o, m->u->ps.pred, m->u->ps.npred, cd, m->pb.dict, grp,
											&m->pb.pbind, &m->pb.eb, m->psets, m->pb.key_dim,
											m->pb.is_per_fact, m->use_vq_cells);
}

static uint32
push_dist_row(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
			  const SiftKeyDict *dict, int64 val, int b, int ndist, uint32 n)
{
	cell_dims(m, grp, n);
	if (b >= 0)
		bin_value(m, cd, b, n);
	sift_agg_preagg_dict_str_vec(&m->dv, dict, val, n);
	if (++n == SIFT_VEC_LEN)
	{
		emit_cells(m, ndist, n);
		batch_reset(m);
		return 0;
	}
	return n;
}

static uint32
push_dist_bin(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
			  const SiftKeyDict *dict, const int64 *values, uint32 nv, int bin, int ndist, uint32 cmatch, uint32 n)
{
	const bool has_ldim = m->dim_ctx.ldim >= 0;
	const bool has_kdim = m->dim_ctx.kdim >= 0;
	uint32 dr = has_ldim ? sift_agg_map_dim_ldim_first(m, grp) : 0;

	if (has_ldim && dr == 0)
		return n;
	do
	{
		uint32 kr = has_kdim ? sift_agg_map_dim_kdim_first(m, grp) : 0;

		m->dim_ctx.ldim_row = dr;
		do
		{
			m->dim_ctx.kdim_row = kr;
			for (uint32 p = 0; p < cmatch; p++)
			{
				m->has_period_row = m->use_month_cells;
				if (m->use_month_cells)
					m->period_row = m->match_rows[p];
				for (uint32 v = 0; v < nv; v++)
					n = push_dist_row(m, cd, grp, dict, values[v], bin, ndist, n);
			}
			kr = kr != 0 ? sift_agg_map_dim_kdim_next(m, kr) : 0;
		} while (kr != 0);
		dr = dr != 0 ? sift_agg_map_dim_ldim_next(m, dr) : 0;
	} while (dr != 0);
	return n;
}

static uint32
push_dist_ref_bytes(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd,
					const SiftPreaggGroupHdr *grp, const SiftPreaggDistRef *ref, const uint8 *bytes,
					int d, bool is_str, uint32 cap, int bcol, int ndist, uint32 cmatch, uint32 n)
{
	uint32		nv;

	if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
		return n;
	nv = sift_preagg_dist_values(ref, bytes, m->dvals, cap);
	if (nv > cap)
		SIFT_FAIL_CORRUPT("sift: a set of distinct values names more codes than its dictionary holds");
	return push_dist_bin(m, cd, grp, is_str ? &m->pb.ddict[d] : NULL, m->dvals, nv, bcol, ndist, cmatch, n);
}

static uint32
push_dist_ref(SiftAggMapPreagg *m, const SiftPreaggGran *gran, const SiftPreaggCubeDesc *cd,
			  const SiftPreaggGroupHdr *grp, int d, int b, bool is_str, uint32 cap, int bcol,
			  int ndist, uint32 cmatch, uint32 n)
{
	const SiftPreaggDistRef *ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
	const uint8 *bytes;

	if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
		return n;
	bytes = ref->len > 0 ? sift_preagg_gran_dist_read(gran->rel, gran, ref) : NULL;
	return push_dist_ref_bytes(m, cd, grp, ref, bytes, d, is_str, cap, bcol, ndist, cmatch, n);
}

static uint32
fold_dist_one(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
			  const SiftPreaggGroupHdr *grp, int ndist, uint8 mode, int d, bool is_str,
			  int64 zval, int nb, uint32 cap, uint32 cmatch, uint32 n)
{
	const MapBind *pb = &m->pb;

	if (mode != DIST_SRC_LIST)
	{
		const SiftKeyDict *dict = mode == DIST_SRC_DIM && is_str ? &pb->dict[d] : NULL;
		const int64 val = mode == DIST_SRC_DIM ? grp->keys[d] : zval;
		const SiftPreaggBins *bins;
		uint64 left = grp->row_count;

		if (mode == DIST_SRC_DIM && ((grp->dim_null_mask >> d) & 1))
			return n;
		if (pb->bcol < 0)
			return push_dist_bin(m, cd, grp, dict, &val, 1, -1, ndist, cmatch, n);
		bins = sift_pag_bins(cd, grp);
		for (int b = 0; b <= SIFT_PAG_NBINS; b++)
		{
			const uint64 cnt = b < SIFT_PAG_NBINS ? bins->n[b] : left;

			left -= b < SIFT_PAG_NBINS ? cnt : 0;
			if (cnt > 0)
				n = push_dist_bin(m, cd, grp, dict, &val, 1, b, ndist, cmatch, n);
		}
		return n;
	}
	for (int b = 0; b < nb; b++)
		n = push_dist_ref(m, gran, cd, grp, d, b, is_str, cap, pb->bcol >= 0 ? b : -1, ndist, cmatch, n);
	return n;
}

static SiftVecType
dist_vec_type(const SiftAggCall *a, bool is_str)
{
	return is_str ? SVEC_STRVIEW : (sift_agg_class(a->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);
}

typedef struct MapCellPlan
{
	uint32	   *cells, *mult, *ldim_first, *moff, *mrows;
	uint32		ncells;
	uint64		reserved;
} MapCellPlan;

static bool
build_cell_plan(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, MapCellPlan *plan)
{
	uint32		mcap = 0, mlen = 0;
	const bool	has_weights = m->spec->scope_weights != NULL, has_ldim = m->dim_ctx.ldim >= 0;
	const uint64 base_bytes = (uint64) Max(gran->ncells, 1) * sizeof(uint32) * (1 + (uint64) has_weights + (uint64) has_ldim) +
		(m->use_month_cells ? (uint64) (gran->ncells + 1) * sizeof(uint32) : 0);
	bool		scalable = true;

	plan->reserved = 0;
	if (!sift_agg_budget_try_reserve(m->u->budget, SIFT_AMEM_SPILL, base_bytes))
		return false;
	plan->reserved = base_bytes;
	plan->cells = palloc(Max(gran->ncells, 1) * sizeof(uint32));
	plan->ncells = 0;
	plan->mult = has_weights ? palloc(Max(gran->ncells, 1) * sizeof(uint32)) : NULL;
	plan->ldim_first = has_ldim ? palloc(Max(gran->ncells, 1) * sizeof(uint32)) : NULL;
	plan->moff = m->use_month_cells ? palloc((gran->ncells + 1) * sizeof(uint32)) : NULL;
	plan->mrows = NULL;
	if (has_weights)
		scalable = sift_agg_scope_spec_scalable(m->spec);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint32		cmatch = 1;
		uint32		w = 1;
		uint32		dr = 0;

		if (grp->row_count == 0 || !cell_passes(m, o, cd, grp))
			continue;
		if (has_weights)
		{
			w = sift_agg_preagg_scope_cell_mult(&m->pb.scope, cd, m->pb.dict, grp);
			if (w == 0)
				continue;
			if (w > 1 && !scalable)
				return false;
		}
		if (has_ldim)
		{
			dr = sift_agg_map_dim_ldim_first(m, grp);
			if (dr == 0)
				continue;
		}
		if (m->use_month_cells)
		{
			if (!sift_agg_map_cell_month_matches(m, cd, grp, &cmatch))
				continue;
			if (mlen + cmatch > mcap)
			{
				const uint32 ncap = Max(Max(mcap * 2, mlen + cmatch), 64);

				if (!sift_agg_budget_try_reserve(m->u->budget, SIFT_AMEM_SPILL, (uint64) (ncap - mcap) * sizeof(uint32)))
					return false;
				plan->reserved += (uint64) (ncap - mcap) * sizeof(uint32);
				mcap = ncap;
				plan->mrows = plan->mrows != NULL ? repalloc(plan->mrows, mcap * sizeof(uint32)) : palloc(mcap * sizeof(uint32));
			}
			plan->moff[plan->ncells] = mlen;
			memcpy(plan->mrows + mlen, m->match_rows, cmatch * sizeof(uint32));
			mlen += cmatch;
		}
		if (has_weights)
			plan->mult[plan->ncells] = w;
		if (has_ldim)
			plan->ldim_first[plan->ncells] = dr;
		plan->cells[plan->ncells++] = c;
	}
	if (plan->moff != NULL)
		plan->moff[plan->ncells] = mlen;
	return true;
}

static inline uint32
plan_cell_matches(SiftAggMapPreagg *m, const MapCellPlan *plan, uint32 ci)
{
	uint32		cmatch = 1;

	if (m->use_month_cells)
	{
		cmatch = plan->moff[ci + 1] - plan->moff[ci];
		memcpy(m->match_rows, plan->mrows + plan->moff[ci], cmatch * sizeof(uint32));
	}
	return cmatch;
}

static void
fold_dist_cells(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, const MapCellPlan *plan)
{
	const MapBind *pb = &m->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	if (plan->ncells == 0)
		return;
	memset(m->dist_seen, 0, m->spec->naggs * sizeof(bool));
	for (int j = 0; j < m->spec->naggs; j++)
	{
		const uint8 mode = pb->dist_mode[j];
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];
		const SiftVecType type = dist_vec_type(&m->spec->agg[j], is_str);
		int			ndist = 0;
		uint32		cap = 0,
					n = 0;
		int64		zval = 0;

		if (mode == DIST_SRC_NONE || m->dist_seen[j])
			continue;
		if (mode == DIST_SRC_ZONE_CONST && !sift_agg_preagg_zone_const(&pb->dist_zones[j][o->g], o->gd->nrows, &zval))
			continue;
		m->dv.type = type;
		for (int k = j; k < m->spec->naggs; k++)
			if (pb->dist_mode[k] == mode && pb->dist[k] == d && pb->dist_str[k] == is_str &&
				dist_vec_type(&m->spec->agg[k], is_str) == type)
			{
				m->dist_seen[k] = true;
				m->dist_aggs[ndist++] = k;
			}
		if (mode == DIST_SRC_LIST)
		{
			cap = is_str ? Max(pb->ddict[d].d.n, SIFT_PAG_DIST_LIST_MAX) : SIFT_PAG_DIST_PACKED_MAX;
			sift_agg_preagg_dist_dvals_grow(GetMemoryChunkContext(m), &m->dvals, &m->dvals_cap, cap);
		}
		if (pb->bin_direct)
		{
			int		   *group_aggs = palloc(ndist * sizeof(int));
			uint8		umask = 0;

			memcpy(group_aggs, m->dist_aggs, ndist * sizeof(int));
			for (int i = 0; i < ndist; i++)
				umask |= pb->bin_mask[group_aggs[i]];
			for (int b = 0; b < nb; b++)
			{
				int			sub_ndist = 0;

				if (!((umask >> b) & 1))
					continue;
				for (int i = 0; i < ndist; i++)
					if ((pb->bin_mask[group_aggs[i]] >> b) & 1)
						m->dist_aggs[sub_ndist++] = group_aggs[i];
				if (sub_ndist == 0)
					continue;
				batch_reset(m);
				n = 0;
				if (mode == DIST_SRC_LIST)
				{
					const SiftPreaggDistRef **refs = palloc_array(const SiftPreaggDistRef *, plan->ncells);
					const uint8 **bufs = palloc_array(const uint8 *, plan->ncells);

					for (uint32 ci = 0; ci < plan->ncells; ci++)
					{
						const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, plan->cells[ci]);

						refs[ci] = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
					}
					sift_preagg_gran_dist_batch_read(gran->rel, gran, refs, (int) plan->ncells, bufs);
					for (uint32 ci = 0; ci < plan->ncells; ci++)
					{
						const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, plan->cells[ci]);
						const uint32 cmatch = plan_cell_matches(m, plan, ci);

						n = push_dist_ref_bytes(m, cd, grp, refs[ci], bufs[ci], d, is_str, cap, -1, sub_ndist, cmatch, n);
					}
					pfree(refs);
					pfree(bufs);
				}
				else
					for (uint32 ci = 0; ci < plan->ncells; ci++)
					{
						const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, plan->cells[ci]);
						const uint32 cmatch = plan_cell_matches(m, plan, ci);
						const SiftKeyDict *dict = mode == DIST_SRC_DIM && is_str ? &pb->dict[d] : NULL;
						const int64 val = mode == DIST_SRC_DIM ? grp->keys[d] : zval;
						const SiftPreaggBins *bins = sift_pag_bins(cd, grp);
						uint64		cnt;

						if (mode == DIST_SRC_DIM && ((grp->dim_null_mask >> d) & 1))
							continue;
						if (b < SIFT_PAG_NBINS)
							cnt = bins->n[b];
						else
						{
							cnt = grp->row_count;
							for (int k = 0; k < SIFT_PAG_NBINS; k++)
								cnt -= bins->n[k];
						}
						if (cnt > 0)
							n = push_dist_bin(m, cd, grp, dict, &val, 1, -1, sub_ndist, cmatch, n);
					}
				if (n > 0)
					emit_cells(m, sub_ndist, n);
			}
			pfree(group_aggs);
			continue;
		}
		batch_reset(m);
		for (uint32 ci = 0; ci < plan->ncells; ci++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, plan->cells[ci]);
			const uint32 cmatch = plan_cell_matches(m, plan, ci);

			n = fold_dist_one(m, cd, gran, grp, ndist, mode, d, is_str, zval, nb, cap, cmatch, n);
		}
		if (n > 0)
			emit_cells(m, ndist, n);
	}
	m->has_period_row = false;
}

static uint32
fold_cell_count_only(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd,
					 const SiftPreaggGroupHdr *grp, uint32 n, uint64 cnt)
{
	const int	naggs = m->spec->naggs;

	if (cnt == 0)
		return n;
	cell_dims(m, grp, n);
	for (int j = 0; j < naggs; j++)
		cell_acc(m, cd, grp, j, cnt, cnt, false, &m->acc[n * naggs + j]);
	return batch_push(m, n);
}

static uint32
fold_cell_enum_group(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd,
					 const SiftPreaggGroupHdr *grp, uint32 n)
{
	const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);
	const uint32 *nn = m->pb.enum_nn ? sift_pag_fact_enum_nn(cd, grp) : NULL;
	const SiftPartDict *pd = m->pb.enum_dict;
	const int	ec = m->pb.enum_group_col;

	for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
	{
		const uint64 cnt = nn != NULL ? nn[s] : ee->cnt[s];

		if (ee->hash[s] == 0 || cnt == 0)
			continue;
		for (uint32 dc = 0; dc < pd->n; dc++)
		{
			const uint32 dlen = pd->off[dc + 1] - pd->off[dc];
			const char *ds = pd->bytes + pd->off[dc];

			if (sift_pag_enum_hash(ds, dlen) == ee->hash[s])
			{
				((SiftStrView *) m->ev[ec].data)[n] = sift_vstr_make(ds, dlen);
				m->ev[ec].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
				n = fold_cell_count_only(m, cd, grp, n, cnt);
				break;
			}
		}
	}
	return n;
}

static uint32
fold_cell_one(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, uint32 cmatch, uint32 n)
{
	const int	naggs = m->spec->naggs;

	for (uint32 p = 0; p < cmatch; p++)
	{
		m->has_period_row = m->use_month_cells;
		if (m->use_month_cells)
			m->period_row = m->match_rows[p];
		if (m->pb.bcol >= 0 && !m->pb.bin_direct)
		{
			n = push_bins(m, cd, grp, n);
			continue;
		}
		if (m->pb.enum_group_col >= 0)
		{
			n = fold_cell_enum_group(m, cd, grp, n);
			continue;
		}
		if (m->pb.enum_where)
		{
			const uint64 cnt = sift_agg_map_enum_hash_count(cd, grp, m->pb.enum_where_hash, m->pb.enum_nn);

			n = fold_cell_count_only(m, cd, grp, n, cnt);
			continue;
		}
		cell_dims(m, grp, n);
		if (m->pb.bcol >= 0 && m->pb.bin_direct)
		{
			const SiftPreaggBins *bins = sift_pag_bins(cd, grp);
			uint64		bcnt[SIFT_PAG_NBINS + 1];
			uint64		left = grp->row_count;
			uint64		wcnt = grp->row_count;

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				bcnt[b] = bins->n[b];
				left -= bcnt[b];
			}
			bcnt[SIFT_PAG_NBINS] = left;
			if (m->pb.where_bin_mask != 0x3F)
			{
				wcnt = 0;
				for (int b = 0; b <= SIFT_PAG_NBINS; b++)
					if ((m->pb.where_bin_mask >> b) & 1)
						wcnt += bcnt[b];
				if (wcnt == 0)
					continue;
			}
			for (int j = 0; j < naggs; j++)
			{
				const SiftAggCall *a = &m->spec->agg[j];

				if (a->fclause > 0)
				{
					const uint8 mask = m->pb.bin_mask[j];
					uint64		cnt = 0;

					for (int b = 0; b <= SIFT_PAG_NBINS; b++)
						if ((mask >> b) & 1)
							cnt += bcnt[b];
					cell_acc(m, cd, grp, j, cnt, cnt, false, &m->acc[n * naggs + j]);
				}
				else if (m->pb.where_bin_mask != 0x3F)
					cell_acc(m, cd, grp, j, wcnt, wcnt, false, &m->acc[n * naggs + j]);
				else
					cell_acc(m, cd, grp, j, grp->row_count, grp->row_count - bcnt[SIFT_PAG_NBINS], true, &m->acc[n * naggs + j]);
			}
		}
		else
			for (int j = 0; j < naggs; j++)
			{
				const bool e = m->pb.enum_direct;
				const uint64 cnt = e ? sift_agg_map_enum_count(&m->pb, cd, grp, m->spec->agg[j].fclause > 0 ? j : -1) : grp->row_count;
				cell_acc(m, cd, grp, j, cnt, e ? cnt : 0, !e || m->spec->agg[j].fclause == 0, &m->acc[n * naggs + j]);
			}
		n = batch_push(m, n);
	}
	return n;
}

/* The cells of the granule that hold elements, a batch at a time */
static void
fold_cells(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, const MapCellPlan *plan)
{
	uint32		n = 0;

	if (plan->ncells == 0)
		return;
	batch_reset(m);
	for (uint32 ci = 0; ci < plan->ncells; ci++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, plan->cells[ci]);
		const uint32 cmatch = plan_cell_matches(m, plan, ci);

		m->scope_mult = plan->mult != NULL ? plan->mult[ci] : 1;
		if (m->dim_ctx.ldim >= 0)
		{
			for (uint32 dr = plan->ldim_first[ci]; dr != 0; dr = sift_agg_map_dim_ldim_next(m, dr))
			{
				m->dim_ctx.ldim_row = dr;
				n = sift_agg_map_kmap_fold_cell(m, cd, grp, cmatch, n, fold_cell_one);
			}
		}
		else
			n = sift_agg_map_kmap_fold_cell(m, cd, grp, cmatch, n, fold_cell_one);
	}
	m->scope_mult = 1;
	if (n > 0)
		emit_batch(m, n);
	m->has_period_row = false;
}
static const MapKmapOps kmap_ops = {cell_passes, cell_dims, prep_batch, batch_reset};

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

bool
sift_agg_map_try_bound(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const char **miss_reason, bool *miss_fixable)
{
	MapBind    *pb = &m->pb;
	const SiftPreaggCubeDesc *cd;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint32		nmatch = 1;
	MemoryContext old;
	SiftPreaggGran gran;
	ZoneVerdict absence;
	bool		pruned, need_live, whole, done = false;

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
		sift_preagg_note_elem_hit(pb->stored, o, pb->cube, m->u->stats);
		return true;
	}
	need_live = pb->stored != NULL && pb->stored->live &&
		pb->stored->granularity == SIFT_PREAGG_GRANULE &&
		(o->dead != NULL || o->pend_hit ||
		 (o->patch != NULL && (o->patch->attnum_bloom & pb->stored->att_bloom) != 0) ||
		 (pb->record != NULL && (pb->record->link.src_ndead > 0 || (pb->record->link.flags & SIFT_DERIVED_BATCH_CD))));
	if (sift_agg_map_dense_rejects(m, o, cd, &whole))
		return map_set_miss(miss_reason, miss_fixable, "cube_cost_exceeds_raw", false);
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
	if ((need_live || whole) && !gran.pruned_all)
	{
		m->members_read += map_elements(cd, &gran);
		m->member_rows_read += o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	}
	if (gran.pruned_all)
		done = true;
	else if (gran.ncells > 0 && need_live)
	{
		SiftPreaggReads reads = {.dist = pb->has_dist ? ~UINT32_C(0) : 0,.per_fact = pb->is_per_fact};

		for (int j = 0; j < m->spec->naggs; j++)
		{
			const int	meas = pb->meas[j];
			const SiftAggCall *a = &m->spec->agg[j];

			if (meas >= 0 && meas < SIFT_PREAGG_MAX_MEAS)
			{
				const uint32 bit = UINT32_C(1) << meas;

				reads.meas |= bit;
				if (a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
					reads.minmax |= bit;
				if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64)
					reads.float_sum |= bit;
			}
		}
		if (pb->nn_meas >= 0 && pb->nn_meas < SIFT_PREAGG_MAX_MEAS)
			reads.meas |= UINT32_C(1) << pb->nn_meas;
		if (pb->bcol >= 0 && cd->bin_meas > 0)
			reads.meas |= UINT32_C(1) << (cd->bin_meas - 1);
		if (!sift_preagg_elem_live_subtract(pb->stored, pb->record, o, cd, pb->dict, &reads, &gran))
			gran.ncells = 0;
	}
	if (!done && gran.ncells > 0)
	{
		if (!sift_agg_preagg_elem_verify_cells(o, m->u->ps.pred, m->u->ps.npred, cd, pb->dict, &gran, &pb->pbind, &pb->eb,
											   m->psets, pb->key_dim, pb->is_per_fact, m->use_vq_cells,
											   m->month_key_idx >= 0 && !m->has_const_month) ||
			!sift_agg_map_dim_verify_shift(m, o, cd, &gran, nmatch, cell_passes))
			(void) map_set_miss(miss_reason, miss_fixable, "pred_not_in_cube", true);
		else if (m->has_count_rows && m->dim_ctx.kdim >= 0 &&
				 !sift_agg_map_dim_kmap_gran_injective(m, o, cd, &gran, nmatch, &kmap_ops))
			(void) map_set_miss(miss_reason, miss_fixable, "kmap_collision", false);
		else
		{
			MapCellPlan plan;

			m->has_period_row = false;
			if (!build_cell_plan(m, o, cd, &gran, &plan))
			{
				*miss_reason = "scope_weight_unscalable";
				*miss_fixable = false;
			}
			else if (pb->has_dist && !dist_gran_ok(m, o, cd, &gran, plan.cells, plan.ncells))
			{
				*miss_reason = "dist_overflow";
				*miss_fixable = false;
			}
			else
			{
				if (m->range_dim < 0 || m->use_month_cells)
				{
					fold_cells(m, cd, &gran, &plan);
					if (pb->has_dist)
						fold_dist_cells(m, o, cd, &gran, &plan);
				}
				else
					for (uint32 p = 0; p < nmatch; p++)
					{
						m->period_row = m->match_rows[p];
						sift_agg_preagg_range_set_period(m->u->pipe->dim[m->range_dim], m->match_rows[p], m->rpay, m->spec->nkeys, m->rvec, m->rvalid);
						fold_cells(m, cd, &gran, &plan);
						if (pb->has_dist)
							fold_dist_cells(m, o, cd, &gran, &plan);
					}
				done = true;
			}
			sift_agg_budget_release(m->u->budget, SIFT_AMEM_SPILL, plan.reserved);
		}
	}
	else if (!done && *miss_reason == NULL)
	{
		*miss_reason = "granule_skipped";
		*miss_fixable = false;
	}
	MemoryContextSwitchTo(old);
	if (done)
		sift_preagg_note_elem_hit(pb->stored, o, pb->cube, m->u->stats);
	return done;
}
