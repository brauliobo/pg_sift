/*
 * col/v1_engine/store_card.c - SiftCardStatsView of a Format 1 index (agg/cost/card_est.h), folded from the statistics of its leaves (SiftSrcStats) when the planner asks: the rows, the
 * NULLs, the range and the distinct values of each leaf, and the zones of the sample of units the planner already keeps. A segment records its stored bytes as a whole, not by leaf: the bytes
 * of a row of a leaf are the share of the index's bytes per row that the width of its values (its range, its dictionary, a float's 8 bytes) gives it.
 */
#include "postgres.h"

#include <math.h>

#include "access/genam.h"

#include "agg/cost/card_est.h"
#include "col/pg.h"
#include "col/v1/store_ops.h"
#include "core/catname.h"

#define SAMPLE_UNITS	SIFT_CARD_SAMPLE_GRANULES

/* the bits a value of the leaf takes as stored: the span of an integer, the codes of a dictionary, a float whole */
static double
value_bits(const SiftSrcLeaf *l, const SiftSrcStats *st)
{
	const int	i = l->id;

	if (l->kind != SCL_SCALAR)
		return 8;
	if (l->vtype == SCV_F64)
		return 64;
	if (l->vtype == SCV_CODE)
		return Max(1.0, ceil(log2(Max(st->ndistinct[i], 2.0))));
	if (st->max[i] > st->min[i])
		return Max(1.0, ceil(log2(st->max[i] - st->min[i] + 2.0)));
	return l->vtype == SCV_I32 ? 32 : 64;
}

/* an integer leaf of more than one value, or a group, whose element counts span a known range once a row has an element */
static bool
has_range(const SiftSrcLeaf *l, const SiftSrcStats *st)
{
	if (l->kind != SCL_SCALAR)
		return st->max[l->id] > 0;
	return !l->wide && (l->vtype == SCV_I32 || l->vtype == SCV_I64) && st->max[l->id] > st->min[l->id];
}

/* the bytes of a row of each leaf: the bytes of the index per row, shared by the width of the values of each leaf (a child's per element, an element count's per row), and no more than that width: the
 * headers of a few segments are no cost of a row */
static void
leaf_bytes(const SiftSrcLayout *lay, const SiftSrcStats *st, double *per_row)
{
	double		total = 0;

	for (int i = 0; i < lay->nleaves; i++)
	{
		const SiftSrcLeaf *l = &lay->leaf[i];
		const double per = l->parent >= 0 ? Max(st->elems_per_row[l->parent], 1.0) : 1.0;

		per_row[i] = value_bits(l, st) / 8.0 * per;
		total += per_row[i];
	}
	for (int i = 0; i < lay->nleaves && total > 0 && st->bytes > 0 && st->nrows > 0; i++)
		per_row[i] = Min(per_row[i] * st->bytes / st->nrows / total, per_row[i]);
}

/* the mean width of the zones of the units over the range of the leaf: 0 when each unit holds one value, 1 when every unit may hold any (no zones) */
static double
zone_overlap(const SiftSrcLeaf *l, const SiftSrcStats *st, const SiftColZones *z, uint32 nsample)
{
	const int	i = l->id;
	double		span = 0;
	int			used = 0;

	if (nsample == 0 || z->lo[i] == NULL || !has_range(l, st))
		return 1.0;
	for (uint32 g = 0; g < nsample; g++)
	{
		const uint32 k = (uint32) ((uint64) g * z->n / nsample);

		if (z->lo[i][k] <= z->hi[i][k])
		{
			span += Min(((double) z->hi[i][k] - (double) z->lo[i][k]) / (st->max[i] - st->min[i]), 1.0);
			used++;
		}
	}
	return used > 0 ? span / used : 1.0;
}

/* the rows of leaf i a scan reads again: of the rows of the units flagged with a value the leaf cannot store, the share the sample of them says (all of them when none was sampled) */
static double
unheld_rows(const SiftSrcStats *st, int i, double rows)
{
	return st->ovf[i] ? rows * st->ovf_units[i] * (st->ovf_frac[i] < 0 ? 1.0 : st->ovf_frac[i]) : 0;
}

static SiftColCardStats
leaf_stats(const SiftSrcLeaf *l, const SiftSrcStats *st, double rows, double bytes_row, double overlap)
{
	const int	i = l->id;
	const double vals = l->parent >= 0 ? rows * Max(st->elems_per_row[l->parent], 1.0) : rows;
	SiftColCardStats cs = {.col = (uint16) i,.total_rows = (uint64) vals,.null_rows = (uint64) (st->null_frac[i] * vals),
		.avg_comp_bytes_row = bytes_row,.avg_dec_bytes_row = Max(8.0, bytes_row),.zone_overlap_ratio = overlap,
	.unheld_rows = (uint64) unheld_rows(st, i, rows)};

	if (l->kind == SCL_SCALAR && st->ndistinct[i] > 0)
	{
		cs.flags |= SIFT_CSTAT_HAS_NDV;
		cs.ndv_est = st->ndistinct[i];
	}
	if (l->kind != SCL_SCALAR && st->null_frac[i] < 1)
	{
		cs.flags |= SIFT_CSTAT_HAS_MEAN;
		cs.mean = st->elems_per_row[i] / (1 - st->null_frac[i]);
	}
	if (st->set_cover[i] > 0)
	{
		cs.flags |= SIFT_CSTAT_HAS_SKIP;
		cs.skip_cover = st->set_cover[i];
		cs.skip_keys = st->set_keys[i];
	}
	if (has_range(l, st))
	{
		cs.flags |= SIFT_CSTAT_HAS_RANGE;
		cs.min_i64 = (int64) st->min[i];
		cs.max_i64 = (int64) st->max[i];
	}
	return cs;
}

