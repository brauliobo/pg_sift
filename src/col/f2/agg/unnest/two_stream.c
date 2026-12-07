/* check-memory: allow-allocs at most STREAM_MAX_CELLS per arm of the current fact, with a hash_mem limit on variable-width keys */
#include "postgres.h"

#include "miscadmin.h"
#include "optimizer/clauses.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/memutils.h"

#include "agg/acc.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/settings.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/two_stream.h"
#include "core/limits.h"

#define STREAM_MAX_CELLS 64

typedef struct StreamCell
{
	Datum key[SIFT_AGG_MAX_KEYS];
	uint32 valid;
	AggAcc acc[STREAM_MAX_AGGS];
} StreamCell;

typedef struct StreamKey
{
	Datum value;
	const char *str;
	uint32 len;
	Pointer owned;
} StreamKey;

typedef struct StreamFold
{
	const StreamPlan *plan;
	TwoFold *fold;
	const TwoDirectInput *inputs;
	TwoHash *spine;
	TupleTableSlot *probe;
	const List *spine_keys;
	MemoryContext rcx;
	StreamCell *cell;
	uint8 *counts;
	Datum id;
	uint64 bytes;
	uint64 budget;
	bool have_fact;
	bool id_valid;
	bool rejected;
} StreamFold;

static void
fold_cell(StreamFold *f, const Datum *values, const bool *nulls)
{
	if (f->spine == NULL)
		sift_two_fold_values(f->fold, f->inputs, values, nulls, NULL);
	else
	{
		TupleTableSlot *spine;

		ExecClearTuple(f->probe);
		foreach_node(Var, v, f->spine_keys)
		{
			const int i = v->varattno - 1;

			f->probe->tts_values[i] = values[i];
			f->probe->tts_isnull[i] = nulls[i];
		}
		sift_two_hash_probe(f->spine, ExecStoreVirtualTuple(f->probe));
		while ((spine = sift_two_hash_next(f->spine)) != NULL)
			sift_two_fold_values(f->fold, f->inputs, values, nulls, spine);
	}
}

