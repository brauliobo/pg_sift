/* check-memory: allow-allocs budgeted worker cell tables and continuation buffers freed on close */
#include "postgres.h"

#include <stdlib.h>

#include "col/f2/agg/unnest/two_stream_par_int.h"

static inline int64
batch_key_word(const StreamPar *p, const StreamParBatch *b, int k, uint16 row)
{
	const Oid	typid = ((p->coded >> k) & 1) ? INT8OID : p->spec->key[k].typid;

	return sift_two_stream_word(b->keys[k], typid, row);
}

static inline uint64
hash_row_key(const StreamPar *p, const StreamParBatch *b, uint32 valid, uint32 compare, uint16 row)
{
	uint64		h = sift_two_stream_mix64(valid);

	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		h ^= sift_two_stream_mix64((uint64) batch_key_word(p, b, k, row) +
								   (uint64) k * UINT64CONST(0x9e3779b97f4a7c15));
	}
	return h;
}

static inline bool
keys_equal(const StreamPar *p, const StreamParBatch *b, uint32 compare, uint16 left, uint16 right)
{
	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		if (batch_key_word(p, b, k, left) != batch_key_word(p, b, k, right))
			return false;
	}
	return true;
}

static inline uint64
hash_words_key(const int64 *key, uint32 valid, uint32 compare)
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
words_equal(const int64 *a, const int64 *b, uint32 compare)
{
	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		if (a[k] != b[k])
			return false;
	}
	return true;
}

void
sift_two_stream_par_worker_init(StreamParWorker *w, int narms, uint64 budget)
{
	memset(w, 0, sizeof(*w));
	w->budget = budget;
	for (int a = 0; a < narms; a++)
	{
		const size_t bytes = (size_t) STREAM_INIT_CELLS * sizeof(StreamParCell);

		w->arm[a].cells = malloc(bytes);
		if (w->arm[a].cells != NULL)
		{
			w->arm[a].cap = STREAM_INIT_CELLS;
			w->bytes += bytes;
		}
	}
}

void
sift_two_stream_par_worker_free(StreamParWorker *w, int narms)
{
	for (int a = 0; a < narms; a++)
	{
		free(w->arm[a].cells);
		free(w->arm[a].ht);
		w->arm[a].cells = NULL;
		w->arm[a].ht = NULL;
	}
}

static bool
worker_rehash(const StreamPar *p, const StreamParBatch *b, StreamParWorker *w, StreamParArmCells *ac, uint32 new_cap)
{
	const size_t old_bytes = ac->ht != NULL ? (size_t) (ac->ht_mask + 1) * sizeof(uint32) : 0;
	const size_t new_bytes = (size_t) new_cap * sizeof(uint32);
	const int	id_slot = p->plan->base->id;
	uint32	   *ht;

	if (w->bytes - old_bytes + new_bytes > w->budget)
		return false;
	ht = calloc(new_cap, sizeof(uint32));
	if (ht == NULL)
		return false;
	free(ac->ht);
	ac->ht = ht;
	ac->ht_mask = new_cap - 1;
	ac->ht_dirty = true;
	w->bytes = w->bytes - old_bytes + new_bytes;
	for (uint32 j = 0; j < ac->count; j++)
	{
		const StreamParCell *c = &ac->cells[j];
		const uint32 cmp = c->valid & ~(UINT32_C(1) << id_slot);
		uint32		s = (uint32) hash_row_key(p, b, c->valid, cmp, c->row) & ac->ht_mask;

		while (ht[s] != 0)
			s = (s + 1) & ac->ht_mask;
		ht[s] = j + 1;
	}
	return true;
}

