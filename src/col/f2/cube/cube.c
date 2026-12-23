/*
 * col/f2/cube/cube.c - the cube of a scope summary: exact aggregates of a set of rows that merge and subtract. The bytes are in cubewire.c.
 *
 * A cube holds the row count, the time bounds, for each measure the exact aggregates of its non-NULL values (count, minimum, maximum, sum and
 * sum of squares as 128-bit integers, or the float8 sum) and for each dim the histogram group key -> (count, per-measure non-NULL count and sum,
 * and the minimum and maximum when the shape says so). A rollup is the same histogram over the combinations of the values of several dims, a
 * distinct set the ids of the rows of one declared leaf: COUNT(DISTINCT) of any month the cube is of.
 * Two cubes of disjoint row sets merge into the cube of the union and a cube of a subset subtracts from the cube of the set: what a delete or a
 * pair edit does to a summary without a scan. The minimum, maximum and time bounds, the distinct sets and a float8 sum that cancels do not
 * subtract exactly; sift_scube_sub says which of them may be off.
 */
/* check-memory: allow-allocs the arrays follow the groups of one dim (at most SIFT_SCOPE_DIM_GROUPS), the ids of a set and the months of one key, not the rows of a table */
#include "core/host.h"

#include <math.h>

#include "core/cmp.h"
#include "col/f2/cube/int.h"

#define SIFT_AGG_USECS_PER_DAY	INT64CONST(86400000000)
#define DAYS_1970_TO_2000	10957

static inline int64 floor_div(int64 a, int64 b) { int64 q = a / b; return (a % b != 0 && ((a < 0) != (b < 0))) ? q - 1 : q; }

/* Hinnant's civil-from-days: the proleptic Gregorian date of a day count since 1970-01-01 */
static void
civil_from_days(int64 z, int64 *y, int *m)
{
	int64		era, yoe, doy, mp, doe;

	z += 719468;
	era = floor_div(z, 146097);
	doe = z - era * 146097;
	yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
	doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	mp = (5 * doy + 2) / 153;
	*m = (int) (mp < 10 ? mp + 3 : mp - 9);
	*y = yoe + era * 400 + (*m <= 2);
}

static int64
days_from_civil(int64 y, int m)
{
	int64		era, yoe, doy, doe;

	y -= m <= 2;
	era = floor_div(y, 400);
	yoe = y - era * 400;
	doy = (153 * (m > 2 ? m - 3 : m + 9) + 2) / 5;
	doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
	return era * 146097 + doe - 719468;
}

int32
sift_scope_month_of(int64 ts)
{
	int64		y;
	int			m;

	civil_from_days(floor_div(ts, SIFT_AGG_USECS_PER_DAY) + DAYS_1970_TO_2000, &y, &m);
	return (int32) ((y - 2000) * 12 + (m - 1));
}

int64
sift_scope_month_first(int32 month_id)
{
	int64		y = 2000 + floor_div(month_id, 12);
	int			m = (int) (month_id - floor_div(month_id, 12) * 12) + 1;

	if (month_id <= sift_scope_month_of(PG_INT64_MIN) || month_id > sift_scope_month_of(PG_INT64_MAX))
		return month_id < 0 ? PG_INT64_MIN : PG_INT64_MAX;
	return (days_from_civil(y, m) - DAYS_1970_TO_2000) * SIFT_AGG_USECS_PER_DAY;
}

/*
 * A month cell holds the rows of one UTC calendar month. Its months are the local months of the session only when the stored value is not an instant
 * (timestamp, date: no zone converts it) or when the session TimeZone is fixed UTC; under any other zone (an offset, DST, a zone with history) the rows
 * in the hours around a month boundary sit in the neighbouring local month, and a cell answers a local month wrong.
 */
bool
sift_scope_monthmap_tz_safe(bool zoned, bool tz_is_utc)
{
	return !zoned || tz_is_utc;
}

/* The cells that lie inside the instants [lo, hi) whatever the zone: months first..last (false: none). The rows of [lo, month_first(first)) and
 * [month_end(last), hi) are the ones a scan reads; the top month is never inside, its end is the clamp and not an instant. */
bool
sift_scope_months_inside(int64 lo, int64 hi, int32 *first, int32 *last)
{
	int32		f = sift_scope_month_of(lo);

	if (sift_scope_month_first(f) < lo)
		f++;
	*first = f;
	*last = sift_scope_month_of(hi) - 1;
	return f <= *last;
}

static inline bool
is_float(const SiftScopeCubeAcc *a, uint32 m)
{
	return sift_mm_test(a->shape.float_meas, m);
}

static inline double
bits_double(int64 v)
{
	double		d;

	memcpy(&d, &v, sizeof(d));
	return d;
}

int
sift_scube_measure_cmp(const SiftScopeCubeAcc *a, uint32 m, int64 x, int64 y)
{
	return is_float(a, m) ? sift_f8_cmp(bits_double(x), bits_double(y)) : SIFT_CMP3(x, y);
}


