#ifndef SIFT_CORE_GRANULE_ROWS_H
#define SIFT_CORE_GRANULE_ROWS_H

#include "core/limits.h"

#define SIFT_GRANULE_ROWS	8192
#define sift_f2_granule_rows() ((int) sift_limit(f2_granule_rows, SIFT_GRANULE_ROWS))

#endif
