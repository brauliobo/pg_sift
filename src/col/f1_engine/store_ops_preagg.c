/*
 * col/f1_engine/store_ops_preagg.c - Sift Aggregate answering the stored units of a Format 1 index or sift_table from their pre-aggregates (col/f1/store_ops.h SiftF1UnitSink).
 *
 * The source offers each unit it is about to read. A unit is answered when the statement is one the cubes hold (no key, or one key that is a dimension of the unit's histogram, and aggregates that are
 * counts, sums (of a leaf or of a line of one), least and greatest of the leaves the histogram has measures of, or of the zone of the unit when there is no key, and the distinct values of
 * a histogram dimension), the unit stands for exactly the rows the snapshot sees (stored, every heap page all-visible, no dead row or the pre-aggregates
 * net of them: SiftF1ReaderOps.unit_rows) and its zones decide every test of the statement for all its rows (or for none: it adds nothing). Any other unit is read as it
 * was, rows and visibility checks included, so an answer is the scan's.
 */
/* check-memory: allow-allocs every array here follows the keys, aggregates and tests of one statement or the groups of one unit, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/vexpr/str.h"
#include "col/pg.h"
#include "col/source_fold.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/store_ops_cal.h"
#include "col/f1_engine/store_ops_preagg_ext.h"
#include "col/f1_engine/store_ops_preagg_pred.h"
#include "col/f1_engine/store_ops_rollup.h"
#include "core/memtrack.h"

#define CUBE_KEYS	2

typedef struct CubeAgg
{
	const SiftAggCall *a;
	int			leaf;			/* -1: count(*) */
	bool		is_float;
	bool		text;			/* COUNT(DISTINCT) of a string leaf: its values are the codes of the dictionary of a histogram */
	int			slot;			/* the measure of the histogram that holds the leaf */
	bool		linear;			/* the sum or average of a line of the leaf */
	SiftAggLinear lin;
	int			nf;				/* the conjuncts of its FILTER (WHERE ..), tests of the histogram's dimension each group passes or not; 0: none */
	SiftF1Pred *f;
	bool		sketch;			/* sift.approx_count_distinct of the leaf: the sketch the unit keeps of it (sift_agg_agg_sketch) */
} CubeAgg;

typedef struct SiftF1Cube
{
	SiftF1UnitSink sink;
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggScanStats *stats;
	int			nkeys;
	int			key_leaf[CUBE_KEYS];	/* the leaves of the keys */
	bool		key_text[CUBE_KEYS];
	SiftF1CalKey *cal_key;		/* the one key is an expression of its leaf the calendar cells give (col/f1_engine/store_ops_cal.h); NULL: it is the leaf */
	SiftF1Rollup *rollup;		/* the rollup of the rows a unit is folded from when no histogram of one leaf holds the statement (col/f1_engine/store_ops_rollup.h); NULL: none */
	int			dist_leaf;		/* no key: the leaf of the first COUNT(DISTINCT) (its histogram gives the values), -1: none */
	int			dist_agg;		/* ... that aggregate */
	bool		one_dist;		/* ... and every COUNT(DISTINCT) reads it */
	int			hist_leaf;		/* the dimension of the histogram a unit is folded from: the key, else the leaf of COUNT(DISTINCT), else the leaf of the first test; -1: none */
	bool		hist_text;		/* hist_leaf is a string leaf: its groups are codes of the dictionary of the histogram */
	bool		by_group;		/* the unit's zones leave a test of hist_leaf undecided: each group of the histogram is tested */
	bool		filtered;		/* an aggregate has a FILTER: the units are folded from the groups of the histogram */
	Oid			cal_type;		/* hist_leaf is a date or timestamp leaf a unit with no histogram of it is folded from the calendar cells of, by their spans; InvalidOid: none */
	bool	   *cell_keep;		/* ... the cells of the unit the tests keep (SIFT_PAGG_CAL_GROUPS and its NULL group) */
	CubeAgg    *agg;
	int			npred;
	int			nprune;
	SiftF1Pred *pred;
	SiftSrcRollupNeed need;
	MemoryContext ucx;			/* the states of the sketches of the unit offered */
	AggAcc	   *acc;
	void	   *kdata;
	uint64		kvalid[SIFT_VEC_WORDS];
	SiftVec		kvec;
	SiftVec    *kvp[1];
} SiftF1Cube;

/* Whether group r passes the FILTER of aggregate g */
static bool
filter_passes(const CubeAgg *g, const SiftSrcHist *h, uint32 r)
{
	for (int i = 0; i < g->nf; i++)
		if (!sift_f1_pred_passes(&g->f[i], h, r))
			return false;
	return true;
}

/* Whether group r passes every test of the histogram's dimension (SiftF1HistKeep) */
static bool
group_kept(const void *arg, const SiftSrcHist *h, uint32 r)
{
	const SiftF1Cube *c = arg;

	if (h->grain > 0)
		return c->cell_keep[r];
	for (int i = 0; i < c->npred; i++)
		if (c->pred[i].leaf == c->hist_leaf && !sift_f1_pred_passes(&c->pred[i], h, r))
			return false;
	return true;
}

