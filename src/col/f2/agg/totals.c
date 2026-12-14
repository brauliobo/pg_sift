/*
 * col/f2/agg/totals.c - Sift Aggregate consumption of SEC_AGG_TOTALS (0x0216) for whole-part and whole-granule SUM/AVG/COUNT/MIN/MAX.
 */
/* check-memory: allow-allocs per-scan arrays follow the aggregates of one statement; per-part cache resets on each part */
#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_type_d.h"
#include "utils/memutils.h"

#include "agg/group/int.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/totals.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/part/pin_scan.h"
#include "core/memtrack.h"

typedef struct TotalsLeafBind
{
	const SiftAggTotalsCol *col;
	const SiftGranSum *sums;
	SiftZone   *zones;
	int16		phys;
} TotalsLeafBind;

struct SiftAggTotals
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	const int  *first;
	SiftAggVet *vet;
	AggVisMap  *vis;
	SiftAggScanStats *stats;

	int			nleaf;
	int		   *leaf;			/* distinct today-schema leaves referenced by spec */
	int		   *at;				/* aggregate j -> index in leaf[], -1 for COUNT(*) */
	uint8	   *want_kind;		/* expected SiftAggTotalsKind per distinct leaf */
	int32	   *want_scale;		/* expected scale per distinct leaf */
	AggAcc	   *accs;			/* scratch AggAcc[spec->naggs] */

	MemoryContext pcx;			/* reset per part */
	uint64		bound_gen;
	bool		bound;
	bool		usable;
	TotalsLeafBind *bind;		/* [nleaf] */
	SiftVariantExcSummary *exc;
	int			nexc;
};

static bool
agg_eligible(const SiftAggCall *a, uint8 *kind_out, int32 *scale_out)
{
	const SiftAggCol *c = &a->arg;

	if (a->fclause != 0 || a->nxcols != 0)
		return false;
	if (a->kind == SAGG_COUNT_STAR)
		return true;
	if (c->derive != 0 || c->jleaf != 0 || c->attno <= 0)
		return false;
	if (a->kind == SAGG_COUNT || a->kind == SAGG_SUM || a->kind == SAGG_AVG ||
		a->kind == SAGG_MIN || a->kind == SAGG_MAX)
	{
		if ((c->typid == INT2OID || c->typid == INT4OID || c->typid == INT8OID) && c->scale == 0)
		{
			*kind_out = SIFT_AGGTOT_INT;
			*scale_out = 0;
			return true;
		}
		if (c->typid == NUMERICOID && c->scale >= 0)
		{
			*kind_out = SIFT_AGGTOT_NUM64;
			*scale_out = c->scale;
			return true;
		}
	}
	if ((a->kind == SAGG_COUNT || a->kind == SAGG_MIN || a->kind == SAGG_MAX) &&
		(c->typid == DATEOID || c->typid == TIMESTAMPOID || c->typid == TIMESTAMPTZOID) && c->scale == 0)
	{
		*kind_out = SIFT_AGGTOT_INT;
		*scale_out = 0;
		return true;
	}
	return false;
}

static bool
spec_eligible(const SiftAggSpec *spec)
{
	sift_phase_visit(sift_resource_id(col_agg_totals, spec_eligible_visits, count));
	if (spec->naggs <= 0 || spec->vqual != NIL || spec->nkeys != 0 || spec->nsets != 0 ||
		spec->nbins != 0 || spec->nfilters != 0 || spec->nderive != 0 || spec->affine ||
		spec->ext != NULL || spec->scope_weights != NULL)
		return false;
	for (int j = 0; j < spec->naggs; j++)
	{
		uint8		kind = 0;
		int32		scale = 0;

		if (!agg_eligible(&spec->agg[j], &kind, &scale))
			return false;
	}
	return true;
}

static bool
def_plain_totals(const SiftColDef *d, uint8 want_kind, int32 want_scale)
{
	if (d->parent >= 0 || d->lane != 0 || sift_col_def_is_wide(d) ||
		(d->flags & SIFT_COLD_LOSSY) || (d->path != NULL && d->path[0] != '\0') ||
		d->store != SIFT_COLS_INT)
		return false;
	if (want_kind == SIFT_AGGTOT_NUM64)
		return d->type == SIFT_COLT_NUMERIC && d->scale == want_scale;
	return d->type != SIFT_COLT_NUMERIC && d->scale == 0;
}