static void
finish_fact(StreamFold *f)
{
	const StreamPlan *p = f->plan;
	const SiftAggSpec *spec = p->base->state->spec;
	MemoryContext old = MemoryContextSwitchTo(f->rcx);

	for (int a = 0; a < p->narms; a++)
	{
		const StreamArm *arm = &p->arm[a];
		const int nkeys = arm->state->spec->nkeys;
		StreamCell *cells = f->cell + a * STREAM_MAX_CELLS;

		for (int c = 0; c < f->counts[a]; c++)
		{
			const StreamCell *cell = &cells[c];
			Datum agg[STREAM_MAX_AGGS];
			bool agg_null[STREAM_MAX_AGGS] = {false};
			Datum values[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];
			bool nulls[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];

			for (int j = 0; j < spec->naggs; j++)
			{
				const AggAcc *acc = &cell->acc[j];

				if (spec->agg[j].kind == SAGG_AVG)
				{
					const int64 n = fsum_count(acc);

					agg_null[j] = n == 0;
					agg[j] = n == 0 ? 0 : Float8GetDatum((fsum_value(acc) + 0.0) / (double) n);
				}
				else
					agg[j] = Int64GetDatum(acc->n);
			}
			for (int o = 0; o < p->nout; o++)
			{
				const StreamOutput *out = &arm->out[o];
				const int slot = out->slot;

				if (out->constant != NULL)
				{
					values[o] = out->constant->constvalue;
					nulls[o] = out->constant->constisnull;
				}
				else if (slot < nkeys)
				{
					const int k = arm->key[slot];

					values[o] = cell->key[k];
					nulls[o] = (cell->valid & (UINT32_C(1) << k)) == 0;
				}
				else
				{
					values[o] = agg[slot - nkeys];
					nulls[o] = agg_null[slot - nkeys];
				}
			}
			fold_cell(f, values, nulls);
		}
		f->counts[a] = 0;
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(f->rcx);
	f->have_fact = false;
	f->bytes = 0;
}

static bool
matches(const StreamCell *cell, const StreamKey *key, uint32 valid, uint32 strings, uint32 jsonb)
{
	if (cell->valid != valid)
		return false;
	for (uint32 m = valid; m != 0; m &= m - 1)
	{
		const int k = __builtin_ctz(m);

		if ((strings >> k) & 1)
		{
			const text *value = (const struct varlena *) DatumGetPointer(cell->key[k]);

			if (VARSIZE_ANY_EXHDR(value) != key[k].len || memcmp(VARDATA_ANY(value), key[k].str, key[k].len) != 0)
				return false;
		}
		else if ((jsonb >> k) & 1)
		{
			Jsonb *a = (Jsonb *) DatumGetPointer(cell->key[k]);
			Jsonb *b = (Jsonb *) DatumGetPointer(key[k].value);

			if (compareJsonbContainers(&a->root, &b->root) != 0)
				return false;
		}
		else if (cell->key[k] != key[k].value)
			return false;
	}
	return true;
}

static StreamCell *
find_cell(StreamFold *f, int arm, const StreamKey *key, uint32 valid, uint32 strings, uint32 jsonb)
{
	StreamCell *cells = f->cell + arm * STREAM_MAX_CELLS;
	const int n = f->counts[arm];

	for (int j = 0; j < n; j++)
		if (matches(&cells[j], key, valid, strings, jsonb))
			return &cells[j];
	if (n == STREAM_MAX_CELLS)
		return NULL;
	StreamCell *cell = &cells[n];
	MemoryContext old = MemoryContextSwitchTo(f->rcx);

	cell->valid = valid;
	for (uint32 m = valid; m != 0; m &= m - 1)
	{
		const int k = __builtin_ctz(m);

		if (((strings | jsonb) >> k) & 1)
		{
			f->bytes += (strings >> k) & 1 ? key[k].len + VARHDRSZ : VARSIZE_ANY(DatumGetPointer(key[k].value));
			if (f->bytes > f->budget)
			{
				MemoryContextSwitchTo(old);
				return NULL;
			}
			cell->key[k] = (strings >> k) & 1 ? PointerGetDatum(cstring_to_text_with_len(key[k].str, key[k].len)) :
				PointerGetDatum(PG_DETOAST_DATUM_COPY(key[k].value));
		}
		else
			cell->key[k] = key[k].value;
	}
	MemoryContextSwitchTo(old);
	memset(cell->acc, 0, sizeof(cell->acc));
	f->counts[arm]++;
	return cell;
}

static uint32
read_keys(const SiftAggSpec *spec, SiftVec *const *keys, StreamKey *key, uint32 strings, uint32 jsonb, uint32 r)
{
	uint32 valid = 0;

	for (int k = 0; k < spec->nkeys; k++)
	{
		const SiftVec *v = keys[k];

		if (!sift_vec_valid_at(v, r))
			continue;
		valid |= UINT32_C(1) << k;
		key[k].owned = NULL;
		if ((jsonb >> k) & 1)
		{
			const Datum d = sift_agg_native_datum(v, r, spec->key[k].typid, 0);
			Jsonb *value = DatumGetJsonbP(d);

			key[k].value = JsonbPGetDatum(value);
			key[k].owned = (Pointer) value != DatumGetPointer(d) ? (Pointer) value : NULL;
		}
		else if (!((strings >> k) & 1))
			key[k].value = sift_agg_native_datum(v, r, spec->key[k].typid, 0);
		else if (v->type == SVEC_STRVIEW)
		{
			const SiftStrView *sv = &((const SiftStrView *) v->data)[r];

			key[k].str = sift_vstr_bytes(sv);
			key[k].len = sv->len;
		}
		else if (v->type == SVEC_DICT32)
		{
			const SiftGranuleDict *d = v->dict;
			const uint32 i = ((const uint32 *) v->data)[r];

			key[k].str = d->bytes + d->off[i];
			key[k].len = d->off[i + 1] - d->off[i];
		}
		else
		{
			const Datum d = sift_agg_native_datum(v, r, spec->key[k].typid, 0);
			const text *str = DatumGetTextPP(d);

			key[k].str = VARDATA_ANY(str);
			key[k].len = VARSIZE_ANY_EXHDR(str);
			key[k].owned = (Pointer) str != DatumGetPointer(d) ? (Pointer) str : NULL;
		}
	}
	return valid;
}

static void
stream_batch(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	StreamFold *f = arg;
	const StreamPlan *p = f->plan;
	const SiftAggSpec *spec = p->base->state->spec;
	const int id = p->base->id;
	uint64 keep[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint32 strings = 0, jsonb = 0, r;
	SiftBatchIter it;

	if (f->rejected)
		return;
	for (int j = 0; j < spec->naggs; j++)
		if (p->filter[j].npred > 0)
			sift_clause_eval(&p->filter[j], args + sift_agg_spec_fvec(spec), bs->n_raw, bs->mask, keep[j]);
	for (int k = 0; k < spec->nkeys; k++)
		if (sift_agg_class(spec->key[k].typid) == SAGG_C_TEXT)
			strings |= UINT32_C(1) << k;
		else if (spec->key[k].typid == JSONBOID)
			jsonb |= UINT32_C(1) << k;
	/* A pull batch owns each visible version of a fact. Expanding a list and the eligible joins preserves parent order. */
	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
	{
		StreamKey key[SIFT_AGG_MAX_KEYS];
		const uint32 valid = read_keys(spec, keys, key, strings, jsonb, r);
		double score[STREAM_MAX_AGGS];
		uint32 take = 0;

		const bool id_valid = ((valid >> id) & 1) != 0;
		const Datum row_id = id_valid ? key[id].value : (Datum) 0;

		if (f->have_fact && (f->id_valid != id_valid || f->id != row_id))
			finish_fact(f);
		f->id = row_id;
		f->id_valid = id_valid;
		f->have_fact = true;
		for (int j = 0; j < spec->naggs; j++)
			if ((p->filter[j].npred == 0 || ((keep[j][r >> 6] >> (r & 63)) & 1)) &&
				(args[j] == NULL || sift_vec_valid_at(args[j], r)))
			{
				take |= UINT32_C(1) << j;
				if (spec->agg[j].kind == SAGG_AVG)
					score[j] = DatumGetFloat8(sift_agg_native_datum(args[j], r, FLOAT8OID, 0));
			}
		for (int a = 0; a < p->narms; a++)
		{
			const StreamArm *arm = &p->arm[a];

			if ((arm->notnull & valid) != arm->notnull)
				continue;
			StreamCell *cell = find_cell(f, a, key, valid & arm->key_mask, strings, jsonb);

			if (cell == NULL)
			{
				f->rejected = true;
				break;
			}
			for (uint32 m = take; m != 0; m &= m - 1)
			{
				const int j = __builtin_ctz(m);
				AggAcc *acc = &cell->acc[j];

				acc->n++;
				if (spec->agg[j].kind == SAGG_AVG)
				{
					fsum_add(acc, score[j]);
					if (fsum_may_overflow(acc, false) || fsum_count(acc) >= sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS))
					{
						f->rejected = true;
						break;
					}
				}
			}
			if (f->rejected)
				break;
		}
		for (uint32 m = valid & (strings | jsonb); m != 0; m &= m - 1)
			if (key[__builtin_ctz(m)].owned != NULL)
				pfree(key[__builtin_ctz(m)].owned);
		if (f->rejected)
			return;
	}
}

static bool
stream_scan(const StreamPlan *plan, TwoFold *fold, const TwoDirectInput *inputs, TwoHash *spine, TupleTableSlot *probe,
			const List *spine_keys, MemoryContext cx)
{
	SiftAggState *st = plan->base->state;
	const SiftAggScanSrc *src = st->sources;
	const Size bytes = (Size) plan->narms * STREAM_MAX_CELLS * sizeof(StreamCell);
	const uint64 budget = get_hash_memory_limit();

	if (bytes > budget)
		return false;
	MemoryContext scan_cx = sift_mem_allocset_create(cx, "sift two streaming scan");
	MemoryContext old = MemoryContextSwitchTo(scan_cx);
	SiftAggSpec *spec = palloc(sizeof(*spec));
	SiftAggExt *x = palloc(sizeof(*x));
	UnRun *u = sift_palloc0_aligned(UnRun, 1);
	const SiftF2ExtBatch *b;
	StreamFold f = {.plan = plan,.fold = fold,.inputs = inputs,.spine = spine,.probe = probe,.spine_keys = spine_keys,
		.rcx = sift_mem_allocset_create(scan_cx, "sift two streaming fact"),.budget = budget - bytes};
	int nkeys = src->nkeys;
	ScanKey keys = src->keys;

	f.cell = palloc(bytes);
	f.counts = palloc0(plan->narms * sizeof(*f.counts));
	*spec = *src->spec;
	*x = *spec->ext;
	x->resid = plan->resid;
	spec->ext = x;
	if (st->star != NULL && src->index != NULL)
		keys = sift_agg_star_scan_keys(st->star, src->index, keys, 0, src->ops->zone->in_keys_max, &nkeys);
	sift_f2_unnest_open(u, spec, NULL, src->heap, src->index, keys, nkeys, st->css.ss.ps.state->es_snapshot, &st->stats, st->star);
	u->stream_rejected = &f.rejected;
	u->pipe->sink = stream_batch;
	u->pipe->sink_arg = &f;
	u->ps.router = src->router;
	sift_f2_unnest_xtest_open(u);
	u->pull = sift_f2_pull_begin(u->host, u->snap, &u->ps);
	while (!f.rejected && (b = sift_f2_pull_next(u->pull)) != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		sift_f2_unnest_batch(u, b);
		if (f.have_fact && !f.rejected)
			finish_fact(&f);
	}
	sift_f2_unnest_pull_end(u);
	sift_f2_unnest_close(u);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scan_cx);
	return !f.rejected;
}

