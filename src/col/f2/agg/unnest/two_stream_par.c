/* check-memory: allow-allocs a work_mem bounded pool of owned vectors and partial groups, and budgeted worker scratch */
#include "postgres.h"

#include <stdlib.h>

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/gather.h"
#include "agg/settings.h"
#include "col/f2/agg/unnest/two_stream_par_int.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/par/pool.h"

static bool
word_type(SiftVecType type)
{
	return type == SVEC_I64 || type == SVEC_I32 || type == SVEC_BOOL;
}

static void
stream_stop(void *arg)
{
	StreamPar  *p = arg;

	pthread_mutex_lock(&p->mu);
	p->stopped = true;
	pthread_cond_broadcast(&p->work);
	pthread_cond_broadcast(&p->ready);
	pthread_mutex_unlock(&p->mu);

	pthread_mutex_lock(&p->cont.mu);
	pthread_cond_broadcast(&p->cont.cv);
	pthread_mutex_unlock(&p->cont.mu);
}

static void
run_batch(StreamPar *p, int worker)
{
	const int	qcap = STREAM_PAR_MAX_SLOTS + 1;
	StreamParBatch *b = p->q[p->qhead];

	p->qhead = (p->qhead + 1) % qcap;
	b->state = STREAM_SLOT_RUNNING;
	pthread_mutex_unlock(&p->mu);
	sift_two_stream_par_fold_batch(p, b, worker);
	pthread_mutex_lock(&p->mu);
	b->helped = worker > 0;
	b->state = STREAM_SLOT_DONE;
	pthread_cond_signal(&p->ready);
}

static void
stream_work(int worker, void *arg)
{
	StreamPar  *p = arg;

	pthread_mutex_lock(&p->mu);
	while (!p->stopped)
	{
		if (p->qhead != p->qtail)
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
	if (b->cont_kind == STREAM_CONT_FIRST || b->cont_kind == STREAM_CONT_MID)
		return;
	if (b->cont_kind == STREAM_CONT_LAST)
	{
		if (b->outer != NULL && sift_two_stream_outer_emit(p->fold, b->outer, p->codes, p->coded))
			return;
		for (uint32 i = 0; i < b->cont_nresult; i++)
		{
			const StreamParContResult *r = &b->cont_result[i];
			Datum		agg[STREAM_MAX_AGGS];

			for (int j = 0; j < p->spec->naggs; j++)
				agg[j] = ((p->averages >> j) & 1) ? Float8GetDatum(r->agg[j].avg) : Int64GetDatum(r->agg[j].count);
			p->emit_words(p->arg, r->arm, r->key, r->key_valid, agg, r->agg_valid);
		}
		return;
	}
	const bool	outer_emitted = b->outer != NULL && sift_two_stream_outer_emit(p->fold, b->outer, p->codes, p->coded);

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
				const StreamParResult *result = &b->result[(size_t) b->fact[f] * p->plan->narms];

				for (uint32 i = 0; i < b->nresult[f]; i++)
				{
					Datum		agg[STREAM_MAX_AGGS];

					for (int j = 0; j < p->spec->naggs; j++)
						agg[j] = ((p->averages >> j) & 1) ? Float8GetDatum(result[i].agg[j].avg) : Int64GetDatum(result[i].agg[j].count);
					p->emit(p->arg, result[i].arm, result[i].row, b->keys, result[i].key_valid, agg, result[i].agg_valid);
				}
			}
		}
	}
}

static StreamParBatch *
take_done_locked(StreamPar *p)
{
	for (int i = 0; i <= p->nslots; i++)
		if (p->pool[i].state == STREAM_SLOT_DONE)
			return &p->pool[i];
	return NULL;
}

static void
retire_slot(StreamPar *p, StreamParBatch *b)
{
	CHECK_FOR_INTERRUPTS();
	if (b->rejected)
		*p->rejected = true;
	else if (!*p->rejected)
	{
		p->batches += b->helped;
		emit_batch(p, b);
	}
	pthread_mutex_lock(&p->mu);
	b->state = STREAM_SLOT_FREE;
	p->inflight--;
	pthread_mutex_unlock(&p->mu);
}