/* A leaf whose stored measures the aggregate reads: a numeric one is held as the integer of its scale, which must be the scale of the aggregate's argument, and has no set of distinct values */
static bool
leaf_measure(const SiftSrcLeaf *l, const SiftAggCall *a)
{
	return l != NULL && !l->wide && !l->lossy && (l->typid != NUMERICOID || (a->kind != SAGG_COUNT_DISTINCT && l->vtype == SCV_I64 && l->scale == a->arg.scale));
}

/*
 * What the tests of the statement say of every row of the unit: SF1V_NONE when one of them passes none. A test of the histogram's dimension that the zone leaves undecided
 * is made on each group (by_group). *except: the leaf of a test `leaf IS NULL` of another leaf whose zone the unit holds and leaves undecided, which the exceptions of the unit may decide, -1: none;
 * *alone: it is the only test they leave undecided
 */
static SiftF1Verdict
unit_verdict(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int *except, bool *alone)
{
	SiftF1Verdict all = SF1V_ALL;
	int			some = 0;

	c->by_group = false;
	*except = -1;
	for (int i = 0; i < c->npred; i++)
	{
		const bool	dim = c->pred[i].leaf == c->hist_leaf;
		SiftSrcUnitAgg z;
		const bool	zone = rd->unit_agg(src, unit, c->pred[i].leaf, &z) && z.nvals == unit->nrow;
		SiftF1Verdict v;

		if (!zone)
			v = SF1V_SOME;
		else if ((v = sift_f1_pred_verdict(&c->pred[i], &z)) == SF1V_NONE)
			return SF1V_NONE;
		c->by_group |= dim && v == SF1V_SOME;
		all = dim ? all : Min(all, v);
		some += !dim && v == SF1V_SOME;
		if (!dim && zone && v == SF1V_SOME && *except < 0 && c->pred[i].kind == SF1P_NULL)
			*except = c->pred[i].leaf;
	}
	*alone = some == 1;
	return all;
}

/* ---- cells to states ---- */

static bool
global_sketch(const SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int leaf, AggAcc *out)
{
	const uint8 *blob;

	if (!rd->unit_hll(src, unit, leaf, &blob))
		return false;
	sift_agg_sketch_acc(blob, c->ucx, out);
	return true;
}

/* The state of the unit's whole rows for aggregate g from the zone of its leaf; false when the unit has no such zone */
static bool
global_acc(const SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, const CubeAgg *g, AggAcc *out)
{
	SiftSrcUnitAgg z;
	int64		n;

	*out = (AggAcc) {0};
	if (g->a->kind == SAGG_COUNT_STAR)
	{
		out->n = unit->nrow;
		return true;
	}
	if (g->a->kind == SAGG_COUNT_DISTINCT)
		return true;
	if (g->sketch)
		return global_sketch(c, rd, src, unit, g->leaf, out);
	if (!rd->unit_agg(src, unit, g->leaf, &z) || z.nvals != unit->nrow || z.loose)
		return false;
	n = z.nvals - z.nnull;
	if (g->linear)
		return (n == 0 || (z.has_sums && z.has_minmax)) && sift_f1_line_acc(&g->lin, n, z.sum, z.min, z.max, out);
	switch (g->a->kind)
	{
		case SAGG_COUNT:
			out->n = n;
			return true;
		case SAGG_SUM:
		case SAGG_AVG:
			if (n > 0 && !g->is_float && !z.has_sums)
				return false;
			sift_f1_sum_acc(g->is_float, n, z.sum, z.sum_f, out);
			return true;
		default:
			if (n > 0 && !z.has_minmax)
				return false;
			sift_f1_extreme_acc(g->is_float, g->a->kind == SAGG_MIN, n, z.min, z.max, z.min_f, z.max_f, out);
			return true;
	}
}

static void
merge(SiftF1Cube *c, SiftVec *const *keys, int n)
{
	sift_agg_group_merge_cells(c->group, keys, c->acc, (uint16) n);
}

/* The state of aggregate g over the groups of h that pass the tests of its dimension; false for an aggregate other than count(*) and COUNT(DISTINCT) of the dimension */
static bool
kept_acc(const SiftF1Cube *c, const SiftSrcHist *h, const CubeAgg *g, AggAcc *out)
{
	*out = (AggAcc) {0};
	if (g->a->kind == SAGG_COUNT_STAR)
		for (uint32 r = 0; r < h->ngroups; r++)
			out->n += group_kept(c, h, r) ? h->count[r] : 0;
	return g->a->kind == SAGG_COUNT_STAR || g->a->kind == SAGG_COUNT_DISTINCT;
}

/*
 * The distinct values of the leaf of COUNT(DISTINCT) g in the unit: the groups of its histogram (*h), else, for an integer leaf, its key presence (*p, h->ngroups 0). Valid until the
 * next call. false: the unit keeps neither
 */
