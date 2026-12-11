/*
 * col/f2/cluster.c - sift.col_clustering for format major 2 indexes (col/f2/f2.h).
 */
#include "postgres.h"

#include "access/relation.h"
#include "funcapi.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/cluster.h"
#include "col/f2/f2.h"
#include "col/f2/part/pin_scan.h"
#include "core/catname.h"
#include "core/f2/inspect.h"
#include "core/inspect.h"
#include "core/worker.h"

typedef struct ClustPart
{
	SiftPartDesc desc;
	uint32		part_id;
	uint32		ngranules;
} ClustPart;

typedef struct ClustParts
{
	MemoryContext cx;
	ClustPart  *items;
	int			nparts;
	int			cap;
	int64		units;
} ClustParts;

static bool
collect_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tail pg_attribute_unused(), const SiftPartDesc *pd, int np, void *arg)
{
	ClustParts *cp = arg;
	MemoryContext old = MemoryContextSwitchTo(cp->cx);

	for (int p = 0; p < np; p++)
	{
		SiftPart   *part;

		if (pd[p].ext_flags & SIFT_PART_EXT_REMOTE)
			continue;
		part = sift_part_open_desc(rel, &pd[p], (uint32) e->part_id);
		if (cp->nparts == cp->cap)
		{
			cp->cap = Max(cp->cap * 2, 16);
			cp->items = cp->items == NULL ? palloc(cp->cap * sizeof(ClustPart)) : repalloc(cp->items, cp->cap * sizeof(ClustPart));
		}
		cp->items[cp->nparts++] = (ClustPart) {.desc = pd[p],.part_id = (uint32) e->part_id,.ngranules = part->hdr.ngranules};
		cp->units += part->hdr.ngranules;
	}
	MemoryContextSwitchTo(old);
	return true;
}

Datum
sift_f2_col_clustering(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Oid			relid = PG_GETARG_OID(0);
	double		width = PG_GETARG_FLOAT8(1) / 100.0;
	Relation	index;
	const SiftColSchema *sc;
	ClustParts	cp = {.cx = CurrentMemoryContext};
	SiftClusterZone *za;

	if (width < 0 || width > 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("width_pct must be between 0 and 100")));
	sift_inspect_expect(relid, "sift_col", NULL);
	index = sift_try_open_index(relid, AccessShareLock);
	if (index == NULL)
		sift_rel_missing(relid);
	sift_check_inspect(RelationGetRelid(index));
	sift_inspect_require_ready(index);
	InitMaterializedSRF(fcinfo, 0);

	sc = sift_col_rel(index)->schema;
	(void) sift_f2_inspect_partitions(index, true, collect_partition, &cp);

	za = cp.units > 0 ? palloc(cp.units * sizeof(SiftClusterZone)) : NULL;
	for (int c = 0; c < sc->ncols; c++)
	{
		const SiftColDef *def = &sc->cols[c];
		bool		scored = def->store == SIFT_COLS_INT && def->kind == SIFT_COLK_SCALAR && def->lane == 0 && cp.units > 0;
		SiftLeafClust lc = {0};

		if (scored)
		{
			int64		n = 0,
						nbad = 0;

			for (int p = 0; p < cp.nparts; p++)
			{
				SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(index, &cp.items[p].desc, cp.items[p].part_id));
				const SiftZone *zones = sift_f2_pin_zones(index, pin, c);
				int			nexc;
				const SiftVariantExcSummary *exc = sift_f2_pin_exc(index, pin, &nexc);
				const SiftGranuleDesc *gdir = pin->gdir;

				if (zones == NULL)
					nbad += cp.items[p].ngranules;
				else
					for (uint32 g = 0; g < cp.items[p].ngranules; g++)
					{
						if (sift_f2_exc_has(exc, nexc, g, c))
							nbad++;
						else if (sift_zone_has_int_range(&zones[g]) && zones[g].nnull < gdir[g].nrows)
							za[n++] = (SiftClusterZone) {gdir[g].tid_min, (double) zones[g].min, (double) zones[g].max};
					}
				sift_f2_pin_unhold(pin);
			}
			sift_col_leaf_clustering(za, n, nbad, width, &lc);
		}
		sift_col_emit_clustering_row(rsi, index, c, def, cp.units, &lc, scored);
	}
	if (za != NULL)
		pfree(za);
	if (cp.items != NULL)
		pfree(cp.items);
	index_close(index, AccessShareLock);
	return (Datum) 0;
}