bool
sift_scope_shape_equal(const SiftScopeShape *a, const SiftScopeShape *b)
{
	if (a->nmeas != b->nmeas || a->ndims != b->ndims || !sift_mm_eq(a->float_meas, b->float_meas) || a->nrollups != b->nrollups ||
		a->ndsets != b->ndsets || a->minmax != b->minmax || a->dim_bins != b->dim_bins ||
		(a->dim_bins && !sift_mm_eq(a->bin_meas, b->bin_meas)))
		return false;
	for (uint32 r = 0; r < a->nrollups; r++)
		if (a->rollup[r].nd != b->rollup[r].nd || memcmp(a->rollup[r].dim, b->rollup[r].dim, a->rollup[r].nd) != 0)
			return false;
	return true;
}

/* Equal but for the measures one of them was written before: the narrower holds the first measures of the wider, of the same kinds */
bool
sift_scope_shape_compatible(const SiftScopeShape *a, const SiftScopeShape *b)
{
	const uint32 n = Min(a->nmeas, b->nmeas);
	const SiftMeasMask mask = sift_mm_low_bits(n);
	SiftScopeShape x = *a, y = *b;

	x.nmeas = y.nmeas = n;
	x.float_meas = sift_mm_and(x.float_meas, mask);
	y.float_meas = sift_mm_and(y.float_meas, mask);
	x.bin_meas = sift_mm_and(x.bin_meas, mask);
	y.bin_meas = sift_mm_and(y.bin_meas, mask);
	return sift_scope_shape_equal(&x, &y);
}

/* The dims then the rollups, one numbering: what the loops over every histogram of a cube walk */
static inline uint32
ndim_all(const SiftScopeCubeAcc *a)
{
	return a->shape.ndims + a->shape.nrollups;
}

static inline SiftScopeDim *
dim_at(const SiftScopeCubeAcc *a, uint32 i)
{
	return (SiftScopeDim *) (i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims]);
}

void
sift_scube_sort(const SiftScopeCubeAcc *a)
{
	for (uint32 i = 0; i < ndim_all(a); i++)
		sift_sdim_sort(&a->shape, dim_at(a, i));
}

/* The dim of the cube that gives component j of the key of histogram i */
static inline uint32
comp_dim(const SiftScopeCubeAcc *a, uint32 i, uint32 j)
{
	return i < a->shape.ndims ? i : a->shape.rollup[i - a->shape.ndims].dim[j];
}

uint32
sift_dim_limit(const SiftScopeDim *d)
{
	return d->nk == 1 ? SIFT_SCOPE_DIM_GROUPS : SIFT_SCOPE_ROLLUP_TUPLES;
}

void
sift_dim_size(SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 ngroups)
{
	d->groups = palloc0((Size) ngroups * sift_rec_size(&a->shape, d->nk));
	d->cap = ngroups;
	d->ngroups = ngroups;
}

void
sift_scube_init_group(SiftScopeCubeAcc *a, SiftScopeShape shape)
{
	SIFT_INVARIANT(shape.nmeas <= SIFT_SCOPE_MEAS_CAP && shape.ndims <= SIFT_SCOPE_DIMS_CAP && shape.nrollups <= SIFT_SCOPE_ROLLUPS_CAP &&
				   shape.ndsets <= SIFT_SCOPE_DSETS_CAP, "scope cube shape out of range");
	memset(a, 0, sizeof(*a));
	a->shape = shape;
	a->null_leaves = sift_mm_low_bits(shape.nmeas);
	for (uint32 d = 0; d < shape.ndims; d++)
		a->dim[d].nk = 1;
	for (uint32 r = 0; r < shape.nrollups; r++)
	{
		SIFT_INVARIANT(shape.rollup[r].nd >= 1 && shape.rollup[r].nd <= SIFT_SCOPE_RDIMS_CAP, "scope cube: a rollup of %u dims", shape.rollup[r].nd);
		for (uint32 j = 0; j < shape.rollup[r].nd; j++)
			SIFT_INVARIANT(shape.rollup[r].dim[j] < shape.ndims, "scope cube: a rollup of a dim that is not there");
		a->rollup[r].nk = shape.rollup[r].nd;
	}
}

void
sift_scube_view(SiftScopeCubeAcc *a, SiftScopeShape shape, SiftScopeLeafAgg *leaf)
{
	sift_scube_init_group(a, shape);
	a->null_leaves = SIFT_MM_ZERO;
	if (shape.nmeas > 0)
		memset(leaf, 0, sizeof(*leaf) * shape.nmeas);
	a->leaf = leaf;
	for (uint32 m = 0; m < shape.nmeas; m++)
		a->leaf[m].zflags = sift_scube_leaf_flags(&shape, m);
}

/* A measure first seen after some rows starts with all those rows NULL. */
static void
grow_leaves(SiftScopeCubeAcc *a, SiftMeasMask need)
{
	SiftMeasMask add = sift_mm_and(a->null_leaves, need);
	uint32		n = a->shape.nmeas - sift_mm_popcount(a->null_leaves);
	uint32		to = n + sift_mm_popcount(add);
	Size		bytes = sizeof(*a->leaf) * to;

	if (!sift_mm_any(add))
		return;
	a->leaf = a->leaf == NULL ? palloc(bytes) : repalloc(a->leaf, bytes);
	for (int m = a->shape.nmeas - 1; m >= 0 && to > n; m--)
	{
		if (sift_mm_test(add, (uint32) m))
			a->leaf[--to] = (SiftScopeLeafAgg) {.zflags = sift_scube_leaf_flags(&a->shape, (uint32) m), .nnull = a->row_count};
		else if (!sift_mm_test(a->null_leaves, (uint32) m))
			a->leaf[--to] = a->leaf[--n];
	}
	a->null_leaves = sift_mm_andnot(a->null_leaves, add);
}

