#include <math.h>

#include "core/host.h"
#include "core/bounds.h"

#include "common/hashfn.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/part/format.h"
#include "col/f2/part/vis.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/distinct.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/int128.h"
#include "core/memtrack.h"

/* The rows of the granule a pending delete names: their number, or cap + 1 when they are more */
static uint16
pending_rows(const SiftF2GranOffer *o, uint16 *rows, uint16 cap)
{
	uint64	   *tids;
	uint16		n = 0;

	const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;

	if (o->px == NULL || (!o->pend_hit && !sift_cdi_gran_remaps(gm)))
		return 0;
	tids = sift_cdi_read_tids(o->rel, o->part, o->gd - o->g, o->g, gm);
	for (uint16 r = 0; r < o->gd->nrows && n <= cap; r++)
		if (sift_pdel_idx_has(o->px, tids[r]))
		{
			if (n < cap)
				rows[n] = r;
			n++;
		}
	pfree(tids);
	return n;
}

bool
sift_preagg_has_pending_row(const SiftF2GranOffer *o)
{
	const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;

	if (!o->pend_hit && !(o->px != NULL && sift_cdi_gran_remaps(gm)))
		return false;
	if (o->gd == NULL || o->px == NULL)
		return true;
	return pending_rows(o, NULL, 0) != 0;
}

bool
sift_preagg_pending_mask(const SiftF2GranOffer *o, uint64 *dead)
{
	uint16 rows[SIFT_PREAGG_DEAD_MAX];
	const uint16 n = pending_rows(o, rows, SIFT_PREAGG_DEAD_MAX);

	sift_phase_visit(sift_resource_id(col_preagg_overlay, pending_mask_visits, count));
	if (n > SIFT_PREAGG_DEAD_MAX)
		return false;
	for (int i = 0; i < n; i++)
		dead[rows[i] >> 6] |= UINT64_C(1) << (rows[i] & 63);
	return true;
}

int
sift_preagg_dead_rows(const SiftF2GranOffer *o, uint16 *dead)
{
	uint16		dv[SIFT_PREAGG_DEAD_MAX],
				pend[SIFT_PREAGG_DEAD_MAX],
				ndv,
				npend,
				n;

	if (o->gd == NULL)
		return 0;
	ndv = o->dead != NULL ? sift_dv_visible_rows(o->dead, o->snap, dv, SIFT_PREAGG_DEAD_MAX) : 0;
	npend = ndv > SIFT_PREAGG_DEAD_MAX ? 0 : pending_rows(o, pend, SIFT_PREAGG_DEAD_MAX);

	if (ndv > SIFT_PREAGG_DEAD_MAX || npend > SIFT_PREAGG_DEAD_MAX)
		return -1;
	n = sift_excl_union_u16(dv, ndv, pend, npend, dead, SIFT_PREAGG_DEAD_MAX);
	return n <= SIFT_PREAGG_DEAD_MAX && sift_preagg_delta_ok(o->gd->nrows, n) ? n : -1;
}

static int
unseen_rows(const SiftF2GranOffer *o, uint16 *unseen)
{
	const uint16 cap = (uint16) Min(SIFT_PREAGG_DEAD_MAX, o->gd->nrows * SIFT_PREAGG_DEAD_PCT / 100);
	SiftRowVer *vers;
	SiftXidCache xc;
	int			n = 0;

	if (o->gd->flags & SIFT_GDESC_ALL_FROZEN)
		return 0;
	if (o->gd->flags & SIFT_GDESC_SINGLE_XACT)
		return sift_vis_inserted(XidFromFullTransactionId(o->gd->min_xid), o->gd->single_cmin, o->snap) ? 0 : -1;
	vers = sift_part_read_vers(o->rel, o->part, o->gd - o->g, o->g);
	if (vers == NULL)
		return 0;
	sift_xid_cache_init(&xc, o->snap);
	for (uint16 r = 0; r < o->gd->nrows; r++)
		if (!sift_vis_inserted_cached(&xc, vers[r].xmin, vers[r].cmin))
		{
			if (n >= cap)
			{
				pfree(vers);
				return -1;
			}
			unseen[n++] = r;
		}
	pfree(vers);
	return n;
}

int
sift_preagg_excl_rows(const SiftF2GranOffer *o, uint16 *excl)
{
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint16		unseen[SIFT_PREAGG_DEAD_MAX];
	int			ndead = sift_preagg_dead_rows(o, dead),
				nunseen;
	uint16		n;

	if (ndead < 0)
		return -1;
	if (o->vis != SIFT_GVIS_PER_ROW)
	{
		if (ndead > 0)
			memcpy(excl, dead, (Size) ndead * sizeof(uint16));
		return ndead;
	}
	nunseen = unseen_rows(o, unseen);
	if (nunseen < 0)
		return -1;
	n = sift_excl_union_u16(dead, (uint16) ndead, unseen, (uint16) nunseen, excl, SIFT_PREAGG_DEAD_MAX);
	return n <= SIFT_PREAGG_DEAD_MAX && sift_preagg_delta_ok(o->gd->nrows, n) ? (int) n : -1;
}

typedef struct RowVals
{
	int64	   *dim[SIFT_PREAGG_MAX_DIMS];
	bool	   *dnull[SIFT_PREAGG_MAX_DIMS];
	SiftStrCell *dstr[SIFT_PREAGG_MAX_DIMS];
	const SiftPartDict *dict[SIFT_PREAGG_MAX_DIMS];
	int64	   *ival[SIFT_PREAGG_MAX_MEAS];
	double	   *fval[SIFT_PREAGG_MAX_MEAS];
	bool	   *mnull[SIFT_PREAGG_MAX_MEAS];
	int64	   *dist[SIFT_PREAGG_MAX_DIST];
	bool	   *distnull[SIFT_PREAGG_MAX_DIST];
} RowVals;

/* The element rows r[0..n) of column col are values of its chunk */
static bool
rows_within(const SiftGranuleView *v, int col, const uint32 *r, uint32 n)
{
	const int	clen = n > 0 ? sift_granule_chunk_len(v, col) : 0;

	if (clen < 0)
		return false;
	for (uint32 i = 0; i < n; i++)
		if (r[i] >= (uint32) clen)
			return false;
	return true;
}

static bool
read_elem_ints(const SiftGranuleView *v, int col, const uint32 *r, uint32 n, int64 *out, bool *isnull)
{
	if (!rows_within(v, col, r, n))
		return false;
	if (n == 0)
		return true;
	if (n <= UINT16_MAX && r[n - 1] <= UINT16_MAX)
	{
		uint16	   *r16 = palloc((Size) n * sizeof(uint16));	/* check-memory: allow bounded to one granule */

		for (uint32 i = 0; i < n; i++)
			r16[i] = (uint16) r[i];
		sift_granule_point_ints(v, col, r16, (uint16) n, out, isnull);
		pfree(r16);
		return true;
	}
	{
		const int	clen = sift_granule_chunk_len(v, col);
		int64	   *all = palloc((Size) Max(clen, 1) * sizeof(int64));	/* check-memory: allow bounded to one granule */
		bool	   *anull = palloc((Size) Max(clen, 1));	/* check-memory: allow bounded to one granule */

		sift_granule_ints(v, col, all, anull);
		for (uint32 i = 0; i < n; i++)
		{
			out[i] = all[r[i]];
			isnull[i] = anull[r[i]];
		}
		pfree(all);
		pfree(anull);
	}
	return true;
}

