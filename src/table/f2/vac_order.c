/*
 * table/f2/vac_order.c - O(N log N) chunk ordering for table/f2/vacuum.c.
 *
 * For each stray part (nbytes < SIFT_COMPACT_STRAY_BYTES), attaches it to the oldest host part (minimum age index) whose [key_lo, key_hi] overlaps the stray's [key_lo, key_hi]:
 *   Case 1 (lo_h <= lo_s <= hi_h): sweep hosts and strays sorted by key_lo with a min-heap of active hosts keyed by age, lazily popping expired hosts (hi_h < lo_s).
 *   Case 2 (lo_s < lo_h <= hi_s): binary search hosts by key_lo and run an O(log N) range-min query over host ages using an iterative segment tree.
 */
#include "postgres.h"

#include "col/f2/compact/compact.h"
#include "core/cmp.h"
#include "table/f2/vac_order.h"

int
sift_vac_by_age(const void *a, const void *b)
{
	const SiftPartDesc *x = *(const SiftPartDesc *const *) a,
			   *y = *(const SiftPartDesc *const *) b;
	int			c = SIFT_CMP3(U64FromFullTransactionId(x->min_xid), U64FromFullTransactionId(y->min_xid));

	return c != 0 ? c : SIFT_CMP3(x->part_gen, y->part_gen);
}

int
sift_vac_by_held(const void *a, const void *b)
{
	const SiftVacHeld *x = a,
			   *y = b;
	int			c = SIFT_CMP3(U64FromFullTransactionId(x->oldest), U64FromFullTransactionId(y->oldest));

	return c != 0 ? c : SIFT_CMP3(x->part, y->part);
}

typedef struct VacPartIdx
{
	const SiftPartDesc *p;
	int			age;
} VacPartIdx;

static int
by_key_lo(const void *a, const void *b)
{
	const VacPartIdx *x = a,
			   *y = b;
	int			c = memcmp(x->p->key_lo, y->p->key_lo, SIFT_BOUND_BYTES);

	return c != 0 ? c : SIFT_CMP3(x->age, y->age);
}

static inline bool
vac_age_before(const VacPartIdx *hosts, const int *a, const int *b)
{
	return hosts[*a].age < hosts[*b].age;
}

SIFT_DEFINE_HEAP(vac_heap, int, const VacPartIdx *, vac_age_before)

static void
heap_pop(int *heap, int *hlen, const VacPartIdx *hosts)
{
	int			n = --(*hlen);

	if (n > 0)
	{
		heap[0] = heap[n];
		vac_heap_sift_down(heap, 0, (size_t) n, hosts);
	}
}

static int
seg_min(const int *seg, int nh, int l, int r)
{
	int			ans = INT_MAX;

	for (l += nh, r += nh; l < r; l >>= 1, r >>= 1)
	{
		if (l & 1)
		{
			int			v = seg[l++];

			if (v < ans)
				ans = v;
		}
		if (r & 1)
		{
			int			v = seg[--r];

			if (v < ans)
				ans = v;
		}
	}
	return ans;
}

static int
upper_bound_lo(const VacPartIdx *hosts, int lo, int hi, const uint8 *key_hi)
{
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (memcmp(hosts[mid].p->key_lo, key_hi, SIFT_BOUND_BYTES) <= 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

void
sift_vac_order_chunks(const SiftPartDesc **chosen, int n, bool *attached)
{
	int			nh = 0,
				ns = 0,
				hlen = 0,
				hcur = 0,
				k = 0;
	VacPartIdx *hosts,
			   *strays;
	const SiftPartDesc **aged;
	int		   *seg,
			   *heap,
			   *host_of,
			   *first,
			   *next;
	bool	   *child;

	for (int i = 0; i < n; i++)
		if (chosen[i]->nbytes >= SIFT_COMPACT_STRAY_BYTES)
			nh++;
		else
			ns++;
	if (nh == 0 || ns == 0)
	{
		if (n > 0)
			memset(attached, 0, sizeof(bool) * (Size) n);
		return;
	}
	/* check-memory: allow temporary arrays bounded by ngens (already held in chosen) */
	hosts = palloc(sizeof(VacPartIdx) * (Size) nh);
	strays = palloc(sizeof(VacPartIdx) * (Size) ns);
	seg = palloc(sizeof(int) * (Size) (2 * nh));
	heap = palloc(sizeof(int) * (Size) nh);
	host_of = palloc(sizeof(int) * (Size) n);
	aged = memcpy(palloc(sizeof(*chosen) * (Size) n), chosen, sizeof(*chosen) * (Size) n);
	first = palloc(sizeof(int) * (Size) n);
	next = palloc(sizeof(int) * (Size) n);
	child = palloc0(sizeof(bool) * (Size) n);

	nh = ns = 0;
	for (int i = 0; i < n; i++)
	{
		first[i] = next[i] = host_of[i] = -1;
		if (aged[i]->nbytes >= SIFT_COMPACT_STRAY_BYTES)
			hosts[nh++] = (VacPartIdx) {aged[i], i};
		else
			strays[ns++] = (VacPartIdx) {aged[i], i};
	}
	qsort(hosts, nh, sizeof(VacPartIdx), by_key_lo);
	qsort(strays, ns, sizeof(VacPartIdx), by_key_lo);
	for (int i = 0; i < nh; i++)
		seg[nh + i] = hosts[i].age;
	for (int i = nh - 1; i > 0; i--)
		seg[i] = Min(seg[2 * i], seg[2 * i + 1]);

	for (int j = 0; j < ns; j++)
	{
		const SiftPartDesc *s = strays[j].p;
		int			best = INT_MAX;
		int			up;

		while (hcur < nh && memcmp(hosts[hcur].p->key_lo, s->key_lo, SIFT_BOUND_BYTES) <= 0)
			vac_heap_push(heap, (size_t) hlen++, hcur++, hosts);
		while (hlen > 0 && memcmp(hosts[heap[0]].p->key_hi, s->key_lo, SIFT_BOUND_BYTES) < 0)
			heap_pop(heap, &hlen, hosts);
		if (hlen > 0 && memcmp(hosts[heap[0]].p->key_lo, s->key_hi, SIFT_BOUND_BYTES) <= 0)
			best = hosts[heap[0]].age;
		up = upper_bound_lo(hosts, hcur, nh, s->key_hi);
		if (up > hcur)
			best = Min(best, seg_min(seg, nh, hcur, up));
		if (best < INT_MAX)
			host_of[strays[j].age] = best;
	}
	for (int s = n - 1; s >= 0; s--)
	{
		int			h = host_of[s];

		if (h >= 0)
		{
			next[s] = first[h];
			first[h] = s;
			child[s] = true;
		}
	}
	for (int i = 0; i < n; i++)
	{
		if (child[i])
			continue;
		attached[k] = false;
		chosen[k++] = aged[i];
		for (int s = first[i]; s >= 0; s = next[s])
		{
			attached[k] = true;
			chosen[k++] = aged[s];
		}
	}
	pfree(hosts);
	pfree(strays);
	pfree(seg);
	pfree(heap);
	pfree(host_of);
	pfree(aged);
	pfree(first);
	pfree(next);
	pfree(child);
}
