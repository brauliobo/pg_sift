/*
 * col/f2/proj/build.c - ordered projection (sift_proj) column and part-layout helpers.
 */
#include "core/host.h"

#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "utils/lsyscache.h"

#include "col/f2/proj/proj.h"
#include "col/f2/store/store.h"

static bool
sort_keeps(const SiftProjSpec *s, const SiftProjColumns *cols, int c)
{
	bool		keep = cols->col[c].usable && s->all_columns;

	for (int i = 0; i < s->nkeys; i++)
		keep &= s->key[i].leaf != c;
	for (int i = 0; i < s->ninclude; i++)
		keep |= s->include[i] == c;
	return keep;
}

int
sift_proj_layout_width(const SiftProjSpec *s, const SiftProjColumns *cols)
{
	int			n = s->nkeys;

	for (int c = 0; c < cols->n; c++)
		n += sort_keeps(s, cols, c);
	return n;
}

int
sift_proj_layout(const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjLayoutCol *out)
{
	int			n = 0;

	for (int i = 0; i < s->nkeys; i++)
		out[n++] = (SiftProjLayoutCol) {SPR_KEY, cols->col[s->key[i].leaf].kind, s->key[i].leaf};
	for (int c = 0; c < cols->n; c++)
		if (sort_keeps(s, cols, c))
			out[n++] = (SiftProjLayoutCol) {SPR_INCLUDE, cols->col[c].kind, (int16) c};
	return n;
}

void
sift_proj_part_spec(const SiftF2Store *store, const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjPartSpec *out)
{
	memset(out, 0, sizeof(*out));
	out->nlay = sift_proj_layout(s, cols, out->lay);
	for (int i = 0; i < out->nlay; i++)
	{
		out->kinds[i] = out->lay[i].kind;
		out->hints[i] = store->hints[out->lay[i].leaf];
		out->scales[i] = store->scales[out->lay[i].leaf];
	}
	out->spec.ncols = out->nlay;
	out->spec.kinds = out->kinds;
	out->spec.hints = out->hints;
	out->spec.scales = out->scales;
	out->spec.nsort = s->nkeys;
	out->spec.sort_cols = out->sort;
	for (int i = 0; i < s->nkeys; i++)
	{
		out->sort[i] = i;
		out->spec.sort_flags[i] = (s->key[i].desc ? SIFT_KEY_DESC : 0) | (s->key[i].nulls_first ? SIFT_KEY_NULLS_FIRST : 0);
	}
}

SiftProjColumns
sift_proj_columns_of_store(Relation rel, const SiftF2Store *store)
{
	TupleDesc	td = RelationGetDescr(rel);
	SiftProjColumn *col = palloc0(Max(store->ncols, 1) * sizeof(SiftProjColumn));

	for (int l = 0; l < store->ncols; l++)
	{
		int			attno = store->leaf_attno[l];
		bool		own = attno >= 1 && attno <= td->natts;
		Form_pg_attribute att = TupleDescAttr(td, own ? attno - 1 : 0);
		bool		keyed = store->key_leaf != NULL && store->key_leaf[l];
		bool		grouped = store->parent != NULL && store->parent[l] >= 0;
		bool		plain = own && !keyed && !grouped && att->atttypid != JSONBOID && !type_is_array(att->atttypid);

		col[l].name = plain ? pstrdup(NameStr(att->attname)) : psprintf("#%d", l);
		col[l].kind = store->kinds[l];
		col[l].usable = plain;
		col[l].time = !plain ? SPT_NONE : att->atttypid == TIMESTAMPOID ? SPT_TIMESTAMP : att->atttypid == DATEOID ? SPT_DATE : att->atttypid == TIMESTAMPTZOID ? SPT_TIMESTAMPTZ : SPT_NONE;
		col[l].numeric = plain && att->atttypid == NUMERICOID;
		col[l].scale = col[l].numeric ? store->scales[l] : 0;
		col[l].boolean = plain && att->atttypid == BOOLOID;
	}
	return (SiftProjColumns) {store->ncols, col};
}
