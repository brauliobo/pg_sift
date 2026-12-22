/*
 * col/f2/agg/unnest/emit.c - the pairs of (row, element) of the aggregate scan of a LATERAL unnest (col/f2/agg/unnest/run.c): the arithmetic and the PostgreSQL expressions over the pairs, their emission
 * to the groups, and the rows the index cannot hold, which are read from the heap.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"

#include "col/f2/agg/unnest/int.h"

/* the pairs of (row, element) into the vectors of the pairs, and on to the groups: pidx[i] names the row of fact and eidx[i] the element of elems of pair i (SIFT_GATHER_NONE: a NULL one) */
void
sift_f2_unnest_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	if (elems != NULL && elems[0].type == SVEC_DICT32 && sift_f2_unnest_dict_emit_pairs(u, fact, elems, m))
		return;
	if (u->parent_match_mask != 0)
	{
		SiftAggPipe *p = u->pipe;

		p->pre_mask = u->parent_match_mask;
		for (uint32 pm = u->parent_match_mask; pm != 0; pm &= pm - 1)
		{
			const int	d = __builtin_ctz(pm);
			const uint32 *src = u->parent_match[d];
			uint32	   *dst = u->parent_match_out[d];

			for (uint32 i = 0; i < m; i++)
				dst[i] = src[u->pidx[i]];
			p->pre_match[d] = dst;
		}
		sift_un_emit_pairs(&u->em, fact, elems, m);
		p->pre_mask = 0;
		return;
	}
	sift_un_emit_pairs(&u->em, fact, elems, m);
}

/* the next elements of the array the iterator reads, at most SIFT_VEC_LEN, as columns in cx: unnest(array) of a NULL or empty array has none */
static uint32
array_elems(const UnStream *st, ArrayIterator it, SiftVec *ev, MemoryContext cx)
{
	const size_t w = sift_gather_width(st->etype[0]);
	uint32		k = 0;
	Datum		d;
	bool		isnull;

	ev[0] = (SiftVec) {.type = st->etype[0],.all_valid = false};
	ev[0].data = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	ev[0].valid = MemoryContextAllocZero(cx, (SIFT_VEC_WORDS + 1) * sizeof(uint64));
	for (; k < SIFT_VEC_LEN && array_iterate(it, &d, &isnull); k++)
	{
		if (isnull)
			continue;
		ev[0].valid[k >> 6] |= UINT64CONST(1) << (k & 63);
		if (st->etype[0] == SVEC_STRVIEW)
		{
			struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));

			((SiftStrView *) ev[0].data)[k] = sift_vstr_make(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
		}
		else
			((int64 *) ev[0].data)[k] = st->el->type == INT2OID ? DatumGetInt16(d) : st->el->type == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
	}
	return k;
}

/* the pairs of the elements of a chunk of a row in ev: those the bitmap keeps (NULL: all); late[k]: the error of the cast of member k (NULL: none); returns how many it keeps */
static uint32
emit_chunk(UnRun *u, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late)
{
	return sift_un_emit_chunk_batched(&u->hb, &u->em, fact, ev, keep, nel, row, late);
}

/* read p of row from its heap row: member column p, then (p - ncols) the value of a key whose cast raised in the batch, which raises */
static void
heap_read(UnRun *u, int p, uint32 row)
{
	if (p < u->ncols)
		sift_f2_unnest_member_heap_col(u, p, row);
	else if ((u->raised[row >> 6] >> (row & 63)) & 1)
		sift_f2_unnest_json_raise_col(u, p - u->ncols, row);
}

/* the members of row r of the batch from its heap row, and the value of a key whose cast raised in the batch raises */
static void
heap_row_reads(UnRun *u, uint32 row)
{
	for (int p = 0; p < 2 * u->ncols; p++)
		heap_read(u, p, row);
}

/*
 * the same, the data exception of each read held for its column (made in the context of the call), for the row to raise in the join as sift_un_late_row_gate says: NULL when no read raised, else
 * [ncols + 1] the first error of each column (NULL: none), and at [ncols] NULL for the function of the row
 */
