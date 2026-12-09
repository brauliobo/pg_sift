/* check-memory: allow-allocs a work_mem bounded ring of owned vectors and partial groups, and scratch per worker */
#include "postgres.h"

#include <pthread.h>

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/settings.h"
#include "col/f2/agg/unnest/two_stream_outer.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/par/pool.h"

#define STREAM_PAR_MIN_ROWS 512
#define STREAM_PAR_MAX_SLOTS 4

typedef struct StreamParCell
{
	AggAcc acc[STREAM_MAX_AGGS];
	uint32 valid;
	uint16 row;
} StreamParCell;

typedef struct StreamParBatch
{
	MemoryContext cx;
	SiftVec keyvec[SIFT_AGG_MAX_KEYS];
	SiftVec argvec[STREAM_MAX_AGGS];
	SiftVec *keys[SIFT_AGG_MAX_KEYS];
	SiftVec *args[STREAM_MAX_AGGS];
	SiftVec *word_keys[SIFT_AGG_MAX_KEYS];
	SiftVec codevec[SIFT_AGG_MAX_KEYS];
	uint64 keep[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint16 rows[SIFT_VEC_LEN];
	uint16 fact[SIFT_VEC_LEN];
	uint16 nresult[SIFT_VEC_LEN];
	uint16 nfacts;
	uint16 nraw;
	uint16 nrows;
	bool finished;
	bool rejected;
	bool helped;
	StreamParResult *result;
	StreamOuterBatch *outer;
} StreamParBatch;

struct StreamPar
{
	const StreamPlan *plan;
	const SiftAggSpec *spec;
	const SiftAggGenKeys *codes;
	int64 max_rows;
	int threads;
	int nslots;
	uint32 coded;
	uint32 averages;
	pthread_mutex_t mu;
	pthread_cond_t work;
	pthread_cond_t ready;
	uint64 published;
	uint64 claimed;
	uint64 released;
	bool stopped;
	bool started;
	uint64 batches;
	StreamParCell *cells;
	StreamParBatch *batch;
	TwoFold *fold;
	StreamOuterPlan outer;
	StreamParSerial serial;
	void (*finish_fact)(void *);
	StreamParEmit emit;
	void *arg;
	bool *rejected;
};

static bool
word_type(SiftVecType type)
{
	return type == SVEC_I64 || type == SVEC_I32 || type == SVEC_BOOL;
}

static bool
keys_equal(const StreamPar *p, const StreamParBatch *b, uint32 valid, uint16 left, uint16 right)
{
	for (uint32 m = valid; m != 0; m &= m - 1)
	{
		const int k = __builtin_ctz(m);
		const Oid type = ((p->coded >> k) & 1) ? INT8OID : p->spec->key[k].typid;

		if (sift_two_stream_word(b->word_keys[k], type, left) != sift_two_stream_word(b->word_keys[k], type, right))
			return false;
	}
	return true;
}

static StreamParCell *
find_cell(const StreamPar *p, const StreamParBatch *b, StreamParCell *cells, uint8 *count, uint16 row, uint32 valid)
{
	for (int j = 0; j < *count; j++)
		if (cells[j].valid == valid && keys_equal(p, b, valid & ~(UINT32_C(1) << p->plan->base->id), row, cells[j].row))
			return &cells[j];
	if (*count == STREAM_MAX_CELLS)
		return NULL;
	StreamParCell *cell = &cells[(*count)++];

	cell->valid = valid;
	cell->row = row;
	memset(cell->acc, 0, p->spec->naggs * sizeof(*cell->acc));
	return cell;
}

static bool
fold_fact(const StreamPar *p, StreamParBatch *b, StreamParCell *cells, uint16 f)
{
	const int narms = p->plan->narms;
	const uint16 first = b->fact[f], end = b->fact[f + 1];
	uint8 counts[32] = {0};
	uint16 nresult = 0;

	for (uint16 i = first; i < end; i++)
	{
		const uint16 row = b->rows[i];
		uint32 valid = 0, take = 0;
		double score[STREAM_MAX_AGGS];

		for (int k = 0; k < p->spec->nkeys; k++)
			valid |= (uint32) sift_vec_valid_at(b->word_keys[k], row) << k;
		for (int j = 0; j < p->spec->naggs; j++)
			if (((b->keep[j][row >> 6] >> (row & 63)) & 1) &&
				(b->args[j] == NULL || sift_vec_valid_at(b->args[j], row)))
			{
				take |= UINT32_C(1) << j;
				if ((p->averages >> j) & 1)
					score[j] = ((const double *) b->args[j]->data)[row];
			}
		for (int a = 0; a < narms; a++)
		{
			const StreamArm *arm = &p->plan->arm[a];

			if ((valid & arm->notnull) != arm->notnull)
				continue;
			StreamParCell *cell = find_cell(p, b, cells + a * STREAM_MAX_CELLS, &counts[a], row, valid & arm->key_mask);

			if (cell == NULL)
				return false;
			for (uint32 m = take; m != 0; m &= m - 1)
			{
				const int j = __builtin_ctz(m);
				const bool avg = (p->averages >> j) & 1;

				if (!sift_two_stream_accumulate(&cell->acc[j], avg, avg ? score[j] : 0, p->max_rows))
					return false;
			}
		}
	}
	for (int a = 0; a < narms; a++)
		for (int c = 0; c < counts[a]; c++)
		{
			const StreamParCell *cell = &cells[a * STREAM_MAX_CELLS + c];
			StreamParResult *out = &b->result[first * narms + nresult++];

			out->arm = a;
			out->row = cell->row;
			out->key_valid = cell->valid;
			out->agg_valid = 0;
			for (int j = 0; j < p->spec->naggs; j++)
			{
				const AggAcc *acc = &cell->acc[j];
				const bool avg = (p->averages >> j) & 1;
				const int64 n = avg ? fsum_count(acc) : acc->n;

				if (avg)
					out->agg[j].avg = n == 0 ? 0.0 : (fsum_value_unchecked(acc) + 0.0) / (double) n;
				else
					out->agg[j].count = n;
				out->agg_valid |= (uint32) (!avg || n > 0) << j;
			}
			if (b->outer != NULL)
				sift_two_stream_outer_add(b->outer, b->keys, b->word_keys, out, f);
		}
	b->nresult[f] = nresult;
	return true;
}

static void
fold_batch(const StreamPar *p, StreamParBatch *b, int worker)
{
	StreamParCell *cells = p->cells + worker * p->plan->narms * STREAM_MAX_CELLS;

	if (b->outer != NULL)
		sift_two_stream_outer_reset(b->outer);
	for (uint16 f = 1; f < b->nfacts - 1; f++)
		if (!fold_fact(p, b, cells, f))
		{
			b->rejected = true;
			break;
		}
}

static void
stream_stop(void *arg)
{
	StreamPar *p = arg;

	pthread_mutex_lock(&p->mu);
	p->stopped = true;
	pthread_cond_broadcast(&p->work);
	pthread_mutex_unlock(&p->mu);
}

static void
run_batch(StreamPar *p, int worker)
{
	StreamParBatch *b = &p->batch[p->claimed++ % p->nslots];

	pthread_mutex_unlock(&p->mu);
	fold_batch(p, b, worker);
	pthread_mutex_lock(&p->mu);
	b->helped = worker > 0;
	b->finished = true;
	pthread_cond_signal(&p->ready);
}

static void
stream_work(int worker, void *arg)
{
	StreamPar *p = arg;

	pthread_mutex_lock(&p->mu);
	while (!p->stopped)
	{
		if (p->claimed < p->published)
			run_batch(p, worker);
		else
			pthread_cond_wait(&p->work, &p->mu);
	}
	pthread_mutex_unlock(&p->mu);
}

static SiftBatchSel
slice(const StreamParBatch *b, uint16 first, uint16 end)
{
	SiftBatchSel out = {.n_raw = b->nraw,.n_active = end - first,.has_sel = true};

	for (uint16 i = first; i < end; i++)
	{
		const uint16 row = b->rows[i];

		out.sel[i - first] = row;
		out.mask[row >> 6] |= UINT64CONST(1) << (row & 63);
	}
	return out;
}

static void
emit_batch(StreamPar *p, const StreamParBatch *b)
{
	const SiftBatchSel head = slice(b, 0, b->fact[1]);
	const SiftBatchSel tail = slice(b, b->fact[b->nfacts - 1], b->nrows);

	p->serial(p->arg, &head, b->word_keys, b->args, b->keep);
	if (*p->rejected)
		return;
	p->finish_fact(p->arg);
	if (b->outer == NULL || !sift_two_stream_outer_emit(p->fold, b->outer, b->keys))
		for (uint16 f = 1; f < b->nfacts - 1; f++)
		{
			const StreamParResult *result = &b->result[b->fact[f] * p->plan->narms];

			for (int i = 0; i < b->nresult[f]; i++)
			{
				Datum agg[STREAM_MAX_AGGS];

				for (int j = 0; j < p->spec->naggs; j++)
					agg[j] = ((p->averages >> j) & 1) ? Float8GetDatum(result[i].agg[j].avg) : Int64GetDatum(result[i].agg[j].count);
				p->emit(p->arg, result[i].arm, result[i].row, b->keys, result[i].key_valid, agg, result[i].agg_valid);
			}
		}
	p->serial(p->arg, &tail, b->word_keys, b->args, b->keep);
}

/* Only the leader reclaims slots, in scan order, with both boundary facts still on the serial path. */
static void
reclaim(StreamPar *p, uint64 keep)
{
	while (!*p->rejected && p->published - p->released > keep)
	{
		StreamParBatch *b = &p->batch[p->released % p->nslots];

		CHECK_FOR_INTERRUPTS();
		pthread_mutex_lock(&p->mu);
		while (!b->finished)
			if (p->claimed < p->published)
				run_batch(p, 0);
			else
				pthread_cond_wait(&p->ready, &p->mu);
		pthread_mutex_unlock(&p->mu);
		CHECK_FOR_INTERRUPTS();
		if (b->rejected)
			*p->rejected = true;
		else
		{
			p->batches += b->helped;
			emit_batch(p, b);
		}
		p->released++;
	}
}

StreamPar *
sift_two_stream_par_new(const StreamPlan *plan, const SiftAggGenKeys *codes, uint32 coded, StreamParSerial serial, void (*finish_fact)(void *),
						StreamParEmit emit, void *arg, bool *rejected, TwoFold *fold, const TwoDirectInput *inputs, bool disjoint)
{
	const SiftAggSpec *spec = plan->base->state->spec;
	const SiftAggSpec *outer = plan->outer;
	const Size cells = plan->narms * STREAM_MAX_CELLS * sizeof(StreamParCell);
	const Size results = plan->narms * SIFT_VEC_LEN * sizeof(StreamParResult);
	const uint64 mem = (uint64) work_mem * 1024;
	uint64 per_batch = sizeof(StreamParBatch) + results +
		(uint64) SIFT_VEC_LEN * (spec->nkeys * sizeof(SiftStrView) + spec->naggs * sizeof(double)) +
		(spec->nkeys + spec->naggs) * (SIFT_VEC_WORDS * sizeof(uint64) + 2 * SIFT_VEC_PAD);
	const int available = sift_par_pool_threads();
	uint32 averages = 0;

	if (available < 2 || sift_agg_exact_float || mem < sizeof(StreamPar) + 2 * (per_batch + cells))
		return NULL;
	StreamOuterPlan partial = {0};
	const Size partial_bytes = fold != NULL && sift_two_stream_outer_plan(&partial, plan, inputs, disjoint) ?
		sift_two_stream_outer_size(&partial) : 0;
	const bool use_partial = partial_bytes > 0 && mem >= sizeof(StreamPar) + 2 * (per_batch + partial_bytes + cells);

	if (use_partial)
		per_batch += partial_bytes;
	const int slots = Min((uint64) Min(available, STREAM_PAR_MAX_SLOTS), (mem - sizeof(StreamPar) - 2 * cells) / per_batch);
	const int threads = Min((uint64) Min(available, slots + 1), (mem - sizeof(StreamPar) - slots * per_batch) / cells);

	for (int j = 0; j < outer->naggs; j++)
	{
		const SiftAggKind kind = outer->agg[j].kind;

		if (kind != SAGG_AVG && kind != SAGG_SUM && kind != SAGG_COUNT && kind != SAGG_COUNT_STAR && kind != SAGG_COUNT_DISTINCT)
			return NULL;
	}
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_AVG)
			averages |= UINT32_C(1) << j;
	StreamPar *p = palloc0(sizeof(*p));

	p->plan = plan;
	p->fold = fold;
	p->outer = partial;
	p->spec = spec;
	p->codes = codes;
	p->coded = coded;
	p->max_rows = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);
	p->threads = threads;
	p->nslots = slots;
	p->averages = averages;
	p->cells = palloc((Size) threads * cells);
	p->batch = palloc0(slots * sizeof(*p->batch));
	if (use_partial)
		sift_two_fold_partials(fold, partial.disjoint);
	for (int i = 0; i < slots; i++)
	{
		StreamParBatch *b = &p->batch[i];

		b->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift streaming input batch");
		b->result = palloc(results);
		if (use_partial)
			b->outer = sift_two_stream_outer_new(&p->outer);
	}
	p->serial = serial;
	p->finish_fact = finish_fact;
	p->emit = emit;
	p->arg = arg;
	p->rejected = rejected;
	pthread_mutex_init(&p->mu, NULL);
	pthread_cond_init(&p->work, NULL);
	pthread_cond_init(&p->ready, NULL);
	return p;
}

