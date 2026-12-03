/*
 * agg/gen/sort.c - the tuplesort of the inputs of a DISTINCT, ORDER BY or WITHIN GROUP aggregate (agg/gen/sort.h)
 */
#include "postgres.h"

#include <math.h>

#include "access/htup_details.h"
#include "catalog/pg_operator.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_agg.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "core/compat.h"
#include "agg/gen/sort.h"
#include "agg/order/bsort.h"
#include "agg/order/cut.h"
#include "agg/pct.h"

typedef struct PctF8Rec
{
	uint32		sid;
	uint32		pad;
	double		val;
} PctF8Rec;

struct AggGenSort
{
	AggGenAgg   *ga;
	bool		weighted;
	bool		pct_cont;
	bool		pct_disc;
	bool		pct_desc;
	bool		raw_f8;			/* parallel raw columnar block sort over PctF8Rec (zero tuple boxing) */
	double		fraction;
	int			base;
	SiftBlockSort *ts;
	TupleTableSlot *put;
	TupleTableSlot *get;
	int		   *vcol;			/* the column of the tuple, after the group number, that holds argument k; -1: a constant */
	SiftCut		cut;			/* the inputs of each group the transition function takes (agg/order/cut.h) */
	int			ndcol;			/* DISTINCT, a rank cut: the columns that make two inputs equal (peers), with their equality functions ... */
	int		   *dcol;
	Oid		   *dcoll;
	FmgrInfo   *deq;
	int16	   *dlen;
	bool	   *dbyval;
	Datum	   *prev;			/* ... and the previous input's values */
	bool	   *prevnull;
	MemoryContext pcx;
	MemoryContext tcx;
};

static inline int
f8_cmp_pure(double a, double b)
{
	if (isnan(a))
		return isnan(b) ? 0 : 1;
	if (isnan(b))
		return -1;
	return a > b ? 1 : (a < b ? -1 : 0);
}

static int
cmp_pct_f8(const uint8 *pa, uint32 la, uint64 ak0, const uint8 *pb, uint32 lb, uint64 bk0, void *arg)
{
	const bool	desc = *(const bool *) arg;
	double		va,
				vb;
	int			c;

	(void) la;
	(void) lb;
	if (ak0 != bk0)
		return ak0 < bk0 ? -1 : 1;
	memcpy(&va, pa + offsetof(PctF8Rec, val), sizeof(va));
	memcpy(&vb, pb + offsetof(PctF8Rec, val), sizeof(vb));
	c = f8_cmp_pure(va, vb);
	return desc ? -c : c;
}

static int
argument_index(const Aggref *ref, const TargetEntry *te)
{
	int			k = 0;

	while (list_nth(ref->args, k) != te)
		k++;
	return k;
}

/* the fixed-length columns first: the offset of a column after a varlena one is walked to at every comparison and read */
static int
number_columns(const AggGenAgg *ga, int *vcol)
{
	int			nv = 0;

	for (int k = 0; k < ga->nargs; k++)
		vcol[k] = -1;
	for (int pass = 0; pass < 2; pass++)
		for (int k = 0; k < ga->nargs; k++)
			if (ga->arg[k].varies && (get_typlen(ga->arg[k].typid) > 0) == (pass == 0))
				vcol[k] = nv++;
	return nv;
}

