#include "postgres/ffi.h"
#include "access/parallel.h"

int sift_pg_tranche_new(const char *name) { return sift_tranche_new(name); }
void sift_pg_tranche_register(int tranche, const char *name) { sift_tranche_register(tranche, name); }

bool sift_pg_is_parallel_worker(void) { return IsParallelWorker(); }
