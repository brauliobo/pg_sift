/*
 * col/f2/preagg/v2.c - building the cells of SEC_PREAGG version 2 (col/f2/preagg/v2.h).
 */
/* check-memory: allow-allocs the groups of a granule: at most the rows of one granule, 8192 */
#include <math.h>

#include "core/host.h"

#include "col/api/leaf.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "core/hash.h"
#include "core/int128.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "port/pg_bitutils.h"

/* ---- the cells of a granule ---- */

typedef struct MeasAcc
{
	uint64		count;
	uint32		flags;
	uint32		non_finite;
	uint64		sum_lo;
	int64		sum_hi;
	int64		mn,
				mx;
	double		fsum,
				fcomp,
				fmin,
				fmax;
} MeasAcc;

/* The distinct values of a cell: the list (vals, then cap multiplicities of 1, 2 or 3 for >= 3) grows by doubling up to SIFT_PAG_DIST_LIST_MAX, the bitmap of dictionary codes comes with its first code */
typedef struct DistAcc
{
	uint8		n;
	uint8		cap;
	bool		over;
	int64	   *vals;
	uint8	   *bm;
} DistAcc;

static inline uint8 *
dist_mult(const DistAcc *a)
{
	return (uint8 *) (a->vals + a->cap);
}

static void
dist_grow(DistAcc *a)
{
	const uint8 cap = a->cap == 0 ? 4 : (uint8) (a->cap * 2);
	int64	   *vals = palloc((Size) cap * (sizeof(int64) + 1));

	if (a->n > 0)
	{
		memcpy(vals, a->vals, (Size) a->n * sizeof(int64));
		memcpy(vals + cap, dist_mult(a), a->n);
		pfree(a->vals);
	}
	a->vals = vals;
	a->cap = cap;
}

typedef struct Grp
{
	uint64		rows;
	uint64		fact_count;
	uint8		nullmask;
	uint8		flags;
	int64		key[SIFT_PREAGG_MAX_DIMS];
	MeasAcc	   *m;
	MeasAcc	   *fm;
	DistAcc    *d;
	SiftPreaggBins bins;
	SiftPreaggBins fact_bins;
	SiftPreaggElemEnum elem_enum;
	uint32		enum_nn[SIFT_PAG_ENUM_SLOTS];
	int			rf_row;			/* row index r + 1 owning rf_slot, 0: none */
	int			rf_slot;
} Grp;

typedef struct RowFactAcc
{
	Grp		   *g;
	uint32		cnt[SIFT_PREAGG_MAX_MEAS];
	uint32		flags[SIFT_PREAGG_MAX_MEAS];
	double		fsum[SIFT_PREAGG_MAX_MEAS];
	double		fcomp[SIFT_PREAGG_MAX_MEAS];
	uint64		isum_lo[SIFT_PREAGG_MAX_MEAS];
	int64		isum_hi[SIFT_PREAGG_MAX_MEAS];
} RowFactAcc;

typedef struct GranCtx
{
	const SiftPreaggCubeDesc *cd;
	const SiftColIn *cols;
	const SiftDictEnc *const *dicts;
	Grp		   *grp;
	int			ngrp;
	int		   *slot;
	uint32		mask;
	uint32		enum_dict_n;
	uint64		enum_hash[SIFT_PAG_ENUM_SLOTS];
} GranCtx;

struct SiftPreaggBuild
{
	MemoryContext cx;
	MemoryContext gcx;
	SiftPreaggPlan plan;
	uint32		ng;
	SiftPreaggBudget own;
	SiftPreaggBudget *budget;
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES];
	uint32	   *first[SIFT_PREAGG_MAX_CUBES];
	uint32		ncells[SIFT_PREAGG_MAX_CUBES];
	SiftPartBuf dist;
	uint32		flags;
	uint8		cube_flags[SIFT_PREAGG_MAX_CUBES];
};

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
		for (int m = 0; m < cd->nmeasures; m++)
			b->flags |= cd->meas_kind[m] >= SIFT_PMEAS_F4 ? SIFT_PAG_HAS_FLOAT : 0;
	}
	return b;
}