static bool
dist_values(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, const CubeAgg *g, SiftSrcHist *h, SiftSrcPresence *p)
{
	if (rd->unit_hist(src, unit, g->leaf, &(SiftSrcRollupNeed) {0}, h))
		return !g->text || h->dict != NULL;
	h->ngroups = 0;
	return !g->text && rd->unit_presence != NULL && rd->unit_presence(src, unit, g->leaf, p);
}

/* The values of every COUNT(DISTINCT) of the unit folded into their states (merge: false, only whether the unit keeps them all) */
static bool
fold_dists(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, bool merge)
{
	for (int j = 0; j < c->spec->naggs; j++)
	{
		const CubeAgg *g = &c->agg[j];
		SiftSrcHist h = {0};
		SiftSrcPresence p = {0};

		if (g->a->kind != SAGG_COUNT_DISTINCT)
			continue;
		if (!dist_values(rd, src, unit, g, &h, &p))
			return false;
		if (merge && h.ngroups > 0)
			sift_f1_hist_merge_dist(c->group, j, &h, g->text, c->kdata, NULL, NULL);
		else if (merge)
			sift_f1_presence_merge_dist(c->group, j, &p, c->kdata);
	}
	return true;
}

/*
 * The unit as one group. A test of the leaf of the COUNT(DISTINCT) that the zone leaves undecided (by_group) is made on the groups of its histogram, which must give the values of every
 * COUNT(DISTINCT); else each takes its values from its leaf's histogram or key presence
 */
static bool
fold_global(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	SiftSrcHist h = {0};

	if (c->by_group && (!c->one_dist || !dist_values(rd, src, unit, &c->agg[c->dist_agg], &h, &(SiftSrcPresence) {0}) || h.ngroups == 0))
		return false;
	for (int j = 0; j < c->spec->naggs; j++)
		if (!(c->by_group ? kept_acc(c, &h, &c->agg[j], &c->acc[j]) : global_acc(c, rd, src, unit, &c->agg[j], &c->acc[j])))
			return false;
	if (!c->by_group && !fold_dists(c, rd, src, unit, false))
		return false;
	merge(c, NULL, 1);
	for (int j = 0; c->by_group && j < c->spec->naggs; j++)
		if (c->agg[j].a->kind == SAGG_COUNT_DISTINCT)
			sift_f1_hist_merge_dist(c->group, j, &h, c->agg[j].text, c->kdata, group_kept, c);
	return c->by_group || fold_dists(c, rd, src, unit, true);
}

/* ---- the groups of a histogram ---- */

/* Where each aggregate is in the histogram; false when it lacks what the aggregate reads */
static bool
bind_hist(SiftF1Cube *c, const SiftSrcHist *h)
{
	for (int j = 0; j < c->spec->naggs; j++)
	{
		CubeAgg    *g = &c->agg[j];
		int			m = 0;

		g->slot = -1;
		if (g->sketch)
			return false;
		if (g->leaf < 0 || g->leaf == c->key_leaf[0] || (g->leaf == c->hist_leaf && g->a->kind == SAGG_COUNT))
			continue;
		while (m < h->nmeas && h->meas[m] != g->leaf)
			m++;
		if (m == h->nmeas)
			return false;
		g->slot = m;
		if (g->linear && (h->sum[m] == NULL || h->min[m] == NULL || h->max[m] == NULL))
			return false;
		if (g->a->kind == SAGG_SUM || g->a->kind == SAGG_AVG)
		{
			if (g->is_float ? h->sumf[m] == NULL : h->sum[m] == NULL)
				return false;
		}
		else if ((g->a->kind == SAGG_MIN || g->a->kind == SAGG_MAX) && (g->is_float || h->min[m] == NULL || h->max[m] == NULL))
			return false;
	}
	return true;
}

/* The states of the aggregates of group r; false when one is not the group's (a line that may leave its type) */
static bool
group_acc(const SiftF1Cube *c, const SiftSrcHist *h, uint32 r, AggAcc *out)
{
	const bool	null_group = h->has_null && r == h->ngroups - 1;

	for (int j = 0; j < c->spec->naggs; j++)
	{
		const CubeAgg *g = &c->agg[j];
		const int	m = g->slot;

		out[j] = (AggAcc) {0};
		if (!filter_passes(g, h, r))
			continue;
		if (g->a->kind == SAGG_COUNT_STAR)
			out[j].n = h->count[r];
		else if (g->a->kind == SAGG_COUNT_DISTINCT)
			continue;
		else if (g->linear && !sift_f1_line_acc(&g->lin, h->nn[m][r], h->sum[m][r], h->min[m][r], h->max[m][r], &out[j]))
			return false;
		else if (g->linear)
			continue;
		else if (m < 0)
			out[j].n = null_group ? 0 : h->count[r];
		else if (g->a->kind == SAGG_COUNT)
			out[j].n = h->nn[m][r];
		else if (g->a->kind == SAGG_MIN || g->a->kind == SAGG_MAX)
			sift_f1_extreme_acc(g->is_float, g->a->kind == SAGG_MIN, h->nn[m][r], h->min[m][r], h->max[m][r], 0, 0, &out[j]);
		else
			sift_f1_sum_acc(g->is_float, h->nn[m][r], g->is_float ? 0 : h->sum[m][r], g->is_float ? h->sumf[m][r] : 0, &out[j]);
	}
	return true;
}