static ErrorData **
held_row_reads(UnRun *u, uint32 row)
{
	ErrorData **read = palloc0((u->ncols + 1) * sizeof(ErrorData *));
	bool		any = false;

	for (int p = 0; p < 2 * u->ncols; p++)
	{
		if (read[p % u->ncols] != NULL)
			continue;
		SIFT_PG_TRY_QUIET();
		{
			heap_read(u, p, row);
		}
		SIFT_PG_CATCH_QUIET();
		{
			if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
				PG_RE_THROW();
			read[p % u->ncols] = CopyErrorData();
			any = true;
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
	}
	return any ? read : NULL;
}

/*
 * the row of the heap at tid is read, and the quals of the table as the statement has them hold of it: the node prepared them for its virtual scan slot, so they read a virtual copy
 * of the row
 */
static bool
heap_row_kept(UnRun *u, uint64 tid)
{
	const bool	found = sift_agg_vet_fetch(&u->vet, tid);

	SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its array is read");
	u->stats->heap_reread_rows++;
	u->stats->grans_reread += sift_f2_pull_stats(u->pull)->granules_read != u->reread_gran;
	u->reread_gran = sift_f2_pull_stats(u->pull)->granules_read;
	if (u->econtext != NULL)
	{
		u->econtext->ecxt_scantuple = ExecCopySlot(u->hrow, u->vet.slot);
		/* ExecCopySlot leaves system attributes unset; hqual may test ctid. */
		u->hrow->tts_tid = u->vet.slot->tts_tid;
		ResetExprContext(u->econtext);
	}
	return u->hqual == NULL || ExecQual(u->hqual, u->econtext);
}

/* the elements of an array of the row read from the heap as the function gives them, a chunk at a time (heap_next), NULL and empty arrays included, errors included */
typedef struct HeapElems
{
	const UnStream *st;			/* the stream of the array */
	ArrayIterator it;			/* an array; NULL: the rows of the function of st->rec */
	bool		done;
} HeapElems;

static void
heap_open(UnRun *u, int s, HeapElems *h, ErrorData **err)
{
	const UnStream *st = &u->st[s];
	bool		isnull;
	const Datum d = st->arr != NULL ? ExecEvalExprSwitchContext(st->arr, u->econtext, &isnull) : slot_getattr(u->vet.slot, st->heap_att, &isnull);
	ArrayMetaState meta = {.element_type = st->el->type,.typlen = st->typlen,.typbyval = st->typbyval,.typalign = st->typalign};

	*h = (HeapElems) {.st = st,.done = isnull};
	if (isnull)
		return;
	if (st->rec != NULL)
		sift_agg_recfn_open(st->rec, d, u->rmt.root_cx, err);
	else
		h->it = array_create_iterator(DatumGetArrayTypeP(d), 0, &meta);
}

/* the next chunk of the elements, in ev in u->ccx, which the chunk before is reset from: how many, 0 at the end */
static uint32
heap_next(UnRun *u, HeapElems *h, SiftVec *ev)
{
	uint32		n;

	sift_mem_used(&u->rmt);
	MemoryContextReset(u->ccx);
	CHECK_FOR_INTERRUPTS();
	if (h->done)
		return 0;
	n = h->st->rec != NULL ? sift_agg_recfn_next(h->st->rec, u->ccx, ev, SIFT_VEC_LEN) : array_elems(h->st, h->it, ev, u->ccx);
	h->done = n < SIFT_VEC_LEN;
	return n;
}

/* the row whose function raised err where at says, and whose reads raised read: one pair with no element, which raises as sift_un_late_fn_gate says */
static void
emit_late_row(UnRun *u, const SiftVec *fact, const SiftVec *ev, uint32 row, ErrorData *const *read, ErrorData *err, SiftUnFnAt at)
{
	sift_un_pair_buf_flush(&u->hb, &u->em, fact);
	sift_un_emit_late_row(&u->em, fact, ev, row, read, err, at);
}

/* the pairs of the chunk a row whose read raised would make: the elements the quals of the element keep, and the members whose cast raised */
static uint32
chunk_kept(const uint64 *keep, ErrorData *const *late, uint32 nel)
{
	uint32		n = 0;

	for (uint32 k = 0; k < nel; k++)
		n += (late != NULL && late[k] != NULL) || keep == NULL || ((keep[k >> 6] >> (k & 63)) & 1);
	return n;
}

/*
 * the elements of the heap row the quals of the table keep, a chunk at a time into ev: their pairs (count: only how many the row would make, chunk_kept) in *kept. false when its function
 * raised, which its pair raises with the errors of its reads (read)
 */
static bool
heap_chunks(UnRun *u, const SiftVec *fact, uint32 row, ErrorData *const *read, bool count, SiftVec *ev, uint32 *kept)
{
	HeapElems	h;
	uint32		nel;
	ErrorData  *err = NULL;
	MemoryContext old;

	*kept = 0;
	for (int c = 0; c < u->nel; c++)
		ev[c].type = u->st[0].etype[c];
	heap_open(u, 0, &h, u->stream_rejected != NULL || sift_un_fn_late(u->x) ? &err : NULL);
	if (err != NULL)
	{
		/* The ordinary arm order decides which input error is reported. */
		if (u->stream_rejected != NULL)
		{
			*u->stream_rejected = true;
			FreeErrorData(err);
			return false;
		}
		emit_late_row(u, fact, ev, row, read, err, u->x->elem.semi ? SIFT_UN_FN_EXISTS : SIFT_UN_FN_JOIN);
		return false;
	}
	old = MemoryContextSwitchTo(u->ccx);
	while ((nel = heap_next(u, &h, ev)) > 0)
	{
		ErrorData **late;
		const uint64 *keep = sift_agg_late_keep(u->probe, u->eev, u->st[0].rec, u->econtext, u->ccx, ev, nel, &late);

		*kept += count ? chunk_kept(keep, late, nel) : emit_chunk(u, fact, ev, keep, nel, row, late);
	}
	MemoryContextSwitchTo(old);
	return true;
}

/* the pairs of the heap row: those of its elements, else one with no element for a LEFT lateral */
static void
heap_emit(UnRun *u, const SiftVec *fact, uint32 row)
{
	SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
	uint32		kept;

	if (heap_chunks(u, fact, row, NULL, false, ev, &kept) && u->x->elem.left && kept == 0)
		sift_un_pair_buf_push(&u->hb, &u->em, fact, NULL, row, SIFT_GATHER_NONE);
}

/* a heap row: whole, the row is its one pair with no element (a row of tests) */
typedef struct HeapRow
{
	UnRun	   *u;
	const SiftVec *fact;
	uint32		row;
	ErrorData  *const *read;
	bool		whole;
} HeapRow;

/* the heap row makes a pair: it is one, or an element the quals of the element keep, a member whose cast raised, or none of a LEFT lateral */
static bool
heap_reaches(const HeapRow *hr)
{
	SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
	uint32		kept;

	return hr->whole || (heap_chunks(hr->u, hr->fact, hr->row, hr->read, true, ev, &kept) && (kept > 0 || hr->u->x->elem.left));
}

static void
heap_row_run(void *arg)
{
	const HeapRow *hr = arg;

	if (!hr->whole)
	{
		heap_emit(hr->u, hr->fact, hr->row);
		sift_un_pair_buf_flush(&hr->u->hb, &hr->u->em, hr->fact);
	}
	else
	{
		hr->u->pidx[0] = hr->row;
		hr->u->eidx[0] = SIFT_GATHER_NONE;
		sift_f2_unnest_emit_pairs(hr->u, hr->fact, NULL, 1);
	}
}

typedef struct UnLateJexpr
{
	UnRun	   *u;
	ErrorData  *const *read;
} UnLateJexpr;

static bool
col_lazy_jexpr(const UnRun *u, int col)
{
	return col >= 0 && col < u->ncols && u->cols[col].member && u->cols[col].length;
}

static void
raise_late_read(const void *arg, int col)
{
	sift_error_throw(((const UnLateJexpr *) arg)->read[col]);
}

static Node *
late_jexpr_mutator(Node *n, const UnLateJexpr *lj)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const int	slot = lj->u->pipe->rslot[v->varattno - 1];

		if (col_lazy_jexpr(lj->u, slot) && lj->read[slot] != NULL)
		{
			Expr	   *re = sift_f2_unnest_member_raise_expr(lj->u, slot);

			if (re != NULL)
				return (Node *) re;
		}
		return copyObject(n);
	}
	return expression_tree_mutator(n, late_jexpr_mutator, (void *) lj);
}

