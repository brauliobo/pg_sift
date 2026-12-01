/*
 * col/f2/store/scan_views.c - the columns of a granule of a sift_table as the scan reads them: decoded from the part, widened from scaled integers, or the constant of a column the part lacks
 * (col/f2/store/scan_int.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/store/scan_int.h"
#include "col/f2/store/schema.h"
#include "col/f2/view.h"
#include "table/f2/blob.h"

static void
unsupported_form(const SiftF2Store *store, int leaf)
{
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a part of the table holds column \"%s\" in a form the aggregate does not read", store->schema->cols[leaf].name),
					errhint("VACUUM (FREEZE) the table to rewrite its old parts, or run the statement with sift.enable_agg = off.")));
}

static ColView
constant_view(SiftStorePart *p, int leaf, const SiftF2ColMap *map)
{
	SiftF2GranuleBuf *gb = p->r->gb;
	int			n = gb->nrows;
	int16		attno = p->s->store->leaf_attno[leaf];
	SiftCellKind kind = p->s->store->kinds[leaf];
	ColView		v = {.kind = kind};
	bool	   *isnull = MemoryContextAlloc(p->r->gcx, n);
	uint8	   *tags = map->missing_cell[leaf].tag != 0 ? MemoryContextAllocZero(p->r->gcx, n) : NULL;
	int64	   *ints = kind == SIFT_CELL_INT ? MemoryContextAlloc(p->r->gcx, sizeof(int64) * n) : NULL;
	double	   *fs = kind == SIFT_CELL_F8 ? MemoryContextAlloc(p->r->gcx, sizeof(double) * n) : NULL;
	const char **ss = kind == SIFT_CELL_STR ? MemoryContextAlloc(p->r->gcx, sizeof(char *) * n) : NULL;
	uint32	   *lens = kind == SIFT_CELL_STR ? MemoryContextAlloc(p->r->gcx, sizeof(uint32) * n) : NULL;

	for (int r = 0; r < n; r++)
	{
		const SiftColDeltaPatch *patch = gb->patch != NULL ? sift_col_delta_find_row(gb->patch_arg, attno, (uint16) r) : NULL;
		SiftCell	c = map->missing_cell[leaf];

		if (patch != NULL)
		{
			c.tag = 0;
			c.isnull = (patch->flags & SIFT_CDCOL_IS_NULL) != 0;
			c.i = patch->val.i;
			c.f = patch->val.f;
			c.s = patch->val.s;
			c.slen = patch->vlen;
		}
		isnull[r] = c.isnull;
		if (tags != NULL)
			tags[r] = c.tag;
		if (ints != NULL)
			ints[r] = c.i;
		if (fs != NULL)
			fs[r] = c.f;
		if (ss != NULL)
		{
			ss[r] = c.s;
			lens[r] = c.slen;
		}
	}
	v.isnull = isnull;
	v.tag = tags;
	v.i = ints;
	v.f = fs;
	v.s = ss;
	v.slen = lens;
	return v;
}

/* A text leaf the sink takes as the codes of the granule's dictionary: false when the chunk has none or holds a wide value, which is read from its blob */
static bool
codes_view(SiftStorePart *p, int phys, ColView *out, const uint64 *mask)
{
	SiftF2GranuleBuf *gb = p->r->gb;
	uint32	   *codes = MemoryContextAlloc(p->r->gcx, sizeof(uint32) * gb->nrows);	/* check-memory: allow the rows of one granule (SIFT_GRANULE_ROWS at most) */
	bool	   *nulls = MemoryContextAllocZero(p->r->gcx, gb->nrows);
	uint8	   *tags = MemoryContextAlloc(p->r->gcx, gb->nrows);
	SiftGranuleDict *dict = MemoryContextAlloc(p->r->gcx, sizeof(SiftGranuleDict));

	if (!sift_granule_str_codes(&gb->view, phys, codes, nulls, dict))
		return false;
	sift_granule_tags(&gb->view, phys, tags);
	for (int r = 0; r < gb->nrows; r++)
		if (tags[r] == SIFT_COLTAG_WIDE_BLOB && (mask == NULL || ((mask[r >> 6] >> (r & 63)) & 1)))
			return false;
	*out = (ColView) {.kind = SIFT_CELL_STR,.isnull = nulls,.tag = tags,.dcode = codes,.dict = dict};
	return true;
}

