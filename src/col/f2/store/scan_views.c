/*
 * col/f2/store/scan_views.c - the columns of a granule of a sift_table as the scan reads them: decoded from the part (full or sparse-row), widened from scaled integers, or the constant of a column the part lacks
 * (col/f2/store/scan_int.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/part/vis.h"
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

static bool
leaf_has_col_delta(const SiftStorePart *p, int leaf)
{
	const SiftF2GranuleBuf *gb = p->r->gb;
	const SiftColDeltaGranMap *gm;

	if (gb->patch == NULL || gb->patch_arg == NULL)
		return false;
	gm = (const SiftColDeltaGranMap *) gb->patch_arg;
	return (gm->attnum_bloom & sift_cd_att_bit(p->s->store->leaf_attno[leaf])) != 0;
}

static ColView
constant_view(SiftStorePart *p, int leaf, const SiftF2ColMap *map, const uint16 *rows, int nrows)
{
	SiftF2GranuleBuf *gb = p->r->gb;
	int			n = gb->nrows;
	int16		attno = p->s->store->leaf_attno[leaf];
	SiftCellKind kind = p->s->store->kinds[leaf];
	ColView		v = {.kind = kind};
	bool	   *isnull = MemoryContextAllocZero(p->r->gcx, n);
	uint8	   *tags = map->missing_cell[leaf].tag != 0 || leaf_has_col_delta(p, leaf) ? MemoryContextAllocZero(p->r->gcx, n) : NULL;
	int64	   *ints = kind == SIFT_CELL_INT ? MemoryContextAllocZero(p->r->gcx, sizeof(int64) * n) : NULL;
	double	   *fs = kind == SIFT_CELL_F8 ? MemoryContextAllocZero(p->r->gcx, sizeof(double) * n) : NULL;
	const char **ss = kind == SIFT_CELL_STR ? MemoryContextAllocZero(p->r->gcx, sizeof(char *) * n) : NULL;
	uint32	   *lens = kind == SIFT_CELL_STR ? MemoryContextAllocZero(p->r->gcx, sizeof(uint32) * n) : NULL;
	int			count = rows != NULL ? nrows : n;

	for (int j = 0; j < count; j++)
	{
		int			r = rows != NULL ? rows[j] : j;
		const SiftColDeltaPatch *patch = gb->patch != NULL ? sift_col_delta_find_row(gb->patch_arg, attno, (uint16) r) : NULL;
		SiftCell	c = map->missing_cell[leaf];

		if (patch != NULL)
		{
			c.tag = (patch->flags & SIFT_CDCOL_HAS_TAG) != 0 ? patch->tag : 0;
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
/* the payload of the exception of row r of a leaf, in the context of the granule its views live in */
static const char *
exc_payload(SiftStorePart *p, int phys, int r, uint32 *len)
{
	MemoryContext old = MemoryContextSwitchTo(p->r->gcx);
	const char *pay = sift_granule_exc_payload(&p->r->gb->view, phys, r, len);

	MemoryContextSwitchTo(old);
	return pay;
}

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
sparse_decoded_view(SiftStorePart *p, int leaf, int phys, SiftCellKind kind, const uint16 *rows, int nrows)
{
	const SiftStoreScan *s = p->s;
	SiftF2GranuleBuf *gb = p->r->gb;
	const bool	want_codes = kind == SIFT_CELL_STR && s->o->dict_leaves != NULL && s->o->dict_leaves[leaf] && gb->patch == NULL;
	MemoryContext old = MemoryContextSwitchTo(p->r->gcx);
	ColView		v = sift_f2_decode_view(&s->store->schema->cols[leaf], &gb->view, phys, gb->nrows, want_codes, rows, nrows);

	if (v.dcode != NULL && v.tag != NULL)
	{
		bool		has_blob = false;

		for (int j = 0; j < nrows && !has_blob; j++)
			has_blob = v.tag[rows[j]] == SIFT_COLTAG_WIDE_BLOB;
		if (has_blob)
			v = sift_f2_decode_view(&s->store->schema->cols[leaf], &gb->view, phys, gb->nrows, false, rows, nrows);
	}
	if (kind == SIFT_CELL_STR && v.dcode == NULL && v.tag != NULL)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(s->o->rel), s->store->leaf_attno[leaf] - 1);

		for (int j = 0; j < nrows; j++)
		{
			int			r = rows[j];

			if (v.tag[r] == SIFT_COLTAG_WIDE_BLOB)
			{
				uint32		len;
				const char *ref = exc_payload(p, phys, r, &len);
				struct varlena *val = (struct varlena *) DatumGetPointer(s->store->host->read_wide_blob(s->o->rel, ref, len, att->atttypid, att->attlen, p->r->gcx));

				((const char **) v.s)[r] = (const char *) val;
				((uint32 *) v.slen)[r] = VARSIZE_ANY(val);
				((bool *) v.isnull)[r] = false;
			}
		}
	}
	if (sift_f2_leaf_is_path(s->store, leaf) && v.tag != NULL)
		sift_f2_decode_payloads(&gb->view, phys, &v);
	MemoryContextSwitchTo(old);
	return v;
}