static void
put_key(SiftF1Cube *c, const SiftSrcHist *h, uint32 r, int row)
{
	const bool	null = h->has_null && r == h->ngroups - 1;

	if (c->cal_key != NULL)
	{
		sift_f1_cal_key_put(c->cal_key, h, r, row);
		return;
	}
	if (!null)
		c->kvalid[row >> 6] |= UINT64CONST(1) << (row & 63);
	if (c->key_text[0])
	{
		const SiftSrcDict *d = h->dict;

		((SiftStrView *) c->kdata)[row] = null ? (SiftStrView) {0} : sift_vstr_make(d->bytes + d->off[h->key[r]], d->off[h->key[r] + 1] - d->off[h->key[r]]);
	}
	else
		((int64 *) c->kdata)[row] = null ? 0 : h->key[r];
}

static void
batch_start(SiftF1Cube *c, bool any_null)
{
	memset(c->kvalid, 0, sizeof(c->kvalid));
	c->kvec = (SiftVec) {.data = c->kdata,.dense = true,.type = c->key_text[0] ? SVEC_STRVIEW : SVEC_I64,.all_valid = !any_null,.valid = any_null ? c->kvalid : NULL};
}

/* The key vectors of the n groups of a histogram put since the last merge */
static SiftVec *const *
hist_keys(SiftF1Cube *c, int n)
{
	if (c->nkeys == 0)
		return NULL;
	c->kvec.len = (uint16) n;
	if (c->cal_key != NULL)
		c->kvp[0] = sift_f1_cal_key_vec(c->cal_key, n);
	return c->kvp;
}

/* The cells of h the tests of the histogram's dimension keep, each wholly inside them or outside: false when one with rows is cut by a bound */
static bool
cells_decided(SiftF1Cube *c, const SiftSrcHist *h)
{
	for (uint32 r = 0; r < h->ngroups; r++)
	{
		const bool	null = h->has_null && r == h->ngroups - 1;
		SiftF1Verdict v = SF1V_ALL;

		for (int i = 0; i < c->npred; i++)
			if (c->pred[i].leaf == c->hist_leaf)
				v = Min(v, null ? (sift_f1_pred_passes(&c->pred[i], h, r) ? SF1V_ALL : SF1V_NONE) : sift_f1_pred_cell(&c->pred[i], c->cal_type, h, r));
		if (v == SF1V_SOME && h->count[r] > 0)
			return false;
		c->cell_keep[r] = v == SF1V_ALL;
	}
	return true;
}

/* The cells of h give the key of their rows: a calendar key of a grain it keeps over, a date key the first day of a cell of days */
static bool
cells_key(const SiftF1Cube *c, const SiftSrcHist *h)
{
	if (c->cal_key != NULL)
		return sift_f1_cal_key_fits(c->cal_key, h);
	return c->nkeys == 0 || h->grain == SIFT_CAL_DAY;
}

/* The groups of the unit by the histogram's dimension: its histogram, else its calendar cells when the tests decide every one of them */
static bool
unit_groups(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, SiftSrcHist *h)
{
	if (rd->unit_hist(src, unit, c->hist_leaf, &c->need, h))
		return true;
	return OidIsValid(c->cal_type) && rd->unit_hist(src, unit, SIFT_SRC_CAL + c->hist_leaf, &c->need, h) && cells_key(c, h) && cells_decided(c, h);
}

/* The groups of h (by_group: those the tests keep) folded into the group; false when it lacks what an aggregate reads */
static bool
fold_groups(SiftF1Cube *c, const SiftSrcHist *h)
{
	int			n = 0;

	if ((c->hist_text && h->dict == NULL) || !bind_hist(c, h))
		return false;
	for (uint32 r = 0; r < h->ngroups; r++)
		if (h->count[r] > 0 && !group_acc(c, h, r, c->acc))
			return false;
	batch_start(c, h->has_null);
	for (uint32 r = 0; r < h->ngroups; r++)
	{
		if (h->count[r] == 0 || (c->by_group && !group_kept(c, h, r)))
			continue;
		if (c->nkeys > 0)
			put_key(c, h, r, n);
		group_acc(c, h, r, &c->acc[n * c->spec->naggs]);
		if (++n == SIFT_VEC_LEN)
		{
			merge(c, hist_keys(c, n), n);
			batch_start(c, h->has_null);
			n = 0;
		}
	}
	if (n > 0)
		merge(c, hist_keys(c, n), n);
	for (int j = 0; j < c->spec->naggs; j++)
		if (c->agg[j].a->kind == SAGG_COUNT_DISTINCT)
			sift_f1_hist_merge_dist(c->group, j, h, c->key_text[0], c->kdata, c->by_group ? group_kept : NULL, c);
	return true;
}

