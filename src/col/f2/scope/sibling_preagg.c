/*
 * col/f2/scope/sibling_preagg.c - discover covering sibling sift_preagg indexes on the same base sift_col
 * and fold their settled per-part cubes into sift_scope builds and refreshes without decoding raw base granules.
 */
#include "postgres.h"

#include "optimizer/optimizer.h"

#include "col/f2/agg/preagg_source.h"
#include "col/f2/cube/int.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/sibling_preagg.h"
#include "core/memtrack.h"

typedef struct SiblingPreaggCand
{
	SiftPreaggStored stored;
	int			cube;
	int			member_dim;
	int			time_dim;
	int			key_dim;			/* >= 0 for SIFT_PCUBE_ELEMENTS map cubes */
	int			map_meas_idx;		/* measure index in cd for map value, or -1 */
	int			dim_map[SIFT_SCOPE_DIMS_CAP];
	int			meas_map[SIFT_SCOPE_MEAS_CAP];		/* >= 0: cd measure index, -1: from dim or map */
	int			meas_from_dim[SIFT_SCOPE_MEAS_CAP];	/* >= 0: cd dim index (constant per cell) */
} SiblingPreaggCand;

struct SiftF2ScopeSiblingPreagg
{
	MemoryContext cx;
	MemoryContext read_cx;
	bool		has_maps;
	int			map_group_leaf;
	int			map_key_leaf;
	int			map_val_leaf;
	uint32		map_slot_mask;
	int			ncands;
	SiblingPreaggCand *cands;
};

static bool
dim_kind_matches(const SiftColDef *col, SiftScopeDimKind skind, SiftPreaggDimKind pkind)
{
	if (skind == SIFT_SDIM_DICT)
		return pkind == SIFT_PDIM_DICT32;
	if (pkind == SIFT_PDIM_INT64)
		return true;
	return col->type == SIFT_COLT_DATE && pkind == SIFT_PDIM_DATE_DAY;
}

static bool
predicate_matches_exact(Relation derived, const List *scope_pred)
{
	List	   *preagg_pred = RelationGetIndexPredicate(derived);

	if (scope_pred == NIL)
		return preagg_pred == NIL;
	if (preagg_pred == NIL)
		return false;
	return predicate_implied_by(preagg_pred, (List *) scope_pred, false) &&
		predicate_implied_by((List *) scope_pred, preagg_pred, false);
}