static bool
spine_supported(List *dim, int nout)
{
	const List *keys = lsecond(dim), *ops = lfourth(dim);

	if (lfourth(ops) != NIL)
		return false;
	foreach_ptr(Node, n, keys)
		if (!IsA(n, Var) || ((const Var *) n)->varattno <= 0 || ((const Var *) n)->varattno > nout)
			return false;
	return true;
}

static int
base_rank(const StreamArm *arm)
{
	const SiftAggSpec *spec = arm->state->spec;

	return spec->ext->ndims * (SIFT_AGG_MAX_KEYS + 1) + spec->nkeys;
}

static void
close_stars(const StreamPlan *plan, uint32 opened)
{
	for (uint32 m = opened; m != 0; m &= m - 1)
		sift_agg_star_close(plan->arm[__builtin_ctz(m)].state->star);
}

static void
fold_remaining(List *arms, int streamed, TwoFold *fold, const TwoDirectInput *in, TwoHash *hash)
{
	foreach_ptr(PlanState, arm, arms)
	{
		if (foreach_current_index(arm) < streamed)
			continue;
		for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
		{
			if (hash == NULL)
				sift_two_fold_cell(fold, cell, NULL);
			else
			{
				TupleTableSlot *spine;

				sift_two_hash_probe(hash, cell);
				while ((spine = sift_two_hash_next(hash)) != NULL)
					sift_two_fold_cell(fold, cell, spine);
			}
		}
	}
	if (hash != NULL && sift_two_hash_left(hash))
	{
		TupleTableSlot *spine;

		while ((spine = sift_two_hash_unmatched(hash)) != NULL)
			sift_two_fold_values(fold, in, NULL, NULL, spine);
	}
}

