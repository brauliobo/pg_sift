/* check-memory: allow-allocs dynamic per-arm cells of the current fact, bounded by hash_mem */
#include "postgres.h"

#include "commands/explain.h"
#include "miscadmin.h"
#include "optimizer/clauses.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/acc.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/two_stream_outer.h"
#include "core/compat.h"
#include "core/limits.h"

typedef struct StreamCell
{
	Datum key[SIFT_AGG_MAX_KEYS];
	uint32 valid;
	AggAcc acc[STREAM_MAX_AGGS];
} StreamCell;

typedef struct StreamArmCells
{
	StreamCell *cells;
	uint32		count;
	uint32		cap;
	uint32	   *ht;
	uint32		ht_mask;
	bool		ht_dirty;
} StreamArmCells;

typedef struct StreamFold
{
	const StreamPlan *plan;
	StreamPar *par;
	StreamOuterPlan outer_plan;
	StreamOuterBatch *outer;
	uint16 outer_fact;
	TwoFold *fold;
	const TwoDirectInput *inputs;
	TwoHash *spine;
	TupleTableSlot *probe;
	const List *spine_keys;
	TupleTableSlot *last_spine;
	bool reuse_spine;
	bool probed_spine;
	SiftAggGenKeys *codes;
	uint32 coded;
	MemoryContext cell_cx;
	StreamArmCells *arm;
	uint32 active_arms;
	Datum id;
	uint64 budget;
	uint64 cell_bytes;
	bool have_fact;
	bool id_valid;
	bool rejected;
} StreamFold;

static bool
probe_unchanged(const StreamFold *f, const Datum *values, const bool *nulls)
{
	foreach_node(Var, v, f->spine_keys)
	{
		const int i = v->varattno - 1;

		if (f->probe->tts_isnull[i] != nulls[i] || (!nulls[i] && f->probe->tts_values[i] != values[i]))
			return false;
	}
	return true;
}

