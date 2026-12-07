/* check-memory: allow-allocs one vector of results and scratch for each pool participant */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/settings.h"
#include "col/f2/agg/unnest/two_stream_par.h"
#include "core/limits.h"
#include "core/par/pool.h"
#include "port/atomics.h"

#define STREAM_PAR_MIN_ROWS 512
#define STREAM_PAR_FACT_CHUNK 32

typedef struct StreamParCell
{
	AggAcc acc[STREAM_MAX_AGGS];
	uint32 valid;
	uint16 row;
} StreamParCell;

typedef union StreamParValue
{
	int64 count;
	double avg;
} StreamParValue;

typedef struct StreamParResult
{
	StreamParValue agg[STREAM_MAX_AGGS];
	uint32 agg_valid;
	uint32 key_valid;
	uint16 row;
	uint8 arm;
} StreamParResult;

struct StreamPar
{
	const StreamPlan *plan;
	const SiftAggSpec *spec;
	uint64 budget;
	int64 max_rows;
	int threads;
	uint32 strings;
	uint32 averages;
	SiftVec *const *keys;
	SiftVec *const *args;
	uint64 keep[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint16 rows[SIFT_VEC_LEN];
	uint16 fact[SIFT_VEC_LEN];
	uint16 nresult[SIFT_VEC_LEN];
	uint16 nfacts;
	uint16 nchunks;
	pg_atomic_uint32 done[(SIFT_VEC_LEN + STREAM_PAR_FACT_CHUNK - 1) / STREAM_PAR_FACT_CHUNK];
	pg_atomic_uint32 next;
	pg_atomic_uint32 stopped;
	pg_atomic_uint32 helped;
	uint64 batches;
	StreamParCell *cells;
	StreamParResult *result;
};

static bool
word_type(SiftVecType type)
{
	return type == SVEC_I64 || type == SVEC_I32 || type == SVEC_BOOL;
}

static int64
raw_word(const SiftVec *v, uint16 r)
{
	if (v->type == SVEC_I64)
		return ((const int64 *) v->data)[r];
	if (v->type == SVEC_I32)
		return ((const int32 *) v->data)[r];
	return ((const uint8 *) v->data)[r];
}

static int64
key_word(const SiftVec *v, Oid type, uint16 r)
{
	const int64 value = raw_word(v, r);

	switch (type)
	{
		case INT2OID:
			return (int16) value;
		case INT4OID:
		case DATEOID:
			return (int32) value;
		case BOOLOID:
			return value != 0;
		default:
			return value;
	}
}

static bool
keys_equal(const StreamPar *p, uint32 valid, uint16 left, uint16 right)
{
	for (uint32 m = valid; m != 0; m &= m - 1)
	{
		const int k = __builtin_ctz(m);
		const SiftVec *v = p->keys[k];

		if ((p->strings >> k) & 1)
		{
			const SiftStrRef a = sift_two_stream_string(v, left), b = sift_two_stream_string(v, right);

			if (a.len != b.len || memcmp(a.p, b.p, a.len) != 0)
				return false;
		}
		else if (key_word(v, p->spec->key[k].typid, left) != key_word(v, p->spec->key[k].typid, right))
			return false;
	}
	return true;
}

static StreamParCell *
find_cell(const StreamPar *p, StreamParCell *cells, uint8 *count, uint16 row, uint32 valid, uint64 *bytes)
{
	for (int j = 0; j < *count; j++)
		if (cells[j].valid == valid && keys_equal(p, valid & ~(UINT32_C(1) << p->plan->base->id), row, cells[j].row))
			return &cells[j];
	if (*count == STREAM_MAX_CELLS)
		return NULL;
	for (uint32 m = valid & p->strings; m != 0; m &= m - 1)
		*bytes += sift_two_stream_string(p->keys[__builtin_ctz(m)], row).len + VARHDRSZ;
	if (*bytes > p->budget)
		return NULL;
	StreamParCell *cell = &cells[(*count)++];

	cell->valid = valid;
	cell->row = row;
	memset(cell->acc, 0, p->spec->naggs * sizeof(*cell->acc));
	return cell;
}

static bool
fold_fact(StreamPar *p, StreamParCell *cells, uint16 f)
{
	const int narms = p->plan->narms;
	const uint16 first = p->fact[f], end = p->fact[f + 1];
	uint8 counts[32] = {0};
	uint64 bytes = 0;
	uint16 nresult = 0;

	for (uint16 i = first; i < end; i++)
	{
		const uint16 row = p->rows[i];
		uint32 valid = 0, take = 0;
		double score[STREAM_MAX_AGGS];

		for (int k = 0; k < p->spec->nkeys; k++)
			valid |= (uint32) sift_vec_valid_at(p->keys[k], row) << k;
		for (int j = 0; j < p->spec->naggs; j++)
			if (((p->keep[j][row >> 6] >> (row & 63)) & 1) &&
				(p->args[j] == NULL || sift_vec_valid_at(p->args[j], row)))
			{
				take |= UINT32_C(1) << j;
				if ((p->averages >> j) & 1)
					score[j] = ((const double *) p->args[j]->data)[row];
			}
		for (int a = 0; a < narms; a++)
		{
			const StreamArm *arm = &p->plan->arm[a];

			if ((valid & arm->notnull) != arm->notnull)
				continue;
			StreamParCell *cell = find_cell(p, cells + a * STREAM_MAX_CELLS, &counts[a], row, valid & arm->key_mask, &bytes);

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
			StreamParResult *out = &p->result[first * narms + nresult++];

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
		}
	p->nresult[f] = nresult;
	return true;
}

static void
stream_stop(void *arg)
{
	StreamPar *p = arg;

	pg_atomic_write_u32(&p->stopped, 1);
}

static bool
fold_chunk(StreamPar *p, int worker, uint32 chunk)
{
	StreamParCell *cells = p->cells + worker * p->plan->narms * STREAM_MAX_CELLS;
	const uint16 first = 1 + chunk * STREAM_PAR_FACT_CHUNK;
	const uint16 end = Min(first + STREAM_PAR_FACT_CHUNK, p->nfacts - 1);

	for (uint16 f = first; f < end; f++)
		if (!fold_fact(p, cells, f))
		{
			stream_stop(p);
			return false;
		}
	pg_atomic_write_membarrier_u32(&p->done[chunk], 1);
	return true;
}

static void
stream_work(int worker, void *arg)
{
	StreamPar *p = arg;
	bool worked = false;

	while (pg_atomic_read_u32(&p->stopped) == 0)
	{
		const uint32 chunk = pg_atomic_fetch_add_u32(&p->next, 1);

		if (chunk >= p->nchunks || !fold_chunk(p, worker, chunk))
			break;
		worked = true;
	}
	if (worked)
		pg_atomic_write_u32(&p->helped, 1);
}

static void
emit_chunk(StreamPar *p, uint32 chunk, StreamParEmit emit, void *arg)
{
	const uint16 first = 1 + chunk * STREAM_PAR_FACT_CHUNK;
	const uint16 end = Min(first + STREAM_PAR_FACT_CHUNK, p->nfacts - 1);

	for (uint16 f = first; f < end; f++)
	{
		const StreamParResult *result = &p->result[p->fact[f] * p->plan->narms];

		for (int i = 0; i < p->nresult[f]; i++)
		{
			Datum agg[STREAM_MAX_AGGS];

			for (int j = 0; j < p->spec->naggs; j++)
				agg[j] = ((p->averages >> j) & 1) ? Float8GetDatum(result[i].agg[j].avg) : Int64GetDatum(result[i].agg[j].count);
			emit(arg, result[i].arm, result[i].row, p->keys, result[i].key_valid, agg, result[i].agg_valid);
		}
	}
}

StreamPar *
sift_two_stream_par_new(const StreamPlan *plan, uint64 budget)
{
	const SiftAggSpec *spec = plan->base->state->spec;
	const SiftAggSpec *outer = plan->outer;
	const Size cells = plan->narms * STREAM_MAX_CELLS * sizeof(StreamParCell);
	const Size results = plan->narms * SIFT_VEC_LEN * sizeof(StreamParResult);
	const uint64 mem = (uint64) work_mem * 1024;
	const int available = sift_par_pool_threads();
	const int threads = mem > results + sizeof(StreamPar) ?
		Min((uint64) available, (mem - results - sizeof(StreamPar)) / cells) : 1;
	uint32 strings = 0, averages = 0;

	if (threads < 2 || sift_agg_exact_float)
		return NULL;
	for (int j = 0; j < outer->naggs; j++)
	{
		const SiftAggKind kind = outer->agg[j].kind;

		if (kind != SAGG_AVG && kind != SAGG_SUM && kind != SAGG_COUNT && kind != SAGG_COUNT_STAR && kind != SAGG_COUNT_DISTINCT)
			return NULL;
	}
	for (int k = 0; k < spec->nkeys; k++)
	{
		const Oid type = spec->key[k].typid;

		if (type == JSONBOID)
			return NULL;
		if (sift_agg_class(type) == SAGG_C_TEXT)
			strings |= UINT32_C(1) << k;
	}
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_AVG)
			averages |= UINT32_C(1) << j;
	StreamPar *p = palloc0(sizeof(*p));

	p->plan = plan;
	p->spec = spec;
	p->budget = budget;
	p->max_rows = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);
	p->threads = threads;
	p->strings = strings;
	p->averages = averages;
	p->cells = palloc((Size) threads * cells);
	p->result = palloc(results);
	pg_atomic_init_u32(&p->next, 0);
	pg_atomic_init_u32(&p->stopped, 0);
	pg_atomic_init_u32(&p->helped, 0);
	for (int i = 0; i < lengthof(p->done); i++)
		pg_atomic_init_u32(&p->done[i], 0);
	return p;
}