static void
meas_add_int(MeasAcc *a, int64 v)
{
	if (a->count == 0)
		a->mn = a->mx = v;
	else
	{
		a->mn = Min(a->mn, v);
		a->mx = Max(a->mx, v);
	}
	a->count++;
	sift_pag_sum_add(&a->sum_lo, &a->sum_hi, v);
}

static void
meas_add_float(MeasAcc *a, double v)
{
	double		t;

	a->count++;
	if (isnan(v))
	{
		a->flags |= SIFT_PM_HAS_NAN;
		a->non_finite++;
		return;
	}
	if (isinf(v))
	{
		a->flags |= v > 0 ? SIFT_PM_HAS_PINF : SIFT_PM_HAS_NINF;
		a->non_finite++;
	}
	else
	{
		t = a->fsum + v;
		a->fcomp += fabs(a->fsum) >= fabs(v) ? (a->fsum - t) + v : (v - t) + a->fsum;
		a->fsum = t;
		if (!isfinite(t) || !isfinite(a->fcomp))
			a->flags |= SIFT_PM_SUM_OVERFLOW;
	}
	if (!(a->flags & SIFT_PM_HAS_NONNAN))
		a->fmin = a->fmax = v;
	else
	{
		a->fmin = v < a->fmin ? v : a->fmin;
		a->fmax = v > a->fmax ? v : a->fmax;
	}
	a->flags |= SIFT_PM_HAS_NONNAN;
}

static void
dist_add(DistAcc *a, int64 v, const SiftDictEnc *dict)
{
	if (dict != NULL)
	{
		if (a->over)
			return;
		if (dict->n > SIFT_PAG_DIST_BM_BITS || (uint64) v >= dict->n)
		{
			a->over = true;
			return;
		}
		if (a->bm == NULL)
			a->bm = palloc0((dict->n + 7) / 8);
		a->bm[v >> 3] |= (uint8) (1 << (v & 7));
		return;
	}
	if (a->over)
		return;
	for (uint32 i = 0; i < a->n; i++)
		if (a->vals[i] == v)
		{
			if (dist_mult(a)[i] < 3)
				dist_mult(a)[i]++;
			return;
		}
	if (a->n == SIFT_PAG_DIST_LIST_MAX)
	{
		a->over = true;
		return;
	}
	if (a->n == a->cap)
		dist_grow(a);
	dist_mult(a)[a->n] = 1;
	a->vals[a->n++] = v;
}

/* The value of row r of a dimension or distinct column: false for NULL; a NULL flag always has one */
static bool
col_value(const SiftColIn *c, SiftPreaggDimKind kind, int r, int64 *v)
{
	if (kind == SIFT_PDIM_NULLFLAG)
	{
		*v = c->isnull == NULL || !c->isnull[r];
		return true;
	}
	if (c->isnull != NULL && c->isnull[r])
		return false;
	if (kind == SIFT_PDIM_MONTH)
	{
		*v = sift_pag_date_month((int32) c->i[r]);
		return true;
	}
	*v = c->kind == SIFT_CELL_STR ? (int64) c->dcode[r] : c->i[r];
	return true;
}

static uint64
key_hash(const GranCtx *x, uint8 nullmask, const int64 *key)
{
	uint64		h = sift_fmix64(nullmask + 1);

	for (int d = 0; d < x->cd->ndims; d++)
		h = sift_fmix64(h ^ (uint64) key[d]) + d;
	return h;
}

static Grp *
group_of(GranCtx *x, uint8 nullmask, const int64 *key, bool *full)
{
	uint32		h = (uint32) key_hash(x, nullmask, key) & x->mask;
	const SiftPreaggCubeDesc *cd = x->cd;

	for (; x->slot[h] >= 0; h = (h + 1) & x->mask)
	{
		Grp		   *g = &x->grp[x->slot[h]];

		if (g->nullmask == nullmask && memcmp(g->key, key, sizeof(int64) * cd->ndims) == 0)
			return g;
	}
	if (x->ngrp == (int) cd->max_groups_per_gran)
	{
		*full = true;
		return NULL;
	}
	x->slot[h] = x->ngrp;
	x->grp[x->ngrp] = (Grp) {
		.nullmask = nullmask,
		.m = palloc0(Max(cd->nmeasures, 1) * sizeof(MeasAcc)),
		.fm = (cd->flags & SIFT_PCUBE_PER_FACT) ? palloc0(Max(cd->nmeasures, 1) * sizeof(MeasAcc)) : NULL,
		.d = palloc0(Max(sift_pag_cell_ndist(cd), 1) * sizeof(DistAcc))
	};
	memcpy(x->grp[x->ngrp].key, key, sizeof(int64) * cd->ndims);
	return &x->grp[x->ngrp++];
}

