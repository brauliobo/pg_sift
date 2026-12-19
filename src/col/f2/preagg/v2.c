/*
 * col/f2/preagg/v2.c - building the cells of SEC_PREAGG version 2 (col/f2/preagg/v2.h).
 */
/* check-memory: allow-allocs the groups of a granule: at most the rows of one granule, 8192 */
#include <math.h>

#include "core/host.h"

#include "col/api/leaf.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2_int.h"
#include "core/bounds.h"
#include "core/hash.h"
#include "core/int128.h"
#include "core/limits.h"
#include "col/f2/preagg/build_stream.h"
#include "col/f2/preagg/cube_dims.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/sketch.h"
#include "core/memtrack.h"
#include "core/spool.h"

/* ---- the cells of a granule ---- */

typedef struct Grp
{
	uint64		rows;
	uint64		fact_count;
	uint16		nullmask;
	uint8		flags;
	int64		key[SIFT_PREAGG_MAX_DIMS];
	SiftPreaggMeasure	   *m;
	SiftPreaggMeasure	   *fm;
	SiftPreaggDistinct    *d;
	SiftPreaggSketch *sketch;
	SiftPreaggBins bins;
	SiftPreaggBins fact_bins;
	SiftPreaggElemEnum elem_enum;
	uint32		enum_nn[SIFT_PAG_ENUM_SLOTS];
	int			rf_row;			/* row index r + 1 owning rf_slot, 0: none */
	int			rf_slot;
} Grp;

typedef struct RowFactAcc
{
	uint64		group;
	SiftPagFacts f;
} RowFactAcc;

typedef struct GranCtx
{
	const SiftPreaggCubeDesc *cd;
	const SiftPreaggSketchSpec *sketches;
	const SiftColIn *cols;
	const SiftDictEnc *const *dicts;
	const SiftColIn *len;		/* of a cube of elements, the column of the lengths of its arrays */
	Grp		   *grp;
	uint32		grp_cap;
	SiftPreaggEngine engine;
	RowFactAcc *rfa;
	int			rfa_cap;
	bool		packed_distinct;
	bool		extrema_counts;
	bool		fact_rollup;
	uint32		enum_dict_n;
	uint64		enum_hash[SIFT_PAG_ENUM_SLOTS];
} GranCtx;

SiftPreaggBuild *
sift_preagg_v2_begin(const SiftPreaggPlan *plan, uint32 ngranules, SiftPreaggBudget *budget)
{
	SiftPreaggBuild *b = palloc0(sizeof(SiftPreaggBuild));

	b->own.slack = SIFT_PAG_BUDGET_SLACK;
	b->budget = budget != NULL ? budget : &b->own;
	b->cx = CurrentMemoryContext;
	b->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg v2 granule");
	b->plan = *plan;
	b->ng = ngranules;
	sift_part_buf_reserve(&b->dist, 1024);
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];

		b->first[k] = palloc0(((Size) ngranules + 1) * sizeof(uint32));
		sift_part_buf_reserve(&b->cells[k], 1024);
		b->flags |= (cd->ndims > 1 ? SIFT_PAG_HAS_MULTIKEY : 0) | (cd->ndistinct > 0 ? SIFT_PAG_HAS_DISTINCT : 0);
		if (plan->packed_distinct && cd->ndistinct > 0)
			b->flags |= SIFT_PAG_HAS_PACKED_DIST;
		for (int m = 0; m < cd->nmeasures; m++)
			b->flags |= cd->meas_kind[m] >= SIFT_PMEAS_F4 ? SIFT_PAG_HAS_FLOAT : 0;
	}
	return b;
}

/* The value of row r of a dimension or distinct column: false for NULL; a NULL flag always has one */
static bool
col_value(const SiftColIn *c, SiftPreaggDimKind kind, int r, int64 *v)
{
	return sift_pag_col_dim_value(c, kind, r, v);
}

typedef struct GranuleKey
{
	GranCtx    *granule;
	const int64 *key;
	uint16		nullmask;
} GranuleKey;

static bool
granule_key_equal(const void *probe, uint64 i)
{
	const GranuleKey *key = probe;
	const Grp  *group = &key->granule->grp[i];

	return group->nullmask == key->nullmask && memcmp(group->key, key->key, sizeof(int64) * key->granule->cd->ndims) == 0;
}

static void
granule_group_init(const void *probe, uint64 id)
{
	const GranuleKey *key = probe;
	const SiftPreaggCubeDesc *cd = key->granule->cd;
	GranCtx    *x = key->granule;
	Grp        *group;

	if (id == x->grp_cap)
	{
		uint32 cap = Min(Max(x->grp_cap * 2, 16), cd->max_groups_per_gran);

		x->grp = x->grp != NULL ? repalloc_array(x->grp, Grp, cap) : palloc_array(Grp, cap);
		x->grp_cap = cap;
	}
	group = &x->grp[id];
	*group = (Grp) {
		.nullmask = key->nullmask,
		.m = palloc0(Max(cd->nmeasures, 1) * sizeof(SiftPreaggMeasure)),
		.fm = (cd->flags & SIFT_PCUBE_PER_FACT) ? palloc0(Max(cd->nmeasures, 1) * sizeof(SiftPreaggMeasure)) : NULL,
		.d = palloc0(Max(sift_pag_cell_ndist(cd), 1) * sizeof(SiftPreaggDistinct)),
		.sketch = cd->nsketches ? palloc0_array(SiftPreaggSketch, cd->nsketches) : NULL
	};
	memcpy(group->key, key->key, sizeof(int64) * cd->ndims);
}