static bool
read_elem_f8(const SiftGranuleView *v, int col, const uint32 *r, uint32 n, double *out, bool *isnull)
{
	if (!rows_within(v, col, r, n))
		return false;
	if (n == 0)
		return true;
	if (n <= UINT16_MAX && r[n - 1] <= UINT16_MAX)
	{
		uint16	   *r16 = palloc((Size) n * sizeof(uint16));	/* check-memory: allow bounded to one granule */

		for (uint32 i = 0; i < n; i++)
			r16[i] = (uint16) r[i];
		sift_granule_point_f8(v, col, r16, (uint16) n, out, isnull);
		pfree(r16);
		return true;
	}
	{
		const int	clen = sift_granule_chunk_len(v, col);
		double	   *all = palloc((Size) Max(clen, 1) * sizeof(double));	/* check-memory: allow bounded to one granule */
		bool	   *anull = palloc((Size) Max(clen, 1));	/* check-memory: allow bounded to one granule */

		sift_granule_f8(v, col, all, anull);
		for (uint32 i = 0; i < n; i++)
		{
			out[i] = all[r[i]];
			isnull[i] = anull[r[i]];
		}
		pfree(all);
		pfree(anull);
	}
	return true;
}

static bool
read_elem_strs(const SiftGranuleView *v, int col, const uint32 *r, uint32 n, SiftStrCell *out)
{
	if (!rows_within(v, col, r, n))
		return false;
	if (n == 0)
		return true;
	if (n <= UINT16_MAX && r[n - 1] <= UINT16_MAX)
	{
		uint16	   *r16 = palloc((Size) n * sizeof(uint16));	/* check-memory: allow bounded to one granule */

		for (uint32 i = 0; i < n; i++)
			r16[i] = (uint16) r[i];
		sift_granule_point_strs(v, col, r16, (uint16) n, out);
		pfree(r16);
		return true;
	}
	{
		const int	clen = sift_granule_chunk_len(v, col);
		SiftStrCell *all = palloc((Size) Max(clen, 1) * sizeof(SiftStrCell));	/* check-memory: allow bounded to one granule */

		sift_granule_strs(v, col, all);
		for (uint32 i = 0; i < n; i++)
			out[i] = all[r[i]];
		pfree(all);
	}
	return true;
}

static bool
read_rows(const SiftPreaggCubeDesc *cd, const SiftGranuleView *v, const uint16 *rows, uint16 nrows,
		  const uint32 *erows, uint32 nerows, const bool *edim, const bool *emeas, const bool *edist,
		  const SiftPreaggReads *reads, RowVals *rv)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const uint32 n = edim[d] ? nerows : (uint32) nrows;
		const Size	cap = Max(n, 1);

		if (cd->dim_kind[d] != SIFT_PDIM_DICT32)
		{
			rv->dim[d] = palloc(cap * sizeof(int64));
			rv->dnull[d] = palloc(cap);
			if (n > 0)
			{
				if (!edim[d])
				{
					sift_granule_point_ints(v, cd->dim_leaf[d], rows, nrows, rv->dim[d], rv->dnull[d]);
					if (!sift_preagg_patch_points(reads->prior_patch, cd->dim_leaf[d], rows, nrows, SIFT_CELL_INT, rv->dim[d], rv->dnull[d], NULL))
						return false;
				}
				else if (!read_elem_ints(v, cd->dim_leaf[d], erows, nerows, rv->dim[d], rv->dnull[d]))
					return false;
			}
			for (uint32 i = 0; cd->dim_kind[d] == SIFT_PDIM_NULLFLAG && i < n; i++)
			{
				rv->dim[d][i] = !rv->dnull[d][i];
				rv->dnull[d][i] = false;
			}
			if (cd->dim_kind[d] == SIFT_PDIM_MONTH || sift_preagg_trunc_stride(cd->dim_kind[d]) != 0)
				for (uint32 i = 0; i < n; i++)
				{
					if (rv->dnull[d][i])
						continue;
					if (cd->dim_kind[d] == SIFT_PDIM_MONTH)
					{
						if (rv->dim[d][i] < SIFT_PAG_MONTH_DAY_MIN || rv->dim[d][i] > SIFT_PAG_MONTH_DAY_MAX)
							return false;
						rv->dim[d][i] = sift_pag_date_month((int32) rv->dim[d][i]);
					}
					else if (!sift_preagg_trunc_value(cd->dim_kind[d], rv->dim[d][i], &rv->dim[d][i]))
						return false;
				}
		}
		else
		{
			rv->dict[d] = reads->cell_dict != NULL && reads->cell_dict[d] != NULL ?
				reads->cell_dict[d] : sift_granule_part_dict(v, cd->dim_leaf[d], SIFT_DICT_KIND_STR);
			if (rv->dict[d] == NULL)
				return false;
			rv->dstr[d] = palloc(cap * sizeof(SiftStrCell));
			if (n > 0 && (edim[d] ? !read_elem_strs(v, cd->dim_leaf[d], erows, nerows, rv->dstr[d]) :
						  (sift_granule_point_strs(v, cd->dim_leaf[d], rows, nrows, rv->dstr[d]),
						   !sift_preagg_patch_points(reads->prior_patch, cd->dim_leaf[d], rows, nrows, SIFT_CELL_STR, NULL, NULL, rv->dstr[d]))))
				return false;
		}
	}
	for (int m = 0; m < cd->nmeasures; m++)
	{
		const uint32 n = emeas[m] ? nerows : (uint32) nrows;
		const Size	cap = Max(n, 1);

		if (!((reads->meas >> m) & 1) && cd->bin_meas != m + 1 && !((cd->flags & SIFT_PCUBE_PER_FACT) && reads->per_fact))
			continue;
		rv->mnull[m] = palloc(cap);
		if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
		{
			rv->fval[m] = palloc(cap * sizeof(double));
			if (n > 0 && (emeas[m] ? !read_elem_f8(v, cd->meas_leaf[m], erows, nerows, rv->fval[m], rv->mnull[m]) :
						  (sift_granule_point_f8(v, cd->meas_leaf[m], rows, nrows, rv->fval[m], rv->mnull[m]),
						   !sift_preagg_patch_points(reads->prior_patch, cd->meas_leaf[m], rows, nrows, SIFT_CELL_F8, rv->fval[m], rv->mnull[m], NULL))))
				return false;
		}
		else
		{
			rv->ival[m] = palloc(cap * sizeof(int64));
			if (n > 0 && (emeas[m] ? !read_elem_ints(v, cd->meas_leaf[m], erows, nerows, rv->ival[m], rv->mnull[m]) :
						  (sift_granule_point_ints(v, cd->meas_leaf[m], rows, nrows, rv->ival[m], rv->mnull[m]),
						   !sift_preagg_patch_points(reads->prior_patch, cd->meas_leaf[m], rows, nrows, SIFT_CELL_INT, rv->ival[m], rv->mnull[m], NULL))))
				return false;
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const uint32 n = edist[d] ? nerows : (uint32) nrows;
		const Size	cap = Max(n, 1);

		if (!((reads->dist >> d) & 1))
			continue;
		if (sift_granule_part_dict(v, cd->dist_leaf[d], SIFT_DICT_KIND_STR) != NULL)
			return false;
		rv->dist[d] = palloc(cap * sizeof(int64));
		rv->distnull[d] = palloc(cap);
		if (n > 0 && (edist[d] ? !read_elem_ints(v, cd->dist_leaf[d], erows, nerows, rv->dist[d], rv->distnull[d]) :
					  (sift_granule_point_ints(v, cd->dist_leaf[d], rows, nrows, rv->dist[d], rv->distnull[d]),
					   !sift_preagg_patch_points(reads->prior_patch, cd->dist_leaf[d], rows, nrows, SIFT_CELL_INT, rv->dist[d], rv->distnull[d], NULL))))
			return false;
	}
	return true;
}

static SiftStrCell
group_str(const SiftPreaggGroupHdr *grp, const RowVals *rv, int d)
{
	const SiftPartDict *pd = rv->dict[d];
	const uint32 code = (uint32) grp->keys[d];
	const uint32 off = pd->off[code];

	return (SiftStrCell) {.p = pd->bytes + off,.len = pd->off[code + 1] - off};
}

static bool
dim_is(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, const RowVals *rv, int d, int i, bool force_null)
{
	const bool	null = force_null || (cd->dim_kind[d] != SIFT_PDIM_DICT32 ? rv->dnull[d][i] : rv->dstr[d][i].isnull);

	if (((grp->dim_null_mask >> d) & 1) != null)
		return false;
	if (null)
		return true;
	if (cd->dim_kind[d] != SIFT_PDIM_DICT32)
		return grp->keys[d] == rv->dim[d][i];
	{
		const SiftStrCell str = group_str(grp, rv, d);

		return str.len == rv->dstr[d][i].len && memcmp(str.p, rv->dstr[d][i].p, str.len) == 0;
	}
}

