#ifndef SIFT_CORE_PG_MEMORY_H
#define SIFT_CORE_PG_MEMORY_H

#include "utils/memutils.h"

extern void *sift_pg_resize_huge(MemoryContext context, void *ptr, Size size);
extern MemoryContext sift_pg_backend_context(void);

#endif