static Grp *
group_of(GranCtx *x, uint16 nullmask, const int64 *key)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	uint64		id;

	if (cd->ndims == 0)
	{
		if (x->engine.ngroups == 0)
		{
			if (cd->max_groups_per_gran == 0)
				return NULL;
			granule_group_init(&(GranuleKey) {x, key, 0}, 0);
			x->engine.ngroups = 1;
		}
		if (MemoryContextMemAllocated(x->engine.cx, false) > SIFT_PAG_AGG_CAP)
			return NULL;
		return &x->grp[0];
	}
	id = sift_preagg_engine_group(&x->engine, sift_preagg_key_hash(nullmask, key, cd->ndims),
								  &(GranuleKey) {x, key, nullmask},
								  granule_key_equal, granule_group_init, cd->max_groups_per_gran);
	if (id == PG_UINT64_MAX || MemoryContextMemAllocated(x->engine.cx, false) > SIFT_PAG_AGG_CAP)
		return NULL;
	return &x->grp[id];
}

static bool
fold_row(GranCtx *x, int r, int e, Grp *g, RowFactAcc *rf)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	int			bin = SIFT_PAG_NBINS;
	int			eslot = -1;

	if (rf != NULL && MemoryContextMemAllocated(x->engine.cx, false) > SIFT_PAG_AGG_CAP)
		return false;
	g->rows++;
	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
	{
		const SiftColIn *c = &x->cols[cd->enum_leaf];
		const int	dr = c->group1 == 0 ? r : e;
		int64		v;

		if (col_value(c, SIFT_PDIM_DICT32, dr, &v))
		{
			const SiftDictEnc *dict = x->dicts[cd->enum_leaf];
			const uint32 code = (uint32) v;
			const uint64 h = code < x->enum_dict_n ? x->enum_hash[code] : sift_pag_enum_hash(dict->p[code], dict->len[code]);
			int			s;

			for (s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
				if (g->elem_enum.hash[s] == h || g->elem_enum.hash[s] == 0)
				{
					g->elem_enum.hash[s] = h;
					g->elem_enum.cnt[s]++;
					eslot = s;
					break;
				}
			if (s == SIFT_PAG_ENUM_SLOTS)
				return false;
		}
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		const SiftColIn *c = &x->cols[cd->meas_leaf[m]];
		const int	mr = c->group1 == 0 ? r : e;

		if (c->isnull != NULL && c->isnull[mr])
			continue;
		if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
		{
			sift_preagg_add_f8(&g->m[m], c->f[mr], true, cd->meas_kind[m] == SIFT_PMEAS_F4);
			if (rf != NULL)
				sift_pag_fact_add_f8(&rf->f.fsum[m], &rf->f.fcomp[m], &rf->f.flags[m], ++rf->f.cnt[m], c->f[mr], sift_nan_op(true, cd->meas_kind[m] == SIFT_PMEAS_F4));
		}
		else
		{
			sift_preagg_add_i64(&g->m[m], c->i[mr]);
			if (rf != NULL)
			{
				rf->f.cnt[m]++;
				sift_pag_sum_add(&rf->f.isum_lo[m], &rf->f.isum_hi[m], c->i[mr]);
			}
		}
		if (cd->bin_meas == m + 1)
		{
			bin = cd->meas_kind[m] >= SIFT_PMEAS_F4 ? sift_pag_bin_f8(cd->bin_cut, c->f[mr]) : sift_pag_bin_i64(cd->bin_cut, c->i[mr]);
			g->bins.n[bin]++;
			if (eslot >= 0 && (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN))
				g->enum_nn[eslot]++;
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const SiftColIn *c = &x->cols[cd->dist_leaf[d]];
		const int	dr = c->group1 == 0 ? r : e;
		const int	slot = cd->bin_meas != 0 ? d * (SIFT_PAG_NBINS + 1) + bin : d;
		int64		v;

		if (col_value(c, SIFT_PDIM_INT64, dr, &v))
		{
			g->d[slot].packed = x->packed_distinct;
			sift_preagg_distinct_add(&g->d[slot], v, c->kind == SIFT_CELL_STR ? x->dicts[cd->dist_leaf[d]] : NULL, 1);
			if (MemoryContextMemAllocated(x->engine.cx, false) > SIFT_PAG_AGG_CAP)
				return false;
		}
	}
	for (int i = 0; i < cd->nsketches; i++)
	{
		const SiftPreaggSketchSpec *spec = &x->sketches[i];
		const SiftColIn *c = &x->cols[spec->leaf];

		sift_preagg_sketch_add(&g->sketch[i], spec, c, x->dicts != NULL ? x->dicts[spec->leaf] : NULL,
							  c->group1 == 0 ? r : e, x->engine.cx);
		if (MemoryContextMemAllocated(x->engine.cx, false) > SIFT_PAG_AGG_CAP)
			return false;
	}
	return true;
}

static void
flush_row_facts(const SiftPreaggCubeDesc *cd, Grp *groups, const RowFactAcc *rfa, int nrfa)
{
	for (int k = 0; k < nrfa; k++)
	{
		Grp		   *g = &groups[rfa[k].group];

		g->rf_row = 0;
		g->fact_count++;
		for (int m = 0; m < cd->nmeasures; m++)
		{
			double		favg;

			if (rfa[k].f.cnt[m] == 0)
				continue;
			favg = sift_pag_facts_mean(&rfa[k].f, m, cd->meas_kind[m] >= SIFT_PMEAS_F4);
			sift_preagg_add_f8(&g->fm[m], favg, true, cd->meas_kind[m] == SIFT_PMEAS_F4);
			if (cd->bin_meas == m + 1)
				g->fact_bins.n[sift_pag_bin_f8(cd->bin_cut, favg)]++;
		}
	}
}

static int
grp_cmp(const void *a, const void *b)
{
	const Grp  *x = a,
			   *y = b;

	return sift_preagg_key_cmp(x->nullmask, x->key, y->nullmask, y->key, SIFT_PREAGG_MAX_DIMS);
}

static void
put_group(SiftPartBuf *cells, SiftPartBuf *dist, const GranCtx *x, Grp *g)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	const uint32 nd = sift_pag_cell_ndist(cd);
	const uint64 gh_off = cells->len;
	const uint32 extrema = x->extrema_counts ? UINT32_MAX : ~SIFT_PM_EXTREMA_MASK;
	SiftPreaggGroupHdr gh = {.row_count = g->rows,.dim_null_mask = g->nullmask};

	memcpy(gh.keys, g->key, sizeof(gh.keys));
	for (uint32 slot = 0; slot < nd; slot++)
		gh.flags |= g->d[slot].over ? SIFT_PGRP_DIST_OVERFLOW : 0;
	sift_part_buf_append(cells, &gh, sizeof(gh));
	for (int m = 0; m < cd->nmeasures; m++)
	{
		SiftPreaggMeasure pm = g->m[m];

		pm.flags &= extrema;
		if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
			pm.flags |= SIFT_PM_IS_FLOAT;
		else if (cd->meas_kind[m] == SIFT_PMEAS_NUM64)
		{
			pm.flags |= SIFT_PM_IS_NUM64;
			pm.scale = x->cols[cd->meas_leaf[m]].scale;
		}
		sift_part_buf_append(cells, &pm, sizeof(pm));
	}
	sift_part_buf_append(cells, &g->bins, sift_pag_bins_size(cd));
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		sift_part_buf_append(cells, &g->fact_count, sizeof(g->fact_count));
		for (int m = 0; m < cd->nmeasures; m++)
		{
			SiftPreaggMeasure pm = g->fm[m];

			pm.flags = (pm.flags & extrema) | SIFT_PM_IS_FLOAT;

			sift_part_buf_append(cells, &pm, sizeof(pm));
		}
		sift_part_buf_append(cells, &g->fact_bins, sift_pag_bins_size(cd));
		if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
			sift_part_buf_append(cells, &g->elem_enum, sizeof(g->elem_enum));
		if (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN)
			sift_part_buf_append(cells, g->enum_nn, sizeof(g->enum_nn));
	}
	for (int i = 0; i < cd->nsketches; i++)
	{
		const SiftPreaggSketchRef ref = sift_preagg_sketch_write(&g->sketch[i], &x->sketches[i], dist);

		sift_part_buf_append(cells, &ref, sizeof(ref));
	}
	for (uint32 slot = 0; slot < nd; slot++)
	{
		const int	d = cd->bin_meas != 0 ? (int) (slot / (SIFT_PAG_NBINS + 1)) : (int) slot;
		const SiftPreaggDistRef ref = sift_preagg_distinct_write(dist, &g->d[slot], x->cols[cd->dist_leaf[d]].kind == SIFT_CELL_STR ? x->dicts[cd->dist_leaf[d]] : NULL);

		if (ref.mode == SIFT_PDIST_OVERFLOW)
			((SiftPreaggGroupHdr *) (cells->data + gh_off))->flags |= SIFT_PGRP_DIST_OVERFLOW;
		sift_part_buf_append(cells, &ref, sizeof(ref));
	}
}