static bool
fold_hist(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	SiftSrcHist h;

	return unit_groups(c, rd, src, unit, &h) && fold_groups(c, &h);
}

/* A unit from the rollup of its rows: the tuples the tests keep fold into the groups of their keys */
static bool
fold_rollup(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	SiftSrcHist h;
	int			n = 0;

	if (c->rollup == NULL || !sift_f1_rollup_read(c->rollup, rd, src, unit, &h) || !bind_hist(c, &h))
		return false;
	for (uint32 t = 0; t < h.ngroups; t++)
		if (h.count[t] > 0 && !group_acc(c, &h, t, c->acc))
			return false;
	for (uint32 t = 0; t < h.ngroups; t++)
	{
		if (h.count[t] == 0 || !sift_f1_rollup_kept(c->rollup, t))
			continue;
		sift_f1_rollup_put(c->rollup, t, n);
		group_acc(c, &h, t, &c->acc[n * c->spec->naggs]);
		if (++n == SIFT_VEC_LEN)
		{
			merge(c, c->nkeys > 0 ? sift_f1_rollup_keys(c->rollup, n) : NULL, n);
			n = 0;
		}
	}
	if (n > 0)
		merge(c, c->nkeys > 0 ? sift_f1_rollup_keys(c->rollup, n) : NULL, n);
	return true;
}

/*
 * A unit the test `leaf IS NULL` leaves undecided, from its histogram net of the exceptions it keeps of the leaf, when no other test is undecided (alone); false: it keeps none, or they do not
 * answer the statement, and the unit is read
 */
static bool
fold_except(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int leaf, bool alone)
{
	bool		done;

	if (!alone || c->dist_leaf >= 0 || leaf < 0 || rd->unit_except == NULL || !rd->unit_except(src, unit, leaf))
		return false;
	done = fold_hist(c, rd, src, unit);
	rd->unit_except(src, unit, -1);
	c->stats->grans_preagg_net += done;
	return done;
}

/* ---- the unit ---- */

/* The cells of the unit the zone leaves rows of (v); false: they do not answer the statement */
static bool
fold_cells(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *live, SiftF1Verdict v, int except, bool alone)
{
	if (c->nkeys > 1)
		return fold_rollup(c, rd, src, live);
	if (v == SF1V_SOME)
		return fold_rollup(c, rd, src, live) || fold_except(c, rd, src, live, except, alone);
	return (c->nkeys == 0 && !c->filtered && (c->dist_leaf >= 0 || !c->by_group) ? fold_global(c, rd, src, live) : fold_hist(c, rd, src, live)) ||
		fold_rollup(c, rd, src, live);
}

/* The unit, whose rows the snapshot sees all of, from its zone (pruned) or its metadata; false: it is read */
static bool
fold_unit(SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, const SiftSrcUnit *live)
{
	int			except;
	bool		alone,
				done;
	SiftF1Verdict v;

	MemoryContextReset(c->ucx);
	/* A stored NULL test on a cast can skip evaluation only if the leaf holds every value in the unit. */
	for (int i = c->nprune; i < c->npred; i++)
	{
		SiftSrcUnitAgg z;

		if (!rd->unit_agg(src, live, c->pred[i].leaf, &z) || z.nvals != live->nrow || z.overflow)
			return false;
	}
	if ((v = unit_verdict(c, rd, src, live, &except, &alone)) == SF1V_NONE)
	{
		c->stats->grans_pruned_zone += Max(unit->nsu, 1);
		return true;
	}
	done = fold_cells(c, rd, src, live, v, except, alone);
	c->stats->grans_preagg += done ? Max(unit->nsu, 1) : 0;
	c->stats->grans_preagg_super += done && unit->nsu > 0;
	c->stats->grans_preagg_delta += done && live->nrow < unit->nrow;
	return done;
}

/* The unit keeps exceptions of the leaf of a test `leaf IS NULL` of the statement */
static bool
keeps_except(const SiftF1Cube *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	for (int i = 0; i < c->npred && rd->unit_keeps_except != NULL; i++)
		if (c->pred[i].kind == SF1P_NULL && rd->unit_keeps_except(src, unit, c->pred[i].leaf))
			return true;
	return false;
}

static bool
offer(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	SiftF1Cube *c = arg;
	SiftSrcUnit live = *unit;
	const bool	done = sift_agg_group_takes_cells(c->group) && (live.nrow = rd->unit_rows(src, unit)) >= 0 && fold_unit(c, rd, src, unit, &live);

	c->stats->grans_except_read += !done && keeps_except(c, rd, src, unit);
	return done;
}

/* ---- the statement ---- */