static bool
match_cube(const SiftPreaggCubeDesc *cd, const SiftF2Store *store, const SiftF2ScopeCfg *sc,
		   bool has_maps, int map_key_leaf, int map_val_leaf, uint32 map_slot_mask,
		   SiblingPreaggCand *cand)
{
	int			m_dim = -1;
	int			t_dim = -1;
	int			row_ndims = cd->ndims;

	cand->key_dim = -1;
	cand->map_meas_idx = -1;
	if (has_maps)
	{
		if ((cd->flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_ELEMENTS ||
			cd->ndims < 2 ||
			cd->dim_leaf[cd->ndims - 1] != map_key_leaf ||
			cd->dim_kind[cd->ndims - 1] != SIFT_PDIM_DICT32)
			return false;
		cand->key_dim = cd->ndims - 1;
		row_ndims = cd->ndims - 1;
	}
	else if ((cd->flags & SIFT_PCUBE_KIND) != 0)
		return false;

	for (int d = 0; d < row_ndims; d++)
	{
		if (cd->dim_leaf[d] == sc->member_leaf && cd->dim_kind[d] == SIFT_PDIM_INT64)
		{
			m_dim = d;
			break;
		}
	}
	if (m_dim < 0)
		return false;
	if (sc->time_leaf >= 0)
	{
		const SiftColDef *tc = &store->schema->cols[sc->time_leaf];

		for (int d = 0; d < row_ndims; d++)
		{
			if (cd->dim_leaf[d] == sc->time_leaf && dim_kind_matches(tc, SIFT_SDIM_INT, cd->dim_kind[d]))
			{
				t_dim = d;
				break;
			}
		}
		if (t_dim < 0)
			return false;
	}
	for (int sd = 0; sd < sc->shape.ndims; sd++)
	{
		const int	leaf = sc->dim_desc[sd].leaf;
		const SiftScopeDimKind skind = (SiftScopeDimKind) sc->dim_desc[sd].kind;
		const SiftColDef *dc = &store->schema->cols[leaf];
		int			found = -1;

		for (int d = 0; d < row_ndims; d++)
		{
			if (cd->dim_leaf[d] == leaf && dim_kind_matches(dc, skind, cd->dim_kind[d]))
			{
				found = d;
				break;
			}
		}
		if (found < 0)
			return false;
		cand->dim_map[sd] = found;
	}
	if (has_maps)
	{
		const int	first_slot = sc->map_meas->entry[0].slot;
		const bool	want_flt = ((sc->shape.float_meas >> first_slot) & 1U) != 0;
		int			found = -1;

		for (int pm = 0; pm < cd->nmeasures; pm++)
		{
			const SiftPreaggMeasKind mk = cd->meas_kind[pm];
			const bool	is_flt = mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8;
			const bool	is_int = mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64;

			if (cd->meas_leaf[pm] == map_val_leaf && (want_flt ? is_flt : is_int))
			{
				found = pm;
				break;
			}
		}
		if (found < 0)
			return false;
		cand->map_meas_idx = found;
		for (int mi = 0; mi < sc->map_meas->n; mi++)
		{
			const SiftScopeMapMeasure *mm = &sc->map_meas->entry[mi];

			if (mm->has_bins &&
				(cd->bin_meas != found + 1 ||
				 cd->bin_cut[0] != mm->bin_cut[0] ||
				 cd->bin_cut[1] != mm->bin_cut[1]))
				return false;
		}
	}
	for (int sm = 0; sm < sc->shape.nmeas; sm++)
	{
		const int	leaf = sc->meas_leaf[sm];
		const bool	want_flt = ((sc->shape.float_meas >> sm) & 1U) != 0;
		int			found_pm = -1;
		int			found_dim = -1;

		cand->meas_map[sm] = -1;
		cand->meas_from_dim[sm] = -1;
		if ((map_slot_mask >> sm) & 1U)
			continue;
		for (int pm = 0; pm < cd->nmeasures; pm++)
		{
			const SiftPreaggMeasKind mk = cd->meas_kind[pm];
			const bool	is_flt = mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8;
			const bool	is_int = mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64;

			if (cd->meas_leaf[pm] == leaf && (want_flt ? is_flt : is_int))
			{
				found_pm = pm;
				break;
			}
		}
		if (found_pm < 0 && !want_flt)
		{
			for (int d = 0; d < row_ndims; d++)
			{
				if (cd->dim_leaf[d] == leaf && cd->dim_kind[d] == SIFT_PDIM_INT64)
				{
					found_dim = d;
					break;
				}
			}
		}
		if (found_pm < 0 && found_dim < 0)
			return false;
		cand->meas_map[sm] = found_pm;
		cand->meas_from_dim[sm] = found_dim;
	}
	cand->member_dim = m_dim;
	cand->time_dim = t_dim;
	return true;
}

static int
cmp_cand(const void *a, const void *b)
{
	const SiblingPreaggCand *x = (const SiblingPreaggCand *) a;
	const SiblingPreaggCand *y = (const SiblingPreaggCand *) b;
	const uint64 xb = x->stored.derived_bytes > 0 ? x->stored.derived_bytes : (uint64) x->stored.nblocks * BLCKSZ;
	const uint64 yb = y->stored.derived_bytes > 0 ? y->stored.derived_bytes : (uint64) y->stored.nblocks * BLCKSZ;

	if (x->stored.granularity != y->stored.granularity)
		return x->stored.granularity == SIFT_PREAGG_PART ? -1 : 1;
	if (xb != yb)
		return (xb > yb) - (xb < yb);
	return (x->stored.ndims > y->stored.ndims) - (x->stored.ndims < y->stored.ndims);
}

SiftF2ScopeSiblingPreagg *
sift_f2s_sibling_preagg_open(Relation heap, Relation base, const SiftF2Store *store,
							 const SiftF2ScopeCfg *sc, int excl_leaf)
{
	List	   *oids;
	MemoryContext cx;
	MemoryContext old;
	SiftF2ScopeSiblingPreagg *sp;
	bool		has_maps;
	int			map_group_leaf = -1;
	int			map_key_leaf = -1;
	int			map_val_leaf = -1;
	uint32		map_slot_mask = 0;

	if (heap == NULL || base == NULL || store == NULL || sc == NULL ||
		excl_leaf >= 0 || sc->mem != NULL ||
		sc->shape.ndsets > 2 ||
		(sc->list_meas != NULL && sc->list_meas->n > 0) || sc->path_meas != 0)
		return NULL;
	has_maps = sc->map_meas != NULL && sc->map_meas->n > 0;
	if (!has_maps && (sc->shape.bin_meas != 0 || sc->shape.ndsets > 1))
		return NULL;
	if (has_maps)
	{
		map_val_leaf = sc->map_meas->entry[0].val_leaf;
		map_key_leaf = sc->map_meas->entry[0].key_leaf;
		if (map_val_leaf < 0 || map_val_leaf >= store->ncols ||
			map_key_leaf < 0 || map_key_leaf >= store->ncols)
			return NULL;
		map_group_leaf = store->schema->cols[map_val_leaf].parent;
		if (map_group_leaf < 0 || store->schema->cols[map_key_leaf].parent != map_group_leaf)
			return NULL;
		for (int i = 0; i < sc->map_meas->n; i++)
		{
			const SiftScopeMapMeasure *mm = &sc->map_meas->entry[i];

			if (mm->val_leaf != map_val_leaf || mm->key_leaf != map_key_leaf ||
				mm->slot >= sc->shape.nmeas)
				return NULL;
			map_slot_mask |= UINT32_C(1) << mm->slot;
		}
		if ((sc->shape.bin_meas & ~map_slot_mask) != 0)
			return NULL;
	}
	for (int d = 0; d < sc->shape.ndims; d++)
		if (sc->dim_desc[d].kind != SIFT_SDIM_INT && sc->dim_desc[d].kind != SIFT_SDIM_DICT)
			return NULL;

	oids = sift_preagg_stored_candidates(heap, InvalidOid, NIL);
	if (oids == NIL)
		return NULL;

	const int	n_oids = list_length(oids);
	const BlockNumber base_nblocks = RelationGetNumberOfBlocks(base);

	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope sibling preagg");
	old = MemoryContextSwitchTo(cx);
	sp = palloc0_object(SiftF2ScopeSiblingPreagg);
	sp->cx = cx;
	sp->has_maps = has_maps;
	sp->map_group_leaf = map_group_leaf;
	sp->map_key_leaf = map_key_leaf;
	sp->map_val_leaf = map_val_leaf;
	sp->map_slot_mask = map_slot_mask;
	sp->cands = palloc_array(SiblingPreaggCand, n_oids);

	PG_TRY();
	{
		for (int i = 0; i < n_oids; i++)
		{
			Oid			oid = list_nth_oid(oids, i);
			SiblingPreaggCand cand = {0};
			int			matched_cube = -1;

			if (!sift_preagg_stored_open(&cand.stored, heap, base, oid, sc->predicate, map_group_leaf))
				continue;
			if (cand.stored.has_lookup ||
				(base_nblocks > 0 && cand.stored.nblocks >= base_nblocks) ||
				(cand.stored.granularity != SIFT_PREAGG_PART &&
				 cand.stored.granularity != SIFT_PREAGG_GRANULE) ||
				!predicate_matches_exact(cand.stored.index, sc->predicate))
			{
				sift_preagg_stored_close(&cand.stored);
				continue;
			}
			for (int k = 0; k < cand.stored.plan_layout.ncubes; k++)
			{
				if (match_cube(&cand.stored.plan_layout.cube[k], store, sc,
							   has_maps, map_key_leaf, map_val_leaf, map_slot_mask, &cand))
				{
					matched_cube = k;
					break;
				}
			}
			if (matched_cube < 0 || !sift_preagg_stored_ensure_ledger(&cand.stored))
			{
				sift_preagg_stored_close(&cand.stored);
				continue;
			}
			cand.cube = matched_cube;
			sp->cands[sp->ncands++] = cand;
		}
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(old);
		list_free(oids);
		sift_f2s_sibling_preagg_close(sp);
		PG_RE_THROW();
	}
	PG_END_TRY();
	list_free(oids);
	if (sp->ncands == 0)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return NULL;
	}
	if (sp->ncands > 1)
		qsort(sp->cands, sp->ncands, sizeof(SiblingPreaggCand), cmp_cand);
	sp->read_cx = sift_mem_allocset_create(cx, "sift scope sibling preagg read");
	MemoryContextSwitchTo(old);
	return sp;
}

