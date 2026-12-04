/*
 * core/f2/walk.c - the bound of a walk down a chain of pages past SIFT_WALK_EAGER pages (core/f2/walk.h).
 */
#include "core/host.h"

#include "core/extlock.h"
#include "core/f2/walk.h"
#include "core/page_io.h"

void
sift_walk_grow(SiftWalk *w, BlockNumber blk)
{
	w->bound = Max((uint64) sift_main_nblocks(w->rel), SIFT_WALK_EAGER);
	if (w->steps > w->bound)
		SIFT_CORRUPT(w->rel, "Block %u: %s has more pages than the index has blocks (%llu), a link loops back.", blk, w->what, (unsigned long long) w->bound);
}
