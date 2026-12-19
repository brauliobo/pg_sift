/*
 * col/f2/agg/card_mstats.c - merges Format 2.4 SEC_MERGEABLE_STATS across chosen parts
 * into SiftColCardStats and SiftCardJoint for the planner cardinality estimator.
 */
#include "postgres.h"

#include <math.h>

#include "agg/stats.h"
#include "agg/cost/card.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/card_mstats.h"

typedef struct MvAcc
{
	uint64		val;
	double		count;
} MvAcc;

static int
src_col(const F2CardMStatsSrc *s, int leaf)
{
	return s->phys != NULL ? s->phys[leaf] : leaf;
}

static int
col_to_leaf(const F2CardMStatsSrc *s, int ncols, int col)
{
	if (s->phys == NULL)
		return col >= 0 && col < ncols ? col : -1;
	for (int leaf = 0; leaf < ncols; leaf++)
		if (s->phys[leaf] == col)
			return leaf;
	return -1;
}

static void
sort_mv_desc(MvAcc *a, int n)
{
	for (int i = 1; i < n; i++)
	{
		MvAcc		v = a[i];
		int			j = i - 1;

		while (j >= 0 && a[j].count < v.count)
		{
			a[j + 1] = a[j];
			j--;
		}
		a[j + 1] = v;
	}
}

static bool
fold_mstats_col(SiftColCardStats *cs, const F2CardMStatsSrc *srcs, int nparts,
				int leaf, uint64 read_rows, uint64 total_rows)
{
	SiftMStatsNdv merged_ndv;
	bool		has_ndv = false;
	bool		is_hash = false;
	bool		single_exact = false;
	uint32		single_est_ndv = 0;
	int			n_ms = 0;
	double		rep_total = 0.0;
	MvAcc		mvs[SIFT_CARD_MCV_MAX * 4];
	int			n_mv = 0;
	SiftMStatsHistSrc hs[16];
	int64		hf_buf[16][SIFT_MSTATS_HIST_BINS + 1];
	SiftMStatsMcv pm_buf[lengthof(hs) + 1][SIFT_MSTATS_MCV_MAX];	/* the last: of the parts past the histograms kept */
	uint64		kept[SIFT_CARD_MCV_MAX];
	int			nh = 0;
	bool		rest;

	memset(&merged_ndv, 0, sizeof(merged_ndv));
	for (int k = 0; k < nparts; k++)
	{
		const int	col = src_col(&srcs[k], leaf);
		SiftMStatsCol mc;
		SiftMStatsNdv ndv;
		SiftMStatsMcv *pm = pm_buf[nh];
		int			nm;

		if (!srcs[k].has_ms || col < 0 || col >= (int) srcs[k].ms.hdr.ncols)
			continue;
		n_ms++;
		mc = sift_mstats_col_get(&srcs[k].ms, col);
		if (n_ms == 1 && (mc.flags & SIFT_MCOL_NDV_EXACT) && mc.est_ndv > 0)
		{
			single_exact = true;
			single_est_ndv = mc.est_ndv;
		}
		rep_total += (double) srcs[k].part_rows * srcs[k].weight;
		if (mc.flags & SIFT_MCOL_IS_HASH)
			is_hash = true;
		if (sift_mstats_col_ndv(&srcs[k].ms, col, &ndv))
		{
			sift_mstats_ndv_merge(&merged_ndv, &ndv);
			has_ndv = true;
		}
		nm = sift_mstats_col_mcvs(&srcs[k].ms, col, pm, SIFT_MSTATS_MCV_MAX);
		for (int i = 0; i < nm; i++)
		{
			double		wcnt = (double) pm[i].count * srcs[k].weight;
			bool		found = false;

			for (int j = 0; j < n_mv; j++)
				if (mvs[j].val == pm[i].val_or_hash)
				{
					mvs[j].count += wcnt;
					found = true;
					break;
				}
			if (!found && n_mv < (int) lengthof(mvs))
			{
				mvs[n_mv].val = pm[i].val_or_hash;
				mvs[n_mv].count = wcnt;
				n_mv++;
			}
		}
		if (nh < (int) lengthof(hs))
		{
			int			nb = sift_mstats_col_hist(&srcs[k].ms, col, hf_buf[nh]);

			if (nb > 0 && mc.nonnull_rows > 0)
			{
				hs[nh] = sift_mstats_hist_src(&mc, hf_buf[nh], nb, pm, nm, srcs[k].weight);
				nh++;
			}
		}
	}
	if (n_ms == 0)
		return false;

	cs->flags |= SIFT_CSTAT_HAS_MSTATS;
	if (has_ndv)
	{
		double		est = (n_ms == 1 && single_exact) ? (double) single_est_ndv : (double) sift_mstats_ndv_estimate(&merged_ndv);

		/* Scale up gently only when chosen parts are a proper subset of total_rows */
		if (read_rows > 0 && total_rows > read_rows && est > 0.0)
		{
			double		ratio = (double) total_rows / (double) read_rows;

			est = Min((double) total_rows, est * pow(ratio, 0.25));
		}
		cs->flags |= SIFT_CSTAT_HAS_NDV;
		cs->ndv_est = Max(est, 1.0);
	}
	if (n_mv > 0 && rep_total > 0.0)
	{
		int			keep = Min(n_mv, SIFT_CARD_MCV_MAX);

		sort_mv_desc(mvs, n_mv);
		cs->n_mcv = 0;
		for (int i = 0; i < keep; i++)
		{
			double		freq = Min(mvs[i].count / rep_total, 1.0);

			if (freq <= 0.0)
				continue;
			cs->mcvs[cs->n_mcv].val_or_hash = mvs[i].val;
			cs->mcvs[cs->n_mcv].freq = (float4) freq;
			cs->mcvs[cs->n_mcv].flags = is_hash ? SIFT_MCV_IS_HASH : 0;
			cs->n_mcv++;
		}
		if (cs->n_mcv > 0)
			cs->flags |= SIFT_CSTAT_HAS_MCV;
	}
	for (int i = 0; i < cs->n_mcv; i++)
		kept[i] = cs->mcvs[i].val_or_hash;
	if (nh > 0 && sift_mstats_merge_hists(hs, nh, kept, cs->n_mcv, cs->hist_bounds, &rest))
	{
		cs->n_hist = SIFT_CARD_HIST_BUCKETS;
		cs->flags |= SIFT_CSTAT_HAS_HIST | (rest ? SIFT_CSTAT_HIST_REST : 0);
	}
	return true;
}

