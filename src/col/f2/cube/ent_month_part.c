/*
 * col/f2/cube/ent_month_part.c - the rows of an entity-month accumulator: into the slot of their key, or, when the slots are full, into hash
 * partitions that the end folds a level down, a partition at a time, as PostgreSQL's hash aggregation does.
 */
#include <math.h>

#include "core/host.h"
#include "storage/buffile.h"

#include "col/f2/cube/ent_month_int.h"
#include "core/tempfile.h"

bool
sift_em_live(const SiftEntityMonthAcc *a)
{
	if (a == NULL || a->sparse)
		return false;
	if (a->abort_flag != NULL && __atomic_load_n(a->abort_flag, __ATOMIC_RELAXED) != 0)
		return false;
	return true;
}

bool
sift_em_aborted(SiftEntityMonthAcc *a)
{
	CHECK_FOR_INTERRUPTS();
	if (a->abort_flag != NULL && __atomic_load_n(a->abort_flag, __ATOMIC_RELAXED) != 0)
	{
		sift_em_drop(a);
		return true;
	}
	return false;
}

void
sift_em_close_parts(SiftEntityMonthAcc *a, void (*close_file) (BufFile *volatile *))
{
	for (uint32 p = 0; p < a->nparts && a->parted; p++)
		close_file(&a->parts[p].run.f);
	for (uint32 i = 0; i < a->npend; i++)
		close_file(&a->pend[i].run.f);
	for (uint32 p = 0; p < a->nparts && a->parted; p++)
		if (a->parts[p].frame.data != NULL)
			pfree(a->parts[p].frame.data);
	a->parted = false;
	a->npend = 0;
}

bool
sift_em_part_open(SiftEntityMonthAcc *a)
{
	MemoryContext old;

	if (a->parted)
		return true;
	if (a->nparts == 0 || a->part_used + a->part_bits > 32)
		return false;
	old = MemoryContextSwitchTo(a->mcxt);
	memset(a->parts, 0, sizeof(a->parts));
	a->parted = true;
	for (uint32 p = 0; p < a->nparts; p++)
	{
		a->parts[p] = (EmPartFile) {.run.f = BufFileCreateTemp(false), .used = a->part_used + a->part_bits};
		initStringInfo(&a->parts[p].frame);
	}
	MemoryContextSwitchTo(old);
	return true;
}

static void
em_part_row(SiftEntityMonthAcc *a, const EmKey *k, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map)
{
	SiftMeasMask valid = SIFT_MM_ZERO,
				skip = SIFT_MM_ZERO;
	uint8		dims = 0,
				flags = (uint8) (k->is_excl & 1U);
	int64		ts = 0;
	int64		values[SIFT_SCOPE_MEAS_CAP + SIFT_SCOPE_DIMS_CAP + 1];
	const uint64 h64 = sift_em_hash64(k);
	EmPartFile *pf = &a->parts[(uint32) (h64 >> (64 - a->parts[0].used)) & (a->nparts - 1)];
	uint32		n = 0;
	Size		len;

	if (k->part_id != 0)
	{
		flags |= 4U;
		values[n++] = (int64) k->part_id;
	}
	if (r->time != NULL && (r->time_null == NULL || !r->time_null[row]))
	{
		flags |= 2U;
		ts = r->time[row];
	}
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		const uint8 state = r->meas_null[m] == NULL ? 0 : r->meas_null[m][row];

		if (r->meas[m] == NULL || state == SIFT_MEAS_ASIDE)
			sift_mm_set(&skip, m);
		else if (!state)
		{
			sift_mm_set(&valid, m);
			values[n++] = r->meas[m][row];
		}
	}
	for (uint32 d = 0; d < a->shape.ndims; d++)
		if (r->dim[d] != NULL)
		{
			dims |= UINT8_C(1) << d;
			values[n++] = sift_scube_dim_key(map, d, r->dim[d][row]);
		}
	if (sift_mm_any(skip))
		flags |= 8U;
	if (dims != 0)
		flags |= 16U;
	len = 72U + n * sizeof(int64);
	if (pf->frame.len + len >= BLCKSZ)
		sift_em_flush_frame(pf->run.f, &pf->frame);
	wire_put_u8(&pf->frame, flags);
	wire_put_var(&pf->frame, wire_zig(k->entity_id));
	wire_put_var(&pf->frame, wire_zig((int64) k->month_id));
	wire_put_mm(&pf->frame, valid, a->shape.nmeas);
	if (sift_mm_any(skip))
		wire_put_mm(&pf->frame, skip, a->shape.nmeas);
	if (dims != 0)
		wire_put_u8(&pf->frame, dims);
	if ((flags & 2U) != 0)
		appendBinaryStringInfo(&pf->frame, (const char *) &ts, sizeof(ts));
	if (n > 0)
		appendBinaryStringInfo(&pf->frame, (const char *) values, (int) (n * sizeof(int64)));
	pf->run.n++;
}