static ColView
decoded_view(SiftStorePart *p, int leaf, int phys, SiftCellKind kind, const uint64 *mask)
{
	const SiftStoreScan *s = p->s;
	SiftF2GranuleBuf *gb = p->r->gb;
	ColView		v = {.kind = kind};

	if (kind == SIFT_CELL_STR && s->o->dict_leaves != NULL && s->o->dict_leaves[leaf] && gb->patch == NULL && codes_view(p, phys, &v, mask))
		return v;
	if (!gb->col_decoded[phys])
		sift_f2_gbuf_decode(gb, phys, kind);
	v.isnull = gb->col_isnull[phys];
	v.tag = gb->col_tag[phys];
	v.i = gb->col_i[phys];
	v.f = gb->col_f[phys];
	if (kind == SIFT_CELL_STR)
	{
		const char **ss = MemoryContextAlloc(p->r->gcx, sizeof(char *) * gb->nrows);	/* check-memory: allow the rows of one granule (SIFT_GRANULE_ROWS at most) */
		uint32	   *lens = MemoryContextAlloc(p->r->gcx, sizeof(uint32) * gb->nrows);
		bool	   *nulls = memcpy(MemoryContextAlloc(p->r->gcx, gb->nrows), gb->col_isnull[phys], gb->nrows);
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(s->o->rel), s->store->leaf_attno[leaf] - 1);

		for (int r = 0; r < gb->nrows; r++)
		{
			const SiftStrCell *c = &gb->col_s[phys][r];

			if (gb->col_tag[phys] != NULL && gb->col_tag[phys][r] == SIFT_COLTAG_WIDE_BLOB &&
				(mask == NULL || ((mask[r >> 6] >> (r & 63)) & 1)))
			{
				uint32		len;
				const char *ref = sift_granule_exc_payload(&gb->view, phys, r, &len);
				struct varlena *val = (struct varlena *) DatumGetPointer(s->store->host->read_wide_blob(s->o->rel, ref, len, att->atttypid, att->attlen, p->r->gcx));

				ss[r] = (const char *) val;
				lens[r] = VARSIZE_ANY(val);
				nulls[r] = false;
				continue;
			}
			ss[r] = c->p;
			lens[r] = c->len;
		}
		v.s = ss;
		v.slen = lens;
		v.isnull = nulls;
	}
	if (sift_f2_leaf_is_path(s->store, leaf) && v.tag != NULL)
		sift_f2_decode_payloads(&gb->view, phys, &v);
	return v;
}

/* A numeric column that ALTER TABLE .. TYPE left unconstrained or wide keeps the parts written as scaled integers: their values are read as the numerics they hold, a NaN from its exception */
static ColView
widened_view(SiftStorePart *p, int leaf, int phys, uint8 scale, const uint64 *mask)
{
	SiftF2GranuleBuf *gb = p->r->gb;
	int			n = gb->nrows;
	const char **ss = MemoryContextAlloc(p->r->gcx, sizeof(char *) * n);	/* check-memory: allow the rows of one granule (SIFT_GRANULE_ROWS at most) */
	uint32	   *lens = MemoryContextAlloc(p->r->gcx, sizeof(uint32) * n);
	bool	   *nulls = MemoryContextAlloc(p->r->gcx, n);
	MemoryContext old;
	ColView		v;

	if (!gb->col_decoded[phys])
		sift_f2_gbuf_decode(gb, phys, SIFT_CELL_INT);
	v = decoded_view(p, leaf, phys, SIFT_CELL_INT, mask);
	old = MemoryContextSwitchTo(p->r->gcx);
	for (int r = 0; r < n; r++)
	{
		const bool	exc = v.tag != NULL && v.tag[r] != 0;

		nulls[r] = v.isnull[r] && !exc;
		ss[r] = NULL;
		lens[r] = 0;
		if (exc)
		{
			const char *payload = sift_granule_exc_payload(&gb->view, phys, r, &lens[r]);

			ss[r] = DatumGetPointer(sift_f2_num64_exception_datum(payload, lens[r], p->r->gcx));
		}
		else if (!nulls[r])
		{
			ss[r] = DatumGetPointer(sift_f2_num64_datum(v.i[r], scale));
			lens[r] = VARSIZE_ANY(ss[r]);
		}
	}
	sift_col_delta_patch_widened(gb, p->s->store->leaf_attno[leaf], scale, nulls, ss, lens);
	MemoryContextSwitchTo(old);
	return (ColView) {.kind = SIFT_CELL_STR,.isnull = nulls,.s = ss,.slen = lens};
}