AggGenSort *
agg_gen_sort_begin(AggGenAgg *ga, MemoryContext cx, int mem_kb)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	AggGenSort  *s = palloc0(sizeof(AggGenSort));
	const Aggref *ref = ga->ref;
	const bool weighted = ref->aggfnoid == F_MODE && ga->arg[0].varies;
	bool		pct_desc = false;
	const bool	pct_cont = ga->arg[0].varies && sift_agg_pct_cont_of(ref, &pct_desc);
	const bool	pct_disc = !pct_cont && ga->arg[0].varies && sift_agg_pct_disc_of(ref, &pct_desc);
	List	   *sl = ga->ordered && !weighted && !pct_cont && !pct_disc ? NIL : ref->aggdistinct != NIL ? ref->aggdistinct : ref->aggorder;
	int			nk = 1,
				nv;
	AttrNumber *att;
	Oid		   *ops,
			   *coll;
	bool	   *nf;
	TupleDesc	desc;

	s->ga = ga;
	s->weighted = weighted;
	s->pct_cont = pct_cont;
	s->pct_disc = pct_disc;
	s->pct_desc = pct_desc;
	s->fraction = (pct_cont || pct_disc) ? DatumGetFloat8(linitial_node(Const, ref->aggdirectargs)->constvalue) : 0;
	s->base = 1 + weighted;
	s->raw_f8 = (pct_cont || pct_disc) && ga->arg[0].typid == FLOAT8OID;
	if (s->raw_f8)
	{
		s->ts = sift_bsort_begin_raw(cx, (uint64) Max(mem_kb, 64) * 1024, -1, false, true, cmp_pct_f8, &s->pct_desc);
		MemoryContextSwitchTo(old);
		return s;
	}
	att = palloc0((list_length(sl) + 1) * sizeof(AttrNumber));
	ops = palloc0((list_length(sl) + 1) * sizeof(Oid));
	coll = palloc0((list_length(sl) + 1) * sizeof(Oid));
	nf = palloc0((list_length(sl) + 1) * sizeof(bool));
	s->cut = ga->distinct ? (SiftCut) {SIFT_CUT_NONE, 0} : sift_agg_cut_of(ref);
	s->vcol = palloc(Max(ga->nargs, 1) * sizeof(int));
	nv = number_columns(ga, s->vcol);
	s->dcol = palloc(Max(list_length(sl), 1) * sizeof(int));
	s->dcoll = palloc(Max(list_length(sl), 1) * sizeof(Oid));
	s->deq = palloc(Max(list_length(sl), 1) * sizeof(FmgrInfo));
	s->dlen = palloc(Max(list_length(sl), 1) * sizeof(int16));
	s->dbyval = palloc(Max(list_length(sl), 1) * sizeof(bool));
	s->prev = palloc0(Max(list_length(sl), 1) * sizeof(Datum));
	s->prevnull = palloc0(Max(list_length(sl), 1) * sizeof(bool));
	att[0] = 1;
	ops[0] = Int4LessOperator;
	desc = CreateTemplateTupleDesc(s->base + nv);
	TupleDescInitEntry(desc, 1, "sid", INT4OID, -1, 0);
	if (weighted)
		TupleDescInitEntry(desc, 2, "count", INT8OID, -1, 0);
	for (int k = 0; k < ga->nargs; k++)
		if (s->vcol[k] >= 0)
			TupleDescInitEntry(desc, s->base + 1 + s->vcol[k], "a", ga->arg[k].typid, -1, 0);
	foreach_node(SortGroupClause, sc, sl)
	{
		TargetEntry *te = get_sortgroupref_tle(sc->tleSortGroupRef, ref->args);
		const int	k = argument_index(ref, te);

		if (s->vcol[k] < 0)
			continue;
		att[nk] = s->base + 1 + s->vcol[k];
		ops[nk] = sc->sortop;
		coll[nk] = exprCollation((Node *) te->expr);
		nf[nk] = sc->nulls_first;
		nk++;
		if (weighted || ga->distinct || s->cut.kind == SIFT_CUT_RANK || s->cut.kind == SIFT_CUT_DENSE)
		{
			fmgr_info(get_opcode(sc->eqop), &s->deq[s->ndcol]);
			get_typlenbyval(ga->arg[k].typid, &s->dlen[s->ndcol], &s->dbyval[s->ndcol]);
			s->dcoll[s->ndcol] = coll[nk - 1];
			s->dcol[s->ndcol++] = s->vcol[k];
		}
	}
	sift_tupdesc_finalize(desc);
	/* MEM[MEM-AGG-26]: the inputs of the DISTINCT, ORDER BY and WITHIN GROUP aggregates of a scan (one tuplesort each, an equal part of work_mem, spilled to disk beyond it; the distinct inputs of the
	 * previous tuple in a context of their own) */
	s->pcx = AllocSetContextCreate(cx, "sift agg distinct", ALLOCSET_SMALL_SIZES);
	s->tcx = AllocSetContextCreate(cx, "sift agg sort cmp", ALLOCSET_SMALL_SIZES);
	s->put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	s->get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	s->ts = sift_bsort_begin_tuple(cx, desc, nk, att, ops, coll, nf, (uint64) Max(mem_kb, 64) * 1024, -1, false);
	MemoryContextSwitchTo(old);
	return s;
}

