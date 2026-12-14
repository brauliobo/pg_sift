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

#define STREAM_PAR_MIN_ROWS 128
#define STREAM_PAR_MAX_SLOTS 8

typedef struct StreamParCell
{
	AggAcc acc[STREAM_MAX_AGGS];
	uint32 valid;
	uint16 row;
} StreamParCell;

typedef struct StreamParBatch
{
	SiftVec keyvec[SIFT_AGG_MAX_KEYS];
	SiftVec argvec[STREAM_MAX_AGGS];
	SiftVec *keys[SIFT_AGG_MAX_KEYS];
	SiftVec *args[STREAM_MAX_AGGS];
	uint64 keep[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint16 rows[SIFT_VEC_LEN];
	uint16 fact[SIFT_VEC_LEN + 1];
	uint16 nresult[SIFT_VEC_LEN];
	uint16 nfacts;
	uint16 nrows;
	int64 last_id;
	bool last_valid;
	bool finished;
	bool rejected;
	bool has_overflow;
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
	uint16 *ht;
	StreamParBatch *pool;
	StreamParBatch *ring[STREAM_PAR_MAX_SLOTS];
	StreamParBatch *stage;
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

static inline uint64
hash_row_key(const StreamParBatch *b, uint32 valid, uint32 compare, uint16 row)
{
	uint64		h = sift_two_stream_mix64(valid);

	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		h ^= sift_two_stream_mix64((uint64) ((const int64 *) b->keys[k]->data)[row] +
								   (uint64) k * UINT64CONST(0x9e3779b97f4a7c15));
	}
	return h;
}

static bool
keys_equal(const StreamParBatch *b, uint32 compare, uint16 left, uint16 right)
{
	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);
		const int64 *vals = (const int64 *) b->keys[k]->data;

		if (vals[left] != vals[right])
			return false;
	}
	return true;
}

static StreamParCell *
find_cell(const StreamPar *p, const StreamParBatch *b, StreamParCell *cells, uint16 *ht, bool *ht_dirty, uint8 *count, uint16 row, uint32 valid)
{
	const uint32 compare = valid & ~(UINT32_C(1) << p->plan->base->id);
	const uint32 mask = STREAM_PAR_HT_CAP - 1;
	uint32		slot = 0;

	if (*count < STREAM_HASH_MIN && !*ht_dirty)
	{
		for (int j = 0; j < *count; j++)
			if (cells[j].valid == valid && keys_equal(b, compare, row, cells[j].row))
				return &cells[j];
	}
	else
	{
		if (!*ht_dirty)
		{
			memset(ht, 0, STREAM_PAR_HT_CAP * sizeof(uint16));
			for (int j = 0; j < *count; j++)
			{
				const uint32 cmp = cells[j].valid & ~(UINT32_C(1) << p->plan->base->id);
				uint32		s = (uint32) hash_row_key(b, cells[j].valid, cmp, cells[j].row) & mask;

				while (ht[s] != 0)
					s = (s + 1) & mask;
				ht[s] = (uint16) (j + 1);
			}
			*ht_dirty = true;
		}
		slot = (uint32) hash_row_key(b, valid, compare, row) & mask;
		while (ht[slot] != 0)
		{
			StreamParCell *c = &cells[ht[slot] - 1];

			if (c->valid == valid && keys_equal(b, compare, row, c->row))
				return c;
			slot = (slot + 1) & mask;
		}
	}
	if (*count == STREAM_MAX_CELLS)
		return NULL;
	{
		const uint8 idx = (*count)++;
		StreamParCell *cell = &cells[idx];

		cell->valid = valid;
		cell->row = row;
		memset(cell->acc, 0, p->spec->naggs * sizeof(*cell->acc));
		if (*ht_dirty)
			ht[slot] = (uint16) (idx + 1);
		return cell;
	}
}