/* COUNT(DISTINCT leaf) g is of the key, or under no key of a leaf whose histogram or key presence gives its values */
static bool
bind_dist(SiftF1Cube *c, CubeAgg *g, const SiftSrcLeaf *l)
{
	if (l->vtype != SCV_CODE && l->vtype != SCV_I32 && l->vtype != SCV_I64)
		return false;
	g->text = l->vtype == SCV_CODE;
	if (c->nkeys > 0)
		return l->id == c->key_leaf[0] && c->cal_key == NULL;
	c->one_dist = c->dist_leaf < 0 || (c->one_dist && c->dist_leaf == l->id);
	if (c->dist_leaf < 0)
	{
		c->dist_leaf = l->id;
		c->dist_agg = g - c->agg;
	}
	return true;
}

/* An attribute of the clause is no column of host (the presence of a key) or an index expression (a path of a document): no column of the heap holds it */
static bool
on_expression(Node *node, Relation host)
{
	const Var  *v = (const Var *) node;

	if (node != NULL && IsA(node, Var))
		return v->varattno < 1 || v->varattno > RelationGetNumberOfAttributes(host) ||
			(host->rd_index != NULL && host->rd_index->indkey.values[v->varattno - 1] == 0);
	return expression_tree_walker(node, on_expression, host);
}

/* The conjuncts of the FILTER of g as tests of one leaf each; false for a clause the groups of a histogram do not decide, or a FILTER of COUNT(DISTINCT) */
static bool
bind_filter(SiftF1Cube *c, Relation host, const SiftSrcLayout *lay, CubeAgg *g)
{
	List	   *clause = list_nth(c->spec->filter, g->a->fclause - 1);
	const List *quals;

	if (g->a->kind == SAGG_COUNT_DISTINCT || on_expression((Node *) clause, host))
		return false;
	quals = sift_srcfold_heap_quals(host, clause);
	g->f = palloc0(Max(list_length(quals), 1) * sizeof(SiftF1Pred));
	foreach_ptr(Node, q, (List *) quals)
		if (!sift_f1_pred_of(host, lay, q, &g->f[g->nf++]))
			return false;
	c->filtered = true;
	return true;
}

static bool
bind_aggs(SiftF1Cube *c, Relation host, const SiftSrcLayout *lay, const bool *sketches)
{
	c->dist_leaf = -1;
	for (int j = 0; j < c->spec->naggs; j++)
	{
		const SiftAggCall *a = &c->spec->agg[j];
		const SiftSrcLeaf *l = a->kind == SAGG_COUNT_STAR ? NULL : sift_f1_att_leaf(lay, a->arg.attno);
		const SiftAggClass cls = sift_agg_class(a->arg.typid);
		CubeAgg    *g = &c->agg[j];

		*g = (CubeAgg) {.a = a,.leaf = l == NULL ? -1 : l->id,.is_float = cls == SAGG_C_F64,.slot = -1,.sketch = a->kind == SAGG_GEN_PG};
		if (g->sketch)
		{
			if (c->nkeys > 0 || !sift_f1_leaf_plain(l) || !sketches[l->id])
				return false;
			continue;
		}
		g->linear = sift_agg_agg_linear(c->spec, a, &g->lin);
		if (a->fclause > 0 && !bind_filter(c, host, lay, g))
			return false;
		if (a->kind != SAGG_COUNT_STAR && (!leaf_measure(l, a) || (cls == SAGG_C_F64) != (l->vtype == SCV_F64) || (cls == SAGG_C_TEXT && l->vtype != SCV_CODE)))
			return false;
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			if (!bind_dist(c, g, l))
				return false;
			continue;
		}
		if ((g->linear && !sift_f1_leaf_int(l)) || ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && cls == SAGG_C_F64))
			return false;
		if (c->nkeys > 0 && l != NULL && l->id == c->key_leaf[0] && a->kind != SAGG_COUNT)
			return false;
		if ((a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_SUM || a->kind == SAGG_AVG) && cls == SAGG_C_TEXT)
			return false;
		if (l != NULL && l->id != c->key_leaf[0])
		{
			int			m = 0;

			while (m < c->need.nmeas && c->need.meas[m].leaf != l->id)
				m++;
			if (m == SIFT_SRC_MAX_MEAS)
				return false;
			c->need.meas[m].leaf = l->id;
			c->need.meas[m].sums |= a->kind == SAGG_SUM || a->kind == SAGG_AVG;
			c->need.meas[m].minmax |= a->kind == SAGG_MIN || a->kind == SAGG_MAX || g->linear;
			c->need.nmeas = Max(c->need.nmeas, m + 1);
		}
	}
	return true;
}