static bool
tags_exact(const SiftColIn *col, const SiftColIn *len, int nrows, int nvals, const bool *selected)
{
	if (col->tag == NULL)
		return true;
	if (selected == NULL || col->group1 == 0)
	{
		const int n = col->group1 == 0 ? nrows : nvals;

		for (int r = 0; r < n; r++)
			if ((selected == NULL || selected[r]) && col->tag[r] != 0 && col->tag[r] != SIFT_COLTAG_JNULL)
				return false;
	}
	else
		for (int r = 0; r < nrows; r++)
		{
			if (!selected[r])
				continue;
			for (uint32 e = len->eoff[r] - len->eoff[0]; e < len->eoff[r + 1] - len->eoff[0]; e++)
				if (col->tag[e] != 0 && col->tag[e] != SIFT_COLTAG_JNULL)
					return false;
		}
	return true;
}

/* A column the cube reads that holds a value the column cannot keep leaves the granule out */
static bool
cols_exact(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, const SiftColIn *len, int nrows, int nvals, const bool *selected)
{
	for (int i = 0; i < cd->ndims + cd->nmeasures + cd->ndistinct; i++)
	{
		const int	leaf = i < cd->ndims ? cd->dim_leaf[i] : i < cd->ndims + cd->nmeasures ? cd->meas_leaf[i - cd->ndims] : cd->dist_leaf[i - cd->ndims - cd->nmeasures];
		const SiftColIn *c = &cols[leaf];
		const int	n = c->group1 == 0 ? nrows : nvals;
		const bool *keep = c->group1 == 0 ? selected : NULL;

		if (!tags_exact(c, len, nrows, nvals, selected))
			return false;
		if (i < cd->ndims && (cd->dim_kind[i] == SIFT_PDIM_MONTH || sift_preagg_trunc_stride(cd->dim_kind[i]) != 0))
		{
			if (c->kind != SIFT_CELL_INT)
				return false;
			for (int r = 0; r < n; r++)
			{
				int64 truncated;

				if ((keep != NULL && !keep[r]) || (c->isnull != NULL && c->isnull[r]))
					continue;
				if (cd->dim_kind[i] == SIFT_PDIM_MONTH ? (c->i[r] < SIFT_PAG_MONTH_DAY_MIN || c->i[r] > SIFT_PAG_MONTH_DAY_MAX) :
					!sift_preagg_trunc_value(cd->dim_kind[i], c->i[r], &truncated))
					return false;
			}
		}
	}
	if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && !tags_exact(&cols[cd->enum_leaf], len, nrows, nvals, selected))
		return false;
	return true;
}

/* The element leaf of the cube (last element dim, or meas_leaf[0] for a 0-elem-dim per-fact list cube) */
static int
elem_group_leaf(const SiftPreaggCubeDesc *cd, const SiftColIn *cols)
{
	for (int d = cd->ndims - 1; d >= 0; d--)
		if (cols[cd->dim_leaf[d]].group1 != 0)
			return cd->dim_leaf[d];
	Assert(cd->nmeasures > 0);
	return cd->meas_leaf[0];
}

