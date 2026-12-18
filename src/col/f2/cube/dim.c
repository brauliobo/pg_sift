/*
 * col/f2/cube/dim.c - the group tables of the dims and rollups of a scope cube. A table is ascending by key (binary search,
 * appends at the end stay ascending) until a key lands in the middle of more than SDIM_SORTED_MAX groups: then it is append-only
 * and indexed by an open-addressed hash, and sift_sdim_sort puts it back in key order before anything reads it in order.
 * Merge and subtract of two ascending tables are one pass. Portable (core/host.h only).
 */
#include "core/host.h"
#include "col/f2/cube/int.h"
#include "core/cmp.h"

#define SDIM_SORTED_MAX 32
#define SDIM_HT_MIN		128

static int
key_cmp(const int64 *x, const int64 *y, uint32 nk)
{
	for (uint32 i = 0; i < nk; i++)
		if (x[i] != y[i])
			return x[i] < y[i] ? -1 : 1;
	return 0;
}

static int
rec_cmp(const void *a, const void *b, void *arg)
{
	return key_cmp(a, b, *(const uint32 *) arg);
}

static inline uint32
key_hash(const int64 *key, uint32 nk)
{
	uint64		h = 0x9E3779B97F4A7C15ULL;

	for (uint32 i = 0; i < nk; i++)
	{
		h ^= (uint64) key[i];
		h *= 0xBF58476D1CE4E5B9ULL;
		h ^= h >> 31;
	}
	return (uint32) (h ^ (h >> 32));
}

uint32
sift_sdim_search(const SiftScopeShape *s, const SiftScopeDim *d, const int64 *key, bool *found)
{
	uint32		lo = 0,
				hi = d->ngroups;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int			c = key_cmp(sift_rec_key(sift_dim_rec(s, d, mid)), key, d->nk);

		if (c == 0)
		{
			*found = true;
			return mid;
		}
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	*found = false;
	return lo;
}

static void
ht_put(const SiftScopeShape *s, SiftScopeDim *d, uint32 idx)
{
	uint32		mask = d->ht_cap - 1,
				at = key_hash(sift_rec_key(sift_dim_rec(s, d, idx)), d->nk) & mask;

	while (d->ht[at] != 0)
		at = (at + 1) & mask;
	d->ht[at] = (uint16) (idx + 1);
}

static void
ht_build(const SiftScopeShape *s, SiftScopeDim *d, uint32 want)
{
	uint32		cap = SDIM_HT_MIN;

	while (cap < want * 2)
		cap *= 2;
	if (d->ht != NULL)
		pfree(d->ht);
	d->ht = palloc0((Size) cap * sizeof(uint16));
	d->ht_cap = cap;
	for (uint32 i = 0; i < d->ngroups; i++)
		ht_put(s, d, i);
}

static char *
ht_find(const SiftScopeShape *s, const SiftScopeDim *d, const int64 *key)
{
	uint32		mask = d->ht_cap - 1,
				at = key_hash(key, d->nk) & mask;

	for (; d->ht[at] != 0; at = (at + 1) & mask)
	{
		char	   *rec = sift_dim_rec(s, d, d->ht[at] - 1);

		if (key_cmp(sift_rec_key(rec), key, d->nk) == 0)
			return rec;
	}
	return NULL;
}

void
sift_sdim_release(SiftScopeDim *d)
{
	if (d->groups != NULL)
		pfree(d->groups);
	if (d->ht != NULL)
		pfree(d->ht);
	d->groups = NULL;
	d->ht = NULL;
	d->ht_cap = d->cap = d->ngroups = 0;
	d->unsorted = false;
}

void
sift_sdim_sort(const SiftScopeShape *s, SiftScopeDim *d)
{
	uint32		nk = d->nk;

	if (!d->unsorted)
		return;
	qsort_arg(d->groups, d->ngroups, sift_rec_size(s, nk), rec_cmp, &nk);
	pfree(d->ht);
	d->ht = NULL;
	d->ht_cap = 0;
	d->unsorted = false;
}

