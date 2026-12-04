/*
 * test/unit/col/f2/scope/unnamed.c - the relations whose summaries no commit names yet (col/f2/scope/unnamed.c): an abort asks the orphan sweep for
 * each one still unnamed, a commit that names one keeps the others, and a summary written for another relation does not take the place of one.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/scope/unnamed.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

static XactCallback xact_cb;
static SubXactCallback subxact_cb;
static Oid	noted[8];
static int	nnoted;

void
sift_xact_callback(XactCallback fn, void *arg)
{
	xact_cb = fn;
}

void
sift_subxact_callback(SubXactCallback fn, void *arg)
{
	subxact_cb = fn;
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
	noted[nnoted++] = loc->relNumber;
}

static RelationData a = {.rd_locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 100}},
			b = {.rd_locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 200}};

/* Ends the transaction with event: the relations it asked the sweep for, in one number (a: 1, b: 2, both: 3) */
static int
end_xact(XactEvent event)
{
	int			got = 0;

	nnoted = 0;
	xact_cb(event, NULL);
	for (int i = 0; i < nnoted; i++)
		got |= noted[i] == 100 ? 1 : 2;
	return got;
}

int
main(void)
{
	sift_f2s_unnamed_written(&a);
	sift_f2s_unnamed_written(&b);
	sift_f2s_unnamed_named(&b);
	SIFT_CHECKF(end_xact(XACT_EVENT_ABORT) == 1, "an abort asks the sweep for a relation written before another one was named");

	sift_f2s_unnamed_written(&a);
	sift_f2s_unnamed_written(&b);
	SIFT_CHECKF(end_xact(XACT_EVENT_ABORT) == 3, "an abort asks the sweep for every relation unnamed");

	sift_f2s_unnamed_written(&a);
	sift_f2s_unnamed_written(&a);
	sift_f2s_unnamed_named(&a);
	SIFT_CHECKF(end_xact(XACT_EVENT_ABORT) == 0, "an abort after the commit that named the summaries asks for nothing");

	sift_f2s_unnamed_written(&b);
	SIFT_CHECKF(end_xact(XACT_EVENT_COMMIT) == 0 && end_xact(XACT_EVENT_ABORT) == 0, "a commit forgets the relations");

	sift_f2s_unnamed_written(&a);
	nnoted = 0;
	subxact_cb(SUBXACT_EVENT_ABORT_SUB, 2, 1, NULL);
	SIFT_CHECKF(nnoted == 1 && noted[0] == 100, "a subtransaction abort asks the sweep for the relation");
	return sift_check_summary();
}