static bool
split_facts(StreamPar *p, const SiftBatchSel *bs)
{
	const int k = p->plan->base->id;
	const SiftVec *v = p->keys[k];
	SiftBatchIter it;
	uint32 row;
	uint16 n = 0, nf = 0;
	int64 last = 0;
	bool last_valid = false;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &row))
	{
		const bool valid = sift_vec_valid_at(v, row);
		const int64 id = valid ? key_word(v, p->spec->key[k].typid, row) : 0;

		if (n == 0 || valid != last_valid || id != last)
		{
			Assert(nf < lengthof(p->fact));
			p->fact[nf++] = n;
		}
		p->rows[n++] = row;
		last = id;
		last_valid = valid;
	}
	p->nfacts = nf;
	p->nchunks = nf < 2 ? 0 : (nf - 2 + STREAM_PAR_FACT_CHUNK - 1) / STREAM_PAR_FACT_CHUNK;
	return nf > 2 && p->fact[nf - 1] - p->fact[1] >= STREAM_PAR_MIN_ROWS;
}

static SiftBatchSel
slice(const StreamPar *p, const SiftBatchSel *bs, uint16 first, uint16 end)
{
	SiftBatchSel out = {.n_raw = bs->n_raw,.n_active = end - first,.has_sel = true};

	for (uint16 i = first; i < end; i++)
	{
		const uint16 row = p->rows[i];

		out.sel[i - first] = row;
		out.mask[row >> 6] |= UINT64CONST(1) << (row & 63);
	}
	return out;
}

