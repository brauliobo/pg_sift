#include "postgres.h"
#include "storage/dsm_registry.h"
#include "core/pg.h"
#include "core/runtime.h"

void *
sift_pg_named_segment(const char *name, Size size, SiftDsmInit init, bool *found)
{
	return sift_get_named_dsm_segment(name, size, init, found);
}
