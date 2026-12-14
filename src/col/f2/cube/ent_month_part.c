/*
 * col/f2/cube/ent_month_part.c - the rows of an entity-month accumulator: into the slot of their key, or, when the slots are full, into hash
 * partitions that the end folds a level down, a partition at a time, as PostgreSQL's hash aggregation does.
 */
#include "core/host.h"
#include "storage/buffile.h"

#include "col/f2/cube/ent_month_int.h"
#include "core/tempfile.h"

typedef struct EmPartRow
{
	int64		entity_id;
	int64		time;
	int32		month_id;
	uint32		valid;
	uint32		skip;
	uint8		dims;
	uint8		is_excl;
	uint8		has_time;
	uint8		pad;
	int64		values[SIFT_SCOPE_MEAS_CAP + SIFT_SCOPE_DIMS_CAP + 1];
} EmPartRow;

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
	EmPartRow	rec = {.entity_id = k->entity_id, .month_id = k->month_id, .is_excl = k->is_excl};
	const uint64 h64 = sift_em_hash64(k);
	EmPartFile *pf = &a->parts[(uint32) (h64 >> (64 - a->parts[0].used)) & (a->nparts - 1)];
	uint32		n = 0;
	Size		len;

	if (k->part_id != 0)
	{
		rec.has_time |= 2;
		rec.values[n++] = (int64) k->part_id;
	}
	if (r->time != NULL && (r->time_null == NULL || !r->time_null[row]))
	{
		rec.has_time |= 1;
		rec.time = r->time[row];
	}
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		const uint8 state = r->meas_null[m] == NULL ? 0 : r->meas_null[m][row];

		if (r->meas[m] == NULL || state == SIFT_MEAS_ASIDE)
			rec.skip |= UINT32_C(1) << m;
		else if (!state)
		{
			rec.valid |= UINT32_C(1) << m;
			rec.values[n++] = r->meas[m][row];
		}
	}
	for (uint32 d = 0; d < a->shape.ndims; d++)
		if (r->dim[d] != NULL)
		{
			rec.dims |= 1U << d;
			rec.values[n++] = sift_scube_dim_key(map, d, r->dim[d][row]);
		}
	len = offsetof(EmPartRow, values) + n * sizeof(int64);
	if (pf->frame.len + len >= BLCKSZ)
		sift_em_flush_frame(pf->run.f, &pf->frame);
	appendBinaryStringInfo(&pf->frame, (const char *) &rec, len);
	pf->run.n++;
}

/* Over the budget, the keys in the slots go on and the rows of other keys go to the partitions, until the slots outgrow it by a quarter */
void
sift_em_add_row_key(SiftEntityMonthAcc *a, const EmKey *k, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map)
{
	const Size	used = sift_em_mem_used(a);
	char	   *slot;

	if (a->n > 0 && used > a->budget && (used > a->budget + a->budget / 4 || !sift_em_part_open(a)))
		sift_em_spill(a);
	slot = sift_em_get(a, *k, true);
	if (slot != NULL)
		sift_em_slot_add_row(a, slot, r, row, map);
	else if (a->parted)
		em_part_row(a, k, r, row, map);
}

static void
em_replay_row(SiftEntityMonthAcc *a, EmFrameIn *in)
{
	SiftScopeRows r = {.n = 1};
	EmPartRow	rec;
	EmKey		k;
	uint8		is_null = 1;
	int64		zero = 0;
	uint32		n = 0;
	const Size	head = offsetof(EmPartRow, values);
	Size		bytes;

	SIFT_INVARIANT(in->len - in->pos >= head, "entity_month: truncated partition header");
	memcpy(&rec, in->buf + in->pos, head);
	in->pos += head;
	bytes = ((rec.has_time & 2 ? 1 : 0) + sift_pc64(rec.valid) + sift_pc64(rec.dims)) * sizeof(int64);
	SIFT_INVARIANT(in->len - in->pos >= bytes, "entity_month: truncated partition row");
	memcpy(rec.values, in->buf + in->pos, bytes);
	in->pos += bytes;
	k = (EmKey) {rec.entity_id, (rec.has_time & 2) ? (uint64) rec.values[n++] : 0, rec.month_id, rec.is_excl};
	r.time = (rec.has_time & 1) ? &rec.time : NULL;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
		if (rec.valid >> m & 1)
			r.meas[m] = &rec.values[n++];
		else if (!(rec.skip >> m & 1))
		{
			r.meas[m] = &zero;
			r.meas_null[m] = &is_null;
		}
	for (uint32 d = 0; d < a->shape.ndims; d++)
		if (rec.dims >> d & 1)
			r.dim[d] = &rec.values[n++];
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
