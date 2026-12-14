/*
 * agg/group/gid_fold.c - vectorized per-group accumulation over SiftSaltedHT and SiftCompact
 * batches using the SIMD sift_aggk->*_gid_* kernels (agg/group/compact.h).
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "port/pg_bitutils.h"

#include "agg/gen/gen.h"
#include "agg/group/cmp.h"
#include "agg/group/compact.h"
#include "agg/kern/int.h"
#include "agg/kern/kern.h"

/* Map touched slots[0..n-1] to dense batch group IDs 0..ng-1, populate gid_by_row[sel[k]] = bgid, and accumulate per-group row counts in all_cnt */
static uint32
gid_map_ptrs(void *const *ptrs, const uint16 *sel, uint16 n, uint32 *gid_by_row, void **uniq, int64 *all_cnt)
{
	void	   *ht_ptr[2 * SIFT_VEC_LEN];
	uint16		ht_id[2 * SIFT_VEC_LEN];
	const int	bits = Max(5, pg_ceil_log2_32(2 * (uint32) n));
	const uint32 mask = (1U << bits) - 1;
	uint32		ng = 0;

	memset(ht_ptr, 0, (mask + 1) * sizeof(void *));
	for (uint16 k = 0; k < n; k++)
	{
		void	   *p = ptrs[k];
		uint32		h = (uint32) ((((uintptr_t) p >> 4) * UINT64CONST(0x9e3779b97f4a7c15)) >> (64 - bits));

		while (ht_ptr[h] != NULL && ht_ptr[h] != p)
			h = (h + 1) & mask;
		if (ht_ptr[h] == NULL)
		{
			ht_ptr[h] = p;
			ht_id[h] = (uint16) ng;
			all_cnt[ng] = 0;
			uniq[ng++] = p;
		}
		{
			const uint32 bg = ht_id[h];

			gid_by_row[sel[k]] = bg;
			all_cnt[bg]++;
		}
	}
	return ng;
}

/* The least (is_min) or greatest float8 row of each batch group, in mn or mx */
static const double *
gid_best_f64(double *mn, double *mx, bool is_min, const SiftVec *v, const uint32 *gid_by_row, const uint16 *sel, uint16 nv, uint32 ng)
{
	for (uint32 bg = 0; bg < ng; bg++)
	{
		mn[bg] = INFINITY;
		mx[bg] = -INFINITY;
	}
	sift_aggk->minmax_gid_f64(mn, mx, gid_by_row, v->data, sel, nv);
	return is_min ? mn : mx;
}

/* The same for int64 rows */
static const int64 *
gid_best_i64(int64 *mn, int64 *mx, bool is_min, const SiftVec *v, const uint32 *gid_by_row, const uint16 *sel, uint16 nv, uint32 ng)
{
	for (uint32 bg = 0; bg < ng; bg++)
	{
		mn[bg] = INT64_MAX;
		mx[bg] = INT64_MIN;
	}
	sift_aggk->minmax_gid_i64(mn, mx, gid_by_row, v->data, sel, nv);
	return is_min ? mn : mx;
}

/* The sums of the int32 or int64 rows of each batch group, widened to 128 bits */
static void
gid_sum_i128(SiftI128 *sum, const SiftVec *v, const uint32 *gid_by_row, const uint16 *sel, uint16 nv, uint32 ng)
{
	if (v->type == SVEC_I32)
	{
		int64		sum64[SIFT_VEC_LEN];

		memset(sum64, 0, ng * sizeof(int64));
		sift_aggk->sum_gid_i32(sum64, gid_by_row, v->data, sel, nv);
		for (uint32 bg = 0; bg < ng; bg++)
			sum[bg] = sift_i128_of_i64(sum64[bg]);
		return;
	}
	memset(sum, 0, ng * sizeof(SiftI128));
	sift_aggk->sum_gid_i64_to_i128(sum, gid_by_row, v->data, sel, nv);
}