void
sift_f2s_sibling_preagg_close(SiftF2ScopeSiblingPreagg *sp)
{
	if (sp == NULL)
		return;
	for (int i = 0; i < sp->ncands; i++)
		sift_preagg_stored_close(&sp->cands[i].stored);
	MemoryContextDelete(sp->cx);
}

static bool
slot_leaves_direct_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftF2ScopeSiblingPreagg *sp)
{
	const SiftF2ScopeCfg *sc = p->sc;

	if (sift_f2s_slot_phys(p, s, sc->member_leaf) != sc->member_leaf ||
		!sift_f2s_slot_leaf_exact(p, s, sc->member_leaf))
		return false;
	if (sc->time_leaf >= 0 &&
		(sift_f2s_slot_phys(p, s, sc->time_leaf) != sc->time_leaf ||
		 !sift_f2s_slot_leaf_exact(p, s, sc->time_leaf)))
		return false;
	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const int	leaf = sc->dim_desc[d].leaf;

		if (sift_f2s_slot_phys(p, s, leaf) != leaf || !sift_f2s_slot_leaf_exact(p, s, leaf))
			return false;
	}
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		const int	leaf = sc->meas_leaf[m];

		if (sift_f2s_slot_phys(p, s, leaf) != leaf || !sift_f2s_slot_leaf_exact(p, s, leaf))
			return false;
	}
	if (sp->has_maps)
	{
		if (sift_f2s_slot_phys(p, s, sp->map_group_leaf) != sp->map_group_leaf ||
			!sift_f2s_slot_leaf_exact(p, s, sp->map_group_leaf) ||
			sift_f2s_slot_phys(p, s, sp->map_key_leaf) != sp->map_key_leaf ||
			!sift_f2s_slot_leaf_exact(p, s, sp->map_key_leaf))
			return false;
	}
	return true;
}