static ColView
decoded_view(SiftStorePart *p, int leaf, int phys, SiftCellKind kind, const uint64 *mask, const uint16 *rows, int nrows)
{
	const SiftStoreScan *s = p->s;
	SiftF2GranuleBuf *gb = p->r->gb;
	ColView		v = {.kind = kind};

	if (rows != NULL && nrows > 0 && !gb->col_decoded[phys] && !leaf_has_col_delta(p, leaf) &&
		s->store->schema->cols[leaf].parent < 0 && s->store->schema->cols[leaf].kind != SIFT_COLK_GROUP)
		return sparse_decoded_view(p, leaf, phys, kind, rows, nrows);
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
		const uint8 *tags = gb->col_tag[phys];
		bool	   *nulls = tags != NULL ? memcpy(MemoryContextAlloc(p->r->gcx, gb->nrows), gb->col_isnull[phys], gb->nrows) : gb->col_isnull[phys];
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(s->o->rel), s->store->leaf_attno[leaf] - 1);

		for (int r = 0; r < gb->nrows; r++)
		{
			const SiftStrCell *c = &gb->col_s[phys][r];

			if (tags != NULL && tags[r] == SIFT_COLTAG_WIDE_BLOB &&
				(mask == NULL || ((mask[r >> 6] >> (r & 63)) & 1)))
			{
				uint32		len;
				const char *ref = exc_payload(p, phys, r, &len);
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
	{
		MemoryContext old = MemoryContextSwitchTo(p->r->gcx);

		sift_f2_decode_payloads(&gb->view, phys, &v);
		MemoryContextSwitchTo(old);
	}
	return v;
}

/* A numeric column that ALTER TABLE .. TYPE left unconstrained or wide keeps the parts written as scaled integers: their values are read as the numerics they hold, a NaN from its exception */
static ColView
widened_view(SiftStorePart *p, int leaf, int phys, uint8 scale, const uint64 *mask, const uint16 *rows, int nrows)
{
	SiftF2GranuleBuf *gb = p->r->gb;
	int			n = gb->nrows;
	const char **ss = MemoryContextAllocZero(p->r->gcx, sizeof(char *) * n);	/* check-memory: allow the rows of one granule (SIFT_GRANULE_ROWS at most) */
	uint32	   *lens = MemoryContextAllocZero(p->r->gcx, sizeof(uint32) * n);
	bool	   *nulls = MemoryContextAllocZero(p->r->gcx, n);
	bool		sparse = rows != NULL && nrows > 0 && !leaf_has_col_delta(p, leaf);
	MemoryContext old;
	ColView		v;
	int			count = sparse ? nrows : n;

	v = decoded_view(p, leaf, phys, SIFT_CELL_INT, mask, sparse ? rows : NULL, sparse ? nrows : 0);
	old = MemoryContextSwitchTo(p->r->gcx);
	for (int j = 0; j < count; j++)
	{
		int			r = sparse ? rows[j] : j;
		const bool	exc = v.tag != NULL && v.tag[r] != 0;

		nulls[r] = v.isnull[r] && !exc;
		ss[r] = NULL;
		lens[r] = 0;
		if (exc)
		{
			const char *payload = exc_payload(p, phys, r, &lens[r]);

			ss[r] = DatumGetPointer(sift_f2_num64_exception_datum(payload, lens[r], p->r->gcx));
		}
		else if (!nulls[r])
		{
			ss[r] = DatumGetPointer(sift_f2_num64_datum(v.i[r], scale));
			lens[r] = VARSIZE_ANY(ss[r]);
		}
	}
	if (!sparse)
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
	ColView		v = sift_f2_decode_view(&p->s->store->schema->cols[leaf], &gb->view, phys, gb->nrows,
										p->s->o->dict_leaves != NULL && p->s->o->dict_leaves[leaf], NULL, 0);

	sift_f2_decode_payloads(&gb->view, phys, &v);
	MemoryContextSwitchTo(old);
	return v;
}

void
sift_store_deferred_load_leaves(void *ctx, const int *leaves, int nleaves, const uint64 *mask, int n)
{
	SiftStorePart *p = ctx;
	const SiftStoreScan *s = p->s;
	const int	ncols = s->store->ncols;
	bool	   *want;
	bool		any = false;
	uint16		sparse_rows[SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
	int			nsparse = 0;

	uint64		keep[SIFT_GRANULE_ROWS / 64];
	const uint64 *eff_mask = mask;
	const int	gn = p->r->gb->nrows;

	if (nleaves <= 0)
		return;
	want = palloc0(ncols);
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];

		if (leaf >= 0 && leaf < ncols && p->r->views[leaf].isnull == NULL)
		{
			want[leaf] = true;
			any = true;
		}
	}
	if (!any)
	{
		pfree(want);
		return;
	}
	sift_store_ensure_want_chunks(p, want, false);
	if (eff_mask == NULL || n != gn)
	{
		for (int w = 0; w * 64 < gn; w++)
			keep[w] = p->r->live[w] | p->r->maybe[w];
		eff_mask = keep;
	}
	{
		uint32		nlive = 0;

		for (int w = 0; w < (gn + 63) / 64; w++)
			nlive += pg_popcount64(eff_mask[w]);
		nsparse = sift_store_extract_sparse_rows(eff_mask, nlive, gn, sparse_rows);
	}
	sift_store_scan_load_views(p, want, eff_mask, nsparse > 0 ? sparse_rows : NULL, nsparse);
	sift_store_scan_refuse_unsure(p);
	pfree(want);
}

