/*
 * agg/star/first_row.c - the fact rows PostgreSQL's plan reads when a dimension has no row (agg/star/first_row.h).
 */
#include "postgres.h"

#include "access/tableam.h"
#include "miscadmin.h"

#include "agg/star/first_row.h"
#include "core/compat.h"

/*
 * As a sequential scan under a hash join: the rows of the table in its order, each tested by the quals, up to the first they keep. The quals are compiled for the scan slot of the node, whose
 * kind tells the evaluator how to read its columns: each row is copied into a slot of that kind
 */
static void
read_first(SiftAggFirstRow *f, const List *quals)
{
	EState	   *estate = f->ps->state;
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	ExprContext *econtext = CreateExprContext(estate);
	TupleTableSlot *slot = table_slot_create(f->heap, NULL);
	TupleTableSlot *row = MakeSingleTupleTableSlot(RelationGetDescr(f->heap), f->ps->scanops != NULL ? f->ps->scanops : &TTSOpsVirtual);
	TableScanDesc scan = sift_table_beginscan(f->heap, estate->es_snapshot, 0, NULL);

	if (f->qual == NULL)
		f->qual = ExecInitQual(unconstify(List *, quals), f->ps);
	MemoryContextSwitchTo(old);
	econtext->ecxt_scantuple = row;
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		CHECK_FOR_INTERRUPTS();
		ResetExprContext(econtext);
		ExecCopySlot(row, slot);
		if (ExecQual(f->qual, econtext))
			break;
	}
	table_endscan(scan);
	ExecDropSingleTupleTableSlot(row);
	ExecDropSingleTupleTableSlot(slot);
	FreeExprContext(econtext, true);
}

SiftStarOpen
sift_agg_first_row_open(const SiftAggExt *x, SiftAggFirstRow *f)
{
	if (x->empty_reads == SAGG_EMPTY_ALL)
		return SSO_SCAN;
	if (x->empty_reads == SAGG_EMPTY_FIRST)
		read_first(f, x->first_quals);
	return SSO_EMPTY;
}