/* the zone of unit k of the sample in leaf i: a unit with no value is all NULL, a unit whose zone overflowed spans the range of the leaf, and the others keep the NULLs of the leaf on average */
static SiftCardZone
sample_zone(const SiftSrcLeaf *l, const SiftSrcStats *st, const SiftColZones *z, uint32 k, uint32 unit_rows)
{
	const int	i = l->id;
	const uint32 nulls = (uint32) (st->null_frac[i] * unit_rows);

	if (z->lo[i] == NULL || l->wide)
		return (SiftCardZone) {.min = INT64_MIN,.max = INT64_MAX,.nnull = nulls};
	if (z->lo[i][k] > z->hi[i][k])
		return (SiftCardZone) {.min = INT64_MIN,.max = INT64_MAX,.nnull = unit_rows};
	if (z->lo[i][k] == INT64_MIN && z->hi[i][k] == INT64_MAX && has_range(l, st))
		return (SiftCardZone) {.min = (int64) st->min[i],.max = (int64) st->max[i],.nnull = nulls};
	return (SiftCardZone) {.min = z->lo[i][k],.max = z->hi[i][k],.nnull = nulls};
}

static const SiftCardStatsView *
card_view(const SiftSrcLayout *lay, const SiftSrcStats *st, const SiftColZones *z)
{
	const uint32 nsample = Min(z->n, SAMPLE_UNITS);
	const double rows = Max(st->nrows, 1.0);
	const uint32 unit_rows = (uint32) Min(rows / Max(st->nunits, 1.0), PG_UINT16_MAX);
	char	   *base = palloc0(MAXALIGN(sizeof(SiftCardStatsView)) + MAXALIGN(lay->nleaves * sizeof(SiftColCardStats)) + MAXALIGN(nsample * sizeof(SiftSampleGranule)) +
							MAXALIGN((Size) lay->nleaves * nsample * sizeof(SiftCardZone)));
	SiftCardStatsView *v = (SiftCardStatsView *) base;
	SiftColCardStats *cols = (SiftColCardStats *) (base + MAXALIGN(sizeof(SiftCardStatsView)));
	SiftSampleGranule *sample = (SiftSampleGranule *) ((char *) cols + MAXALIGN(lay->nleaves * sizeof(SiftColCardStats)));
	SiftCardZone *zones = (SiftCardZone *) ((char *) sample + MAXALIGN(nsample * sizeof(SiftSampleGranule)));
	double	   *bytes = palloc(Max(lay->nleaves, 1) * sizeof(double));

	leaf_bytes(lay, st, bytes);
	*v = (SiftCardStatsView) {.total_live_rows = (uint64) rows,.total_granules = (uint64) Max(st->nunits, 1.0),.total_bytes = (uint64) st->bytes,.ncols = lay->nleaves,
		.nfiles = 1,.rows_from_pg = true,.n_sample = nsample,.cols = cols,.sample = sample,.sample_zones = zones};
	for (int i = 0; i < lay->nleaves; i++)
		cols[i] = leaf_stats(&lay->leaf[i], st, rows, bytes[i], zone_overlap(&lay->leaf[i], st, z, nsample));
	for (uint32 g = 0; g < nsample; g++)
	{
		const uint32 k = (uint32) ((uint64) g * z->n / nsample);

		sample[g] = (SiftSampleGranule) {.nrows = (uint16) unit_rows,.weight = (float4) (rows / ((double) nsample * Max(unit_rows, 1)))};
		for (int i = 0; i < lay->nleaves; i++)
			zones[(size_t) i * nsample + g] = sample_zone(&lay->leaf[i], st, z, k, unit_rows);
	}
	pfree(bytes);
	return v;
}

int
sift_v1_card_leaf(Oid relid, int col)
{
	Relation	index = index_open(sift_rel_must_exist(relid), AccessShareLock);
	const SiftColIndexMeta *meta = sift_col_index_defs(index);
	int			leaf = -1;

	for (int i = 0; i < meta->ncols; i++)
		if (meta->cols[i].attno == col + 1 && meta->cols[i].parent < 0)
		{
			leaf = i;
			break;
		}
	index_close(index, AccessShareLock);
	return leaf;
}

const SiftCardStatsView *
sift_v1_card_view(Oid relid, bool is_table)
{
	SiftSrcStats st;
	const SiftSrcLayout *layout;
	const SiftCardStatsView *view;
	Relation	index;

	if (is_table)
		return NULL;
	index = index_open(sift_rel_must_exist(relid), AccessShareLock);
	layout = sift_v1_idx_layout(index);
	sift_v1_idx_stats(index, &st);
	view = card_view(layout, &st, sift_col_zones(index, false));
	index_close(index, AccessShareLock);
	return view;
}
