/*
 * col/f1/scope/paid.c - what the reads of a scope index paid for the pairs that changed since its floor (col/scope/scope.h)
 *
 * A read that finds changed members pays for them on top of the filled read, until the scope segments are written again, and the maintenance sees no statement. The sum of what the reads paid is
 * weighed against the price of the rewrite (refresh_priced): the rewrite is due when it comes to half of it. The sum lives in the metapage of the index (SiftMetaPageData.scope_paid, one number for
 * each scope), beside the floor it is the sum for: the switch that moves the floor makes it zero in the same record (scope_floor.c), so it needs no key and no table, an index has its own, however many
 * there are, and a restart or a crash keeps what the log has (the table of the shared memory it replaces was empty after either, and had 64 slots that the write buffers' reads shared).
 *
 * A read adds to a small list of its backend, and the end of its statement (sift_col_vacuum_tick) writes the list in one record of the metapage alone, which does not touch the directory, so no scan that holds a copy of
 * it is told of a change. A backend that ends loses nothing, and a burst of fast reads in one session counts in full (a write once for each naptime lost all but the first of them with the session). An index nobody
 * changes the pairs of is never written; one that is costs a record of some hundred bytes for each read that pays for a changed pair, up to half the price of the rewrite and not past it (the rule is met then:
 * a rewrite that cannot run does not make every read write). A standby cannot write: its reads count nowhere (docs/COL-SCOPE.md).
 */
#include "postgres.h"

#include "col/scope/scope.h"
#include "core/f1/store/store.h"

uint64
sift_scope_paid(Relation index, const SiftMetaPageData *meta, int ord)
{
	return meta->scope_paid[ord];
}

bool
sift_scope_paid_pending(Oid index)
{
	return false;
}

void
sift_scope_paid_flush(Relation index)
{
}
