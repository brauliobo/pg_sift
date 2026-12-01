/*
 * col/cluster.c - format-neutral zone clustering math and SRF row emitter for sift.col_clustering (col/cluster.h).
 */
#include "postgres.h"

#include <math.h>

#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/tuplestore.h"

#include "col/cluster.h"
#include "core/cmp.h"

typedef struct Probe
{
	double		mid;
	int64		pos;
	double		rank;
} Probe;

static int
zone_cmp(const void *a, const void *b)
{
	uint64		x = ((const SiftClusterZone *) a)->order,
				y = ((const SiftClusterZone *) b)->order;

	return x < y ? -1 : x > y;
}

static int
probe_cmp(const void *a, const void *b)
{
	double		x = ((const Probe *) a)->mid,
				y = ((const Probe *) b)->mid;

	return x < y ? -1 : x > y;
}

/* the number of elements of the sorted a[0..n) that are < v (strict) or <= v */
static int64
count_below(const double *a, int64 n, double v, bool inclusive)
{
	int64		lo = 0,
				hi = n;

	SIFT_BISECT(int64, mid, lo, hi, inclusive ? a[mid] <= v : a[mid] < v);
	return lo;
}

/* Spearman's correlation of the position of the zones with the order of their middles; NULL when all the middles are equal */
static bool
order_correlation(Probe *p, int64 n, double *out)
{
	double		mean = (n - 1) / 2.0,
				sxy = 0,
				sxx = 0,
				syy = 0;

	if (n < 2)
		return false;
	qsort(p, n, sizeof(Probe), probe_cmp);
	for (int64 i = 0; i < n;)
	{
		int64		j = i;

		while (j < n && p[j].mid == p[i].mid)
			j++;
		for (int64 k = i; k < j; k++)
			p[k].rank = (i + j - 1) / 2.0;
		i = j;
	}
	for (int64 i = 0; i < n; i++)
	{
		double		x = p[i].pos - mean,
					y = p[i].rank - mean;

		sxy += x * y;
		sxx += x * x;
		syy += y * y;
	}
	if (syy == 0)
		return false;
	*out = sxy / sqrt(sxx * syy);
	return true;
}

void
sift_col_leaf_clustering(SiftClusterZone *za, int64 n, int64 nbad, double width, SiftLeafClust *o)
{
	double	   *lo = palloc(Max(n, 1) * sizeof(double)),
			   *hi = palloc(Max(n, 1) * sizeof(double));
	Probe	   *pr = palloc(Max(n, 1) * sizeof(Probe));
	int64		useful = 0;
	double		gmin = INFINITY,
				gmax = -INFINITY,
				point = 0,
				range = 0,
				depth = 0,
				span;

	*o = (SiftLeafClust) {.useful_pct = NAN};
	if (n > 1)
		qsort(za, n, sizeof(SiftClusterZone), zone_cmp);
	for (int64 i = 0; i < n; i++)
	{
		lo[i] = za[i].lo;
		hi[i] = za[i].hi;
		pr[i] = (Probe) {(lo[i] + hi[i]) / 2, i, 0};
		gmin = Min(gmin, lo[i]);
		gmax = Max(gmax, hi[i]);
	}
	span = gmax - gmin;
	for (int64 i = 0; i < n; i++)
		useful += hi[i] - lo[i] < span;
	o->n = n;
	if (n + nbad > 0)
		o->useful_pct = 100.0 * useful / (n + nbad);
	if (n > 0)
	{
		double		half = width * span / 2;
		double	   *slo = palloc(n * sizeof(double)),
				   *shi = palloc(n * sizeof(double));
		double		share;

		memcpy(slo, lo, n * sizeof(double));
		memcpy(shi, hi, n * sizeof(double));
		qsort(slo, n, sizeof(double), sift_cmp_f64);
		qsort(shi, n, sizeof(double), sift_cmp_f64);
		for (int64 i = 0; i < n; i++)
		{
			point += count_below(slo, n, pr[i].mid, true) - count_below(shi, n, pr[i].mid, false);
			range += count_below(slo, n, pr[i].mid + half, true) - count_below(shi, n, pr[i].mid - half, false);
			depth = Max(depth, count_below(slo, n, lo[i], true) - count_below(shi, n, lo[i], false));
		}
		point = point / n + nbad;
		range = range / n + nbad;
		share = point / (n + nbad);
		o->has_range = true;
		o->depth = (int64) depth + nbad;
		o->point = point;
		o->range = range;
		o->ideal = Min(n, 1 + width * n) + nbad;
		o->has_corr = order_correlation(pr, n, &o->corr);
		o->verdict = point <= 2 || share <= 0.02 ? "clustered" : share <= 0.25 ? "partial" : "scattered";
		pfree(slo);
		pfree(shi);
	}
	pfree(lo);
	pfree(hi);
	pfree(pr);
}

void
sift_col_emit_clustering_row(ReturnSetInfo *rsi, Relation index, int c, const SiftColDef *def,
							 int64 units, const SiftLeafClust *lc, bool scored)
{
	Datum		v[11] = {0};
	bool		nulls[11] = {false, false, false, true, true, true, true, true, true, true, true};

	v[0] = Int32GetDatum(c);
	v[1] = CStringGetTextDatum(def->path[0] ? def->path : NameStr(TupleDescAttr(RelationGetDescr(index), def->attno - 1)->attname));
	v[2] = Int64GetDatum(units);
	if (scored)
	{
		nulls[3] = false;
		v[3] = Int64GetDatum(lc->n);
		if (!isnan(lc->useful_pct))
		{
			nulls[4] = false;
			v[4] = Float8GetDatum(lc->useful_pct);
		}
		if (lc->has_range)
		{
			nulls[5] = nulls[6] = nulls[7] = nulls[10] = false;
			v[10] = Int64GetDatum((int64) lc->depth);
			v[5] = Float8GetDatum(lc->point);
			v[6] = Float8GetDatum(lc->range);
			v[7] = Float8GetDatum(lc->ideal);
			if (lc->has_corr)
			{
				nulls[8] = false;
				v[8] = Float8GetDatum(lc->corr);
			}
			nulls[9] = false;
			v[9] = CStringGetTextDatum(lc->verdict);
		}
	}
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
}
