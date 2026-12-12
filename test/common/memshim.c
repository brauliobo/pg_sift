/*
 * memshim.c - memory tracker stubs for the single heap in pgshim.c. A tracker uses what its root context has allocated
 * since its last reset, as on the server.
 */
#include "postgres.h"

#include "core/memtrack.h"

__attribute__((weak)) MemoryContext
sift_mem_allocset_exact_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, 0, SIFT_MEM_EXACT_BLOCK, SIFT_MEM_EXACT_BLOCK);
}

__attribute__((weak)) MemoryContext
MemoryContextGetParent(MemoryContext c)
{
	return c;
}

__attribute__((weak)) void
sift_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, Size slice_bytes)
{
	*t = (SiftMemTracker) {.name = name, .root_cx = cx, .budget = slice_bytes, .soft_limit = SIZE_MAX, .owns_cx = owns_cx};
}

__attribute__((weak)) Size
sift_mem_used(SiftMemTracker *t)
{
	return t->last_used = MemoryContextMemAllocated(t->root_cx, true);
}

__attribute__((weak)) SiftMemPressure
sift_mem_shared_pressure(const SiftMemTracker *t)
{
	return SIFT_MEM_OK;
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
