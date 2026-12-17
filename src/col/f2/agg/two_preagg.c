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
#include "col/f2/preagg/delta.h"
#include "col/f2/pred/pred.h"
#include "core/steps.h"

static bool
dist_gran_ok(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	return sift_agg_preagg_dist3_gran_ok(o, ctx->pcx, cd, gran, ctx->plan->naggs, ctx->pb.dist_mode, ctx->pb.dist,
										 ctx->pb.dist_str, ctx->pb.bin_mask, &ctx->pb.pbind,
										 ctx->pb.dist_zones, ctx->pb.dist_zones_done);
}

static bool
elem_where_passes(TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp)
{
	SiftVec		ev1[SIFT_AGG_XELEM_COLS] = {0};
	SiftStrView buf1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		valid1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		keep[SIFT_VEC_WORDS] = {0};

	for (uint64 m = ctx->eev_cols; m != 0; m &= m - 1)
	{
		const int	c = pg_rightmost_one_pos64(m);
		const int	d = ctx->pb.cdim[c];

		ev1[c] = (SiftVec) {.data = &buf1[c],.valid = &valid1[c],.len = 1,.dense = true,.type = ctx->ev[c].type};
		if (!((grp->dim_null_mask >> d) & 1))
		{
			sift_agg_preagg_dict_str_vec(&ev1[c], &ctx->pb.dict[d], grp->keys[d], 0);
			valid1[c] = 1;
		}
	}
	sift_agg_elem_eval(ctx->eev, ev1, 0, 1, NULL, keep);
	return (keep[0] & 1) != 0;
}