static bool
split_facts(const StreamPar *p, StreamParBatch *b, const SiftBatchSel *bs, SiftVec *const *keys)
{
	const int k = p->plan->base->id;
	const SiftVec *v = keys[k];
	SiftBatchIter it;
	uint32 row;
	uint16 n = 0, nf = 0;
	int64 last = 0;
	bool last_valid = false;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &row))
	{
		const bool valid = sift_vec_valid_at(v, row);
		const int64 id = valid ? sift_two_stream_word(v, p->spec->key[k].typid, row) : 0;

		if (n == 0 || valid != last_valid || id != last)
		{
			Assert(nf < lengthof(b->fact));
			b->fact[nf++] = n;
		}
		b->rows[n++] = row;
		last = id;
		last_valid = valid;
	}
	b->nfacts = nf;
	b->nraw = bs->n_raw;
	b->nrows = n;
	return nf > 2 && b->fact[nf - 1] - b->fact[1] >= STREAM_PAR_MIN_ROWS;
}

static SiftVec
copy_vector(const SiftVec *v, const SiftBatchSel *bs, bool values)
{
	const Size bytes = bs->n_raw * sift_vec_cell_size(v->type);
	SiftVec copy = {.type = v->type,.len = bs->n_raw,.all_valid = v->all_valid,.dense = true};

	Assert(v->dense);
	if (!v->all_valid)
		copy.valid = palloc(sizeof(uint64) * SIFT_VEC_WORDS);
	if (copy.valid != NULL)
		memcpy(copy.valid, v->valid, sizeof(uint64) * ((bs->n_raw + 63) / 64));
	if (values)
	{
		copy.data = palloc_aligned(bytes + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		memcpy(copy.data, v->data, bytes);
	}
	return copy;
}

static void
copy_batch(const StreamPar *p, StreamParBatch *b, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		b->keyvec[k] = copy_vector(keys[k], bs, true);
		b->keys[k] = b->word_keys[k] = &b->keyvec[k];
		if (!((p->coded >> k) & 1))
			continue;
		const SiftVec *codes = &b->codevec[k];
		Datum *data = palloc_array(Datum, b->nraw);

		b->codevec[k] = b->keyvec[k];
		b->word_keys[k] = &b->codevec[k];
		b->keyvec[k].type = SVEC_DATUM;
		b->keyvec[k].data = data;
		for (uint16 i = 0; i < b->nrows; i++)
		{
			const uint16 r = b->rows[i];

			if (sift_vec_valid_at(codes, r))
				data[r] = sift_agg_genkeys_datum(p->codes, k, ((const int64 *) b->codevec[k].data)[r]);
		}
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		b->args[j] = args[j] == NULL ? NULL : &b->argvec[j];
		if (args[j] != NULL)
			b->argvec[j] = copy_vector(args[j], bs, (p->averages >> j) & 1);
		if (p->plan->filter[j].npred > 0)
			sift_clause_eval(&p->plan->filter[j], args + sift_agg_spec_fvec(p->spec), bs->n_raw, bs->mask, b->keep[j]);
		else
			memcpy(b->keep[j], bs->mask, sizeof(b->keep[j]));
	}
}