static void
fold_row(GranCtx *x, int r, int e, Grp *g, RowFactAcc *rf, bool *full)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	int			bin = SIFT_PAG_NBINS;
	int			eslot = -1;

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
				*full = true;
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
			meas_add_float(&g->m[m], c->f[mr]);
			if (rf != NULL)
				sift_pag_fact_add_f8(&rf->fsum[m], &rf->fcomp[m], &rf->flags[m], ++rf->cnt[m], c->f[mr]);
		}
		else
		{
			meas_add_int(&g->m[m], c->i[mr]);
			if (rf != NULL)
			{
				rf->cnt[m]++;
				sift_pag_sum_add(&rf->isum_lo[m], &rf->isum_hi[m], c->i[mr]);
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
			dist_add(&g->d[slot], v, c->kind == SIFT_CELL_STR ? x->dicts[cd->dist_leaf[d]] : NULL);
	}
}

static void
flush_row_facts(const SiftPreaggCubeDesc *cd, const RowFactAcc *rfa, int nrfa)
{
	for (int k = 0; k < nrfa; k++)
	{
		Grp		   *g = rfa[k].g;

		g->fact_count++;
		for (int m = 0; m < cd->nmeasures; m++)
		{
			double		favg;

			if (rfa[k].cnt[m] == 0)
				continue;
			if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
				favg = sift_pag_fact_mean_f8(rfa[k].fsum[m], rfa[k].fcomp[m], rfa[k].flags[m], rfa[k].cnt[m]);
			else
			{
				const __int128 isum = sift_i128_from_parts(rfa[k].isum_hi[m], rfa[k].isum_lo[m]);

				favg = (double) isum / (double) rfa[k].cnt[m];
			}
			meas_add_float(&g->fm[m], favg);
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

	if (x->nullmask != y->nullmask)
		return x->nullmask < y->nullmask ? -1 : 1;
	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		if (x->key[d] != y->key[d])
			return x->key[d] < y->key[d] ? -1 : 1;
	return 0;
}

typedef struct DistItem
{
	int64		v;
	uint8		mult;
} DistItem;

static int
u32_cmp(const void *a, const void *b)
{
	const int64 x = ((const DistItem *) a)->v,
				y = ((const DistItem *) b)->v;

	return x < y ? -1 : x > y;
}

/* The set of distinct values as the bytes it is stored in, appended to the stream of the granule */
static SiftPreaggDistRef
put_dist(SiftPartBuf *dist, DistAcc *a, const SiftDictEnc *dict)
{
	SiftPreaggDistRef ref = {.off = (uint32) dist->len};

	if (dict != NULL)
	{
		const uint32 bytes = (dict->n + 7) / 8;
		uint32		cnt = 0;
		uint32		codes[SIFT_PAG_DIST_LIST_MAX];

		if (a->over)
		{
			ref.mode = SIFT_PDIST_OVERFLOW;
			return ref;
		}
		for (uint32 i = 0; a->bm != NULL && i < bytes; i++)
			cnt += pg_popcount32(a->bm[i]);
		if (cnt == 0)
			ref.mode = SIFT_PDIST_EMPTY;
		else if (cnt <= SIFT_PAG_DIST_LIST_MAX && cnt * sizeof(uint32) < bytes)
		{
			uint32		k = 0;

			for (uint32 v = 0; v < dict->n && k < lengthof(codes); v++)
				if (a->bm[v >> 3] & (1 << (v & 7)))
					codes[k++] = v;
			sift_part_buf_append(dist, codes, (uint64) cnt * sizeof(uint32));
			ref.mode = SIFT_PDIST_U32_LIST;
		}
		else if (bytes <= UINT16_MAX)
		{
			sift_part_buf_append(dist, a->bm, bytes);
			ref.mode = SIFT_PDIST_DICT_BM;
		}
		else
		{
			a->over = true;
			ref.mode = SIFT_PDIST_OVERFLOW;
		}
	}
	else if (a->over)
		ref.mode = SIFT_PDIST_OVERFLOW;
	else if (a->n > 0)
	{
		DistItem	items[SIFT_PAG_DIST_LIST_MAX];
		int64		vals[SIFT_PAG_DIST_LIST_MAX];
		uint8		mbytes[(SIFT_PAG_DIST_LIST_MAX + 3) / 4] = {0};

		for (uint32 i = 0; i < a->n; i++)
			items[i] = (DistItem) {a->vals[i], dist_mult(a)[i]};
		qsort(items, a->n, sizeof(DistItem), u32_cmp);
		for (uint32 i = 0; i < a->n; i++)
		{
			vals[i] = items[i].v;
			mbytes[i >> 2] |= (uint8) ((items[i].mult & 3) << ((i & 3) * 2));
		}
		sift_part_buf_append(dist, vals, (uint64) a->n * sizeof(int64));
		sift_part_buf_append(dist, mbytes, (a->n + 3) / 4);
		ref.mode = SIFT_PDIST_I64_LIST;
		ref.count = (uint8) a->n;
	}
	SIFT_INVARIANT(dist->len - ref.off <= UINT16_MAX, "preagg distinct set length fits uint16");
	ref.len = (uint16) (dist->len - ref.off);
	return ref;
}

static void
put_group(SiftPartBuf *cells, SiftPartBuf *dist, const GranCtx *x, Grp *g)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	const uint32 nd = sift_pag_cell_ndist(cd);
	const uint64 gh_off = cells->len;
	SiftPreaggGroupHdr gh = {.row_count = g->rows,.dim_null_mask = g->nullmask};

	memcpy(gh.keys, g->key, sizeof(gh.keys));
	for (uint32 slot = 0; slot < nd; slot++)
		gh.flags |= g->d[slot].over ? SIFT_PGRP_DIST_OVERFLOW : 0;
	sift_part_buf_append(cells, &gh, sizeof(gh));
	for (int m = 0; m < cd->nmeasures; m++)
	{
		const MeasAcc *a = &g->m[m];
		SiftPreaggMeasure pm = {.count_nonnull = a->count,.flags = a->flags};

		if (cd->meas_kind[m] >= SIFT_PMEAS_F4)
		{
			pm.flags |= SIFT_PM_IS_FLOAT;
			pm.non_finite = a->non_finite;
			pm.u.f.sum_hi = a->fsum;
			pm.u.f.sum_lo = a->fcomp;
			pm.u.f.min_f = a->fmin;
			pm.u.f.max_f = a->fmax;
		}
		else
		{
			pm.flags |= cd->meas_kind[m] == SIFT_PMEAS_NUM64 ? SIFT_PM_IS_NUM64 : 0;
			pm.scale = cd->meas_kind[m] == SIFT_PMEAS_NUM64 ? x->cols[cd->meas_leaf[m]].scale : 0;
			pm.u.i.sum_lo = (int64) a->sum_lo;
			pm.u.i.sum_hi = a->sum_hi;
			pm.u.i.min_i = a->mn;
			pm.u.i.max_i = a->mx;
		}
		sift_part_buf_append(cells, &pm, sizeof(pm));
	}
	sift_part_buf_append(cells, &g->bins, sift_pag_bins_size(cd));
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		sift_part_buf_append(cells, &g->fact_count, sizeof(g->fact_count));
		for (int m = 0; m < cd->nmeasures; m++)
		{
			const MeasAcc *a = &g->fm[m];
			SiftPreaggMeasure pm = {
				.count_nonnull = a->count,
				.flags = a->flags | SIFT_PM_IS_FLOAT,
				.non_finite = a->non_finite,
				.u.f = {.sum_hi = a->fsum,.sum_lo = a->fcomp,.min_f = a->fmin,.max_f = a->fmax}
			};

			sift_part_buf_append(cells, &pm, sizeof(pm));
		}
		sift_part_buf_append(cells, &g->fact_bins, sift_pag_bins_size(cd));
		if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
			sift_part_buf_append(cells, &g->elem_enum, sizeof(g->elem_enum));
		if (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN)
			sift_part_buf_append(cells, g->enum_nn, sizeof(g->enum_nn));
	}
	for (uint32 slot = 0; slot < nd; slot++)
	{
		const int	d = cd->bin_meas != 0 ? (int) (slot / (SIFT_PAG_NBINS + 1)) : (int) slot;
		const SiftPreaggDistRef ref = put_dist(dist, &g->d[slot], x->cols[cd->dist_leaf[d]].kind == SIFT_CELL_STR ? x->dicts[cd->dist_leaf[d]] : NULL);

		if (ref.mode == SIFT_PDIST_OVERFLOW)
			((SiftPreaggGroupHdr *) (cells->data + gh_off))->flags |= SIFT_PGRP_DIST_OVERFLOW;
		sift_part_buf_append(cells, &ref, sizeof(ref));
	}
}