static void
load_group_leaves_store(void *ctx, const int *leaves, int nleaves)
{
	SiftStorePart *p = ctx;
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->r->gb->pin->col_map;
	int		   *chunks = palloc(nleaves * sizeof(int));
	int			nc = 0;

	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];
		const int	phys = (leaf >= 0 && leaf < s->store->ncols) ? (map != NULL ? map->phys_col[leaf] : leaf) : -1;

		if (phys >= 0 && p->r->views[leaf].isnull == NULL)
			chunks[nc++] = phys + 1;
	}
	if (nc > 0)
		(void) sift_f2_gbuf_ensure_chunks(s->o->rel, p->r->gb, chunks, nc);
	pfree(chunks);
	for (int i = 0; i < nleaves; i++)
	{
		const int	leaf = leaves[i];
		const int	phys = (leaf >= 0 && leaf < s->store->ncols) ? (map != NULL ? map->phys_col[leaf] : leaf) : -1;

		if (phys < 0 || p->r->views[leaf].isnull != NULL)
			continue;
		if (s->store->schema->cols[leaf].parent >= 0)
			p->r->views[leaf] = element_view(p, leaf, phys);
		else if (map != NULL && map->phys_kind[leaf] == SIFT_CELL_INT && s->store->kinds[leaf] == SIFT_CELL_STR)
			p->r->views[leaf] = widened_view(p, leaf, phys, map->old_scale[leaf], NULL, NULL, 0);
		else
			p->r->views[leaf] = decoded_view(p, leaf, phys, s->store->kinds[leaf], NULL, NULL, 0);
	}
}

