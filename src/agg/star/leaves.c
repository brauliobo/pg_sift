/*
 * agg/star/leaves.c - the rows of a dimension of a star join read from the leaves of a sift_col index of its table (agg/star/leaves.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/sysattr.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/relcache.h"

#include "agg/datum.h"
#include "agg/star/leaves.h"
#include "agg/scan_src.h"
#include "agg/vexpr.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

struct SiftAggDimLeaves
{
	Oid			indexoid;
	EState	   *estate;
	SiftAggInput in;
	AttrNumber	att[SIFT_AGG_MAX_COLS];	/* the attribute of the table each column of the input holds */
	Relation	index;			/* open while a read is: NULL between reads */
	SiftAggSource *src;
	SiftAggBatch b;
	int			row;			/* the next row of b */
	bool		done;
	TupleTableSlot *scan;		/* the row of the table, of the columns the plan reads */
	TupleTableSlot *out;
	ExprContext *econtext;
	ExprState  *qual;
	ProjectionInfo *proj;
	MemoryContext rowcx;
	uint64		reads;
};

/*
 * What the plan of a dimension reads: the tuple of its scan (the row of the table, or the tuple of the index of an index only scan, whose attributes are the columns of that index) and
 * the conditions on it, and the index whose leaves may give it (InvalidOid: any index of the table)
 */
typedef struct DimScan
{
	Index		varno;
	TupleDesc	desc;
	List	   *quals;
	List	   *tlist;
	Oid			indexoid;
} DimScan;

static bool
dim_scan(PlanState *ps, DimScan *ds)
{
	const Scan *scan = (const Scan *) ps->plan;

	*ds = (DimScan) {.varno = scan->scanrelid,.quals = scan->plan.qual,.tlist = scan->plan.targetlist};
	if (IsA(ps, SeqScanState))
		ds->desc = RelationGetDescr(((ScanState *) ps)->ss_currentRelation);
	else if (IsA(ps, IndexOnlyScanState))
	{
		const IndexOnlyScan *ios = (const IndexOnlyScan *) scan;

		if (ios->indexqual != NIL || ios->indexorderby != NIL || sift_store_ops_for_oid(ios->indexid, false) == NULL)
			return false;
		ds->varno = INDEX_VAR;
		ds->desc = ExecTypeFromTL(ios->indextlist);
		ds->indexoid = ios->indexid;
	}
	else
		return false;
	return !contain_subplans((Node *) ds->tlist) && !contain_subplans((Node *) ds->quals);
}

/* the attributes of the tuple of the scan the plan reads; NULL when it reads a system column or the whole row */
static Bitmapset *
scan_atts(const DimScan *ds)
{
	Bitmapset  *atts = NULL;

	pull_varattnos((Node *) ds->tlist, ds->varno, &atts);
	pull_varattnos((Node *) ds->quals, ds->varno, &atts);
	return atts != NULL && bms_next_member(atts, -1) > -FirstLowInvalidHeapAttributeNumber ? atts : NULL;
}

/* the input of the index that holds every attribute of atts as its values, into l; false when it holds one of them not */
static bool
index_holds(SiftAggDimLeaves *l, const DimScan *ds, Relation index, const Bitmapset *atts)
{
	int			x = -1;

	if (!index->rd_index->indisvalid || RelationGetIndexPredicate(index) != NIL)
		return false;
	sift_agg_input_init_rel(&l->in, index);
	while ((x = bms_next_member(atts, x)) >= 0)
	{
		const AttrNumber at = (AttrNumber) (x + FirstLowInvalidHeapAttributeNumber),
					att = OidIsValid(ds->indexoid) ? index->rd_index->indkey.values[at - 1] : at;
		const Form_pg_attribute a = TupleDescAttr(ds->desc, at - 1);
		const int	slot = att > 0 ? sift_agg_input_add_value(&l->in, makeVar(1, att, a->atttypid, a->atttypmod, a->attcollation, 0)) : -1;

		if (slot < 0)
			return false;
		l->att[slot] = at;
	}
	return true;
}