/* Over the budget, the keys in the slots go on and the rows of other keys go to the partitions, until the slots outgrow it by a quarter */
void
sift_em_add_row_key(SiftEntityMonthAcc *a, const EmKey *k, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map)
{
	const Size	used = sift_em_mem_used(a);
	EmKey		key = *k;
	char	   *slot;

	if (a->drop_part_id)
		key.part_id = 0;
	if (used <= a->budget && (slot = sift_em_cache_hit(a, &key)) != NULL)
	{
		sift_em_test_note_slot_cache_hit();
		sift_em_slot_add_row(a, slot, r, row, map);
		return;
	}
	if (a->n > 0 && used > a->budget && (used > a->budget + a->budget / 4 || !sift_em_part_open(a)))
		sift_em_spill(a);
	if (a->drop_part_id)
		key.part_id = 0;
	slot = sift_em_get(a, key, true);
	if (slot != NULL)
		sift_em_slot_add_row(a, slot, r, row, map);
	else if (a->parted)
	{
		if (a->drop_part_id)
			key.part_id = 0;
		em_part_row(a, &key, r, row, map);
	}
}

static int
em_collapse_cmp(const void *a, const void *b)
{
	return em_key_cmp(&((const EmSlotHdr *) a)->k, &((const EmSlotHdr *) b)->k);
}

bool
sift_em_collapse_parts(SiftEntityMonthAcc *a)
{
	uint32		out = 0;

	if (a->drop_part_id || a->nparts_seen < 2 || a->max_entries == UINT32_MAX)
		return false;
	if (sift_em_hll_estimate(a->global_hll) > (double) a->max_entries + (double) (a->max_entries / 4))
		return false;
	a->drop_part_id = true;
	a->cur_part_id = 0;
	memcpy(a->hll, a->global_hll, sizeof(a->hll));
	sift_em_cache_clear(a);
	if (a->n > 0)
	{
		for (uint32 i = 0; i < a->n; i++)
			((EmSlotHdr *) (a->slots + (Size) i * a->slot_size))->k.part_id = 0;
		qsort(a->slots, a->n, a->slot_size, em_collapse_cmp);
		for (uint32 i = 0; i < a->n; i++)
		{
			char	   *cur = a->slots + (Size) i * a->slot_size;

			if (out > 0 && em_key_cmp(&((EmSlotHdr *) (a->slots + (Size) (out - 1) * a->slot_size))->k,
									  &((EmSlotHdr *) cur)->k) == 0)
				sift_em_merge_slot(a, a->slots + (Size) (out - 1) * a->slot_size, cur);
			else
			{
				if (out != i)
					memcpy(a->slots + (Size) out * a->slot_size, cur, a->slot_size);
				out++;
			}
		}
		if (a->slot_dims != NULL)
		{
			uint32	   *owner = palloc0(sizeof(uint32) * (Size) a->cap);

			for (uint32 j = 0; j < out; j++)
				owner[((EmSlotHdr *) (a->slots + (Size) j * a->slot_size))->dim_slot] = j + 1;
			for (uint32 j = 0; j < out; j++)
			{
				EmSlotHdr  *hj = (EmSlotHdr *) (a->slots + (Size) j * a->slot_size);
				uint32		src = hj->dim_slot;

				if (src == j)
					continue;
				if (owner[j] != 0)
				{
					uint32		k = owner[j] - 1;
					EmSlotHdr  *hk = (EmSlotHdr *) (a->slots + (Size) k * a->slot_size);

					for (uint32 d = 0; d < a->ndim_all; d++)
					{
						SiftScopeDim tmp = a->slot_dims[(Size) j * a->ndim_all + d];

						a->slot_dims[(Size) j * a->ndim_all + d] = a->slot_dims[(Size) src * a->ndim_all + d];
						a->slot_dims[(Size) src * a->ndim_all + d] = tmp;
					}
					hk->dim_slot = src;
					owner[src] = k + 1;
				}
				else
				{
					for (uint32 d = 0; d < a->ndim_all; d++)
					{
						a->slot_dims[(Size) j * a->ndim_all + d] = a->slot_dims[(Size) src * a->ndim_all + d];
						a->slot_dims[(Size) src * a->ndim_all + d] = (SiftScopeDim) {0};
					}
					owner[src] = 0;
				}
				hj->dim_slot = j;
				owner[j] = j + 1;
			}
			pfree(owner);
		}
		a->n = out;
		sift_em_rehash(a, a->ht_cap);
	}
	return true;
}

