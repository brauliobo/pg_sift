/*
 * test/unit/table/f2/vac_order_scale.c - O(N log N) order_chunks in table/f2/vacuum.c:
 * 1. Exact parity with the O(N^2) reference on mixed overlapping/disjoint hosts and strays.
 * 2. O(N log N) comparison count on thousands of non-overlapping parts (not O(N^2)).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

static uint64 cmp_calls = 0;

#define memcmp(a, b, n) (cmp_calls++, __builtin_memcmp((a), (b), (n)))
#include "table/f2/vac_order.c"
#undef memcmp

static void
set_bound(uint8 *b, uint32 v)
{
	memset(b, 0, SIFT_BOUND_BYTES);
	b[0] = (uint8) (v >> 24);
	b[1] = (uint8) (v >> 16);
	b[2] = (uint8) (v >> 8);
	b[3] = (uint8) v;
}

static void
oracle_order_chunks(const SiftPartDesc **chosen, int n, bool *attached)
{
	const SiftPartDesc **aged = memcpy(palloc(Max(n, 1) * sizeof(*chosen)), chosen, n * sizeof(*chosen));
	int		   *first = palloc(Max(n, 1) * sizeof(int));
	int		   *next = palloc(Max(n, 1) * sizeof(int));
	bool	   *child = palloc0(Max(n, 1) * sizeof(bool));
	int			k = 0;

	for (int i = 0; i < n; i++)
		first[i] = next[i] = -1;
	for (int s = n - 1; s >= 0; s--)
	{
		if (aged[s]->nbytes >= SIFT_COMPACT_STRAY_BYTES)
			continue;
		for (int i = 0; i < n; i++)
			if (aged[i]->nbytes >= SIFT_COMPACT_STRAY_BYTES &&
				memcmp(aged[s]->key_lo, aged[i]->key_hi, SIFT_BOUND_BYTES) <= 0 &&
				memcmp(aged[i]->key_lo, aged[s]->key_hi, SIFT_BOUND_BYTES) <= 0)
			{
				next[s] = first[i];
				first[i] = s;
				child[s] = true;
				break;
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
	pfree(aged);
	pfree(first);
	pfree(next);
	pfree(child);
}

static uint32
rng_next(uint32 *s)
{
	*s = *s * 1664525u + 1013904223u;
	return *s;
}

int
main(void)
{
	/* 1. Exact parity against O(N^2) oracle on 200 random mixed hosts + strays */
	{
		enum { N = 200 };
		SiftPartDesc parts[N];
		const SiftPartDesc *got[N], *want[N];
		bool		got_att[N], want_att[N];
		uint32		seed = 0x51F7B20AU;

		for (int i = 0; i < N; i++)
		{
			uint32		lo = rng_next(&seed) % 500;
			uint32		hi = lo + (rng_next(&seed) % 40);

			memset(&parts[i], 0, sizeof(parts[i]));
			parts[i].part_gen = i + 1;
			parts[i].nbytes = (rng_next(&seed) % 3 == 0) ? SIFT_COMPACT_STRAY_BYTES : (SIFT_COMPACT_STRAY_BYTES / 4);
			set_bound(parts[i].key_lo, lo);
			set_bound(parts[i].key_hi, hi);
			got[i] = want[i] = &parts[i];
		}
		sift_vac_order_chunks(got, N, got_att);
		oracle_order_chunks(want, N, want_att);
		for (int i = 0; i < N; i++)
		{
			SIFT_CHECKF(got[i] == want[i] && got_att[i] == want_att[i],
						"parity mismatch at pos %d (got gen %llu att %d, want gen %llu att %d)",
						i, (unsigned long long) got[i]->part_gen, got_att[i],
						(unsigned long long) want[i]->part_gen, want_att[i]);
		}
	}

	/* 2. O(N log N) scaling: 2000 disjoint hosts + 2000 disjoint strays */
	{
		enum { H = 2000, S = 2000, N = H + S };
		SiftPartDesc *parts = palloc0(sizeof(SiftPartDesc) * N);
		const SiftPartDesc **chosen = palloc(sizeof(SiftPartDesc *) * N);
		bool	   *attached = palloc(sizeof(bool) * N);

		for (int i = 0; i < H; i++)
		{
			parts[i].part_gen = i + 1;
			parts[i].nbytes = SIFT_COMPACT_STRAY_BYTES;
			set_bound(parts[i].key_lo, (uint32) (i * 4));
			set_bound(parts[i].key_hi, (uint32) (i * 4 + 1));
			chosen[i] = &parts[i];
		}
		for (int i = 0; i < S; i++)
		{
			parts[H + i].part_gen = H + i + 1;
			parts[H + i].nbytes = SIFT_COMPACT_STRAY_BYTES / 4;
			set_bound(parts[H + i].key_lo, (uint32) (i * 4 + 2));
			set_bound(parts[H + i].key_hi, (uint32) (i * 4 + 3));
			chosen[H + i] = &parts[H + i];
		}
		cmp_calls = 0;
		sift_vac_order_chunks(chosen, N, attached);
		SIFT_CHECKF(cmp_calls < 200000,
					"order_chunks made %llu overlap checks on %d parts (O(N^2) does 4,000,000)",
					(unsigned long long) cmp_calls, N);
		pfree(attached);
		pfree(chosen);
		pfree(parts);
	}

	pgshim_reset();
	return sift_check_summary();
}