static void
row_leaves(SiftScopeCubeAcc *a, const SiftScopeRows *r, uint32 row)
{
	SiftMeasMask need = SIFT_MM_ZERO;

	for (uint32 m = 0; m < a->shape.nmeas; m++)
		if (r->meas[m] == NULL || r->meas_null[m] == NULL || r->meas_null[m][row] != 1)
			sift_mm_set(&need, m);
	grow_leaves(a, need);
}

void
sift_scube_fold_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src)
{
	if (!sift_mm_any(src->null_leaves) && !sift_mm_any(dst->null_leaves))
	{
		sift_scube_leaves_merge(&dst->shape, dst->leaf, dst->row_count, src->leaf, src->row_count);
		return;
	}
	if (sift_mm_any(dst->null_leaves))
	{
		SiftMeasMask need = SIFT_MM_ZERO;

		for (uint32 m = 0; m < dst->shape.nmeas; m++)
		{
			SiftScopeLeafAgg empty;
			const SiftScopeLeafAgg *o = sift_scube_leaf_at(src, m, &empty);

			if (o->nnull != src->row_count || o->zflags != sift_scube_leaf_flags(&dst->shape, m))
				sift_mm_set(&need, m);
		}
		grow_leaves(dst, need);
	}
	for (uint32 m = 0, i = 0; m < dst->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;

		if (!sift_mm_test(dst->null_leaves, m))
			sift_scube_leaf_merge(&dst->shape, m, &dst->leaf[i++], dst->row_count, sift_scube_leaf_at(src, m, &empty), src->row_count);
	}
}

void sift_scube_init(SiftScopeCubeAcc *a, SiftScopeShape shape) { sift_scube_view(a, shape, palloc(sizeof(SiftScopeLeafAgg) * shape.nmeas)); }

const SiftScopeCubeAcc *
sift_scube_none(void)
{
	static SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];
	static const SiftScopeCubeAcc none = {.shape = {.nmeas = SIFT_SCOPE_MEAS_CAP}, .leaf = leaf};

	return &none;
}

void
sift_scube_clear(SiftScopeCubeAcc *a)
{
	SiftScopeDim keep[SIFT_SCOPE_DIMS_CAP + SIFT_SCOPE_ROLLUPS_CAP];
	SiftScopeDSet *sets[SIFT_SCOPE_DSETS_CAP];

	for (uint32 i = 0; i < ndim_all(a); i++)
	{
		keep[i] = *dim_at(a, i);
		keep[i].ngroups = 0;
		keep[i].overflow = keep[i].unsorted = false;
		if (keep[i].ht != NULL)
			pfree(keep[i].ht);
		keep[i].ht = NULL;
		keep[i].ht_cap = 0;
	}
	memcpy(sets, a->dset, sizeof(sets));
	if (sift_mm_any(a->null_leaves) || a->leaf == NULL)
	{
		if (a->leaf != NULL)
			pfree(a->leaf);
		sift_scube_init_group(a, a->shape);
	}
	else
		sift_scube_view(a, a->shape, a->leaf);
	for (uint32 i = 0; i < ndim_all(a); i++)
		*dim_at(a, i) = keep[i];
	for (uint32 s = 0; s < a->shape.ndsets; s++)
		if ((a->dset[s] = sets[s]) != NULL)
		{
			a->dset[s]->n = a->dset[s]->sorted = 0;
			a->dset[s]->overflow = false;
		}
}

/* Releases the tables of the cube: its dims, rollups and distinct sets; the leaves stay */
void
sift_scube_free_tables(SiftScopeCubeAcc *a)
{
	for (uint32 i = 0; i < ndim_all(a); i++)
		sift_sdim_release(dim_at(a, i));
	for (uint32 s = 0; s < SIFT_SCOPE_DSETS_CAP; s++)
		if (a->dset[s] != NULL)
		{
			if (a->dset[s]->ids != NULL)
				pfree(a->dset[s]->ids);
			pfree(a->dset[s]);
		}
	memset(a->dim, 0, sizeof(a->dim));
	memset(a->rollup, 0, sizeof(a->rollup));
	memset(a->dset, 0, sizeof(a->dset));
}

void
sift_scube_free(SiftScopeCubeAcc *a)
{
	sift_scube_free_tables(a);
	if (a->leaf != NULL)
		pfree(a->leaf);
	a->leaf = NULL;
}

static inline void
dset_fold(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, uint32 d)
{
	if (src->dset[d] == NULL)
		return;
	if (src->dset[d]->overflow)
		sift_scube_dset_append(dst, d, NULL, 1);
	else
	{
		uint32		n;
		const int64 *ids = sift_scube_dset_ids(src, d, &n);

		sift_scube_dset_append(dst, d, ids, n);
	}
}