/* The keys as leaves the cubes hold, or the one key as a calendar key */
static bool
bind_keys(SiftF1Cube *c, const SiftSrcLayout *lay, MemoryContext cx)
{
	if (c->nkeys == 1 && !sift_agg_key_cubeable(c->spec, 0))
		return (c->cal_key = sift_f1_cal_key_open(cx, c->spec, lay, &c->key_leaf[0])) != NULL;
	for (int i = 0; i < c->nkeys; i++)
	{
		const SiftAggCol *k = &c->spec->key[i];
		const SiftSrcLeaf *l = sift_f1_att_leaf(lay, k->attno);

		c->key_text[i] = sift_agg_class(k->typid) == SAGG_C_TEXT;
		if (!sift_agg_key_cubeable(c->spec, i) || !sift_f1_leaf_plain(l) || sift_agg_class(k->typid) == SAGG_C_BOOL ||
			(c->key_text[i] ? l->vtype != SCV_CODE : (l->vtype != SCV_I32 && l->vtype != SCV_I64)))
			return false;
		c->key_leaf[i] = l->id;
	}
	return true;
}

/* The tests of the quals of the scan and of the clauses no scan key says (SiftAggSpec.vqual, a text test of a sift_table) */
static bool
bind_preds(SiftF1Cube *c, Relation host, const SiftSrcLayout *lay, const List *quals)
{
	c->nprune = list_length(quals) + c->spec->vqual_prune_n;
	c->pred = palloc0(Max(list_length(quals) + list_length(c->spec->vqual), 1) * sizeof(SiftF1Pred));
	foreach_ptr(Node, q, list_concat_copy(quals, c->spec->vqual))
	{
		SiftF1Pred *pred = &c->pred[c->npred++];

		if (!sift_f1_pred_of(host, lay, q, pred) ||
			(c->npred > c->nprune && pred->kind != SF1P_NULL && pred->kind != SF1P_NOTNULL))
			return false;
	}
	return true;
}

static int
first_filter_leaf(const SiftF1Cube *c)
{
	for (int j = 0; j < c->spec->naggs; j++)
		if (c->agg[j].nf > 0)
			return c->agg[j].f[0].leaf;
	return -1;
}

/* The leaf of the first test the groups of a histogram decide: a NULL test is decided by the NULL count of the zone of a unit (or its exceptions) */
static int
first_test_leaf(const SiftF1Cube *c)
{
	for (int i = 0; i < c->npred; i++)
		if (c->pred[i].kind != SF1P_NULL && c->pred[i].kind != SF1P_NOTNULL)
			return c->pred[i].leaf;
	return c->pred[0].leaf;
}

/* Every FILTER tests the dimension the units are folded from, under no COUNT(DISTINCT) of a statement without a key (whose values come from the zone of the unit) */
static bool
filters_on_hist(const SiftF1Cube *c)
{
	if (c->filtered && c->nkeys == 0 && c->dist_leaf >= 0)
		return false;
	for (int j = 0; j < c->spec->naggs; j++)
		for (int i = 0; i < c->agg[j].nf; i++)
			if (c->agg[j].f[i].leaf != c->hist_leaf)
				return false;
	return true;
}

/*
 * The dimension a unit is folded from: the key, else the leaf of COUNT(DISTINCT), else of the first FILTER, else the leaf of the first test that is no NULL test, whose groups pass it or not. A calendar key, a date
 * key, and the first test of a date or timestamp leaf with no key, may be answered from the calendar cells of a unit too, under no FILTER or COUNT(DISTINCT)
 */
static void
hist_of(SiftF1Cube *c, const SiftSrcLayout *lay, MemoryContext cx)
{
	Oid			t;

	c->hist_leaf = c->nkeys > 0 ? c->key_leaf[0] : c->dist_leaf >= 0 ? c->dist_leaf : c->filtered ? first_filter_leaf(c) : c->npred > 0 ? first_test_leaf(c) : -1;
	c->hist_text = c->hist_leaf >= 0 && lay->leaf[c->hist_leaf].vtype == SCV_CODE;
	t = c->hist_leaf >= 0 && c->hist_leaf < SIFT_SRC_CAL ? lay->leaf[c->hist_leaf].typid : InvalidOid;
	if (c->dist_leaf >= 0 || c->filtered || (c->cal_key == NULL && (c->nkeys > 0 ? t != DATEOID : c->npred == 0 || (t != DATEOID && t != TIMESTAMPOID && t != TIMESTAMPTZOID))))
		return;
	c->cal_type = t;
	c->cell_keep = MemoryContextAlloc(cx, (SIFT_PAGG_CAL_GROUPS + 1) * sizeof(bool));
}

/*
 * The rollup of the rows a unit is folded from when no histogram of one leaf holds the statement (two keys, tests of other leaves), under no FILTER, COUNT(DISTINCT), calendar key or
 * aggregate of a key (whose NULL rows the tuples of other dims do not tell apart)
 */
static void
rollup_of(SiftF1Cube *c, MemoryContext cx)
{
	if (c->filtered || c->dist_leaf >= 0 || c->cal_key != NULL)
		return;
	for (int j = 0; j < c->spec->naggs; j++)
		for (int k = 0; k < c->nkeys; k++)
			if (c->agg[j].leaf == c->key_leaf[k])
				return;
	c->rollup = sift_f1_rollup_open(cx, c->key_leaf, c->key_text, c->nkeys, c->pred, c->npred, &c->need);
}