static void
em_replay_row(SiftEntityMonthAcc *a, EmFrameIn *in)
{
	SiftScopeRows r = {.n = 1};
	WireCur		c;
	EmKey		k;
	uint8		flags,
				dims = 0,
				is_null = 1;
	SiftMeasMask valid,
				skip = SIFT_MM_ZERO;
	uint32		n = 0;
	int64		ts = 0,
				zero = 0;
	int64		values[SIFT_SCOPE_MEAS_CAP + SIFT_SCOPE_DIMS_CAP + 1];
	Size		bytes;

	wire_cur(&c, in->buf + in->pos, in->len - in->pos);
	flags = wire_get_u8(&c);
	k.entity_id = wire_unzig(wire_get_var(&c));
	k.month_id = (int32) wire_unzig(wire_get_var(&c));
	valid = wire_get_mm(&c, a->shape.nmeas);
	if ((flags & 8U) != 0)
		skip = wire_get_mm(&c, a->shape.nmeas);
	if ((flags & 16U) != 0)
		dims = wire_get_u8(&c);
	if ((flags & 2U) != 0)
		wire_get_bytes(&c, &ts, sizeof(ts));
	SIFT_INVARIANT(!c.bad, "entity_month: truncated partition header");
	bytes = (((flags & 4U) != 0 ? 1 : 0) + sift_mm_popcount(valid) + sift_pc64(dims)) * sizeof(int64);
	wire_get_bytes(&c, values, bytes);
	SIFT_INVARIANT(!c.bad, "entity_month: truncated partition row");
	in->pos = (uint32) (c.p - in->buf);
	k.part_id = (flags & 4U) != 0 ? (uint64) values[n++] : 0;
	k.is_excl = flags & 1U;
	r.time = (flags & 2U) != 0 ? &ts : NULL;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
		if (sift_mm_test(valid, m))
			r.meas[m] = &values[n++];
		else if (!sift_mm_test(skip, m))
		{
			r.meas[m] = &zero;
			r.meas_null[m] = &is_null;
		}
	for (uint32 d = 0; d < a->shape.ndims; d++)
		if ((dims >> d) & 1U)
			r.dim[d] = &values[n++];
	sift_em_add_row_key(a, &k, &r, 0, NULL);
}