static void
fold_cell(StreamFold *f, const Datum *values, const bool *nulls)
{
	if (f->spine == NULL)
	{
		sift_two_fold_values(f->fold, f->inputs, values, nulls, NULL);
		return;
	}
	if (f->probed_spine && probe_unchanged(f, values, nulls))
	{
		if (f->last_spine != NULL)
			sift_two_fold_values(f->fold, f->inputs, values, nulls, f->last_spine);
		return;
	}

	ExecClearTuple(f->probe);
	foreach_node(Var, v, f->spine_keys)
	{
		const int i = v->varattno - 1;

		f->probe->tts_values[i] = values[i];
		f->probe->tts_isnull[i] = nulls[i];
	}
	sift_two_hash_probe(f->spine, ExecStoreVirtualTuple(f->probe));
	TupleTableSlot *spine = sift_two_hash_next(f->spine);

	f->last_spine = spine;
	f->probed_spine = f->reuse_spine;
	while (spine != NULL)
	{
		sift_two_fold_values(f->fold, f->inputs, values, nulls, spine);
		spine = sift_two_hash_next(f->spine);
		if (spine != NULL)
			f->probed_spine = false;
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

static StreamCell *find_cell(StreamFold *f, int arm, const Datum *key, uint32 valid);

static void
finish_fact(void *arg)
{
	StreamFold *f = arg;
	const StreamPlan *p = f->plan;
	const SiftAggSpec *spec = p->base->state->spec;
	const int64 max_rows = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);

	for (int ci = 0; ci < p->nchildren; ci++)
	{
		const int a = p->children[ci];
		const StreamArm *arm = &p->arm[a];
		const StreamArmCells *pa = &f->arm[p->rollup_parent[a]];

		for (uint32 c = 0; c < pa->count; c++)
		{
			const StreamCell *src = &pa->cells[c];

			if ((src->valid & arm->notnull) != arm->notnull)
				continue;
			StreamCell *dst = find_cell(f, a, src->key, src->valid & arm->key_mask);

			if (dst == NULL)
			{
				f->rejected = true;
				return;
			}
			for (int j = 0; j < spec->naggs; j++)
			{
				const bool avg = spec->agg[j].kind == SAGG_AVG;

				if (!sift_two_stream_combine(&dst->acc[j], &src->acc[j], avg, max_rows))
				{
					f->rejected = true;
					return;
				}
			}
		}
	}
	if (f->outer != NULL)
	{
		uint32		total_cells = 0;

		for (int a = 0; a < p->narms; a++)
			if (((f->active_arms >> a) & 1) != 0)
				total_cells += f->arm[a].count;
		if (total_cells > 0)
		{
			if (f->outer_fact == UINT16_MAX || !sift_two_stream_outer_can_fit(f->outer, total_cells))
			{
				sift_two_stream_outer_emit(f->fold, f->outer, f->codes, f->coded);
				sift_two_stream_outer_reset(f->outer);
				f->outer_fact = 0;
			}
			const uint16 fact = ++f->outer_fact;

			for (int a = 0; a < p->narms && !sift_two_stream_outer_full(f->outer); a++)
			{
				const StreamArmCells *ac = &f->arm[a];

				if (((f->active_arms >> a) & 1) == 0)
					continue;

				for (uint32 c = 0; c < ac->count && !sift_two_stream_outer_full(f->outer); c++)
				{
					const StreamCell *cell = &ac->cells[c];
					StreamParContResult row;

					row.arm = (uint8) a;
					row.key_valid = cell->valid;
					for (uint32 m = cell->valid; m != 0; m &= m - 1)
					{
						const int k = __builtin_ctz(m);

						row.key[k] = ((f->coded >> k) & 1) ? DatumGetInt64(cell->key[k]) :
							sift_two_stream_outer_datum_word(spec->key[k].typid, cell->key[k]);
					}
					row.agg_valid = 0;
					for (int j = 0; j < spec->naggs; j++)
					{
						const AggAcc *acc = &cell->acc[j];
						const bool avg = spec->agg[j].kind == SAGG_AVG;
						const int64 n = avg ? fsum_count(acc) : acc->n;

						if (avg)
							row.agg[j].avg = n > 0 ? (fsum_value(acc) + 0.0) / (double) n : 0.0;
						else
							row.agg[j].count = n;
						row.agg_valid |= (uint32) (!avg || n > 0) << j;
					}
					sift_two_stream_outer_add_words(f->outer, &row, fact);
				}
			}
			if (!sift_two_stream_outer_full(f->outer))
			{
				for (int a = 0; a < p->narms; a++)
				{
					StreamArmCells *ac = &f->arm[a];

					sift_two_stream_ht_reset(ac->ht, ac->ht_mask, &ac->count, &ac->ht_dirty);
				}
				f->have_fact = false;
				return;
			}
			/* Single fact overflowed an empty outer batch: reset and fold this fact directly. */
			sift_two_stream_outer_reset(f->outer);
			f->outer_fact = 0;
		}
	}
	for (int a = 0; a < p->narms; a++)
	{
		StreamArmCells *ac = &f->arm[a];

		if (((f->active_arms >> a) & 1) != 0)
			for (uint32 c = 0; c < ac->count; c++)
			{
				const StreamCell *cell = &ac->cells[c];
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
				Datum keys[SIFT_AGG_MAX_KEYS];

				for (uint32 m = cell->valid; m != 0; m &= m - 1)
				{
					const int k = __builtin_ctz(m);

					keys[k] = ((f->coded >> k) & 1) ?
						sift_agg_genkeys_datum(f->codes, k, DatumGetInt64(cell->key[k])) : cell->key[k];
				}
				fold_output(f, &p->arm[a], keys, cell->valid, agg, valid);
			}
		sift_two_stream_ht_reset(ac->ht, ac->ht_mask, &ac->count, &ac->ht_dirty);
	}
	f->have_fact = false;
}

static void
emit_par_row(StreamFold *f, int a, uint16 row, SiftVec *const *keys, const int64 *words,
			 uint32 valid, const Datum *agg, uint32 agg_valid)
{
	const StreamArm *arm = &f->plan->arm[a];
	const SiftAggSpec *spec = f->plan->base->state->spec;
	Datum		key[SIFT_AGG_MAX_KEYS];

	for (uint32 m = valid; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		key[k] = keys != NULL
			? sift_two_stream_key(keys[k], spec->key[k].typid, row, f->codes, f->coded, k)
			: sift_two_stream_word_datum(words[k], spec->key[k].typid, f->codes, f->coded, k);
	}
	fold_output(f, arm, key, valid, agg, agg_valid);
}

static void
stream_par_emit(void *arg, int a, uint16 row, SiftVec *const *keys, uint32 valid, const Datum *agg, uint32 agg_valid)
{
	emit_par_row(arg, a, row, keys, NULL, valid, agg, agg_valid);
}

static void
stream_par_emit_words(void *arg, int a, const int64 *words, uint32 valid, const Datum *agg, uint32 agg_valid)
{
	emit_par_row(arg, a, 0, NULL, words, valid, agg, agg_valid);
}

static inline uint64
hash_cell_key(const Datum *key, uint32 valid, uint32 compare)
{
	uint64		h = sift_two_stream_mix64(valid);

	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		h ^= sift_two_stream_mix64((uint64) key[k] + (uint64) k * UINT64CONST(0x9e3779b97f4a7c15));
	}
	return h;
}