bool
two_preagg_cell_passes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	SIFT_PREAGG_RSTAT(cell_pass_evals);
	if (!sift_agg_preagg_elem_cell_passes(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, ctx->pb.dict, grp,
										  &ctx->pb.pbind, &ctx->pb.eb, ctx->psets, ctx->pb.key_dim,
										  ctx->pb.is_list, ctx->use_vq_cells))
		return false;
	if (ctx->ext != NULL)
		for (uint64 m = ctx->ext->mapped_notnull_elem_mask; m != 0; m &= m - 1)
		{
			const int	c = pg_rightmost_one_pos64(m);
			const int	d = ctx->pb.cdim[c];

			if (d < 0 || ((grp->dim_null_mask >> d) & 1))
				return false;
		}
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

	cd = &pb->pp->cube[pb->cube];
	if (!sift_agg_preagg_preds_pass_dims(o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred, ctx->psets, pb->eb.pred_dim, cd, &pb->pbind))
		return false;
	if (!sift_agg_preagg_rows_known(&ctx->u->vet, &ctx->u->vis, o))
		return false;
	if ((pb->stored == NULL || pb->stored->granularity != SIFT_PREAGG_GRANULE) &&
		sift_preagg_dead_rows(o, dead) != 0)
		return false;
	if (!sift_agg_preagg_elem_post_vis_ok(o, ctx->pcx, cd,
										  ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL,
										  ctx->range_leaf, ctx->month_leaf, true, ctx->rpay,
										  ctx->outer_spec->nkeys, &pb->pbind, &pb->eb,
										  &ctx->use_vq_cells, &ctx->use_month_cells,
										  &ctx->has_const_month, &ctx->const_month, &pruned,
										  &ctx->match_rows, &ctx->match_cap, &nmatch))
		return false;
	if (pruned)
	{
		two_preagg_pair_note_gran(ctx, o);
		ctx->u->stats->grans_preagg += o->gd == NULL ? o->desc->ngranules : 1;
		return true;
	}
	{
		const bool	sync = two_preagg_batch_is_sync(ctx);
		Relation	read_rel = pb->derived != NULL ? pb->derived->source : pb->stored != NULL ? pb->stored->index : o->rel;
		const uint64 read_gen = pb->record != NULL ? pb->record->link.derived_gen : o->desc->part_gen;
		const uint32 read_slot = sift_preagg_stored_slot(pb->record, o->g);

		if (sync)
		{
			MemoryContextReset(ctx->gran_scratch_cx);
			gran_cx = ctx->gran_scratch_cx;
		}
		else
			gran_cx = sift_mem_allocset_create(ctx->gcx, "sift agg two preagg granule");
		old = MemoryContextSwitchTo(gran_cx);
		if (ctx->shared != NULL)
			two_preagg_shared_read_gran(ctx->shared, read_rel, read_gen, pb->pp, pb->cube, read_slot, &gran);
		else
			sift_preagg_gran_read_view(read_rel, pb->pp, pb->cube, read_slot, &gran);
		if (gran.ncells > 0 && pb->stored != NULL && pb->stored->live &&
			pb->stored->granularity == SIFT_PREAGG_GRANULE &&
			(o->dead != NULL || o->pend_hit || o->patch != NULL ||
			 (pb->record != NULL && (pb->record->link.src_ndead > 0 || (pb->record->link.flags & SIFT_DERIVED_BATCH_CD)))))
		{
			SiftPreaggReads reads = {.meas = ~UINT32_C(0),.minmax = ~UINT32_C(0),.float_sum = ~UINT32_C(0),
				.dist = pb->has_dist ? ~UINT32_C(0) : 0,.per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0};

			if (!sift_preagg_elem_live_subtract(pb->stored, pb->record, o, cd, pb->dict, &reads, &gran))
				gran.ncells = 0;
		}
		if (!sift_agg_force && gran.ncells >= 64)
		{
			uint64		total_elems = 0;

			for (uint32 c = 0; c < gran.ncells; c++)
				total_elems += sift_pag_group(cd, gran.cells, c)->row_count;
			if (!sift_preagg_elem_cube_beats_raw(cd, gran.ncells, total_elems,
												 o->gd != NULL ? o->gd->nrows : o->desc->nrows,
												 pb->has_dist, true))
				gran.ncells = 0;
		}
		if (gran.ncells > 0)
		{
			const bool	has_month = ctx->ext != NULL ? ctx->ext->has_month : (ctx->plan->month_key_idx >= 0);

			if ((!pb->has_dist || dist_gran_ok(ctx, o, cd, &gran)) &&
				two_preagg_entity_gran_ok(ctx, o) &&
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
				if (two_preagg_verify_ext_gran(ctx, o, cd, &gran, nmatch, sel, nsel) &&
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
			two_preagg_pair_note_gran(ctx, o);
			sift_preagg_note_elem_hit(pb->stored, o, pb->cube, ctx->u->stats);
		}
		if (!sync && !queued)
			MemoryContextDelete(gran_cx);
	}
	return done;
}

static bool
two_preagg_try_bound(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;

	if (o->patch != NULL && pb->stored == NULL)
		return false;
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
	if (!ok && o->gd != NULL && ctx->ext != NULL && ctx->ext->bail_no_cube &&
		ctx->u->stats->grans_preagg == ctx->pull_grans0 &&
		(ctx->permanent_no_cube || ctx->gran_data_rejected ||
		 (ctx->ext->pair_ok_grans != NULL && !two_preagg_has_viable_stored(ctx))))
		ctx->gran_bailed = true;
	return ok;
}

bool
two_preagg_ctx_init(TwoPreaggCtx *ctx, UnRun *u, const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
					const SiftTwoCellsPlan *plan, const SiftTwoExtPlan *ext, const SiftAggSpec *inner_spec,
					SiftAggGroup *inner_group, Relation heap, Relation index, ScanKey keys, int nkeys,
					Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats,
					struct SiftAggStarRun *star, List *shared_stored, TwoSharedScan *shared)
{
	*ctx = (TwoPreaggCtx) {0};
	if (inner_spec->ext->elem.group_leaf < 0 || !sift_agg_preagg_fn_ok(inner_spec->ext->elem.fn) || !sift_agg_group_takes_cells(outer_group))
		return false;
	for (int i = 0; i < outer_spec->nkeys; i++)
		if (plan->key_ecol[i] < 0 && i != plan->month_key_idx && sift_agg_key_generic(outer_spec, &outer_spec->key[i]) &&
			(ext == NULL || (ext->keys[i].kind != STWO_KEY_JEXPR && ext->keys[i].kind != STWO_KEY_DERIVE &&
							 ext->keys[i].kind != STWO_KEY_DIM && ext->keys[i].kind != STWO_KEY_SPINE &&
							 ext->keys[i].kind != STWO_KEY_CONST)))
			return false;
	sift_f2_unnest_open(u, inner_spec, inner_group, heap, index, keys, nkeys, snap, stats, star);
	if (u->where_empty || (inner_spec->ext->where != NIL && !u->where_preds) || !two_preagg_joins_ok(u, plan, ext))
	{
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx->u = u;
	ctx->outer_spec = outer_spec;
	ctx->outer_group = outer_group;
	ctx->plan = plan;
	ctx->ext = ext;
	ctx->inner_spec = inner_spec;
	ctx->shared = shared;
	if (!two_preagg_spine_init(ctx))
	{
		two_preagg_spine_close(ctx);
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx->range_dim = -1;
	ctx->range_leaf = -1;
	ctx->month_leaf = two_preagg_find_month_leaf(u, ext);
	if (ext != NULL && ext->has_month && (ext->month_shifted || ext->month_unit != SIFT_MUNIT_MONTH))
	{
		ctx->cal_stride = sift_agg_month_unit_stride(ext->month_unit);
		ctx->cal_typid = DATEOID;
		ctx->cal_date_source = true;
	}
	else
		for (int i = 0; i < inner_spec->nkeys; i++)
		{
			const SiftAggBin *bin = sift_agg_key_bin(inner_spec, i);

			if (bin != NULL)
			{
				ctx->cal_stride = bin->stride_us;
				ctx->cal_typid = inner_spec->key[i].typid;
				ctx->cal_date_source = bin->date_source;
				break;
			}
		}
	for (int d = 0; d < u->x->ndims; d++)
		if (u->x->dim[d].mode == SAGG_J_RANGE_SMALL)
		{
			ctx->range_dim = d;
			ctx->range_leaf = u->cols[u->pipe->fslot[d][0]].leaf;
			break;
		}
	if (u->ps.npred > 0)
		ctx->psets = sift_f2_pred_sets_new(CurrentMemoryContext, u->ps.npred);
	for (int c = 0; c < u->nel; c++)
		ctx->ev[c] = (SiftVec) {
			.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
			.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
			.dense = true,
			.type = u->st[0].etype[c]
		};
	for (int i = 0; i < outer_spec->nkeys; i++)
	{
		const int	c = plan->key_ecol[i];
		const uint8 kind = ext != NULL ? ext->keys[i].kind : STWO_KEY_NONE;

		ctx->rpay[i] = -1;
		if (ext != NULL && kind != STWO_KEY_NONE && kind != STWO_KEY_ELEM && kind != STWO_KEY_RDIM_PAY)
			two_preagg_alloc_key_vec(ctx, i, outer_spec->key[i].typid);
		else if (i == plan->month_key_idx)
			two_preagg_alloc_key_vec(ctx, i, outer_spec->key[i].typid);
		else if (c < 0)
		{
			const int	pay = -1 - c;
			const SiftStarDim *dim = u->pipe->dim[ctx->range_dim];
			const SiftVecType vt = sift_agg_preagg_star_vec_type(dim, pay);

			ctx->rpay[i] = pay;
			ctx->rvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
			ctx->rvec[i] = (SiftVec) {
				.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
				.valid = ctx->rvalid[i],
				.dense = true,
				.type = vt
			};
			ctx->keyvec[i] = &ctx->rvec[i];
		}
		else if (sift_agg_class(outer_spec->key[i].typid) == SAGG_C_I32 && ctx->ev[c].type == SVEC_I64)
			two_preagg_alloc_key_vec(ctx, i, outer_spec->key[i].typid);
		else
			ctx->keyvec[i] = &ctx->ev[c];
	}
	two_preagg_const_keys(ctx);
	ctx->dv = (SiftVec) {
		.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,
		.dense = true
	};
	ctx->argvec = palloc0(Max(sift_agg_spec_nvec(outer_spec), 1) * sizeof(SiftVec *));
	ctx->acc = palloc(SIFT_VEC_LEN * outer_spec->naggs * sizeof(AggAcc));
	ctx->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg part");
	ctx->part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg base");
	ctx->payload_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg payload");
	ctx->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg batch");
	ctx->gran_scratch_cx = sift_mem_allocset_create(ctx->gcx, "sift agg two preagg granule");
	u->ps.router = router;
	sift_mem_init(&ctx->validation_mem, "sift lookup validation", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
	if (shared_stored != NIL)
	{
		SIFT_LINEAR_WALK(w, list_length(shared_stored));
		foreach_ptr(SiftPreaggStored, s, shared_stored)
		{
			SIFT_WALK_STEP(w);
			if (list_member_oid(ctx->inner_spec->derived_list_veto, RelationGetRelid(s->index)))
				continue;
			ctx->stored = lappend(ctx->stored, s);
			ctx->stored_granules |= s->granularity == SIFT_PREAGG_GRANULE;
			SIFT_PREAGG_RSTAT(stored_reuses);
		}
		two_preagg_sort_stored(ctx);
		ctx->stored_shared = true;
	}
	else
		two_preagg_open_stored(ctx);
	two_preagg_batch_init(ctx);
	u->ps.gran_sink = two_preagg_try_granule;
	u->ps.gran_flush = two_preagg_batch_flush;
	u->ps.gran_arg = ctx;
	return true;
}

void
two_preagg_ctx_finish(TwoPreaggCtx *ctx)
{
	two_preagg_close_stored(ctx);
	sift_mem_end(&ctx->validation_mem);
	MemoryContextDelete(ctx->payload_cx);
	MemoryContextDelete(ctx->part_cx);
	MemoryContextDelete(ctx->pcx);
	MemoryContextDelete(ctx->gcx);
	two_preagg_spine_close(ctx);
	ctx->u->star = NULL;
	sift_f2_unnest_close(ctx->u);
}
