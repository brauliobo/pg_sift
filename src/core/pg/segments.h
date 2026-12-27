#ifndef SIFT_CORE_PG_SEGMENTS_H
#define SIFT_CORE_PG_SEGMENTS_H

#include "core/shm/ffi.h"

extern void *sift_pg_named_segment(const char *name, Size size, SiftDsmInit init, bool *found);

#endif
