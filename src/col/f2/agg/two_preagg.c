/*
 * col/f2/agg/two_preagg.c - two-level post-cube re-aggregation over Format 2 per-fact element cubes (col/f2/agg/two_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement or the distinct values of one granule, not the rows of the table */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/float.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/group/int.h"
#include "agg/settings.h"
#include "agg/two/hash.h"
#include "agg/unnest/cells.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/pred/pred.h"
#include "core/steps.h"

static bool
dist_gran_ok(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
			 const SiftPreaggGran *gran, const uint32 *cells, uint32 ncells)
{
	return sift_agg_preagg_dist3_cells_ok(o, ctx->pcx, cd, gran, cells, ncells, ctx->plan->naggs, ctx->pb.dist_mode,
										  ctx->pb.dist, ctx->pb.dist_str, ctx->pb.bin_mask, &ctx->pb.pbind,
										  ctx->pb.dist_zones, ctx->pb.dist_zones_done);
}

static bool
elem_where_passes(TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp)
{
	return sift_agg_preagg_elem_where_passes(grp, ctx->pb.cdim, ctx->pb.dict, ctx->ev,
											 ctx->eev, ctx->eev_cols);
}

static bool
month_in_plan(const SiftPreaggMonthPlan *mp, int32 m)
{
	int			lo = 0,
				hi = mp->nmonths - 1;

	while (lo <= hi)
	{
		const int	mid = lo + ((hi - lo) >> 1);

		if (mp->months[mid] == m)
			return true;
		if (mp->months[mid] < m)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	return false;
}

bool
two_preagg_cell_passes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	SIFT_PREAGG_RSTAT(cell_pass_evals);
	if (ctx->mplan.partial)
	{
		const int	md = ctx->mplan.month_dim;

		if (md < 0 || ((grp->dim_null_mask >> md) & 1) ||
			!month_in_plan(&ctx->mplan, sift_agg_preagg_cell_month(cd, grp, md)))
			return false;
	}
	if (!sift_agg_preagg_elem_cell_passes(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, ctx->pb.dict, grp,
										  &ctx->pb.pbind, &ctx->pb.eb, ctx->psets, ctx->pb.key_dim,
										  ctx->pb.is_list, ctx->use_vq_cells))
		return false;
	if (ctx->ext != NULL &&
		!sift_agg_preagg_mapped_masks_pass(ctx->pb.cdim, ctx->ext->mapped_notnull_elem_mask,
										   ctx->ext->mapped_null_elem_mask, grp))
		return false;
	if (ctx->pb.nn_meas >= 0 &&
		(ctx->pb.is_list ? sift_pag_fact_meas(cd, grp, ctx->pb.nn_meas)
						 : sift_pag_measure(cd, grp, ctx->pb.nn_meas))->count_nonnull == 0)
		return false;
	return two_preagg_entity_present(ctx, o, grp) && (ctx->eev == NULL || elem_where_passes(ctx, grp));
}