bool
sift_two_stream_par_batch(StreamPar *p, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	if (bs->n_active < STREAM_PAR_MIN_ROWS)
		return false;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		const SiftVecType type = keys[k]->type;

		if (!keys[k]->dense || !word_type(type))
			return false;
	}
	for (int j = 0; j < p->spec->naggs; j++)
		if (args[j] != NULL && (!args[j]->dense || (((p->averages >> j) & 1) && args[j]->type != SVEC_F64)))
			return false;
	reclaim(p, p->nslots - 1);
	if (*p->rejected)
		return true;
	StreamParBatch *b = &p->batch[p->published % p->nslots];

	if (!split_facts(p, b, bs, keys))
		return false;
	MemoryContextReset(b->cx);
	MemoryContext old = MemoryContextSwitchTo(b->cx);
	copy_batch(p, b, bs, keys, args);
	MemoryContextSwitchTo(old);
	b->finished = b->rejected = b->helped = false;
	if (!p->started)
	{
		sift_par_pool_start(p->threads, stream_work, stream_stop, p);
		p->started = true;
	}
	pthread_mutex_lock(&p->mu);
	p->published++;
	pthread_cond_signal(&p->work);
	pthread_mutex_unlock(&p->mu);
	return true;
}

void
sift_two_stream_par_flush(StreamPar *p)
{
	if (p != NULL)
		reclaim(p, 0);
}

void
sift_two_stream_par_close(StreamPar *p)
{
	if (p == NULL)
		return;
	if (p->started)
	{
		stream_stop(p);
		sift_par_pool_drain();
	}
	pthread_cond_destroy(&p->ready);
	pthread_cond_destroy(&p->work);
	pthread_mutex_destroy(&p->mu);
}

uint64
sift_two_stream_par_batches(const StreamPar *p)
{
	return p == NULL ? 0 : p->batches;
}
