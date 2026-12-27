#include "postgres.h"
#include "core/pg/memory.h"

void *
sift_pg_resize_huge(MemoryContext context, void *ptr, Size size)
{
	if (ptr != NULL)
		return repalloc_huge(ptr, size);
	return MemoryContextAllocHuge(context, size);
}

MemoryContext
sift_pg_backend_context(void)
{
	return TopMemoryContext;
}
