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
sift_ext_append(SiftExtent **ext, int *n, const SiftExtent *src, int nsrc)
{
	Size		bytes;

	if (nsrc <= 0)
		return;
	bytes = sizeof(SiftExtent) * (Size) pg_nextpower2_32(Max(16, (uint32) *n + (uint32) nsrc + 1));
	/* check-memory: allow the extents a manifest edit releases, as many as the blocks of a partition */
	*ext = *ext != NULL ? repalloc_huge(*ext, bytes) : MemoryContextAllocHuge(CurrentMemoryContext, bytes);
	memcpy(*ext + *n, src, sizeof(SiftExtent) * nsrc);
	*n += nsrc;
}

void
sift_ext_vec_drain(SiftExtVec *v, SiftExtent **ext, int *n)
{
	sift_ext_append(ext, n, v->ext, v->n);
	v->n = 0;
}