static void
dim_grow(const SiftScopeShape *s, SiftScopeDim *d, uint32 need)
{
	if (need <= d->cap)
		return;
	d->cap = Max(need, d->cap == 0 ? 1 : d->cap * 2);
	d->groups = d->groups == NULL ? palloc((Size) d->cap * sift_rec_size(s, d->nk)) : repalloc(d->groups, (Size) d->cap * sift_rec_size(s, d->nk));
}

void
sift_sdim_overflow(SiftScopeDim *d)
{
	sift_sdim_release(d);
	d->overflow = true;
}

/* The record of key, created empty when it is new; NULL when the table has overflowed */
char *
sift_sdim_group_for(const SiftScopeShape *s, SiftScopeDim *d, const int64 *key)
{
	Size		gs = sift_rec_size(s, d->nk);
	uint32		at;
	char	   *rec;

	if (d->overflow)
		return NULL;
	if (d->unsorted)
	{
		if ((rec = ht_find(s, d, key)) != NULL)
			return rec;
		at = d->ngroups;
	}
	else
	{
		bool		found;

		at = sift_sdim_search(s, d, key, &found);
		if (found)
			return sift_dim_rec(s, d, at);
	}
	if (d->ngroups >= sift_dim_limit(d))
	{
		sift_sdim_overflow(d);
		return NULL;
	}
	dim_grow(s, d, d->ngroups + 1);
	if (!d->unsorted && at < d->ngroups)
	{
		if (d->ngroups < SDIM_SORTED_MAX)
			memmove(d->groups + (Size) (at + 1) * gs, d->groups + (Size) at * gs, (Size) (d->ngroups - at) * gs);
		else
		{
			d->unsorted = true;
			ht_build(s, d, d->ngroups + 1);
			at = d->ngroups;
		}
	}
	d->ngroups++;
	rec = sift_dim_rec(s, d, at);
	memset(rec, 0, gs);
	memcpy(rec, key, sizeof(int64) * d->nk);
	if (d->unsorted)
	{
		if (d->ngroups * 2 > d->ht_cap)
			ht_build(s, d, d->ngroups);
		else
			ht_put(s, d, at);
	}
	return rec;
}

/* dd += sd, both ascending and the keys not remapped: one pass into a table of the union */
void
sift_sdim_merge(const SiftScopeCubeAcc *a, SiftScopeDim *dd, SiftScopeDim *sd, SiftGroupFn fn)
{
	const SiftScopeShape *s = &a->shape;
	Size		gs = sift_rec_size(s, dd->nk);
	uint32		limit = sift_dim_limit(dd),
				i = 0,
				j = 0,
				n = 0;
	char	   *out;

	sift_sdim_sort(s, dd);
	sift_sdim_sort(s, sd);
	if (sd->ngroups == 0)
		return;
	if (sd->ngroups == 1 && dd->ngroups == 1 &&
		key_cmp(sift_rec_key(dd->groups), sift_rec_key(sd->groups), dd->nk) == 0)
	{
		fn(a, dd->groups, sd->groups, dd->nk);
		return;
	}
	out = palloc((Size) (dd->ngroups + sd->ngroups) * gs);
	while (i < dd->ngroups || j < sd->ngroups)
	{
		char	   *x = i < dd->ngroups ? sift_dim_rec(s, dd, i) : NULL,
				   *y = j < sd->ngroups ? sift_dim_rec(s, sd, j) : NULL;
		int			c = x == NULL ? 1 : y == NULL ? -1 : key_cmp(sift_rec_key(x), sift_rec_key(y), dd->nk);

		if (n >= limit)
		{
			pfree(out);
			sift_sdim_overflow(dd);
			return;
		}
		memcpy(out + (Size) n * gs, c <= 0 ? x : y, gs);
		if (c == 0)
			fn(a, out + (Size) n * gs, y, dd->nk);
		i += c <= 0;
		j += c >= 0;
		n++;
	}
	if (dd->groups != NULL)
		pfree(dd->groups);
	dd->groups = out;
	dd->cap = dd->ngroups + sd->ngroups;
	dd->ngroups = n;
}