void
sift_scube_copy(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src)
{
	sift_scube_sort(src);
	*dst = *src;
	dst->leaf = palloc(sizeof(SiftScopeLeafAgg) * src->shape.nmeas);
	dst->null_leaves = SIFT_MM_ZERO;
	for (uint32 m = 0; m < src->shape.nmeas; m++)
	{
		SiftScopeLeafAgg empty;

		dst->leaf[m] = *sift_scube_leaf_at(src, m, &empty);
	}
	for (uint32 i = 0; i < ndim_all(src); i++)
	{
		const SiftScopeDim *sd = dim_at(src, i);
		SiftScopeDim *dd = dim_at(dst, i);
		Size		n = (Size) sd->ngroups * sift_rec_size(&src->shape, sd->nk);

		dd->groups = NULL;
		dd->ht = NULL;
		dd->ht_cap = dd->cap = 0;
		if (n > 0)
		{
			dd->groups = palloc(n);
			dd->cap = sd->ngroups;
			memcpy(dd->groups, sd->groups, n);
		}
	}
	for (uint32 s = 0; s < SIFT_SCOPE_DSETS_CAP; s++)
	{
		dst->dset[s] = NULL;
		dset_fold(dst, src, s);
	}
}

Size
sift_scube_bytes(const SiftScopeCubeAcc *a)
{
	Size		n = sizeof(*a) + sizeof(SiftScopeLeafAgg) * (a->shape.nmeas - sift_mm_popcount(a->null_leaves));

	for (uint32 i = 0; i < ndim_all(a); i++)
		n += (Size) dim_at(a, i)->cap * sift_rec_size(&a->shape, dim_at(a, i)->nk) + (Size) dim_at(a, i)->ht_cap * sizeof(uint16);
	for (uint32 s = 0; s < SIFT_SCOPE_DSETS_CAP; s++)
		if (a->dset[s] != NULL)
			n += sizeof(SiftScopeDSet) + (Size) a->dset[s]->cap * sizeof(int64);
	return n;
}

void
sift_scube_dset_append(SiftScopeCubeAcc *a, uint32 d, const int64 *ids, uint32 n)
{
	SiftScopeDSet *s = a->dset[d];

	if (n == 0)
		return;
	if (s == NULL)
		s = a->dset[d] = palloc0(sizeof(*s));
	if (s->overflow || ids == NULL)
		return (void) (ids == NULL ? sift_dset_mark_overflow(s) : (void) 0);
	while (n > 0 && !s->overflow)
	{
		uint32		take;

		if (s->n == SIFT_SCOPE_DSET_CAP)
		{
			sift_dset_norm(s);
			if (s->overflow)
				return;
			if (s->n == SIFT_SCOPE_DSET_CAP)
			{
				if (!sift_dset_full_has(s, ids, n))
					sift_dset_mark_overflow(s);
				return;
			}
		}
		take = Min(n, SIFT_SCOPE_DSET_CAP - s->n);
		if (s->n + take > s->cap)
		{
			s->cap = Min(Max(Max(s->cap * 2, 16), s->n + take), SIFT_SCOPE_DSET_CAP);
			s->ids = s->ids == NULL ? palloc(sizeof(int64) * s->cap) : repalloc(s->ids, sizeof(int64) * s->cap);
		}
		memcpy(s->ids + s->n, ids, sizeof(int64) * take);
		s->n += take;
		ids += take;
		n -= take;
		if (s->n - s->sorted > Max(64, s->sorted) || s->n >= SIFT_SCOPE_DSET_CAP)
			sift_dset_norm(s);
	}
}

const int64 *
sift_scube_dset_ids(const SiftScopeCubeAcc *a, uint32 d, uint32 *n)
{
	SiftScopeDSet *s = a->dset[d];

	if (s == NULL)
	{
		*n = 0;
		return NULL;
	}
	sift_dset_norm(s);
	*n = s->n;
	return s->ids;
}

uint32 sift_scube_distinct(const SiftScopeCubeAcc *a, uint32 d) { uint32 n; (void) sift_scube_dset_ids(a, d, &n); return n; }

/* One row into a group record of histogram d */
static void
group_note(const SiftScopeCubeAcc *a, char *rec, uint32 nk, const SiftScopeRows *r, uint32 row, const bool *valid, const double (*bin_cut)[2])
{
	sift_scube_shape_dim_note(&a->shape, rec, nk, r, row, valid, bin_cut);
}

/* A shape is plain data, copied with its cubes into caches and shared memory */
StaticAssertDecl(_Alignof(SiftScopeShape) == sizeof(uint64) &&
				 sizeof(SiftScopeShape) == TYPEALIGN(sizeof(uint64), offsetof(SiftScopeShape, rollup) + sizeof(SiftScopeRollupDef) * SIFT_SCOPE_ROLLUPS_CAP),
				 "SiftScopeShape holds no pointer");

