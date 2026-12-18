/*
 * test/unit/agg/par/output_fixture.h - shared group-output accumulator, merge,
 * and equality checks for agg/par/star.c and agg/par/unnest.c.
 *
 * Expects the includer to define `Rec` (with count, sum, nn fields) and
 * `static int cmp_rec(const void *a, const void *b)`.
 */
#ifndef SIFT_TEST_UNIT_AGG_PAR_OUTPUT_FIXTURE_H
#define SIFT_TEST_UNIT_AGG_PAR_OUTPUT_FIXTURE_H

#define NULLW	UINT64_MAX
#define SIGN	(UINT64CONST(1) << 63)

typedef struct Vec
{
	Rec		   *r;
	uint32		n;
	uint32		cap;
} Vec;

static void
vec_add(Vec *v, const Rec *r)
{
	if (v->n == v->cap)
		v->r = realloc(v->r, sizeof(Rec) * (v->cap = v->cap ? v->cap * 2 : 1024));
	v->r[v->n++] = *r;
}

static Vec
merged(Vec *in, int n)
{
	Vec			all = {0},
				m = {0};

	for (int t = 0; t < n; t++)
		for (uint32 i = 0; i < in[t].n; i++)
			vec_add(&all, &in[t].r[i]);
	qsort(all.r, all.n, sizeof(Rec), cmp_rec);
	for (uint32 i = 0; i < all.n; i++)
	{
		if (m.n > 0 && cmp_rec(&m.r[m.n - 1], &all.r[i]) == 0)
		{
			m.r[m.n - 1].count += all.r[i].count;
			m.r[m.n - 1].sum += all.r[i].sum;
			m.r[m.n - 1].nn += all.r[i].nn;
		}
		else
			vec_add(&m, &all.r[i]);
	}
	free(all.r);
	return m;
}

static bool
same(const Vec *a, const Vec *b)
{
	if (a->n != b->n)
		return false;
	for (uint32 i = 0; i < a->n; i++)
		if (cmp_rec(&a->r[i], &b->r[i]) != 0 || a->r[i].count != b->r[i].count || a->r[i].sum != b->r[i].sum || a->r[i].nn != b->r[i].nn)
			return false;
	return true;
}

#endif