/* dd -= sd, both ascending, every key of sd in dd: one pass; a group that is left with no rows goes. Returns the or of what fn says */
uint64
sift_sdim_sub(const SiftScopeCubeAcc *a, SiftScopeDim *dd, SiftScopeDim *sd, SiftGroupSubFn fn)
{
	const SiftScopeShape *s = &a->shape;
	Size		gs = sift_rec_size(s, dd->nk);
	uint64		mask = 0;
	uint32		w = 0,
				j = 0;

	sift_sdim_sort(s, dd);
	sift_sdim_sort(s, sd);
	for (uint32 r = 0; r < dd->ngroups; r++)
	{
		char	   *drec = sift_dim_rec(s, dd, r);

		if (j < sd->ngroups && key_cmp(sift_rec_key(drec), sift_rec_key(sift_dim_rec(s, sd, j)), dd->nk) == 0)
		{
			mask |= fn(a, drec, sift_dim_rec(s, sd, j), dd->nk);
			j++;
			if (*sift_rec_cnt(drec, dd->nk) == 0)
				continue;
		}
		if (w != r)
			memcpy(dd->groups + (Size) w * gs, drec, gs);
		w++;
	}
	SIFT_INVARIANT(j == sd->ngroups, "scope cube subtract: a group that is not in the cube");
	dd->ngroups = w;
	return mask;
}

/* An open-addressed index of the entries of an array that start with an int32 id (the month tables): ht holds slot + 1 */
static inline uint32
id_hash(int32 id)
{
	return (uint32) id * 2654435761U;
}

void
sift_idix_rebuild(uint32 **ht, uint32 *cap, const void *base, Size stride, uint32 n)
{
	uint64		c = SDIM_HT_MIN;

	while (c < (uint64) n * 2)
		c *= 2;
	if (c > UINT32_MAX || c > MaxAllocSize / sizeof(uint32))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary time index exceeds size limit"),
						errhint("Use fewer distinct days or months per scope key.")));
	if (*ht != NULL)
		pfree(*ht);
	*ht = palloc0((Size) c * sizeof(uint32));
	*cap = (uint32) c;
	for (uint32 i = 0; i < n; i++)
		sift_idix_note(*ht, *cap, base, stride, i);
}

void
sift_idix_note(uint32 *ht, uint32 cap, const void *base, Size stride, uint32 slot)
{
	uint32		at = id_hash(*(const int32 *) ((const char *) base + (Size) slot * stride)) & (cap - 1);

	while (ht[at] != 0)
		at = (at + 1) & (cap - 1);
	ht[at] = slot + 1;
}

int32
sift_idix_find(const uint32 *ht, uint32 cap, const void *base, Size stride, int32 id)
{
	for (uint32 at = id_hash(id) & (cap - 1); ht[at] != 0; at = (at + 1) & (cap - 1))
		if (*(const int32 *) ((const char *) base + (Size) (ht[at] - 1) * stride) == id)
			return (int32) (ht[at] - 1);
	return -1;
}

uint32
sift_idix_search(const void *base, Size stride, uint32 n, int32 id, bool *found)
{
	uint32		lo = 0,
				hi = n;

	SIFT_BISECT(uint32, m, lo, hi, *(const int32 *) ((const char *) base + (Size) m * stride) < id);
	*found = lo < n && *(const int32 *) ((const char *) base + (Size) lo * stride) == id;
	return lo;
}

static inline double
dim_bits_double(int64 v)
{
	double		d;

	memcpy(&d, &v, sizeof(d));
	return d;
}

