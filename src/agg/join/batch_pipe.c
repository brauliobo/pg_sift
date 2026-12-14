/*
 * agg/join/batch_pipe.c - Composable vectorized SiftBatch exchange registry, puller,
 * SiftUnion Append streamer, SlotToBatch / BatchToSlot adapters, and batch filter.
 */
/* check-memory: allow-allocs allocations scale with columns and SIFT_VEC_LEN, not table rows */
#include "postgres.h"

#include "access/tupdesc.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/execnodes.h"
#include "nodes/nodeFuncs.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/join/batch_pipe.h"
#include "core/memtrack.h"
#include "core/popcount.h"

/* ---- query-scoped producer registry ---- */

typedef struct BatchRegNode
{
	struct BatchRegNode *next;
	SiftBatchProducer prod;
} BatchRegNode;

typedef struct BatchRegEntry
{
	struct BatchRegEntry *next;
	EState	   *estate;
	BatchRegNode *head;
	MemoryContextCallback cb;
} BatchRegEntry;

static BatchRegEntry *batch_regs;

static void
batch_reg_gone(void *arg)
{
	BatchRegEntry **pp = &batch_regs;

	for (; *pp != NULL; pp = &(*pp)->next)
		if (*pp == (BatchRegEntry *) arg)
		{
			*pp = (*pp)->next;
			return;
		}
}

static BatchRegEntry *
batch_reg_of(EState *estate, bool create)
{
	BatchRegEntry *e;

	for (e = batch_regs; e != NULL; e = e->next)
		if (e->estate == estate)
			return e;
	if (!create || estate == NULL)
		return NULL;
	e = MemoryContextAllocZero(estate->es_query_cxt, sizeof(BatchRegEntry));
	e->estate = estate;
	e->cb = (MemoryContextCallback) {.func = batch_reg_gone, .arg = e};
	e->next = batch_regs;
	batch_regs = e;
	MemoryContextRegisterResetCallback(estate->es_query_cxt, &e->cb);
	return e;
}

void
sift_batch_register(EState *estate, PlanState *ps, const char *kind,
					SiftBatchNextFn next, SiftBatchResetFn reset, void *ctx)
{
	BatchRegEntry *e = batch_reg_of(estate, true);
	BatchRegNode *n;

	if (e == NULL || ps == NULL)
		return;
	for (n = e->head; n != NULL; n = n->next)
		if (n->prod.ps == ps)
		{
			n->prod.kind = kind;
			n->prod.next = next;
			n->prod.reset = reset;
			n->prod.ctx = ctx;
			return;
		}
	n = MemoryContextAllocZero(estate->es_query_cxt, sizeof(BatchRegNode));
	n->prod = (SiftBatchProducer) {.ps = ps, .kind = kind, .next = next, .reset = reset, .ctx = ctx};
	n->next = e->head;
	e->head = n;
}

void
sift_batch_unregister(EState *estate, PlanState *ps)
{
	BatchRegEntry *e = batch_reg_of(estate, false);
	BatchRegNode **pp;

	if (e == NULL || ps == NULL)
		return;
	for (pp = &e->head; *pp != NULL; pp = &(*pp)->next)
		if ((*pp)->prod.ps == ps)
		{
			*pp = (*pp)->next;
			return;
		}
}

/* Unwrap trivial pass-through PlanStates (SubqueryScan without qual or projection) */
static PlanState *
unwrap_passthrough(PlanState *ps)
{
	while (ps != NULL)
	{
		if (IsA(ps, SubqueryScanState))
		{
			SubqueryScanState *sss = (SubqueryScanState *) ps;

			if (sss->ss.ps.qual == NULL && sss->ss.ps.ps_ProjInfo == NULL && sss->subplan != NULL)
			{
				ps = sss->subplan;
				continue;
			}
		}
		break;
	}
	return ps;
}

const SiftBatchProducer *
sift_batch_lookup(EState *estate, PlanState *ps)
{
	BatchRegEntry *e = batch_reg_of(estate, false);
	PlanState  *target = unwrap_passthrough(ps);

	if (e == NULL || target == NULL)
		return NULL;
	for (BatchRegNode *n = e->head; n != NULL; n = n->next)
		if (n->prod.ps == target)
			return &n->prod;
	return NULL;
}

/* ---- SiftPipeBatch lifecycle & cell operations ---- */