typedef struct CellIndex
{
	uint32		mask;
	int32	   *slot;			/* a cell, -1: empty */
} CellIndex;

static uint64
str_hash(SiftStrCell str)
{
	return hash_bytes((const unsigned char *) str.p, str.len);
}

static uint64
group_hash(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, const RowVals *rv)
{
	uint64		h = sift_fmix64(grp->dim_null_mask);

	for (int d = 0; d < cd->ndims; d++)
		if (!((grp->dim_null_mask >> d) & 1))
			h = sift_fmix64(h ^ (cd->dim_kind[d] == SIFT_PDIM_DICT32 ? str_hash(group_str(grp, rv, d)) : (uint64) grp->keys[d]));
	return h;
}

static uint64
row_hash(const SiftPreaggCubeDesc *cd, const RowVals *rv, const int di[SIFT_PREAGG_MAX_DIMS], uint32 force_null)
{
	uint32		null_mask = 0;
	uint64		h;

	for (int d = 0; d < cd->ndims; d++)
	{
		const bool	null = ((force_null >> d) & 1) || (cd->dim_kind[d] == SIFT_PDIM_DICT32 ? rv->dstr[d][di[d]].isnull : rv->dnull[d][di[d]]);

		null_mask |= (uint32) null << d;
	}
	h = sift_fmix64(null_mask);
	for (int d = 0; d < cd->ndims; d++)
		if (!((null_mask >> d) & 1))
			h = sift_fmix64(h ^ (cd->dim_kind[d] == SIFT_PDIM_DICT32 ? str_hash(rv->dstr[d][di[d]]) : (uint64) rv->dim[d][di[d]]));
	return h;
}

/* Every string key of the cells is a code of the dictionary of the granule */
static bool
cell_codes_ok(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, const RowVals *rv)
{
	for (uint32 c = 0; c < ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, c);

		for (int d = 0; d < cd->ndims; d++)
			if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && !((grp->dim_null_mask >> d) & 1) && (uint64) grp->keys[d] >= rv->dict[d]->n)
				return false;
	}
	return true;
}

/* False when a cell names a string the dictionary of the granule does not have: the granule is scanned */
static bool
index_cells(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, const RowVals *rv, CellIndex *ix)
{
	if (!cell_codes_ok(cd, cells, ncells, rv))
		return false;
	ix->mask = 7;
	while (ix->mask < 2 * ncells)
		ix->mask = ix->mask * 2 + 1;
	ix->slot = palloc((ix->mask + 1) * sizeof(int32));
	memset(ix->slot, -1, (ix->mask + 1) * sizeof(int32));
	for (uint32 c = 0; c < ncells; c++)
	{
		uint32		h = (uint32) group_hash(cd, sift_pag_group(cd, cells, c), rv) & ix->mask;

		while (ix->slot[h] >= 0)
			h = (h + 1) & ix->mask;
		ix->slot[h] = (int32) c;
	}
	return true;
}

static SiftPreaggGroupHdr *
indexed_group_at(const SiftPreaggCubeDesc *cd, void *cells, const CellIndex *ix, const RowVals *rv, const int di[SIFT_PREAGG_MAX_DIMS], uint32 force_null, uint32 *cell_idx)
{
	for (uint32 h = (uint32) row_hash(cd, rv, di, force_null) & ix->mask; ix->slot[h] >= 0; h = (h + 1) & ix->mask)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, cells, (uint32) ix->slot[h]);
		bool		same = true;

		for (int d = 0; same && d < cd->ndims; d++)
			same = dim_is(cd, grp, rv, d, di[d], (force_null >> d) & 1);
		if (same)
		{
			if (cell_idx != NULL)
				*cell_idx = (uint32) ix->slot[h];
			return grp;
		}
	}
	return NULL;
}

static SiftPreaggGroupHdr *
indexed_group(const SiftPreaggCubeDesc *cd, void *cells, const CellIndex *ix, const RowVals *rv, int i)
{
	int			di[SIFT_PREAGG_MAX_DIMS];

	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		di[d] = i;
	return indexed_group_at(cd, cells, ix, rv, di, 0, NULL);
}

static bool
take_extrema(SiftPreaggMeasure *pm, bool min, bool max, bool uniform, bool read)
{
	const uint32 nmin = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN);
	const uint32 nmax = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX);

	if (read && !uniform && pm->count_nonnull > 1 && ((min && nmin <= 1) || (max && nmax <= 1)))
		return false;
	if (min && nmin > 0)
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN, nmin - 1);
	if (max && nmax > 0)
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX, nmax - 1);
	return true;
}

static bool
take_int(SiftPreaggMeasure *pm, int64 x, bool minmax)
{
	if (!take_extrema(pm, x == pm->u.i.min_i, x == pm->u.i.max_i, pm->u.i.min_i == pm->u.i.max_i, minmax))
		return false;
	sift_preagg_sum_i64(pm, x, -1);
	return true;
}

static bool
take_float(SiftPreaggMeasure *pm, double x, bool sum_read, bool minmax)
{
	const bool	same_min = sift_preagg_f8_same(x, pm->u.f.min_f);
	const bool	same_max = sift_preagg_f8_same(x, pm->u.f.max_f);
	const bool	uniform = sift_preagg_f8_same(pm->u.f.min_f, pm->u.f.max_f) && pm->u.f.min_f != 0.0 && pm->special == 0;

	if (!isfinite(x))
		return false;
	if (sum_read)
	{
		const double v = -x;
		const double t = pm->u.f.sum_hi + v;
		const double lo = pm->u.f.sum_lo + (fabs(pm->u.f.sum_hi) >= fabs(v) ? (pm->u.f.sum_hi - t) + v : (v - t) + pm->u.f.sum_hi);

		if (pm->special != 0 || (pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_SUM_OVERFLOW)) != 0 ||
			!isfinite(pm->u.f.sum_hi) || !isfinite(pm->u.f.sum_lo) || !isfinite(t) || !isfinite(lo))
			return false;
		pm->u.f.sum_hi = t;
		pm->u.f.sum_lo = lo;
	}
	if (!take_extrema(pm, same_min, same_max, uniform, minmax))
		return false;
	pm->count_nonnull--;
	if (sum_read && pm->count_nonnull == 0)
	{
		pm->u.f.sum_hi = 0.0;
		pm->u.f.sum_lo = 0.0;
	}
	return true;
}

/* The values taken from one set of distinct values of a cell: a sparse list, merged with the set when the granule is done */
typedef struct DistWork
{
	uint32		n;
	uint32		cap;
	int64	   *taken;
} DistWork;

static bool
take_dist(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp, uint32 cell_idx, DistWork **dw, int dslot, int64 x)
{
	const uint32 slot = cell_idx * sift_pag_cell_ndist(cd) + (uint32) dslot;
	DistWork   *w = dw[slot];

	if (w == NULL)
	{
		const SiftPreaggDistRef *ref = sift_pag_dist(cd, grp, dslot);
		const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

		if ((ref->mode & SIFT_PDIST_SAT_TOUCHED) != 0 || !sift_pag_dist_integer(mode) || (ref->len == 0 && mode != SIFT_PDIST_INLINE_I64))
			return false;
		w = dw[slot] = palloc0(sizeof(DistWork));
	}
	if (w->n == w->cap)
	{
		w->cap = w->cap == 0 ? 4 : w->cap * 2;
		w->taken = w->taken == NULL ? palloc_array(int64, w->cap) : repalloc_array(w->taken, int64, w->cap);
	}
	w->taken[w->n++] = x;
	return true;
}

/* One value less in bin b of the cell; false when the bin holds none (the cell is not the one of the value) */
static bool
take_bin(SiftPreaggBins *bins, int b)
{
	if (bins->n[b] == 0)
		return false;
	bins->n[b]--;
	return true;
}

