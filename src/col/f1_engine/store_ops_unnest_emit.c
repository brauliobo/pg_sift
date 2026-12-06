/*
 * col/f1_engine/store_ops_unnest_emit.c - the pairs of (row, element) of the aggregate scan of a LATERAL unnest over Format 1 (f1_store_ops_unnest.c): the arithmetic and the PostgreSQL expressions over
 * the pairs, their emission to the groups, and the rows the leaves cannot hold, which are read from the heap row through the virtual row of the expressions of the run.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "agg/pg_exec.h"
#include "agg/unnest/pairs.h"
#include "col/f1_engine/store_ops_unnest.h"

void
sift_f1_unnest_emit_cells(UnRun *u, const SiftVec *ev, const uint64 *keep, const AggAcc *acc, uint32 m)
{
	sift_un_emit_cells(&u->em, ev, keep, acc, m);
}

/* the pairs of (row, element), obs keeping all m: a NaN of a pair in a column one of whose uses folds no NaN refuses the statement as the plain scan does */
void
sift_f1_unnest_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	sift_un_emit_pairs(&u->em, fact, elems, m);
}

/* the elements of an array of a row as columns: unnest(array) of a NULL or empty array has none */
static uint32
array_elems(UnRun *u, const UnStream *st, Datum d, SiftVec *ev)
{
	Datum	   *elems = NULL;
	bool	   *nulls = NULL;
	int			nel = 0;
	const size_t w = sift_gather_width(st->etype[0]);

	deconstruct_array(DatumGetArrayTypeP(d), st->el->type, st->typlen, st->typbyval, st->typalign, &elems, &nulls, &nel);
	ev[0] = (SiftVec) {.type = st->etype[0],.all_valid = false};
	ev[0].data = MemoryContextAllocAligned(u->bcx, Max((size_t) nel, 1) * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	ev[0].valid = palloc0(((nel + 63) / 64 + 1) * sizeof(uint64));
	for (int k = 0; k < nel; k++)
	{
		if (nulls[k])
			continue;
		ev[0].valid[k >> 6] |= UINT64CONST(1) << (k & 63);
		if (st->etype[0] == SVEC_STRVIEW)
		{
			struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(elems[k]));

			((SiftStrView *) ev[0].data)[k] = sift_vstr_make(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
		}
		else
			((int64 *) ev[0].data)[k] = st->el->type == INT2OID ? DatumGetInt16(elems[k]) : st->el->type == INT4OID ? DatumGetInt32(elems[k]) : DatumGetInt64(elems[k]);
	}
	return (uint32) nel;
}

/* late[k]: the error of the cast of member k (NULL: none) */
static void
sift_f1_unnest_emit_row(UnRun *u, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late)
{
	if (u->x->elem.left && sift_unnest_count_bits(keep, 0, nel) == 0)
	{
		u->pidx[0] = row;
		u->eidx[0] = SIFT_GATHER_NONE;
		sift_un_emit_pairs(&u->em, fact, ev, 1);
		return;
	}
	(void) sift_un_emit_chunk(&u->em, fact, ev, keep, nel, row, late);
}

/* ---- the row of the heap ---- */

void
sift_f1_unnest_heap_open(UnRun *u, Relation heap)
{
	MemoryContext old;

	u->estate = CreateExecutorState();
	old = MemoryContextSwitchTo(u->estate->es_query_cxt);
	u->econtext = sift_agg_exec_context(u->spec);
	MemoryContextSwitchTo(old);
	u->heap_slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsVirtual);
	u->heap_slot->tts_tableOid = RelationGetRelid(heap);
}

void
sift_f1_unnest_heap_close(UnRun *u)
{
	ExecDropSingleTupleTableSlot(u->heap_slot);
	FreeExprContext(u->econtext, true);
	FreeExecutorState(u->estate);
}

/* a column of the table the virtual row holds; a system column (ctid, tableoid) is the address of the row and its table, which the virtual row has without a read */
void
sift_f1_unnest_heap_att(UnRun *u, AttrNumber att)
{
	if (att > 0)
		u->heap_atts = list_append_unique_int(u->heap_atts, att);
}

