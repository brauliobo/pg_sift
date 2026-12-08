/* check-memory: allow-allocs at most STREAM_MAX_CELLS per arm of the current fact, with a hash_mem limit on variable-width keys */
#include "postgres.h"

#include "commands/explain.h"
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
#include "col/f2/agg/unnest/two_stream_par.h"
#include "core/compat.h"
#include "core/limits.h"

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
	StreamPar *par;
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
fold_output(StreamFold *f, const StreamArm *arm, const Datum *key, uint32 valid, const Datum *agg, uint32 agg_valid)
{
	const int nkeys = arm->state->spec->nkeys;
	Datum values[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];
	bool nulls[SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];

	for (int o = 0; o < f->plan->nout; o++)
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

			nulls[o] = ((valid >> k) & 1) == 0;
			values[o] = nulls[o] ? 0 : key[k];
		}
		else
		{
			values[o] = agg[slot - nkeys];
			nulls[o] = ((agg_valid >> (slot - nkeys)) & 1) == 0;
		}
	}
	fold_cell(f, values, nulls);
}

static void
finish_fact(void *arg)
{
	StreamFold *f = arg;
	const StreamPlan *p = f->plan;
	const SiftAggSpec *spec = p->base->state->spec;
	MemoryContext old = MemoryContextSwitchTo(f->rcx);

	for (int a = 0; a < p->narms; a++)
	{
		StreamCell *cells = f->cell + a * STREAM_MAX_CELLS;

		for (int c = 0; c < f->counts[a]; c++)
		{
			const StreamCell *cell = &cells[c];
			Datum agg[STREAM_MAX_AGGS];
			uint32 valid = 0;

			for (int j = 0; j < spec->naggs; j++)
			{
				const AggAcc *acc = &cell->acc[j];
				const bool avg = spec->agg[j].kind == SAGG_AVG;
				const int64 n = avg ? fsum_count(acc) : acc->n;

				agg[j] = avg && n > 0 ? Float8GetDatum((fsum_value(acc) + 0.0) / (double) n) : Int64GetDatum(n);
				valid |= (uint32) (!avg || n > 0) << j;
			}
			fold_output(f, &p->arm[a], cell->key, cell->valid, agg, valid);
		}
		f->counts[a] = 0;
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(f->rcx);
	f->have_fact = false;
	f->bytes = 0;
}

static void
stream_par_emit(void *arg, int a, uint16 row, SiftVec *const *keys, uint32 valid, const Datum *agg, uint32 agg_valid)
{
	StreamFold *f = arg;
	const StreamArm *arm = &f->plan->arm[a];
	const SiftAggSpec *spec = f->plan->base->state->spec;
	char short_text[SIFT_AGG_MAX_KEYS][VARATT_SHORT_MAX];
	Datum key[SIFT_AGG_MAX_KEYS] = {0};
	uint32 owned = 0;

	for (uint32 m = valid; m != 0; m &= m - 1)
	{
		const int k = __builtin_ctz(m);
		const SiftVec *v = keys[k];

		if (v->type == SVEC_STRVIEW || v->type == SVEC_DICT32)
		{
			const SiftStrRef str = sift_two_stream_string(v, row);

			if (str.len <= VARATT_SHORT_MAX - VARHDRSZ_SHORT)
			{
				SET_VARSIZE_SHORT(short_text[k], str.len + VARHDRSZ_SHORT);
				memcpy(VARDATA_SHORT(short_text[k]), str.p, str.len);
				key[k] = PointerGetDatum(short_text[k]);
			}
			else
			{
				key[k] = PointerGetDatum(cstring_to_text_with_len((const char *) str.p, str.len));
				owned |= UINT32_C(1) << k;
			}
		}
		else
			key[k] = sift_agg_native_datum(v, row, spec->key[k].typid, 0);
	}
	fold_output(f, arm, key, valid, agg, agg_valid);
	for (uint32 m = owned; m != 0; m &= m - 1)
		pfree(DatumGetPointer(key[__builtin_ctz(m)]));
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
		else if (v->type == SVEC_STRVIEW || v->type == SVEC_DICT32)
		{
			const SiftStrRef str = sift_two_stream_string(v, r);

			key[k].str = (const char *) str.p;
			key[k].len = str.len;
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
stream_serial(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args, const uint64 (*keep)[SIFT_VEC_WORDS])
{
	StreamFold *f = arg;
	const StreamPlan *p = f->plan;
	const SiftAggSpec *spec = p->base->state->spec;
	const int id = p->base->id;
	const int64 max_rows = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);
	uint64 eval[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint32 strings = 0, jsonb = 0, r;
	SiftBatchIter it;

	if (f->rejected)
		return;
	if (keep == NULL)
	{
		for (int j = 0; j < spec->naggs; j++)
			if (p->filter[j].npred > 0)
				sift_clause_eval(&p->filter[j], args + sift_agg_spec_fvec(spec), bs->n_raw, bs->mask, eval[j]);
		keep = eval;
	}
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
				const bool avg = spec->agg[j].kind == SAGG_AVG;

				if (!sift_two_stream_accumulate(&cell->acc[j], avg, avg ? score[j] : 0, max_rows))
				{
					f->rejected = true;
					break;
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

static void
stream_batch(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	StreamFold *f = arg;

	if (!f->rejected && f->par != NULL &&
		sift_two_stream_par_batch(f->par, bs, keys, args))
		return;
	sift_two_stream_par_flush(f->par);
	stream_serial(f, bs, keys, args, NULL);
}

static void
stream_lookup_codes(UnRun *u)
{
	const UnStream *st = &u->st[0];
	SiftF2PullGroup *group = &u->ps.group[0];

	for (int c = 0; c < group->nchild; c++)
		if (group->child[c].type == SVEC_STRVIEW && !OidIsValid(st->el->col_valid_type[st->child_slot[c]]))
			group->child[c].type = SVEC_DICT32;
}

static bool
stream_scan(const StreamPlan *plan, TwoFold *fold, const TwoDirectInput *inputs, TwoHash *spine, TupleTableSlot *probe,
			const List *spine_keys, bool complete, MemoryContext cx)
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
	stream_lookup_codes(u);
	u->stream_rejected = &f.rejected;
	u->pipe->sink = stream_batch;
	u->pipe->sink_arg = &f;
	u->ps.router = src->router;
	sift_f2_unnest_xtest_open(u);
	u->pull = sift_f2_pull_begin(u->host, u->snap, &u->ps);
	/* Each ID belongs to one visible fact. Unfused arms and routed scans can revisit it. */
	f.par = sift_two_stream_par_new(plan, f.budget, stream_serial, finish_fact, stream_par_emit, &f, &f.rejected,
										spine == NULL ? fold : NULL, inputs, complete && src->router == NULL);
	PG_TRY();
	{
		while (!f.rejected && (b = sift_f2_pull_next(u->pull)) != NULL)
		{
			CHECK_FOR_INTERRUPTS();
			sift_f2_unnest_batch(u, b);
		}
		sift_two_stream_par_flush(f.par);
		if (f.have_fact && !f.rejected)
			finish_fact(&f);
	}
	PG_FINALLY();
	{
		sift_two_stream_par_close(f.par);
	}
	PG_END_TRY();
	sift_two_fold_set_stream_parallel_batches(fold, sift_two_stream_par_batches(f.par));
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

TwoFold *
sift_two_stream(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
				ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, TwoHash *shared_hash, int *streamed)
{
	const int n = list_length(arms);
	TupleDesc arm_desc = ExecGetResultType(linitial(arms));
	MemoryContext plan_cx, old;
	StreamPlan *plan;
	TwoDirectInput *in;
	volatile uint32 opened = 0;
	TwoHash *volatile hash = shared_hash;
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
	plan->outer = spec;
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
			if (hash == NULL && spine != NULL)
				hash = sift_two_hash_new(dim, spine, hash_cx, plan_cx, true);
			if (hash != NULL)
				probe = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(arm_desc, &TTSOpsVirtual));
			if (hash == NULL || !sift_two_hash_spilled(hash))
			{
				fold = sift_two_fold_new(spec, inputs, fold_cx, plan_cx, desc);
				if (stream_scan(plan, fold, in, hash, probe, dim == NIL ? NIL : lsecond(dim), plan->narms == n, plan_cx))
				{
					close_stars(plan, opened);
					opened = 0;
					for (int a = 0; a < plan->narms; a++)
						sift_agg_fuse_detach(&plan->arm[a].state->arm);
					for (int a = plan->narms; a < n; a++)
						sift_two_fold_arm(fold, list_nth(arms, a), hash);
					if (shared_hash == NULL && hash != NULL && sift_two_hash_left(hash))
						for (TupleTableSlot *sp = sift_two_hash_unmatched(hash); sp != NULL; sp = sift_two_hash_unmatched(hash))
							sift_two_fold_values(fold, in, NULL, NULL, sp);
					ok = true;
				}
			}
		}
	}
	PG_FINALLY();
	{
		if (shared_hash == NULL && hash != NULL)
			sift_two_hash_close(hash);
		if (probe != NULL)
			ExecDropSingleTupleTableSlot(probe);
		close_stars(plan, opened);
		if (!ok && fold != NULL)
			sift_agg_group_free(sift_two_fold_group(fold));
	}
	PG_END_TRY();
	if (!ok && shared_hash == NULL && hash != NULL)
		ExecReScan(spine);
	if (ok)
		*streamed = plan->narms;
done:
	MemoryContextSwitchTo(old);
	if (!ok)
		MemoryContextDelete(plan_cx);
	return ok ? fold : NULL;
}

void
sift_two_stream_explain(int arms, uint64 batches, ExplainState *es)
{
	if (arms > 0)
		ExplainPropertyInteger("Streamed Arms", NULL, arms, es);
	if (batches > 0)
		ExplainPropertyUInteger("Parallel Stream Batches", NULL, batches, es);
}