static StreamParCell *
worker_find_cell(const StreamPar *p, const StreamParBatch *b, StreamParWorker *w, StreamParArmCells *ac, uint16 row, uint32 valid)
{
	const int	id_slot = p->plan->base->id;
	const uint32 compare = valid & ~(UINT32_C(1) << id_slot);
	uint32		slot = 0;

	if (ac->cells == NULL)
		return NULL;
	if (ac->count < STREAM_HASH_MIN && !ac->ht_dirty)
	{
		for (uint32 j = 0; j < ac->count; j++)
			if (ac->cells[j].valid == valid && keys_equal(p, b, compare, row, ac->cells[j].row))
				return &ac->cells[j];
	}
	else
	{
		if (!ac->ht_dirty)
		{
			if (ac->ht == NULL)
			{
				if (!worker_rehash(p, b, w, ac, Max(ac->cap * 2, STREAM_PAR_HT_INIT)))
					return NULL;
			}
			else
			{
				ac->ht_dirty = true;
				for (uint32 j = 0; j < ac->count; j++)
				{
					const StreamParCell *c = &ac->cells[j];
					const uint32 cmp = c->valid & ~(UINT32_C(1) << id_slot);
					uint32		s = (uint32) hash_row_key(p, b, c->valid, cmp, c->row) & ac->ht_mask;

					while (ac->ht[s] != 0)
						s = (s + 1) & ac->ht_mask;
					ac->ht[s] = j + 1;
				}
			}
		}
		slot = (uint32) hash_row_key(p, b, valid, compare, row) & ac->ht_mask;
		while (ac->ht[slot] != 0)
		{
			StreamParCell *c = &ac->cells[ac->ht[slot] - 1];

			if (c->valid == valid && keys_equal(p, b, compare, row, c->row))
				return c;
			slot = (slot + 1) & ac->ht_mask;
		}
	}
	if (ac->count == ac->cap)
	{
		const uint32 new_cap = ac->cap * 2;
		const size_t old_bytes = (size_t) ac->cap * sizeof(StreamParCell);
		const size_t new_bytes = (size_t) new_cap * sizeof(StreamParCell);
		StreamParCell *grown;

		if (w->bytes - old_bytes + new_bytes > w->budget)
			return NULL;
		grown = realloc(ac->cells, new_bytes);
		if (grown == NULL)
			return NULL;
		ac->cells = grown;
		ac->cap = new_cap;
		w->bytes = w->bytes - old_bytes + new_bytes;
	}
	if (ac->ht_dirty && (ac->count + 1) * 2 > ac->ht_mask + 1)
	{
		if (!worker_rehash(p, b, w, ac, (ac->ht_mask + 1) * 2))
			return NULL;
		slot = (uint32) hash_row_key(p, b, valid, compare, row) & ac->ht_mask;
		while (ac->ht[slot] != 0)
			slot = (slot + 1) & ac->ht_mask;
	}
	{
		const uint32 idx = ac->count++;
		StreamParCell *cell = &ac->cells[idx];

		cell->valid = valid;
		cell->row = row;
		memset(cell->acc, 0, p->spec->naggs * sizeof(*cell->acc));
		if (ac->ht_dirty)
			ac->ht[slot] = idx + 1;
		return cell;
	}
}

static void
worker_reset_arms(StreamParWorker *w, int narms)
{
	for (int a = 0; a < narms; a++)
	{
		StreamParArmCells *ac = &w->arm[a];

		ac->count = 0;
		if (ac->ht_dirty)
		{
			memset(ac->ht, 0, (size_t) (ac->ht_mask + 1) * sizeof(uint32));
			ac->ht_dirty = false;
		}
	}
}

static void
finalize_acc(const StreamPar *p, const AggAcc *acc, StreamParValue *out_agg, uint32 *out_valid)
{
	uint32		agg_valid = 0;

	for (int j = 0; j < p->spec->naggs; j++)
	{
		const bool	avg = (p->averages >> j) & 1;
		const int64 n = avg ? fsum_count(&acc[j]) : acc[j].n;

		if (avg)
			out_agg[j].avg = n == 0 ? 0.0 : (fsum_value_unchecked(&acc[j]) + 0.0) / (double) n;
		else
			out_agg[j].count = n;
		agg_valid |= (uint32) (!avg || n > 0) << j;
	}
	*out_valid = agg_valid;
}