/* A leaf of the elements of the arrays or maps of the rows: a value for each element of the granule, which the lengths of its group leaf give to the rows; no column delta patches one */
static ColView
element_view(SiftStorePart *p, int leaf, int phys)
{
	SiftF2GranuleBuf *gb = p->r->gb;
	MemoryContext old = MemoryContextSwitchTo(p->r->gcx);
	ColView		v = sift_f2_decode_view(&p->s->store->schema->cols[leaf], &gb->view, phys, gb->nrows, false, NULL, 0);

	sift_f2_decode_payloads(&gb->view, phys, &v);
	MemoryContextSwitchTo(old);
	return v;
}

void
sift_store_scan_load_views(SiftStorePart *p, const bool *want, const uint64 *mask)
{
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->r->gb->pin->col_map;

	for (int leaf = 0; leaf < s->store->ncols; leaf++)
	{
		int			phys = map != NULL ? map->phys_col[leaf] : leaf;

		if (!want[leaf] || p->r->views[leaf].isnull != NULL)
			continue;
		if (phys < 0 && sift_f2_leaf_is_path(s->store, leaf))
			unsupported_form(s->store, leaf);
		else if (phys < 0)
			p->r->views[leaf] = constant_view(p, leaf, map);
		else if (s->store->schema->cols[leaf].parent >= 0)
			p->r->views[leaf] = element_view(p, leaf, phys);
		else if (map != NULL && map->phys_kind[leaf] == SIFT_CELL_INT && s->store->kinds[leaf] == SIFT_CELL_STR)
			p->r->views[leaf] = widened_view(p, leaf, phys, map->old_scale[leaf], mask);
		else
			p->r->views[leaf] = decoded_view(p, leaf, phys, s->store->kinds[leaf], mask);
	}
}

void
sift_store_scan_init_phys(SiftStorePart *p)
{
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->pin->col_map;

	p->r->phys = sift_f2_store_part_phys(s->store, map, p->cx);
	if (map == NULL && !s->store->has_groups)
		p->r->phys_want = s->want;
	else
	{
		bool	   *pw = MemoryContextAllocZero(p->cx, Max(p->pin->part->hdr.ncols, 1));

		for (int leaf = 0; leaf < s->store->ncols; leaf++)
		{
			const int	phys = map != NULL ? map->phys_col[leaf] : leaf;
			const int	par = s->store->schema->cols[leaf].parent;

			if (!s->want[leaf])
				continue;
			if (phys >= 0)
				pw[phys] = true;
			if (par >= 0)
			{
				const int	pphys = map != NULL ? map->phys_col[par] : par;

				if (pphys >= 0)
					pw[pphys] = true;
			}
		}
		p->r->phys_want = pw;
	}
}

void
sift_store_scan_refuse_unsure(SiftStorePart *p)
{
	const SiftStoreScan *s = p->s;
	const int	n = p->r->gb->nrows;

	p->r->nactive = 0;
	for (int k = 0; k < s->ncheck; k++)
		if (p->r->views[s->check_cols[k]].tag != NULL)
			p->r->active[p->r->nactive++] = s->check_cols[k];
	for (int w = 0; w * 64 < n; w++)
		for (uint64 bits = p->r->live[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + pg_rightmost_one_pos64(bits);

			for (int k = 0; k < p->r->nactive; k++)
			{
				const ColView *v = &p->r->views[p->r->active[k]];

				if (v->isnull[r] && v->tag[r] == SIFT_COLTAG_UNSURE)
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a numeric NaN cannot be aggregated on the stored values"),
									errhint("Run the statement with sift.enable_agg = off.")));
			}
		}
}