typedef struct PreaggDimMaps
{
	int64	   *code[SIFT_SCOPE_DIMS_CAP];
	uint32		n[SIFT_SCOPE_DIMS_CAP];
	int16	   *key_to_slot;
	uint32		key_n;
} PreaggDimMaps;

static bool
load_dim_maps(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftF2ScopeSiblingPreagg *sp,
			  Relation index, const SiftPart *ppart,
			  const SiftPreaggCubeDesc *cd, const SiblingPreaggCand *cand, PreaggDimMaps *out)
{
	const SiftF2ScopeCfg *sc = p->sc;

	memset(out, 0, sizeof(*out));
	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const int	pd = cand->dim_map[d];
		const SiftPartDict *dict;

		if (sc->dim_desc[d].kind != SIFT_SDIM_DICT)
			continue;
		dict = sift_part_dict_load(index, ppart, cd->dim_leaf[pd], SIFT_DICT_KIND_STR);
		if (dict == NULL)
			dict = sift_part_dict_load(p->rel, sift_f2s_slot_part(p, s), cd->dim_leaf[pd], SIFT_DICT_KIND_STR);
		if (dict == NULL)
			return false;
		out->n[d] = dict->n;
		out->code[d] = palloc_array(int64, Max(dict->n, 1));
		for (uint32 c = 0; c < dict->n; c++)
		{
			const int64 canon = sift_f2s_dim_canon_str(p, dict->bytes + dict->off[c],
													   dict->off[c + 1] - dict->off[c]);

			out->code[d][c] = canon >= 0 ? canon : SIFT_SCOPE_DIM_DICT_UNSEEN;
		}
	}
	if (sp->has_maps)
	{
		const SiftPartDict *kdict = sift_part_dict_load(index, ppart, sp->map_key_leaf, SIFT_DICT_KIND_STR);

		if (kdict == NULL)
			kdict = sift_part_dict_load(p->rel, sift_f2s_slot_part(p, s), sp->map_key_leaf, SIFT_DICT_KIND_STR);
		if (kdict == NULL)
			return false;
		out->key_n = kdict->n;
		out->key_to_slot = palloc_array(int16, Max(kdict->n, 1));
		for (uint32 c = 0; c < kdict->n; c++)
		{
			const char *ks = kdict->bytes + kdict->off[c];
			const uint32 klen = kdict->off[c + 1] - kdict->off[c];
			int16		slot = -1;

			for (int mi = 0; mi < sc->map_meas->n; mi++)
			{
				const SiftScopeMapMeasure *mm = &sc->map_meas->entry[mi];

				if (strlen(mm->key) == klen && (klen == 0 || memcmp(mm->key, ks, klen) == 0))
				{
					slot = (int16) mm->slot;
					break;
				}
			}
			out->key_to_slot[c] = slot;
		}
	}
	return true;
}

static bool
validate_row_group(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
				   const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand,
				   const PreaggDimMaps *dmaps)
{
	if (sc->time_leaf >= 0 && ((grp->dim_null_mask >> cand->time_dim) & 1U) == 0)
	{
		const int64 t = sift_scope_scale_time(grp->keys[cand->time_dim], sc->time_unit);

		if (!sift_day_time_ok(t))
			return false;
	}
	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const int	pd = cand->dim_map[d];

		if (sc->dim_desc[d].kind == SIFT_SDIM_DICT &&
			((grp->dim_null_mask >> pd) & 1U) == 0 &&
			(uint64) grp->keys[pd] >= dmaps->n[d])
			return false;
	}
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		if (cand->meas_map[m] < 0)
			continue;
		{
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, cand->meas_map[m]);

			if (pm->flags & (SIFT_PM_SUM_OVERFLOW | SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF))
				return false;
		}
	}
	return true;
}

static bool
validate_gran_cells(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
					const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand,
					const PreaggDimMaps *dmaps)
{
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if (grp->row_count == 0 || ((grp->dim_null_mask >> cand->member_dim) & 1U) != 0)
			continue;
		if (!validate_row_group(cd, grp, sc, cand, dmaps))
			return false;
	}
	return true;
}