static void
patch_loaded_elems(SiftStorePart *p)
{
	if (p->r->gb->patch_arg != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(p->r->gcx);

		sift_cdi_patch_granule_att((const SiftColDeltaGranMap *) p->r->gb->patch_arg,
								   p->s->store->ncols, p->s->store->spec.parent,
								   p->s->store->leaf_attno,
								   p->r->views, NULL, (int) p->r->gb->nrows, p->r->gcx,
								   load_group_leaves_store, p);
		MemoryContextSwitchTo(old);
	}
}

void
sift_store_deferred_load_elems(void *ctx, int leaf, const uint16 *elems, int nelems)
{
	SiftStorePart *p = ctx;
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->r->gb->pin->col_map;
	const int	phys = map != NULL ? map->phys_col[leaf] : leaf;
	MemoryContext old;

	if (leaf < 0 || leaf >= s->store->ncols || nelems <= 0 || phys < 0)
		return;
	{
		const int	chunk = phys + 1;

		(void) sift_f2_gbuf_ensure_chunks(s->o->rel, p->r->gb, &chunk, 1);
	}
	old = MemoryContextSwitchTo(p->r->gcx);
	sift_f2_decode_elem_view(&s->store->schema->cols[leaf], &p->r->gb->view, phys, elems, nelems, &p->r->views[leaf]);
	patch_loaded_elems(p);
	MemoryContextSwitchTo(old);
}

bool
sift_store_deferred_leaf_zone(void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out)
{
	const SiftStorePart *p = ctx;
	const SiftStoreScan *s = p->s;
	const SiftF2GranuleBuf *gb = p->r->gb;
	const SiftF2ColMap *map;
	int			phys;
	int			nexc;
	const SiftVariantExcSummary *exc;
	const SiftZone *zones;

	if (gb == NULL || p->pin == NULL || leaf < 0 || leaf >= s->store->ncols)
		return false;
	if (leaf_has_col_delta(p, leaf))
		return false;
	map = gb->pin->col_map;
	phys = map != NULL ? sift_cmap_direct_col(map, leaf) : leaf;
	if (phys < 0 || (uint32) phys >= p->pin->part->hdr.ncols)
		return false;
	exc = sift_f2_pin_exc(s->o->rel, p->pin, &nexc);
	if (nexc > 0 && sift_f2_exc_has(exc, nexc, gb->granule_id, phys))
		return false;
	zones = sift_f2_pin_zones(s->o->rel, p->pin, phys);
	if (zones == NULL)
		return false;
	*zone_out = zones[gb->granule_id];
	*nrows_out = (uint32) gb->nrows;
	return true;
}

void
sift_store_ensure_want_chunks(SiftStorePart *p, const bool *want, bool need_tids)
{
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->pin->col_map;
	int		   *chunks = palloc(sizeof(int) * (s->store->ncols * 2 + 1));
	int			nc = 0;

	if (need_tids)
		chunks[nc++] = SIFT_COL_TID_IDX;
	if (want != NULL)
		for (int leaf = 0; leaf < s->store->ncols; leaf++)
		{
			int			phys,
						par;

			if (!want[leaf] || p->r->views[leaf].isnull != NULL)
				continue;
			phys = map != NULL ? map->phys_col[leaf] : leaf;
			if (phys >= 0)
				chunks[nc++] = phys + 1;
			par = s->store->schema->cols[leaf].parent;
			if (par >= 0)
			{
				int			pphys = map != NULL ? map->phys_col[par] : par;

				if (pphys >= 0)
					chunks[nc++] = pphys + 1;
			}
		}
	if (nc > 0)
		(void) sift_f2_gbuf_ensure_chunks(s->o->rel, p->r->gb, chunks, nc);
	pfree(chunks);
}

void
sift_store_scan_load_views(SiftStorePart *p, const bool *want, const uint64 *mask, const uint16 *rows, int nrows)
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
			p->r->views[leaf] = constant_view(p, leaf, map, rows, nrows);
		else if (s->store->schema->cols[leaf].parent >= 0)
			p->r->views[leaf] = element_view(p, leaf, phys);
		else if (map != NULL && map->phys_kind[leaf] == SIFT_CELL_INT && s->store->kinds[leaf] == SIFT_CELL_STR)
			p->r->views[leaf] = widened_view(p, leaf, phys, map->old_scale[leaf], mask, rows, nrows);
		else
			p->r->views[leaf] = decoded_view(p, leaf, phys, s->store->kinds[leaf], mask, rows, nrows);
	}
	patch_loaded_elems(p);
}

