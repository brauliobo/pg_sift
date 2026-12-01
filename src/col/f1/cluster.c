/*
 * col/f1/cluster.c - sift.col_clustering for format major 1: how well the rows of a sift_col index are ordered for its zone maps.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "catalog/pg_statistic.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/f1/am.h"
#include "col/cluster.h"
#include "col/pg.h"
#include "col/f1/seg/seg.h"

/* sift.cluster_advice: read by the SQL function sift.cluster_advice() through current_setting */
bool		sift_cluster_advice = true;

static void
leaf_clustering(SiftColSegment **seg, int nseg, int c, int64 units, double width, SiftLeafClust *o)
{
	SiftClusterZone *za = palloc(units * sizeof(SiftClusterZone));
	int64		n = 0,
				nbad = 0;

	for (int s = 0; s < nseg; s++)
		for (uint32 u = 0; u < seg[s]->nsb; u++)
		{
			SiftCZone	z;

			sift_cseg_zone(seg[s], c, u, &z);
			if (z.flags & SIFT_COLZ_OVERFLOW)
				nbad++;
			else if (z.nnull < z.nvals)
				za[n++] = (SiftClusterZone) {seg[s]->sbdir[u].id, (double) z.min, (double) z.max};
		}
	sift_col_leaf_clustering(za, n, nbad, width, o);
	pfree(za);
}

/* Units an equality on the integer leaf c reads on average over the units of the segments (1 when the leaf is sorted across them); false when no unit has a usable zone */
bool
sift_col_zone_point(SiftColSegment **seg, int nseg, int c, int64 units, double *point)
{
	SiftLeafClust lc;

	leaf_clustering(seg, nseg, c, units, 0.01, &lc);
	if (!lc.has_range)
		return false;
	*point = lc.point;
	return true;
}

Datum
sift_col_f1_clustering(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	double		width = PG_GETARG_FLOAT8(1) / 100.0;
	const SiftColSchema *sc;
	SiftDirSnapshot *dir;
	SiftColSegment **seg;
	int			nseg = 0;
	int64		units = 0;

	if (width < 0 || width > 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("width_pct must be between 0 and 100")));
	InitMaterializedSRF(fcinfo, 0);
	sc = sift_col_rel(index)->schema;
	dir = sift_col_dir_read(index, false);
	seg = palloc(Max(dir->nsegs, 1) * sizeof(SiftColSegment *));
	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
			seg[nseg++] = sift_cseg_open(index, &dir->segs[i], CurrentMemoryContext);
	for (int s = 0; s < nseg; s++)
		units += seg[s]->nsb;

	for (int c = 0; c < sc->ncols; c++)
	{
		const SiftColDef *def = &sc->cols[c];
		bool		scored = def->store == SIFT_COLS_INT && def->kind == SIFT_COLK_SCALAR && def->lane == 0 && units > 0;
		SiftLeafClust lc = {0};

		if (scored)
			leaf_clustering(seg, nseg, c, units, width, &lc);
		sift_col_emit_clustering_row(rsi, index, c, def, units, &lc, scored);
	}
	for (int s = 0; s < nseg; s++)
		sift_cseg_close(seg[s]);
	index_close(index, AccessShareLock);
	return (Datum) 0;
}

/* the rows a value of the heap column of a leaf has, from the statistics of the column (ANALYZE): 0 when they say nothing */
double
sift_col_leaf_rows_per_value(Relation index, const SiftColDef *def, double rows)
{
	AttrNumber	att = index->rd_index->indkey.values[def->attno - 1];
	HeapTuple	tp;
	double		nd;

	if (att == 0 || (tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(index->rd_index->indrelid), Int16GetDatum(att), BoolGetDatum(false))) == NULL)
		return 0;
	nd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
	ReleaseSysCache(tp);
	if (nd < 0)
		nd = -nd * rows;
	return nd > 0 ? rows / nd : 0;
}

/*
 * The key a workload looks rows up by (a leaf of point_tid_columns or key_columns that is not unique) whose equality reads many units, when no
 * other leaf is ordered by the table: key_cut then keeps the key ordered through writes and merges and widens nothing. The same rule as the key_cut note of
 * sift.cluster_advice(). Returns the name of the leaf, or NULL.
 */
char *
sift_col_key_cut_note(Relation index)
{
	const SiftColRel *rel;
	const SiftColSchema *sc;
	SiftDirSnapshot *dir;
	SiftColSegment **seg;
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col key_cut report", ALLOCSET_DEFAULT_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	int			nseg = 0;
	int64		units = 0;
	int			key = -1;
	SiftLeafClust kc = {0};
	double		rows = 0;
	bool		competing = false;
	char	   *found = NULL;

	if (!sift_cluster_advice || !sift_col_options(index)->cluster_advice || sift_col_key_cut(sift_col_rel(index)))
		goto done;
	rel = sift_col_rel_private(index, cx);	/* the loops read catalogs, which reload the cached state */
	sc = rel->schema;
	dir = sift_col_dir_read(index, false);
	seg = palloc(Max(dir->nsegs, 1) * sizeof(SiftColSegment *));
	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
		{
			seg[nseg] = sift_cseg_open(index, &dir->segs[i], cx);
			units += seg[nseg]->nsb;
			rows += dir->segs[i].ndocs;
			nseg++;
		}
	if (units < 16)
		goto close;
	for (int c = 0; c < sc->ncols; c++)
	{
		const SiftColDef *def = &sc->cols[c];
		SiftLeafClust lc;

		if (def->store != SIFT_COLS_INT || def->kind != SIFT_COLK_SCALAR || def->lane != 0 ||
			!(rel->f1->pagg.point_tid[c] || rel->f1->pagg.pres[c] || rel->f1->pagg.set[c]))
			continue;
		leaf_clustering(seg, nseg, c, units, 0.01, &lc);
		if (lc.has_range && strcmp(lc.verdict, "scattered") == 0 && lc.point > kc.point &&
			(sift_col_leaf_rows_per_value(index, def, rows) == 0 || sift_col_leaf_rows_per_value(index, def, rows) >= 2))
		{
			key = c;
			kc = lc;
		}
	}
	for (int c = 0; key >= 0 && !competing && c < sc->ncols; c++)
	{
		const SiftColDef *def = &sc->cols[c];
		SiftLeafClust lc;

		if (c == key || def->store != SIFT_COLS_INT || def->kind != SIFT_COLK_SCALAR || def->lane != 0)
			continue;
		leaf_clustering(seg, nseg, c, units, 0.01, &lc);
		competing = lc.has_range && strcmp(lc.verdict, "scattered") != 0;
	}
	if (key >= 0 && !competing)
	{
		const char *leaf = NameStr(TupleDescAttr(RelationGetDescr(index), sc->cols[key].attno - 1)->attname);

		MemoryContextSwitchTo(old);
		found = pstrdup(leaf);
		MemoryContextSwitchTo(cx);
	}
close:
	for (int i = 0; i < nseg; i++)
		sift_cseg_close(seg[i]);
done:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return found;
}