/* The column of the lengths of the arrays a cube of elements is of */
static const SiftColIn *
elem_lengths(const SiftPreaggCubeDesc *cd, const SiftColIn *cols)
{
	return &cols[cols[elem_group_leaf(cd, cols)].group1 - 1];
}

static bool
cube_exact(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, const SiftColIn *len,
		   int ncols, int nrows, int nvals, const bool *selected)
{
	if (len != NULL)
		for (int r = 0; len->tag != NULL && r < nrows; r++)
			if ((selected == NULL || selected[r]) && len->tag[r] != 0)
				return false;
	if (cd->flags & SIFT_PCUBE_LIST)
		for (int c = 0; c < ncols; c++)
			if (cols[c].group1 == (len - cols) + 1 && !tags_exact(&cols[c], len, nrows, nvals, selected))
				return false;
	return cols_exact(cd, cols, len, nrows, nvals, selected);
}

static RowFactAcc *
row_fact_for(RowFactAcc **rfa, int *nrfa, int *cap, Grp *g, uint64 id, int stamp)
{
	if (g->rf_row == stamp)
		return &(*rfa)[g->rf_slot];
	if (*nrfa == *cap)
	{
		*cap = *cap == 0 ? 16 : *cap * 2;
		*rfa = *rfa == NULL ? palloc(*cap * sizeof(RowFactAcc)) : repalloc(*rfa, *cap * sizeof(RowFactAcc));
	}
	g->rf_row = stamp;
	g->rf_slot = *nrfa;
	(*rfa)[*nrfa] = (RowFactAcc) {.group = id};
	return &(*rfa)[(*nrfa)++];
}

/* Rows [r0, r1) of the granule cube_begin checked */
static bool
fold_rows(GranCtx *x, int r0, int r1, const bool *selected)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	const SiftColIn *len = x->len;
	const bool	row_dim = len != NULL && (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && x->cols[cd->dim_leaf[0]].group1 == 0;
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0;

	for (int r = r0; r < r1; r++)
	{
		const int	first = len != NULL ? (int) (len->eoff[r] - len->eoff[0]) : r;
		const int	end = len != NULL ? (int) (len->eoff[r + 1] - len->eoff[0]) : r + 1;
		int			nrfa = 0;

		if (selected != NULL && !selected[r])
			continue;
		for (int e = first - row_dim; e < end; e++)
		{
			int64		key[SIFT_PREAGG_MAX_DIMS] = {0};
			uint16		nullmask = 0;
			Grp		   *g;

			for (int d = 0; d < cd->ndims; d++)
			{
				const SiftColIn *c = &x->cols[cd->dim_leaf[d]];

				if ((c->group1 != 0 && e < first) || !col_value(c, cd->dim_kind[d], c->group1 == 0 ? r : e, &key[d]))
					nullmask |= (uint16) (1U << d);
			}
			g = group_of(x, nullmask, key);
			if (g == NULL)
				return false;
			if (e < first)
				g->rows++;
			else if (!fold_row(x, r, e, g, per_fact ? row_fact_for(&x->rfa, &nrfa, &x->rfa_cap, g, g - x->grp, r + 1) : NULL))
				return false;
		}
		if (per_fact && nrfa > 0)
			flush_row_facts(cd, x->grp, x->rfa, nrfa);
	}
	return true;
}

/* Check that the cube holds the granule exactly and set up its folding by rows */
static bool
cube_begin(GranCtx *x, int ncols, int nrows, const bool *selected)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	const SiftColIn *cols = x->cols;
	const SiftDictEnc *const *dicts = x->dicts;
	const SiftPreaggSketchSpec *sketches = x->sketches;
	const SiftColIn *len = x->len = (cd->flags & SIFT_PCUBE_ELEMENTS) ? elem_lengths(cd, cols) : NULL;
	const int nvals = len != NULL ? (int) (len->eoff[nrows] - len->eoff[0]) : nrows;
	const bool row_dim = len != NULL && (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && cols[cd->dim_leaf[0]].group1 == 0;

	if (!cube_exact(cd, cols, len, ncols, nrows, nvals, selected))
		return false;
	for (int i = 0; i < cd->nsketches; i++)
	{
		const uint16 leaf = sketches[i].leaf;
		const SiftColIn *col = &cols[leaf];

		if (!sift_preagg_sketch_exact(&sketches[i], col, dicts != NULL ? dicts[leaf] : NULL, col->group1 == 0 ? nrows : nvals))
			return false;
	}
	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
	{
		const SiftDictEnc *ed;

		if (!(cd->flags & SIFT_PCUBE_PER_FACT) || dicts == NULL || (ed = dicts[cd->enum_leaf]) == NULL ||
			cols[cd->enum_leaf].kind != SIFT_CELL_STR || cols[cd->enum_leaf].dcode == NULL)
			return false;
		x->enum_dict_n = Min(ed->n, (uint32) SIFT_PAG_ENUM_SLOTS);
		for (uint32 k = 0; k < x->enum_dict_n; k++)
			x->enum_hash[k] = sift_pag_enum_hash(ed->p[k], ed->len[k]);
	}
	if (nvals == 0 && !row_dim)
	{
		uint8		snull = 0;

		for (int d = 0; d < cd->ndims; d++)
			if (cols[cd->dim_leaf[d]].group1 != 0)
				snull |= (uint8) (1U << d);
		if (group_of(x, snull ? snull : (cd->ndims > 0 ? 1 : 0), (int64[SIFT_PREAGG_MAX_DIMS]) {0}) == NULL)
			return false;
	}
	return true;
}