void
sift_f2_card_fill_col_stats(SiftColCardStats *cs, const F2CardMStatsSrc *srcs, int nparts,
							int leaf, uint64 read_rows, uint64 represented_rows, uint64 total_rows)
{
	double		max_ndv = 0,
				sum_ndv = 0,
				bytes = 0,
				nulls = 0;
	bool		all_cs = true;
	const bool	used_ms = fold_mstats_col(cs, srcs, nparts, leaf, read_rows, total_rows);

	for (int k = 0; k < nparts; k++)
	{
		const int	col = src_col(&srcs[k], leaf);

		if (!srcs[k].has_cs || col < 0)
		{
			all_cs = false;
			break;
		}
		SiftPartColStat st = sift_col_stats_get(&srcs[k].cs, col);

		max_ndv = Max(max_ndv, st.est_ndv);
		sum_ndv += st.est_ndv;
		bytes += st.total_bytes * srcs[k].weight;
		nulls += sift_col_stats_nulls(&srcs[k].cs, col) * srcs[k].weight;
	}
	if (!all_cs)
		return;
	if (!used_ms || !(cs->flags & SIFT_CSTAT_HAS_NDV))
	{
		cs->flags |= SIFT_CSTAT_HAS_NDV;
		cs->ndv_est = sift_f2_ndv_union(max_ndv, sum_ndv, (double) read_rows, (double) total_rows);
	}
	cs->avg_comp_bytes_row = represented_rows > 0 ? bytes / represented_rows : 0;
	cs->null_rows = (uint64) Min(nulls * total_rows / Max(represented_rows, 1), (double) total_rows);
}