void
group_compact_gid_fold(SiftCompact *c, SiftAggGroup *g, uint64 *const *cslots, uint16 n, SiftVec *const *argvec)
{
	uint32		gid_by_row[SIFT_VEC_LEN];
	void	   *uniq[SIFT_VEC_LEN];
	int64		all_cnt[SIFT_VEC_LEN];
	int64		cnt[SIFT_VEC_LEN];
	uint16		sel_v[SIFT_VEC_LEN];
	const uint64 *cached_valid = NULL;
	uint16		cached_nv = 0;
	const SiftVec *mm_vec = NULL;
	double		fmn[SIFT_VEC_LEN],
				fmx[SIFT_VEC_LEN];
	int64		imn[SIFT_VEC_LEN],
				imx[SIFT_VEC_LEN];
	const uint32 ng = gid_map_ptrs((void *const *) cslots, g->sel, n, gid_by_row, uniq, all_cnt);

	for (int j = 0; j < g->spec->naggs; j++)
	{
		const SiftAggCall *a = &g->spec->agg[j];
		const SiftVec *v = argvec[j];
		const int	wo = c->word[j];
		const uint16 *sel_use;
		const int64 *cnt_use;
		uint16		nv;

		if (wo < 0)
			continue;
		if (v->type == SVEC_F64 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
		{
			for (uint16 k = 0; k < n; k++)
				fold_row(g, a, (AggAcc *) (cslots[k] + wo), v, NULL, g->sel[k]);
			continue;
		}
		if (v->all_valid)
		{
			sel_use = g->sel;
			cnt_use = all_cnt;
			nv = n;
		}
		else
		{
			if (v->valid != cached_valid)
			{
				cached_nv = 0;
				for (uint16 k = 0; k < n; k++)
					if (is_valid(v, g->sel[k]))
						sel_v[cached_nv++] = g->sel[k];
				if (cached_nv > 0)
				{
					memset(cnt, 0, ng * sizeof(int64));
					sift_aggk->count_gid(cnt, gid_by_row, sel_v, cached_nv);
				}
				cached_valid = v->valid;
			}
			sel_use = sel_v;
			cnt_use = cnt;
			nv = cached_nv;
		}
		if (nv == 0)
			continue;
		if (a->kind == SAGG_COUNT)
		{
			for (uint32 bg = 0; bg < ng; bg++)
				((uint64 *) uniq[bg])[wo] += (uint64) cnt_use[bg];
		}
		else if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			if (a->arg.typid == INT8OID)
			{
				SiftI128	sum128[SIFT_VEC_LEN];

				gid_sum_i128(sum128, v, gid_by_row, sel_use, nv, ng);
				for (uint32 bg = 0; bg < ng; bg++)
					if (cnt_use[bg] > 0)
					{
						uint64	   *st = (uint64 *) uniq[bg] + wo;
						SiftI128	acc = {st[1], (int64) st[2]};

						sift_i128_add(&acc, sum128[bg]);
						st[0] += (uint64) cnt_use[bg];
						st[1] = acc.lo;
						st[2] = (uint64) acc.hi;
					}
			}
			else
			{
				int64		sum64[SIFT_VEC_LEN];

				memset(sum64, 0, ng * sizeof(int64));
				if (v->type == SVEC_I32)
					sift_aggk->sum_gid_i32(sum64, gid_by_row, v->data, sel_use, nv);
				else
					sift_aggk->sum_gid_i64(sum64, gid_by_row, v->data, sel_use, nv);
				for (uint32 bg = 0; bg < ng; bg++)
					if (cnt_use[bg] > 0)
					{
						uint64	   *st = (uint64 *) uniq[bg] + wo;

						st[0] += (uint64) cnt_use[bg];
						st[1] += (uint64) sum64[bg];
					}
			}
		}
		else if ((a->kind == SAGG_MIN || a->kind == SAGG_MAX) && v->type == SVEC_F64)
		{
			const bool	is_min = a->kind == SAGG_MIN;
			const double *best;

			if (mm_vec != v)
			{
				gid_best_f64(fmn, fmx, is_min, v, gid_by_row, sel_use, nv, ng);
				mm_vec = v;
			}
			best = is_min ? fmn : fmx;
			for (uint32 bg = 0; bg < ng; bg++)
				if (cnt_use[bg] > 0)
				{
					uint64	   *st = (uint64 *) uniq[bg] + wo;
					const double cand = best[bg];
					double		cur;

					memcpy(&cur, &st[1], sizeof(cur));
					if (st[0] == 0 || sift_f8_takes(cand, cur, is_min))
						memcpy(&st[1], &cand, sizeof(cand));
					st[0] += (uint64) cnt_use[bg];
				}
		}
		else if ((a->kind == SAGG_MIN || a->kind == SAGG_MAX) && v->type == SVEC_I64)
		{
			const bool	is_min = a->kind == SAGG_MIN;
			const int64 *best;

			if (mm_vec != v)
			{
				gid_best_i64(imn, imx, is_min, v, gid_by_row, sel_use, nv, ng);
				mm_vec = v;
			}
			best = is_min ? imn : imx;
			for (uint32 bg = 0; bg < ng; bg++)
				if (cnt_use[bg] > 0)
				{
					uint64	   *st = (uint64 *) uniq[bg] + wo;
					const int64 cand = best[bg];

					if (st[0] == 0 || (is_min ? cand < (int64) st[1] : cand > (int64) st[1]))
						st[1] = (uint64) cand;
					st[0] += (uint64) cnt_use[bg];
				}
		}
		else
		{
			for (uint16 k = 0; k < nv; k++)
			{
				const uint16 r = sel_use[k];
				uint64	   *st = (uint64 *) uniq[gid_by_row[r]] + wo;
				AggAcc		acc = {.n = (int64) st[0], .v0 = st[1]};

				fold_row(g, a, &acc, v, NULL, r);
				st[0] = (uint64) acc.n;
				st[1] = acc.v0;
			}
		}
	}
}