/* A column the cube reads that holds a value the column cannot keep leaves the granule out */
static bool
cols_exact(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, int nrows, int nvals)
{
	for (int i = 0; i < cd->ndims + cd->nmeasures + cd->ndistinct; i++)
	{
		const int	leaf = i < cd->ndims ? cd->dim_leaf[i] : i < cd->ndims + cd->nmeasures ? cd->meas_leaf[i - cd->ndims] : cd->dist_leaf[i - cd->ndims - cd->nmeasures];
		const SiftColIn *c = &cols[leaf];
		const int	n = c->group1 == 0 ? nrows : nvals;

		for (int r = 0; c->tag != NULL && r < n; r++)
			if (c->tag[r] != 0 && c->tag[r] != SIFT_COLTAG_JNULL)
				return false;
		if (i < cd->ndims && cd->dim_kind[i] == SIFT_PDIM_MONTH)
		{
			if (c->kind != SIFT_CELL_INT)
				return false;
			for (int r = 0; r < n; r++)
				if ((c->isnull == NULL || !c->isnull[r]) && (c->i[r] < SIFT_PAG_MONTH_DAY_MIN || c->i[r] > SIFT_PAG_MONTH_DAY_MAX))
					return false;
		}
	}
	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
	{
		const SiftColIn *c = &cols[cd->enum_leaf];
		const int	n = c->group1 == 0 ? nrows : nvals;

		for (int r = 0; c->tag != NULL && r < n; r++)
			if (c->tag[r] != 0 && c->tag[r] != SIFT_COLTAG_JNULL)
				return false;
	}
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

/* The arrays of every row are ones the leaves hold: a row whose document they cannot (a tag on its lengths) sends its elements to the heap */
static bool
lengths_exact(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, int nrows)
{
	const SiftColIn *len = elem_lengths(cd, cols);

	for (int r = 0; len->tag != NULL && r < nrows; r++)
		if (len->tag[r] != 0)
			return false;
	return true;
}

/* No leaf of the elements of a SIFT_PCUBE_LIST cube holds a value it cannot (a JSON null is the NULL of a declared column) */
static bool
list_exact(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, int ncols, int nvals)
{
	const int	group1 = cols[elem_group_leaf(cd, cols)].group1;

	for (int c = 0; c < ncols; c++)
		for (int r = 0; cols[c].group1 == group1 && cols[c].tag != NULL && r < nvals; r++)
			if (cols[c].tag[r] != 0 && cols[c].tag[r] != SIFT_COLTAG_JNULL)
				return false;
	return true;
}

/* The granule is one the cube can hold: the columns it reads, and those of the elements it folds, hold no value they cannot */
static bool
cube_exact(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, int ncols, int nrows, int nvals)
{
	if (cd->flags & SIFT_PCUBE_LIST)
		return list_exact(cd, cols, ncols, nvals) && cols_exact(cd, cols, nrows, nvals) && lengths_exact(cd, cols, nrows);
	return cols_exact(cd, cols, nrows, nvals) && (!(cd->flags & SIFT_PCUBE_ELEMENTS) || lengths_exact(cd, cols, nrows));
}

static RowFactAcc *
row_fact_for(RowFactAcc **rfa, int *nrfa, int *cap, Grp *g, int stamp)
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
	(*rfa)[*nrfa] = (RowFactAcc) {.g = g};
	return &(*rfa)[(*nrfa)++];
}