static inline bool
cell_keys_match(const StreamCell *c, const Datum *key, uint32 valid, uint32 compare)
{
	if (c->valid != valid)
		return false;
	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		if (c->key[k] != key[k])
			return false;
	}
	return true;
}

static bool
arm_rehash(StreamFold *f, StreamArmCells *ac, uint32 new_ht_cap, int id_slot)
{
	const Size	old_bytes = ac->ht != NULL ? (Size) (ac->ht_mask + 1) * sizeof(uint32) : 0;
	const Size	new_bytes = (Size) new_ht_cap * sizeof(uint32);
	uint32	   *ht;

	if (f->cell_bytes - old_bytes + new_bytes > f->budget)
		return false;
	ht = MemoryContextAllocZero(f->cell_cx, new_bytes);
	if (ac->ht != NULL)
		pfree(ac->ht);
	ac->ht = ht;
	ac->ht_mask = new_ht_cap - 1;
	ac->ht_dirty = true;
	f->cell_bytes = f->cell_bytes - old_bytes + new_bytes;
	for (uint32 j = 0; j < ac->count; j++)
	{
		const StreamCell *c = &ac->cells[j];
		const uint32 cmp = c->valid & ~(UINT32_C(1) << id_slot);
		uint32		s = (uint32) hash_cell_key(c->key, c->valid, cmp) & ac->ht_mask;

		while (ht[s] != 0)
			s = (s + 1) & ac->ht_mask;
		ht[s] = j + 1;
	}
	return true;
}

