/*
 * test/unit/fixtures/context.c - opt-in default AllocSet child context factory
 * for unit tests that do not link core/memtrack.c.
 */
#include "postgres.h"
#include "utils/memutils.h"
#include "core/memtrack.h"

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}