/* Row row of r, its measures of a->shape.bin_meas binned around bin_cut[m] (NULL: none of their bins is known) */
void
sift_scube_add_row(SiftScopeCubeAcc *a, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map, const double (*bin_cut)[2])
{
	SiftScopeShape s = a->shape;
	bool		valid[SIFT_SCOPE_MEAS_CAP];

	if (sift_mm_any(a->null_leaves))
		row_leaves(a, r, row);
	for (uint32 m = 0, i = 0; m < s.nmeas; m++)
	{
		SiftScopeLeafAgg *l;

		if (sift_mm_test(a->null_leaves, m))
		{
			valid[m] = false;
			continue;
		}
		l = &a->leaf[i++];

		if (r->meas[m] == NULL || (r->meas_null[m] != NULL && r->meas_null[m][row] == SIFT_MEAS_ASIDE))
		{
			valid[m] = false;
			l->zflags |= SIFT_SLA_SKIP;
			continue;
		}
		valid[m] = r->meas_null[m] == NULL || !r->meas_null[m][row];
		if (!valid[m])
		{
			l->nnull++;
			continue;
		}
		sift_scube_leaf_add_val(&a->shape, bin_cut, l, m, a->row_count == l->nnull, r->meas[m][row]);
	}
	if (r->time != NULL && (r->time_null == NULL || !r->time_null[row]))
		sift_time_add_one(&a->has_time, &a->time_min, &a->time_max, &a->time_nn, &a->time_min_cnt, &a->time_max_cnt, r->time[row]);
	for (uint32 i = 0; i < ndim_all(a); i++)
	{
		SiftScopeDim *d = dim_at(a, i);
		int64		key[SIFT_SCOPE_RDIMS_CAP];
		char	   *rec;
		uint32		j;

		for (j = 0; j < d->nk && r->dim[comp_dim(a, i, j)] != NULL; j++)
			key[j] = sift_scube_dim_key(map, comp_dim(a, i, j), r->dim[comp_dim(a, i, j)][row]);
		if (j == d->nk && (rec = sift_sdim_group_for(&a->shape, d, key)) != NULL)
			group_note(a, rec, d->nk, r, row, valid, bin_cut);
	}
	sift_dset_filter_cube_row(a, r, row);
	a->row_count++;
}

void
sift_scube_add_rows(SiftScopeCubeAcc *a, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2])
{
	for (uint32 i = 0; i < nsel; i++)
		sift_scube_add_row(a, r, sel == NULL ? i : sel[i], map, bin_cut);
}

static bool
dim_remapped(const SiftScopeCubeAcc *a, uint32 i, const SiftScopeDictMap *map)
{
	for (uint32 j = 0; map != NULL && j < dim_at(a, i)->nk; j++)
		if (map->map[comp_dim(a, i, j)] != NULL)
			return true;
	return false;
}

static const SiftScopeCubeAcc *
scube_own_copy(const SiftScopeCubeAcc *src, SiftScopeCubeAcc *tmp, bool *copied)
{
	if (!*copied)
		sift_scube_copy(tmp, src);
	*copied = true;
	return tmp;
}

/* Brings src to the shape of dst: the narrower of the two gains the measures it was written without, and dim bins only one side keeps are dropped */
static const SiftScopeCubeAcc *
scube_align(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftScopeCubeAcc *tmp, bool *copied)
{
	*copied = false;
	if (dst->shape.nmeas < src->shape.nmeas)
		sift_scube_widen(dst, &src->shape);
	else if (src->shape.nmeas < dst->shape.nmeas)
	{
		src = scube_own_copy(src, tmp, copied);
		sift_scube_widen(tmp, &dst->shape);
	}
	if (dst->shape.dim_bins && (!src->shape.dim_bins || !sift_mm_eq(dst->shape.bin_meas, src->shape.bin_meas)))
		sift_scube_drop_dim_bins(dst);
	if (!dst->shape.dim_bins && src->shape.dim_bins)
	{
		src = scube_own_copy(src, tmp, copied);
		sift_scube_drop_dim_bins(tmp);
	}
	return src;
}

void
sift_scube_group_merge(const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk)
{
	SiftScopeGroupM *dm = sift_rec_m(drec, nk);
	const SiftScopeGroupM *sm = sift_rec_m((char *) srec, nk);
	SiftScopeGroupExt *de = a->shape.minmax ? sift_rec_ext(&a->shape, drec, nk) : NULL;
	const SiftScopeGroupExt *se = a->shape.minmax ? sift_rec_ext(&a->shape, (char *) srec, nk) : NULL;
	SiftScopeGroupBins *db = (a->shape.dim_bins && sift_mm_any(a->shape.bin_meas)) ? sift_rec_bins(&a->shape, drec, nk) : NULL;
	const SiftScopeGroupBins *sb = (a->shape.dim_bins && sift_mm_any(a->shape.bin_meas)) ? sift_rec_bins(&a->shape, (char *) srec, nk) : NULL;

	*sift_rec_cnt(drec, nk) += *sift_rec_cnt((char *) srec, nk);
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		if (de != NULL && sm[m].nn > 0)
			sift_ext_merge2(&a->shape, m, dm[m].nn > 0, true, &de[m].min, &de[m].max, &de[m].min_cnt, &de[m].max_cnt,
							&de[m].min2_pack, &de[m].max2_pack,
							se[m].min, se[m].max, se[m].min_cnt, se[m].max_cnt,
							se[m].min2_pack, se[m].max2_pack);
		dm[m].nn += sm[m].nn;
		if (is_float(a, m))
			dm[m].sum_f += sm[m].sum_f;
		else
			dm[m].sum += sm[m].sum;
		if (db != NULL && sift_mm_test(a->shape.bin_meas, m))
		{
			const uint32 bi = sift_shape_bin_ord(&a->shape, (int) m);

			for (int b = 0; b < 5; b++)
				db[bi].bin_n[b] += sb[bi].bin_n[b];
		}
	}
}