static bool
cube_end(GranCtx *x)
{
	return !x->packed_distinct || x->engine.ngroups > 0 || group_of(x, 0, (int64[SIFT_PREAGG_MAX_DIMS]) {0}) != NULL;
}

static bool
cube_fold(GranCtx *x, int ncols, int nrows, const bool *selected)
{
	return cube_begin(x, ncols, nrows, selected) && fold_rows(x, 0, nrows, selected) && cube_end(x);
}

static bool
groups_canonical(const Grp *grp, uint64 n, int ndims)
{
	for (uint64 i = 1; i < n; i++)
		if (sift_preagg_key_cmp(grp[i - 1].nullmask, grp[i - 1].key, grp[i].nullmask, grp[i].key, ndims) > 0)
			return false;
	return true;
}

/*
 * A per-fact rollup is a per-fact cube whose dimensions are a strict subset of another per-fact cube of the plan. A rollup cell keeps the per-fact
 * fields of every fact it folds, so a granule whose rollup cells average fewer than SIFT_PAG_ROLLUP_MIN_FOLD facts a cell stores each fact once
 * more, about as many bytes as the base rows it repeats. Such a granule gets no rollup cells, which bounds the index to its full cube; a query that
 * needs them reads that granule's rows and pays the per-row decode and lookup the cells had resolved.
 */
#define SIFT_PAG_ROLLUP_MIN_FOLD 2

static bool
fact_rollup(const SiftPreaggPlan *plan, const SiftPreaggCubeDesc *cd)
{
	if (!(cd->flags & SIFT_PCUBE_PER_FACT))
		return false;
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *fine = &plan->cube[k];

		if ((fine->flags & (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT)) == (cd->flags & (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT)) &&
			fine->ndims > cd->ndims && sift_preagg_cube_dims_subset(cd, fine))
			return true;
	}
	return false;
}

static bool
rollup_folds_facts(const GranCtx *x)
{
	uint64		facts = 0;

	for (uint64 i = 0; i < x->engine.ngroups; i++)
		facts += x->grp[i].fact_count;
	return facts >= SIFT_PAG_ROLLUP_MIN_FOLD * x->engine.ngroups;
}

/* Append the cells of the groups and return how many */
static uint32
cube_emit(GranCtx *x, SiftPartBuf *cells, SiftPartBuf *dist, uint8 *cflags)
{
	if (x->fact_rollup && !rollup_folds_facts(x))
		return 0;
	if (x->engine.ngroups > 1 && !groups_canonical(x->grp, x->engine.ngroups, x->cd->ndims))
		qsort(x->grp, x->engine.ngroups, sizeof(Grp), grp_cmp);
	for (uint64 i = 0; i < x->engine.ngroups; i++)
	{
		put_group(cells, dist, x, &x->grp[i]);
		*cflags |= x->grp[i].nullmask != 0 ? SIFT_PCUBE_NULL_GROUPS : 0;
	}
	return (uint32) x->engine.ngroups;
}

/* Append the granule cells once their group and memory limits and the exactness of their inputs have been checked. */
static bool
cube_granule(const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches, const SiftColIn *cols, int ncols, int nrows,
			 const SiftDictEnc *const *dicts, const bool *selected, const SiftPreaggPlan *plan, SiftPartBuf *cells, SiftPartBuf *dist, uint32 *ncells, uint8 *cflags)
{
	GranCtx x = {.cd = cd,.sketches = sketches,.cols = cols,.dicts = dicts,.packed_distinct = plan->packed_distinct,.extrema_counts = plan->extrema_counts,
		.fact_rollup = fact_rollup(plan, cd),.engine = {.cx = CurrentMemoryContext}};

	if (cd->ndims == 0 && cd->nmeasures == 0 && cd->ndistinct == 0 && cd->nsketches == 0 && cd->flags == 0)
	{
		SiftPreaggGroupHdr count = {.row_count = selected == NULL ? (uint64) nrows : 0};

		for (int r = 0; selected != NULL && r < nrows; r++)
			count.row_count += selected[r];

		sift_part_buf_append(cells, &count, sizeof(count));
		*ncells = 1;
		return true;
	}
	if (!cube_fold(&x, ncols, nrows, selected))
		return false;
	*ncells = cube_emit(&x, cells, dist, cflags);
	return true;
}

static int
cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a;
	const SiftPreaggGroupHdr *y = b;

	return sift_preagg_key_cmp(x->dim_null_mask, x->keys, y->dim_null_mask, y->keys, SIFT_PREAGG_MAX_DIMS);
}

static void
remap_cell(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *cell, const SiftDictEnc *const *dicts,
		   const SiftPartBuf *old, SiftPartBuf *dist)
{
	for (int d = 0; cell->row_count != 0 && d < cd->ndims; d++)
	{
		const SiftDictEnc *dict = cd->dim_kind[d] == SIFT_PDIM_IMAGE32 ? dicts[cd->dim_leaf[d]] : NULL;

		if (dict != NULL && dict->row_codes != NULL && !(cell->dim_null_mask & (1U << d)))
			cell->keys[d] = dict->row_codes[cell->keys[d]];
	}
	for (int s = 0; s < cd->nsketches; s++)
	{
		SiftPreaggSketchRef *ref = (SiftPreaggSketchRef *) sift_pag_sketch(cd, cell, s);

		if (ref->len > 0)
		{
			sift_part_buf_append(dist, old->data + ref->off, ref->len);
			ref->off = dist->len - ref->len;
		}
	}
	for (uint32 slot = 0; slot < sift_pag_cell_ndist(cd); slot++)
	{
		const uint16 leaf = cd->dist_leaf[cd->bin_meas ? slot / (SIFT_PAG_NBINS + 1) : slot];
		const SiftDictEnc *dict = dicts[leaf];
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, cell, slot);
		const uint8 *bytes = (const uint8 *) old->data + ref->off;

		if ((ref->mode == SIFT_PDIST_INLINE_U32 || ref->len != 0) && dict != NULL && dict->row_codes != NULL)
		{
			*ref = sift_preagg_distinct_remap(dist, ref, bytes, dict);
			if (ref->mode == SIFT_PDIST_OVERFLOW)
				cell->flags |= SIFT_PGRP_DIST_OVERFLOW;
		}
		else if (ref->len != 0)
		{
			ref->off = dist->len;
			sift_part_buf_append(dist, bytes, ref->len);
		}
	}
}