static bool
expr_has_lazy_raise(const UnLateJexpr *lj, Expr *je)
{
	foreach_node(Var, v, pull_var_clause((Node *) je, PVC_RECURSE_PLACEHOLDERS))
	{
		const int	slot = lj->u->pipe->rslot[v->varattno - 1];

		if (col_lazy_jexpr(lj->u, slot) && lj->read[slot] != NULL)
			return true;
	}
	return false;
}

static void
raise_late_jexpr(const void *arg, SiftAggPipe *p, SiftAggPipeBatch *b)
{
	const UnLateJexpr *lj = arg;

	foreach_ptr(Expr, je, p->spec->ext->jexpr)
	{
		Expr	   *rewritten;
		MemoryContext old;

		if (!expr_has_lazy_raise(lj, je))
			continue;
		old = MemoryContextSwitchTo(lj->u->rmt.root_cx);
		rewritten = (Expr *) late_jexpr_mutator((Node *) je, lj);
		MemoryContextSwitchTo(old);
		sift_agg_pipe_eval_expr(p, b, rewritten);
	}
}

/*
 * the reads of the heap row that raised (read[c]: column c), together raising where PostgreSQL meets the first: the pairs of the row, its elements as they are, go through the join gated to raise
 * it (sift_un_late_row_gate). True when no group reads a column that raised, so the pairs of the row go on, with on[k] the derivations that read none of those columns (PostgreSQL computes them
 * with the cast, and no pair reaches them)
 */
