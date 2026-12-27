#ifndef SIFT_CORE_PG_RELCACHE_H
#define SIFT_CORE_PG_RELCACHE_H

#include "utils/relcache.h"
extern void *sift_pg_relation_cache(Relation rel);
extern void sift_pg_set_relation_cache(Relation rel, void *cache);

#endif