typedef struct SubFactAcc
{
	uint32		cidx;
	SiftPagFacts f;
} SubFactAcc;

typedef struct SubFactSlot
{
	int			stamp;			/* row index i + 1 owning idx, 0: none */
	int			idx;
} SubFactSlot;

static SubFactAcc *
sub_fact_for(SubFactAcc **sfa, int *nsfa, int *cap, SubFactSlot *sf_map, uint32 cidx, int stamp)
{
	if (sf_map[cidx].stamp == stamp)
		return &(*sfa)[sf_map[cidx].idx];
	if (*nsfa == *cap)
	{
		*cap = *cap == 0 ? 16 : *cap * 2;
		*sfa = *sfa == NULL ? palloc(*cap * sizeof(SubFactAcc)) : repalloc(*sfa, *cap * sizeof(SubFactAcc));
	}
	sf_map[cidx].stamp = stamp;
	sf_map[cidx].idx = *nsfa;
	(*sfa)[*nsfa] = (SubFactAcc) {.cidx = cidx};
	return &(*sfa)[(*nsfa)++];
}

static bool
subtract_row_facts(const SiftPreaggCubeDesc *cd, void *work, const SiftPreaggReads *reads, const SubFactAcc *sfa, int nsfa)
{
	for (int k = 0; k < nsfa; k++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, work, sfa[k].cidx);
		uint64	   *fc = (uint64 *) sift_pag_fact_count(cd, grp);

		if (*fc == 0)
			return false;
		(*fc)--;
		for (int m = 0; m < cd->nmeasures; m++)
		{
			double		favg;

			if (sfa[k].f.cnt[m] == 0)
				continue;
			favg = sift_pag_facts_mean(&sfa[k].f, m, cd->meas_kind[m] >= SIFT_PMEAS_F4);
			if (((reads->meas >> m) & 1) &&
				!take_float((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m), favg, (reads->float_sum >> m) & 1, (reads->minmax >> m) & 1))
				return false;
			if (cd->bin_meas == m + 1 && !take_bin((SiftPreaggBins *) sift_pag_fact_bins(cd, grp), sift_pag_bin_f8(cd->bin_cut, favg)))
				return false;
		}
	}
	return true;
}

static bool
subtract_cell_entry(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp, uint32 cell_idx, const RowVals *rv,
					const SiftPreaggReads *reads, const bool *emeas, const bool *edist, DistWork **dw, SubFactAcc *sf, int r_i, int e_i)
{
	int			bin = SIFT_PAG_NBINS;

	if (grp == NULL || grp->row_count == 0)
		return false;
	grp->row_count--;
	for (int m = 0; m < cd->nmeasures; m++)
	{
		SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);
		const int	mi = emeas[m] ? e_i : r_i;
		const bool	minmax = (reads->minmax >> m) & 1;

		if (rv->mnull[m] == NULL || rv->mnull[m][mi])
			continue;
		if (((reads->meas >> m) & 1) &&
			!(cd->meas_kind[m] >= SIFT_PMEAS_F4 ? take_float(pm, rv->fval[m][mi], (reads->float_sum >> m) & 1, minmax) : take_int(pm, rv->ival[m][mi], minmax)))
			return false;
		if (cd->bin_meas == m + 1)
		{
			bin = cd->meas_kind[m] >= SIFT_PMEAS_F4 ? sift_pag_bin_f8(cd->bin_cut, rv->fval[m][mi]) : sift_pag_bin_i64(cd->bin_cut, rv->ival[m][mi]);
			if (!take_bin((SiftPreaggBins *) sift_pag_bins(cd, grp), bin))
				return false;
		}
		if (sf != NULL)
		{
			sf->f.cnt[m]++;
			if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
				sift_pag_fact_add_f8(&sf->f.fsum[m], &sf->f.fcomp[m], &sf->f.flags[m], sf->f.cnt[m], rv->fval[m][mi], sift_nan_op(true, cd->meas_kind[m] == SIFT_PMEAS_F4));
			else
				sift_pag_sum_add(&sf->f.isum_lo[m], &sf->f.isum_hi[m], rv->ival[m][mi]);
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const int	di = edist[d] ? e_i : r_i;
		const int	dslot = cd->bin_meas != 0 ? d * (SIFT_PAG_NBINS + 1) + bin : d;

		if (!((reads->dist >> d) & 1) || rv->distnull[d][di])
			continue;
		if (!take_dist(cd, grp, cell_idx, dw, dslot, rv->dist[d][di]))
			return false;
	}
	return true;
}

/* Writes each set a value was taken from again, less the values taken, into gran->dist; false when one cannot be */
static bool
flush_dist_work(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, void *work, DistWork **dw)
{
	const uint32 nd = sift_pag_cell_ndist(cd);

	for (uint32 c = 0; c < gran->ncells; c++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, work, c);

		for (uint32 dslot = 0; dslot < nd; dslot++)
		{
			DistWork   *w = dw[c * nd + dslot];
			SiftPreaggDistRef *ref;
			SiftPreaggDistRef kept;
			SiftPartBuf out = {0};
			bool		saturated = false;
			MemoryContext prev;

			if (w == NULL)
				continue;
			ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) dslot);
			sift_sort_i64(w->taken, w->n);
			if (!sift_preagg_distinct_retract(&out, ref, ref->len > 0 ? sift_preagg_gran_dist_read(gran->rel, gran, ref) : NULL,
											  w->taken, w->n, &kept, &saturated))
				return false;
			if (kept.len > 0)
			{
				prev = MemoryContextSwitchTo(gran->cx);
				kept.off = (uint32) gran->dist.len;
				sift_part_buf_append(&gran->dist, out.data, out.len);
				MemoryContextSwitchTo(prev);
				kept.mode |= SIFT_PDIST_PATCHED;
			}
			*ref = kept;
			ref->mode |= saturated ? SIFT_PDIST_SAT_TOUCHED : 0;
		}
	}
	return true;
}

void
sift_preagg_v2_subtract_cols(const SiftPreaggCubeDesc *cd, const SiftPreaggReads *reads, bool *want)
{
	for (int d = 0; d < cd->ndims; d++)
		want[cd->dim_leaf[d]] = true;
	for (int m = 0; m < cd->nmeasures; m++)
		want[cd->meas_leaf[m]] |= ((reads->meas >> m) & 1) || cd->bin_meas == m + 1 || ((cd->flags & SIFT_PCUBE_PER_FACT) && reads->per_fact);
	for (int d = 0; d < cd->ndistinct; d++)
		want[cd->dist_leaf[d]] |= (reads->dist >> d) & 1;
}

/* Every leaf of the cube is a column of the granule */
static bool
leaves_in_granule(const SiftPreaggCubeDesc *cd, const SiftGranuleView *v)
{
	bool		ok = true;

	for (int d = 0; d < cd->ndims; d++)
		ok &= cd->dim_leaf[d] + 1 < v->hdr->nchunks;
	for (int m = 0; m < cd->nmeasures; m++)
		ok &= cd->meas_leaf[m] + 1 < v->hdr->nchunks;
	for (int d = 0; d < cd->ndistinct; d++)
		ok &= cd->dist_leaf[d] + 1 < v->hdr->nchunks;
	return ok;
}

