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

static uint32
par_arm_cap(uint64 budget, int narms, size_t cell_sz, uint32 max_cap)
{
	const uint64 per_arm = budget / (uint64) Max(narms, 1);
	const uint64 unit = (uint64) cell_sz + 2 * sizeof(uint32);
	uint32		cap = STREAM_INIT_CELLS;

	while (cap * 2 <= max_cap && (uint64) (cap * 2) * unit <= per_arm)
		cap *= 2;
	return cap;
}

static void
par_arm_alloc(void **cells, uint32 **ht, uint32 *cap_out, uint32 *ht_mask_out,
			  uint64 *bytes_io, uint32 cap, size_t cell_sz)
{
	const uint32 ht_cap = cap * 2;

	*cells = palloc((Size) cap * cell_sz);
	*ht = palloc0((Size) ht_cap * sizeof(uint32));
	*cap_out = cap;
	*ht_mask_out = ht_cap - 1;
	*bytes_io += (Size) cap * cell_sz + (Size) ht_cap * sizeof(uint32);
}

static uint32
extract_row_take(const StreamPar *p, const StreamParBatch *b, uint16 row, double *score)
{
	uint32		take = 0;

	for (int j = 0; j < p->spec->naggs; j++)
		if (((b->keep[j][row >> 6] >> (row & 63)) & 1) &&
			(b->args[j] == NULL || sift_vec_valid_at(b->args[j], row)))
		{
			take |= UINT32_C(1) << j;
			if ((p->averages >> j) & 1)
				score[j] = ((const double *) b->args[j]->data)[row];
		}
	return take;
}

static bool
accumulate_take(const StreamPar *p, AggAcc *acc, uint32 take, const double *score)
{
	for (uint32 m = take; m != 0; m &= m - 1)
	{
		const int	j = __builtin_ctz(m);
		const bool	avg = (p->averages >> j) & 1;

		if (!sift_two_stream_accumulate(&acc[j], avg, avg ? score[j] : 0, p->max_rows))
			return false;
	}
	return true;
}

static bool
combine_all_accs(const StreamPar *p, AggAcc *dst, const AggAcc *src)
{
	for (int j = 0; j < p->spec->naggs; j++)
		if (!sift_two_stream_combine(&dst[j], &src[j], (p->averages >> j) & 1, p->max_rows))
			return false;
	return true;
}

void
sift_two_stream_par_worker_init(StreamParWorker *w, int narms, uint64 budget)
{
	const uint32 cap = par_arm_cap(budget, narms, sizeof(StreamParCell), 512);

	memset(w, 0, sizeof(*w));
	w->budget = budget;
	for (int a = 0; a < narms; a++)
	{
		void	   *cells;

		par_arm_alloc(&cells, &w->arm[a].ht, &w->arm[a].cap, &w->arm[a].ht_mask,
					  &w->bytes, cap, sizeof(StreamParCell));
		w->arm[a].cells = cells;
	}
}

void
sift_two_stream_par_worker_free(StreamParWorker *w, int narms)
{
	for (int a = 0; a < narms; a++)
	{
		w->arm[a].cells = NULL;
		w->arm[a].ht = NULL;
	}
}

static inline AggAcc *
par_cell_match(const StreamPar *p, const StreamParBatch *b, StreamParWorker *w, StreamParCont *cont,
			   int a, uint32 idx, uint16 row, const int64 *key, uint32 valid, uint32 compare)
{
	if (cont != NULL)
	{
		StreamParContCell *c = &cont->arm[a].cells[idx];

		return c->valid == valid && words_equal(c->key, key, compare) ? c->acc : NULL;
	}
	else
	{
		StreamParCell *c = &w->arm[a].cells[idx];

		return c->valid == valid && keys_equal(p, b, compare, row, c->row) ? c->acc : NULL;
	}
}

static AggAcc *
par_find_cell(const StreamPar *p, const StreamParBatch *b, StreamParWorker *w, StreamParCont *cont,
			  int a, uint16 row, const int64 *key, uint32 valid)
{
	const bool	is_cont = cont != NULL;
	const int	id_slot = p->plan->base->id;
	const uint32 compare = valid & ~(UINT32_C(1) << id_slot);
	uint32	   *ht = is_cont ? cont->arm[a].ht : w->arm[a].ht;
	uint32		ht_mask = is_cont ? cont->arm[a].ht_mask : w->arm[a].ht_mask;
	uint32	   *count = is_cont ? &cont->arm[a].count : &w->arm[a].count;
	const uint32 cap = is_cont ? cont->arm[a].cap : w->arm[a].cap;
	bool	   *ht_dirty = is_cont ? &cont->arm[a].ht_dirty : &w->arm[a].ht_dirty;
	uint32		slot = 0;

	if ((is_cont ? (void *) cont->arm[a].cells : (void *) w->arm[a].cells) == NULL)
		return NULL;
	if (*count < STREAM_HASH_MIN && !*ht_dirty)
	{
		for (uint32 j = 0; j < *count; j++)
		{
			AggAcc	   *acc = par_cell_match(p, b, w, cont, a, j, row, key, valid, compare);

			if (acc != NULL)
				return acc;
		}
	}
	else
	{
		if (!*ht_dirty)
		{
			*ht_dirty = true;
			for (uint32 j = 0; j < *count; j++)
			{
				const uint32 cv = is_cont ? cont->arm[a].cells[j].valid : w->arm[a].cells[j].valid;
				const uint32 cmp = cv & ~(UINT32_C(1) << id_slot);
				const uint64 h = is_cont
					? hash_words_key(cont->arm[a].cells[j].key, cv, cmp)
					: hash_row_key(p, b, cv, cmp, w->arm[a].cells[j].row);

				sift_two_stream_ht_put(ht, ht_mask, h, j);
			}
		}
		slot = (uint32) (is_cont ? hash_words_key(key, valid, compare) : hash_row_key(p, b, valid, compare, row)) & ht_mask;
		while (ht[slot] != 0)
		{
			AggAcc	   *acc = par_cell_match(p, b, w, cont, a, ht[slot] - 1, row, key, valid, compare);

			if (acc != NULL)
				return acc;
			slot = (slot + 1) & ht_mask;
		}
	}
	if (*count == cap)
		return NULL;
	{
		const uint32 idx = (*count)++;
		AggAcc	   *acc;

		if (is_cont)
		{
			StreamParContCell *cell = &cont->arm[a].cells[idx];

			cell->valid = valid;
			for (uint32 m = valid; m != 0; m &= m - 1)
			{
				const int	k = __builtin_ctz(m);

				cell->key[k] = key[k];
			}
			acc = cell->acc;
		}
		else
		{
			StreamParCell *cell = &w->arm[a].cells[idx];

			cell->valid = valid;
			cell->row = row;
			acc = cell->acc;
		}
		memset(acc, 0, p->spec->naggs * sizeof(*acc));
		if (*ht_dirty)
			ht[slot] = idx + 1;
		return acc;
	}
}

