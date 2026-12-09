/*
 * test/unit/col/f2/scope/unnamed.c - the relations whose summaries no commit names yet (col/f2/scope/unnamed.c): an abort asks the orphan sweep for
 * each one still unnamed, a commit that names one keeps the others, and a summary written for another relation does not take the place of one. A savepoint rolled back asks for the relations written in it and keeps
 * those of the outer transaction; one released hands its relations to its parent.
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
static SubTransactionId cur_subid = TopSubTransactionId;

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return cur_subid;
}

int
sift_xact_callback(XactCallback fn, void *arg)
{
	xact_cb = fn;
	return 0;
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

/* Ends subtransaction sub, a child of parent, with event: the relations it asked the sweep for, as end_xact tells them */
static int
end_sub(SubXactEvent event, SubTransactionId sub, SubTransactionId parent)
{
	int			got = 0;

	nnoted = 0;
	subxact_cb(event, sub, parent, NULL);
	cur_subid = parent;
	for (int i = 0; i < nnoted; i++)
		got |= noted[i] == 100 ? 1 : 2;
	return got;
}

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

	cur_subid = 2;
	sift_f2s_unnamed_written(&a);
	SIFT_CHECKF(end_sub(SUBXACT_EVENT_ABORT_SUB, 2, 1) == 1, "a subtransaction abort asks the sweep for the relation");
	SIFT_CHECKF(end_xact(XACT_EVENT_COMMIT) == 0, "the relation of an aborted subtransaction is not the outer one's");

	sift_f2s_unnamed_written(&a);
	cur_subid = 2;
	sift_f2s_unnamed_written(&b);
	SIFT_CHECKF(end_sub(SUBXACT_EVENT_ABORT_SUB, 2, 1) == 2, "a savepoint rolled back asks the sweep for the relation it wrote, not the outer one");
	SIFT_CHECKF(end_xact(XACT_EVENT_ABORT) == 1, "the outer relation stays unnamed after a savepoint rolled back");

	sift_f2s_unnamed_written(&a);
	cur_subid = 2;
	sift_f2s_unnamed_written(&a);
	SIFT_CHECKF(end_sub(SUBXACT_EVENT_ABORT_SUB, 2, 1) == 1, "a savepoint that wrote the outer relation again asks the sweep for it");
	SIFT_CHECKF(end_xact(XACT_EVENT_ABORT) == 1, "and the outer write stays unnamed");

	cur_subid = 2;
	sift_f2s_unnamed_written(&b);
	SIFT_CHECKF(end_sub(SUBXACT_EVENT_COMMIT_SUB, 2, 1) == 0, "a savepoint released asks for nothing");
	cur_subid = 3;
	SIFT_CHECKF(end_sub(SUBXACT_EVENT_ABORT_SUB, 3, 1) == 0, "a sibling savepoint rolled back does not take the relation a released one wrote");
	SIFT_CHECKF(end_xact(XACT_EVENT_ABORT) == 2, "the relation of a released savepoint is the outer transaction's");
	return sift_check_summary();
}