static bool
remap_cube(SiftPreaggBuild *b, int k, uint32 ng, const SiftDictEnc *const *dicts, SiftPartBuf *dist,
		   uint64 dist_cap)
{
	const SiftPreaggCubeDesc *cd = &b->plan.cube[k];
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 *first = b->first[k];

	for (uint32 g = 0; g < ng; g++)
	{
		for (uint32 i = first[g]; i < first[g + 1]; i++)
		{
			SiftPreaggGroupHdr *cell = (SiftPreaggGroupHdr *) (b->cells[k].data + (uint64) i * size);

			remap_cell(cd, cell, dicts, &b->dist, dist);
			if (dist->len > dist_cap)
				return false;
		}
		if (first[g + 1] - first[g] > 1)
			/* check-complexity: allow qsort-in-loop: each granule is a separate bounded run */
			qsort(b->cells[k].data + (uint64) first[g] * size, first[g + 1] - first[g], size, cell_cmp);
	}
	return true;
}

bool
sift_preagg_v2_remap_images(SiftPreaggBuild *b, uint32 ng, const SiftDictEnc *const *dicts)
{
	SiftPartBuf dist = {0};
	SiftPreaggBudget budget = *b->budget;
	uint64 cells_bytes = 0;
	bool fits = true;

	Assert(ng <= b->ng);
	for (int k = 0; k < b->plan.ncubes; k++)
		cells_bytes += b->cells[k].len;
	for (int k = 0; fits && k < b->plan.ncubes; k++)
		fits = remap_cube(b, k, ng, dicts, &dist, SIFT_PAG_AGG_CAP - cells_bytes);
	budget.used_exempt = 0;
	fits = fits && sift_preagg_v2_cells_fit(b->plan.ncubes, b->plan.cube, ng, b->cells, &dist, 0) &&
		sift_preagg_v2_exempt_fits(&budget, cells_bytes + dist.len);
	sift_part_buf_free(&b->dist);
	b->dist = dist;
	return fits;
}

struct SiftPreaggStream
{
	SiftPreaggPlan plan;
	SiftPreaggBudget *budget;
	MemoryContext cx;
	MemoryContext run_cx;
	SiftPreaggBuild *build;
	GranCtx	   *cubes;
	SiftColIn  *shape;
	const SiftDictEnc *const *dicts;
	uint64		rows;
	const SiftPreaggSectionOpener *opener;
	SiftSpool  *runs;
	int			nruns;
};

int			sift_test_preagg_cancel_runs = 0;

typedef struct StreamRunHdr
{
	uint64		len;
	uint64		rows;
} StreamRunHdr;

static void
stream_open_run(SiftPreaggStream *s)
{
	MemoryContext old = MemoryContextSwitchTo(s->run_cx);

	s->build = sift_preagg_v2_begin(&s->plan, 1, s->budget);
	MemoryContextSwitchTo(old);
	for (int k = 0; k < s->plan.ncubes; k++)
	{
		GranCtx    *x = &s->cubes[k];

		x->cd = &s->build->plan.cube[k];
		x->sketches = s->build->plan.sketches[k];
		x->packed_distinct = s->plan.packed_distinct;
		x->extrema_counts = s->plan.extrema_counts;
		x->fact_rollup = fact_rollup(&s->plan, &s->plan.cube[k]);
		x->grp = NULL;
		x->grp_cap = 0;
		x->rfa = NULL;
		x->rfa_cap = 0;
		x->engine = (SiftPreaggEngine) {.cx = s->build->gcx};
	}
	s->rows = 0;
}

SiftPreaggStream *
sift_preagg_stream_begin(const SiftPreaggPlan *plan, SiftPreaggBudget *budget, const SiftPreaggSectionOpener *runs)
{
	SiftPreaggStream *s = palloc0_object(SiftPreaggStream);

	Assert(plan->ncubes >= 1 && plan->ncubes <= SIFT_PREAGG_MAX_CUBES);
	s->plan = *plan;
	s->budget = budget;
	s->opener = budget->cap != 0 ? runs : NULL;
	s->cx = CurrentMemoryContext;
	s->run_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg stream run");
	s->cubes = palloc0_array(GranCtx, plan->ncubes);
	s->shape = palloc0_array(SiftColIn, plan->ncols);
	for (int k = 0; k < plan->ncubes; k++)
		s->cubes[k].cols = s->shape;
	stream_open_run(s);
	return s;
}