/* the expression over the columns of the heap row, prepared for the virtual row sift_f1_unnest_heap_load makes */
ExprState *
sift_f1_unnest_heap_expr(UnRun *u, Expr *e)
{
	MemoryContext old = MemoryContextSwitchTo(u->estate->es_query_cxt);
	ExprState  *state = ExecPrepareExpr(e, u->estate);

	MemoryContextSwitchTo(old);
	foreach_ptr(Var, v, pull_var_clause((Node *) e, 0))
		sift_f1_unnest_heap_att(u, v->varattno);
	return state;
}

/* the clauses of the WHERE the node prepared (SiftAggExec.heap_qual), a qual of the virtual row sift_f1_unnest_heap_load makes of the columns they read */
ExprState *
sift_f1_unnest_heap_qual(UnRun *u)
{
	foreach_ptr(Var, v, pull_var_clause((Node *) u->x->heap_where, 0))
		sift_f1_unnest_heap_att(u, v->varattno);
	return u->spec->exec->heap_qual;
}

bool
sift_f1_unnest_heap_load(UnRun *u, uint64 tag)
{
	TupleTableSlot *slot = u->heap_slot;
	const int	n = list_length(u->heap_atts);
	bool		found;

	for (int i = 0; i < n; i++)
		u->hatt[i] = (AttrNumber) list_nth_int(u->heap_atts, i);
	found = u->src->fetch(u->src, tag, u->hatt, n, u->hval, u->hnull);
	SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when it is read from the heap");
	u->stats->heap_reread_rows++;
	u->stats->grans_reread += sift_f1_source_units(u->src) != u->reread_unit;
	u->reread_unit = sift_f1_source_units(u->src);
	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
	for (int i = 0; i < n; i++)
	{
		slot->tts_values[u->hatt[i] - 1] = u->hval[i];
		slot->tts_isnull[u->hatt[i] - 1] = u->hnull[i];
	}
	ExecStoreVirtualTuple(slot);
	ItemPointerSet(&slot->tts_tid, (BlockNumber) (tag >> 16), (OffsetNumber) (tag & 0xFFFF));
	u->econtext->ecxt_scantuple = slot;
	ResetExprContext(u->econtext);
	return u->hqual == NULL || ExecQual(u->hqual, u->econtext);
}

uint32
sift_f1_unnest_heap_elems(UnRun *u, int s, SiftVec *ev, ErrorData **err)
{
	const UnStream *st = &u->st[s];
	bool		isnull;
	const Datum d = st->arr != NULL ? ExecEvalExprSwitchContext(st->arr, u->econtext, &isnull) : slot_getattr(u->heap_slot, st->heap_att, &isnull);

	if (isnull)
		return 0;
	return st->rec != NULL ? sift_agg_recfn_call(st->rec, d, u->bcx, ev, err) : array_elems(u, st, d, ev);
}

void
sift_f1_unnest_emit_late_row(UnRun *u, const SiftVec *ev, uint32 row, ErrorData *err, SiftUnFnAt at)
{
	sift_un_emit_late_row(&u->em, u->fv, ev, row, NULL, err, at);
}

/* the row loaded: the array of its heap row taken apart as the function does, NULL and empty arrays included, errors included */
void
sift_f1_unnest_emit_loaded_row(UnRun *u, uint32 row)
{
	MemoryContext old = MemoryContextSwitchTo(u->bcx);
	SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
	const uint64 *keep;
	ErrorData **late;
	ErrorData  *err = NULL;
	uint32		nel;

	for (int c = 0; c < u->nel; c++)
		ev[c].type = u->st[0].etype[c];
	nel = sift_f1_unnest_heap_elems(u, 0, ev, sift_un_fn_late(u->x) ? &err : NULL);
	if (err != NULL)
		sift_f1_unnest_emit_late_row(u, ev, row, err, u->x->elem.semi ? SIFT_UN_FN_EXISTS : SIFT_UN_FN_JOIN);
	else
	{
		keep = sift_agg_late_keep(u->probe, u->eev, u->st[0].rec, u->econtext, u->bcx, ev, nel, &late);
		sift_f1_unnest_emit_row(u, u->fv, ev, keep, nel, row, late);
	}
	MemoryContextSwitchTo(old);
}

void
sift_f1_unnest_emit_heap_row(UnRun *u, const SiftAggBatch *b, uint32 row)
{
	MemoryContextReset(u->bcx);
	if (sift_f1_unnest_heap_load(u, b->tag[row]))
		sift_f1_unnest_emit_loaded_row(u, row);
}