SiftAggTotals *
sift_agg_totals_begin(const SiftAggSpec *spec, SiftAggGroup *g, const int *first,
					  SiftAggVet *vet, AggVisMap *vis, SiftAggScanStats *stats)
{
	SiftAggTotals *t;

	sift_phase_visit(sift_resource_id(col_agg_totals, totals_begin_visits, count));
	if (!spec_eligible(spec))
		return NULL;
	t = palloc0(sizeof(*t));
	*t = (SiftAggTotals) {
		.spec = spec, .group = g, .first = first, .vet = vet, .vis = vis, .stats = stats,
		.leaf = palloc(spec->naggs * sizeof(int)),
		.at = palloc(spec->naggs * sizeof(int)),
		.want_kind = palloc(spec->naggs * sizeof(uint8)),
		.want_scale = palloc(spec->naggs * sizeof(int32)),
		.accs = palloc(spec->naggs * sizeof(AggAcc))
	};
	for (int j = 0; j < spec->naggs; j++)
	{
		uint8		kind = 0;
		int32		scale = 0;
		int			lf;
		int			k = 0;

		(void) agg_eligible(&spec->agg[j], &kind, &scale);
		if (spec->agg[j].kind == SAGG_COUNT_STAR)
		{
			t->at[j] = -1;
			continue;
		}
		lf = first[spec->agg[j].arg.attno];
		if (lf < 0)
		{
			sift_agg_totals_end(t);
			return NULL;
		}
		while (k < t->nleaf && t->leaf[k] != lf)
			k++;
		if (k == t->nleaf)
		{
			t->leaf[t->nleaf] = lf;
			t->want_kind[t->nleaf] = kind;
			t->want_scale[t->nleaf] = scale;
			t->nleaf++;
		}
		else if (t->want_kind[k] != kind || t->want_scale[k] != scale)
		{
			sift_agg_totals_end(t);
			return NULL;
		}
		t->at[j] = k;
	}
	t->bind = palloc0(Max(t->nleaf, 1) * sizeof(TotalsLeafBind));
	t->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg totals part");
	return t;
}

void
sift_agg_totals_set_group(SiftAggTotals *t, SiftAggGroup *g)
{
	if (t != NULL)
		t->group = g;
}

static bool
granule_visible(const SiftAggTotals *t, const SiftF2GranOffer *o)
{
	if (o->vis == SIFT_GVIS_HEAP)
		return t->vet != NULL && t->vis != NULL && sift_agg_preagg_rows_known(t->vet, t->vis, o);
	if (o->vis == SIFT_GVIS_SETTLED)
		return true;
	return false;
}

static bool
bind_part(SiftAggTotals *t, const SiftF2GranOffer *o)
{
	MemoryContext old;
	uint64		sec_len = 0;
	const void *sec;
	const SiftAggTotalsHdr *hdr;
	const SiftAggTotalsCol *cols;
	const SiftSecDirEntry *zs;
	const uint32 ng = o->part->hdr.ngranules;

	sift_phase_visit(sift_resource_id(col_agg_totals, bind_part_visits, count));
	MemoryContextReset(t->pcx);
	t->bound = true;
	t->bound_gen = o->desc->part_gen;
	t->usable = false;
	t->exc = NULL;
	t->nexc = 0;
	if (ng == 0 || !(o->desc->section_flags & SIFT_PART_DESC_AGG_TOTALS))
		return false;
	old = MemoryContextSwitchTo(t->pcx);
	sec = sift_part_read_section(o->rel, o->part, SEC_AGG_TOTALS, &sec_len);
	if (sec == NULL || !sift_agg_totals_validate(sec, sec_len, ng, &hdr, &cols))
	{
		MemoryContextSwitchTo(old);
		return false;
	}
	zs = t->nleaf > 0 ? sift_part_section(o->part, SEC_ZONES) : NULL;
	if (t->nleaf > 0 && (zs == NULL || zs->len != (uint64) o->part->hdr.ncols * ng * sizeof(SiftZone)))
	{
		MemoryContextSwitchTo(old);
		return false;
	}
	for (int k = 0; k < t->nleaf; k++)
	{
		const int	today = t->leaf[k];
		const int	phys = sift_f2_offer_leaf(o, today);
		const SiftAggTotalsCol *col;
		const SiftGranSum *sums;
		SiftZone   *zbuf;
		const uint64 zoff = (uint64) phys * ng * sizeof(SiftZone);
		const uint64 zlen = (uint64) ng * sizeof(SiftZone);

		if (phys < 0 || phys >= (int) o->part->hdr.ncols ||
			!def_plain_totals(&o->schema->cols[today], t->want_kind[k], t->want_scale[k]))
		{
			MemoryContextSwitchTo(old);
			return false;
		}
		col = sift_agg_totals_find(hdr, cols, (uint16) phys);
		if (col == NULL || col->kind != t->want_kind[k] || col->scale != t->want_scale[k] ||
			(col->flags & SIFT_AGGTOT_F_OVERFLOW))
		{
			MemoryContextSwitchTo(old);
			return false;
		}
		sums = sift_agg_totals_col_sums(sec, sec_len, hdr, col);
		if (sums == NULL)
		{
			MemoryContextSwitchTo(old);
			return false;
		}
		/* check-memory: allow one leaf's SiftZone array for the current part (reset on next part) */
		zbuf = MemoryContextAllocHuge(t->pcx, (Size) zlen);
		sift_part_read_section_bytes(o->rel, o->part, zs, zoff, zlen, zbuf);
		t->bind[k] = (TotalsLeafBind) {.col = col,.sums = sums,.zones = zbuf,.phys = (int16) phys};
	}
	if (t->nleaf > 0 && (o->desc->section_flags & SIFT_PART_DESC_VARIANT_EXC))
	{
		uint64		elen = 0;
		void	   *ep = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &elen);

		if (ep != NULL && elen % sizeof(SiftVariantExcSummary) == 0)
		{
			t->exc = (SiftVariantExcSummary *) ep;
			t->nexc = (int) (elen / sizeof(SiftVariantExcSummary));
		}
	}
	MemoryContextSwitchTo(old);
	t->usable = true;
	return true;
}