static void
fill_measure_leaf(const SiftPreaggMeasure *pm, uint64 row_count, bool flt,
				  uint8 extra_zflags, SiftScopeLeafAgg *la)
{
	la->nnull = row_count - pm->count_nonnull;
	la->zflags = extra_zflags | (flt ? SIFT_SLA_FLOAT : 0);
	if (flt)
	{
		la->sum_f = pm->u.f.sum_hi + pm->u.f.sum_lo;
		if (pm->count_nonnull > 0)
		{
			memcpy(&la->min, &pm->u.f.min_f, sizeof(int64));
			memcpy(&la->max, &pm->u.f.max_f, sizeof(int64));
		}
	}
	else
	{
		la->sum = sift_i128_from_parts(pm->u.i.sum_hi, (uint64) pm->u.i.sum_lo);
		if (pm->count_nonnull > 0)
		{
			la->min = pm->u.i.min_i;
			la->max = pm->u.i.max_i;
		}
	}
}

void
sift_f2s_preagg_measures_to_leaves(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
								   const int *meas_map, const SiftScopeShape *shape,
								   uint8 extra_zflags, SiftScopeLeafAgg *leaves)
{
	for (int m = 0; m < shape->nmeas; m++)
	{
		const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, meas_map[m]);
		const bool	flt = ((shape->float_meas >> m) & 1U) != 0;

		fill_measure_leaf(pm, grp->row_count, flt, extra_zflags, &leaves[m]);
	}
}

static void
fill_row_cell_base(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
				   const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand,
				   const PreaggDimMaps *dmaps, uint32 map_slot_mask, SiftScopePreaggCell *cell)
{
	memset(cell, 0, sizeof(*cell));
	cell->member = grp->keys[cand->member_dim];
	cell->row_count = grp->row_count;
	if (sc->time_leaf >= 0 && ((grp->dim_null_mask >> cand->time_dim) & 1U) == 0)
	{
		cell->has_time = true;
		cell->time = sift_scope_scale_time(grp->keys[cand->time_dim], sc->time_unit);
	}
	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const int	pd = cand->dim_map[d];
		const bool	is_null = ((grp->dim_null_mask >> pd) & 1U) != 0;

		if (sc->dim_desc[d].kind == SIFT_SDIM_DICT)
			cell->dim[d] = is_null ? SIFT_SCOPE_DIM_DICT_NULL : dmaps->code[d][(uint32) grp->keys[pd]];
		else
			cell->dim[d] = is_null ? SIFT_SCOPE_DIM_NULL : grp->keys[pd];
	}
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *la = &cell->leaf[m];
		const bool	flt = ((sc->shape.float_meas >> m) & 1U) != 0;

		if ((map_slot_mask >> m) & 1U)
		{
			const bool	has_bins = ((sc->shape.bin_meas >> m) & 1U) != 0;

			la->nnull = grp->row_count;
			la->zflags = SIFT_SLA_SUMSQ_OVF | (flt ? SIFT_SLA_FLOAT : 0) | (has_bins ? SIFT_SLA_BINS : 0);
		}
		else if (cand->meas_map[m] >= 0)
		{
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, cand->meas_map[m]);

			fill_measure_leaf(pm, grp->row_count, flt, SIFT_SLA_SUMSQ_OVF, la);
		}
		else
		{
			const int	d = cand->meas_from_dim[m];
			const bool	is_null = ((grp->dim_null_mask >> d) & 1U) != 0;

			la->zflags = SIFT_SLA_SUMSQ_OVF;
			if (is_null)
				la->nnull = grp->row_count;
			else
			{
				const int64 v = grp->keys[d];

				la->nnull = 0;
				la->sum = (SiftCI128) v * (SiftCI128) grp->row_count;
				la->min = v;
				la->max = v;
			}
		}
	}
}

static void
emit_gran_cells(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
				const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand,
				const PreaggDimMaps *dmaps, SiftScopePreaggCellFn emit, void *ctx)
{
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		SiftScopePreaggCell cell;

		if (grp->row_count == 0 || ((grp->dim_null_mask >> cand->member_dim) & 1U) != 0)
			continue;
		fill_row_cell_base(cd, grp, sc, cand, dmaps, 0, &cell);
		emit(ctx, &cell);
	}
}

static uint64
row_group_hash(const SiftPreaggGroupHdr *grp, int row_ndims, uint16 row_null_mask)
{
	uint64		h = sift_fmix64((uint64) row_null_mask + 1);

	for (int d = 0; d < row_ndims; d++)
		h = sift_fmix64(h ^ (((row_null_mask >> d) & 1U) != 0 ? UINT64_C(0x9e3779b97f4a7c15) : (uint64) grp->keys[d]));
	return h;
}

static bool
row_group_equal(const SiftPreaggGroupHdr *a, const SiftPreaggGroupHdr *b, int row_ndims, uint16 row_null_mask)
{
	if ((b->dim_null_mask & ((1U << row_ndims) - 1U)) != row_null_mask)
		return false;
	for (int d = 0; d < row_ndims; d++)
		if (((row_null_mask >> d) & 1U) == 0 && a->keys[d] != b->keys[d])
			return false;
	return true;
}