/* Returns 1 on success, 0 on cell budget overflow (fact falls back to serial), -1 on float sum overflow. */
static int
fold_fact(const StreamPar *p, StreamParBatch *b, StreamParWorker *w, uint16 f)
{
	const StreamPlan *plan = p->plan;
	const int	narms = plan->narms;
	const uint16 first = b->fact[f];
	const uint16 end = b->fact[f + 1];
	uint32		nresult = 0;
	int			rc = 1;

	for (uint16 i = first; i < end; i++)
	{
		const uint16 row = b->rows[i];
		uint32		valid = 0;
		uint32		take = 0;
		double		score[STREAM_MAX_AGGS];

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
		for (int ri = 0; ri < plan->nroots; ri++)
		{
			const int	a = plan->roots[ri];
			const StreamArm *arm = &plan->arm[a];

			if ((valid & arm->notnull) != arm->notnull)
				continue;
			StreamParCell *cell = worker_find_cell(p, b, w, &w->arm[a], row, valid & arm->key_mask);

			if (cell == NULL)
			{
				rc = 0;
				goto done;
			}
			for (uint32 m = take; m != 0; m &= m - 1)
			{
				const int	j = __builtin_ctz(m);
				const bool	avg = (p->averages >> j) & 1;

				if (!sift_two_stream_accumulate(&cell->acc[j], avg, avg ? score[j] : 0, p->max_rows))
				{
					rc = -1;
					goto done;
				}
			}
		}
	}
	for (int ci = 0; ci < plan->nchildren; ci++)
	{
		const int	a = plan->children[ci];
		const StreamArm *arm = &plan->arm[a];
		const StreamParArmCells *pa = &w->arm[plan->rollup_parent[a]];

		for (uint32 c = 0; c < pa->count; c++)
		{
			const StreamParCell *src = &pa->cells[c];

			if ((src->valid & arm->notnull) != arm->notnull)
				continue;
			StreamParCell *dst = worker_find_cell(p, b, w, &w->arm[a], src->row, src->valid & arm->key_mask);

			if (dst == NULL)
			{
				rc = 0;
				goto done;
			}
			for (int j = 0; j < p->spec->naggs; j++)
			{
				const bool	avg = (p->averages >> j) & 1;

				if (!sift_two_stream_combine(&dst->acc[j], &src->acc[j], avg, p->max_rows))
				{
					rc = -1;
					goto done;
				}
			}
		}
	}
	{
		uint32		total_cells = 0;

		for (int a = 0; a < narms; a++)
			total_cells += w->arm[a].count;
		if (b->outer != NULL)
			sift_two_stream_outer_begin_fact(b->outer, total_cells);
		for (int a = 0; a < narms; a++)
		{
			const StreamParArmCells *ac = &w->arm[a];

			for (uint32 c = 0; c < ac->count; c++)
			{
				const StreamParCell *cell = &ac->cells[c];
				StreamParResult *out = &b->result[(size_t) first * narms + nresult++];

				out->arm = (uint8) a;
				out->row = cell->row;
				out->key_valid = cell->valid;
				finalize_acc(p, cell->acc, out->agg, &out->agg_valid);
				if (b->outer != NULL)
					sift_two_stream_outer_add(b->outer, b->keys, out, (uint16) (f + 1));
			}
		}
		b->nresult[f] = nresult;
	}
done:
	worker_reset_arms(w, narms);
	return rc;
}

