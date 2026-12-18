/*
 * col/f1_engine/store_ops_unnest_test.c - the tests of the elements of a row's array (SiftAggExt.test: EXISTS, jsonpath) over Format 1: the rows of a batch whose array the leaves hold are decided on the
 * element columns (agg/unnest/test.h), each row once with a flag for each test; the others are decided from their heap row, which gives the answers and the errors of PostgreSQL.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "agg/unnest/path.h"
#include "col/f1_engine/store_ops_unnest.h"

/* a row with a float8 element equal to a bound of a jsonpath comparison is the heap's: the float8 cannot tell the numeric of the document from the bound */
static void
recheck_path_bounds(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *const *eb)
{
	foreach_ptr(SiftAggPathBound, bound, u->path_bounds)
	{
		const SiftF1ElemBatch *stream = eb[bound->stream];
		const int	slot = bound->slot;

		if (slot >= 0 && slot < u->espec[bound->stream].nchild && u->espec[bound->stream].child_type[slot] == SVEC_F64)
			sift_agg_unnest_path_recheck_rows(u->held, b->n, stream->child_data[slot], stream->child_valid[slot], stream->layout.offsets, bound->value);
	}
	for (uint32 w = 0; w < (b->n + 63) / 64; w++)
		u->poison[w] |= u->bs.mask[w] & ~u->held[w];
}

void
sift_f1_unnest_setup_tests(UnRun *u)
{
	int			k = 0;

	if (u->ntests == 0)
		return;
	u->tests = sift_agg_row_tests_open_exec(CurrentMemoryContext, u->spec);
	u->path_bounds = sift_agg_unnest_path_bounds(u->x);
	foreach_ptr(List, tq, u->x->test_quals)
	{
		for (int c = 0; c < u->x->test[k].ncmps; c++)
		{
			u->outer_att[k * SIFT_AGG_XCMPS + c] = un_heap_column(u, u->x->test[k].cmp[c].outer);
			sift_f1_unnest_heap_att(u, u->outer_att[k * SIFT_AGG_XCMPS + c]);
		}
		if (lsecond(tq) != NIL)
			u->heap_test[k] = sift_f1_unnest_heap_expr(u, linitial(lsecond(tq)));
		u->flag_data[k] = palloc0(SIFT_VEC_LEN * sizeof(int64));
		u->flag_valid[k] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		k++;
	}
}

/* the element columns of array s of the batch */
static void
elem_vecs(const UnRun *u, int s, const SiftF1ElemBatch *eb, SiftVec *ev)
{
	const SiftAggXElem *el = sift_agg_ext_stream(u->x, s);

	for (int c = 0; c < el->ncols; c++)
		ev[c] = sift_agg_elem_col_vec(el, c, u->st[s].etype[c], eb->child_data[c], eb->child_valid[c], eb->layout.n_elems, u->bcx);
}

/* the flag of each row of the batch the statement reads, for the rows the layouts hold */
static void
fill_flags(UnRun *u, uint32 n)
{
	const uint32 words = (n + 63) / 64;

	for (int k = 0; k < u->ntests; k++)
	{
		if (!u->flag_where[k] && !u->flag_used[k])
			continue;
		for (uint32 r = 0; r < n; r++)
			u->flag_data[k][r] = (u->yes[k][r >> 6] >> (r & 63)) & 1;
		for (uint32 w = 0; w < words; w++)
			u->flag_valid[k][w] = u->held[w] & (u->x->test[k].nullable ? u->known[k][w] : ~UINT64CONST(0));
		u->flagv[k] = (SiftVec) {.data = u->flag_data[k],.valid = u->flag_valid[k],.len = (uint16) n,.all_valid = false,.dense = true,.type = SVEC_I64};
	}
}

/* the tests of the rows of the batch the layouts hold, and the rows of those that fail one the statement keeps its rows by leave the batch; the others are the heap's */
void
sift_f1_unnest_decide_tests(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *const *eb)
{
	const uint32 words = (b->n + 63) / 64;
	SiftVec		ev[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS];
	SiftAggStreamIn in[SIFT_AGG_XSTREAMS];

	MemoryContextReset(u->bcx);
	memset(u->held, 0, sizeof(u->held));
	for (int s = 0; eb != NULL && s < u->nst; s++)
	{
		elem_vecs(u, s, eb[s], ev[s]);
		in[s] = (SiftAggStreamIn) {.lay = &eb[s]->layout,.doc_valid = eb[s]->doc_valid,.ev = ev[s]};
	}
	for (uint32 w = 0; eb != NULL && w < words; w++)
		u->held[w] = u->bs.mask[w] & ~u->poison[w];
	if (eb != NULL)
	{
		recheck_path_bounds(u, b, eb);
		sift_agg_row_tests_eval(u->tests, in, b->col, u->outer_slot, u->held, u->yes, u->known);
	}
	for (int k = 0; k < u->ntests; k++)
	{
		const SiftAggXTest *xt = &u->x->test[k];

		for (uint32 w = 0; w < words; w++)
		{
			const uint64 pass = xt->need == 0 ? ~UINT64CONST(0) : xt->need == 1 ? u->yes[k][w] : xt->nullable ? u->known[k][w] & ~u->yes[k][w] : ~u->yes[k][w];

			u->bs.mask[w] &= ~u->held[w] | pass;
		}
	}
	fill_flags(u, b->n);
}