void
sift_scube_shape_dim_note(const SiftScopeShape *s, char *rec, uint32 nk, const SiftScopeRows *r, uint32 row, const bool *valid, const double (*bin_cut)[2])
{
	SiftScopeGroupM *gm = sift_rec_m(rec, nk);
	SiftScopeGroupExt *ge = s->minmax ? sift_rec_ext(s, rec, nk) : NULL;
	SiftScopeGroupBins *gb = (s->dim_bins && s->bin_meas != 0 && bin_cut != NULL) ? sift_rec_bins(s, rec, nk) : NULL;

	(*sift_rec_cnt(rec, nk))++;
	for (uint32 m = 0; m < s->nmeas; m++)
	{
		int64		v;
		bool		first;

		if (!valid[m])
			continue;
		v = r->meas[m][row];
		first = gm[m].nn == 0;
		gm[m].nn++;
		if ((s->float_meas >> m) & 1)
			gm[m].sum_f += dim_bits_double(v);
		else
			gm[m].sum += v;
		if (ge != NULL)
			sift_ext_add_one(s, m, first, v, &ge[m].min, &ge[m].max, &ge[m].min_cnt, &ge[m].max_cnt);
		if (gb != NULL && ((s->bin_meas >> m) & 1))
			gb[sift_shape_bin_ord(s, (int) m)].bin_n[sift_scube_bin_idx(s, bin_cut, m, v)]++;
	}
}

void
sift_scube_dim_init_arr(const SiftScopeShape *s, SiftScopeDim *dims)
{
	for (uint32 d = 0; d < s->ndims; d++)
		dims[d].nk = 1;
	for (uint32 r = 0; r < s->nrollups; r++)
		dims[s->ndims + r].nk = s->rollup[r].nd;
}

static inline Size
dim_bytes_of(const SiftScopeShape *s, const SiftScopeDim *d)
{
	return (Size) d->cap * sift_rec_size(s, d->nk) + (Size) d->ht_cap * sizeof(uint16);
}

void
sift_scube_dim_add_row(const SiftScopeShape *s, SiftScopeDim *dims, const SiftScopeRows *r, uint32 row,
					   const bool *valid, const SiftScopeDictMap *map, const double (*bin_cut)[2], Size *bytes_io)
{
	const uint32 ndall = s->ndims + s->nrollups;

	for (uint32 i = 0; i < ndall; i++)
	{
		SiftScopeDim *d = &dims[i];
		const uint32 cd = i < s->ndims ? i : 0;
		const Size	before = bytes_io != NULL ? dim_bytes_of(s, d) : 0;
		int64		key[SIFT_SCOPE_RDIMS_CAP];
		char	   *rec;
		uint32		j;

		for (j = 0; j < d->nk; j++)
		{
			const uint32 comp = i < s->ndims ? cd : s->rollup[i - s->ndims].dim[j];

			if (r->dim[comp] == NULL)
				break;
			key[j] = sift_scube_dim_key(map, comp, r->dim[comp][row]);
		}
		if (j == d->nk && (rec = sift_sdim_group_for(s, d, key)) != NULL)
			sift_scube_shape_dim_note(s, rec, d->nk, r, row, valid, bin_cut);
		if (bytes_io != NULL)
		{
			const Size	after = dim_bytes_of(s, d);

			*bytes_io = after >= before ? *bytes_io + (after - before) : *bytes_io - Min(*bytes_io, before - after);
		}
	}
}