void
group_gid_fold_slice(SiftAggGroup *g, AggSet *set, uint16 n, SiftVec *const *argvec)
{
	uint32		gid_by_row[SIFT_VEC_LEN];
	void	   *uniq[SIFT_VEC_LEN];
	int64		all_cnt[SIFT_VEC_LEN];
	int64		cnt[SIFT_VEC_LEN];
	uint16		sel_v[SIFT_VEC_LEN];
	int			cached_fclause = -1;
	const uint64 *cached_valid = NULL;
	uint16		cached_nv = 0;
	bool		cached_cnt_ok = false;
	int			mm_fclause = -1;
	const SiftVec *mm_vec = NULL;
	double		fmn[SIFT_VEC_LEN],
				fmx[SIFT_VEC_LEN];
	int64		imn[SIFT_VEC_LEN],
				imx[SIFT_VEC_LEN];
	uint32		ng = 0;
	bool		mapped = false;
	const bool	high_card = set->last_n >= 16 && (uint32) set->last_ng * 2 > (uint32) set->last_n;
	const bool	skip_gid = high_card && (set->gid_skip & 15) != 0;

	if (n == 0)
		return;
	if (high_card)
		set->gid_skip++;
	else
		set->gid_skip = 0;
	for (int j = 0; j < g->spec->naggs; j++)
	{
		const SiftAggCall *a = &g->spec->agg[j];
		const SiftVec *v = argvec[j];
		const uint32 off = g->off[j];
		const bool	use_gid = !skip_gid && n >= 16 && !group_is_gen(a) && !sift_agg_kind_distinct(a->kind) && !group_is_ext(a) &&
			a->kind != SAGG_ARG_MIN && a->kind != SAGG_ARG_MAX && a->kind != SAGG_GROUPING &&
			(a->kind == SAGG_COUNT_STAR || (v != NULL && v->nan == NULL &&
			 (a->kind == SAGG_COUNT ||
			  ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && !group_sum_wide(a) &&
			   (v->type == SVEC_I32 || v->type == SVEC_I64 || v->type == SVEC_NUM64)) ||
			  ((a->kind == SAGG_MIN || a->kind == SAGG_MAX) &&
			   (v->type == SVEC_I64 || v->type == SVEC_NUM64 || v->type == SVEC_F64)))));

		if (group_dist_folds_nan(g, a))
			continue;
		if (use_gid && !mapped)
		{
			ng = gid_map_ptrs((void *const *) g->slots, g->sel, n, gid_by_row, uniq, all_cnt);
			set->last_ng = (uint16) ng;
			set->last_n = n;
			mapped = true;
		}
		if (use_gid && (ng * 2 <= n || (v != NULL && v->type == SVEC_F64)))
		{
			const int	fc = g->filters_active ? a->fclause : 0;
			const uint64 *vbits = (a->kind == SAGG_COUNT_STAR || v->all_valid) ? NULL : v->valid;
			const uint16 *sel_use;
			const int64 *cnt_use;
			uint16		nv;

			if (fc == 0 && vbits == NULL)
			{
				sel_use = g->sel;
				cnt_use = all_cnt;
				nv = n;
			}
			else
			{
				if (fc != cached_fclause || vbits != cached_valid)
				{
					const uint64 *fbits = fc > 0 ? sift_fmasks_bits(g->fmasks, fc - 1) : NULL;

					cached_nv = 0;
					for (uint16 k = 0; k < n; k++)
					{
						const uint16 r = g->sel[k];

						if ((fbits == NULL || ((fbits[r >> 6] >> (r & 63)) & 1)) &&
							(vbits == NULL || ((vbits[r >> 6] >> (r & 63)) & 1)))
							sel_v[cached_nv++] = r;
					}
					cached_fclause = fc;
					cached_valid = vbits;
					cached_cnt_ok = false;
				}
				nv = cached_nv;
				if (nv == 0)
					continue;
				/* Sparse filter/null subset: direct O(nv) accumulation avoids O(ng) scratch clear */
				if (nv < 8)
				{
					for (uint16 k = 0; k < nv; k++)
					{
						const uint16 r = sel_v[k];
						AggAcc	   *acc = (AggAcc *) (agg_set_ext(set, (SiftAggSlot64 *) uniq[gid_by_row[r]]) + off);

						if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
							acc->n++;
						else
							fold_row(g, a, acc, v, NULL, r);
					}
					continue;
				}
				if (!cached_cnt_ok)
				{
					memset(cnt, 0, ng * sizeof(int64));
					sift_aggk->count_gid(cnt, gid_by_row, sel_v, nv);
					cached_cnt_ok = true;
				}
				sel_use = sel_v;
				cnt_use = cnt;
			}
			if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
			{
				for (uint32 bg = 0; bg < ng; bg++)
					((AggAcc *) (agg_set_ext(set, (SiftAggSlot64 *) uniq[bg]) + off))->n += cnt_use[bg];
			}
			else if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
			{
				SiftI128	sum128[SIFT_VEC_LEN];

				gid_sum_i128(sum128, v, gid_by_row, sel_use, nv, ng);
				for (uint32 bg = 0; bg < ng; bg++)
					if (cnt_use[bg] > 0)
					{
						AggAcc	   *acc = (AggAcc *) (agg_set_ext(set, (SiftAggSlot64 *) uniq[bg]) + off);
						SiftI128	s = acc_i128(acc);

						sift_i128_add(&s, sum128[bg]);
						acc_set_i128(acc, s);
						acc->n += cnt_use[bg];
					}
			}
			else if (v->type == SVEC_F64)
			{
				const bool	is_min = a->kind == SAGG_MIN;
				const double *best;

				if (mm_fclause != fc || mm_vec != v)
				{
					gid_best_f64(fmn, fmx, is_min, v, gid_by_row, sel_use, nv, ng);
					mm_fclause = fc;
					mm_vec = v;
				}
				best = is_min ? fmn : fmx;
				for (uint32 bg = 0; bg < ng; bg++)
					if (cnt_use[bg] > 0)
					{
						AggAcc	   *acc = (AggAcc *) (agg_set_ext(set, (SiftAggSlot64 *) uniq[bg]) + off);
						const double cand = best[bg];

						if (acc->n == 0 || sift_f8_takes(cand, acc_f64(acc), is_min))
							acc_set_f64(acc, cand);
						acc->n += cnt_use[bg];
					}
			}
			else
			{
				const bool	is_min = a->kind == SAGG_MIN;
				const int64 *best;

				if (mm_fclause != fc || mm_vec != v)
				{
					gid_best_i64(imn, imx, is_min, v, gid_by_row, sel_use, nv, ng);
					mm_fclause = fc;
					mm_vec = v;
				}
				best = is_min ? imn : imx;
				for (uint32 bg = 0; bg < ng; bg++)
					if (cnt_use[bg] > 0)
					{
						AggAcc	   *acc = (AggAcc *) (agg_set_ext(set, (SiftAggSlot64 *) uniq[bg]) + off);
						const int64 cand = best[bg];

						if (acc->n == 0 || (is_min ? cand < (int64) acc->v0 : cand > (int64) acc->v0))
							acc->v0 = (uint64) cand;
						acc->n += cnt_use[bg];
					}
			}
			continue;
		}
		if (a->kind == SAGG_COUNT_STAR && a->fclause == 0)
		{
			for (uint16 k = 0; k < n; k++)
				((AggAcc *) (agg_set_ext(set, g->slots[k]) + off))->n++;
			continue;
		}
		if (group_is_gen(a))
		{
			for (uint16 k = 0; k < n; k++)
				if (group_row_takes(g, a, g->sel[k]))
					agg_gen_fold(g->gen, j, (AggAcc *) (agg_set_ext(set, g->slots[k]) + off), argvec, g->sel[k]);
			continue;
		}
		for (uint16 k = 0; k < n; k++)
			if (group_row_takes(g, a, g->sel[k]))
				fold_row(g, a, (AggAcc *) (agg_set_ext(set, g->slots[k]) + off), v, argvec[g->spec->naggs + j], g->sel[k]);
	}
}
