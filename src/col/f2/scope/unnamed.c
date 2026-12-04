/*
 * col/f2/scope/unnamed.c - the relations this backend wrote summaries of that no commit names yet (col/f2/scope/build_int.h). A write path holds one
 * relation from its write to the commit that names it or the release of its blocks, so a backend holds as many as the write paths it nests.
 */
#include "postgres.h"

#include "access/xact.h"

#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"

#include "col/f2/scope/build_int.h"

#define UNNAMED_MAX	8

typedef struct Unnamed
{
	RelFileLocator loc;
	SubTransactionId subid;		/* the subtransaction that wrote it, or the one a released savepoint handed it to */
} Unnamed;

static Unnamed unnamed[UNNAMED_MAX];
static int	nunnamed;

static int
unnamed_find(const RelFileLocator *loc, SubTransactionId subid)
{
	for (int i = 0; i < nunnamed; i++)
		if (RelFileLocatorEquals(unnamed[i].loc, *loc) && unnamed[i].subid == subid)
			return i;
	return -1;
}

static void
unnamed_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT)
		for (int i = 0; i < nunnamed; i++)
			sift_fsm_note_orphans(&unnamed[i].loc);
	nunnamed = 0;
}

/* A savepoint rolled back asks the sweep for the relations written in it; one released hands them to its parent, which may hold them already */
static void
unnamed_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	int			kept = 0;

	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	for (int i = 0; i < nunnamed; i++)
	{
		Unnamed		u = unnamed[i];

		if (u.subid == mySubid && event == SUBXACT_EVENT_ABORT_SUB)
		{
			sift_fsm_note_orphans(&u.loc);
			continue;
		}
		if (u.subid == mySubid)
		{
			u.subid = parentSubid;
			if (unnamed_find(&u.loc, parentSubid) >= 0)
				continue;
		}
		unnamed[kept++] = u;
	}
	nunnamed = kept;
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
	if (unnamed_find(&rel->rd_locator, GetCurrentSubTransactionId()) >= 0)
		return;
	SIFT_INVARIANT(nunnamed < UNNAMED_MAX, "scope: summaries of %d relations unnamed at once", nunnamed + 1);
	unnamed[nunnamed++] = (Unnamed) {rel->rd_locator, GetCurrentSubTransactionId()};
}

void
sift_f2s_unnamed_named(Relation rel)
{
	int			kept = 0;

	for (int i = 0; i < nunnamed; i++)
		if (!RelFileLocatorEquals(unnamed[i].loc, rel->rd_locator))
			unnamed[kept++] = unnamed[i];
	nunnamed = kept;
}
