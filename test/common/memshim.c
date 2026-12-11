/*
 * memshim.c - the memory context parent and the tracker of core/memtrack.c for the unit tests: the contexts of pgshim.c are one heap that a reset does not free, so a
 * tracker has no tree to measure and a scope summary build of a unit test holds one run (its runs are tested in the server: sift._test_scope_summary('spans')).
 */
#include "postgres.h"

#include "core/memtrack.h"

__attribute__((weak)) MemoryContext
MemoryContextGetParent(MemoryContext c)
{
	return c;
}

__attribute__((weak)) void
sift_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, Size slice_bytes)
{
	*t = (SiftMemTracker) {.name = name, .root_cx = cx, .budget = slice_bytes, .owns_cx = owns_cx};
}

__attribute__((weak)) Size
sift_mem_used(SiftMemTracker *t)
{
	return t->last_used;
}

__attribute__((weak)) SiftMemPressure
sift_mem_pressure(SiftMemTracker *t, bool exact)
{
	return SIFT_MEM_OK;
}

__attribute__((weak)) void
sift_mem_end(SiftMemTracker *t)
{
	t->root_cx = NULL;
}
