/*
 * col/f2/part/preferred.c - the extents the next part writes of this backend take their blocks from before the allocator is asked (col/f2/part/format.h).
 */
#include "core/host.h"

#include "access/xact.h"

#include "col/f2/part/format.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"

/* The extents the next writes of this backend take their blocks from before the allocator is asked (sift_part_prefer_extents): of one relation file, for the length of the move that asked; the first of them is the one taken from, the memory of the rest stays the transaction's */
static SiftExtent *preferred = NULL;
static int	npreferred = 0;
static RelFileLocator preferred_locator;
static bool preferred_callback_registered;

static void
preferred_clear(void)
{
	preferred = NULL;
	npreferred = 0;
}

bool
sift_part_preferred_of(Relation rel)
{
	return npreferred > 0 && RelFileLocatorEquals(preferred_locator, rel->rd_locator);
}

/* The extents live in the memory of the transaction that took them: at its end, or at the abort of the subtransaction that was running the move, they are gone whatever the move did */
static void
preferred_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT)
		preferred_clear();
}

static void
preferred_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		preferred_clear();
}

void
sift_part_prefer_extents(Relation rel, const SiftExtent *ext, int n)
{
	sift_xact_touch();
	if (!preferred_callback_registered)
	{
		sift_xact_callback(preferred_xact_end, NULL);
		sift_subxact_callback(preferred_subxact_end, NULL);
		preferred_callback_registered = true;
	}
	preferred = MemoryContextAlloc(TopTransactionContext, Max(n, 1) * sizeof(SiftExtent));
	memcpy(preferred, ext, n * sizeof(SiftExtent));
	npreferred = n;
	preferred_locator = rel->rd_locator;
}

void
sift_part_discard_preferred(const RelFileLocator *locator)
{
	if (npreferred > 0 && RelFileLocatorEquals(preferred_locator, *locator))
		preferred_clear();
}

void
sift_part_release_preferred(Relation rel)
{
	if (sift_part_preferred_of(rel))
	{
		SiftExtent *held = preferred;
		int			n = npreferred;

		preferred_clear();
		sift_fsm_release(rel, held, n, InvalidFullTransactionId);
	}
}

/* Blocks of the preferred extents for up to want blocks: the rest of an extent that is not all used stays preferred; returns the extents written */
int
sift_part_take_preferred(Relation rel, uint64 *want, uint64 chunk, SiftExtent *out)
{
	int			n = 0;

	while (*want > 0 && sift_part_preferred_of(rel))
	{
		uint64		take = Min(Min((uint64) preferred[0].nblocks, *want), chunk);

		out[n++] = (SiftExtent) {preferred[0].start, (uint32) take};
		*want -= take;
		preferred[0].start += take;
		preferred[0].nblocks -= take;
		if (preferred[0].nblocks == 0)
		{
			preferred++;
			if (--npreferred == 0)
				preferred = NULL;
		}
	}
	return n;
}

bool
sift_part_take_preferred_page(Relation rel, BlockNumber *blk)
{
	uint64		want = 1;
	SiftExtent	one;

	if (!sift_part_preferred_of(rel) || sift_part_take_preferred(rel, &want, 1, &one) == 0)
		return false;
	*blk = one.start;
	return true;
}