void
sift_scube_merge(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
{
	SiftScopeCubeAcc tmp;
	bool		copied;
	SiftScopeShape s;

	src = scube_align(dst, src, &tmp, &copied);
	s = dst->shape;
	SIFT_INVARIANT(sift_scope_shape_equal(&s, &src->shape), "scope cube merge: shapes differ");
	sift_scube_fold_leaves(dst, src);
	if (src->has_time)
		sift_time_merge(&dst->has_time, &dst->time_min, &dst->time_max, &dst->time_nn, &dst->time_min_cnt, &dst->time_max_cnt,
						true, src->time_min, src->time_max, src->time_nn, src->time_min_cnt, src->time_max_cnt);
	dst->row_count += src->row_count;
	for (uint32 i = 0; i < ndim_all(dst); i++)
	{
		SiftScopeDim *dd = dim_at(dst, i);
		const SiftScopeDim *sd = dim_at(src, i);

		if (sd->overflow)
		{
			sift_sdim_overflow(dd);
			continue;
		}
		if (!dim_remapped(dst, i, map))
		{
			if (!dd->overflow)
				sift_sdim_merge(dst, dd, (SiftScopeDim *) sd, sift_scube_group_merge);
			continue;
		}
		for (uint32 g = 0; g < sd->ngroups; g++)
		{
			char	   *srec = sift_dim_rec(&src->shape, sd, g),
					   *drec;
			int64		key[SIFT_SCOPE_RDIMS_CAP];

			for (uint32 j = 0; j < sd->nk; j++)
				key[j] = sift_scube_dim_key(map, comp_dim(dst, i, j), sift_rec_key(srec)[j]);
			if ((drec = sift_sdim_group_for(&dst->shape, dd, key)) == NULL)
				break;
			sift_scube_group_merge(dst, drec, srec, sd->nk);
		}
	}
	for (uint32 d = 0; d < s.ndsets; d++)
		dset_fold(dst, src, d);
	dst->partial |= src->partial;
	if (copied)
		sift_scube_free(&tmp);
}

static bool
float_cancelled(double gross, double net)
{
	return isnan(net) || isinf(net) || fabs(net) < fabs(gross) / 64.0;
}

static void
group_sub(const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk,
		  SiftMeasMask *ext_loss, SiftMeasMask *flt_loss)
{
	SiftScopeGroupM *dm = sift_rec_m(drec, nk);
	const SiftScopeGroupM *sm = sift_rec_m((char *) srec, nk);
	SiftScopeGroupExt *de = a->shape.minmax ? sift_rec_ext(&a->shape, drec, nk) : NULL;
	const SiftScopeGroupExt *se = a->shape.minmax ? sift_rec_ext(&a->shape, (char *) srec, nk) : NULL;
	SiftScopeGroupBins *db = (a->shape.dim_bins && sift_mm_any(a->shape.bin_meas)) ? sift_rec_bins(&a->shape, drec, nk) : NULL;
	const SiftScopeGroupBins *sb = (a->shape.dim_bins && sift_mm_any(a->shape.bin_meas)) ? sift_rec_bins(&a->shape, (char *) srec, nk) : NULL;

	*sift_rec_cnt(drec, nk) -= *sift_rec_cnt((char *) srec, nk);
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		dm[m].nn -= sm[m].nn;
		if (de != NULL && sift_ext_sub2(&a->shape, m, sm[m].nn > 0, dm[m].nn,
										&de[m].min, &de[m].max, &de[m].min_cnt, &de[m].max_cnt,
										&de[m].min2_pack, &de[m].max2_pack,
										se[m].min, se[m].max, se[m].min_cnt, se[m].max_cnt,
										se[m].min2_pack, se[m].max2_pack))
			sift_mm_set(ext_loss, m);
		if (is_float(a, m))
		{
			double		gross = dm[m].sum_f;

			dm[m].sum_f -= sm[m].sum_f;
			if (dm[m].nn == 0)
				dm[m].sum_f = 0.0;
			else if (sm[m].nn > 0 && *sift_rec_cnt(drec, nk) > 0 && float_cancelled(gross, dm[m].sum_f))
				sift_mm_set(flt_loss, m);
		}
		else
			dm[m].sum -= sm[m].sum;
		if (db != NULL && sift_mm_test(a->shape.bin_meas, m))
		{
			const uint32 bi = sift_shape_bin_ord(&a->shape, (int) m);

			for (int b = 0; b < 5; b++)
			{
				SIFT_INVARIANT(db[bi].bin_n[b] >= sb[bi].bin_n[b], "scope dim bin subtract underflow");
				db[bi].bin_n[b] -= sb[bi].bin_n[b];
			}
		}
	}
}