TwoFold *
sift_two_stream(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
				ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, int *streamed)
{
	const int n = list_length(arms);
	TupleDesc arm_desc = ExecGetResultType(linitial(arms));
	MemoryContext plan_cx, old;
	StreamPlan *plan;
	TwoDirectInput *in;
	volatile uint32 opened = 0;
	TwoHash *volatile hash = NULL;
	TupleTableSlot *volatile probe = NULL;
	TwoFold *volatile fold = NULL;
	volatile bool ok = false;

	if (n < 2 || n > 32 || list_length(id_attnos) != n || sift_agg_exact_float ||
		arm_desc->natts > SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS || (dim != NIL && !spine_supported(dim, arm_desc->natts)))
		return NULL;
	plan_cx = sift_mem_allocset_create(cx, "sift two streaming");
	old = MemoryContextSwitchTo(plan_cx);
	plan = palloc0(sizeof(*plan));
	plan->arm = palloc0(n * sizeof(*plan->arm));
	plan->narms = n;
	plan->nout = arm_desc->natts;
	foreach_ptr(PlanState, node, arms)
	{
		const int a = foreach_current_index(node);

		if (!sift_two_stream_arm(&plan->arm[a], node, list_nth_int(id_attnos, a), plan->nout))
		{
			plan->narms = a;
			break;
		}
		if (plan->base == NULL || base_rank(&plan->arm[a]) > base_rank(plan->base))
			plan->base = &plan->arm[a];
	}
	if (plan->narms < 2 || !sift_two_stream_match(plan) || (in = sift_two_fold_direct_inputs(inputs, plan->nout)) == NULL)
		goto done;
	PG_TRY();
	{
		for (int a = 0; a < plan->narms; a++)
		{
			SiftAggState *st = plan->arm[a].state;

			if (st->star == NULL)
				continue;
			opened |= UINT32_C(1) << a;
			if (sift_agg_star_open(st->star, 0, st->nsources) != SSO_SCAN || !sift_agg_star_one_pass(st->star))
				plan->narms = a;
		}
		if (plan->narms >= 2 && plan->base < plan->arm + plan->narms && sift_two_stream_bind(plan))
		{
			if (spine != NULL)
			{
				hash = sift_two_hash_new(dim, spine, hash_cx, plan_cx, true);
				probe = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(arm_desc, &TTSOpsVirtual));
			}
			if (hash == NULL || !sift_two_hash_spilled(hash))
			{
				fold = sift_two_fold_new(spec, inputs, fold_cx, plan_cx, desc);
				if (stream_scan(plan, fold, in, hash, probe, dim == NIL ? NIL : lsecond(dim), plan_cx))
				{
					close_stars(plan, opened);
					opened = 0;
					for (int a = 0; a < plan->narms; a++)
						sift_agg_fuse_detach(&plan->arm[a].state->arm);
					fold_remaining(arms, plan->narms, fold, in, hash);
					ok = true;
				}
			}
		}
	}
	PG_FINALLY();
	{
		if (hash != NULL)
			sift_two_hash_close(hash);
		if (probe != NULL)
			ExecDropSingleTupleTableSlot(probe);
		close_stars(plan, opened);
		if (!ok && fold != NULL)
			sift_agg_group_free(sift_two_fold_group(fold));
	}
	PG_END_TRY();
	if (!ok && hash != NULL)
		ExecReScan(spine);
	if (ok)
		*streamed = plan->narms;
done:
	MemoryContextSwitchTo(old);
	if (!ok)
		MemoryContextDelete(plan_cx);
	return ok ? fold : NULL;
}