void
sift_two_stream_par_cont_init(StreamParCont *c, int narms, uint64 budget)
{
	memset(c, 0, sizeof(*c));
	pthread_mutex_init(&c->mu, NULL);
	pthread_cond_init(&c->cv, NULL);
	c->budget = budget;
	for (int a = 0; a < narms; a++)
	{
		const size_t bytes = (size_t) STREAM_INIT_CELLS * sizeof(StreamParContCell);

		c->arm[a].cells = malloc(bytes);
		if (c->arm[a].cells != NULL)
		{
			c->arm[a].cap = STREAM_INIT_CELLS;
			c->bytes += bytes;
		}
	}
}

void
sift_two_stream_par_cont_free(StreamParCont *c, int narms)
{
	for (int a = 0; a < narms; a++)
	{
		free(c->arm[a].cells);
		free(c->arm[a].ht);
		c->arm[a].cells = NULL;
		c->arm[a].ht = NULL;
	}
	pthread_cond_destroy(&c->cv);
	pthread_mutex_destroy(&c->mu);
}

static bool
cont_rehash(const StreamPar *p, StreamParCont *cont, StreamParContArm *ac, uint32 new_cap)
{
	const size_t old_bytes = ac->ht != NULL ? (size_t) (ac->ht_mask + 1) * sizeof(uint32) : 0;
	const size_t new_bytes = (size_t) new_cap * sizeof(uint32);
	const int	id_slot = p->plan->base->id;
	uint32	   *ht;

	if (cont->bytes - old_bytes + new_bytes > cont->budget)
		return false;
	ht = calloc(new_cap, sizeof(uint32));
	if (ht == NULL)
		return false;
	free(ac->ht);
	ac->ht = ht;
	ac->ht_mask = new_cap - 1;
	ac->ht_dirty = true;
	cont->bytes = cont->bytes - old_bytes + new_bytes;
	for (uint32 j = 0; j < ac->count; j++)
	{
		const StreamParContCell *c = &ac->cells[j];
		const uint32 cmp = c->valid & ~(UINT32_C(1) << id_slot);
		uint32		s = (uint32) hash_words_key(c->key, c->valid, cmp) & ac->ht_mask;

		while (ht[s] != 0)
			s = (s + 1) & ac->ht_mask;
		ht[s] = j + 1;
	}
	return true;
}

static StreamParContCell *
cont_find_cell(const StreamPar *p, StreamParCont *cont, StreamParContArm *ac, const int64 *key, uint32 valid)
{
	const int	id_slot = p->plan->base->id;
	const uint32 compare = valid & ~(UINT32_C(1) << id_slot);
	uint32		slot = 0;

	if (ac->cells == NULL)
		return NULL;
	if (ac->count < STREAM_HASH_MIN && !ac->ht_dirty)
	{
		for (uint32 j = 0; j < ac->count; j++)
			if (ac->cells[j].valid == valid && words_equal(ac->cells[j].key, key, compare))
				return &ac->cells[j];
	}
	else
	{
		if (!ac->ht_dirty)
		{
			if (ac->ht == NULL)
			{
				if (!cont_rehash(p, cont, ac, Max(ac->cap * 2, STREAM_PAR_HT_INIT)))
					return NULL;
			}
			else
			{
				ac->ht_dirty = true;
				for (uint32 j = 0; j < ac->count; j++)
				{
					const StreamParContCell *c = &ac->cells[j];
					const uint32 cmp = c->valid & ~(UINT32_C(1) << id_slot);
					uint32		s = (uint32) hash_words_key(c->key, c->valid, cmp) & ac->ht_mask;

					while (ac->ht[s] != 0)
						s = (s + 1) & ac->ht_mask;
					ac->ht[s] = j + 1;
				}
			}
		}
		slot = (uint32) hash_words_key(key, valid, compare) & ac->ht_mask;
		while (ac->ht[slot] != 0)
		{
			StreamParContCell *c = &ac->cells[ac->ht[slot] - 1];

			if (c->valid == valid && words_equal(c->key, key, compare))
				return c;
			slot = (slot + 1) & ac->ht_mask;
		}
	}
	if (ac->count == ac->cap)
	{
		const uint32 new_cap = ac->cap * 2;
		const size_t old_bytes = (size_t) ac->cap * sizeof(StreamParContCell);
		const size_t new_bytes = (size_t) new_cap * sizeof(StreamParContCell);
		StreamParContCell *grown;

		if (cont->bytes - old_bytes + new_bytes > cont->budget)
			return NULL;
		grown = realloc(ac->cells, new_bytes);
		if (grown == NULL)
			return NULL;
		ac->cells = grown;
		ac->cap = new_cap;
		cont->bytes = cont->bytes - old_bytes + new_bytes;
	}
	if (ac->ht_dirty && (ac->count + 1) * 2 > ac->ht_mask + 1)
	{
		if (!cont_rehash(p, cont, ac, (ac->ht_mask + 1) * 2))
			return NULL;
		slot = (uint32) hash_words_key(key, valid, compare) & ac->ht_mask;
		while (ac->ht[slot] != 0)
			slot = (slot + 1) & ac->ht_mask;
	}
	{
		const uint32 idx = ac->count++;
		StreamParContCell *cell = &ac->cells[idx];

		cell->valid = valid;
		for (uint32 m = valid; m != 0; m &= m - 1)
		{
			const int	k = __builtin_ctz(m);

			cell->key[k] = key[k];
		}
		memset(cell->acc, 0, p->spec->naggs * sizeof(*cell->acc));
		if (ac->ht_dirty)
			ac->ht[slot] = idx + 1;
		return cell;
	}
}