uint32
sift_scube_sub_tracked(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftScopeNeedMask need, SiftScopeSubLoss *loss)
{
	SiftScopeCubeAcc tmp;
	bool		copied;
	SiftScopeShape s;
	uint32		mask = 0;
	const SiftMeasMask meas_mask = sift_mm_or(need.meas_mask, need.map_mask);
	const uint16 groups = sift_need_group_mask(need, dst->shape.ndims, dst->shape.nrollups);

	src = scube_align(dst, src, &tmp, &copied);
	s = dst->shape;
	SIFT_INVARIANT(dst->row_count >= src->row_count, "scope cube subtract: more rows out than in");
	SIFT_INVARIANT(sift_scope_shape_equal(&s, &src->shape), "scope cube subtract: shapes differ");
	for (uint32 m = 0; m < s.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &dst->leaf[m];
		const SiftScopeLeafAgg *o = &src->leaf[m];
		double		gross = l->sum_f;
		bool		has;

		if (!sift_mm_test(meas_mask, m))
			continue;
		if (o->zflags & SIFT_SLA_SKIP)
		{
			l->zflags |= SIFT_SLA_SKIP;
			continue;
		}
		has = src->row_count > o->nnull;

		l->nnull -= o->nnull;
		l->sum -= o->sum;
		l->sum_f -= o->sum_f;
		l->sumsq -= o->sumsq;
		l->zflags |= o->zflags & SIFT_SLA_SUMSQ_OVF;
		if (sift_ext_sub2(&s, m, has, (dst->row_count - src->row_count) - l->nnull,
						  &l->min, &l->max, &l->min_cnt, &l->max_cnt,
						  &l->min2_pack, &l->max2_pack,
						  o->min, o->max, o->min_cnt, o->max_cnt,
						  o->min2_pack, o->max2_pack))
		{
			sift_mm_set(&loss->leaves, m);
			mask |= SIFT_SUB_BOUNDS;
		}
		if (dst->row_count - src->row_count == l->nnull)
			l->sum_f = 0.0;
		else if (has && is_float(dst, m) && float_cancelled(gross, l->sum_f))
		{
			sift_mm_set(&loss->float_leaves, m);
			mask |= SIFT_SUB_FLOAT;
		}
		sift_scube_leaf_bin_sub(l, o);
	}
	dst->row_count -= src->row_count;
	if (sift_time_sub(&dst->has_time, &dst->time_min, &dst->time_max, &dst->time_nn, &dst->time_min_cnt, &dst->time_max_cnt,
					  src->has_time, src->time_min, src->time_max, src->time_nn, src->time_min_cnt, src->time_max_cnt, dst->row_count))
	{
		loss->time_lost = true;
		mask |= SIFT_SUB_BOUNDS;
	}
	for (uint32 i = 0; i < ndim_all(dst); i++)
	{
		SiftScopeDim *dd = dim_at(dst, i);
		const SiftScopeDim *sd = dim_at(src, i);

		if (!(groups & (1U << i)) || dd->overflow)
			continue;
		if (sd->overflow)
			sift_sdim_overflow(dd);
		else
		{
			SiftMeasMask ext_loss = SIFT_MM_ZERO, flt_loss = SIFT_MM_ZERO;

			sift_sdim_sub(dst, dd, (SiftScopeDim *) sd, group_sub, &ext_loss, &flt_loss);
			loss->groups = sift_mm_or(loss->groups, ext_loss);
			loss->float_groups = sift_mm_or(loss->float_groups, flt_loss);
			mask |= (sift_mm_any(ext_loss) ? SIFT_SUB_BOUNDS : 0) | (sift_mm_any(flt_loss) ? SIFT_SUB_FLOAT : 0);
		}
	}
	for (uint32 d = 0; d < s.ndsets; d++)
		if (src->dset[d] != NULL && (src->dset[d]->n > 0 || src->dset[d]->overflow))
		{
			loss->dsets |= UINT32_C(1) << d;
			mask |= SIFT_SUB_DSETS;
		}
	if (copied)
		sift_scube_free(&tmp);
	return mask;
}

uint32
sift_scube_sub_masked(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftScopeNeedMask need)
{
	return sift_scube_sub_tracked(dst, src, need, &(SiftScopeSubLoss) {0});
}

uint32
sift_scube_sub(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src)
{
	return sift_scube_sub_masked(dst, src, SIFT_SCOPE_NEED_ALL);
}

const SiftScopeGroup *
sift_scube_group(const SiftScopeCubeAcc *a, uint32 dim, int64 key)
{
	bool		found;
	uint32		at;

	sift_sdim_sort(&a->shape, (SiftScopeDim *) &a->dim[dim]);
	at = sift_sdim_search(&a->shape, &a->dim[dim], &key, &found);
	return found ? (const SiftScopeGroup *) sift_dim_rec(&a->shape, &a->dim[dim], at) : NULL;
}

uint32 sift_scube_rollup_cells(const SiftScopeCubeAcc *a, uint32 r) { return a->rollup[r].ngroups; }

uint64
sift_scube_rollup_rows(const SiftScopeCubeAcc *a, uint32 r, const int64 *tuple)
{
	bool		found;
	uint32		at;

	sift_sdim_sort(&a->shape, (SiftScopeDim *) &a->rollup[r]);
	at = sift_sdim_search(&a->shape, &a->rollup[r], tuple, &found);
	return found ? *sift_rec_cnt(sift_dim_rec(&a->shape, &a->rollup[r], at), a->rollup[r].nk) : 0;
}

#define SMONTH_SORTED_MAX 16

void
sift_smonth_init(SiftScopeMonthTable *t) { memset(t, 0, sizeof(*t)); }

