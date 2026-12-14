#ifndef SIFT_COMPACT_STRAYS_H
#define SIFT_COMPACT_STRAYS_H

typedef struct Strays
{
	const SiftPartDesc *parts;
	int			nparts;
	uint64		budget;
	int		   *first;
	int		   *next;
	int		   *picked;
} Strays;

typedef struct Endpoint
{
	const SiftPartDesc *part;
	int64		epoch;
	int			rank;
	bool		host;
} Endpoint;

static int
by_end_desc(const void *a, const void *b)
{
	const Endpoint *x = a, *y = b;
	int			cold = part_is_cold(x->part) - part_is_cold(y->part);

	if (cold)
		return cold;
	if (x->epoch != y->epoch)
		return x->epoch < y->epoch ? -1 : 1;
	int			cmp = memcmp(y->part->key_hi, x->part->key_hi, SIFT_BOUND_BYTES);

	return cmp ? cmp : y->host - x->host;
}

static int
by_start(const void *a, const void *b)
{
	const Endpoint *x = a, *y = b;
	int			cmp = memcmp(x->part->key_lo, y->part->key_lo, SIFT_BOUND_BYTES);

	return cmp ? cmp : y->host - x->host;
}

static int
smaller_host(const SiftPartDesc *parts, int a, int b)
{
	if (a < 0 || b < 0)
		return Max(a, b);
	if (parts[a].nbytes == parts[b].nbytes)
		return Min(a, b);
	return parts[a].nbytes < parts[b].nbytes ? a : b;
}

/* Sweep starts within each tier and epoch. A Fenwick prefix over descending ends
 * gives the smallest host covering both endpoints of a stray. */
static void
match_hosts(const SiftPartDesc *parts, Endpoint *v, int n, int *tree, int *best)
{
	sift_phase_visit(sift_resource_id(col_compact_hosts, match_hosts_visits, count));
	qsort(v, n, sizeof(*v), by_end_desc);
	for (int start = 0, end; start < n; start = end)
	{
		end = start;
		while (end < n && v[end].epoch == v[start].epoch && part_is_cold(v[end].part) == part_is_cold(v[start].part))
		{
			v[end].rank = end - start + 1;
			tree[end - start] = -1;
			end++;
		}
		qsort(v + start, end - start, sizeof(*v), by_start);
		for (int i = start; i < end; i++)
		{
			int			idx = v[i].part - parts;

			if (v[i].host)
			{
				for (int j = v[i].rank; j <= end - start; j += j & -j)
					tree[j - 1] = smaller_host(parts, tree[j - 1], idx);
			}
			else
			{
				for (int j = v[i].rank; j > 0; j -= j & -j)
					best[idx] = smaller_host(parts, best[idx], tree[j - 1]);
			}
		}
	}
}

typedef enum HostMatch
{
	SAME_EPOCH,
	MIXED_HOST,
	MIXED_STRAY
} HostMatch;

static bool
in_sweep(HostMatch pass, bool host, bool pure)
{
	if (pass == SAME_EPOCH)
		return pure;
	if (pass == MIXED_HOST)
		return host ? !pure : pure;
	return host || !pure;
}

static Strays
strays_of(const SiftPartDesc *parts, int n, const SiftPartGenIndex *before, const PartEpoch *pe, uint64 budget, bool *taken)
{
	sift_phase_visit(sift_resource_id(col_compact_hosts, strays_of_visits, count));
	Strays		sx = {parts, n, budget, palloc_array(int, n), palloc_array(int, n), palloc_array(int, n)};
	Endpoint   *v = palloc_array(Endpoint, n);
	int		   *best = sx.picked;

	for (int i = 0; i < n; i++)
		sx.first[i] = best[i] = -1;
	/* Pure pairs share an epoch. Mixed hosts span epochs, and mixed strays can use any host. */
	for (HostMatch pass = SAME_EPOCH; pass <= (pe ? MIXED_STRAY : SAME_EPOCH); pass++)
	{
		int			count = 0;

		for (int i = 0; i < n; i++)
		{
			const SiftPartDesc *d = &parts[i];
			bool		host = d->nbytes >= SIFT_COMPACT_STRAY_BYTES;
			bool		pure = !pe || pe[i].pure;

			if (!in_sweep(pass, host, pure))
				continue;
			if (host)
			{
				if (d->level != SIFT_MAX_PART_LEVEL || (d->ext_flags & SIFT_PART_EXT_REMOTE))
					continue;
			}
			else if (!d->level || sift_part_consolidated(d) || (d->flags & SIFT_PART_FLAG_UNFROZEN) ||
					 (d->ext_flags & SIFT_PART_EXT_REMOTE) || !sift_part_gen_idx_find(before, d->part_gen))
				continue;
			v[count++] = (Endpoint) {d, pe && pass == SAME_EPOCH ? pe[i].ep : 0, 0, host};
		}
		match_hosts(parts, v, count, sx.next, best);
	}
	for (int i = n - 1; i >= 0; i--)
	{
		int			host = best[i];

		if (host >= 0 && parts[host].nbytes + parts[i].nbytes <= budget)
		{
			taken[i] = true;
			sx.next[i] = sx.first[host];
			sx.first[host] = i;
		}
	}
	pfree(v);
	return sx;
}

#endif
