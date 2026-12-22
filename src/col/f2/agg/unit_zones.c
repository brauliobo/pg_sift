/*
 * col/f2/agg/unit_zones.c - the zones of a column in the units of a parallel plan of an index of format major 2 (SiftStoreParOps.zones): the granule zones its parts keep (SEC_ZONES), widened by the
 * values the column deltas the snapshot sees put in the granule since. The rows of an L0 slab, of a granule with exceptions of the leaf or a patch of another kind, and of a part of another schema
 * have no zone to go by.
 */
#include "postgres.h"

#include "col/am.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/col_delta/idx.h"
#include "core/f2/col_delta_anchor.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/col_delta.h"

static SiftUnitZone
granule_zone(const SiftZone *z, uint32 rows, bool exc)
{
	SiftUnitZone u = {.rows = rows,.nnull = z != NULL ? Min(z->nnull, rows) : 0};

	u.exact = z != NULL && !exc && (sift_zone_has_int_range(z) || u.nnull == rows);
	u.vals = u.exact && u.nnull < rows;
	u.min = u.vals ? z->min : 0;
	u.max = u.vals ? z->max : 0;
	return u;
}

/* The patches of the leaf in a granule: a patched row holds the patch's value, which the zone written before it does not bound: a loose row of the unit, or a NULL */
static void
patch_zone(const SiftColDeltaGranMap *gm, int leaf, SiftUnitZone *u)
{
	for (uint32 k = 0; k < gm->npatches && u->exact; k++)
	{
		const SiftColDeltaPatch *p = &gm->patches[k];

		if (p->attnum - 1 != leaf)
			continue;
		if (p->flags & SIFT_CDCOL_IS_NULL)
		{
			u->nnull = Min(u->nnull + 1, u->rows - u->loose);
			continue;
		}
		u->exact = SIFT_CDCOL_KIND(p->flags) == SIFT_CELL_INT && !(p->flags & SIFT_CDCOL_KEY_ABSENT);
		u->lmin = u->loose > 0 ? Min(u->lmin, p->val.i) : p->val.i;
		u->lmax = u->loose > 0 ? Max(u->lmax, p->val.i) : p->val.i;
		u->loose = Min(u->loose + 1, u->rows);
		u->nnull = Min(u->nnull, u->rows - u->loose);
	}
}

/* The column deltas of the part the snapshot sees, granule by granule */
static void
patch_zones(Relation index, const SiftParPartRef *ref, const SiftF2PartPin *pin, int leaf, Snapshot snap, SiftUnitZone *out)
{
	const SiftPartitionEntry e = sift_par_part_entry(ref);
	const SiftPartTailView tv = sift_par_part_tail_view(ref);
	SiftXidCache xc;
	SiftDeltaReader reader = {.snapshot = snap};
	const SiftColDeltaGranMap *gm;

	sift_xid_cache_init(&xc, snap);
	sift_f2_delta_ops.open(&reader, &(SiftDeltaPart) {index, &e, &tv, ref->manifest_ver, pin->part, &xc, NULL});
	while ((gm = sift_f2_delta_ops.next(&reader)) != NULL)
		if (gm->granule_id >= ref->g_base && gm->granule_id < ref->g_base + ref->hdr.ngranules)
			patch_zone(gm, leaf, &out[gm->granule_id - ref->g_base]);
	sift_f2_delta_ops.close(&reader);
}

static void
part_zones(Relation index, const SiftParPartRef *ref, int leaf, Snapshot snap, SiftUnitZone *out)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(index, &ref->desc, (uint32) ref->part_id));
	const SiftZone *z = pin->col_map != NULL ? NULL : sift_f2_pin_zones(index, pin, leaf);
	int			nexc;
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(index, pin, &nexc);

	for (uint32 i = 0; i < ref->hdr.ngranules; i++)
	{
		const uint32 g = ref->g_base + i;

		out[i] = granule_zone(z != NULL ? &z[g] : NULL, pin->gdir[g].nrows, sift_f2_exc_has(exc, nexc, g, leaf));
	}
	if (z != NULL && (ref->entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA))
		patch_zones(index, ref, pin, leaf, snap, out);
	sift_f2_pin_unhold(pin);
}

bool
sift_agg_scan_zones(SiftAggScan *s, const SiftParPlan *plan, AttrNumber attno, SiftUnitZone *out)
{
	const AggScan *v = s;
	const SiftColRel *rel;
	int			leaf;

	if (v->scan == NULL)
		return false;
	rel = sift_col_rel(v->host);
	if (attno <= 0 || attno > rel->natts)
		return false;
	leaf = rel->first[attno];
	if (leaf < 0 || rel->schema->cols[leaf].store != SIFT_COLS_INT)
		return false;
	for (uint32 i = 0; i < plan->nrefs; i++)
	{
		const SiftParPartRef *ref = &((const SiftParPartRef *) plan->refs)[i];

		if (ref->hdr.flags & SIFT_PAR_PART_L0_SLAB)
			*out = (SiftUnitZone) {.rows = (uint32) Min(sift_l0_slab_rows(v->host, ref->part_id, ref->l0_head), PG_UINT32_MAX)};
		else
			part_zones(v->host, ref, leaf, v->scan->xs_snapshot, out);
		out += ref->hdr.ngranules;
	}
	return true;
}