static SiftVecType
pipe_col_vtype(Oid typid)
{
	if (!OidIsValid(typid) || !sift_agg_type_native(typid))
		return SVEC_DATUM;
	return sift_agg_result_vec_type(typid);
}

void
sift_pipe_batch_init(SiftPipeBatch *b, MemoryContext cx, TupleDesc desc)
{
	const int	natts = desc != NULL ? desc->natts : 0;

	memset(b, 0, sizeof(*b));
	b->desc = desc;
	b->ncols = Min(natts, SIFT_PIPE_MAX_COLS);
	b->sel = MemoryContextAllocAligned(cx, sizeof(SiftBatchSel), 64, MCXT_ALLOC_ZERO);
	b->batch_cx = sift_mem_allocset_create(cx, "sift pipe batch");
	if (b->ncols == 0)
		return;
	b->valid = MemoryContextAllocZero(cx, (Size) b->ncols * SIFT_VEC_WORDS * sizeof(uint64));
	for (int c = 0; c < b->ncols; c++)
	{
		const Form_pg_attribute a = TupleDescAttr(desc, c);
		const Oid	typid = a->atttypid;
		const SiftVecType vt = pipe_col_vtype(typid);
		const size_t csz = sift_vec_cell_size(vt);

		b->typid[c] = typid;
		b->typlen[c] = a->attlen;
		b->typbyval[c] = a->attbyval;
		b->data[c] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * csz + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		b->col[c] = (SiftVec) {
			.data = b->data[c],
			.valid = b->valid + (Size) c * SIFT_VEC_WORDS,
			.len = 0,
			.all_valid = false,
			.dense = true,
			.type = vt,
			.typid = vt == SVEC_DATUM ? typid : InvalidOid,
			.typlen = a->attlen,
			.typbyval = a->attbyval,
		};
	}
}

void
sift_pipe_batch_reset(SiftPipeBatch *b)
{
	b->nrows = 0;
	b->sel->n_raw = 0;
	b->sel->n_active = 0;
	b->sel->all_active = true;
	b->sel->has_sel = false;
	memset(b->sel->mask, 0, sizeof(b->sel->mask));
	if (b->ncols > 0 && b->valid != NULL)
		memset(b->valid, 0, (Size) b->ncols * SIFT_VEC_WORDS * sizeof(uint64));
	for (int c = 0; c < b->ncols; c++)
	{
		b->col[c].len = 0;
		b->col[c].all_valid = false;
		b->col[c].dense = true;
		b->col[c].sel = NULL;
	}
	if (b->batch_cx != NULL)
		MemoryContextReset(b->batch_cx);
}

void
sift_pipe_batch_free(SiftPipeBatch *b)
{
	if (b->batch_cx != NULL)
		MemoryContextDelete(b->batch_cx);
	for (int c = 0; c < b->ncols; c++)
		if (b->data[c] != NULL)
			pfree(b->data[c]);
	if (b->valid != NULL)
		pfree(b->valid);
	if (b->sel != NULL)
		pfree(b->sel);
	memset(b, 0, sizeof(*b));
}

void
sift_batch_put_value(SiftVecType type, void *data, uint16 r, Datum d, Oid typid, bool typbyval, int16 typlen, MemoryContext cx)
{
	if (type == SVEC_DATUM)
	{
		Datum	   *dst = (Datum *) data;

		if (typbyval)
			dst[r] = d;
		else
		{
			MemoryContext old = MemoryContextSwitchTo(cx);

			dst[r] = datumCopy(d, false, typlen);
			MemoryContextSwitchTo(old);
		}
	}
	else if (type == SVEC_STRVIEW)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
		const char *src = VARDATA_ANY(t);
		const uint32 len = VARSIZE_ANY_EXHDR(t);
		SiftStrView sv = {.len = len};

		if (len <= 12)
		{
			const uint32 p = Min(len, 4);

			if (p > 0)
				memcpy(sv.prefix, src, p);
			if (len > 4)
				memcpy(sv.u.tail, src + 4, len - 4);
		}
		else
		{
			char	   *copy = palloc(len);

			memcpy(copy, src, len);
			memcpy(sv.prefix, copy, 4);
			sv.u.ptr = copy;
		}
		((SiftStrView *) data)[r] = sv;
		MemoryContextSwitchTo(old);
	}
	else
		sift_agg_result_put(typid, data, r, d);
}