static bool *
build_phys_bitmap(SiftStorePart *p, const bool *logical_want, int *nset)
{
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->pin->col_map;
	int			pncols = p->pin->part->hdr.ncols;
	bool	   *pw = MemoryContextAllocZero(p->cx, Max(pncols, 1));
	int			cnt = 0;

	for (int leaf = 0; leaf < s->store->ncols; leaf++)
	{
		const int	phys = map != NULL ? map->phys_col[leaf] : leaf;
		const int	par = s->store->schema->cols[leaf].parent;

		if (!logical_want[leaf])
			continue;
		if (phys >= 0 && phys < pncols && !pw[phys])
		{
			pw[phys] = true;
			cnt++;
		}
		if (par >= 0)
		{
			const int	pphys = map != NULL ? map->phys_col[par] : par;

			if (pphys >= 0 && pphys < pncols && !pw[pphys])
			{
				pw[pphys] = true;
				cnt++;
			}
		}
	}
	if (nset != NULL)
		*nset = cnt;
	return pw;
}

void
sift_store_scan_init_phys(SiftStorePart *p)
{
	const SiftStoreScan *s = p->s;
	const SiftF2ColMap *map = p->pin->col_map;
	int			nwant = 0;

	p->r->phys = sift_f2_store_part_phys(s->store, map, p->cx);
	p->r->phys_want = build_phys_bitmap(p, s->want, &nwant);
	p->r->phys_pred_want = build_phys_bitmap(p, s->pred_want, NULL);
	p->r->all_phys_want = nwant == p->pin->part->hdr.ncols;
	p->r->has_out_only = false;
	for (int leaf = 0; leaf < s->store->ncols; leaf++)
		if (s->out_want[leaf] && !s->pred_want[leaf])
		{
			p->r->has_out_only = true;
			break;
		}
}

bool
sift_store_part_dicts_answer(SiftStorePart *p)
{
	const SiftStoreScan *s = p->s;
	const SiftStoreScanOpts *o = s->o;
	const SiftVariantExcSummary *exc;
	SiftGranuleDict *dicts;
	int			nexc = 0;
	bool		answered;

	if (o->part_dict_sink == NULL || o->dict_leaves == NULL || s->sink == NULL ||
		o->npreds != 0 || o->nzones != 0 || o->ndyn_preds != 0 ||
		o->bridge != NULL || o->row_mask != NULL || o->router != NULL ||
		o->tid_range || o->bound != NULL)
		return false;
	if (s->tvis.serializable || o->snap->snapshot_type != SNAPSHOT_MVCC ||
		p->has_col_delta || p->d->ndead != 0 ||
		sift_vis_part_class(p->d, p->px != NULL || s->staged_px != NULL, s->tvis.snap_xmin) != SIFT_VIS_PART_CLEAN)
		return false;
	exc = sift_f2_pin_exc(o->rel, p->pin, &nexc);
	dicts = palloc0(Max(o->nleaves, 1) * sizeof(SiftGranuleDict));
	for (int j = 0; j < o->nleaves; j++)
	{
		const int	leaf = o->leaves[j];
		const int	phys = p->r->phys != NULL ? p->r->phys[leaf] : leaf;
		const SiftPartDict *pd;
		bool		has_exc = false;

		if (!o->dict_leaves[leaf] || phys < 0)
			continue;
		for (int k = 0; k < nexc; k++)
			if (exc[k].col == phys)
			{
				has_exc = true;
				break;
			}
		if (has_exc)
			continue;
		pd = sift_part_dict_load(o->rel, p->pin->part, phys, SIFT_DICT_KIND_STR);
		if (pd != NULL)
			dicts[j] = (SiftGranuleDict) {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true};
	}
	answered = o->part_dict_sink(s->sink_arg, p->d, dicts);
	pfree(dicts);
	return answered;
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