static void
cont_reset_arms(StreamParCont *cont, int narms)
{
	for (int a = 0; a < narms; a++)
	{
		StreamParContArm *ac = &cont->arm[a];

		ac->count = 0;
		if (ac->ht_dirty)
		{
			memset(ac->ht, 0, (size_t) (ac->ht_mask + 1) * sizeof(uint32));
			ac->ht_dirty = false;
		}
	}
	cont->failed = false;
}

static void
fold_cont_batch(StreamPar *p, StreamParBatch *b)
{
	StreamParCont *cont = &p->cont;
	const StreamPlan *plan = p->plan;
	const int	narms = plan->narms;

	pthread_mutex_lock(&cont->mu);
	while (cont->done_seq != b->cont_seq && !p->stopped)
		pthread_cond_wait(&cont->cv, &cont->mu);
	if (p->stopped)
	{
		b->rejected = true;
		pthread_mutex_unlock(&cont->mu);
		return;
	}
	if (b->cont_kind == STREAM_CONT_FIRST)
		cont_reset_arms(cont, narms);
	if (!cont->failed)
	{
		for (uint16 i = 0; i < b->nrows; i++)
		{
			const uint16 row = b->rows[i];
			int64		key[SIFT_AGG_MAX_KEYS];
			double		score[STREAM_MAX_AGGS];
			uint32		valid = 0;
			uint32		take = 0;

			for (int k = 0; k < p->spec->nkeys; k++)
				if (sift_vec_valid_at(b->keys[k], row))
				{
					valid |= UINT32_C(1) << k;
					key[k] = batch_key_word(p, b, k, row);
				}
			for (int j = 0; j < p->spec->naggs; j++)
				if (((b->keep[j][row >> 6] >> (row & 63)) & 1) &&
					(b->args[j] == NULL || sift_vec_valid_at(b->args[j], row)))
				{
					take |= UINT32_C(1) << j;
					if ((p->averages >> j) & 1)
						score[j] = ((const double *) b->args[j]->data)[row];
				}
			for (int ri = 0; ri < plan->nroots; ri++)
			{
				const int	a = plan->roots[ri];
				const StreamArm *arm = &plan->arm[a];

				if ((valid & arm->notnull) != arm->notnull)
					continue;
				StreamParContCell *cell = cont_find_cell(p, cont, &cont->arm[a], key, valid & arm->key_mask);

				if (cell == NULL)
				{
					cont->failed = true;
					break;
				}
				for (uint32 m = take; m != 0; m &= m - 1)
				{
					const int	j = __builtin_ctz(m);
					const bool	avg = (p->averages >> j) & 1;

					if (!sift_two_stream_accumulate(&cell->acc[j], avg, avg ? score[j] : 0, p->max_rows))
					{
						cont->failed = true;
						break;
					}
				}
				if (cont->failed)
					break;
			}
			if (cont->failed)
				break;
		}
	}
	if (b->cont_kind == STREAM_CONT_LAST)
	{
		b->cont_nresult = 0;
		if (!cont->failed)
		{
			for (int ci = 0; ci < plan->nchildren; ci++)
			{
				const int	a = plan->children[ci];
				const StreamArm *arm = &plan->arm[a];
				const StreamParContArm *pa = &cont->arm[plan->rollup_parent[a]];

				for (uint32 c = 0; c < pa->count; c++)
				{
					const StreamParContCell *src = &pa->cells[c];

					if ((src->valid & arm->notnull) != arm->notnull)
						continue;
					StreamParContCell *dst = cont_find_cell(p, cont, &cont->arm[a], src->key, src->valid & arm->key_mask);

					if (dst == NULL)
					{
						cont->failed = true;
						break;
					}
					for (int j = 0; j < p->spec->naggs; j++)
					{
						const bool	avg = (p->averages >> j) & 1;

						if (!sift_two_stream_combine(&dst->acc[j], &src->acc[j], avg, p->max_rows))
						{
							cont->failed = true;
							break;
						}
					}
					if (cont->failed)
						break;
				}
				if (cont->failed)
					break;
			}
		}
		if (!cont->failed)
		{
			uint32		total = 0;

			for (int a = 0; a < narms; a++)
				total += cont->arm[a].count;
			if (total > b->cont_cap)
			{
				StreamParContResult *buf = realloc(b->cont_result, (size_t) total * sizeof(*buf));

				if (buf == NULL)
					cont->failed = true;
				else
				{
					b->cont_result = buf;
					b->cont_cap = total;
				}
			}
			if (!cont->failed)
			{
				if (b->outer != NULL)
				{
					sift_two_stream_outer_reset(b->outer);
					sift_two_stream_outer_begin_fact(b->outer, total);
				}
				for (int a = 0; a < narms; a++)
				{
					const StreamParContArm *ac = &cont->arm[a];

					for (uint32 c = 0; c < ac->count; c++)
					{
						const StreamParContCell *cell = &ac->cells[c];
						StreamParContResult *out = &b->cont_result[b->cont_nresult++];

						out->arm = (uint8) a;
						out->key_valid = cell->valid;
						for (uint32 m = cell->valid; m != 0; m &= m - 1)
						{
							const int	k = __builtin_ctz(m);

							out->key[k] = cell->key[k];
						}
						finalize_acc(p, cell->acc, out->agg, &out->agg_valid);
						if (b->outer != NULL)
							sift_two_stream_outer_add_words(b->outer, out, 1);
					}
				}
			}
		}
		if (cont->failed)
			b->rejected = true;
		cont_reset_arms(cont, narms);
	}
	else if (cont->failed)
		b->rejected = true;
	cont->done_seq++;
	pthread_cond_broadcast(&cont->cv);
	pthread_mutex_unlock(&cont->mu);
}

void
sift_two_stream_par_fold_batch(StreamPar *p, StreamParBatch *b, int worker)
{
	if (b->cont_kind != STREAM_CONT_NONE)
	{
		fold_cont_batch(p, b);
		return;
	}
	StreamParWorker *w = &p->workers[worker];

	if (b->outer != NULL)
		sift_two_stream_outer_reset(b->outer);
	for (uint16 f = 0; f < b->nfacts; f++)
	{
		const int	rc = fold_fact(p, b, w, f);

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