static void
put_cell(SiftPipeBatch *b, int c, uint16 r, Datum d, bool isnull)
{
	SiftVec    *v = &b->col[c];

	if (isnull)
		return;
	v->valid[r >> 6] |= UINT64CONST(1) << (r & 63);
	sift_batch_put_value(v->type, v->data, r, d, b->typid[c], b->typbyval[c], b->typlen[c], b->batch_cx);
}

void
sift_pipe_batch_append_slot(SiftPipeBatch *b, TupleTableSlot *slot)
{
	const uint16 r = b->nrows;

	SIFT_INVARIANT(r < SIFT_VEC_LEN, "pipe batch overflow");
	slot_getallattrs(slot);
	for (int c = 0; c < b->ncols; c++)
		put_cell(b, c, r, slot->tts_values[c], slot->tts_isnull[c]);
	b->sel->mask[r >> 6] |= UINT64CONST(1) << (r & 63);
	b->nrows = r + 1;
}

void
sift_pipe_batch_finalize(SiftPipeBatch *b)
{
	const uint16 n = b->nrows;
	const uint32 nwords = (n + 63) / 64;
	uint16		active = 0;

	b->sel->n_raw = n;
	for (uint32 w = 0; w < nwords; w++)
		active += (uint16) sift_pc64(b->sel->mask[w]);
	b->sel->n_active = active;
	b->sel->all_active = (active == n);
	b->sel->has_sel = false;
	for (int c = 0; c < b->ncols; c++)
	{
		b->col[c].len = n;
		b->col[c].dense = true;
		b->col[c].sel = NULL;
		b->col[c].all_valid = false;
	}
}

void
sift_pipe_batch_slot_at(const SiftPipeBatch *b, uint16 row, TupleTableSlot *slot)
{
	ExecClearTuple(slot);
	for (int c = 0; c < b->ncols; c++)
		slot->tts_values[c] = sift_agg_vec_datum(&b->col[c], row, b->typid[c], 0, &slot->tts_isnull[c]);
	ExecStoreVirtualTuple(slot);
}

void
sift_pipe_batch_slot_cols(const SiftPipeBatch *b, uint16 row, const Bitmapset *cols, TupleTableSlot *slot)
{
	int			c = -1;

	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, (Size) b->ncols * sizeof(bool));
	while ((c = bms_next_member(cols, c)) >= 0)
		slot->tts_values[c] = sift_agg_vec_datum(&b->col[c], row, b->typid[c], 0, &slot->tts_isnull[c]);
	ExecStoreVirtualTuple(slot);
}

static bool
collect_outer_cols(Node *node, Bitmapset **cols)
{
	if (node == NULL)
		return false;
	if (IsA(node, Var))
	{
		const Var  *v = (const Var *) node;

		if (v->varno == OUTER_VAR && v->varattno > 0)
			*cols = bms_add_member(*cols, v->varattno - 1);
		return false;
	}
	return expression_tree_walker(node, collect_outer_cols, cols);
}

Bitmapset *
sift_batch_outer_cols(Node *expr)
{
	Bitmapset  *cols = NULL;

	collect_outer_cols(expr, &cols);
	return cols;
}

void
sift_pipe_batch_eval_filters(const SiftPipeBatch *b, ExprContext *ecxt, TupleTableSlot *slot,
							 const Bitmapset *cols, SiftBatchFilter *filters, int nfilters)
{
	const uint16 n = b->nrows;
	const uint32 nwords = (n + 63) / 64;

	for (int f = 0; f < nfilters; f++)
		memset(filters[f].mask, 0, (Size) nwords * sizeof(uint64));
	for (uint32 w = 0; w < nwords; w++)
	{
		uint64		bits = b->sel->all_active ? (w + 1 < nwords || (n & 63) == 0 ? ~UINT64CONST(0) : (UINT64CONST(1) << (n & 63)) - 1) : b->sel->mask[w];

		for (; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + (uint32) __builtin_ctzll(bits));
			MemoryContext old;

			ResetExprContext(ecxt);
			old = MemoryContextSwitchTo(ecxt->ecxt_per_tuple_memory);
			sift_pipe_batch_slot_cols(b, r, cols, slot);
			ecxt->ecxt_outertuple = slot;
			for (int f = 0; f < nfilters; f++)
			{
				bool		fnull;
				Datum		fd = ExecEvalExpr(filters[f].state, ecxt, &fnull);

				if (!fnull && DatumGetBool(fd))
					filters[f].mask[w] |= UINT64CONST(1) << (r & 63);
			}
			MemoryContextSwitchTo(old);
		}
	}
}