/* Non-blocking out-of-order retirement of all already-finished slots. */
static void
retire_ready(StreamPar *p)
{
	for (;;)
	{
		StreamParBatch *b;

		pthread_mutex_lock(&p->mu);
		b = take_done_locked(p);
		if (b != NULL)
			b->state = STREAM_SLOT_RUNNING;
		pthread_mutex_unlock(&p->mu);
		if (b == NULL)
			break;
		retire_slot(p, b);
	}
}

/* Reclaim finished slots out-of-order until at most `keep` slots remain in flight. */
static void
reclaim(StreamPar *p, int keep)
{
	for (;;)
	{
		StreamParBatch *b;

		CHECK_FOR_INTERRUPTS();
		pthread_mutex_lock(&p->mu);
		if (p->inflight <= keep)
		{
			pthread_mutex_unlock(&p->mu);
			break;
		}
		while ((b = take_done_locked(p)) == NULL)
		{
			if (p->qhead != p->qtail)
				run_batch(p, 0);
			else
				pthread_cond_wait(&p->ready, &p->mu);
		}
		b->state = STREAM_SLOT_RUNNING;
		pthread_mutex_unlock(&p->mu);
		retire_slot(p, b);
	}
}

static StreamParBatch *
find_free_slot(StreamPar *p, const StreamParBatch *exclude)
{
	for (int i = 0; i <= p->nslots; i++)
	{
		StreamParBatch *b = &p->pool[i];

		if (b != exclude && b->state == STREAM_SLOT_FREE)
			return b;
	}
	Assert(false);
	return NULL;
}

static void
init_batch_bufs(const StreamPar *p, StreamParBatch *b, Size results, bool use_partial, uint64 outer_budget)
{
	b->result = palloc(results);
	{
		uint32		cont_cap = 0;

		for (int a = 0; a < p->plan->narms; a++)
			cont_cap += p->cont.arm[a].cap;
		if (cont_cap > 0)
		{
			b->cont_result = palloc((Size) cont_cap * sizeof(*b->cont_result));
			b->cont_cap = cont_cap;
		}
	}
	if (use_partial)
		b->outer = sift_two_stream_outer_new(&p->outer, outer_budget);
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
	b->nraw = 0;
	b->nfacts = 0;
	b->bulk_loaded = false;
	b->cont_kind = STREAM_CONT_NONE;
	b->cont_seq = 0;
	b->cont_nresult = 0;
	b->rejected = b->has_overflow = b->helped = false;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		b->keyvec[k].type = SVEC_I64;
		b->keyvec[k].all_valid = false;
		memset(b->keyvec[k].valid, 0, sizeof(uint64) * SIFT_VEC_WORDS);
		b->keyvec[k].len = 0;
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		b->argvec[j].all_valid = false;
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
	dst->nraw = n;
	dst->last_id = src->last_id;
	dst->last_valid = src->last_valid;
	for (uint16 i = 0; i < n; i++)
		dst->rows[i] = i;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		const Oid	typid = ((p->coded >> k) & 1) ? INT8OID : p->spec->key[k].typid;
		int64	   *dd = (int64 *) dst->keyvec[k].data;

		for (uint16 i = 0; i < n; i++)
		{
			const uint16 sr = src->rows[tail_start + i];

			if (sift_vec_valid_at(&src->keyvec[k], sr))
			{
				dd[i] = sift_two_stream_word(&src->keyvec[k], typid, sr);
				dst->keyvec[k].valid[i >> 6] |= UINT64CONST(1) << (i & 63);
			}
		}
		dst->keyvec[k].len = n;
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		if (src->args[j] != NULL)
		{
			dst->args[j] = &dst->argvec[j];
			for (uint16 i = 0; i < n; i++)
			{
				const uint16 sr = src->rows[tail_start + i];

				if (sift_vec_valid_at(&src->argvec[j], sr))
				{
					if ((p->averages >> j) & 1)
						((double *) dst->argvec[j].data)[i] = ((const double *) src->argvec[j].data)[sr];
					dst->argvec[j].valid[i >> 6] |= UINT64CONST(1) << (i & 63);
				}
			}
			dst->argvec[j].len = n;
		}
		for (uint16 i = 0; i < n; i++)
		{
			const uint16 sr = src->rows[tail_start + i];

			if ((src->keep[j][sr >> 6] >> (sr & 63)) & 1)
				dst->keep[j][i >> 6] |= UINT64CONST(1) << (i & 63);
		}
	}
}