/* Each partition, a level down, once the slots of the level above are a run */
void
sift_em_drain_parts(SiftEntityMonthAcc *a)
{
	EmFrameIn	in = {0};

	while (!a->sparse)
	{
		EmPartFile *pf;

		if (a->parted)
		{
			if (a->npend + a->nparts > a->pend_cap)
			{
				const uint32 cap = Max(a->pend_cap * 2, a->npend + a->nparts);
				const Size bytes = cap * sizeof(EmPartFile);

				a->pend = a->pend == NULL ? MemoryContextAlloc(a->mcxt, bytes) : repalloc(a->pend, bytes);
				a->pend_cap = cap;
			}
			for (uint32 p = 0; p < a->nparts; p++)
				sift_em_flush_frame(a->parts[p].run.f, &a->parts[p].frame);
			for (uint32 p = 0; p < a->nparts; p++)
			{
				pfree(a->parts[p].frame.data);
				a->pend[a->npend++] = a->parts[p];
			}
			a->parted = false;
		}
		if (a->npend == 0)
			break;
		pf = &a->pend[a->npend - 1];
		/* Small partitions can share one sorted run when even one slot per row fits. */
		if (pf->run.n > a->cap - a->n)
			sift_em_spill(a);
		if (a->sparse)
			break;
		a->part_used = pf->used;
		SIFT_INVARIANT(BufFileSeek(pf->run.f, 0, 0, SEEK_SET) == 0, "entity_month: rewind failed");
		for (uint64 i = 0; i < pf->run.n && !a->sparse; i++)
		{
			if ((i & (EM_CHECK_STRIDE - 1)) == 0 && sift_em_aborted(a))
				break;
			if (in.pos >= in.len)
				sift_em_frame_next(pf->run.f, &in);
			em_replay_row(a, &in);
		}
		if (a->sparse)
			break;
		sift_buffile_close(&a->pend[--a->npend].run.f);
		in.pos = in.len = 0;
	}
	if (in.buf != NULL)
		pfree(in.buf);
}

double
sift_em_hll_estimate(const uint8 hll[EM_HLL_M])
{
	const double alpha = 0.7213 / (1.0 + 1.079 / (double) EM_HLL_M);
	double		inv = 0.0, est;
	uint32		zeros = 0;

	for (uint32 i = 0; i < EM_HLL_M; i++)
	{
		inv += ldexp(1.0, -(int) hll[i]);
		zeros += (hll[i] == 0);
	}
	est = alpha * (double) EM_HLL_M * (double) EM_HLL_M / inv;
	return est <= 2.5 * (double) EM_HLL_M && zeros > 0 ? (double) EM_HLL_M * log((double) EM_HLL_M / (double) zeros) : est;
}

bool
sift_em_part_local_sparse(const SiftEntityMonthAcc *a)
{
	uint64		rows = 0, ents = 0;

	if (a->max_entries == UINT32_MAX || a->nparts_seen < 2 || a->cur_part_id == 0)
		return false;
	for (uint32 i = 0; i < a->n; i++)
	{
		const EmSlotHdr *h = (const EmSlotHdr *) (a->slots + (Size) i * a->slot_size);
		if (h->k.part_id != a->cur_part_id) { rows += h->row_count; ents++; }
	}
	return ents >= 16 && rows < ents * (SIFT_ENT_MONTH_MIN_ROWS / 2);
}

bool
sift_em_fold_rows(SiftEntityMonthAcc *a, const SiftScopeGranSource *src, uint32 gidx, bool want_filter, bool dual)
{
	SiftScopeRows rows = {.want_filter = want_filter};
	const SiftScopeDictMap *map = NULL;

	if (!sift_em_live(a))
		return false;
	if (src->rows == NULL)
	{
		sift_em_drop(a);
		return false;
	}
	src->rows(src->arg, gidx, &rows, &map);
	for (uint32 r = 0; r < rows.n && sift_em_live(a); r++)
	{
		const bool	excl = rows.excluded != NULL && rows.excluded[r];

		if (rows.member_null != NULL && rows.member_null[r])
			continue;
		if (excl && !dual)
			continue;
		sift_em_add_row_map(a, rows.member[r], &rows, r, map, excl ? 1 : 0);
	}
	return true;
}