static bool
stream_fits(const SiftPreaggStream *s, uint64 bytes)
{
	const uint64 all_mask = (UINT64_C(1) << s->plan.ncubes) - 1;
	bool		elements = false;

	for (int k = 0; k < s->plan.ncubes; k++)
		elements |= (s->plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
	return (s->plan.exempt & all_mask) == all_mask ? sift_preagg_v2_exempt_fits(s->budget, bytes) :
		sift_preagg_v2_fits(s->budget, elements, bytes);
}

/* The section of the groups held now, in the current memory context */
static void *
stream_section(SiftPreaggStream *s, const SiftDictEnc *const *images, uint64 *len)
{
	SiftPreaggBuild *b = s->build;
	uint64		max_groups = 0;
	uint64		bytes;

	for (int k = 0; k < s->plan.ncubes; k++)
	{
		MemoryContext old = MemoryContextSwitchTo(b->cx);

		b->first[k][1] = cube_emit(&s->cubes[k], &b->cells[k], &b->dist, &b->cube_flags[k]);
		MemoryContextSwitchTo(old);
		max_groups = Max(max_groups, b->first[k][1]);
	}
	if (images != NULL && !sift_preagg_v2_remap_images(b, 1, images))
		return NULL;
	bytes = b->dist.len;
	for (int k = 0; k < s->plan.ncubes; k++)
		bytes += b->cells[k].len;
	if (!sift_preagg_v2_cells_fit(s->plan.ncubes, b->plan.cube, 1, b->cells, &b->dist, max_groups) || !stream_fits(s, bytes))
		return NULL;
	return sift_preagg_v2_finish(b, len);
}

/* Spool the groups held now as one sorted run and start the next one empty */
static bool
stream_spill_run(SiftPreaggStream *s)
{
	MemoryContext old = MemoryContextSwitchTo(s->run_cx);
	StreamRunHdr hdr = {.rows = s->rows};
	const void *sec = stream_section(s, NULL, &hdr.len);

	sift_phase_visit(sift_resource_id(col_preagg_part_stream, spill_run_visits, count));
	MemoryContextSwitchTo(old);
	if (sec == NULL)
		return false;
	if (s->runs == NULL)
	{
		old = MemoryContextSwitchTo(s->cx);
		s->runs = sift_spool_budget(s->budget->cap / 2);
		MemoryContextSwitchTo(old);
	}
	sift_spool_write(s->runs, &hdr, sizeof(hdr));
	sift_spool_write(s->runs, sec, hdr.len);
	s->nruns++;
	MemoryContextReset(s->run_cx);
#ifdef SIFT_TESTING
	if (s->nruns == sift_test_preagg_cancel_runs)
		QueryCancelPending = InterruptPending = true;
#endif
	return true;
}

static Size
stream_held(const SiftPreaggStream *s)
{
	return MemoryContextMemAllocated(s->build->gcx, false);
}

/* Fold the granule row by row; the groups go out as a run whenever they hold half of the cap, even within the granule */
bool
sift_preagg_stream_add(SiftPreaggStream *s, const SiftColIn *cols, int nrows,
					   const SiftDictEnc *const *dicts, const bool *selected, uint64 bytes)
{
	const int	ncols = s->plan.ncols;
	const Size	cap = s->budget->cap;
	MemoryContext old = MemoryContextSwitchTo(s->build->gcx);
	bool		ok = true;

	sift_preagg_budget_add_granule(s->budget, bytes, nrows, ncols);
	s->dicts = dicts;
	for (int c = 0; c < ncols; c++)
	{
		s->shape[c].kind = cols[c].kind;
		s->shape[c].scale = cols[c].scale;
	}
	for (int k = 0; ok && k < s->plan.ncubes; k++)
	{
		s->cubes[k].cols = cols;
		s->cubes[k].dicts = dicts;
		ok = cube_begin(&s->cubes[k], ncols, nrows, selected);
	}
	for (int r = 0; ok && r < nrows; r++)
	{
		MemoryContextSwitchTo(s->build->gcx);
		for (int k = 0; ok && k < s->plan.ncubes; k++)
			ok = fold_rows(&s->cubes[k], r, r + 1, selected);
		s->rows++;
		ok = ok && (cap == 0 || stream_held(s) <= cap);
		if (ok && s->opener != NULL && stream_held(s) > cap / 2)
		{
			MemoryContextSwitchTo(old);
			ok = stream_spill_run(s);
			if (ok)
				stream_open_run(s);
		}
	}
	MemoryContextSwitchTo(s->build->gcx);
	for (int k = 0; ok && k < s->plan.ncubes; k++)
		ok = cube_end(&s->cubes[k]);
	for (int k = 0; k < s->plan.ncubes; k++)
		s->cubes[k].cols = s->shape;
	MemoryContextSwitchTo(old);
	return ok;
}

static SiftPreaggMergePart
stream_read_run(const void *arg, int at)
{
	const SiftPreaggStream *s = arg;
	StreamRunHdr hdr;
	char	   *sec;

	sift_phase_visit(sift_resource_id(col_preagg_part_stream, read_run_visits, count));
	if (at == 0)
		sift_spool_rewind(s->runs);
	sift_spool_read(s->runs, &hdr, sizeof(hdr));
	sec = palloc(hdr.len);
	sift_spool_read(s->runs, sec, hdr.len);
	return (SiftPreaggMergePart) {.rel = s->opener->index, .part = sift_preagg_section_open(s->opener, sec, hdr.len, hdr.rows, 1)};
}

void *
sift_preagg_stream_finish(SiftPreaggStream *s, const SiftDictEnc *const *images, uint64 *len)
{
	const SiftPreaggMergeDicts dicts = {.base = s->dicts, .ncols = s->plan.ncols};
	const uint32 flags = s->build->flags;
	void	   *merged;

	if (s->nruns == 0)
		return stream_section(s, images, len);
	Assert(images == NULL);
	if (s->rows > 0 && !stream_spill_run(s))
		return NULL;
	merged = sift_preagg_merge_inputs(stream_read_run, s, s->nruns, 1, flags, SIFT_PREAGG_PART, &dicts, len);
	sift_spool_close(s->runs);
	return merged != NULL && stream_fits(s, *len) ? merged : NULL;
}

void
sift_preagg_v2_grow(SiftPreaggBuild *b, uint32 new_ng)
{
	MemoryContext old;
	Size		bytes;

	if (new_ng <= b->ng)
		return;
	if (b->ng <= PG_UINT32_MAX / 2)
		new_ng = Max(new_ng, b->ng * 2);
	bytes = ((Size) new_ng + 1) * sizeof(uint32);
	old = MemoryContextSwitchTo(b->cx);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		b->first[k] = repalloc(b->first[k], bytes);
		for (uint32 g = b->ng + 1; g <= new_ng; g++)
			b->first[k][g] = b->ncells[k];
	}
	b->ng = new_ng;
	MemoryContextSwitchTo(old);
}