/* the index of the scan, or the first index of the table, of a format whose batches hold every attribute of atts */
static bool
pick_index(SiftAggDimLeaves *l, const DimScan *ds, Relation heap, const Bitmapset *atts)
{
	foreach_oid(oid, OidIsValid(ds->indexoid) ? list_make1_oid(ds->indexoid) : RelationGetIndexList(heap))
	{
		Relation	index;
		bool		holds;

		if (sift_store_ops_for_oid(oid, false) == NULL)
			continue;
		index = index_open(oid, AccessShareLock);
		holds = index_holds(l, ds, index, atts);
		index_close(index, AccessShareLock);
		if (holds)
		{
			l->indexoid = oid;
			return true;
		}
	}
	return false;
}

SiftAggDimLeaves *
sift_agg_dim_leaves(PlanState *ps, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftAggDimLeaves *l = palloc0(sizeof(SiftAggDimLeaves));
	DimScan		ds;
	Bitmapset  *atts;

	if (!dim_scan(ps, &ds) || (atts = scan_atts(&ds)) == NULL || !pick_index(l, &ds, ((ScanState *) ps)->ss_currentRelation, atts))
	{
		pfree(l);
		MemoryContextSwitchTo(old);
		return NULL;
	}
	l->estate = ps->state;
	sift_agg_input_bind(&l->in, l->estate);
	l->scan = MakeSingleTupleTableSlot(CreateTupleDescCopy(ds.desc), &TTSOpsVirtual);
	l->out = MakeSingleTupleTableSlot(ExecTypeFromTL(ds.tlist), &TTSOpsVirtual);
	l->econtext = CreateExprContext(l->estate);
	l->econtext->ecxt_scantuple = l->scan;
	l->qual = ExecInitQual(ds.quals, NULL);
	l->proj = ExecBuildProjectionInfo(ds.tlist, l->econtext, l->out, NULL, l->scan->tts_tupleDescriptor);
	l->rowcx = sift_mem_allocset_create(cx, "sift agg star leaf row");
	MemoryContextSwitchTo(old);
	return l;
}

/* the next batch of the source, opened on the first call; false at the end */
static bool
next_batch(SiftAggDimLeaves *l)
{
	if (l->done)
		return false;
	if (l->src == NULL)
	{
		l->index = index_open(l->indexoid, AccessShareLock);
		sift_agg_source_enter(l->index, false, l->estate->es_snapshot);
		l->src = sift_agg_rel_open(l->estate, &l->in, NULL, false);
	}
	l->row = 0;
	l->done = !l->src->next(l->src, &l->b);
	l->reads += !l->done;
	return !l->done;
}

/* row r of the batch as the tuple of the table */
static void
fill_row(SiftAggDimLeaves *l, uint16 r)
{
	TupleTableSlot *s = l->scan;
	MemoryContext old = MemoryContextSwitchTo(l->rowcx);

	ExecClearTuple(s);
	memset(s->tts_isnull, true, s->tts_tupleDescriptor->natts * sizeof(bool));
	for (int c = 0; c < l->in.ncols; c++)
	{
		if (l->b.raises != NULL && l->b.raises[c] != NULL && ((l->b.raises[c][r >> 6] >> (r & 63)) & 1))
			l->src->raise(l->src, c, l->b.tag[r]);
		s->tts_values[l->att[c] - 1] = sift_agg_vec_datum(&l->b.col[c], r, l->in.col[c].typid, l->in.col[c].scale, &s->tts_isnull[l->att[c] - 1]);
	}
	ExecStoreVirtualTuple(s);
	MemoryContextSwitchTo(old);
}

TupleTableSlot *
sift_agg_dim_leaves_next(SiftAggDimLeaves *l)
{
	for (;;)
	{
		uint16		r;

		if (l->src == NULL || l->row >= l->b.n)
		{
			if (!next_batch(l))
				return NULL;
			continue;
		}
		r = (uint16) l->row++;
		if (l->b.mask != NULL && !((l->b.mask[r >> 6] >> (r & 63)) & 1))
			continue;
		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(l->rowcx);
		ResetExprContext(l->econtext);
		fill_row(l, r);
		if (l->qual == NULL || ExecQual(l->qual, l->econtext))
			return ExecProject(l->proj);
	}
}

void
sift_agg_dim_leaves_close(SiftAggDimLeaves *l)
{
	if (l->src != NULL)
	{
		l->src->close(l->src);
		index_close(l->index, AccessShareLock);
	}
	l->src = NULL;
	l->index = NULL;
	l->done = false;
	l->row = 0;
	l->b.n = 0;
}

uint64
sift_agg_dim_leaves_reads(const SiftAggDimLeaves *l)
{
	return l->reads;
}