typedef struct MapGranAssembled
{
	SiftScopePreaggCell *cells;
	uint32		ncells;
} MapGranAssembled;

static bool
assemble_map_gran(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
				  const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand,
				  const PreaggDimMaps *dmaps, uint32 map_slot_mask, MapGranAssembled *out)
{
	const int	key_dim = cand->key_dim;
	const uint16 row_mask = (uint16) ((1U << key_dim) - 1U);
	uint32		nsentinel = 0;
	uint32		ht_cap = 16;
	uint32	   *ht;
	const SiftPreaggGroupHdr **sent_grps;
	uint32	   *filled_mask;
	SiftScopePreaggCell *cells;
	uint32		n = 0;

	out->cells = NULL;
	out->ncells = 0;
	if (gran->ncells == 0)
		return true;
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if (grp->row_count > 0 && ((grp->dim_null_mask >> cand->member_dim) & 1U) == 0 &&
			((grp->dim_null_mask >> key_dim) & 1U) != 0)
			nsentinel++;
	}
	if (nsentinel == 0)
		return true;
	while (ht_cap < nsentinel * 2)
		ht_cap <<= 1;
	ht = palloc_array(uint32, ht_cap);
	memset(ht, 0xFF, ht_cap * sizeof(uint32));
	sent_grps = palloc_array(const SiftPreaggGroupHdr *, nsentinel);
	filled_mask = palloc0_array(uint32, nsentinel);
	cells = palloc_array(SiftScopePreaggCell, nsentinel);

	/* Pass 1: sentinel cells (key_dim IS NULL) establish exact per-fact row_count and scalar measures. */
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint16		rnull;
		uint32		slot;

		if (grp->row_count == 0 || ((grp->dim_null_mask >> cand->member_dim) & 1U) != 0 ||
			((grp->dim_null_mask >> key_dim) & 1U) == 0)
			continue;
		if (!validate_row_group(cd, grp, sc, cand, dmaps))
			return false;
		rnull = grp->dim_null_mask & row_mask;
		slot = (uint32) (row_group_hash(grp, key_dim, rnull) & (ht_cap - 1));
		while (ht[slot] != UINT32_MAX)
		{
			if (row_group_equal(grp, sent_grps[ht[slot]], key_dim, rnull))
				return false;
			slot = (slot + 1) & (ht_cap - 1);
		}
		ht[slot] = n;
		sent_grps[n] = grp;
		fill_row_cell_base(cd, grp, sc, cand, dmaps, map_slot_mask, &cells[n]);
		n++;
	}

	/* Pass 2: element cells (key_dim IS NOT NULL) fold map measures and bucket counts into their fact cell. */
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		const SiftPreaggMeasure *pm;
		int16		mslot;
		uint16		rnull;
		uint32		hslot;
		uint32		idx = UINT32_MAX;
		SiftScopeLeafAgg *la;
		bool		flt;
		bool		has_bins;

		if (grp->row_count == 0 || ((grp->dim_null_mask >> cand->member_dim) & 1U) != 0 ||
			((grp->dim_null_mask >> key_dim) & 1U) != 0)
			continue;
		if ((uint64) grp->keys[key_dim] >= dmaps->key_n)
			return false;
		mslot = dmaps->key_to_slot[(uint32) grp->keys[key_dim]];
		if (mslot < 0)
			continue;
		rnull = grp->dim_null_mask & row_mask;
		hslot = (uint32) (row_group_hash(grp, key_dim, rnull) & (ht_cap - 1));
		while (ht[hslot] != UINT32_MAX)
		{
			if (row_group_equal(grp, sent_grps[ht[hslot]], key_dim, rnull))
			{
				idx = ht[hslot];
				break;
			}
			hslot = (hslot + 1) & (ht_cap - 1);
		}
		if (idx == UINT32_MAX || (filled_mask[idx] & (UINT32_C(1) << mslot)) != 0)
			return false;
		pm = sift_pag_measure(cd, grp, cand->map_meas_idx);
		if ((pm->flags & (SIFT_PM_SUM_OVERFLOW | SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) != 0 ||
			pm->count_nonnull > cells[idx].row_count)
			return false;
		flt = ((sc->shape.float_meas >> mslot) & 1U) != 0;
		has_bins = ((sc->shape.bin_meas >> mslot) & 1U) != 0;
		la = &cells[idx].leaf[mslot];
		fill_measure_leaf(pm, cells[idx].row_count, flt, SIFT_SLA_SUMSQ_OVF | (has_bins ? SIFT_SLA_BINS : 0), la);
		if (has_bins)
		{
			const SiftPreaggBins *pb = sift_pag_bins(cd, grp);

			for (int b = 0; b < SIFT_PAG_NBINS; b++)
				la->bin_n[b] = pb->n[b];
		}
		filled_mask[idx] |= UINT32_C(1) << mslot;
	}
	out->cells = cells;
	out->ncells = n;
	return true;
}

