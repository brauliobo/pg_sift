/*
 * col/f2/agg/scope/bin_band.c - emit GROUP BY CASE score-band histogram rows from stored bin_n[5].
 */
/* check-memory: allow-allocs bounded by SCOPE_MAX_BIN_BANDS (6) */
#include "postgres.h"

#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/scope/topn_ext.h"

bool
sift_f2_scope_fill_common_col(const ScopeSpec *sp, ScopeTimeGrain grain, Datum key, int32 month,
							  Datum member_key_datum, int ci, Datum *v)
{
	if (ci == SCOPE_COL_KEY)
		*v = sp->by_member ? member_key_datum : key;
	else if (ci == SCOPE_COL_MEMBER)
		*v = key;
	else if (ci == SCOPE_COL_MONTH)
		*v = sift_f2_scope_bucket_datum(sp, grain, month);
	else
		return false;
	return true;
}

bool
sift_f2_scope_bin_band_emit_leaf(const ScopeSpec *sp, ScopeTimeGrain grain, Datum key, int32 month,
								 const SiftScopeLeafAgg *l, int map_slot_rep, const Datum *kr_vals,
								 const bool *kr_nulls, Datum member_key_datum, SiftScopeEmitRow emit, void *arg)
{
	bool		emitted = false;

	for (int b = 0; b < sp->nbin_bands; b++)
	{
		const uint8 bm = map_slot_rep >= 0 ? (sp->bin_band_masks[b] & 31) : sp->bin_band_masks[b];
		uint64		band_rows = (bm & 32) ? l->nnull : 0;
		Datum	   *v;
		bool	   *n;

		for (int k = 0; k < 5; k++)
			if ((bm >> k) & 1)
				band_rows += l->bin_n[k];
		if (band_rows == 0)
			continue;
		v = palloc0(Max(sp->ncols, 1) * sizeof(Datum));
		n = palloc0(Max(sp->ncols, 1) * sizeof(bool));
		for (int i = 0; i < sp->ncols; i++)
		{
			const int	ci = sp->col[i];
			const int	mkidx = map_slot_rep >= 0 ? scope_col_idx(ci, SCOPE_COL_MAP_KEY) : -1;
			const int	kridx = scope_col_idx(ci, SCOPE_COL_KEY_REL_GROUP);

			if (scope_col_idx(ci, SCOPE_COL_BIN_BAND) == 0)
			{
				const Const *bv = list_nth_node(Const, sp->bin_band_vals, b);

				n[i] = bv->constisnull;
				v[i] = bv->constvalue;
			}
			else if (mkidx >= 0)
			{
				const Const *mc = list_nth_node(Const, list_nth(sp->map_slot_vals, map_slot_rep), mkidx);

				n[i] = mc->constisnull;
				v[i] = mc->constvalue;
			}
			else if (scope_col_idx(ci, SCOPE_COL_PERIOD) >= 0)
				n[i] = false;
			else if (kridx >= 0 && kr_vals != NULL)
			{
				n[i] = kr_nulls[kridx];
				v[i] = kr_vals[kridx];
			}
			else if (sift_f2_scope_fill_common_col(sp, grain, key, month, member_key_datum, ci, &v[i]))
				;
			else if (ci >= 0)
			{
				const SiftAggCall *a = &sp->agg[ci];
				uint8		em = bm;
				uint64		cnt = 0;

				if (a->fclause > 0)
					em &= (uint8) (a->fclause - 1);
				else if (map_slot_rep < 0 && a->kind == SAGG_COUNT)
					em &= 31;
				if (em & 32)
					cnt += l->nnull;
				for (int k = 0; k < 5; k++)
					if ((em >> k) & 1)
						cnt += l->bin_n[k];
				v[i] = Int64GetDatum((int64) cnt);
			}
		}
		emit(arg, v, n);
		emitted = true;
	}
	return emitted;
}

void
sift_f2_scope_bin_band_emit(const ScopeSpec *sp, ScopeTimeGrain grain, Datum key, int32 month,
							const SiftScopeCubeAcc *c, const Datum *kr_vals, const bool *kr_nulls,
							Datum member_key_datum, SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const SiftScopeLeafAgg *l;

	if (c->row_count == 0)
		return;
	if ((uint32) sp->bin_band_meas >= c->shape.nmeas)
	{
		*inexact = true;
		return;
	}
	l = &c->leaf[sp->bin_band_meas];
	if ((l->zflags & SIFT_SLA_SKIP) != 0 ||
		(!(l->zflags & SIFT_SLA_BINS) && l->nnull < c->row_count))
	{
		*inexact = true;
		return;
	}
	(void) sift_f2_scope_bin_band_emit_leaf(sp, grain, key, month, l, -1, kr_vals, kr_nulls, member_key_datum, emit, arg);
}