static StreamCell *
find_cell(StreamFold *f, int arm, const Datum *key, uint32 valid)
{
	StreamArmCells *ac = &f->arm[arm];
	const int	id_slot = f->plan->base->id;
	const uint32 compare = valid & ~(UINT32_C(1) << id_slot);
	uint32		slot = 0;

	if (ac->count < STREAM_HASH_MIN && !ac->ht_dirty)
	{
		for (uint32 j = 0; j < ac->count; j++)
			if (cell_keys_match(&ac->cells[j], key, valid, compare))
				return &ac->cells[j];
	}
	else
	{
		if (!ac->ht_dirty)
		{
			if (ac->ht == NULL)
			{
				if (!arm_rehash(f, ac, Max(ac->cap * 2, 64), id_slot))
					return NULL;
			}
			else
			{
				ac->ht_dirty = true;
				for (uint32 j = 0; j < ac->count; j++)
				{
					const StreamCell *c = &ac->cells[j];
					const uint32 cmp = c->valid & ~(UINT32_C(1) << id_slot);

					sift_two_stream_ht_put(ac->ht, ac->ht_mask, hash_cell_key(c->key, c->valid, cmp), j);
				}
			}
		}
		slot = (uint32) hash_cell_key(key, valid, compare) & ac->ht_mask;
		while (ac->ht[slot] != 0)
		{
			StreamCell *c = &ac->cells[ac->ht[slot] - 1];

			if (cell_keys_match(c, key, valid, compare))
				return c;
			slot = (slot + 1) & ac->ht_mask;
		}
	}
	if (ac->count == ac->cap)
	{
		const uint32 new_cap = ac->cap * 2;
		const Size	old_bytes = (Size) ac->cap * sizeof(StreamCell);
		const Size	new_bytes = (Size) new_cap * sizeof(StreamCell);

		if (f->cell_bytes - old_bytes + new_bytes > f->budget)
			return NULL;
		ac->cells = repalloc(ac->cells, new_bytes);
		ac->cap = new_cap;
		f->cell_bytes = f->cell_bytes - old_bytes + new_bytes;
	}
	if (ac->ht_dirty && (ac->count + 1) * 2 > ac->ht_mask + 1)
	{
		if (!arm_rehash(f, ac, (ac->ht_mask + 1) * 2, id_slot))
			return NULL;
		slot = (uint32) hash_cell_key(key, valid, compare) & ac->ht_mask;
		while (ac->ht[slot] != 0)
			slot = (slot + 1) & ac->ht_mask;
	}
	{
		const uint32 idx = ac->count++;
		StreamCell *cell = &ac->cells[idx];

		cell->valid = valid;
		for (uint32 m = valid; m != 0; m &= m - 1)
			cell->key[__builtin_ctz(m)] = key[__builtin_ctz(m)];
		memset(cell->acc, 0, f->plan->base->state->spec->naggs * sizeof(*cell->acc));
		if (ac->ht_dirty)
			ac->ht[slot] = idx + 1;
		return cell;
	}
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
	uint32 r;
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
	/* A pull batch owns each visible version of a fact. Expanding a list and the eligible joins preserves parent order. */
	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
	{
		Datum key[SIFT_AGG_MAX_KEYS];
		double score[STREAM_MAX_AGGS];
		uint32 valid = 0, take = 0;

		for (int k = 0; k < spec->nkeys; k++)
			if (sift_vec_valid_at(keys[k], r))
			{
				const Oid typid = ((f->coded >> k) & 1) ? INT8OID : spec->key[k].typid;

				valid |= UINT32_C(1) << k;
				key[k] = sift_agg_native_datum(keys[k], r, typid, 0);
			}
		const bool id_valid = ((valid >> id) & 1) != 0;
		const Datum row_id = id_valid ? key[id] : (Datum) 0;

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
		for (int ri = 0; ri < p->nroots; ri++)
		{
			const int a = p->roots[ri];
			const StreamArm *arm = &p->arm[a];

			if ((arm->notnull & valid) != arm->notnull)
				continue;
			StreamCell *cell = find_cell(f, a, key, valid & arm->key_mask);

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
		if (f->rejected)
			return;
	}
}

static void
stream_batch(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	StreamFold *f = arg;

	if (f->rejected || bs->n_active == 0)
		return;
	if (f->codes != NULL)
	{
		SiftBatchIter it;
		SiftBatchSel bounded;
		const uint64 bytes = sift_agg_genkeys_bytes(f->codes);

		sift_batch_iter_init(&it, bs);
		if (bytes >= f->budget ||
			!sift_agg_genkeys_slice(f->codes, bs, keys, f->budget - bytes, &it, &bounded) || bounded.n_active != bs->n_active)
		{
			f->rejected = true;
			return;
		}
		keys = sift_agg_genkeys_apply(f->codes, bs, keys, true);
		if (sift_agg_genkeys_bytes(f->codes) > f->budget)
		{
			f->rejected = true;
			return;
		}
	}
	if (f->par != NULL)
	{
		if (f->have_fact)
		{
			SiftBatchIter it;
			uint32		r;

			sift_batch_iter_init(&it, bs);
			if (sift_batch_iter_next(&it, &r))
			{
				const int	id = f->plan->base->id;
				const Oid	typid = ((f->coded >> id) & 1) ? INT8OID : f->plan->base->state->spec->key[id].typid;
				const bool	id_valid = sift_vec_valid_at(keys[id], r);
				const Datum row_id = id_valid ? sift_agg_native_datum(keys[id], r, typid, 0) : (Datum) 0;

				if (f->id_valid == id_valid && f->id == row_id)
				{
					stream_serial(f, bs, keys, args, NULL);
					return;
				}
				finish_fact(f);
			}
		}
		if (sift_two_stream_par_batch(f->par, bs, keys, args))
			return;
		sift_two_stream_par_flush(f->par, false);
	}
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
stable_spine_keys(const StreamPlan *plan, const List *spine_keys, uint32 coded)
{
	foreach_node(Var, v, spine_keys)
	{
		if (get_typbyval(v->vartype))
			continue;
		for (int a = 0; a < plan->narms; a++)
		{
			const StreamArm *arm = &plan->arm[a];
			const StreamOutput *out = &arm->out[v->varattno - 1];

			if (out->constant == NULL && (out->slot >= arm->state->spec->nkeys || ((coded >> arm->key[out->slot]) & 1) == 0))
				return false;
		}
	}
	return true;
}

static bool
stream_cov_gran_skip(void *arg, const SiftF2GranOffer *o)
{
	const SiftTwoCoverage *cov = (const SiftTwoCoverage *) arg;
	const SiftTwoGranCov *e = sift_two_cov_find(cov, o->desc->part_gen, o->g);

	return e != NULL && e->whole_granule &&
		(e->arm_mask & cov->all_arms_mask) == cov->all_arms_mask;
}

static bool
stream_scan(const StreamPlan *plan, TwoFold *fold, const TwoDirectInput *inputs, TwoHash *spine, TupleTableSlot *probe,
			const List *spine_keys, const SiftTwoCoverage *cov, bool complete, MemoryContext cx)
{
	SiftAggState *st = plan->base->state;
	const SiftAggScanSrc *src = st->sources;
	const Size bytes = (Size) plan->narms * STREAM_INIT_CELLS * sizeof(StreamCell);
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
		.cell_cx = scan_cx,.active_arms = plan->narms == 32 ? UINT32_MAX : (UINT32_C(1) << plan->narms) - 1,
		.budget = budget,.cell_bytes = bytes};
	int nkeys = src->nkeys;
	ScanKey keys = src->keys;

	f.arm = palloc0(plan->narms * sizeof(*f.arm));
	for (int a = 0; a < plan->narms; a++)
	{
		f.arm[a].cells = palloc(STREAM_INIT_CELLS * sizeof(StreamCell));
		f.arm[a].cap = STREAM_INIT_CELLS;
	}
	f.codes = sift_agg_genkeys_new(scan_cx, st->spec, true);
	for (int k = 0; f.codes != NULL && k < st->spec->nkeys; k++)
		if (sift_agg_genkeys_is(f.codes, k))
			f.coded |= UINT32_C(1) << k;
	f.reuse_spine = spine != NULL && stable_spine_keys(plan, spine_keys, f.coded);
	*spec = *src->spec;
	*x = *spec->ext;
	x->resid = plan->resid;
	spec->ext = x;
	if (st->star != NULL && src->index != NULL)
		keys = sift_agg_star_scan_keys(st->star, src->index, keys, 0, src->ops->zone->in_keys_max, &nkeys);
	sift_f2_unnest_open(u, spec, NULL, src->heap, src->index, keys, nkeys, st->css.ss.ps.state->es_snapshot, &st->stats, st->star);
	if (cov != NULL)
	{
		bool		need_date = false;

		u->two_cov = cov;
		u->cov_date_col = -1;
		for (int i = 0; i < cov->nentries; i++)
			if (!cov->entries[i].whole_granule && cov->entries[i].nmonths > 0)
			{
				need_date = true;
				break;
			}
		if (need_date)
		{
			for (int i = 0; i < u->ncols; i++)
				if (u->cols[i].leaf == cov->date_leaf && !u->cols[i].month &&
					!u->cols[i].json && u->cols[i].mask == 0)
				{
					u->cov_date_col = i;
					break;
				}
			if (u->cov_date_col < 0)
				f.rejected = true;
		}
		u->ps.gran_sink = stream_cov_gran_skip;
		u->ps.gran_arg = unconstify(SiftTwoCoverage *, cov);
	}
	if (!f.rejected && !u->where_empty)
	{
		stream_lookup_codes(u);
		u->stream_rejected = &f.rejected;
		u->pipe->sink = stream_batch;
		u->pipe->sink_arg = &f;
		u->ps.router = src->router;
		sift_f2_unnest_xtest_open(u);
		u->pull = sift_f2_pull_begin(u->host, u->snap, &u->ps);
		/* Each ID belongs to one visible fact. Unfused arms and routed scans can revisit it. */
		const bool	has_outer = fold != NULL &&
			sift_two_stream_outer_plan(&f.outer_plan, plan, inputs, fold, spine, spine_keys,
									   f.codes, f.coded, complete && src->router == NULL);

		if (cov == NULL || !cov->partial_arms)
			f.par = sift_two_stream_par_new(plan, f.codes, f.coded, stream_serial, finish_fact, stream_par_emit,
											stream_par_emit_words, &f, &f.rejected, fold, has_outer ? &f.outer_plan : NULL);
		if (f.par == NULL && has_outer)
		{
			const Size	outer_bytes = sift_two_stream_outer_size(&f.outer_plan);

			if (f.cell_bytes + outer_bytes <= f.budget)
			{
				f.outer = sift_two_stream_outer_new(&f.outer_plan, 0);
				f.cell_bytes += outer_bytes;
				sift_two_fold_partials(fold, f.outer_plan.disjoint);
			}
		}
		PG_TRY();
		{
			while (!f.rejected && (b = sift_f2_pull_next(u->pull)) != NULL)
			{
				CHECK_FOR_INTERRUPTS();
				if (cov != NULL && cov->partial_arms)
				{
					uint32		mask = cov->all_arms_mask;

					if (b->part != NULL)
					{
						const SiftTwoGranCov *e = sift_two_cov_find(cov, b->part->part_gen, b->granule);

						if (e != NULL && e->whole_granule)
							mask &= ~e->arm_mask;
					}
					if (mask == 0)
						continue;
					if (mask != f.active_arms)
					{
						if (f.have_fact)
							finish_fact(&f);
						f.active_arms = mask;
					}
				}
				sift_f2_unnest_batch(u, b);
			}
			sift_two_stream_par_flush(f.par, true);
			if (f.have_fact && !f.rejected)
				finish_fact(&f);
			if (f.outer != NULL && !f.rejected)
				sift_two_stream_outer_emit(f.fold, f.outer, f.codes, f.coded);
		}
		PG_FINALLY();
		{
			sift_two_stream_outer_free(f.outer);
			sift_two_stream_par_close(f.par);
		}
		PG_END_TRY();
		sift_two_fold_set_stream_parallel_batches(fold, sift_two_stream_par_batches(f.par));
		sift_f2_unnest_pull_end(u);
	}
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
	return sift_two_stream_rank(arm->state->spec);
}

static void
close_stars(const StreamPlan *plan, uint32 opened)
{
	for (uint32 m = opened; m != 0; m &= m - 1)
		sift_agg_star_close(plan->arm[__builtin_ctz(m)].state->star);
}

bool
sift_two_stream_can_add(List *arms, List *id_attnos, PlanState *cand, int cand_id, MemoryContext cx)
{
	const int	n = list_length(arms);
	TupleDesc	arm_desc;
	MemoryContext probe_cx, old;
	StreamArm	arm_buf[32] = {0};
	StreamPlan	plan = {.arm = arm_buf, .narms = n + 1};
	bool		ok = false;

	if (n < 1 || n >= 32 || list_length(id_attnos) != n || cand == NULL || cand_id <= 0 || sift_agg_exact_float)
		return false;
	arm_desc = ExecGetResultType(linitial(arms));
	if (arm_desc->natts > SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS || ExecGetResultType(cand)->natts != arm_desc->natts)
		return false;
	plan.nout = arm_desc->natts;
	probe_cx = sift_mem_allocset_create(cx, "sift two stream probe");
	old = MemoryContextSwitchTo(probe_cx);
	foreach_ptr(PlanState, node, arms)
	{
		const int	a = foreach_current_index(node);

		if (!sift_two_stream_arm(&plan.arm[a], node, list_nth_int(id_attnos, a), plan.nout))
			goto done;
		if (plan.base == NULL || base_rank(&plan.arm[a]) > base_rank(plan.base))
			plan.base = &plan.arm[a];
	}
	if (!sift_two_stream_arm(&plan.arm[n], cand, cand_id, plan.nout))
		goto done;
	if (base_rank(&plan.arm[n]) > base_rank(plan.base))
		plan.base = &plan.arm[n];
	ok = sift_two_stream_match(&plan) && plan.narms == n + 1;
done:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(probe_cx);
	return ok;
}

TwoFold *
sift_two_stream_cov(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
					ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, TwoHash *shared_hash,
					TwoFold *existing_fold, const SiftTwoCoverage *cov, int *streamed)
{
	const int n = list_length(arms);
	/* a hybrid residual streams only boundary rows, so it pays off even for one arm */
	const int min_arms = cov != NULL ? 1 : 2;
	TupleDesc arm_desc = ExecGetResultType(linitial(arms));
	MemoryContext plan_cx, old;
	StreamPlan *plan;
	TwoDirectInput *in;
	volatile uint32 opened = 0;
	TwoHash *volatile hash = shared_hash;
	TupleTableSlot *volatile probe = NULL;
	TwoFold *volatile fold = existing_fold;
	volatile bool ok = false;

	if (n < min_arms || n > 32 || list_length(id_attnos) != n || sift_agg_exact_float ||
		arm_desc->natts > SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS || (dim != NIL && !spine_supported(dim, arm_desc->natts)))
		return NULL;
	plan_cx = sift_mem_allocset_create(cx, "sift two streaming");
	old = MemoryContextSwitchTo(plan_cx);
	plan = palloc0(sizeof(*plan));
	plan->arm = palloc0(n * sizeof(*plan->arm));
	plan->narms = n;
	plan->nout = arm_desc->natts;
	plan->outer = spec;
	plan->residual = cov != NULL;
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
	if (plan->narms < min_arms || !sift_two_stream_match(plan) || (in = sift_two_fold_direct_inputs(inputs, plan->nout)) == NULL)
		goto done;
	if (cov != NULL && plan->narms != n)
		goto done;
	PG_TRY();
	{
		const int	base_idx = (int) (plan->base - plan->arm);

		if (plan->base->state->star != NULL)
		{
			SiftAggState *bst = plan->base->state;

			opened |= UINT32_C(1) << base_idx;
			if (sift_agg_star_open(bst->star, 0, bst->nsources) != SSO_SCAN || !sift_agg_star_one_pass(bst->star))
				plan->narms = 0;
			else
				sift_agg_scope_route_bind_star(bst->spec, bst->sources, bst->nsources, bst->star,
											   bst->css.ss.ps.state->es_snapshot, bst->css.ss.ps.state->es_query_cxt);
		}
		for (int a = 0; a < plan->narms; a++)
		{
			SiftAggState *st = plan->arm[a].state;

			if (a == base_idx || st->star == NULL)
				continue;
			opened |= UINT32_C(1) << a;
			if (sift_agg_star_open(st->star, 0, st->nsources) != SSO_SCAN || !sift_agg_star_one_pass(st->star))
				plan->narms = a;
			else
			{
				sift_agg_scope_route_bind_star(st->spec, st->sources, st->nsources, st->star,
											   st->css.ss.ps.state->es_snapshot, st->css.ss.ps.state->es_query_cxt);
				if (!sift_agg_scope_routers_equal(&plan->base->state->sources[0], &st->sources[0]))
					plan->narms = a;
			}
		}
		if (plan->narms >= min_arms && (cov == NULL || plan->narms == n) &&
			plan->base < plan->arm + plan->narms && sift_two_stream_bind(plan))
		{
			if (hash == NULL && spine != NULL)
				hash = sift_two_hash_new(dim, spine, hash_cx, plan_cx, true);
			if (hash != NULL)
				probe = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(arm_desc, &TTSOpsVirtual));
			if (hash == NULL || !sift_two_hash_spilled(hash))
			{
				if (fold == NULL)
					fold = sift_two_fold_new(spec, inputs, fold_cx, plan_cx, desc);
				if (stream_scan(plan, fold, in, hash, probe, dim == NIL ? NIL : lsecond(dim), cov,
								existing_fold == NULL && plan->narms == n, plan_cx))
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
		if (!ok && existing_fold == NULL && fold != NULL)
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

TwoFold *
sift_two_stream(const SiftAggSpec *spec, List *inputs, List *arms, List *id_attnos, List *dim, PlanState *spine,
				ExprContext *fold_cx, ExprContext *hash_cx, MemoryContext cx, TupleDesc desc, TwoHash *shared_hash, int *streamed)
{
	return sift_two_stream_cov(spec, inputs, arms, id_attnos, dim, spine, fold_cx, hash_cx, cx, desc, shared_hash, NULL, NULL, streamed);
}

void
sift_two_stream_explain(int arms, uint64 batches, ExplainState *es)
{
	if (arms > 0)
		ExplainPropertyInteger("Streamed Arms", NULL, arms, es);
	if (batches > 0)
		ExplainPropertyUInteger("Parallel Stream Batches", NULL, batches, es);
}