static bool
late_reads(const HeapRow *hr, ErrorData *const *read, bool *on)
{
	const SiftUnDeriveIns di = sift_un_emit_derive_ins(&hr->u->em);
	bool		gon[SIFT_AGG_MAX_DERIVE];
	bool	   *lazy = NULL;
	bool		lazy_jexpr = false;
	UnLateJexpr lj = {hr->u, read};
	SiftAggPipeGate g;

	if (hr->u->x->row_tests && hr->u->pipe->spec->ext->jexpr != NIL)
	{
		lazy = palloc(Max(hr->u->ncols, 1) * sizeof(bool));
		for (int i = 0; i < hr->u->ncols; i++)
			lazy[i] = col_lazy_jexpr(hr->u, i);
	}
	g = sift_un_late_row_gate(hr->u->pipe, &di, read, lazy, gon, &lazy_jexpr);
	if (lazy_jexpr)
	{
		g.raise = raise_late_read;
		g.raise_jexpr = raise_late_jexpr;
		g.raise_arg = &lj;
	}
	if (sift_agg_gate_reads(&g))
		sift_agg_pipe_gated(hr->u->pipe, &g, heap_row_run, unconstify(HeapRow *, hr));
	for (int k = 0; k < di.nderive; k++)
		on[k] = true;
	sift_un_derive_clear(&di, read, on);
	return !g.raise_groups;
}

/*
 * the pairs of the heap row. read: the errors of the reads of its columns (NULL: none), which PostgreSQL meets after the quals of the element: when some pair is made, each raises where the
 * join or the groups read it (late_reads), else the pairs of the row go on without the derivations of those columns
 */
static void
heap_pairs(UnRun *u, const SiftVec *fact, uint32 row, ErrorData *const *read, bool whole)
{
	bool		on[SIFT_AGG_MAX_DERIVE];
	const SiftAggPipeGate g = {.derive_on = on};
	HeapRow		hr = {u, fact, row, read, whole};

	if (read == NULL)
	{
		if (whole)
			sift_un_pair_buf_push(&u->hb, &u->em, fact, NULL, row, SIFT_GATHER_NONE);
		else
			heap_emit(u, fact, row);
	}
	else
	{
		sift_un_pair_buf_flush(&u->hb, &u->em, fact);
		if (heap_reaches(&hr) && late_reads(&hr, read, on))
			sift_agg_pipe_gated(u->pipe, &g, heap_row_run, &hr);
	}
}

