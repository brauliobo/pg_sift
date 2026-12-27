#include "postgres.h"
#include "utils/rel.h"
#include "core/pg/relcache.h"

void *
sift_pg_relation_cache(Relation rel)
{
	return rel->rd_amcache;
}

void
sift_pg_set_relation_cache(Relation rel, void *cache)
{
	rel->rd_amcache = cache;
}
