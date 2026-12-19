/* Explicit unreached in-tree test doubles for table/f2/lock/touched */
#include "postgres.h"
#include "test/common/pgshim.h"

void sift_shm_create_context(void) { pgshim_unreached("sift_shm_create_context"); }