bool
sift_two_stream_par_batch(StreamPar *p, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args,
						  StreamParSerial serial, void (*finish_fact)(void *), StreamParEmit emit, void *arg, bool *rejected)
{
	if (bs->n_active < STREAM_PAR_MIN_ROWS || sift_par_pool_threads() < 2)
		return false;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		const SiftVecType type = keys[k]->type;

		if ((p->strings >> k) & 1 ? type != SVEC_STRVIEW && type != SVEC_DICT32 : !word_type(type))
			return false;
	}
	for (uint32 m = p->averages; m != 0; m &= m - 1)
		if (args[__builtin_ctz(m)]->type != SVEC_F64)
			return false;
	p->keys = keys;
	p->args = args;
	if (!split_facts(p, bs))
		return false;
	for (int j = 0; j < p->spec->naggs; j++)
		if (p->plan->filter[j].npred > 0)
			sift_clause_eval(&p->plan->filter[j], args + sift_agg_spec_fvec(p->spec), bs->n_raw, bs->mask, p->keep[j]);
		else
			memcpy(p->keep[j], bs->mask, sizeof(p->keep[j]));

	/* The first and last fact can continue in a neighbouring vector batch. */
	const SiftBatchSel head = slice(p, bs, 0, p->fact[1]);
	const SiftBatchSel tail = slice(p, bs, p->fact[p->nfacts - 1], bs->n_active);

	serial(arg, &head, keys, args);
	if (*rejected)
		return true;
	finish_fact(arg);
	pg_atomic_write_u32(&p->next, 1);
	pg_atomic_write_u32(&p->stopped, 0);
	pg_atomic_write_u32(&p->helped, 0);
	for (int i = 0; i < p->nchunks; i++)
		pg_atomic_write_u32(&p->done[i], 0);
	PG_TRY();
	{
		uint32 emitted = 0;

		sift_par_pool_start(p->threads, stream_work, stream_stop, p);
		if (fold_chunk(p, 0, 0))
			while (emitted < p->nchunks && pg_atomic_read_u32(&p->stopped) == 0)
			{
				if (pg_atomic_read_membarrier_u32(&p->done[emitted]) != 0)
					emit_chunk(p, emitted++, emit, arg);
				else
				{
					const uint32 chunk = pg_atomic_fetch_add_u32(&p->next, 1);

					if (chunk >= p->nchunks || !fold_chunk(p, 0, chunk))
						break;
				}
			}
		sift_par_pool_wait();
		if (pg_atomic_read_u32(&p->stopped) == 0)
			while (emitted < p->nchunks)
				emit_chunk(p, emitted++, emit, arg);
	}
	PG_FINALLY();
	{
		if (sift_par_pool_busy())
		{
			stream_stop(p);
			sift_par_pool_drain();
		}
	}
	PG_END_TRY();
	if (pg_atomic_read_u32(&p->stopped) != 0)
	{
		*rejected = true;
		return true;
	}
	p->batches += pg_atomic_read_u32(&p->helped);
	serial(arg, &tail, keys, args);
	return true;
}

uint64
sift_two_stream_par_batches(const StreamPar *p)
{
	return p == NULL ? 0 : p->batches;
}