bool
sift_agg_totals_try_granule(SiftAggTotals *t, const SiftF2GranOffer *o)
{
	const SiftAggSpec *spec;
	const uint32 nrows = o->gd->nrows;

	sift_phase_visit(sift_resource_id(col_agg_totals, try_granule_visits, count));
	if (t == NULL || t->group == NULL || !sift_agg_group_takes_cells(t->group))
		return false;
	if (!(o->desc->section_flags & SIFT_PART_DESC_AGG_TOTALS))
		return false;
	/* Fall back cleanly to granule decode whenever DV / pending delete / col_delta / residual predicates touch this granule */
	if (o->dead != NULL || o->pend_hit || o->patch != NULL)
		return false;
	for (int k = 0; k < o->npreds; k++)
		if (!o->decided[k])
			return false;
	if (!granule_visible(t, o))
		return false;
	if (!t->bound || t->bound_gen != o->desc->part_gen)
		(void) bind_part(t, o);
	if (!t->usable)
		return false;
	/* Reject granules with variant/numeric exceptions or missing zone bounds */
	for (int k = 0; k < t->nleaf; k++)
	{
		const TotalsLeafBind *b = &t->bind[k];
		const SiftZone *z = &b->zones[o->g];

		if (t->nexc > 0 && sift_f2_exc_has(t->exc, t->nexc, o->g, b->phys))
			return false;
		if (z->nnull > nrows)
			return false;
		if (z->nnull < nrows && (z->flags & SIFT_ZONE_NONE))
			return false;
	}
	spec = t->spec;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		AggAcc		acc = {0};

		if (a->kind == SAGG_COUNT_STAR)
			acc.n = (int64) nrows;
		else
		{
			const TotalsLeafBind *b = &t->bind[t->at[j]];
			const SiftZone *z = &b->zones[o->g];
			const uint32 nn = nrows - z->nnull;

			acc.n = (int64) nn;
			if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
				acc_set_i128(&acc, (SiftI128) {.lo = b->sums[o->g].lo,.hi = b->sums[o->g].hi});
			else if (a->kind == SAGG_MIN)
				acc.v0 = (uint64) z->min;
			else if (a->kind == SAGG_MAX)
				acc.v0 = (uint64) z->max;
		}
		t->accs[j] = acc;
	}
	if (nrows > 0 || !spec->constant_groups)
		sift_agg_group_merge_cells(t->group, NULL, t->accs, 1);
	if (t->stats != NULL)
		t->stats->rows += nrows;
	return true;
}

void
sift_agg_totals_end(SiftAggTotals *t)
{
	if (t == NULL)
		return;
	if (t->pcx != NULL)
		MemoryContextDelete(t->pcx);
	pfree(t->leaf);
	pfree(t->at);
	pfree(t->want_kind);
	pfree(t->want_scale);
	pfree(t->accs);
	if (t->bind != NULL)
		pfree(t->bind);
	pfree(t);
}