static void
enqueue_batch(StreamPar *p, StreamParBatch *b, StreamParBatch *next)
{
	const int	qcap = STREAM_PAR_MAX_SLOTS + 1;

	b->rejected = b->has_overflow = b->helped = false;
	p->stage = next;
	if (!p->started)
	{
		sift_par_pool_start(p->threads, stream_work, stream_stop, p);
		p->started = true;
	}
	pthread_mutex_lock(&p->mu);
	b->state = STREAM_SLOT_QUEUED;
	p->q[p->qtail] = b;
	p->qtail = (p->qtail + 1) % qcap;
	p->inflight++;
	pthread_cond_signal(&p->work);
	pthread_mutex_unlock(&p->mu);
	retire_ready(p);
}

static StreamParBatch *
acquire_next_slot(StreamPar *p, StreamParBatch *b)
{
	retire_ready(p);
	if (*p->rejected)
		return NULL;
	if (p->inflight >= p->nslots)
		reclaim(p, p->nslots - 1);
	if (*p->rejected)
		return NULL;
	return find_free_slot(p, b);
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
	next = acquire_next_slot(p, b);
	if (next == NULL)
		return;
	copy_stage_tail(p, b, tail_start, next);
	b->nfacts = ncomplete;
	b->nrows = tail_start;
	b->fact[ncomplete] = tail_start;
	if (!b->bulk_loaded)
	{
		b->nraw = tail_start;
		for (int k = 0; k < p->spec->nkeys; k++)
			b->keyvec[k].len = tail_start;
		for (int j = 0; j < p->spec->naggs; j++)
			if (b->args[j] != NULL)
				b->argvec[j].len = tail_start;
	}
	enqueue_batch(p, b, next);
}

static void
publish_cont_stage(StreamPar *p, StreamContKind kind)
{
	StreamParBatch *b = p->stage;
	StreamParBatch *next = acquire_next_slot(p, b);

	if (next == NULL)
		return;
	reset_stage(p, next);
	b->cont_kind = kind;
	b->cont_seq = p->next_cont_seq++;
	b->nfacts = 1;
	b->fact[0] = 0;
	b->fact[1] = b->nrows;
	enqueue_batch(p, b, next);
}

static void
bulk_load_stage(const StreamPar *p, StreamParBatch *b, const SiftBatchSel *bs,
				SiftVec *const *keys, SiftVec *const *args, const uint64 (*in_keep)[SIFT_VEC_WORDS],
				const uint16 *rows, const uint16 *fstart, const int64 *fid, const bool *fvalid,
				uint16 f0, uint16 nf)
{
	const uint16 r0 = fstart[f0];
	const uint16 cnt = fstart[nf] - r0;
	const uint16 nraw = bs->n_raw;
	const size_t vwords = ((size_t) nraw + 63) / 64;

	b->nrows = cnt;
	b->nraw = nraw;
	b->nfacts = nf - f0;
	b->bulk_loaded = true;
	b->cont_kind = STREAM_CONT_NONE;
	b->last_id = fid[nf - 1];
	b->last_valid = fvalid[nf - 1];
	memcpy(b->rows, rows + r0, (size_t) cnt * sizeof(uint16));
	for (uint16 f = f0; f <= nf; f++)
		b->fact[f - f0] = fstart[f] - r0;
	for (int k = 0; k < p->spec->nkeys; k++)
	{
		const size_t w = sift_gather_width(keys[k]->type);

		b->keyvec[k].type = keys[k]->type;
		b->keyvec[k].all_valid = keys[k]->all_valid;
		b->keyvec[k].len = nraw;
		memcpy(b->keyvec[k].data, keys[k]->data, (size_t) nraw * w);
		if (!keys[k]->all_valid)
			memcpy(b->keyvec[k].valid, keys[k]->valid, vwords * sizeof(uint64));
	}
	for (int j = 0; j < p->spec->naggs; j++)
	{
		if (args[j] != NULL)
		{
			b->args[j] = &b->argvec[j];
			b->argvec[j].all_valid = args[j]->all_valid;
			b->argvec[j].len = nraw;
			if ((p->averages >> j) & 1)
				memcpy(b->argvec[j].data, args[j]->data, (size_t) nraw * sizeof(double));
			if (!args[j]->all_valid)
				memcpy(b->argvec[j].valid, args[j]->valid, vwords * sizeof(uint64));
		}
		else
			b->args[j] = NULL;
		memcpy(b->keep[j], in_keep[j], vwords * sizeof(uint64));
	}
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
	for (uint16 i = 0; i < cnt; i++)
		b->rows[base + i] = base + i;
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
	b->nraw = base + cnt;
	b->last_id = fid;
	b->last_valid = fvalid;
}

