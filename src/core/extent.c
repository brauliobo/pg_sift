/*
 * core/extent.c - lists of extents (extent.h).
 */
#include "core/extent.h"

void
sift_ext_vec_add(SiftExtVec *v, const SiftExtent *e)
{
	if (v->n == v->cap)
	{
		v->cap = Max(16, v->cap * 2);
		v->ext = v->ext == NULL ? palloc(sizeof(SiftExtent) * v->cap) : repalloc(v->ext, sizeof(SiftExtent) * v->cap);
	}
	v->ext[v->n++] = *e;
}

void
sift_ext_vec_drain(SiftExtVec *v, SiftExtent **ext, int *n)
{
	if (v->n == 0)
		return;
	*ext = repalloc(*ext, sizeof(SiftExtent) * pg_nextpower2_32(Max(16, *n + v->n + 1)));
	memcpy(*ext + *n, v->ext, sizeof(SiftExtent) * v->n);
	*n += v->n;
	v->n = 0;
}