static void
dim_group_merge(const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk)
{
	SiftScopeGroupM *dm = sift_rec_m(drec, nk);
	const SiftScopeGroupM *sm = sift_rec_m((char *) srec, nk);
	SiftScopeGroupExt *de = a->shape.minmax ? sift_rec_ext(&a->shape, drec, nk) : NULL;
	const SiftScopeGroupExt *se = a->shape.minmax ? sift_rec_ext(&a->shape, (char *) srec, nk) : NULL;
	SiftScopeGroupBins *db = (a->shape.dim_bins && a->shape.bin_meas != 0) ? sift_rec_bins(&a->shape, drec, nk) : NULL;
	const SiftScopeGroupBins *sb = (a->shape.dim_bins && a->shape.bin_meas != 0) ? sift_rec_bins(&a->shape, (char *) srec, nk) : NULL;

	*sift_rec_cnt(drec, nk) += *sift_rec_cnt((char *) srec, nk);
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		const bool	fl = ((a->shape.float_meas >> m) & 1) != 0;

		if (de != NULL && sm[m].nn > 0)
			sift_ext_merge(&a->shape, m, dm[m].nn > 0, true, &de[m].min, &de[m].max, &de[m].min_cnt, &de[m].max_cnt,
						   se[m].min, se[m].max, se[m].min_cnt, se[m].max_cnt);
		dm[m].nn += sm[m].nn;
		if (fl)
			dm[m].sum_f += sm[m].sum_f;
		else
			dm[m].sum += sm[m].sum;
		if (db != NULL && ((a->shape.bin_meas >> m) & 1))
		{
			const uint32 bi = sift_shape_bin_ord(&a->shape, (int) m);

			for (int b = 0; b < 5; b++)
				db[bi].bin_n[b] += sb[bi].bin_n[b];
		}
	}
}

void
sift_scube_drop_dim_bins(SiftScopeCubeAcc *a)
{
	const SiftScopeShape old_sh = a->shape;
	SiftScopeShape new_sh = old_sh;
	const uint32 ndall = old_sh.ndims + old_sh.nrollups;

	if (!old_sh.dim_bins)
		return;
	new_sh.dim_bins = false;
	for (uint32 i = 0; i < ndall; i++)
	{
		SiftScopeDim *d = i < old_sh.ndims ? &a->dim[i] : &a->rollup[i - old_sh.ndims];
		const Size	old_rsz = sift_rec_size(&old_sh, d->nk);
		const Size	new_rsz = sift_rec_size(&new_sh, d->nk);

		if (old_rsz != new_rsz && d->ngroups > 0 && d->groups != NULL)
		{
			char	   *ng = palloc((Size) d->ngroups * new_rsz);

			for (uint32 g = 0; g < d->ngroups; g++)
				memcpy(ng + (Size) g * new_rsz, d->groups + (Size) g * old_rsz, new_rsz);
			pfree(d->groups);
			d->groups = ng;
			d->cap = d->ngroups;
		}
	}
	a->shape.dim_bins = false;
}

static void
widen_record(const SiftScopeShape *from, const SiftScopeShape *to, const char *src, char *dst, uint32 nk)
{
	const Size	head = (Size) (nk + 1) * sizeof(int64);

	memset(dst, 0, sift_rec_size(to, nk));
	memcpy(dst, src, head + (Size) from->nmeas * sizeof(SiftScopeGroupM));
	if (from->minmax)
		memcpy(sift_rec_ext(to, dst, nk), sift_rec_ext(from, (char *) src, nk), (Size) from->nmeas * sizeof(SiftScopeGroupExt));
	if (sift_shape_nbins(from) > 0)
		memcpy(sift_rec_bins(to, dst, nk), sift_rec_bins(from, (char *) src, nk), (Size) sift_shape_nbins(from) * sizeof(SiftScopeGroupBins));
}

