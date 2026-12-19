/* Explicit unreached in-tree test doubles for table/f2/lock/release_batch */
#include "postgres.h"
#include "test/common/pgshim.h"

void sift_cache_create_context(void) { pgshim_unreached("sift_cache_create_context"); }
void sift_shm_create_context(void) { pgshim_unreached("sift_shm_create_context"); }