void
agg_gen_sort_put_weighted(AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls, int64 count)
{
	if (s->raw_f8)
	{
		const PctF8Rec rec = {.sid = sid,.pad = 0,.val = DatumGetFloat8(args[0])};

		Assert(count == 1 && !nulls[0]);
		sift_bsort_put_raw(s->ts, (uint64) sid, &rec, sizeof(rec));
		return;
	}
	ExecClearTuple(s->put);
	s->put->tts_values[0] = Int32GetDatum((int32) sid);
	s->put->tts_isnull[0] = false;
	if (s->weighted)
	{
		s->put->tts_values[1] = Int64GetDatum(count);
		s->put->tts_isnull[1] = false;
	}
	else
		Assert(count == 1);
	for (int k = 0; k < s->ga->nargs; k++)
		if (s->vcol[k] >= 0)
		{
			s->put->tts_values[s->base + s->vcol[k]] = args[k];
			s->put->tts_isnull[s->base + s->vcol[k]] = nulls[k];
		}
	ExecStoreVirtualTuple(s->put);
	sift_bsort_put_slot(s->ts, s->put);
}

void
agg_gen_sort_put(AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls)
{
	agg_gen_sort_put_weighted(s, sid, args, nulls, 1);
}

/* DISTINCT: is the tuple just read equal, in every column the DISTINCT list names (NULLs equal), to the one before it of the same group? The tuple becomes the one before when it is not. */
static bool
same_input(AggGenSort *s, bool samegroup)
{
	bool		same = samegroup;
	MemoryContext old;

	if (same && s->ndcol > 0)
	{
		old = MemoryContextSwitchTo(s->tcx);
		for (int i = 0; same && i < s->ndcol; i++)
		{
			bool		n;
			Datum		d = slot_getattr(s->get, s->base + 1 + s->dcol[i], &n);

			same = n == s->prevnull[i] && (n || DatumGetBool(FunctionCall2Coll(&s->deq[i], s->dcoll[i], s->prev[i], d)));
		}
		MemoryContextSwitchTo(old);
		MemoryContextReset(s->tcx);
	}
	if (same)
		return true;
	MemoryContextReset(s->pcx);
	old = MemoryContextSwitchTo(s->pcx);
	for (int i = 0; i < s->ndcol; i++)
	{
		Datum		d = slot_getattr(s->get, s->base + 1 + s->dcol[i], &s->prevnull[i]);

		s->prev[i] = s->prevnull[i] ? (Datum) 0 : datumCopy(d, s->dbyval[i], s->dlen[i]);
	}
	MemoryContextSwitchTo(old);
	return false;
}

/* where the input just read stands in its group: the inputs before it, the rank of its peers, the peer values before it */
typedef struct CutPos
{
	uint64		seen;
	uint64		rank;
	uint64		values;
} CutPos;

/* does the transition function take the input just read: it is among the first n of its group, of rank <= n or of dense_rank <= n */
static bool
cut_keeps(AggGenSort *s, CutPos *pos)
{
	const uint64 n = (uint64) s->cut.n;

	if (s->cut.kind == SIFT_CUT_NONE)
		return true;
	if (s->cut.kind != SIFT_CUT_ROWS && !same_input(s, pos->seen > 0))
	{
		pos->rank = pos->seen + 1;
		pos->values++;
	}
	pos->seen++;
	return s->cut.kind == SIFT_CUT_ROWS ? pos->seen <= n : s->cut.kind == SIFT_CUT_RANK ? pos->rank <= n : pos->values <= n;
}

static void
finish_group(AggGen *gen, AggGenAgg *ga, AggAcc *acc)
{
	agg_gen_final(gen, ga, acc);
	ReScanExprContext(ga->cx);
}

typedef struct ModeRun
{
	Datum		value;
	Datum		best;
	int64		count;
	int64		n_best;
} ModeRun;

static void
finish_mode_run(const AggGenAgg *ga, ModeRun *run)
{
	if (run->count > run->n_best)
	{
		if (run->n_best > 0 && !ga->rbyval)
			pfree(DatumGetPointer(run->best));
		run->best = run->value;
		run->n_best = run->count;
	}
	else if (!ga->rbyval)
		pfree(DatumGetPointer(run->value));
}