static uint16
elem_group_leaf(const SiftPreaggCubeDesc *cd, const SiftGranuleView *v)
{
	for (int d = cd->ndims - 1; d >= 0; d--)
		if (v->hdr->chunks[cd->dim_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS)
			return cd->dim_leaf[d];
	Assert(cd->nmeasures > 0);
	return cd->meas_leaf[0];
}

bool
sift_preagg_v2_subtract(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, const uint16 *rows, uint16 nrows, const SiftPreaggReads *reads)
{
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const bool	elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0 && reads->per_fact;
	MemoryContext old,
				scratch;
	bool		ok = false;

	if ((nrows != 0 && cd->nsketches != 0 && reads->sketches) || (per_fact && (cd->flags & SIFT_PCUBE_ELEM_ENUM) != 0))
		return false;
	old = CurrentMemoryContext;
	scratch = sift_mem_allocset_create(old, "sift preagg subtract");
	MemoryContextSwitchTo(scratch);
	{
		bool		edim[SIFT_PREAGG_MAX_DIMS] = {0},
					emeas[SIFT_PREAGG_MAX_MEAS] = {0},
					edist[SIFT_PREAGG_MAX_DIST] = {0};
		bool		row_dim = false,
					has_lay = false;
		SiftArrayLayout lay = {0};
		uint32	   *erows = NULL;
		uint32		nerows = 0;
		RowVals		rv = {0};
		CellIndex	ix;
		char	   *work = palloc(Max(gran->ncells, 1) * (uint64) size);
		DistWork  **dw = reads->dist != 0 && nd > 0 ? palloc0(Max(gran->ncells, 1) * (Size) nd * sizeof(DistWork *)) : NULL;
		SubFactAcc *sfa = NULL;
		/* check-memory: allow bounded to one granule */
		SubFactSlot *sf_map = per_fact ? palloc0(Max(gran->ncells, 1) * sizeof(SubFactSlot)) : NULL;
		int			sfa_cap = 0;

		if (elements && (cd->ndims > 0 || cd->nmeasures > 0) && !leaves_in_granule(cd, v))
			goto done;
		if (elements && (cd->ndims > 0 || cd->nmeasures > 0))
		{
			const uint16 len_col = (uint16) (v->hdr->chunks[elem_group_leaf(cd, v) + 1].flags >> SIFT_CHUNK_GROUP_SHIFT);
			uint32		total = 0;

			for (int d = 0; d < cd->ndims; d++)
				edim[d] = (v->hdr->chunks[cd->dim_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			for (int m = 0; m < cd->nmeasures; m++)
				emeas[m] = (v->hdr->chunks[cd->meas_leaf[m] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			for (int d = 0; d < cd->ndistinct; d++)
				edist[d] = (v->hdr->chunks[cd->dist_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			row_dim = (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && !edim[0];
			has_lay = sift_granule_array_layout(v, len_col, &lay);
			for (int i = 0; has_lay && i < nrows; i++)
				total += lay.offsets[rows[i] + 1] - lay.offsets[rows[i]];
			nerows = total;
			if (nerows > 0)
			{
				uint32		k = 0;

				/* check-memory: allow bounded to one granule's elements */
				erows = palloc((Size) nerows * sizeof(uint32));
				for (int i = 0; i < nrows; i++)
					for (uint32 e = lay.offsets[rows[i]]; e < lay.offsets[rows[i] + 1]; e++)
						erows[k++] = e;
			}
		}
		if (!read_rows(cd, v, rows, nrows, erows, nerows, edim, emeas, edist, reads, &rv))
			goto done;
		if (gran->ncells > 0)
			memcpy(work, gran->cells, (uint64) gran->ncells * size);
		if (!index_cells(cd, work, gran->ncells, &rv, &ix))
			goto done;
		for (int i = 0, e_i = 0; i < nrows; i++)
		{
			if (!elements)
			{
				int			di[SIFT_PREAGG_MAX_DIMS];
				uint32		cidx = 0;
				SiftPreaggGroupHdr *grp;

				for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
					di[d] = i;
				grp = indexed_group_at(cd, work, &ix, &rv, di, 0, &cidx);

				if (!subtract_cell_entry(cd, grp, cidx, &rv, reads, emeas, edist, dw, NULL, i, i))
					goto done;
				continue;
			}
			if (row_dim)
			{
				int			di[SIFT_PREAGG_MAX_DIMS] = {0};
				uint32		fnull = 0;
				SiftPreaggGroupHdr *grp;

				for (int d = 0; d < cd->ndims; d++)
				{
					di[d] = edim[d] ? 0 : i;
					fnull |= (uint32) edim[d] << d;
				}
				grp = indexed_group_at(cd, work, &ix, &rv, di, fnull, NULL);
				if (grp == NULL || grp->row_count == 0)
					goto done;
				grp->row_count--;
			}
			if (has_lay)
			{
				const uint32 cnt = lay.offsets[rows[i] + 1] - lay.offsets[rows[i]];
				int			nsfa = 0;

				for (uint32 k = 0; k < cnt; k++, e_i++)
				{
					int			di[SIFT_PREAGG_MAX_DIMS];
					uint32		cidx = 0;
					SiftPreaggGroupHdr *grp;

					for (int d = 0; d < cd->ndims; d++)
						di[d] = edim[d] ? e_i : i;
					grp = indexed_group_at(cd, work, &ix, &rv, di, 0, &cidx);
					if (!subtract_cell_entry(cd, grp, cidx, &rv, reads, emeas, edist, dw, per_fact && grp != NULL ? sub_fact_for(&sfa, &nsfa, &sfa_cap, sf_map, cidx, i + 1) : NULL, i, e_i))
						goto done;
				}
				if (per_fact && nsfa > 0 && !subtract_row_facts(cd, work, reads, sfa, nsfa))
					goto done;
			}
		}
		if (dw != NULL && !flush_dist_work(cd, gran, work, dw))
			goto done;
		if (gran->ncells > 0)
			memcpy(gran->cells, work, (uint64) gran->ncells * size);
		ok = true;
	}
done:
	if (reads->peak_bytes != NULL)
		*reads->peak_bytes = MemoryContextMemAllocated(old, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return ok;
}

static bool
add_float(SiftPreaggMeasure *pm, double val)
{
	const double t = pm->u.f.sum_hi + val;
	const double lo = pm->u.f.sum_lo + (fabs(pm->u.f.sum_hi) >= fabs(val) ? (pm->u.f.sum_hi - t) + val : (val - t) + pm->u.f.sum_hi);

	if (!isfinite(val) || pm->special != 0 ||
		(pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_SUM_OVERFLOW)) != 0 ||
		!isfinite(pm->u.f.sum_hi) || !isfinite(pm->u.f.sum_lo) || !isfinite(t) || !isfinite(lo))
		return false;
	pm->u.f.sum_hi = t;
	pm->u.f.sum_lo = lo;
	if (pm->count_nonnull == 0 || val < pm->u.f.min_f)
		pm->u.f.min_f = val;
	if (pm->count_nonnull == 0 || val > pm->u.f.max_f)
		pm->u.f.max_f = val;
	pm->count_nonnull++;
	return true;
}

static bool
add_row_facts(const SiftPreaggCubeDesc *cd, void *work, const SiftPreaggReads *reads, const SubFactAcc *sfa, int nsfa)
{
	for (int k = 0; k < nsfa; k++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, work, sfa[k].cidx);
		uint64	   *fc = (uint64 *) sift_pag_fact_count(cd, grp);

		(*fc)++;
		for (int m = 0; m < cd->nmeasures; m++)
		{
			double		favg;

			if (sfa[k].f.cnt[m] == 0)
				continue;
			favg = sift_pag_facts_mean(&sfa[k].f, m, cd->meas_kind[m] >= SIFT_PMEAS_F4);
			if (((reads->meas >> m) & 1) &&
				!add_float((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m), favg))
				return false;
			if (cd->bin_meas == m + 1)
				((SiftPreaggBins *) sift_pag_fact_bins(cd, grp))->n[sift_pag_bin_f8(cd->bin_cut, favg)]++;
		}
	}
	return true;
}

static bool
add_cell_entry(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp, uint32 cell_idx, const RowVals *rv,
			   const SiftPreaggReads *reads, const bool *emeas, const bool *edist, DistWork **dw, SubFactAcc *sf, int r_i, int e_i)
{
	int			bin = SIFT_PAG_NBINS;

	if (grp == NULL)
		return false;
	grp->row_count++;
	for (int m = 0; m < cd->nmeasures; m++)
	{
		SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);
		const int	mi = emeas[m] ? e_i : r_i;

		if (rv->mnull[m] == NULL || rv->mnull[m][mi])
			continue;
		if ((reads->meas >> m) & 1)
		{
			if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
			{
				if (!add_float(pm, rv->fval[m][mi]))
					return false;
			}
			else
			{
				const int64 val = rv->ival[m][mi];

				sift_preagg_sum_i64(pm, val, 1);
				if (pm->count_nonnull == 1 || val < pm->u.i.min_i)
					pm->u.i.min_i = val;
				if (pm->count_nonnull == 1 || val > pm->u.i.max_i)
					pm->u.i.max_i = val;
			}
		}
		if (sf != NULL)
		{
			sf->f.cnt[m]++;
			if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
				sift_pag_fact_add_f8(&sf->f.fsum[m], &sf->f.fcomp[m], &sf->f.flags[m], sf->f.cnt[m], rv->fval[m][mi], sift_nan_op(true, cd->meas_kind[m] == SIFT_PMEAS_F4));
			else
				sift_pag_sum_add(&sf->f.isum_lo[m], &sf->f.isum_hi[m], rv->ival[m][mi]);
		}
		if (cd->bin_meas == m + 1)
		{
			bin = cd->meas_kind[m] >= SIFT_PMEAS_F4 ? sift_pag_bin_f8(cd->bin_cut, rv->fval[m][mi]) : sift_pag_bin_i64(cd->bin_cut, rv->ival[m][mi]);
			((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[bin]++;
		}
	}
	for (int d = 0; d < cd->ndistinct; d++)
	{
		const int	di = edist[d] ? e_i : r_i;
		const int	dslot = cd->bin_meas != 0 ? d * (SIFT_PAG_NBINS + 1) + bin : d;

		if (!((reads->dist >> d) & 1) || rv->distnull[d][di])
			continue;
		if (dw == NULL || !take_dist(cd, grp, cell_idx, dw, dslot, rv->dist[d][di]))
			return false;
	}
	return true;
}

static bool
flush_dist_add_work(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, void *work, DistWork **dw)
{
	const uint32 nd = sift_pag_cell_ndist(cd);

	for (uint32 c = 0; c < gran->ncells; c++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) sift_pag_group(cd, work, c);

		for (uint32 dslot = 0; dslot < nd; dslot++)
		{
			DistWork   *w = dw[c * nd + dslot];
			SiftPreaggDistRef *ref;
			SiftPreaggDistRef kept;
			SiftPreaggDistinct set = {0};
			SiftPreaggDistIter it;
			SiftPartBuf out = {0};
			int64		v;
			uint32		mult;
			MemoryContext prev;

			if (w == NULL)
				continue;
			ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) dslot);
			if (ref->len > 0)
			{
				const uint8 *bytes = sift_preagg_gran_dist_read(gran->rel, gran, ref);

				if (!sift_preagg_dist_iter_init(&it, ref, bytes))
					return false;
				while (sift_preagg_dist_iter_next(&it, &v, &mult))
					sift_preagg_distinct_add(&set, v, NULL, mult);
			}
			for (uint32 i = 0; i < w->n; i++)
				sift_preagg_distinct_add(&set, w->taken[i], NULL, 1);
			kept = sift_preagg_distinct_write(&out, &set, NULL);
			if (kept.len > 0)
			{
				prev = MemoryContextSwitchTo(gran->cx);
				kept.off = (uint32) gran->dist.len;
				sift_part_buf_append(&gran->dist, out.data, out.len);
				MemoryContextSwitchTo(prev);
				kept.mode |= SIFT_PDIST_PATCHED;
			}
			*ref = kept;
		}
	}
	return true;
}

bool
sift_preagg_v2_add(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, const uint16 *rows, uint16 nrows, const SiftPreaggReads *reads)
{
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const bool	elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0 && reads->per_fact;
	MemoryContext old,
				scratch;
	bool		ok = false;

	if (nrows == 0)
		return true;
	if ((nrows != 0 && cd->nsketches != 0 && reads->sketches) || (per_fact && (cd->flags & SIFT_PCUBE_ELEM_ENUM) != 0))
		return false;
	old = CurrentMemoryContext;
	scratch = sift_mem_allocset_create(old, "sift preagg add");
	MemoryContextSwitchTo(scratch);
	{
		bool		edim[SIFT_PREAGG_MAX_DIMS] = {0},
					emeas[SIFT_PREAGG_MAX_MEAS] = {0},
					edist[SIFT_PREAGG_MAX_DIST] = {0};
		bool		row_dim = false,
					has_lay = false;
		SiftArrayLayout lay = {0};
		uint32	   *erows = NULL;
		uint32		nerows = 0;
		RowVals		rv = {0};
		CellIndex	ix;
		char	   *work = palloc(Max(gran->ncells, 1) * (uint64) size);
		DistWork  **dw = reads->dist != 0 && nd > 0 ? palloc0(Max(gran->ncells, 1) * (Size) nd * sizeof(DistWork *)) : NULL;
		SubFactSlot *sf_map = per_fact ? palloc0(Max(gran->ncells, 1) * sizeof(SubFactSlot)) : NULL;
		SubFactAcc *sfa = NULL;
		int			nsfa = 0,
					sfa_cap = 0;

		if (elements && (cd->ndims > 0 || cd->nmeasures > 0) && !leaves_in_granule(cd, v))
			goto done;
		if (elements && (cd->ndims > 0 || cd->nmeasures > 0))
		{
			const uint16 len_col = (uint16) (v->hdr->chunks[elem_group_leaf(cd, v) + 1].flags >> SIFT_CHUNK_GROUP_SHIFT);
			uint32		total = 0;

			for (int d = 0; d < cd->ndims; d++)
				edim[d] = (v->hdr->chunks[cd->dim_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			for (int m = 0; m < cd->nmeasures; m++)
				emeas[m] = (v->hdr->chunks[cd->meas_leaf[m] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			for (int d = 0; d < cd->ndistinct; d++)
				edist[d] = (v->hdr->chunks[cd->dist_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			row_dim = (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && !edim[0];
			has_lay = sift_granule_array_layout(v, len_col, &lay);
			for (int i = 0; has_lay && i < nrows; i++)
				total += lay.offsets[rows[i] + 1] - lay.offsets[rows[i]];
			nerows = total;
			if (nerows > 0)
			{
				uint32		k = 0;

				/* check-memory: allow bounded to one granule's elements */
				erows = palloc((Size) nerows * sizeof(uint32));
				for (int i = 0; i < nrows; i++)
					for (uint32 e = lay.offsets[rows[i]]; e < lay.offsets[rows[i] + 1]; e++)
						erows[k++] = e;
			}
		}
		if (!read_rows(cd, v, rows, nrows, erows, nerows, edim, emeas, edist, reads, &rv))
			goto done;
		if (gran->ncells > 0)
			memcpy(work, gran->cells, (uint64) gran->ncells * size);
		if (!index_cells(cd, work, gran->ncells, &rv, &ix))
			goto done;
		for (int i = 0, e_i = 0; i < nrows; i++)
		{
			if (!elements)
			{
				int			di[SIFT_PREAGG_MAX_DIMS];
				uint32		cidx = 0;
				SiftPreaggGroupHdr *grp;

				for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
					di[d] = i;
				grp = indexed_group_at(cd, work, &ix, &rv, di, 0, &cidx);
				if (!add_cell_entry(cd, grp, cidx, &rv, reads, emeas, edist, dw, NULL, i, i))
					goto done;
				continue;
			}
			if (row_dim)
			{
				int			di[SIFT_PREAGG_MAX_DIMS] = {0};
				uint32		fnull = 0;
				SiftPreaggGroupHdr *grp;

				for (int d = 0; d < cd->ndims; d++)
				{
					di[d] = edim[d] ? 0 : i;
					fnull |= (uint32) edim[d] << d;
				}
				grp = indexed_group_at(cd, work, &ix, &rv, di, fnull, NULL);
				if (grp == NULL)
					goto done;
				grp->row_count++;
			}
			if (has_lay)
			{
				const uint32 cnt = lay.offsets[rows[i] + 1] - lay.offsets[rows[i]];

				for (uint32 k = 0; k < cnt; k++, e_i++)
				{
					int			di[SIFT_PREAGG_MAX_DIMS];
					uint32		cidx = 0;
					SiftPreaggGroupHdr *grp;

					for (int d = 0; d < cd->ndims; d++)
						di[d] = edim[d] ? e_i : i;
					grp = indexed_group_at(cd, work, &ix, &rv, di, 0, &cidx);
					if (!add_cell_entry(cd, grp, cidx, &rv, reads, emeas, edist, dw, per_fact && grp != NULL ? sub_fact_for(&sfa, &nsfa, &sfa_cap, sf_map, cidx, i + 1) : NULL, i, e_i))
						goto done;
				}
				if (per_fact && nsfa > 0 && !add_row_facts(cd, work, reads, sfa, nsfa))
					goto done;
				nsfa = 0;
			}
		}
		if (dw != NULL && !flush_dist_add_work(cd, gran, work, dw))
			goto done;
		if (gran->ncells > 0)
			memcpy(gran->cells, work, (uint64) gran->ncells * size);
		ok = true;
	}
done:
	if (reads->peak_bytes != NULL)
		*reads->peak_bytes = MemoryContextMemAllocated(old, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return ok;
}

typedef struct GroupLeafVal
{
	bool		replaced;
	bool		is_elem;
	uint32		count;
	SiftCellKind kind;
	SiftCell   *cells;
} GroupLeafVal;

typedef struct GroupAddCtx
{
	const SiftPreaggCubeDesc *cd;
	GroupLeafVal dim[SIFT_PREAGG_MAX_DIMS];
	GroupLeafVal meas[SIFT_PREAGG_MAX_MEAS];
	GroupLeafVal dist[SIFT_PREAGG_MAX_DIST];
} GroupAddCtx;

static void
group_leaf_store(GroupLeafVal *lv, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell)
{
	if (!lv->replaced)
	{
		lv->replaced = true;
		lv->is_elem = is_elem;
		lv->count = elem_count;
		lv->kind = kind;
		if (elem_count > 0)
			lv->cells = palloc0((Size) elem_count * sizeof(SiftCell));
	}
	if (cell != NULL && elem_idx < lv->count)
		lv->cells[elem_idx] = *cell;
}

static void
group_add_cell_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	GroupAddCtx *ctx = (GroupAddCtx *) arg;
	const SiftPreaggCubeDesc *cd = ctx->cd;

	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf_idx)
			group_leaf_store(&ctx->dim[d], kind, is_elem, elem_idx, elem_count, cell);
	for (int m = 0; m < cd->nmeasures; m++)
		if (cd->meas_leaf[m] == leaf_idx)
			group_leaf_store(&ctx->meas[m], kind, is_elem, elem_idx, elem_count, cell);
	for (int d = 0; d < cd->ndistinct; d++)
		if (cd->dist_leaf[d] == leaf_idx)
			group_leaf_store(&ctx->dist[d], kind, is_elem, elem_idx, elem_count, cell);
}

static void
group_fill_dim(const SiftPreaggCubeDesc *cd, int d, const GroupLeafVal *lv, RowVals *r1)
{
	uint32		n = lv->count;

	r1->dnull[d] = palloc0(Max(n, 1) * sizeof(bool));
	if (cd->dim_kind[d] == SIFT_PDIM_DICT32)
	{
		r1->dstr[d] = palloc0(Max(n, 1) * sizeof(SiftStrCell));
		r1->dim[d] = NULL;
		for (uint32 j = 0; j < n; j++)
		{
			r1->dnull[d][j] = lv->cells[j].isnull;
			r1->dstr[d][j].isnull = lv->cells[j].isnull;
			if (!lv->cells[j].isnull)
			{
				r1->dstr[d][j].p = lv->cells[j].s;
				r1->dstr[d][j].len = lv->cells[j].slen;
			}
		}
	}
	else
	{
		r1->dim[d] = palloc0(Max(n, 1) * sizeof(int64));
		r1->dstr[d] = NULL;
		for (uint32 j = 0; j < n; j++)
		{
			r1->dnull[d][j] = lv->cells[j].isnull;
			r1->dim[d][j] = lv->cells[j].i;
		}
	}
}

static void
group_fill_meas(const SiftPreaggCubeDesc *cd, int m, const GroupLeafVal *lv, RowVals *r1)
{
	uint32		n = lv->count;

	r1->mnull[m] = palloc0(Max(n, 1) * sizeof(bool));
	if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
	{
		r1->fval[m] = palloc0(Max(n, 1) * sizeof(double));
		for (uint32 j = 0; j < n; j++)
		{
			r1->mnull[m][j] = lv->cells[j].isnull;
			r1->fval[m][j] = lv->cells[j].f;
		}
	}
	else
	{
		r1->ival[m] = palloc0(Max(n, 1) * sizeof(int64));
		for (uint32 j = 0; j < n; j++)
		{
			r1->mnull[m][j] = lv->cells[j].isnull;
			r1->ival[m][j] = lv->cells[j].i;
		}
	}
}

static void
group_fill_dist(int d, const GroupLeafVal *lv, RowVals *r1)
{
	uint32		n = lv->count;

	r1->distnull[d] = palloc0(Max(n, 1) * sizeof(bool));
	r1->dist[d] = palloc0(Max(n, 1) * sizeof(int64));
	for (uint32 j = 0; j < n; j++)
	{
		r1->distnull[d][j] = lv->cells[j].isnull;
		r1->dist[d][j] = lv->cells[j].i;
	}
}

bool
sift_preagg_v2_add_group(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v,
						 const SiftColDeltaGranMap *gm, const uint16 *rows, uint16 nrows, const SiftPreaggReads *reads)
{
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const bool	elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0 && reads->per_fact;
	MemoryContext old,
				scratch;
	bool		ok = false;

	if (nrows == 0)
		return true;
	if (gm == NULL)
		return sift_preagg_v2_add(cd, gran, v, rows, nrows, reads);
	if ((cd->nsketches != 0 && reads->sketches) || (per_fact && (cd->flags & SIFT_PCUBE_ELEM_ENUM) != 0))
		return false;
	old = CurrentMemoryContext;
	scratch = sift_mem_allocset_create(old, "sift preagg add group");
	MemoryContextSwitchTo(scratch);
	{
		bool		edim[SIFT_PREAGG_MAX_DIMS] = {0},
					emeas[SIFT_PREAGG_MAX_MEAS] = {0},
					edist[SIFT_PREAGG_MAX_DIST] = {0};
		bool		row_dim = false,
					has_lay = false;
		SiftArrayLayout lay = {0};
		uint32	   *erows = NULL;
		uint32		nerows = 0;
		RowVals		rv = {0};
		CellIndex	ix;
		char	   *work = palloc(Max(gran->ncells, 1) * (uint64) size);
		DistWork  **dw = reads->dist != 0 && nd > 0 ? palloc0(Max(gran->ncells, 1) * (Size) nd * sizeof(DistWork *)) : NULL;
		SubFactSlot *sf_map = per_fact ? palloc0(Max(gran->ncells, 1) * sizeof(SubFactSlot)) : NULL;
		SubFactAcc *sfa = NULL;
		int			sfa_cap = 0;

		if (elements && (cd->ndims > 0 || cd->nmeasures > 0) && !leaves_in_granule(cd, v))
			goto done;
		if (elements && (cd->ndims > 0 || cd->nmeasures > 0))
		{
			const uint16 len_col = (uint16) (v->hdr->chunks[elem_group_leaf(cd, v) + 1].flags >> SIFT_CHUNK_GROUP_SHIFT);
			uint32		total = 0;

			for (int d = 0; d < cd->ndims; d++)
				edim[d] = (v->hdr->chunks[cd->dim_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			for (int m = 0; m < cd->nmeasures; m++)
				emeas[m] = (v->hdr->chunks[cd->meas_leaf[m] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			for (int d = 0; d < cd->ndistinct; d++)
				edist[d] = (v->hdr->chunks[cd->dist_leaf[d] + 1].flags & SIFT_CHUNK_ELEMS) != 0;
			row_dim = (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && !edim[0];
			has_lay = sift_granule_array_layout(v, len_col, &lay);
			for (int i = 0; has_lay && i < nrows; i++)
				total += lay.offsets[rows[i] + 1] - lay.offsets[rows[i]];
			nerows = total;
			if (nerows > 0)
			{
				uint32		k = 0;

				/* check-memory: allow bounded to one granule's elements */
				erows = palloc((Size) nerows * sizeof(uint32));
				for (int i = 0; i < nrows; i++)
					for (uint32 e = lay.offsets[rows[i]]; e < lay.offsets[rows[i] + 1]; e++)
						erows[k++] = e;
			}
		}
		if (!read_rows(cd, v, rows, nrows, erows, nerows, edim, emeas, edist, reads, &rv))
			goto done;
		if (gran->ncells > 0)
			memcpy(work, gran->cells, (uint64) gran->ncells * size);
		if (!index_cells(cd, work, gran->ncells, &rv, &ix))
			goto done;
		for (int i = 0, e_base = 0; i < nrows; i++)
		{
			const uint16 r = rows[i];
			const uint32 old_cnt = has_lay ? lay.offsets[r + 1] - lay.offsets[r] : 0;
			uint32		cnt = old_cnt;
			GroupAddCtx gctx = {.cd = cd};
			SiftColDeltaPatchIter it;
			RowVals		r1 = rv;
			bool		any_rep = false;

			sift_col_delta_patches_all(&it, gm);
			for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
			{
				if (p->row_ordinal == r && (p->flags & SIFT_CDCOL_GROUP_REPLACE) != 0)
				{
					sift_cdi_walk_group(p, group_add_cell_cb, &gctx);
					any_rep = true;
				}
			}
			for (int d = 0; any_rep && d < cd->ndims; d++)
			{
				if (gctx.dim[d].replaced)
				{
					group_fill_dim(cd, d, &gctx.dim[d], &r1);
					if (gctx.dim[d].is_elem)
						cnt = gctx.dim[d].count;
				}
				else
				{
					const int	off = edim[d] ? e_base : i;

					if (r1.dnull[d] != NULL)
						r1.dnull[d] += off;
					if (r1.dim[d] != NULL)
						r1.dim[d] += off;
					if (r1.dstr[d] != NULL)
						r1.dstr[d] += off;
				}
			}
			for (int m = 0; any_rep && m < cd->nmeasures; m++)
			{
				if (gctx.meas[m].replaced)
				{
					group_fill_meas(cd, m, &gctx.meas[m], &r1);
					if (gctx.meas[m].is_elem)
						cnt = gctx.meas[m].count;
				}
				else
				{
					const int	off = emeas[m] ? e_base : i;

					if (r1.mnull[m] != NULL)
						r1.mnull[m] += off;
					if (r1.ival[m] != NULL)
						r1.ival[m] += off;
					if (r1.fval[m] != NULL)
						r1.fval[m] += off;
				}
			}
			for (int d = 0; any_rep && d < cd->ndistinct; d++)
			{
				if (gctx.dist[d].replaced)
					group_fill_dist(d, &gctx.dist[d], &r1);
				else
				{
					const int	off = edist[d] ? e_base : i;

					if (r1.distnull[d] != NULL)
						r1.distnull[d] += off;
					if (r1.dist[d] != NULL)
						r1.dist[d] += off;
				}
			}
			if (!elements)
			{
				int			di[SIFT_PREAGG_MAX_DIMS];
				uint32		cidx = 0;
				SiftPreaggGroupHdr *grp;
				const int	ri = any_rep ? 0 : i;

				for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
					di[d] = ri;
				grp = indexed_group_at(cd, work, &ix, &r1, di, 0, &cidx);
				if (!add_cell_entry(cd, grp, cidx, &r1, reads, emeas, edist, dw, NULL, ri, ri))
					goto done;
				continue;
			}
			if (row_dim)
			{
				int			di[SIFT_PREAGG_MAX_DIMS] = {0};
				uint32		fnull = 0;
				SiftPreaggGroupHdr *grp;
				const int	ri = any_rep ? 0 : i;

				for (int d = 0; d < cd->ndims; d++)
				{
					di[d] = edim[d] ? 0 : ri;
					fnull |= (uint32) edim[d] << d;
				}
				grp = indexed_group_at(cd, work, &ix, &r1, di, fnull, NULL);
				if (grp == NULL)
					goto done;
				grp->row_count++;
			}
			if (has_lay || any_rep)
			{
				int			nsfa = 0;

				for (uint32 k = 0; k < cnt; k++)
				{
					int			di[SIFT_PREAGG_MAX_DIMS];
					uint32		cidx = 0;
					SiftPreaggGroupHdr *grp;
					const int	ri = any_rep ? 0 : i;
					const int	ei = any_rep ? (int) k : e_base + (int) k;

					for (int d = 0; d < cd->ndims; d++)
						di[d] = edim[d] ? ei : ri;
					grp = indexed_group_at(cd, work, &ix, &r1, di, 0, &cidx);
					if (!add_cell_entry(cd, grp, cidx, &r1, reads, emeas, edist, dw, per_fact && grp != NULL ? sub_fact_for(&sfa, &nsfa, &sfa_cap, sf_map, cidx, i + 1) : NULL, ri, ei))
						goto done;
				}
				if (per_fact && nsfa > 0 && !add_row_facts(cd, work, reads, sfa, nsfa))
					goto done;
			}
			e_base += (int) old_cnt;
		}
		if (dw != NULL && !flush_dist_add_work(cd, gran, work, dw))
			goto done;
		if (gran->ncells > 0)
			memcpy(gran->cells, work, (uint64) gran->ncells * size);
		ok = true;
	}
done:
	if (reads->peak_bytes != NULL)
		*reads->peak_bytes = MemoryContextMemAllocated(old, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return ok;
}

bool
sift_preagg_v2_repatch(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, int m, const uint16 *rows, const int64 *values, const bool *isnull, uint16 nrows)
{
	const uint32 size = sift_pag_cell_size(cd);
	RowVals		rv = {0};
	CellIndex	ix;
	char	   *work = palloc(Max(gran->ncells, 1) * (uint64) size);

	if (cd->nsketches != 0 || cd->meas_kind[m] != SIFT_PMEAS_INT64 || (cd->flags & SIFT_PCUBE_PER_FACT) != 0)
		return false;
	if (!read_rows(cd, v, rows, nrows, NULL, 0, (bool[SIFT_PREAGG_MAX_DIMS]) {0}, (bool[SIFT_PREAGG_MAX_MEAS]) {0},
				   (bool[SIFT_PREAGG_MAX_DIST]) {0}, &(SiftPreaggReads) {.meas = UINT32_C(1) << m}, &rv))
		return false;
	if (gran->ncells > 0)
		memcpy(work, gran->cells, (uint64) gran->ncells * size);
	if (!index_cells(cd, work, gran->ncells, &rv, &ix))
		return false;
	for (int i = 0; i < nrows; i++)
	{
		SiftPreaggGroupHdr *grp = indexed_group(cd, work, &ix, &rv, i);
		SiftPreaggMeasure *pm;

		if (grp == NULL || grp->row_count == 0)
			return false;
		pm = (SiftPreaggMeasure *) sift_pag_measure(cd, grp, m);
		if (!rv.mnull[m][i])
			sift_preagg_sum_i64(pm, rv.ival[m][i], -1);
		if (!rv.mnull[m][i] && cd->bin_meas == m + 1 && !take_bin((SiftPreaggBins *) sift_pag_bins(cd, grp), sift_pag_bin_i64(cd->bin_cut, rv.ival[m][i])))
			return false;
		if (!isnull[i])
			sift_preagg_sum_i64(pm, values[i], 1);
		if (!isnull[i] && cd->bin_meas == m + 1)
			((SiftPreaggBins *) sift_pag_bins(cd, grp))->n[sift_pag_bin_i64(cd->bin_cut, values[i])]++;
	}
	if (gran->ncells > 0)
		memcpy(gran->cells, work, (uint64) gran->ncells * size);
	return true;
}