static int
par_fold_roots(const StreamPar *p, const StreamParBatch *b, StreamParWorker *w, StreamParCont *cont,
			   uint16 row, const int64 *key, uint32 valid, uint32 take, const double *score)
{
	const StreamPlan *plan = p->plan;

	for (int ri = 0; ri < plan->nroots; ri++)
	{
		const int	a = plan->roots[ri];
		const StreamArm *arm = &plan->arm[a];
		AggAcc	   *acc;

		if ((valid & arm->notnull) != arm->notnull)
			continue;
		acc = par_find_cell(p, b, w, cont, a, row, key, valid & arm->key_mask);
		if (acc == NULL)
			return 0;
		if (!accumulate_take(p, acc, take, score))
			return -1;
	}
	return 1;
}

static int
par_rollup_children(const StreamPar *p, const StreamParBatch *b, StreamParWorker *w, StreamParCont *cont)
{
	const StreamPlan *plan = p->plan;
	const bool	is_cont = cont != NULL;

	for (int ci = 0; ci < plan->nchildren; ci++)
	{
		const int	a = plan->children[ci];
		const StreamArm *arm = &plan->arm[a];
		const int	par = plan->rollup_parent[a];
		const uint32 pcnt = is_cont ? cont->arm[par].count : w->arm[par].count;

		for (uint32 c = 0; c < pcnt; c++)
		{
			const uint32 sv = is_cont ? cont->arm[par].cells[c].valid : w->arm[par].cells[c].valid;
			const AggAcc *sacc = is_cont ? cont->arm[par].cells[c].acc : w->arm[par].cells[c].acc;
			AggAcc	   *dst;

			if ((sv & arm->notnull) != arm->notnull)
				continue;
			dst = par_find_cell(p, b, w, cont, a,
								is_cont ? 0 : w->arm[par].cells[c].row,
								is_cont ? cont->arm[par].cells[c].key : NULL,
								sv & arm->key_mask);
			if (dst == NULL)
				return 0;
			if (!combine_all_accs(p, dst, sacc))
				return -1;
		}
	}
	return 1;
}

static void
worker_reset_arms(StreamParWorker *w, int narms)
{
	for (int a = 0; a < narms; a++)
		sift_two_stream_ht_reset(w->arm[a].ht, w->arm[a].ht_mask, &w->arm[a].count, &w->arm[a].ht_dirty);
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
		take = extract_row_take(p, b, row, score);
		rc = par_fold_roots(p, b, w, NULL, row, NULL, valid, take, score);
		if (rc <= 0)
			goto done;
	}
	rc = par_rollup_children(p, b, w, NULL);
	if (rc <= 0)
		goto done;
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
	const uint32 cap = par_arm_cap(budget, narms, sizeof(StreamParContCell), 1024);

	memset(c, 0, sizeof(*c));
	pthread_mutex_init(&c->mu, NULL);
	pthread_cond_init(&c->cv, NULL);
	c->budget = budget;
	for (int a = 0; a < narms; a++)
	{
		void	   *cells;

		par_arm_alloc(&cells, &c->arm[a].ht, &c->arm[a].cap, &c->arm[a].ht_mask,
					  &c->bytes, cap, sizeof(StreamParContCell));
		c->arm[a].cells = cells;
	}
}

void
sift_two_stream_par_cont_free(StreamParCont *c, int narms)
{
	for (int a = 0; a < narms; a++)
	{
		c->arm[a].cells = NULL;
		c->arm[a].ht = NULL;
	}
	pthread_cond_destroy(&c->cv);
	pthread_mutex_destroy(&c->mu);
}

static void
cont_reset_arms(StreamParCont *cont, int narms)
{
	for (int a = 0; a < narms; a++)
		sift_two_stream_ht_reset(cont->arm[a].ht, cont->arm[a].ht_mask, &cont->arm[a].count, &cont->arm[a].ht_dirty);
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
			take = extract_row_take(p, b, row, score);
			if (par_fold_roots(p, b, NULL, cont, row, key, valid, take, score) <= 0)
			{
				cont->failed = true;
				break;
			}
		}
	}
	if (b->cont_kind == STREAM_CONT_LAST)
	{
		b->cont_nresult = 0;
		if (!cont->failed && par_rollup_children(p, b, NULL, cont) <= 0)
			cont->failed = true;
		if (!cont->failed)
		{
			uint32		total = 0;

			for (int a = 0; a < narms; a++)
				total += cont->arm[a].count;
			if (total > b->cont_cap)
				cont->failed = true;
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