/* Returns 1 on success, 0 on >STREAM_MAX_CELLS overflow (fact falls back to serial), -1 on float sum overflow. */
static int
fold_fact(const StreamPar *p, StreamParBatch *b, StreamParCell *cells, uint16 *ht_base, uint16 f)
{
	const int narms = p->plan->narms;
	const uint16 first = b->fact[f], end = b->fact[f + 1];
	uint8 counts[32] = {0};
	bool ht_dirty[32] = {0};
	uint16 nresult = 0;

	for (uint16 i = first; i < end; i++)
	{
		const uint16 row = b->rows[i];
		uint32 valid = 0, take = 0;
		double score[STREAM_MAX_AGGS];

		for (int k = 0; k < p->spec->nkeys; k++)
			valid |= (uint32) sift_vec_valid_at(b->keys[k], row) << k;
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
			StreamParCell *cell = find_cell(p, b, cells + a * STREAM_MAX_CELLS,
											ht_base + a * STREAM_PAR_HT_CAP, &ht_dirty[a],
											&counts[a], row, valid & arm->key_mask);

			if (cell == NULL)
				return 0;
			for (uint32 m = take; m != 0; m &= m - 1)
			{
				const int j = __builtin_ctz(m);
				const bool avg = (p->averages >> j) & 1;

				if (!sift_two_stream_accumulate(&cell->acc[j], avg, avg ? score[j] : 0, p->max_rows))
					return -1;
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
				sift_two_stream_outer_add(b->outer, b->keys, out, (uint16) (f + 1));
		}
	b->nresult[f] = nresult;
	return 1;
}

static void
fold_batch(const StreamPar *p, StreamParBatch *b, int worker)
{
	StreamParCell *cells = p->cells + worker * p->plan->narms * STREAM_MAX_CELLS;
	uint16 *ht_base = p->ht + worker * p->plan->narms * STREAM_PAR_HT_CAP;

	if (b->outer != NULL)
		sift_two_stream_outer_reset(b->outer);
	for (uint16 f = 0; f < b->nfacts; f++)
	{
		const int	rc = fold_fact(p, b, cells, ht_base, f);

		if (rc == 0)
		{
			b->nresult[f] = STREAM_PAR_OVERFLOW;
			b->has_overflow = true;
		}
		else if (rc < 0)
		{
			b->rejected = true;
			break;
		}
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
	StreamParBatch *b = p->ring[p->claimed++ % p->nslots];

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
	SiftBatchSel out = {.n_raw = b->nrows,.n_active = end - first,.has_sel = true};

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
	const bool	outer_emitted = b->outer != NULL && sift_two_stream_outer_emit(p->fold, b->outer, b->keys, p->codes, p->coded);

	if (!outer_emitted || b->has_overflow)
	{
		for (uint16 f = 0; f < b->nfacts; f++)
		{
			if (b->nresult[f] == STREAM_PAR_OVERFLOW)
			{
				const SiftBatchSel fs = slice(b, b->fact[f], b->fact[f + 1]);

				p->serial(p->arg, &fs, b->keys, b->args, b->keep);
				if (*p->rejected)
					return;
				p->finish_fact(p->arg);
			}
			else if (!outer_emitted)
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
		}
	}
}

/* Non-blocking retirement of already-finished head slots in scan order. */
static void
retire_ready(StreamPar *p)
{
	while (!*p->rejected && p->released < p->published)
	{
		StreamParBatch *b = p->ring[p->released % p->nslots];
		bool		done;

		pthread_mutex_lock(&p->mu);
		done = b->finished;
		pthread_mutex_unlock(&p->mu);
		if (!done)
			break;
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

/* Reclaim slots in scan order until at most `keep` slots remain in flight. */
static void
reclaim(StreamPar *p, uint64 keep)
{
	while (!*p->rejected && p->published - p->released > keep)
	{
		StreamParBatch *b = p->ring[p->released % p->nslots];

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

static void
init_batch_bufs(const StreamPar *p, StreamParBatch *b, Size results, bool use_partial)
{
	b->result = palloc(results);
	if (use_partial)
		b->outer = sift_two_stream_outer_new(&p->outer);
	for (uint16 i = 0; i < SIFT_VEC_LEN; i++)
		b->rows[i] = i;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		b->keyvec[k] = (SiftVec) {
			.type = SVEC_I64,
			.data = palloc_aligned((Size) SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
			.valid = palloc0(sizeof(uint64) * SIFT_VEC_WORDS),
			.all_valid = false,
			.dense = true
		};
		b->keys[k] = &b->keyvec[k];
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		b->argvec[j] = (SiftVec) {
			.type = SVEC_F64,
			.data = ((p->averages >> j) & 1) ? palloc_aligned((Size) SIFT_VEC_LEN * sizeof(double) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0) : NULL,
			.valid = palloc0(sizeof(uint64) * SIFT_VEC_WORDS),
			.all_valid = false,
			.dense = true
		};
		b->args[j] = NULL;
	}
}

static void
reset_stage(const StreamPar *p, StreamParBatch *b)
{
	b->nrows = 0;
	b->nfacts = 0;
	b->finished = b->rejected = b->has_overflow = b->helped = false;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		memset(b->keyvec[k].valid, 0, sizeof(uint64) * SIFT_VEC_WORDS);
		b->keyvec[k].len = 0;
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		memset(b->argvec[j].valid, 0, sizeof(uint64) * SIFT_VEC_WORDS);
		memset(b->keep[j], 0, sizeof(b->keep[j]));
		b->argvec[j].len = 0;
		b->args[j] = NULL;
	}
}

static void
copy_stage_tail(const StreamPar *p, const StreamParBatch *src, uint16 tail_start, StreamParBatch *dst)
{
	const uint16 n = src->nrows - tail_start;

	reset_stage(p, dst);
	if (n == 0)
		return;
	dst->fact[0] = 0;
	dst->nfacts = 1;
	dst->nrows = n;
	dst->last_id = src->last_id;
	dst->last_valid = src->last_valid;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		int64	   *dd = (int64 *) dst->keyvec[k].data;
		const int64 *sd = (const int64 *) src->keyvec[k].data;

		memcpy(dd, sd + tail_start, (Size) n * sizeof(int64));
		for (uint16 i = 0; i < n; i++)
			if (sift_vec_valid_at(&src->keyvec[k], (uint16) (tail_start + i)))
				dst->keyvec[k].valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		dst->keyvec[k].len = n;
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		if (src->args[j] != NULL)
		{
			dst->args[j] = &dst->argvec[j];
			if ((p->averages >> j) & 1)
				memcpy(dst->argvec[j].data, (const double *) src->argvec[j].data + tail_start, (Size) n * sizeof(double));
			for (uint16 i = 0; i < n; i++)
				if (sift_vec_valid_at(&src->argvec[j], (uint16) (tail_start + i)))
					dst->argvec[j].valid[i >> 6] |= UINT64CONST(1) << (i & 63);
			dst->argvec[j].len = n;
		}
		for (uint16 i = 0; i < n; i++)
		{
			const uint16 sr = (uint16) (tail_start + i);

			if ((src->keep[j][sr >> 6] >> (sr & 63)) & 1)
				dst->keep[j][i >> 6] |= UINT64CONST(1) << (i & 63);
		}
	}
}

static void
publish_stage(StreamPar *p, bool keep_tail)
{
	StreamParBatch *b = p->stage;
	uint16		ncomplete = keep_tail ? (uint16) (b->nfacts - 1) : b->nfacts;
	uint16		tail_start = keep_tail ? b->fact[ncomplete] : b->nrows;
	StreamParBatch *next;

	if (ncomplete == 0 || tail_start == 0)
		return;
	retire_ready(p);
	if (*p->rejected)
		return;
	if (p->published - p->released >= (uint64) p->nslots)
		reclaim(p, (uint64) p->nslots - 1);
	if (*p->rejected)
		return;
	next = p->ring[p->published % p->nslots];
	copy_stage_tail(p, b, tail_start, next);
	b->nfacts = ncomplete;
	b->nrows = tail_start;
	b->fact[ncomplete] = tail_start;
	for (int k = 0; k < p->spec->nkeys; k++)
		b->keyvec[k].len = tail_start;
	for (int j = 0; j < p->spec->naggs; j++)
		if (b->args[j] != NULL)
			b->argvec[j].len = tail_start;
	b->finished = b->rejected = b->has_overflow = b->helped = false;
	p->ring[p->published % p->nslots] = b;
	p->stage = next;
	if (!p->started)
	{
		sift_par_pool_start(p->threads, stream_work, stream_stop, p);
		p->started = true;
	}
	pthread_mutex_lock(&p->mu);
	p->published++;
	pthread_cond_signal(&p->work);
	pthread_mutex_unlock(&p->mu);
	retire_ready(p);
}

static void
append_run(const StreamPar *p, StreamParBatch *b, const uint16 *rows, uint16 r0, uint16 r1,
		   SiftVec *const *keys, SiftVec *const *args, const uint64 (*in_keep)[SIFT_VEC_WORDS],
		   int64 fid, bool fvalid, bool new_fact)
{
	const uint16 base = b->nrows;
	const uint16 cnt = r1 - r0;

	if (new_fact)
		b->fact[b->nfacts++] = base;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		const Oid	typid = ((p->coded >> k) & 1) ? INT8OID : p->spec->key[k].typid;
		int64	   *dst = (int64 *) b->keyvec[k].data;

		for (uint16 i = 0; i < cnt; i++)
		{
			const uint16 sr = rows[r0 + i];
			const uint16 dr = base + i;

			if (sift_vec_valid_at(keys[k], sr))
			{
				dst[dr] = sift_two_stream_word(keys[k], typid, sr);
				b->keyvec[k].valid[dr >> 6] |= UINT64CONST(1) << (dr & 63);
			}
		}
		b->keyvec[k].len = base + cnt;
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		if (args[j] != NULL)
		{
			b->args[j] = &b->argvec[j];
			for (uint16 i = 0; i < cnt; i++)
			{
				const uint16 sr = rows[r0 + i];
				const uint16 dr = base + i;

				if (sift_vec_valid_at(args[j], sr))
				{
					if ((p->averages >> j) & 1)
						((double *) b->argvec[j].data)[dr] = ((const double *) args[j]->data)[sr];
					b->argvec[j].valid[dr >> 6] |= UINT64CONST(1) << (dr & 63);
				}
			}
			b->argvec[j].len = base + cnt;
		}
		for (uint16 i = 0; i < cnt; i++)
		{
			const uint16 sr = rows[r0 + i];
			const uint16 dr = base + i;

			if ((in_keep[j][sr >> 6] >> (sr & 63)) & 1)
				b->keep[j][dr >> 6] |= UINT64CONST(1) << (dr & 63);
		}
	}
	b->nrows = base + cnt;
	b->last_id = fid;
	b->last_valid = fvalid;
}

StreamPar *
sift_two_stream_par_new(const StreamPlan *plan, const SiftAggGenKeys *codes, uint32 coded, StreamParSerial serial, void (*finish_fact)(void *),
						StreamParEmit emit, void *arg, bool *rejected, TwoFold *fold, const TwoDirectInput *inputs, bool disjoint)
{
	const SiftAggSpec *spec = plan->base->state->spec;
	const SiftAggSpec *outer = plan->outer;
	const Size cells = plan->narms * STREAM_MAX_CELLS * sizeof(StreamParCell);
	const Size ht_bytes = plan->narms * STREAM_PAR_HT_CAP * sizeof(uint16);
	const Size worker_bytes = cells + ht_bytes;
	const Size results = plan->narms * SIFT_VEC_LEN * sizeof(StreamParResult);
	const uint64 mem = (uint64) work_mem * 1024;
	uint64 per_batch = sizeof(StreamParBatch) + results +
		(uint64) SIFT_VEC_LEN * (spec->nkeys * sizeof(int64) + spec->naggs * sizeof(double)) +
		(spec->nkeys + spec->naggs) * (SIFT_VEC_WORDS * sizeof(uint64) + 2 * SIFT_VEC_PAD);
	const int available = sift_par_pool_threads();
	uint32 averages = 0;

	if (available < 2 || sift_agg_exact_float || mem < sizeof(StreamPar) + 3 * per_batch + 2 * worker_bytes)
		return NULL;
	StreamOuterPlan partial = {0};
	const Size partial_bytes = fold != NULL && sift_two_stream_outer_plan(&partial, plan, inputs, disjoint) ?
		sift_two_stream_outer_size(&partial) : 0;
	const bool use_partial = partial_bytes > 0 && mem >= sizeof(StreamPar) + 3 * (per_batch + partial_bytes) + 2 * worker_bytes;

	if (use_partial)
		per_batch += partial_bytes;
	const uint64 max_bufs = (mem - sizeof(StreamPar) - 2 * worker_bytes) / per_batch;
	const int slots = (int) Min((uint64) Min(available * 2, STREAM_PAR_MAX_SLOTS), max_bufs - 1);
	const int threads = (int) Min((uint64) Min(available, slots + 1), (mem - sizeof(StreamPar) - (uint64) (slots + 1) * per_batch) / worker_bytes);

	if (slots < 2 || threads < 2)
		return NULL;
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
	p->ht = palloc0((Size) threads * ht_bytes);
	p->pool = palloc0((Size) (slots + 1) * sizeof(*p->pool));
	if (use_partial)
		sift_two_fold_partials(fold, partial.disjoint);
	for (int i = 0; i <= slots; i++)
		init_batch_bufs(p, &p->pool[i], results, use_partial);
	for (int i = 0; i < slots; i++)
		p->ring[i] = &p->pool[i];
	p->stage = &p->pool[slots];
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

bool
sift_two_stream_par_batch(StreamPar *p, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	const int	id_k = p->plan->base->id;
	const SiftVec *id_v = keys[id_k];
	const Oid	id_type = ((p->coded >> id_k) & 1) ? INT8OID : p->spec->key[id_k].typid;
	uint64		in_keep[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint16		rows[SIFT_VEC_LEN];
	uint16		fstart[SIFT_VEC_LEN + 1];
	int64		fid[SIFT_VEC_LEN];
	bool		fvalid[SIFT_VEC_LEN];
	uint16		n = 0,
				nf = 0;
	SiftBatchIter it;
	uint32		row;

	for (int k = 0; k < p->spec->nkeys; k++)
	{
		const SiftVecType type = keys[k]->type;

		if (!keys[k]->dense || !word_type(type))
			return false;
	}
	for (int j = 0; j < p->spec->naggs; j++)
		if (args[j] != NULL && (!args[j]->dense || (((p->averages >> j) & 1) && args[j]->type != SVEC_F64)))
			return false;
	retire_ready(p);
	if (*p->rejected)
		return true;
	for (int j = 0; j < p->spec->naggs; j++)
		if (p->plan->filter[j].npred > 0)
			sift_clause_eval(&p->plan->filter[j], args + sift_agg_spec_fvec(p->spec), bs->n_raw, bs->mask, in_keep[j]);
		else
			memcpy(in_keep[j], bs->mask, sizeof(in_keep[j]));
	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &row))
	{
		const bool	v = sift_vec_valid_at(id_v, row);
		const int64 id = v ? sift_two_stream_word(id_v, id_type, row) : 0;

		if (nf == 0 || v != fvalid[nf - 1] || id != fid[nf - 1])
		{
			fstart[nf] = n;
			fid[nf] = id;
			fvalid[nf] = v;
			nf++;
		}
		rows[n++] = (uint16) row;
	}
	fstart[nf] = n;
	for (uint16 f = 0; f < nf; f++)
	{
		const uint16 r0 = fstart[f];
		const uint16 r1 = fstart[f + 1];
		const uint16 rlen = r1 - r0;
		bool		same_as_stage = p->stage->nrows > 0 && p->stage->last_valid == fvalid[f] && p->stage->last_id == fid[f];

		if (p->stage->nrows > 0 && !same_as_stage &&
			(p->stage->nrows + rlen > SIFT_VEC_LEN || p->stage->nrows >= STREAM_PAR_MIN_ROWS))
		{
			publish_stage(p, false);
			if (*p->rejected)
				return true;
			same_as_stage = false;
		}
		if (same_as_stage && p->stage->nrows + rlen > SIFT_VEC_LEN)
		{
			if (p->stage->nfacts > 1)
			{
				publish_stage(p, true);
				if (*p->rejected)
					return true;
			}
			if (p->stage->nrows + rlen > SIFT_VEC_LEN)
			{
				/* Single fact exceeds SIFT_VEC_LEN rows: drain ring, pass staged prefix + remainder of batch to serial. */
				SiftBatchSel rem = {.n_raw = bs->n_raw,.n_active = n - r0,.has_sel = true};

				reclaim(p, 0);
				if (*p->rejected)
					return true;
				if (p->stage->nrows > 0)
				{
					const SiftBatchSel st = slice(p->stage, 0, p->stage->nrows);

					p->serial(p->arg, &st, p->stage->keys, p->stage->args, p->stage->keep);
					reset_stage(p, p->stage);
					if (*p->rejected)
						return true;
				}
				for (uint16 i = r0; i < n; i++)
				{
					const uint16 rr = rows[i];

					rem.sel[i - r0] = rr;
					rem.mask[rr >> 6] |= UINT64CONST(1) << (rr & 63);
				}
				p->serial(p->arg, &rem, keys, args, in_keep);
				return true;
			}
		}
		append_run(p, p->stage, rows, r0, r1, keys, args, in_keep, fid[f], fvalid[f], !same_as_stage);
	}
	if (p->stage->nfacts >= 2 && p->stage->fact[p->stage->nfacts - 1] >= STREAM_PAR_MIN_ROWS)
		publish_stage(p, true);
	return true;
}

void
sift_two_stream_par_flush(StreamPar *p, bool finish)
{
	if (p == NULL)
		return;
	if (finish && p->stage->nrows > 0 && !*p->rejected)
	{
		if (p->stage->nrows >= STREAM_PAR_MIN_ROWS || p->started)
		{
			publish_stage(p, false);
			reclaim(p, 0);
			return;
		}
	}
	reclaim(p, 0);
	if (p->stage->nrows > 0 && !*p->rejected)
	{
		const SiftBatchSel st = slice(p->stage, 0, p->stage->nrows);

		p->serial(p->arg, &st, p->stage->keys, p->stage->args, p->stage->keep);
		reset_stage(p, p->stage);
	}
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
