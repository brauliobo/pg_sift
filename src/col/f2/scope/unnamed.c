/*
 * col/f2/scope/unnamed.c - the relations this backend wrote summaries of that no commit names yet (col/f2/scope/build_int.h). A write path holds one
 * relation from its write to the commit that names it or the release of its blocks, so a backend holds as many as the write paths it nests.
 */
#include "postgres.h"

#include "access/xact.h"

#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"

#include "col/f2/scope/build_int.h"

#define UNNAMED_MAX	4

static RelFileLocator unnamed[UNNAMED_MAX];
static int	nunnamed;

static int
unnamed_find(const RelFileLocator *loc)
{
	for (int i = 0; i < nunnamed; i++)
		if (RelFileLocatorEquals(unnamed[i], *loc))
			return i;
	return -1;
}

static void
unnamed_abort(void)
{
	for (int i = 0; i < nunnamed; i++)
		sift_fsm_note_orphans(&unnamed[i]);
	nunnamed = 0;
}

static void
unnamed_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT)
		unnamed_abort();
	nunnamed = 0;
}

static void
unnamed_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		unnamed_abort();
}

void
sift_f2s_unnamed_written(Relation rel)
{
	static bool registered;

	if (!registered)
	{
		sift_xact_callback(unnamed_xact_end, NULL);
		sift_subxact_callback(unnamed_subxact_end, NULL);
		registered = true;
	}
	sift_xact_touch();
	if (unnamed_find(&rel->rd_locator) >= 0)
		return;
	SIFT_INVARIANT(nunnamed < UNNAMED_MAX, "scope: summaries of %d relations unnamed at once", nunnamed + 1);
	unnamed[nunnamed++] = rel->rd_locator;
}

void
sift_f2s_unnamed_named(Relation rel)
{
	const int	i = unnamed_find(&rel->rd_locator);

	if (i >= 0)
		unnamed[i] = unnamed[--nunnamed];
}