void
sift_f1_unnest_emit_tested(UnRun *u, const SiftAggBatch *b)
{
	const uint32 words = (b->n + 63) / 64;
	uint32		m = 0;

	for (uint32 w = 0; w < words; w++)
		for (uint64 bits = u->bs.mask[w] & u->held[w]; bits != 0; bits &= bits - 1)
		{
			u->pidx[m] = w * 64 + (uint32) __builtin_ctzll(bits);
			u->eidx[m++] = SIFT_GATHER_NONE;
			if (m == SIFT_UN_BATCH)
			{
				sift_f1_unnest_emit_pairs(u, u->fv, NULL, m);
				m = 0;
			}
		}
	if (m > 0)
		sift_f1_unnest_emit_pairs(u, u->fv, NULL, m);
	for (uint32 w = 0; w < words; w++)
		for (uint64 bits = u->bs.mask[w] & ~u->held[w]; bits != 0; bits &= bits - 1)
			sift_f1_unnest_tests_from_heap(u, b->tag[w * 64 + (uint32) __builtin_ctzll(bits)], w * 64 + (uint32) __builtin_ctzll(bits));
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
	const Datum d = slot_getattr(u->heap_slot, u->outer_att[k * SIFT_AGG_XCMPS + c], &isnull);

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

/* the tests of array s of the heap row that its elements decide (an EXISTS); the error of its function in *err when held, else raised */
static void
heap_stream_flags(UnRun *u, int s, uint32 row, const bool *elems, bool *yes, ErrorData **err, bool held)
{
	SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
	SiftAggRecFn *rec = u->st[s].rec;
	ErrorData **late = NULL;
	const uint32 nel = sift_f1_unnest_heap_elems(u, s, ev, held ? err : NULL);

	if (*err != NULL)
		return;
	if (nel > 0 && rec != NULL)
	{
		late = MemoryContextAllocZero(u->bcx, nel * sizeof(ErrorData *));
		sift_agg_recfn_values(rec, NULL, u->bcx, ev, nel, late);
	}
	for (int k = 0; *err == NULL && k < u->ntests; k++)
	{
		SiftVec		outer[SIFT_AGG_XCMPS];
		HeapCell	cell[SIFT_AGG_XCMPS];
		uint64		valid[SIFT_AGG_XCMPS];

		if (!elems[k] || u->x->test[k].stream != s)
			continue;
		for (int c = 0; c < u->x->test[k].ncmps; c++)
			outer[c] = heap_outer(u, k, c, &cell[c], &valid[c]);
		yes[k] = nel > 0 && sift_agg_row_test_one(u->tests, k, ev, nel, outer, u->fv, row, late, held ? err : NULL);
	}
}

static bool
need_met(const SiftAggXTest *xt, bool yes, bool known)
{
	return xt->need == 0 || (xt->need == 1 ? yes : xt->nullable ? known && !yes : !yes);
}

/*
 * the tests of the heap row the WHERE needs (where), or those of its FILTER clauses alone: a jsonpath is the call itself, an EXISTS the test of the elements of its array. The error of the
 * function of an array the conditions of the join or the FILTER clauses alone read is *err, with true when the FILTER clauses alone read it
 */
static bool
heap_flags(UnRun *u, uint32 row, bool where, bool *yes, bool *known, ErrorData **err)
{
	bool		elems[SIFT_AGG_XTESTS] = {0};
	bool		streams[SIFT_AGG_XSTREAMS] = {0};

	for (int k = 0; k < u->ntests; k++)
	{
		bool		isnull;

		if ((u->x->test[k].need != 0) != where)
			continue;
		known[k] = true;
		yes[k] = false;
		if (!u->flag_used[k] && !where)
			continue;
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
	}
	for (int s = 0; s < u->nst; s++)
		if (streams[s])
		{
			const bool	joined = sift_agg_stream_joined(u->x, s);

			heap_stream_flags(u, s, row, elems, yes, err, !where || joined);
			if (*err != NULL)
				return !joined;
			if (where)
				for (int k = 0; k < u->ntests; k++)
					if (u->x->test[k].need != 0 && u->x->test[k].stream == s && !need_met(&u->x->test[k], yes[k], known[k]))
						return false;
		}
	return false;
}

void
sift_f1_unnest_tests_from_heap(UnRun *u, uint64 tag, uint32 row)
{
	MemoryContext old = MemoryContextSwitchTo(u->bcx);
	bool		yes[SIFT_AGG_XTESTS] = {0},
				known[SIFT_AGG_XTESTS] = {0};
	bool		kept = sift_f1_unnest_heap_load(u, tag),
				groups = false;
	ErrorData  *err = NULL;
	SiftVec		none[SIFT_AGG_XELEM_COLS] = {0};

	if (kept)
		heap_flags(u, row, true, yes, known, &err);
	for (int k = 0; kept && err == NULL && k < u->ntests; k++)
		kept = need_met(&u->x->test[k], yes[k], known[k]);
	if (kept && err == NULL)
		groups = heap_flags(u, row, false, yes, known, &err);
	if (kept && err != NULL)
	{
		for (int c = 0; c < u->nel; c++)
			none[c].type = u->st[0].etype[c];
		sift_f1_unnest_emit_late_row(u, none, row, err, groups ? SIFT_UN_FN_GROUPS : SIFT_UN_FN_EXISTS);
		kept = false;
	}
	for (int k = 0; kept && k < u->ntests; k++)
	{
		if (!u->flag_used[k])
			continue;
		u->flag_data[k][row] = yes[k];
		u->flag_valid[k][row >> 6] |= (uint64) (!u->x->test[k].nullable || known[k]) << (row & 63);
	}
	if (kept && u->x->row_tests)
	{
		u->pidx[0] = row;
		u->eidx[0] = SIFT_GATHER_NONE;
		sift_f1_unnest_emit_pairs(u, u->fv, NULL, 1);
	}
	else if (kept)
		sift_f1_unnest_emit_loaded_row(u, row);
	MemoryContextSwitchTo(old);
}