SiftF1UnitSink *
sift_f1_cube_begin(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx)
{
	const SiftF1ReaderOps *rd;
	const SiftSrcLayout *lay;
	SiftSrcPreagg pa = {0};
	SiftF1Cube *c;

	if (a->emit != NULL || a->star != NULL || a->gate != NULL || a->stats == NULL || a->spec->nkeys > CUBE_KEYS || !sift_agg_spec_cube_aggs(a->spec, true) ||
		(scan != NULL && (scan->keep != NULL || scan->bridge != NULL || scan->ntypes > 0 || scan->tid_range)))
		return NULL;
	rd = sift_f1_reader_of(a->host->rd_index == NULL);
	lay = rd->layout(a->host);
	c = MemoryContextAllocZero(cx, sizeof(SiftF1Cube));
	c->spec = a->spec;
	c->group = a->group;
	c->stats = a->stats;
	c->nkeys = a->spec->nkeys;
	c->key_leaf[0] = -1;
	c->agg = MemoryContextAlloc(cx, a->spec->naggs * sizeof(CubeAgg));
	c->acc = MemoryContextAlloc(cx, (Size) Max(SIFT_VEC_LEN, 1) * a->spec->naggs * sizeof(AggAcc));
	c->kdata = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	c->kvp[0] = &c->kvec;
	c->sink = (SiftF1UnitSink) {.offer = offer,.arg = c};
	c->ucx = sift_mem_allocset_create(cx, "sift f1 cube sketches");
	if (rd->unit_hll != NULL)
		rd->preagg(a->host, &pa);
	if (!bind_keys(c, lay, cx) || !bind_aggs(c, a->host, lay, pa.hll) || !bind_preds(c, a->host, lay, a->quals))
		return NULL;
	hist_of(c, lay, cx);
	rollup_of(c, cx);
	return filters_on_hist(c) && (c->nkeys < 2 || c->rollup != NULL) ? &c->sink : NULL;
}

void
sift_f1_cube_set_group(SiftF1UnitSink *sink, SiftAggGroup *g)
{
	((SiftF1Cube *) sink->arg)->group = g;
}

int
sift_f1_cube_seg_leaf(const SiftF1UnitSink *sink)
{
	const SiftF1Cube *c = sink->arg;

	if (c->hist_leaf < 0 || c->hist_text || c->nkeys > 1 || c->cal_key != NULL || (c->nkeys == 0 && c->dist_leaf >= 0))
		return -1;
	for (int i = 0; i < c->npred; i++)
		if (c->pred[i].leaf != c->hist_leaf)
			return -1;
	return c->hist_leaf;
}

bool
sift_f1_cube_fold_seg(SiftF1UnitSink *sink, const SiftSrcHist *h)
{
	SiftF1Cube *c = sink->arg;

	if (!sift_agg_group_takes_cells(c->group))
		return false;
	c->by_group = c->npred > 0;
	return fold_groups(c, h);
}

static bool
covers_measures(const SiftSrcRollupNeed *need, const int *measures, int nmeasures)
{
	for (int i = 0; i < need->nmeas; i++)
	{
		int			m = 0;

		while (m < nmeasures && measures[m] != need->meas[i].leaf)
			m++;
		if (m == nmeasures || need->meas[i].minmax)
			return false;
	}
	return !need->all;
}

static bool
rows_rollup_holds(const SiftF1Cube *c, const SiftSrcPreagg *pa)
{
	for (int r = 0; r < pa->nrollups; r++)
	{
		bool		all = pa->rollup[r].list < 0 && covers_measures(&c->need, pa->rollup[r].meas, pa->rollup[r].nmeas);

		for (int i = 0; all && i < c->nkeys + c->npred; i++)
		{
			const int	leaf = i < c->nkeys ? c->key_leaf[i] : c->pred[i - c->nkeys].leaf;
			bool		dim = false;

			for (int d = 0; d < pa->rollup[r].ndims; d++)
				dim |= pa->rollup[r].dim[d] == leaf;
			all = dim;
		}
		if (all)
			return true;
	}
	return false;
}

double
sift_f1_rollup_coverage(const SiftF1UnitSink *sink, const SiftSrcPreagg *pa, Relation index)
{
	const SiftF1Cube *c = sink->arg;
	bool		needs_rollup = c->nkeys > 1;

	for (int i = 0; !needs_rollup && i < c->npred; i++)
		needs_rollup = c->pred[i].leaf != c->hist_leaf;
	if (!needs_rollup || c->rollup == NULL || !rows_rollup_holds(c, pa))
		return 0.0;

	const SiftColPreStats *pre = sift_col_pre_stats(index, false);

	return Min(pre->rows / Max(pre->units, 1.0), 1.0);
}