void
sift_preagg_v2_skip_granule(SiftPreaggBuild *b, uint32 g)
{
	sift_preagg_v2_grow(b, g + 1);
	for (int k = 0; k < b->plan.ncubes; k++)
		b->first[k][g + 1] = b->ncells[k];
}

bool
sift_preagg_v2_add_selected(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts,
							const bool *selected, uint64 granule_bytes)
{
	const uint64 off_max = (uint64) sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	const uint64 dir_bytes = MAXALIGN(((uint64) b->ng + 1) * sizeof(uint32));
	uint64		used_all = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * (sizeof(SiftPreaggCubeDesc) + dir_bytes) + b->dist.len;
	bool		all = true;
	MemoryContext old = MemoryContextSwitchTo(b->gcx);

	sift_preagg_budget_add_granule(b->budget, granule_bytes, nrows, b->plan.ncols);
	for (int k = 0; k < b->plan.ncubes; k++)
		used_all += b->cells[k].len + b->plan.cube[k].nsketches * sizeof(SiftPreaggSketchSpec);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		SiftPartBuf cells = {0},
					dist = {0};
		uint32		ncells = 0;
		uint8		cflags = 0;
		const bool	elements = (b->plan.cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
		bool		ok;
		const bool	exempt = (b->plan.exempt >> k) & 1;
		const uint64 min_bytes = nrows > 0 ? sift_pag_cell_size(&b->plan.cube[k]) : 0;

		ok = (exempt ? sift_preagg_v2_exempt_fits(b->budget, min_bytes)
						: sift_preagg_v2_fits(b->budget, elements, min_bytes)) &&
			cube_granule(&b->plan.cube[k], b->plan.sketches[k], cols, b->plan.ncols, nrows, dicts, selected, &b->plan, &cells, &dist, &ncells, &cflags) &&
			(uint64) b->ncells[k] + ncells <= PG_UINT32_MAX &&
			b->dist.len + dist.len <= off_max &&
			used_all + cells.len + dist.len <= SIFT_PAG_AGG_CAP &&
			(exempt ? sift_preagg_v2_exempt_fits(b->budget, cells.len + dist.len)
					: sift_preagg_v2_fits(b->budget, elements, cells.len + dist.len));
		if (ok)
		{
			uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * sizeof(SiftPreaggCubeDesc);

			for (int j = 0; j < b->plan.ncubes - 1; j++)
				dir_off += dir_bytes + b->plan.cube[j].nsketches * sizeof(SiftPreaggSketchSpec) + (j == k ? cells.len : b->cells[j].len);
			if (k < b->plan.ncubes - 1)
				dir_off += b->cells[k].len;
			ok = dir_off <= off_max && used_all + cells.len + dist.len <= PG_UINT32_MAX;
		}
		b->first[k][g] = b->ncells[k];
		if (ok)
		{
			SiftPreaggCubeDesc *cd = &b->plan.cube[k];
			const uint32 csize = sift_pag_cell_size(cd);
			const uint32 nd = sift_pag_cell_ndist(cd);

			for (uint32 i = 0; i < ncells; i++)
			{
				const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) (cells.data + (uint64) i * csize);

				for (int j = 0; j < cd->nsketches; j++)
				{
					SiftPreaggSketchRef *ref = (SiftPreaggSketchRef *) sift_pag_sketch(cd, grp, j);

					if (ref->len != 0)
						ref->off += (uint32) b->dist.len;
				}
				for (uint32 slot = 0; slot < nd; slot++)
				{
					SiftPreaggDistRef *dref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) slot);

					if (dref->len != 0)
						dref->off += (uint32) b->dist.len;
				}
			}
			MemoryContextSwitchTo(b->cx);
			sift_part_buf_append(&b->cells[k], cells.data, cells.len);
			sift_part_buf_append(&b->dist, dist.data, dist.len);
			MemoryContextSwitchTo(b->gcx);
			b->ncells[k] += ncells;
			sift_preagg_budget_use(b->budget, exempt, elements, cells.len + dist.len);
			used_all += cells.len + dist.len;
			b->cube_flags[k] |= cflags;
		}
		all &= ok;
		MemoryContextReset(b->gcx);
	}
	MemoryContextSwitchTo(old);
	for (int k = 0; k < b->plan.ncubes; k++)
		b->first[k][g + 1] = b->ncells[k];
	return all;
}

bool
sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes)
{ return sift_preagg_v2_add_selected(b, g, cols, nrows, dicts, NULL, granule_bytes); }

void *
sift_preagg_v2_finish(SiftPreaggBuild *b, uint64 *len)
{ return sift_preagg_v2_finish_ng(b, b->ng, len); }

void *
sift_preagg_v2_finish_ng(SiftPreaggBuild *b, uint32 ng, uint64 *len)
{
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	void	   *sec;

	sift_preagg_v2_grow(b, ng);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		cube[k] = b->plan.cube[k];
		cube[k].flags |= b->cube_flags[k];
	}
	sec = sift_preagg_v2_assemble(b->plan.ncubes, cube, b->plan.sketches, ng, b->flags, b->first, b->cells, &b->dist, len);
	/* Release multi-MB staging buffers before part write; small ones stay for bulk scratch teardown without mid-heap holes */
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		if (b->cells[k].cap > (UINT64CONST(1) << 20))
			sift_part_buf_free(&b->cells[k]);
		if (b->first[k] != NULL && ((Size) b->ng + 1) * sizeof(uint32) > (1u << 20))
			pfree(b->first[k]);
	}
	if (b->dist.cap > (UINT64CONST(1) << 20))
		sift_part_buf_free(&b->dist);
	MemoryContextDelete(b->gcx);
	return sec;
}
