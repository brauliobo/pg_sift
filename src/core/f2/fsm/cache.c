/*
 * core/f2/fsm/cache.c - the free blocks a backend holds for a relation file go with the file (core/f2/fsm/fsm.h).
 */
#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/int.h"

/* MEM[MEM-CORE-08]: backend BSS FSM extent cache (fixed small ring; COW clean idle) */
void
sift_fsm_cache_discard_rel(Relation rel)
{
	const RelFileLocator *loc = &rel->rd_locator;

	sift_part_discard_preferred(loc);
	sift_fsm_chain_memo_forget(loc);
	sift_fsm_swept_clean_forget(loc);
	sift_fsm_meta_pool_forget(loc);
}