static void
batch_reset(TwoPreaggCtx *ctx)
{
	if (ctx->sp.batch_cx != NULL)
		MemoryContextReset(ctx->sp.batch_cx);
	for (int c = 0; c < ctx->u->nel; c++)
		memset(ctx->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ctx->kv_buf[i].valid != NULL)
			memset(ctx->kv_buf[i].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ctx->rpay[i] >= 0)
		{
			ctx->rvec[i].all_valid = false;
			memset(ctx->rvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		}
}

static void
cell_dims(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
		  const TwoFoldGran *f, uint32 cell, TupleTableSlot *sp_slot, uint32 n)
{
	const TwoPartBind *pb = &ctx->pb;
	uint32		staged = f->keys != NULL ? f->key_mask : 0;

	if (staged != 0)
	{
		const TwoKeyValue *src = f->keys + (Size) cell * f->nkeys;

		if (!f->key_ok[cell])
			SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
		for (uint32 m = staged; m != 0; m &= m - 1, src++)
		{
			const int i = __builtin_ctz(m);
			SiftVec *dst = ctx->keyvec[i];
			const Size width = sift_vec_cell_size(dst->type);

			if ((f->key_valid[cell] >> i) & 1)
			{
				memcpy((char *) dst->data + n * width, src, width);
				dst->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
			}
		}
	}
	else
	{
		for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		{
			const TwoSharedDim *sd = f->shared_dim[i];

			if (sd == NULL)
				continue;
			if (!sd->ok)
				SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
			staged |= UINT32_C(1) << i;
			if (sd->valid[cell])
			{
				SiftVec	   *dst = ctx->keyvec[i];
				const Size	width = sift_vec_cell_size(dst->type);

				memcpy((char *) dst->data + n * width, &sd->vals[cell], width);
				dst->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
			}
		}
	}
	for (int c = 0; staged == 0 && c < ctx->u->nel; c++)
		if (pb->cdim[c] >= 0)
		{
			const int	d = pb->cdim[c];

			if ((grp->dim_null_mask >> d) & 1)
				continue;
			sift_agg_preagg_dict_str_vec(&ctx->ev[c], &pb->dict[d], grp->keys[d], n);
			ctx->ev[c].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	if (ctx->ext != NULL)
	{
		two_preagg_put_ext_keys(ctx, o, grp, sp_slot, n, staged);
		return;
	}
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
	{
		if ((staged >> i) & 1)
			continue;
		if (i == ctx->plan->month_key_idx)
		{
			two_preagg_put_month_key(ctx, grp, &ctx->kv_buf[i], n);
			continue;
		}
		{
			const int	c = ctx->plan->key_ecol[i];
			int			d;

			if (c < 0)
				continue;
			d = pb->cdim[c];
			if (ctx->kv_buf[i].type != SVEC_I32 || ((grp->dim_null_mask >> d) & 1))
				continue;
			((int32 *) ctx->kv_buf[i].data)[n] = (int32) grp->keys[d];
			ctx->kv_buf[i].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	}
	if (ctx->has_period_row)
		sift_agg_preagg_range_set_period_row(ctx->u->pipe->dim[ctx->range_dim], ctx->period_row,
											 ctx->rpay, ctx->outer_spec->nkeys, ctx->rvec, ctx->rvalid, n);
}

static void
prep_batch_sel(TwoPreaggCtx *ctx, uint32 n, SiftBatchSel *bs)
{
	for (int c = 0; c < ctx->u->nel; c++)
		ctx->ev[c].len = (uint16) n;
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		ctx->keyvec[i]->len = (uint16) n;
	*bs = (SiftBatchSel) {.n_raw = (uint16) n,.n_active = (uint16) n,.all_active = true};
	for (uint32 w = 0; w < (n + 63) / 64; w++)
		bs->mask[w] = w + 1 < (n + 63) / 64 || (n & 63) == 0 ? ~UINT64CONST(0) : (UINT64CONST(1) << (n & 63)) - 1;
}

static void
emit_cells(TwoPreaggCtx *ctx, uint32 n)
{
	SiftBatchSel bs;

	prep_batch_sel(ctx, n, &bs);
	if (bs.n_active > 0)
		sift_agg_group_update_cells(ctx->outer_group, &bs, ctx->keyvec, NULL, ctx->acc);
}

void
two_preagg_emit_reduced(TwoPreaggCtx *ctx, const TwoKeyValue *keys, const uint32 *valid,
						const AggAcc *acc, uint32 ngroups)
{
	const int	nkeys = ctx->outer_spec->nkeys;
	const int	naggs = ctx->outer_spec->naggs;
	uint32		n = 0;

	batch_reset(ctx);
	for (uint32 g = 0; g < ngroups; g++)
	{
		const uint32 kv = valid[g];

		for (int i = 0; i < nkeys; i++)
		{
			if ((kv >> i) & 1)
			{
				SiftVec	   *dst = ctx->keyvec[i];
				const Size	width = sift_vec_cell_size(dst->type);

				memcpy((char *) dst->data + n * width, &keys[(Size) g * nkeys + i], width);
				dst->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
			}
		}
		memcpy(&ctx->acc[n * naggs], &acc[(Size) g * naggs], sizeof(AggAcc) * naggs);
		if (++n == SIFT_VEC_LEN)
		{
			emit_cells(ctx, n);
			batch_reset(ctx);
			n = 0;
		}
	}
	if (n > 0)
		emit_cells(ctx, n);
}

static void
emit_dist_batch(TwoPreaggCtx *ctx, const int *aggs, int naggs, uint32 n)
{
	SiftBatchSel bs;

	prep_batch_sel(ctx, n, &bs);
	ctx->dv.len = (uint16) n;
	for (int i = 0; i < naggs; i++)
		ctx->argvec[aggs[i]] = &ctx->dv;
	if (bs.n_active > 0)
		sift_agg_group_update_dist_batch(ctx->outer_group, aggs, naggs, &bs, ctx->keyvec, ctx->argvec, false);
	for (int i = 0; i < naggs; i++)
		ctx->argvec[aggs[i]] = NULL;
}

static void
copy_cell_acc(TwoPreaggCtx *ctx, const TwoFoldGran *f, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
			  uint32 c, AggAcc *out)
{
	const int naggs = ctx->outer_spec->naggs;

	if (f->acc == NULL)
	{
		if (!two_preagg_cell_accs(ctx, &ctx->pb, &ctx->comp_ix, cd, grp, out))
			float_overflow_error();
	}
	else
	{
		if (!f->acc_ok[c])
			float_overflow_error();
		memcpy(out, f->acc + (Size) c * naggs, sizeof(*out) * naggs);
	}
}

static bool
two_bin_hits(const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp, uint8 mask)
{
	const SiftPreaggBins *bins = pb->is_list ? sift_pag_fact_bins(cd, grp) : sift_pag_bins(cd, grp);

	return two_bin_count_sum(bins, mask, two_preagg_cell_fcnt(cd, pb, grp)) > 0;
}

static bool
cell_matches(TwoPreaggCtx *ctx, const TwoFoldGran *f, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
			 uint32 c, const uint32 **rows, uint32 *nmatch, uint32 *first)
{
	if (!f->pass[c])
		return false;
	*nmatch = 1;
	if (f->month_count != NULL)
	{
		*nmatch = f->month_count[c];
		*rows = f->month_rows + (Size) c * f->month_stride;
	}
	else if (f->use_month_cells)
	{
		*rows = ctx->match_rows;
		if (!two_preagg_month_matches(ctx, &f->bind, grp, ctx->match_rows, nmatch))
			return false;
	}
	else if (ctx->range_dim >= 0 && f->nmatch > 0)
	{
		*nmatch = f->nmatch;
		*rows = f->matches;
	}
	if (f->lookup != NULL)
		memcpy(first, f->lookup[c], sizeof(*f->lookup));
	else if (!two_preagg_lookup_rows(ctx, &f->bind, o, grp, first))
		return false;
	two_preagg_lookup_init_mult(ctx, first);
	return true;
}

/* Pushes one output row of cell c for spine row sp (NULL without a spine) into the batch at n; returns the rows in the batch */
typedef uint32 (*TwoPush) (TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp, const TwoFoldGran *f, uint32 c,
						   TupleTableSlot *sp, const void *arg, uint32 n);

/* The distinct values one push of a distinct aggregate writes */
typedef struct TwoDistPush
{
	const int  *aggs;
	int			naggs;
	const SiftKeyDict *dict;
	const int64 *values;
	uint32		nv;
} TwoDistPush;

/* Pushes cell c once for each of its cmatch period rows, each lookup row from first and each spine row that matches */
static uint32
push_matches(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp, const TwoFoldGran *f, uint32 c,
			 const uint32 *rows, uint32 cmatch, const uint32 *first, TwoPush push, const void *arg, uint32 n)
{
	const int64 *pre_rows = NULL;
	uint32		pre_n = 0;
	bool		pre_cached = false;

	if (ctx->sp.hash != NULL && !ctx->sp.spine_depends_expand &&
		two_preagg_probe_spine_cached(ctx, o, grp, &pre_rows, &pre_n))
	{
		if (pre_n == 0)
			return n;
		pre_cached = true;
	}
	for (uint32 p = 0; p < cmatch; p++)
	{
		if (rows != NULL)
		{
			ctx->has_period_row = true;
			ctx->period_row = rows[p];
		}
		do
		{
			if (pre_cached)
			{
				for (uint32 m = 0; m < pre_n; m++)
					n = push(ctx, o, grp, f, c, sift_two_hash_slot_at(ctx->sp.hash, pre_rows[m]), arg, n);
			}
			else if (ctx->sp.hash != NULL)
			{
				const int64 *mrows = NULL;
				uint32		mn = 0;

				if (two_preagg_probe_spine_cached(ctx, o, grp, &mrows, &mn))
				{
					for (uint32 m = 0; m < mn; m++)
						n = push(ctx, o, grp, f, c, sift_two_hash_slot_at(ctx->sp.hash, mrows[m]), arg, n);
				}
				else
				{
					TupleTableSlot *sp;

					two_preagg_probe_spine(ctx, o, grp);
					while ((sp = sift_two_hash_next(ctx->sp.hash)) != NULL)
						n = push(ctx, o, grp, f, c, sp, arg, n);
				}
			}
			else
				n = push(ctx, o, grp, f, c, NULL, arg, n);
		} while (two_preagg_lookup_next(ctx, first));
	}
	return n;
}

/* arg: the cube of the cell */
static uint32
push_cell(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp, const TwoFoldGran *f, uint32 c,
		  TupleTableSlot *sp, const void *arg, uint32 n)
{
	cell_dims(ctx, o, grp, f, c, sp, n);
	copy_cell_acc(ctx, f, arg, grp, c, &ctx->acc[n * ctx->outer_spec->naggs]);
	if (ctx->lookup_mult > 1)
		two_preagg_scale_accs(ctx, &ctx->acc[n * ctx->outer_spec->naggs], ctx->lookup_mult);
	if (++n == SIFT_VEC_LEN)
	{
		emit_cells(ctx, n);
		batch_reset(ctx);
		n = 0;
	}
	return n;
}

static inline const SiftPreaggGroupHdr *
two_match_cell(TwoPreaggCtx *ctx, const TwoFoldGran *f, const SiftF2GranOffer *o,
			   const SiftPreaggCubeDesc *cd, uint32 c, const uint32 **rows, uint32 *cmatch, uint32 *first)
{
	const SiftPreaggGroupHdr *grp = sift_pag_group(cd, f->gran.cells, c);

	*rows = NULL;
	return cell_matches(ctx, f, o, grp, c, rows, cmatch, first) ? grp : NULL;
}

void
two_preagg_fold_cells(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const TwoFoldGran *f)
{
	uint32		n = 0;

	batch_reset(ctx);
	for (uint32 si = 0; si < f->nsel; si++)
	{
		const uint32 c = f->sel[si];
		uint32		cmatch;
		const uint32 *rows;
		uint32		first[SIFT_STAR_MAX_DIMS];
		const SiftPreaggGroupHdr *grp = two_match_cell(ctx, f, o, cd, c, &rows, &cmatch, first);

		if (grp == NULL)
			continue;
		n = push_matches(ctx, o, grp, f, c, rows, cmatch, first, push_cell, cd, n);
	}
	if (n > 0)
		emit_cells(ctx, n);
	if (ctx->use_month_cells || ctx->range_dim >= 0)
		ctx->has_period_row = false;
}

/* arg: the TwoDistPush of the values */
static uint32
push_dist(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp, const TwoFoldGran *f, uint32 c,
		  TupleTableSlot *sp, const void *arg, uint32 n)
{
	const TwoDistPush *dp = arg;
	const SiftKeyDict *dict = dp->dict;
	const int64 *values = dp->values;
	uint32		nv = dp->nv;

	while (nv > 0)
	{
		const uint32 take = Min(nv, SIFT_VEC_LEN - n);

		cell_dims(ctx, o, grp, f, c, sp, n);
		for (int k = 0; take > 1 && k < ctx->outer_spec->nkeys; k++)
		{
			SiftVec *v = ctx->keyvec[k];
			const Size width = sift_gather_width(v->type);
			char *src = (char *) v->data + n * width;

			if (!((v->valid[n >> 6] >> (n & 63)) & 1))
				continue;
			for (uint32 r = n + 1; r < n + take; r++)
			{
				memcpy((char *) v->data + r * width, src, width);
				v->valid[r >> 6] |= UINT64CONST(1) << (r & 63);
			}
		}
		if (ctx->dv.type == SVEC_I64)
			memcpy((int64 *) ctx->dv.data + n, values, take * sizeof(int64));
		else if (ctx->dv.type == SVEC_I32)
			for (uint32 v = 0; v < take; v++)
				((int32 *) ctx->dv.data)[n + v] = (int32) values[v];
		else
			for (uint32 v = 0; v < take; v++)
				sift_agg_preagg_dict_str_vec(&ctx->dv, dict, values[v], n + v);
		values += take;
		nv -= take;
		n += take;
		if (n == SIFT_VEC_LEN)
		{
			emit_dist_batch(ctx, dp->aggs, dp->naggs, n);
			batch_reset(ctx);
			n = 0;
		}
	}
	return n;
}

static uint32
fold_dist_values(TwoPreaggCtx *ctx, const TwoFoldGran *f, const SiftPreaggDistRef *ref,
						   uint32 cell, int d, int bin, uint32 cap, const int64 **values)
{
	const int	slot = f->set_slot[d][bin];
	uint32		n;

	if (slot >= 0 && f->shared_dist[slot] != NULL)
	{
		const TwoSharedDist *sd = f->shared_dist[slot];
		const TwoDistSet *set = &sd->sets[cell];

		*values = sd->values + set->offset;
		n = set->count;
		if (n == UINT32_MAX)
			SIFT_FAIL_CORRUPT("sift: a list of distinct values is longer than its bytes");
	}
	else if (f->sets != NULL)
	{
		const TwoDistSet *set = &f->sets[(Size) cell * f->nsets + slot];

		*values = f->values + set->offset;
		n = set->count;
		if (n == UINT32_MAX)
			SIFT_FAIL_CORRUPT("sift: a list of distinct values is longer than its bytes");
	}
	else
	{
		uint8	   *read = NULL;
		const uint8 *bytes = NULL;

		if (ref->len != 0)
		{
			if (f->dist_bytes != NULL)
				bytes = f->dist_bytes + (ref->off - f->dist_off);
			else
				bytes = read = sift_preagg_gran_dist_read(f->gran.rel, &f->gran, ref);
		}
		n = sift_preagg_dist_values(ref, bytes, ctx->dvals, cap);
		if (read != NULL)
			pfree(read);
		*values = ctx->dvals;
	}
	if (n > cap)
		SIFT_FAIL_CORRUPT("sift: a set of distinct values names more codes than its dictionary holds");
	return n;
}

void
two_preagg_fold_dist(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const TwoFoldGran *f)
{
	const TwoPartBind *pb = &ctx->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;
	const int	naggs = ctx->plan->naggs;
	bool		seen[SIFT_TWO_CELLS_MAX_AGGS] = {0};
	int			grp_aggs[SIFT_TWO_CELLS_MAX_AGGS];
	int			bin_aggs[SIFT_TWO_CELLS_MAX_AGGS];

	for (int j = 0; j < naggs; j++)
	{
		const uint8 mode = pb->dist_mode[j];
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];
		const SiftAggCall *oa = &ctx->outer_spec->agg[j];
		const SiftTwoAggMap *am = &ctx->plan->agg[j];
		const SiftVecType vtype = is_str ? SVEC_STRVIEW : (sift_agg_class(oa->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);
		int			ngrp = 0;
		uint32		cap = 0,
					n = 0;
		int64		zval = 0;

		if (mode == DIST_SRC_NONE || seen[j])
			continue;
		if (mode == DIST_SRC_ZONE_CONST && !sift_agg_preagg_zone_const(&pb->dist_zones[j][o->g], o->gd->nrows, &zval))
			continue;
		ctx->dv.type = vtype;
		for (int k = j; k < naggs; k++)
		{
			const SiftAggCall *ka = &ctx->outer_spec->agg[k];
			const SiftTwoAggMap *kam = &ctx->plan->agg[k];
			const SiftVecType kvtype = pb->dist_str[k] ? SVEC_STRVIEW :
				(sift_agg_class(ka->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);

			if (pb->dist_mode[k] != mode || pb->dist[k] != d || pb->dist_str[k] != is_str || kvtype != vtype)
				continue;
			if (mode != DIST_SRC_LIST && (kam->has_bin != am->has_bin || (am->has_bin && pb->bin_mask[k] != pb->bin_mask[j])))
				continue;
			seen[k] = true;
			if (ngrp < SIFT_TWO_CELLS_MAX_AGGS)
				grp_aggs[ngrp++] = k;
		}
		if (mode != DIST_SRC_LIST)
		{
			batch_reset(ctx);
			for (uint32 si = 0; si < f->nsel; si++)
			{
				const uint32 c = f->sel[si];
				uint32		cmatch;
				const uint32 *rows;
				uint32		first[SIFT_STAR_MAX_DIMS];
				const SiftPreaggGroupHdr *grp = two_match_cell(ctx, f, o, cd, c, &rows, &cmatch, first);
				const int64 value = grp != NULL && mode == DIST_SRC_DIM ? grp->keys[d] : zval;
				const SiftKeyDict *dict = mode == DIST_SRC_DIM && is_str ? &pb->dict[d] : NULL;

				if (grp == NULL)
					continue;
				if ((mode == DIST_SRC_DIM && ((grp->dim_null_mask >> d) & 1)) ||
					(am->has_bin && !two_bin_hits(cd, pb, grp, pb->bin_mask[j])))
					continue;
				n = push_matches(ctx, o, grp, f, c, rows, cmatch, first, push_dist,
								 &(TwoDistPush) {grp_aggs, ngrp, dict, &value, 1}, n);
			}
			if (n > 0)
				emit_dist_batch(ctx, grp_aggs, ngrp, n);
			continue;
		}
		cap = two_preagg_dist_cap(pb, j);
		if (f->sets == NULL)
			sift_agg_preagg_dist_dvals_grow(GetMemoryChunkContext(ctx->acc), &ctx->dvals, &ctx->dvals_cap, cap);
		/* check-complexity: allow nested-rescan: nb <= SIFT_PAG_NBINS + 1 (at most 5 fixed bins) */
		for (int b = 0; b < nb; b++)
		{
			int			nbin = 0;

			/* check-complexity: allow nested-rescan: ngrp <= SIFT_TWO_CELLS_MAX_AGGS (bounded by statement aggregates) */
			for (int i = 0; i < ngrp; i++)
				if ((cd->bin_meas == 0 || ((pb->bin_mask[grp_aggs[i]] >> b) & 1)) && nbin < SIFT_TWO_CELLS_MAX_AGGS)
					bin_aggs[nbin++] = grp_aggs[i];
			if (nbin == 0)
				continue;
			batch_reset(ctx);
			n = 0;
			for (uint32 si = 0; si < f->nsel; si++)
			{
				const uint32 c = f->sel[si];
				uint32		cmatch;
				const uint32 *rows;
				uint32		first[SIFT_STAR_MAX_DIMS];
				const SiftPreaggGroupHdr *grp = two_match_cell(ctx, f, o, cd, c, &rows, &cmatch, first);
				const SiftPreaggDistRef *ref;
				const int64 *values;
				uint32		nv;

				if (grp == NULL)
					continue;
				ref = two_preagg_dist_ref(cd, grp, d, b);
				if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
					continue;
				nv = fold_dist_values(ctx, f, ref, c, d, b, cap, &values);
				if (nv == 0)
					continue;
				n = push_matches(ctx, o, grp, f, c, rows, cmatch, first, push_dist,
								 &(TwoDistPush) {bin_aggs, nbin, is_str ? &pb->ddict[d] : NULL, values, nv}, n);
			}
			if (n > 0)
				emit_dist_batch(ctx, bin_aggs, nbin, n);
		}
	}
	if (ctx->use_month_cells || ctx->range_dim >= 0)
		ctx->has_period_row = false;
}

static bool
two_preagg_try_cube(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;
	const SiftPreaggCubeDesc *cd;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint32		nmatch = 1;
	MemoryContext old, gran_cx;
	SiftPreaggGran gran;
	bool		pruned = false,
				done = false,
				queued = false;

	const bool	allow_partial = ctx->allow_partial_month &&
		!(pb->derived != NULL && pb->derived->lookup_stale);
	int			pm_dim = -1,
				pm_leaf = -1;
	SiftPreaggPredPass ppass;

	ctx->mplan = (SiftPreaggMonthPlan) {.month_dim = -1,.date_leaf = -1};
	ctx->gran_partial = false;
	ctx->gran_no_months = false;
	cd = &pb->pp->cube[pb->cube];
	ppass = sift_agg_preagg_preds_pass_or_partial(o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred, ctx->psets,
												  pb->eb.pred_dim, cd, &pb->pbind, allow_partial, &pm_dim, &pm_leaf);
	if (ppass == SIFT_PPASS_NONE)
		return false;
	if (!sift_agg_preagg_rows_known(&ctx->u->vet, &ctx->u->vis, o))
		return false;
	if ((pb->stored == NULL ||
		 (pb->stored->granularity != SIFT_PREAGG_GRANULE && !sift_preagg_dead_baked(pb->stored, pb->record, o))) &&
		sift_preagg_dead_rows(o, dead) != 0)
		return false;
	if (ppass == SIFT_PPASS_FULL)
	{
		if (!sift_agg_preagg_elem_post_vis_ok(o, ctx->pcx, cd,
											  ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL,
											  ctx->range_leaf, ctx->month_leaf, true, ctx->rpay,
											  ctx->outer_spec->nkeys, &pb->pbind, &pb->eb,
											  &ctx->use_vq_cells, &ctx->use_month_cells,
											  &ctx->has_const_month, &ctx->const_month, &pruned,
											  &ctx->match_rows, &ctx->match_cap, &nmatch))
		{
			if (!allow_partial || ctx->range_dim < 0 || pb->eb.range_month_dim < 0 ||
				!sift_agg_preagg_elem_cal_ok(o, ctx->pcx, ctx->month_leaf, &pb->pbind, &pb->eb,
											 &ctx->has_const_month, &ctx->const_month))
				return false;
			if (!sift_agg_preagg_partial_months(o, ctx->pcx, cd, ctx->u->ps.pred, ctx->u->ps.npred,
												pb->eb.pred_dim, ctx->u->pipe->dim[ctx->range_dim],
												ctx->range_leaf, true, ctx->rpay, ctx->outer_spec->nkeys,
												&pb->pbind, &pb->eb, pb->eb.range_month_dim, ctx->range_leaf,
												&ctx->match_rows, &ctx->match_cap, &ctx->mplan))
			{
				ctx->gran_no_months = true;
				return false;
			}
			ctx->use_vq_cells = false;
			ctx->use_month_cells = true;
			nmatch = 0;
		}
	}
	else
	{
		if (!sift_agg_preagg_elem_cal_ok(o, ctx->pcx, ctx->month_leaf, &pb->pbind, &pb->eb,
										 &ctx->has_const_month, &ctx->const_month))
			return false;
		if (!sift_agg_preagg_partial_months(o, ctx->pcx, cd, ctx->u->ps.pred, ctx->u->ps.npred,
											pb->eb.pred_dim,
											ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL,
											ctx->range_leaf, true, ctx->rpay, ctx->outer_spec->nkeys,
											&pb->pbind, &pb->eb, pm_dim, pm_leaf,
											&ctx->match_rows, &ctx->match_cap, &ctx->mplan))
		{
			ctx->gran_no_months = true;
			return false;
		}
		ctx->use_vq_cells = false;
		ctx->use_month_cells = ctx->range_dim >= 0;
		nmatch = ctx->range_dim >= 0 ? 0 : 1;
	}
	if (pruned)
	{
		two_preagg_pair_note_gran(ctx, o);
		ctx->u->stats->grans_preagg += o->gd == NULL ? o->desc->ngranules : 1;
		return true;
	}
	{
		const bool	sync = two_preagg_batch_is_sync(ctx);
		Relation	read_rel = two_preagg_read_rel(pb, o);
		const uint64 read_gen = pb->record != NULL ? pb->record->link.derived_gen : o->desc->part_gen;
		const uint32 read_slot = sift_preagg_stored_slot(pb->record, o->g);
		const bool	subtract = (pb->stored != NULL && pb->stored->live && pb->stored->granularity == SIFT_PREAGG_GRANULE &&
								(o->dead != NULL || o->pend_hit || o->patch != NULL ||
								 (pb->record != NULL && (pb->record->link.src_ndead > 0 || (pb->record->link.flags & SIFT_DERIVED_BATCH_CD))))) ||
			(pb->stored == NULL && o->patch != NULL);
		SiftPreaggReadSpec spec;
		uint64		spec_key = 0;
		const SiftPreaggReadSpec *star = subtract || pb->pp->wire_layout != SIFT_PAG_WIRE_SOA
			? NULL : two_preagg_star_read_spec(ctx, o, cd, &spec, &spec_key);

		if (sync)
		{
			MemoryContextReset(ctx->gran_scratch_cx);
			gran_cx = ctx->gran_scratch_cx;
		}
		else
			gran_cx = sift_mem_allocset_create(ctx->gcx, "sift agg two preagg granule");
		old = MemoryContextSwitchTo(gran_cx);
		if (ctx->shared != NULL)
			two_preagg_shared_read_gran(ctx->shared, read_rel, read_gen, pb->pp, pb->cube, read_slot, star, spec_key, &gran);
		else if (star != NULL)
		{
			sift_preagg_gran_read_projected(read_rel, pb->pp, pb->cube, read_slot, star, &gran);
			gran.read_key = spec_key;
		}
		else
			sift_preagg_gran_read_view(read_rel, pb->pp, pb->cube, read_slot, &gran);
		if (gran.pruned_all)
		{
			gran.ncells = 0;
			done = true;
		}
		else if (gran.ncells > 0 && subtract)
		{
			SiftPreaggReads reads = {.meas = ~UINT32_C(0),.minmax = ~UINT32_C(0),.float_sum = ~UINT32_C(0),
				.dist = pb->has_dist ? ~UINT32_C(0) : 0,.per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0};

			if (!sift_preagg_elem_live_subtract(pb->stored, pb->record, o, cd, pb->dict, &reads, &gran))
				gran.ncells = 0;
		}
		if (gran.ncells > 0)
		{
			const bool	has_month = ctx->ext != NULL ? ctx->ext->has_month : (ctx->plan->month_key_idx >= 0);

			if (two_preagg_entity_gran_ok(ctx, o) &&
				sift_agg_preagg_elem_verify_cells(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, pb->dict, &gran,
												  &pb->pbind, &pb->eb, ctx->psets, pb->key_dim, pb->is_list,
												  ctx->use_vq_cells, has_month && !ctx->has_const_month))
			{
				TwoSharedSel *ssel = ctx->shared != NULL
					? two_preagg_shared_sel_get(ctx, o, cd, &gran, read_rel, read_gen, read_slot) : NULL;
				bool	   *pass;
				uint32	   *sel;
				uint32		nsel = 0;

				if (ssel != NULL)
				{
					pass = ssel->pass;
					sel = ssel->sel;
					nsel = ssel->nsel;
				}
				else
				{
					if (sync)
						two_preagg_batch_sel_scratch(ctx, gran.ncells, &pass, &sel);
					else
					{
						pass = palloc_array(bool, gran.ncells);
						sel = palloc_array(uint32, gran.ncells);
					}
					for (uint32 c = 0; c < gran.ncells; c++)
					{
						const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran.cells, c);
						const bool	ok = grp->row_count != 0 && two_preagg_cell_passes(ctx, o, cd, grp);

						pass[c] = ok;
						if (ok)
							sel[nsel++] = c;
					}
				}
				if ((!pb->has_dist || dist_gran_ok(ctx, o, cd, &gran, sel, nsel)) &&
					two_preagg_verify_ext_gran(ctx, o, cd, &gran, nmatch, sel, nsel) &&
					two_preagg_verify_jexpr_gran(ctx, o) &&
					two_preagg_verify_month_unit(ctx, cd, &gran, nmatch, sel, nsel))
				{
					queued = two_preagg_batch_add(ctx, o, &gran, nmatch, pass, sel, nsel, ssel);
					done = true;
				}
			}
		}
		MemoryContextSwitchTo(old);
		if (done)
		{
			ctx->gran_partial = ctx->mplan.partial && ctx->mplan.any_boundary;
			two_preagg_pair_note_gran(ctx, o);
			sift_preagg_note_elem_hit(pb->stored, o, pb->cube, ctx->u->stats);
		}
		if (!sync && !queued)
			MemoryContextDelete(gran_cx);
	}
	return done;
}

static uint64
two_preagg_cube_att_bloom(const SiftPreaggCubeDesc *cd, const SiftF2Store *store, Bitmapset **inputs_out)
{
	uint64		bloom = 0;
	Bitmapset  *inputs = NULL;

	if (cd == NULL || store == NULL)
		return 0;
	for (int d = 0; d < cd->ndims; d++)
	{
		uint16		leaf = cd->dim_leaf[d];
		int16		att = leaf < store->ncols ? sift_f2_delta_attnum(store, leaf) : 0;

		if (att > 0)
		{
			bloom |= sift_cd_att_bit(att);
			inputs = bms_add_member(inputs, leaf);
		}
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		uint16		leaf = cd->meas_leaf[m];
		int16		att = leaf < store->ncols ? sift_f2_delta_attnum(store, leaf) : 0;

		if (att > 0)
		{
			bloom |= sift_cd_att_bit(att);
			inputs = bms_add_member(inputs, leaf);
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		uint16		leaf = cd->dist_leaf[d];
		int16		att = leaf < store->ncols ? sift_f2_delta_attnum(store, leaf) : 0;

		if (att > 0)
		{
			bloom |= sift_cd_att_bit(att);
			inputs = bms_add_member(inputs, leaf);
		}
	}
	if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && cd->enum_leaf < store->ncols)
	{
		int16		att = sift_f2_delta_attnum(store, cd->enum_leaf);

		if (att > 0)
		{
			bloom |= sift_cd_att_bit(att);
			inputs = bms_add_member(inputs, cd->enum_leaf);
		}
	}
	if (inputs_out != NULL)
		*inputs_out = inputs;
	return bloom;
}

static bool
two_preagg_try_bound(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;

	if (o->patch != NULL && pb->stored == NULL && ctx->derived_cubes == NULL)
	{
		const SiftF2Store *store = o->rel != NULL ? sift_f2_store_open(o->rel) : NULL;
		const SiftPreaggCubeDesc *cd = pb->pp != NULL ? &pb->pp->cube[pb->cube] : NULL;
		Bitmapset  *inputs = NULL;
		uint64		bloom = two_preagg_cube_att_bloom(cd, store, &inputs);
		bool		ok = sift_preagg_cd_only_group_replace(o->patch, bloom, inputs, store);

		bms_free(inputs);
		if (!ok)
			return false;
	}
	if (!ctx->derived_cubes)
		return pb->usable && (pb->stored != NULL || (o->gd != NULL && (o->gd->flags & SIFT_GDESC_HAS_PREAGG))) && two_preagg_try_cube(ctx, o);
	if (ctx->derived_cubes->derived != NULL && !two_preagg_derived_gran_ok(ctx->derived_cubes, o))
		return false;
	for (TwoPartBind *cand = ctx->derived_cubes; cand != NULL; cand = cand->next)
	{
		bool		ok;

		*pb = *cand;
		ok = two_preagg_try_cube(ctx, o);
		*cand = *pb;
		if (ok)
			return true;
	}
	return false;
}

bool
two_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoPreaggCtx *ctx = arg;

	if (!sift_agg_group_takes_cells(ctx->outer_group) || !two_preagg_pair_gran_ok(ctx, o))
		return false;
	if (ctx->stored == NIL && !(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) && sift_part_section(o->part, SEC_DERIVED_LIST) == NULL)
	{
		if (o->desc->level > 0 || (o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg))
			ctx->permanent_no_cube = true;
		return false;
	}
	bool		ok = (!ctx->bound || ctx->part_gen != o->desc->part_gen || ctx->stored != NIL || o->gd == NULL)
		? two_preagg_bind_or_try_granule(ctx, o, two_preagg_try_bound)
		: two_preagg_try_bound(ctx, o);
	if (!ok && o->gd != NULL && two_preagg_can_bail(ctx, false, false))
		ctx->progress.gran_bailed = true;
	return ok;
}