static void
fold_rows(GranCtx *x, const SiftColIn *len, int nrows, bool *full)
{
	const SiftPreaggCubeDesc *cd = x->cd;
	const bool	row_dim = len != NULL && (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && x->cols[cd->dim_leaf[0]].group1 == 0;
	const bool	per_fact = (cd->flags & SIFT_PCUBE_PER_FACT) != 0;
	RowFactAcc *rfa = NULL;
	int			rfa_cap = 0;

	for (int r = 0; r < nrows && !*full; r++)
	{
		const int	first = len != NULL ? (int) (len->eoff[r] - len->eoff[0]) : r;
		const int	end = len != NULL ? (int) (len->eoff[r + 1] - len->eoff[0]) : r + 1;
		int			nrfa = 0;

		for (int e = first - row_dim; e < end && !*full; e++)
		{
			int64		key[SIFT_PREAGG_MAX_DIMS] = {0};
			uint8		nullmask = 0;
			Grp		   *g;

			for (int d = 0; d < cd->ndims; d++)
			{
				const SiftColIn *c = &x->cols[cd->dim_leaf[d]];

				if ((c->group1 != 0 && e < first) || !col_value(c, cd->dim_kind[d], c->group1 == 0 ? r : e, &key[d]))
					nullmask |= (uint8) (1 << d);
			}
			g = group_of(x, nullmask, key, full);
			if (g != NULL && e < first)
				g->rows++;
			else if (g != NULL)
				fold_row(x, r, e, g, per_fact ? row_fact_for(&rfa, &nrfa, &rfa_cap, g, r + 1) : NULL, full);
		}
		if (per_fact && !*full && nrfa > 0)
			flush_row_facts(cd, rfa, nrfa);
	}
}

/* The cells of the granule in this cube, appended to cells and dist; false when it has more groups than the cube holds or a column it reads is not exact */
static bool
cube_granule(const SiftPreaggCubeDesc *cd, const SiftColIn *cols, int ncols, int nrows, const SiftDictEnc *const *dicts, SiftPartBuf *cells, SiftPartBuf *dist, uint32 *ncells, uint8 *cflags)
{
	const SiftColIn *len = (cd->flags & SIFT_PCUBE_ELEMENTS) ? elem_lengths(cd, cols) : NULL;
	const int	nvals = len != NULL ? (int) (len->eoff[nrows] - len->eoff[0]) : nrows;
	const bool	row_dim = len != NULL && (cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && cols[cd->dim_leaf[0]].group1 == 0;
	GranCtx		x = {.cd = cd,.cols = cols,.dicts = dicts};
	const uint32 size = pg_nextpower2_32(Max(cd->max_groups_per_gran, 4) * 2);
	bool		full = false;

	if (!cube_exact(cd, cols, ncols, nrows, nvals))
		return false;
	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
	{
		const SiftDictEnc *ed;

		if (!(cd->flags & SIFT_PCUBE_PER_FACT) || dicts == NULL || (ed = dicts[cd->enum_leaf]) == NULL ||
			cols[cd->enum_leaf].kind != SIFT_CELL_STR || cols[cd->enum_leaf].dcode == NULL)
			return false;
		x.enum_dict_n = Min(ed->n, (uint32) SIFT_PAG_ENUM_SLOTS);
		for (uint32 k = 0; k < x.enum_dict_n; k++)
			x.enum_hash[k] = sift_pag_enum_hash(ed->p[k], ed->len[k]);
	}
	x.grp = palloc(Min(cd->max_groups_per_gran, (uint32) (nvals + (row_dim ? nrows : 0))) * sizeof(Grp) + sizeof(Grp));
	x.slot = palloc(size * sizeof(int));
	memset(x.slot, 0xFF, size * sizeof(int));
	x.mask = size - 1;
	if (nvals == 0 && !row_dim)
	{
		uint8		snull = 0;

		for (int d = 0; d < cd->ndims; d++)
			if (cols[cd->dim_leaf[d]].group1 != 0)
				snull |= (uint8) (1U << d);
		(void) group_of(&x, snull ? snull : (cd->ndims > 0 ? 1 : 0), (int64[SIFT_PREAGG_MAX_DIMS]) {0}, &full);
	}
	fold_rows(&x, len, nrows, &full);
	if (full)
		return false;
	qsort(x.grp, x.ngrp, sizeof(Grp), grp_cmp);
	for (int i = 0; i < x.ngrp; i++)
	{
		put_group(cells, dist, &x, &x.grp[i]);
		*cflags |= x.grp[i].nullmask != 0 ? SIFT_PCUBE_NULL_GROUPS : 0;
	}
	*ncells = x.ngrp;
	return true;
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
sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes)
{
	const uint64 off_max = (uint64) sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	const uint64 dir_bytes = MAXALIGN(((uint64) b->ng + 1) * sizeof(uint32));
	uint64		used_all = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * (sizeof(SiftPreaggCubeDesc) + dir_bytes) + b->dist.len;
	bool		all = true;
	MemoryContext old = MemoryContextSwitchTo(b->gcx);

	sift_preagg_budget_add_granule(b->budget, granule_bytes, nrows, b->plan.ncols);
	for (int k = 0; k < b->plan.ncubes; k++)
		used_all += b->cells[k].len;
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
			cube_granule(&b->plan.cube[k], cols, b->plan.ncols, nrows, dicts, &cells, &dist, &ncells, &cflags) &&
			(uint64) b->ncells[k] + ncells <= PG_UINT32_MAX &&
			b->dist.len + dist.len <= off_max &&
			used_all + cells.len + dist.len <= SIFT_PAG_AGG_CAP &&
			(exempt ? sift_preagg_v2_exempt_fits(b->budget, cells.len + dist.len)
					: sift_preagg_v2_fits(b->budget, elements, cells.len + dist.len));
		if (ok)
		{
			uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) b->plan.ncubes * sizeof(SiftPreaggCubeDesc);

			for (int j = 0; j < b->plan.ncubes - 1; j++)
				dir_off += dir_bytes + (j == k ? cells.len : b->cells[j].len);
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

				for (uint32 slot = 0; slot < nd; slot++)
					((SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) slot))->off += (uint32) b->dist.len;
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

static void
pad8(SiftPartBuf *s)
{
	sift_part_buf_pad8(s);
}

void *
sift_preagg_v2_assemble(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, uint32 flags, uint32 *const *first, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 *len)
{
	SiftPartBuf out = {0};
	SiftPreaggSecHdr hdr = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_VERSION,.ncubes = (uint16) ncubes,.ngranules = ng,.flags = flags};
	SiftPreaggCubeDesc cd[SIFT_PREAGG_MAX_CUBES];
	uint64		at = sizeof(hdr) + (uint64) ncubes * sizeof(SiftPreaggCubeDesc);

	hdr.cubes_off = sizeof(hdr);
	for (int k = 0; k < ncubes; k++)
	{
		cd[k] = cube[k];
		SIFT_INVARIANT(at <= PG_UINT32_MAX, "preagg granule directory offset fits 32 bits");
		cd[k].gran_dir_off = (uint32) at;
		at += MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
		cd[k].cells_off = at;
		at += cells[k].len;
	}
	SIFT_INVARIANT(dist->len <= PG_UINT32_MAX, "preagg distinct stream fits 32 bits");
	hdr.dist_off = dist->len > 0 ? at : 0;
	sift_part_buf_reserve(&out, at + dist->len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	sift_part_buf_append(&out, cd, (uint64) ncubes * sizeof(SiftPreaggCubeDesc));
	for (int k = 0; k < ncubes; k++)
	{
		sift_part_buf_append(&out, first[k], ((uint64) ng + 1) * sizeof(uint32));
		pad8(&out);
		sift_part_buf_append(&out, cells[k].data, cells[k].len);
	}
	sift_part_buf_append(&out, dist->data, dist->len);
	*len = out.len;
	return out.data;
}

void *
sift_preagg_v2_finish(SiftPreaggBuild *b, uint64 *len)
{
	return sift_preagg_v2_finish_ng(b, b->ng, len);
}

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
	sec = sift_preagg_v2_assemble(b->plan.ncubes, cube, ng, b->flags, b->first, b->cells, &b->dist, len);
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