/* ---- SiftBatchPuller (direct producer, SiftUnion Append streamer, or SlotToBatch) ---- */

void
sift_batch_puller_init(SiftBatchPuller *p, EState *estate, PlanState *ps, MemoryContext cx)
{
	PlanState  *unwrapped = unwrap_passthrough(ps);

	memset(p, 0, sizeof(*p));
	p->estate = estate;
	p->ps = ps;
	p->prod = sift_batch_lookup(estate, ps);
	if (p->prod != NULL)
		return;
	/* SiftUnion: stream SiftPipeBatch chunks directly across Append arms without tuple round-trips */
	if (unwrapped != NULL && IsA(unwrapped, AppendState))
	{
		AppendState *as = (AppendState *) unwrapped;

		if (as->as_nplans > 0 && as->as_syncdone == false && as->as_pstate == NULL && as->ps.qual == NULL)
		{
			p->narms = as->as_nplans;
			p->union_arms = as->appendplans;
			p->arm_pullers = MemoryContextAllocZero(cx, (Size) p->narms * sizeof(SiftBatchPuller *));
			for (int i = 0; i < p->narms; i++)
			{
				p->arm_pullers[i] = MemoryContextAllocZero(cx, sizeof(SiftBatchPuller));
				sift_batch_puller_init(p->arm_pullers[i], estate, as->appendplans[i], cx);
			}
		}
	}
}

bool
sift_batch_pull(SiftBatchPuller *p, SiftPipeBatch *out)
{
	if (p->eof)
		return false;
	if (p->prod != NULL)
	{
		if (p->prod->next(p->prod->ctx, out))
		{
			p->batches_direct++;
			return true;
		}
		p->eof = true;
		return false;
	}
	if (p->arm_pullers != NULL)
	{
		while (p->cur_arm < p->narms)
		{
			if (sift_batch_pull(p->arm_pullers[p->cur_arm], out))
			{
				p->batches_direct += p->arm_pullers[p->cur_arm]->prod != NULL;
				p->batches_adapted += p->arm_pullers[p->cur_arm]->prod == NULL;
				return true;
			}
			p->cur_arm++;
		}
		p->eof = true;
		return false;
	}
	/* SlotToBatch adapter for arbitrary PostgreSQL child PlanStates */
	sift_pipe_batch_reset(out);
	while (out->nrows < SIFT_VEC_LEN)
	{
		TupleTableSlot *slot;

		CHECK_FOR_INTERRUPTS();
		slot = ExecProcNode(p->ps);
		if (TupIsNull(slot))
		{
			p->eof = true;
			break;
		}
		sift_pipe_batch_append_slot(out, slot);
	}
	if (out->nrows == 0)
		return false;
	sift_pipe_batch_finalize(out);
	p->batches_adapted++;
	return true;
}

void
sift_batch_puller_reset(SiftBatchPuller *p)
{
	p->eof = false;
	p->cur_arm = 0;
	if (p->prod != NULL && p->prod->reset != NULL)
		p->prod->reset(p->prod->ctx);
	if (p->arm_pullers != NULL)
		for (int i = 0; i < p->narms; i++)
			sift_batch_puller_reset(p->arm_pullers[i]);
}

void
sift_batch_puller_free(SiftBatchPuller *p)
{
	if (p->arm_pullers != NULL)
	{
		for (int i = 0; i < p->narms; i++)
		{
			sift_batch_puller_free(p->arm_pullers[i]);
			pfree(p->arm_pullers[i]);
		}
		pfree(p->arm_pullers);
	}
	memset(p, 0, sizeof(*p));
}

/* ---- SiftBatchEmitter (BatchToSlot) ---- */

void
sift_batch_emitter_reset(SiftBatchEmitter *e)
{
	e->pos = 0;
	e->have_batch = false;
	if (e->initialized)
		sift_pipe_batch_reset(&e->batch);
}

void
sift_batch_emitter_free(SiftBatchEmitter *e)
{
	if (e->initialized)
		sift_pipe_batch_free(&e->batch);
	memset(e, 0, sizeof(*e));
}