static void
finish_mode_group(AggGen *gen, AggGenAgg *ga, AggAcc *acc, ModeRun *run)
{
	finish_mode_run(ga, run);
	agg_gen_keep_result(gen, ga, acc, run->best, false);
	if (!ga->rbyval)
		pfree(DatumGetPointer(run->best));
	*run = (ModeRun) {0};
}

static void
drain_mode(AggGen *gen, AggGenSort *s, AggAcc **accs)
{
	AggGenAgg   *ga = s->ga;
	uint32		cur = UINT32_MAX;
	ModeRun		run = {0};
	bool		isnull;

	while (sift_bsort_get_slot(s->ts, true, s->get))
	{
		const uint32 sid = (uint32) DatumGetInt32(slot_getattr(s->get, 1, &isnull));
		const int64 count = DatumGetInt64(slot_getattr(s->get, 2, &isnull));
		const Datum value = slot_getattr(s->get, s->base + 1, &isnull);
		bool		eq = false;

		CHECK_FOR_INTERRUPTS();
		if (sid != cur)
		{
			if (cur != UINT32_MAX)
				finish_mode_group(gen, ga, accs[cur], &run);
			cur = sid;
		}
		if (run.count > 0)
		{
			MemoryContext old = MemoryContextSwitchTo(s->tcx);

			eq = DatumGetBool(FunctionCall2Coll(&s->deq[0], s->dcoll[0], run.value, value));
			MemoryContextSwitchTo(old);
			MemoryContextReset(s->tcx);
		}
		if (eq)
			run.count += count;
		else
		{
			if (run.count > 0)
				finish_mode_run(ga, &run);
			run.value = datumCopy(value, ga->rbyval, ga->rlen);
			run.count = count;
		}
	}
	if (cur != UINT32_MAX)
		finish_mode_group(gen, ga, accs[cur], &run);
}

static void
drain_pct_raw(AggGen *gen, AggGenSort *s, AggAcc **accs)
{
	const uint8 *raw;
	uint32		len;

	while (sift_bsort_next_raw(s->ts, &raw, &len))
	{
		PctF8Rec	rec;
		uint32		sid;
		int64		n;

		memcpy(&rec, raw, sizeof(rec));
		sid = rec.sid;
		n = accs[sid]->aux;
		CHECK_FOR_INTERRUPTS();
		if (s->pct_disc)
		{
			const int64 pos = sift_agg_pct_disc_pos(s->fraction, n);

			if (pos > 0)
			{
				sift_bsort_skip(s->ts, pos - 1);
				sift_bsort_next_raw(s->ts, &raw, &len);
				memcpy(&rec, raw, sizeof(rec));
			}
			agg_gen_keep_result(gen, s->ga, accs[sid], Float8GetDatum(rec.val), false);
			if (pos + 1 < n)
				sift_bsort_skip(s->ts, n - pos - 1);
		}
		else
		{
			int64		lo,
						hi;
			double		first,
						second;

			sift_agg_pct_positions(s->fraction, n, &lo, &hi);
			if (lo > 0)
			{
				sift_bsort_skip(s->ts, lo - 1);
				sift_bsort_next_raw(s->ts, &raw, &len);
				memcpy(&rec, raw, sizeof(rec));
			}
			first = second = rec.val;
			if (lo != hi)
			{
				sift_bsort_next_raw(s->ts, &raw, &len);
				memcpy(&rec, raw, sizeof(rec));
				second = rec.val;
			}
			agg_gen_keep_result(gen, s->ga, accs[sid],
								Float8GetDatum(sift_agg_pct_interpolate(s->fraction, n, lo, hi, first, second)), false);
			if (hi + 1 < n)
				sift_bsort_skip(s->ts, n - hi - 1);
		}
	}
}