uint32
sift_f2_card_fold_mstats_joints(const F2CardMStatsSrc *srcs, int nparts, int ncols,
								uint64 read_rows, uint64 total_rows, SiftCardJoint *out)
{
	SiftMStatsNdv jndvs[SIFT_CARD_JOINT_MAX];
	uint32		nj = 0;

	memset(jndvs, 0, sizeof(jndvs));
	for (int k = 0; k < nparts; k++)
	{
		if (!srcs[k].has_ms)
			continue;
		for (uint16 j = 0; j < srcs[k].ms.hdr.njoints; j++)
		{
			SiftMStatsJoint mj = sift_mstats_joint_get(&srcs[k].ms, j);
			SiftMStatsNdv s;
			int			la = col_to_leaf(&srcs[k], ncols, mj.col_a);
			int			lb = col_to_leaf(&srcs[k], ncols, mj.col_b);
			int			slot = -1;

			if (la < 0 || lb < 0 || la == lb || !sift_mstats_joint_ndv(&srcs[k].ms, j, &s))
				continue;
			if (la > lb)
			{
				int			t = la;

				la = lb;
				lb = t;
			}
			for (uint32 i = 0; i < nj; i++)
				if (out[i].col_a == (uint16) la && out[i].col_b == (uint16) lb)
				{
					slot = (int) i;
					break;
				}
			if (slot < 0)
			{
				if (nj >= SIFT_CARD_JOINT_MAX)
					continue;
				slot = (int) nj++;
				out[slot].col_a = (uint16) la;
				out[slot].col_b = (uint16) lb;
				out[slot].pad = 0;
			}
			sift_mstats_ndv_merge(&jndvs[slot], &s);
		}
	}
	for (uint32 i = 0; i < nj; i++)
	{
		double		est = (double) sift_mstats_ndv_estimate(&jndvs[i]);

		if (read_rows > 0 && total_rows > read_rows && est > 0.0)
			est = Min((double) total_rows, est * pow((double) total_rows / (double) read_rows, 0.25));
		out[i].ndv_est = Max(est, 1.0);
	}
	return nj;
}

double
sift_agg_preagg_granule_cells(const SiftCardStatsView *view, const IndexOptInfo *ix, const SiftAggSpec *spec, double g_rows)
{
	double		d[SIFT_CARD_MAX_PREDS];
	uint16		leaves[SIFT_CARD_MAX_PREDS];
	int			nk = 0;

	if (spec == NULL || spec->nkeys == 0)
		return 1.0;
	if (view == NULL || ix == NULL || view->total_live_rows == 0)
		return Min(50.0, Max(g_rows, 1.0));

	for (int i = 0; i < spec->nkeys && nk < SIFT_CARD_MAX_PREDS; i++)
	{
		int			leaf = -1;

		if (spec->key[i].jleaf > 0)
			leaf = spec->key[i].jleaf - 1;
		else if (spec->key[i].attno > 0)
		{
			for (int c = 0; c < ix->ncolumns; c++)
				if (ix->indexkeys[c] == spec->key[i].attno)
				{
					leaf = sift_agg_card_leaf(ix, c);
					break;
				}
		}
		if (leaf >= 0 && (uint32) leaf < view->ncols)
		{
			const SiftColCardStats *cs = sift_card_col(view, (uint32) leaf);

			if (cs != NULL && (cs->flags & SIFT_CSTAT_HAS_NDV))
			{
				leaves[nk] = (uint16) leaf;
				d[nk] = sift_card_ndv(cs->ndv_est, (double) view->total_live_rows, g_rows);
				nk++;
			}
		}
	}
	if (nk == 0)
		return Min(50.0, Max(g_rows, 1.0));
	if (nk == 2 && view->joints != NULL)
	{
		uint16		lo = Min(leaves[0], leaves[1]),
					hi = Max(leaves[0], leaves[1]);

		for (uint32 j = 0; j < view->n_joints; j++)
			if (view->joints[j].col_a == lo && view->joints[j].col_b == hi && view->joints[j].ndv_est > 0.0)
				return Max(1.0, Min(g_rows, sift_card_ndv(view->joints[j].ndv_est, (double) view->total_live_rows, g_rows)));
	}
	return Max(1.0, Min(g_rows, sift_card_ndv_multi(d, nk, g_rows, 0.0)));
}