static const SiftDerivedRecord *
stored_gran_record(SiftPreaggStored *stored, uint64 gen, uint32 g)
{
	if (!sift_preagg_stored_ensure_ledger(stored))
		return NULL;
	if (stored->cursor != NULL)
		return sift_derived_cursor_find(stored->cursor, &stored->ledger, gen, g, false);
	return sift_derived_granule_record(&stored->ledger, gen, g);
}

typedef struct PreaggRecSpan
{
	SiftDerivedRecord rec;
	uint32		phys_g0;
	uint32		ngrans;
} PreaggRecSpan;

static bool
collect_part_records(SiftPreaggStored *stored, const SiftPartDesc *desc,
					 uint32 phys_lo, uint32 phys_hi, bool whole_part,
					 PreaggRecSpan *recs, uint32 max_recs, uint32 *nrecs_out,
					 uint64 *preagg_bytes_out)
{
	uint32		nrecs = 0;
	uint64		bytes = 0;

	if (stored->has_lookup)
		return false;
	if (!whole_part && stored->granularity != SIFT_PREAGG_GRANULE)
		return false;
	if (stored->ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
	{
		const SiftDerivedRecord *rec;

		if (!whole_part)
			return false;
		rec = sift_preagg_stored_part(stored, desc);
		if (rec == NULL || rec->link.src_dv_gen != 0 || rec->link.src_ndead != 0 ||
			(rec->link.flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) != 0)
			return false;
		recs[0] = (PreaggRecSpan) {.rec = *rec, .phys_g0 = 0, .ngrans = desc->ngranules};
		*nrecs_out = 1;
		*preagg_bytes_out = rec->part.nbytes;
		return true;
	}
	for (uint32 g = phys_lo; g < phys_hi;)
	{
		const SiftDerivedRecord *rec = stored_gran_record(stored, desc->part_gen, g);
		uint32		span;
		uint32		rec_end;
		uint32		take;

		if (rec == NULL || rec->link.derived_gen == 0 ||
			!sift_preagg_dv_current(rec, desc) ||
			rec->link.src_dv_gen != 0 || rec->link.src_ndead != 0 ||
			(rec->link.flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) != 0)
			return false;
		span = sift_derived_granule_span(rec);
		rec_end = rec->granule + span;
		if (span == 0 || rec->granule > g || rec_end <= g || rec_end > desc->ngranules || nrecs >= max_recs)
			return false;
		take = Min(rec_end, phys_hi) - g;
		recs[nrecs++] = (PreaggRecSpan) {.rec = *rec, .phys_g0 = g, .ngrans = take};
		bytes += (rec->part.nbytes * take) / Max(rec->part.ngranules, 1);
		g += take;
	}
	*nrecs_out = nrecs;
	*preagg_bytes_out = bytes;
	return nrecs > 0;
}

typedef struct PreaggReadRec
{
	SiftPreaggPart *pp;
	PreaggDimMaps dmaps;
	SiftPreaggGran *grans;
	MapGranAssembled *map_grans;
	uint32		ngrans;
} PreaggReadRec;

bool
sift_f2s_part_preagg(void *arg, uint32 base_gidx, uint32 ngranules, SiftScopePreaggCellFn emit, void *ctx)
{
	SiftF2ScopeParts *p = (SiftF2ScopeParts *) arg;
	SiftF2ScopeSiblingPreagg *sp = p->sibling_preagg;
	uint32		g0 = 0;
	uint32		phys_lo;
	uint32		phys_hi;
	bool		whole_part;
	uint64		base_bytes;
	uint64		sub_nrows;
	SiftF2ScopeSlot *s;

	if (sp == NULL || sp->ncands == 0 || p->view != SIFT_F2S_VIEW_NEW || p->excl_leaf >= 0 || ngranules == 0)
		return false;
	s = sift_f2s_slot_of(p, base_gidx, &g0);
	if (s == NULL || g0 + ngranules > s->ng)
		return false;
	phys_lo = s->phys_first + g0;
	phys_hi = phys_lo + ngranules;
	if (phys_hi > s->d.ngranules)
		return false;
	if (s->d.level == 0 || s->d.ndead != 0 || s->d.dv_blk != InvalidBlockNumber ||
		s->d.col_delta_blk != InvalidBlockNumber || sift_f2s_view_counts_cells(p, s))
		return false;
	if (!slot_leaves_direct_exact(p, s, sp))
		return false;

	whole_part = (phys_lo == 0 && phys_hi == s->d.ngranules);
	base_bytes = whole_part ? s->d.nbytes : (s->d.nbytes * ngranules) / Max(s->d.ngranules, 1);
	sub_nrows = whole_part ? s->d.nrows : (s->d.nrows * ngranules) / Max(s->d.ngranules, 1);

	for (int i = 0; i < sp->ncands; i++)
	{
		SiblingPreaggCand *cand = &sp->cands[i];
		PreaggRecSpan recs[SIFT_SCOPE_L1_CAP];
		uint32		nrecs = 0;
		uint64		preagg_bytes = 0;
		MemoryContext old;
		PreaggReadRec *read_recs;
		uint64		total_cells = 0;
		bool		ok = true;

		if (!collect_part_records(&cand->stored, &s->d, phys_lo, phys_hi, whole_part,
								  recs, SIFT_SCOPE_L1_CAP, &nrecs, &preagg_bytes))
			continue;
		if (base_bytes > 0 && preagg_bytes >= base_bytes)
			continue;

		MemoryContextReset(sp->read_cx);
		old = MemoryContextSwitchTo(sp->read_cx);
		read_recs = palloc0_array(PreaggReadRec, nrecs);
		for (uint32 r = 0; r < nrecs && ok; r++)
		{
			const SiftDerivedRecord *rec = &recs[r].rec;
			const bool	sliced = sift_derived_is_slice(rec);
			const bool	use_rollup = (!whole_part || sliced) && (rec->link.flags & SIFT_DERIVED_PART_PARTIALS) != 0;
			const uint16 tag = use_rollup ? SEC_PREAGG_ROLLUP : SEC_PREAGG;
			SiftPart   *ppart = sift_part_open_desc(cand->stored.index, &rec->part,
													sift_derived_part_id(cand->stored.index));
			SiftPreaggPart *pp = sift_preagg_part_open_section(cand->stored.index, ppart, tag);
			const bool	per_gran = cand->stored.granularity == SIFT_PREAGG_GRANULE || sliced || use_rollup;
			const uint32 rg0 = per_gran ? sift_derived_payload_slot(rec, recs[r].phys_g0) : 0;
			const uint32 rg1 = per_gran ? rg0 + recs[r].ngrans : (pp != NULL ? pp->hdr.ngranules : 0);

			if (pp == NULL || rg1 > pp->hdr.ngranules || cand->cube >= pp->hdr.ncubes ||
				!sift_preagg_same_cube(&cand->stored.plan_layout.cube[cand->cube], &pp->cube[cand->cube]) ||
				!load_dim_maps(p, s, sp, cand->stored.index, ppart, &pp->cube[cand->cube], cand, &read_recs[r].dmaps))
			{
				ok = false;
				break;
			}
			read_recs[r].pp = pp;
			read_recs[r].ngrans = rg1 - rg0;
			read_recs[r].grans = palloc0_array(SiftPreaggGran, Max(read_recs[r].ngrans, 1));
			if (sp->has_maps)
				read_recs[r].map_grans = palloc0_array(MapGranAssembled, Max(read_recs[r].ngrans, 1));
			for (uint32 g = rg0; g < rg1; g++)
			{
				SiftPreaggGran *gran = &read_recs[r].grans[g - rg0];

				sift_preagg_gran_read(cand->stored.index, pp, cand->cube, g, gran);
				total_cells += gran->ncells;
				if (total_cells * 4 > sub_nrows)
				{
					ok = false;
					break;
				}
				if (sp->has_maps)
				{
					if (!assemble_map_gran(&pp->cube[cand->cube], gran, p->sc, cand, &read_recs[r].dmaps,
										   sp->map_slot_mask, &read_recs[r].map_grans[g - rg0]))
					{
						ok = false;
						break;
					}
				}
				else if (!validate_gran_cells(&pp->cube[cand->cube], gran, p->sc, cand, &read_recs[r].dmaps))
				{
					ok = false;
					break;
				}
			}
		}
		MemoryContextSwitchTo(old);
		if (!ok)
			continue;
		for (uint32 r = 0; r < nrecs; r++)
		{
			const SiftPreaggCubeDesc *cd = &read_recs[r].pp->cube[cand->cube];

			for (uint32 g = 0; g < read_recs[r].ngrans; g++)
			{
				if (sp->has_maps)
				{
					const MapGranAssembled *mg = &read_recs[r].map_grans[g];

					for (uint32 c = 0; c < mg->ncells; c++)
						emit(ctx, &mg->cells[c]);
				}
				else
					emit_gran_cells(cd, &read_recs[r].grans[g], p->sc, cand, &read_recs[r].dmaps, emit, ctx);
			}
		}
		MemoryContextReset(sp->read_cx);
		return true;
	}
	return false;
}
