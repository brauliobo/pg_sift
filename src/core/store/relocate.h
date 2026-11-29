#ifndef SIFT_STORE_RELOCATE_H
#define SIFT_STORE_RELOCATE_H

#include "core/host.h"

typedef struct SiftRelocMap SiftRelocMap;
typedef void (*SiftRelocatePage) (Page page, const SiftRelocMap *map);

#endif