static void
drain_pct_disc_tuple(AggGen *gen, AggGenSort *s, AggAcc **accs)
{
	bool		isnull;

	while (sift_bsort_get_slot(s->ts, true, s->get))
	{
		const uint32 sid = (uint32) DatumGetInt32(slot_getattr(s->get, 1, &isnull));
		const int64 n = accs[sid]->aux;
		const int64 pos = sift_agg_pct_disc_pos(s->fraction, n);
		Datum		val;

		CHECK_FOR_INTERRUPTS();
		if (pos > 0)
		{
			sift_bsort_skip(s->ts, pos - 1);
			sift_bsort_get_slot(s->ts, true, s->get);
		}
		val = slot_getattr(s->get, s->base + 1, &isnull);
		agg_gen_keep_result(gen, s->ga, accs[sid], val, isnull);
		if (pos + 1 < n)
			sift_bsort_skip(s->ts, n - pos - 1);
	}
}

void
agg_gen_sort_drain(AggGen *gen, AggGenAgg *ga, AggAcc **accs, uint32 nsid)
{
	AggGenSort  *s = ga->sort;
	CutPos		cut = {0};
	uint32		cur = UINT32_MAX;
	Datum		args[FUNC_MAX_ARGS];
	bool		nulls[FUNC_MAX_ARGS];
	bool		isnull;

	sift_bsort_finish(s->ts);
	if (s->weighted)
	{
		drain_mode(gen, s, accs);
		return;
	}
	if (s->raw_f8)
	{
		drain_pct_raw(gen, s, accs);
		return;
	}
	if (s->pct_disc)
	{
		drain_pct_disc_tuple(gen, s, accs);
		return;
	}
	for (int k = 0; k < ga->nargs; k++)
	{
		args[k] = ga->arg[k].k;
		nulls[k] = ga->arg[k].knull;
	}
	while (sift_bsort_get_slot(s->ts, true, s->get))
	{
		const uint32 sid = (uint32) DatumGetInt32(slot_getattr(s->get, 1, &isnull));

		CHECK_FOR_INTERRUPTS();
		Assert(sid < nsid && accs[sid] != NULL);
		for (int k = 0; k < ga->ntrans; k++)
			if (s->vcol[k] >= 0)
				args[k] = slot_getattr(s->get, s->base + 1 + s->vcol[k], &nulls[k]);
		if (sid != cur && cur != UINT32_MAX)
			finish_group(gen, ga, accs[cur]);
		if (ga->distinct && same_input(s, sid == cur))
			continue;
		if (sid != cur)
			cut = (CutPos) {0};
		cur = sid;
		if (!cut_keeps(s, &cut))
			continue;
		agg_gen_advance(gen, ga, accs[sid], args, nulls);
		ResetExprContext(gen->tmp);
	}
	if (cur != UINT32_MAX)
		finish_group(gen, ga, accs[cur]);
}

void
agg_gen_sort_each(AggGenSort *s, AggPairFn fn, void *arg)
{
	bool		isnull;

	Assert(s->ga->nargs == 1);
	sift_bsort_finish(s->ts);
	if (s->raw_f8)
	{
		const uint8 *raw;
		uint32		len;

		while (sift_bsort_next_raw(s->ts, &raw, &len))
		{
			PctF8Rec	rec;

			memcpy(&rec, raw, sizeof(rec));
			CHECK_FOR_INTERRUPTS();
			fn(arg, rec.sid, Float8GetDatum(rec.val), 1);
		}
		return;
	}
	while (sift_bsort_get_slot(s->ts, true, s->get))
	{
		const uint32 sid = (uint32) DatumGetInt32(slot_getattr(s->get, 1, &isnull));
		const int64 count = s->weighted ? DatumGetInt64(slot_getattr(s->get, 2, &isnull)) : 1;
		const Datum value = s->vcol[0] < 0 ? s->ga->arg[0].k : slot_getattr(s->get, s->base + 1, &isnull);

		CHECK_FOR_INTERRUPTS();
		Assert(!isnull);
		fn(arg, sid, value, count);
	}
}

void
agg_gen_sort_end(AggGenSort *s)
{
	sift_bsort_end(s->ts);
	if (s->put != NULL)
		ExecDropSingleTupleTableSlot(s->put);
	if (s->get != NULL)
		ExecDropSingleTupleTableSlot(s->get);
	if (s->pcx != NULL)
		MemoryContextDelete(s->pcx);
	if (s->tcx != NULL)
		MemoryContextDelete(s->tcx);
}