void
sift_smonth_clear(SiftScopeMonthTable *t)
{
	for (uint32 i = 0; i < t->n; i++)
		sift_scube_free(&t->e[i].cube);
	t->n = t->last = 0;
	t->unsorted = false;
	t->bytes = (Size) t->cap * sizeof(*t->e);
}

void
sift_smonth_free(SiftScopeMonthTable *t)
{
	sift_smonth_clear(t);
	if (t->e != NULL) pfree(t->e);
	if (t->ht != NULL) pfree(t->ht);
	memset(t, 0, sizeof(*t));
}

static int
month_cmp(const void *x, const void *y)
{
	return ((const SiftScopeMonthEntry *) x)->month_id < ((const SiftScopeMonthEntry *) y)->month_id ? -1 : 1;
}

/* An appended-to table is put in month order before anything reads it in order: no change to what it holds */
void
sift_smonth_sort(const SiftScopeMonthTable *ct)
{
	SiftScopeMonthTable *t = (SiftScopeMonthTable *) ct;

	if (!t->unsorted)
		return;
	qsort(t->e, t->n, sizeof(*t->e), month_cmp);
	t->unsorted = false;
	t->last = 0;
}

/* The cube of a month, empty when it is new: the last one hit, else a binary search (ascending) or the index (appended); a month out of order among many is appended */
SiftScopeCubeAcc *
sift_smonth_get(SiftScopeMonthTable *t, int32 month_id, SiftScopeShape shape)
{
	bool		found = false;
	uint32		at;

	if (t->last < t->n && t->e[t->last].month_id == month_id)
		return &t->e[t->last].cube;
	if (t->unsorted)
	{
		int32		i = sift_idix_find(t->ht, t->ht_cap, t->e, sizeof(*t->e), month_id);

		found = i >= 0;
		at = found ? (uint32) i : t->n;
	}
	else
		at = sift_idix_search(t->e, sizeof(*t->e), t->n, month_id, &found);
	if (found)
	{
		t->last = at;
		return &t->e[at].cube;
	}
	if (t->n == t->cap)
	{
		Size		old = (Size) t->cap * sizeof(*t->e);

		t->cap = t->cap == 0 ? 1 : t->cap * 2;
		t->e = t->e == NULL ? palloc(t->cap * sizeof(*t->e)) : repalloc(t->e, t->cap * sizeof(*t->e));
		t->bytes += (Size) t->cap * sizeof(*t->e) - old;
	}
	if (!t->unsorted && at < t->n && t->n >= SMONTH_SORTED_MAX)
	{
		t->unsorted = true;
		sift_idix_rebuild(&t->ht, &t->ht_cap, t->e, sizeof(*t->e), t->n);
		at = t->n;
	}
	if (!t->unsorted)
		memmove(&t->e[at + 1], &t->e[at], (t->n - at) * sizeof(*t->e));
	t->n++;
	t->e[at].month_id = month_id;
	sift_scube_init(&t->e[at].cube, shape);
	t->bytes += sift_scube_bytes(&t->e[at].cube) - sizeof(t->e[at].cube);
	if (t->unsorted && t->n * 2 > t->ht_cap)
		sift_idix_rebuild(&t->ht, &t->ht_cap, t->e, sizeof(*t->e), t->n);
	else if (t->unsorted)
		sift_idix_note(t->ht, t->ht_cap, t->e, sizeof(*t->e), at);
	t->last = at;
	return &t->e[at].cube;
}

const SiftScopeCubeAcc *
sift_smonth_find(const SiftScopeMonthTable *t, int32 month_id)
{
	bool		found;
	uint32		at = (sift_smonth_sort(t), sift_idix_search(t->e, sizeof(*t->e), t->n, month_id, &found));

	return found ? &t->e[at].cube : NULL;
}

void
sift_smonth_add_rows(SiftScopeMonthTable *t, SiftScopeShape shape, const SiftScopeRows *r, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const double (*bin_cut)[2])
{
	if (r->time == NULL)
		return;
	for (uint32 i = 0; i < nsel; i++)
	{
		uint32		row = sel == NULL ? i : sel[i];
		SiftScopeCubeAcc *c;
		Size		before;

		if (r->time_null != NULL && r->time_null[row])
			continue;
		c = sift_smonth_get(t, sift_scope_month_of(r->time[row]), shape);
		before = sift_scube_bytes(c);
		sift_scube_add_row(c, r, row, map, bin_cut);
		t->bytes += sift_scube_bytes(c) - before;
	}
}

void
sift_smonth_merge_cube(SiftScopeMonthTable *t, SiftScopeShape shape, int32 month_id, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
{
	SiftScopeCubeAcc *c = sift_smonth_get(t, month_id, shape);
	Size		before = sift_scube_bytes(c);

	sift_scube_merge(c, src, map);
	t->bytes += sift_scube_bytes(c) - before;
}

void sift_smonth_merge(SiftScopeMonthTable *dst, SiftScopeShape shape, const SiftScopeMonthTable *src, const SiftScopeDictMap *map) { for (uint32 i = 0; i < src->n; i++) sift_smonth_merge_cube(dst, shape, src->e[i].month_id, &src->e[i].cube, map); }

Size sift_smonth_bytes(const SiftScopeMonthTable *t) { return t->bytes + (Size) t->ht_cap * sizeof(*t->ht); }
