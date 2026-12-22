/*
 * col/f2/scope/sibling_preagg.c - discover covering sibling sift_preagg indexes on the same base sift_col
 * and fold their settled per-part cubes into sift_scope builds and refreshes without decoding raw base granules.
 */
#include "postgres.h"

#include "col/f2/agg/preagg_source.h"
#include "col/f2/cube/int.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/sibling_preagg.h"
#include "core/memtrack.h"

typedef struct SiblingPreaggCand
{
	SiftPreaggStored stored;
	int			cube;
	int			member_dim;
	int			time_dim;
	int			dim_map[SIFT_SCOPE_DIMS_CAP];
	int			meas_map[SIFT_SCOPE_MEAS_CAP];
} SiblingPreaggCand;

struct SiftF2ScopeSiblingPreagg
{
	MemoryContext cx;
	MemoryContext read_cx;
	int			ncands;
	SiblingPreaggCand *cands;
};

static bool
dim_kind_matches(const SiftColDef *col, SiftPreaggDimKind kind)
{
	if (kind == SIFT_PDIM_INT64)
		return true;
	return col->type == SIFT_COLT_DATE && kind == SIFT_PDIM_DATE_DAY;
}

static bool
match_cube(const SiftPreaggCubeDesc *cd, const SiftF2Store *store, const SiftF2ScopeCfg *sc, SiblingPreaggCand *cand)
{
	int			m_dim = -1;
	int			t_dim = -1;

	if ((cd->flags & SIFT_PCUBE_KIND) != 0)
		return false;
	for (int d = 0; d < cd->ndims; d++)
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

		for (int d = 0; d < cd->ndims; d++)
		{
			if (cd->dim_leaf[d] == sc->time_leaf && dim_kind_matches(tc, cd->dim_kind[d]))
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
		const SiftColDef *dc = &store->schema->cols[leaf];
		int			found = -1;

		for (int d = 0; d < cd->ndims; d++)
		{
			if (cd->dim_leaf[d] == leaf && dim_kind_matches(dc, cd->dim_kind[d]))
			{
				found = d;
				break;
			}
		}
		if (found < 0)
			return false;
		cand->dim_map[sd] = found;
	}
	for (int sm = 0; sm < sc->shape.nmeas; sm++)
	{
		const int	leaf = sc->meas_leaf[sm];
		const bool	want_flt = ((sc->shape.float_meas >> sm) & 1U) != 0;
		int			found = -1;

		for (int pm = 0; pm < cd->nmeasures; pm++)
		{
			const SiftPreaggMeasKind mk = cd->meas_kind[pm];
			const bool	is_flt = mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8;
			const bool	is_int = mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64;

			if (cd->meas_leaf[pm] == leaf && (want_flt ? is_flt : is_int))
			{
				found = pm;
				break;
			}
		}
		if (found < 0)
			return false;
		cand->meas_map[sm] = found;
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

	if (heap == NULL || base == NULL || store == NULL || sc == NULL ||
		excl_leaf >= 0 || sc->predicate != NIL || sc->mem != NULL ||
		sc->shape.nrollups != 0 || sc->shape.bin_meas != 0 || sc->shape.ndsets > 1 ||
		sc->map_meas != NULL || sc->list_meas != NULL || sc->path_meas != 0)
		return NULL;
	for (int d = 0; d < sc->shape.ndims; d++)
		if (sc->dim_desc[d].kind != SIFT_SDIM_INT)
			return NULL;

	oids = sift_preagg_stored_candidates(heap, InvalidOid, NIL);
	if (oids == NIL)
		return NULL;

	const int	n_oids = list_length(oids);

	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope sibling preagg");
	old = MemoryContextSwitchTo(cx);
	sp = palloc0_object(SiftF2ScopeSiblingPreagg);
	sp->cx = cx;
	sp->cands = palloc_array(SiblingPreaggCand, n_oids);

	PG_TRY();
	{
		for (int i = 0; i < n_oids; i++)
		{
			Oid			oid = list_nth_oid(oids, i);
			SiblingPreaggCand cand = {0};
			int			matched_cube = -1;

			if (!sift_preagg_stored_open(&cand.stored, heap, base, oid, NIL, -1))
				continue;
			if (cand.stored.granularity != SIFT_PREAGG_PART)
			{
				sift_preagg_stored_close(&cand.stored);
				continue;
			}
			for (int k = 0; k < cand.stored.plan_layout.ncubes; k++)
			{
				if (match_cube(&cand.stored.plan_layout.cube[k], store, sc, &cand))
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
slot_leaves_direct_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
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
	return true;
}

static bool
validate_gran_cells(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
					const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand)
{
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if (grp->row_count == 0 || ((grp->dim_null_mask >> cand->member_dim) & 1U) != 0)
			continue;
		if (sc->time_leaf >= 0 && ((grp->dim_null_mask >> cand->time_dim) & 1U) == 0)
		{
			const int64 t = sift_scope_scale_time(grp->keys[cand->time_dim], sc->time_unit);

			if (!sift_day_time_ok(t))
				return false;
		}
		for (int m = 0; m < sc->shape.nmeas; m++)
		{
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, cand->meas_map[m]);

			if (pm->flags & (SIFT_PM_SUM_OVERFLOW | SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF))
				return false;
		}
	}
	return true;
}

void
sift_f2s_preagg_measures_to_leaves(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
								   const int *meas_map, const SiftScopeShape *shape,
								   uint8 extra_zflags, SiftScopeLeafAgg *leaves)
{
	for (int m = 0; m < shape->nmeas; m++)
	{
		const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, meas_map[m]);
		SiftScopeLeafAgg *la = &leaves[m];
		const bool	flt = ((shape->float_meas >> m) & 1U) != 0;

		la->nnull = grp->row_count - pm->count_nonnull;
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
}

static void
emit_gran_cells(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
				const SiftF2ScopeCfg *sc, const SiblingPreaggCand *cand,
				SiftScopePreaggCellFn emit, void *ctx)
{
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		SiftScopePreaggCell cell = {0};

		if (grp->row_count == 0 || ((grp->dim_null_mask >> cand->member_dim) & 1U) != 0)
			continue;
		cell.member = grp->keys[cand->member_dim];
		cell.row_count = grp->row_count;
		if (sc->time_leaf >= 0 && ((grp->dim_null_mask >> cand->time_dim) & 1U) == 0)
		{
			cell.has_time = true;
			cell.time = sift_scope_scale_time(grp->keys[cand->time_dim], sc->time_unit);
		}
		for (int d = 0; d < sc->shape.ndims; d++)
		{
			const int	pd = cand->dim_map[d];

			cell.dim[d] = ((grp->dim_null_mask >> pd) & 1U) != 0 ? SIFT_SCOPE_DIM_NULL : grp->keys[pd];
		}
		sift_f2s_preagg_measures_to_leaves(cd, grp, cand->meas_map, &sc->shape, SIFT_SLA_SUMSQ_OVF, cell.leaf);
		emit(ctx, &cell);
	}
}

bool
sift_f2s_part_preagg(void *arg, uint32 base_gidx, uint32 ngranules, SiftScopePreaggCellFn emit, void *ctx)
{
	SiftF2ScopeParts *p = (SiftF2ScopeParts *) arg;
	SiftF2ScopeSiblingPreagg *sp = p->sibling_preagg;
	uint32		g0 = 0;
	SiftF2ScopeSlot *s;

	if (sp == NULL || sp->ncands == 0 || p->view != SIFT_F2S_VIEW_NEW || p->predicate != NULL || p->excl_leaf >= 0)
		return false;
	s = sift_f2s_slot_of(p, base_gidx, &g0);
	if (s == NULL || g0 != 0 || s->phys_first != 0 || s->ng != ngranules || s->ng != s->d.ngranules)
		return false;
	if (s->d.level == 0 || s->d.ndead != 0 || s->d.dv_blk != InvalidBlockNumber ||
		s->d.col_delta_blk != InvalidBlockNumber || sift_f2s_view_counts_cells(p, s))
		return false;
	if (!slot_leaves_direct_exact(p, s))
		return false;

	for (int i = 0; i < sp->ncands; i++)
	{
		SiblingPreaggCand *cand = &sp->cands[i];
		const SiftDerivedRecord *rec = sift_preagg_stored_part(&cand->stored, &s->d);
		MemoryContext old;
		SiftPart   *ppart;
		SiftPreaggPart *pp;
		SiftPreaggGran gran = {0};

		if (rec == NULL || rec->link.src_dv_gen != 0 || rec->link.src_ndead != 0 ||
			(rec->link.flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) != 0)
			continue;

		MemoryContextReset(sp->read_cx);
		old = MemoryContextSwitchTo(sp->read_cx);
		ppart = sift_part_open_desc(cand->stored.index, &rec->part, sift_derived_part_id(cand->stored.index));
		pp = sift_preagg_part_open(cand->stored.index, ppart);
		if (pp == NULL || cand->cube >= pp->hdr.ncubes ||
			!sift_preagg_same_cube(&cand->stored.plan_layout.cube[cand->cube], &pp->cube[cand->cube]))
		{
			MemoryContextSwitchTo(old);
			continue;
		}
		sift_preagg_gran_read(cand->stored.index, pp, cand->cube, 0, &gran);
		if (!validate_gran_cells(&pp->cube[cand->cube], &gran, p->sc, cand))
		{
			MemoryContextSwitchTo(old);
			continue;
		}
		MemoryContextSwitchTo(old);
		emit_gran_cells(&pp->cube[cand->cube], &gran, p->sc, cand, emit, ctx);
		MemoryContextReset(sp->read_cx);
		return true;
	}
	return false;
}
