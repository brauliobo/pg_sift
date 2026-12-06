/*
 * agg/par/tseries_run.c - the time-bucket aggregation on the compute threads (agg/par/tseries_run.h): the shape of the statement, what a thread does with a granule of the window, and the
 * groups the leader folds into the statement's.
 */
#include "postgres.h"

#include "agg/par/tseries.h"
#include "agg/par/tseries_run.h"
#include "agg/datum.h"
#include "core/limits.h"

#define SCRATCH_BYTES	(2u << 20)

typedef struct TsRun
{
	const SiftAggSpec *spec;
	SiftAggGroup *g;
	SiftTsShape sh;
	int			nleaves;
	int			leaf[SIFT_TS_LEAVES_MAX];
} TsRun;

/* ---- the shape of the statement ---- */

static bool
plain_col(const SiftAggCol *c)
{
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && c->jleaf == 0 && c->scale == 0 && c->attno > 0;
}

static int
add_leaf(TsRun *t, const int *first, const SiftAggCol *c)
{
	const int	leaf = first != NULL ? first[c->attno] : 0;

	for (int i = 0; i < t->nleaves; i++)
		if (t->leaf[i] == leaf)
			return i;
	if (t->nleaves >= SIFT_TS_LEAVES_MAX)
		return -1;
	t->leaf[t->nleaves] = leaf;
	return t->nleaves++;
}

static bool
keys_of(const SiftAggSpec *sp, const int *first, TsRun *t)
{
	SiftTsShape *sh = &t->sh;

	if (sp->nkeys < 1 || sp->nkeys > sift_limit(par_group_keys, SIFT_PAR_GROUP_MAX_KEYS))
		return false;
	sh->nk = sp->nkeys;
	for (int i = 0; i < sp->nkeys; i++)
	{
		const SiftAggCol *c = &sp->key[i];
		const SiftAggClass cls = sift_agg_class(c->typid);
		int			at;

		if (!plain_col(c) || !(cls == SAGG_C_I32 || cls == SAGG_C_I64) || sift_agg_key_generic(sp, c) || (at = add_leaf(t, first, c)) < 0)
			return false;
		sh->key[i].at = at;
	}
	for (int b = 0; b < sp->nbins; b++)
	{
		SiftTsKey  *k = &sh->key[sp->bin[b].key];

		k->binned = true;
		k->bin = (SiftDateBin) {.stride_us = sp->bin[b].stride_us,.origin = sp->bin[b].origin,.stride_status = sp->bin[b].status};
	}
	return true;
}

static bool
aggs_of(const SiftAggSpec *sp, const int *first, TsRun *t)
{
	SiftTsShape *sh = &t->sh;

	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		int			at;

		if (a->fclause != 0 || a->nxcols != 0)
			return false;
		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (!plain_col(&a->arg))
			return false;
		if (a->kind == SAGG_COUNT)
		{
			if (sh->ncount >= sift_limit(par_group_sums, SIFT_PAR_GROUP_MAX_SUM) || (at = add_leaf(t, first, &a->arg)) < 0)
				return false;
			sh->count_at[sh->ncount++] = at;
			continue;
		}
		if ((a->kind != SAGG_SUM && a->kind != SAGG_AVG) || (a->arg.typid != INT2OID && a->arg.typid != INT4OID) ||
			sh->nsum >= sift_limit(par_group_sums, SIFT_PAR_GROUP_MAX_SUM) || (at = add_leaf(t, first, &a->arg)) < 0)
			return false;
		sh->sum_at[sh->nsum++] = at;
	}
	return true;
}

static bool
shape_of(const SiftAggSpec *sp, const int *first, TsRun *t)
{
	*t = (TsRun) {.spec = sp};
	if (sp->is_table || sp->nparts != 0 || sp->ext != NULL || sp->rows || sp->nsets != 0 || sp->nbins < 1 || sp->nderive != 0 || sp->nfcols != 0 || sp->nfilters != 0 || sp->lock_k != 0 ||
		sp->affine || sp->jsonqual != NIL || sp->vqual != NIL || OidIsValid(sp->text_indexoid) || sp->naggs < 1 || sp->naggs > SIFT_PAR_WORD_AGGS || sp->topk != 0)
		return false;
	if (!keys_of(sp, first, t) || !aggs_of(sp, first, t))
		return false;
	t->sh.ncols = t->nleaves;
	t->sh.gs = (SiftParGroupSpec) {.nk = t->sh.nk,.nsum = t->sh.nsum};
	return true;
}

bool
sift_agg_tseries_wanted(const SiftAggSpec *spec)
{
	TsRun		t;

	return shape_of(spec, NULL, &t);
}

/* ---- a thread ---- */

static bool
ts_fill(void *arg, int worker, const SiftPinSlot *sl, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	const TsRun *t = arg;
	ColView		cv[SIFT_TS_LEAVES_MAX];
	SiftParCol	col[SIFT_TS_LEAVES_MAX];
	uint64	   *active;
	uint32		nact;

	if (!sift_agg_pin_slot_cols(sl, scratch, err, t->leaf, t->nleaves, NULL, cv, &active, &nact))
		return false;
	if (nact == 0)
		return true;
	for (int i = 0; i < t->nleaves; i++)
		col[i] = (SiftParCol) {.v = cv[i].i,.isnull = cv[i].isnull};
	return sift_tseries_batch(&t->sh, col, active, nact, sift_pin_slot_nrows(sl), scratch, err, out);
}

/* ---- the leader ---- */

static void
ts_fold(void *arg, const SiftParGroupRow *row)
{
	const TsRun *t = arg;
	int64		key[SIFT_AGG_MAX_KEYS] = {0};
	uint64		nulls = 0;

	for (int i = 0; i < t->sh.nk; i++)
		nulls |= (uint64) !sift_tseries_key_value(row->key[i], &key[i]) << i;
	sift_agg_pin_fold_row(t->g, t->spec, row, key, NULL, nulls, NULL);
}

SiftAggPinRun *
sift_agg_tseries_begin(const SiftAggSpec *spec, SiftAggGroup *g, SiftAggScanStats *stats, const int *first, Relation index, Snapshot snap, SiftPinPartOk part_ok, void *part_arg)
{
	TsRun	   *t = palloc(sizeof(TsRun));
	SiftAggPinDesc d;

	if (!shape_of(spec, first, t))
	{
		pfree(t);
		return NULL;
	}
	t->g = g;
	d = (SiftAggPinDesc) {.name = "tseries",.gs = t->sh.gs,.leaf = t->leaf,.nleaves = t->nleaves,.scratch_bytes = SCRATCH_BYTES,.fill = ts_fill,.fold = ts_fold,.arg = t,.bulk = g};
	return sift_agg_pinrun_new(&d, spec, stats, index, snap, part_ok, part_arg);
}
