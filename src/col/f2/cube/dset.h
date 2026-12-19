#ifndef SIFT_COL_SCOPE_DSET_H
#define SIFT_COL_SCOPE_DSET_H

static inline bool
sift_dset_has_one(const SiftScopeDSet *s, int64 id)
{
	uint32		lo = 0,
				hi = s->n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (s->ids[mid] == id)
			return true;
		if (s->ids[mid] < id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

/* True when a full SIFT_SCOPE_DSET_CAP set already holds every id in ids[0..n) */
static inline bool
sift_dset_full_has(const SiftScopeDSet *s, const int64 *ids, uint32 n)
{
	uint32		j = 0;

	if (n == 1)
		return sift_dset_has_one(s, ids[0]);
	for (uint32 i = 0; i < n; i++)
	{
		if (i > 0 && ids[i] < ids[i - 1])
		{
			for (uint32 k = i; k < n; k++)
				if (!sift_dset_has_one(s, ids[k]))
					return false;
			return true;
		}
		while (j < s->n && s->ids[j] < ids[i])
			j++;
		if (j == s->n || s->ids[j] != ids[i])
			return false;
	}
	return true;
}

static inline void
sift_dset_mark_overflow(SiftScopeDSet *s)
{
	if (s->ids != NULL)
		pfree(s->ids);
	s->ids = NULL;
	s->n = s->sorted = s->cap = 0;
	s->overflow = true;
}

static inline void
sift_dset_norm(SiftScopeDSet *s)
{
	int64	   *merged;
	uint32		i = 0, j, u = 0;

	if (s->overflow || s->sorted == s->n)
		return;
	qsort(s->ids + s->sorted, s->n - s->sorted, sizeof(int64), sift_cmp_i64);
	if (s->sorted == 0)
	{
		for (uint32 k = 0; k < s->n; k++)
			if (u == 0 || s->ids[u - 1] != s->ids[k])
			{
				if (u == SIFT_SCOPE_DSET_CAP)
					return (void) sift_dset_mark_overflow(s);
				s->ids[u++] = s->ids[k];
			}
		s->n = s->sorted = u;
		return;
	}
	merged = palloc(sizeof(int64) * Min(s->n, SIFT_SCOPE_DSET_CAP));
	for (j = s->sorted; i < s->sorted || j < s->n;)
	{
		int64		v = (j == s->n || (i < s->sorted && s->ids[i] <= s->ids[j])) ? s->ids[i++] : s->ids[j++];

		if (u == 0 || merged[u - 1] != v)
		{
			if (u == SIFT_SCOPE_DSET_CAP)
			{
				pfree(merged);
				return (void) sift_dset_mark_overflow(s);
			}
			merged[u++] = v;
		}
	}
	memcpy(s->ids, merged, sizeof(int64) * u);
	pfree(merged);
	s->n = s->sorted = u;
}

#endif							/* SIFT_COL_SCOPE_DSET_H */