void
sift_scube_widen(SiftScopeCubeAcc *a, const SiftScopeShape *to)
{
	const SiftScopeShape from = a->shape;
	const uint32 grown = (uint32) ((UINT64_C(1) << to->nmeas) - (UINT64_C(1) << from.nmeas));
	SiftScopeShape wide = from;

	SIFT_INVARIANT(from.nmeas < to->nmeas && to->nmeas <= SIFT_SCOPE_MEAS_CAP, "scope cube widen: %u to %u measures", from.nmeas, to->nmeas);
	wide.nmeas = to->nmeas;
	wide.float_meas |= to->float_meas & grown;
	wide.bin_meas |= to->bin_meas & grown;
	for (uint32 i = 0; i < from.ndims + from.nrollups; i++)
	{
		SiftScopeDim *d = i < from.ndims ? &a->dim[i] : &a->rollup[i - from.ndims];
		const Size	old_rsz = sift_rec_size(&from, d->nk);
		const Size	new_rsz = sift_rec_size(&wide, d->nk);
		char	   *groups;

		if (d->groups == NULL || d->cap == 0)
			continue;
		groups = palloc((Size) d->cap * new_rsz);
		for (uint32 g = 0; g < d->ngroups; g++)
			widen_record(&from, &wide, d->groups + (Size) g * old_rsz, groups + (Size) g * new_rsz, d->nk);
		pfree(d->groups);
		d->groups = groups;
	}
	if (a->leaf != NULL && a->null_leaves == 0)
	{
		a->leaf = repalloc(a->leaf, sizeof(*a->leaf) * wide.nmeas);
		for (uint32 m = from.nmeas; m < wide.nmeas; m++)
			a->leaf[m] = (SiftScopeLeafAgg) {.zflags = sift_scube_leaf_flags(&wide, m), .nnull = a->row_count};
	}
	else
		a->null_leaves |= grown;
	a->shape = wide;
}

void
sift_scube_dim_merge_dims(const SiftScopeShape *s, SiftScopeDim *dst_dims, const SiftScopeCubeAcc *src,
						  const SiftScopeDictMap *map, Size *bytes_io)
{
	SiftScopeCubeAcc tmp = {.shape = *s};
	const uint32 ndall = s->ndims + s->nrollups;

	SIFT_INVARIANT(!s->dim_bins || src->shape.dim_bins, "scope dim merge: source lacks dim_bins");
	for (uint32 i = 0; i < ndall; i++)
	{
		SiftScopeDim *dd = &dst_dims[i];
		const SiftScopeDim *sd = i < s->ndims ? &src->dim[i] : &src->rollup[i - s->ndims];
		const Size	before = bytes_io != NULL ? dim_bytes_of(s, dd) : 0;
		bool		remapped = false;

		for (uint32 j = 0; map != NULL && j < sd->nk; j++)
		{
			const uint32 comp = i < s->ndims ? i : s->rollup[i - s->ndims].dim[j];

			if (map->map[comp] != NULL)
				remapped = true;
		}
		if (sd->overflow)
			sift_sdim_overflow(dd);
		else if (!remapped && s->dim_bins == src->shape.dim_bins)
		{
			if (!dd->overflow)
				sift_sdim_merge(&tmp, dd, (SiftScopeDim *) sd, dim_group_merge);
		}
		else
		{
			const bool	merge_bins = s->dim_bins && src->shape.dim_bins;

			for (uint32 g = 0; g < sd->ngroups; g++)
			{
				char	   *srec = sift_dim_rec(&src->shape, sd, g),
						   *drec;
				int64		key[SIFT_SCOPE_RDIMS_CAP];

				for (uint32 j = 0; j < sd->nk; j++)
				{
					const uint32 comp = i < s->ndims ? i : s->rollup[i - s->ndims].dim[j];

					key[j] = sift_scube_dim_key(map, comp, sift_rec_key(srec)[j]);
				}
				if ((drec = sift_sdim_group_for(s, dd, key)) == NULL)
					break;
				if (merge_bins)
					dim_group_merge(&tmp, drec, srec, sd->nk);
				else
				{
					SiftScopeCubeAcc no_bins = {.shape = *s};

					no_bins.shape.dim_bins = false;
					dim_group_merge(&no_bins, drec, srec, sd->nk);
				}
			}
		}
		if (bytes_io != NULL)
		{
			const Size	after = dim_bytes_of(s, dd);

			*bytes_io = after >= before ? *bytes_io + (after - before) : *bytes_io - Min(*bytes_io, before - after);
		}
	}
}