void
sift_f2_unnest_heap_flush(UnRun *u, const SiftVec *fact)
{
	sift_un_pair_buf_flush(&u->hb, &u->em, fact);
}

/* a row whose array the index cannot hold: the array of its heap row taken apart, the error of a read of its members held for its pairs (heap_pairs) when it has a lateral relation */
void
sift_f2_unnest_emit_heap_row(UnRun *u, const SiftVec *fact, uint64 tid, uint32 row)
{
	MemoryContext old = MemoryContextSwitchTo(u->rmt.root_cx);

	if (heap_row_kept(u, tid))
	{
		if (u->x->row_tests)
			heap_row_reads(u, row);
		heap_pairs(u, fact, row, u->x->row_tests ? NULL : held_row_reads(u, row), false);
	}
	MemoryContextSwitchTo(old);
	MemoryContextResetOnly(u->rmt.root_cx);
}

typedef union HeapCell
{
	int64		i;
	double		f;
} HeapCell;

/* the value of the column of the heap row that comparison c of test k is with, as a vector of the one value */
static SiftVec
heap_outer(UnRun *u, int k, int c, HeapCell *cell, uint64 *valid)
{
	const Oid	type = u->x->test[k].cmp[c].outer_type;
	bool		isnull;
	const Datum d = slot_getattr(u->vet.slot, u->outer_att[k * SIFT_AGG_XCMPS + c], &isnull);

	*valid = !isnull;
	if (!isnull)
	{
		if (type == FLOAT8OID)
			cell->f = DatumGetFloat8(d);
		else
			cell->i = type == INT2OID ? DatumGetInt16(d) : type == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
	}
	return (SiftVec) {.data = cell,.valid = valid,.len = 1,.all_valid = false,.dense = true,.type = type == FLOAT8OID ? SVEC_F64 : SVEC_I64};
}

/* the tests of stream s of the heap row that its elements decide (an EXISTS): the elements the function gives, a chunk at a time; the error of the function in *err when held, else raised */
static void
heap_stream_flags(UnRun *u, int s, uint32 row, const bool *elems, SiftVec (*outer)[SIFT_AGG_XCMPS], bool *yes, ErrorData **err, bool held)
{
	SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
	HeapElems	h;
	uint32		nel;

	heap_open(u, s, &h, held ? err : NULL);
	while (*err == NULL && (nel = heap_next(u, &h, ev)) > 0)
	{
		ErrorData **late = h.st->rec != NULL ? MemoryContextAllocZero(u->ccx, nel * sizeof(ErrorData *)) : NULL;

		if (late != NULL)
			sift_agg_recfn_values(h.st->rec, NULL, u->ccx, ev, nel, late);
		for (int k = 0; *err == NULL && k < u->ntests; k++)
			if (elems[k] && u->x->test[k].stream == s && !yes[k])
				yes[k] = sift_agg_row_test_one(u->tests, k, ev, nel, outer[k], u->fv, row, late, held ? err : NULL);
	}
}

static bool
need_met(const SiftAggXTest *xt, bool yes, bool known)
{
	return xt->need == 0 || (xt->need == 1 ? yes : xt->nullable ? known && !yes : !yes);
}

/*
 * the tests of the heap row the WHERE needs (where), or those of its FILTER clauses alone: a jsonpath is the call itself, an EXISTS the test of the elements of its stream. The error of the
 * function of a stream the conditions of the join or the FILTER clauses alone read is *err, with true when the FILTER clauses alone read it
 */
static int
stream_err_stage(const SiftAggExt *x, int s, const bool *elems)
{
	int			stage = -1;

	for (int k = 0; k < x->ntests; k++)
		if (elems[k] && x->test[k].stream == s)
		{
			const int	st = x->test[k].stage >= 0 ? x->test[k].stage : x->td_after;

			if (stage < 0 || st < stage)
				stage = st;
		}
	return stage;
}