StreamPar *
sift_two_stream_par_new(const StreamPlan *plan, SiftAggGenKeys *codes, uint32 coded, StreamParSerial serial, void (*finish_fact)(void *),
						StreamParEmit emit, StreamParEmitWords emit_words, void *arg, bool *rejected, TwoFold *fold,
						const TwoDirectInput *inputs, TwoHash *spine, const List *spine_keys, bool disjoint)
{
	const SiftAggSpec *spec = plan->base->state->spec;
	const SiftAggSpec *outer = plan->outer;
	const Size	init_cells = (Size) plan->narms * STREAM_INIT_CELLS * sizeof(StreamParCell);
	const Size	worker_bytes = init_cells;
	const Size	results = (Size) plan->narms * SIFT_VEC_LEN * sizeof(StreamParResult);
	const uint64 mem = (uint64) work_mem * 1024;
	const uint64 hash_mem = get_hash_memory_limit();
	uint64		per_batch = sizeof(StreamParBatch) + results +
		(uint64) SIFT_VEC_LEN * (spec->nkeys * sizeof(int64) + spec->naggs * sizeof(double)) +
		(spec->nkeys + spec->naggs) * (SIFT_VEC_WORDS * sizeof(uint64) + 2 * SIFT_VEC_PAD);
	const int	available = sift_par_pool_threads();
	uint32		averages = 0;

	if (available < 2 || sift_agg_exact_float || mem < sizeof(StreamPar) + 3 * per_batch + 2 * worker_bytes)
		return NULL;
	StreamOuterPlan partial = {0};
	const Size	partial_bytes = fold != NULL &&
		sift_two_stream_outer_plan(&partial, plan, inputs, fold, spine, spine_keys, codes, coded, disjoint) ?
		sift_two_stream_outer_size(&partial) : 0;
	const bool	use_partial = partial_bytes > 0 && mem >= sizeof(StreamPar) + 3 * (per_batch + partial_bytes) + 2 * worker_bytes;

	if (use_partial)
		per_batch += partial_bytes;
	const uint64 max_bufs = (mem - sizeof(StreamPar) - 2 * worker_bytes) / per_batch;
	const int	slots = (int) Min((uint64) Min(available * 2, STREAM_PAR_MAX_SLOTS), max_bufs - 1);
	const int	threads = (int) Min((uint64) Min(available, slots + 1), (mem - sizeof(StreamPar) - (uint64) (slots + 1) * per_batch) / worker_bytes);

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
	StreamPar  *p = palloc0(sizeof(*p));
	const uint64 worker_budget = Max((uint64) worker_bytes, (hash_mem / 2) / (uint64) threads);
	const uint64 cont_budget = Max((uint64) worker_bytes, hash_mem / 2);
	const uint64 outer_budget = Max((uint64) partial_bytes * 4, hash_mem / (uint64) (slots + 1));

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
	p->workers = palloc0((Size) threads * sizeof(*p->workers));
	for (int w = 0; w < threads; w++)
		sift_two_stream_par_worker_init(&p->workers[w], plan->narms, worker_budget);
	sift_two_stream_par_cont_init(&p->cont, plan->narms, cont_budget);
	p->pool = palloc0((Size) (slots + 1) * sizeof(*p->pool));
	if (use_partial)
		sift_two_fold_partials(fold, partial.disjoint);
	for (int i = 0; i <= slots; i++)
		init_batch_bufs(p, &p->pool[i], results, use_partial, outer_budget);
	p->stage = &p->pool[slots];
	p->serial = serial;
	p->finish_fact = finish_fact;
	p->emit = emit;
	p->emit_words = emit_words;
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
	uint16		n = 0;
	uint16		nf = 0;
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
	if (nf == 0)
		return true;

	uint16		f = 0;

	/* Fast path (B10 + B11): empty stage with a large multi-fact batch -> bulk copy + selection vector, copying only tail. */
	if (p->stage->nrows == 0 && p->stage->cont_kind == STREAM_CONT_NONE &&
		nf >= 2 && fstart[nf - 1] >= STREAM_PAR_TARGET_ROWS)
	{
		bulk_load_stage(p, p->stage, bs, keys, args, in_keep, rows, fstart, fid, fvalid, 0, nf);
		publish_stage(p, true);
		return true;
	}

	for (; f < nf; f++)
	{
		const uint16 r0 = fstart[f];
		const uint16 r1 = fstart[f + 1];
		const uint16 rlen = r1 - r0;
		bool		same_as_stage = p->stage->nrows > 0 && p->stage->last_valid == fvalid[f] && p->stage->last_id == fid[f];

		if (p->stage->cont_kind != STREAM_CONT_NONE && !same_as_stage)
		{
			publish_cont_stage(p, STREAM_CONT_LAST);
			if (*p->rejected)
				return true;
			same_as_stage = false;
		}
		else if (p->stage->nrows > 0 && !same_as_stage && p->stage->nrows + rlen > SIFT_VEC_LEN)
		{
			publish_stage(p, false);
			if (*p->rejected)
				return true;
			same_as_stage = false;
		}
		if (p->stage->nrows == 0 && p->stage->cont_kind == STREAM_CONT_NONE &&
			(nf - f) >= 2 && (fstart[nf - 1] - r0) >= STREAM_PAR_TARGET_ROWS)
		{
			bulk_load_stage(p, p->stage, bs, keys, args, in_keep, rows, fstart, fid, fvalid, f, nf);
			publish_stage(p, true);
			return true;
		}
		if (same_as_stage && p->stage->nrows + rlen > SIFT_VEC_LEN)
		{
			if (p->stage->cont_kind == STREAM_CONT_NONE && p->stage->nfacts > 1)
			{
				publish_stage(p, true);
				if (*p->rejected)
					return true;
			}
			if (p->stage->nrows + rlen > SIFT_VEC_LEN)
			{
				const StreamContKind ck = p->stage->cont_kind == STREAM_CONT_NONE ? STREAM_CONT_FIRST : STREAM_CONT_MID;

				publish_cont_stage(p, ck);
				if (*p->rejected)
					return true;
				p->stage->cont_kind = STREAM_CONT_MID;
				same_as_stage = false;
			}
		}
		append_run(p, p->stage, rows, r0, r1, keys, args, in_keep, fid[f], fvalid[f], !same_as_stage);
	}
	if (p->stage->cont_kind == STREAM_CONT_NONE &&
		p->stage->nfacts >= 2 && p->stage->fact[p->stage->nfacts - 1] >= STREAM_PAR_TARGET_ROWS)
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
		if (p->stage->cont_kind != STREAM_CONT_NONE)
		{
			publish_cont_stage(p, STREAM_CONT_LAST);
			reclaim(p, 0);
			return;
		}
		if (p->stage->nrows >= STREAM_PAR_FLUSH_MIN_ROWS || p->started)
		{
			publish_stage(p, false);
			reclaim(p, 0);
			return;
		}
	}
	if (p->stage->cont_kind != STREAM_CONT_NONE && p->stage->nrows > 0 && !*p->rejected)
	{
		publish_cont_stage(p, STREAM_CONT_LAST);
		reclaim(p, 0);
		return;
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
	for (int i = 0; i <= p->nslots; i++)
	{
		p->pool[i].cont_result = NULL;
		if (p->pool[i].outer != NULL)
			sift_two_stream_outer_free(p->pool[i].outer);
	}
	for (int w = 0; w < p->threads; w++)
		sift_two_stream_par_worker_free(&p->workers[w], p->plan->narms);
	sift_two_stream_par_cont_free(&p->cont, p->plan->narms);
	pthread_cond_destroy(&p->ready);
	pthread_cond_destroy(&p->work);
	pthread_mutex_destroy(&p->mu);
}

uint64
sift_two_stream_par_batches(const StreamPar *p)
{
	return p == NULL ? 0 : p->batches;
}