static bool
heap_flags(UnRun *u, uint32 row, bool where, bool *yes, bool *known, ErrorData **err, int *err_stage)
{
	SiftVec		outer[SIFT_AGG_XTESTS][SIFT_AGG_XCMPS];
	HeapCell	cell[SIFT_AGG_XTESTS][SIFT_AGG_XCMPS];
	uint64		valid[SIFT_AGG_XTESTS][SIFT_AGG_XCMPS];
	bool		elems[SIFT_AGG_XTESTS] = {0};
	bool		streams[SIFT_AGG_XSTREAMS] = {0};

	for (int k = 0; k < u->ntests; k++)
	{
		bool		isnull;

		if ((u->x->test[k].need != 0) != where)
			continue;
		known[k] = true;
		yes[k] = false;
		if (u->heap_test[k] != NULL)
		{
			const Datum d = ExecEvalExprSwitchContext(u->heap_test[k], u->econtext, &isnull);

			known[k] = !isnull;
			yes[k] = !isnull && DatumGetBool(d);
			if (where && !need_met(&u->x->test[k], yes[k], known[k]))
				return false;
			continue;
		}
		elems[k] = streams[u->x->test[k].stream] = true;
		for (int c = 0; c < u->x->test[k].ncmps; c++)
			outer[k][c] = heap_outer(u, k, c, &cell[k][c], &valid[k][c]);
	}
	for (int s = 0; s < u->nst; s++)
		if (streams[s])
		{
			const bool	joined = sift_agg_stream_joined(u->x, s);

			heap_stream_flags(u, s, row, elems, outer, yes, err, !where || joined);
			if (*err != NULL)
			{
				if (err_stage != NULL)
					*err_stage = stream_err_stage(u->x, s, elems);
				return !joined;
			}
			if (where)
				for (int k = 0; k < u->ntests; k++)
					if (u->x->test[k].need != 0 && u->x->test[k].stream == s && !need_met(&u->x->test[k], yes[k], known[k]))
						return false;
		}
	return false;
}

/*
 * a row the leaves cannot hold: its tests from the heap row, and when the statement keeps it the pair it is (row_tests) or the pairs of its elements, with its flags. The tests of the WHERE decide
 * it first, as PostgreSQL tests them before it reaches the FILTER clauses and the casts: then those of the FILTER clauses alone and its members. The error of the function of its EXISTS, else of a
 * read of a row of tests, is raised by its pair at the end of the join (SiftJsonbOps.tests_raise_in_groups); that of a read of a row of pairs by heap_pairs
 */
void
sift_f2_unnest_emit_test_heap_row(UnRun *u, uint64 tid, uint32 row)
{
	MemoryContext old = MemoryContextSwitchTo(u->rmt.root_cx);
	bool		yes[SIFT_AGG_XTESTS] = {0},
				known[SIFT_AGG_XTESTS] = {0};
	ErrorData  *err = NULL,
			  **read = NULL;
	int			err_stage = -1;
	bool		kept = heap_row_kept(u, tid),
				groups = false;
	SiftVec		none[SIFT_AGG_XELEM_COLS] = {0};

	if (kept)
		heap_flags(u, row, true, yes, known, &err, &err_stage);
	for (int k = 0; kept && err == NULL && k < u->ntests; k++)
		kept = need_met(&u->x->test[k], yes[k], known[k]);
	if (kept && err == NULL)
		groups = heap_flags(u, row, false, yes, known, &err, &err_stage);
	if (kept)
		read = held_row_reads(u, row);
	if (kept && err != NULL)
	{
		for (int c = 0; c < u->nel; c++)
		{
			none[c].type = u->st[0].etype[c];
			if (none[c].type == SVEC_DATUM)
			{
				none[c].typid = u->st[0].el->col_type[c];
				get_typlenbyval(none[c].typid, &none[c].typlen, &none[c].typbyval);
			}
		}
		sift_un_emit_late_row_stage(&u->em, u->fv, none, row, read, err, groups ? SIFT_UN_FN_GROUPS : SIFT_UN_FN_EXISTS, err_stage);
		kept = false;
	}
	for (int k = 0; kept && k < u->ntests; k++)
	{
		u->flag_data[k][row] = yes[k];
		u->flag_valid[k][row >> 6] |= (uint64) (!u->x->test[k].nullable || known[k]) << (row & 63);
	}
	if (kept)
		heap_pairs(u, u->fv, row, read, u->x->row_tests);
	MemoryContextSwitchTo(old);
	MemoryContextResetOnly(u->rmt.root_cx);
}
