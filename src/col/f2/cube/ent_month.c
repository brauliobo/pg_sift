/*
 * col/f2/cube/ent_month.c - shared per-entity monthly summary (SEC_SCOPE_ENTITY_MONTH).
 * Stored once per scope object to accelerate GROUP BY entity_id queries across all scope keys.
 * Spills sorted runs to separate per-run BufFiles, merges via binary min-heap, and streams
 * section output directly to SiftScopeWrite with footer metadata and 64-bit cube offsets.
 * Portable (core/host.h only).
 */
/* check-memory: allow-allocs entity-month accumulator spills sorted runs to BufFile past budget */
#include "core/host.h"
#include "storage/fd.h"

#include "storage/buffile.h"
#include "storage/fd.h"

#include "col/f2/cube/int.h"
#include "core/cmp.h"
#include "core/hash.h"

typedef struct EmKey
{
	int64		entity_id;
	int32		month_id;
	uint8		is_excl;
} EmKey;

typedef struct EmSlot
{
	EmKey		k;
	SiftScopeCubeAcc cube;
} EmSlot;

typedef struct EmSpillRun
{
	BufFile    *f;
	uint32		n;
} EmSpillRun;

struct SiftEntityMonthAcc
{
	MemoryContext mcxt;
	SiftScopeShape shape;
	Size		budget;
	Size		bytes;
	uint32		max_entries;
	bool		sparse;
	EmSlot	   *slots;
	uint32		n;
	uint32		cap;
	uint32	   *ht;
	uint32		ht_cap;
	EmSpillRun *runs;
	uint32		nruns;
	uint32		cap_runs;
};

static inline SiftScopeShape
em_shape(SiftScopeShape s)
{
	return (SiftScopeShape) {
		.nmeas = s.nmeas,
		.float_meas = s.float_meas,
		.bin_meas = s.bin_meas,
		.bin_cut = s.bin_cut,
		.minmax = s.minmax
	};
}

static inline uint32
em_hash(const EmKey *k)
{
	uint64		h = sift_fmix64((uint64) k->entity_id);

	h ^= sift_fmix64(((uint64) (uint32) k->month_id << 1) | k->is_excl);
	return (uint32) (h ^ (h >> 32));
}

static inline int
em_key_cmp(const EmKey *x, const EmKey *y)
{
	if (x->entity_id != y->entity_id)
		return x->entity_id < y->entity_id ? -1 : 1;
	if (x->month_id != y->month_id)
		return x->month_id < y->month_id ? -1 : 1;
	return (x->is_excl > y->is_excl) - (x->is_excl < y->is_excl);
}

static int
em_slot_cmp(const void *a, const void *b)
{
	const EmSlot *x = a,
			   *y = b;

	return em_key_cmp(&x->k, &y->k);
}

static void
em_rehash(SiftEntityMonthAcc *a, uint32 cap)
{
	if (a->ht != NULL)
		pfree(a->ht);
	a->ht_cap = cap;
	a->ht = MemoryContextAllocZero(a->mcxt, sizeof(uint32) * cap);
	for (uint32 i = 0; i < a->n; i++)
	{
		uint32		at = em_hash(&a->slots[i].k) & (cap - 1);

		while (a->ht[at] != 0)
			at = (at + 1) & (cap - 1);
		a->ht[at] = i + 1;
	}
}

SiftEntityMonthAcc *
sift_em_begin(MemoryContext mcxt, SiftScopeShape shape, Size budget, uint64 nrows)
{
	SiftEntityMonthAcc *a = MemoryContextAllocZero(mcxt, sizeof(*a));

	a->mcxt = mcxt;
	a->shape = em_shape(shape);
	a->budget = Max(budget, (Size) (2 * 1024 * 1024));
	a->max_entries = nrows == 0 ? UINT32_MAX : (uint32) Min(nrows / SIFT_ENT_MONTH_MIN_ROWS, UINT32_MAX);
	return a;
}

static void
em_close_runs(SiftEntityMonthAcc *a)
{
	for (uint32 r = 0; r < a->nruns; r++)
		if (a->runs[r].f != NULL)
			BufFileClose(a->runs[r].f);
	a->nruns = 0;
}

/* The entries hold too few rows each or a granule was skipped: drop the summary so reads scan the parts */
void
sift_em_drop(SiftEntityMonthAcc *a)
{
	if (a == NULL || a->sparse)
		return;
	for (uint32 i = 0; i < a->n; i++)
		sift_scube_free(&a->slots[i].cube);
	a->n = 0;
	em_close_runs(a);
	a->sparse = true;
}

static void
em_spill(SiftEntityMonthAcc *a)
{
	EmSpillRun	run = {0};
	MemoryContext old;
	StringInfoData cb;

	if (a->n == 0)
		return;
	if (temp_file_limit == 0)
	{
		sift_em_drop(a);
		return;
	}
	old = MemoryContextSwitchTo(a->mcxt);
	qsort(a->slots, a->n, sizeof(*a->slots), em_slot_cmp);
	run.f = BufFileCreateTemp(false);
	run.n = a->n;
	initStringInfo(&cb);
	for (uint32 i = 0; i < a->n; i++)
	{
		uint32		clen;

		resetStringInfo(&cb);
		sift_scube_write(&cb, &a->slots[i].cube);
		clen = (uint32) cb.len;
		BufFileWrite(run.f, &a->slots[i].k, sizeof(EmKey));
		BufFileWrite(run.f, &clen, sizeof(clen));
		BufFileWrite(run.f, cb.data, clen);
		sift_scube_free(&a->slots[i].cube);
	}
	pfree(cb.data);
	if (a->nruns == a->cap_runs)
	{
		a->cap_runs = a->cap_runs == 0 ? 8 : a->cap_runs * 2;
		a->runs = a->runs == NULL ? palloc(a->cap_runs * sizeof(EmSpillRun)) : repalloc(a->runs, a->cap_runs * sizeof(EmSpillRun));
	}
	a->runs[a->nruns++] = run;
	a->n = 0;
	a->bytes = 0;
	if (a->ht != NULL)
		memset(a->ht, 0, sizeof(uint32) * a->ht_cap);
	MemoryContextSwitchTo(old);
}

static SiftScopeCubeAcc *
em_get(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl)
{
	EmKey		k = {entity_id, month_id, is_excl};
	uint32		at;

	if (a->sparse)
		return NULL;
	if (a->ht_cap == 0)
		em_rehash(a, 256);
	at = em_hash(&k) & (a->ht_cap - 1);
	while (a->ht[at] != 0)
	{
		uint32		idx = a->ht[at] - 1;

		if (a->slots[idx].k.entity_id == entity_id && a->slots[idx].k.month_id == month_id && a->slots[idx].k.is_excl == is_excl)
			return &a->slots[idx].cube;
		at = (at + 1) & (a->ht_cap - 1);
	}
	if (a->n == a->max_entries)
	{
		sift_em_drop(a);
		return NULL;
	}
	if (a->n == a->cap)
	{
		a->cap = a->cap == 0 ? 128 : a->cap * 2;
		a->slots = a->slots == NULL ? MemoryContextAlloc(a->mcxt, a->cap * sizeof(EmSlot)) : repalloc(a->slots, a->cap * sizeof(EmSlot));
	}
	a->slots[a->n].k = k;
	sift_scube_init(&a->slots[a->n].cube, a->shape);
	a->bytes += sizeof(EmSlot) + sift_scube_bytes(&a->slots[a->n].cube);
	a->n++;
	if (a->n * 2 > a->ht_cap)
		em_rehash(a, a->ht_cap * 2);
	else
		a->ht[at] = a->n;
	return &a->slots[a->n - 1].cube;
}

void
sift_em_add_cube(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src)
{
	SiftScopeCubeAcc *dst;
	SiftScopeCubeAcc flat;

	if (a == NULL || a->sparse || src->row_count == 0)
		return;
	if (a->bytes > a->budget && temp_file_limit != 0)
		em_spill(a);
	dst = em_get(a, entity_id, month_id, is_excl);
	if (dst == NULL)
		return;
	flat = *src;
	flat.shape = a->shape;
	memset(flat.dim, 0, sizeof(flat.dim));
	memset(flat.rollup, 0, sizeof(flat.rollup));
	memset(flat.dset, 0, sizeof(flat.dset));
	sift_scube_merge(dst, &flat, NULL);
}

void
sift_em_add_row(SiftEntityMonthAcc *a, int64 entity_id, const SiftScopeRows *r, uint32 row, uint8 is_excl)
{
	int32		month_id;
	SiftScopeRows flat;
	SiftScopeCubeAcc *dst;

	if (a == NULL || a->sparse)
		return;
	if (a->bytes > a->budget && temp_file_limit != 0)
		em_spill(a);
	month_id = (r->time != NULL && (r->time_null == NULL || !r->time_null[row])) ?
		sift_scope_month_of(r->time[row]) : SIFT_SCOPE_NO_MONTH;
	dst = em_get(a, entity_id, month_id, is_excl);
	if (dst == NULL)
		return;
	flat = *r;
	memset(flat.dim, 0, sizeof(flat.dim));
	memset(flat.dset, 0, sizeof(flat.dset));
	sift_scube_add_row(dst, &flat, row, NULL);
}

/* Streaming output builder for SEC_SCOPE_ENTITY_MONTH: cubes first, then fences, entries, and footer */
typedef struct EmOut
{
	SiftScopeWrite *out;
	uint64		base;
	SiftScopeEntityMonthEntry *entries;
	uint32		n;
	uint32		cap;
	int64	   *fences;
	uint32		nfences;
	uint32		cap_fences;
	StringInfoData scratch;
} EmOut;

static void
em_out_init(EmOut *eo, SiftScopeWrite *out)
{
	memset(eo, 0, sizeof(*eo));
	eo->out = out;
	eo->base = out->len;
	initStringInfo(&eo->scratch);
}

static void
em_out_free(EmOut *eo)
{
	if (eo->scratch.data != NULL)
		pfree(eo->scratch.data);
	if (eo->entries != NULL)
		pfree(eo->entries);
	if (eo->fences != NULL)
		pfree(eo->fences);
}

static void
em_out_push(EmOut *eo, const EmKey *k, uint64 cube_off, uint32 cube_len)
{
	if (eo->n == eo->cap)
	{
		eo->cap = eo->cap == 0 ? 256 : eo->cap * 2;
		/* check-memory: allow bounded by entity-month section entries */
		eo->entries = eo->entries == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) eo->cap * sizeof(*eo->entries)) :
			repalloc_huge(eo->entries, (Size) eo->cap * sizeof(*eo->entries));	/* check-memory: allow bounded by entity-month section entries */
	}
	if ((eo->n % SIFT_ENT_MONTH_FENCE) == 0)
	{
		if (eo->nfences == eo->cap_fences)
		{
			eo->cap_fences = eo->cap_fences == 0 ? 16 : eo->cap_fences * 2;
			/* check-memory: allow bounded by entity-month fence count */
			eo->fences = eo->fences == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) eo->cap_fences * sizeof(int64)) :
				repalloc_huge(eo->fences, (Size) eo->cap_fences * sizeof(int64));	/* check-memory: allow bounded by entity-month fence count */
		}
		eo->fences[eo->nfences++] = k->entity_id;
	}
	eo->entries[eo->n++] = (SiftScopeEntityMonthEntry) {
		.entity_id = k->entity_id,
		.month_id = k->month_id,
		.cube_len = cube_len,
		.cube_off = cube_off,
		.is_excl = k->is_excl
	};
}

static void
em_out_emit_cube(EmOut *eo, const EmKey *k, const SiftScopeCubeAcc *cube)
{
	uint64		off = eo->out->len - eo->base;

	resetStringInfo(&eo->scratch);
	sift_scube_write(&eo->scratch, cube);
	sift_scope_write(eo->out, eo->scratch.data, (uint64) eo->scratch.len);
	em_out_push(eo, k, off, (uint32) eo->scratch.len);
}

static void
em_out_finish(EmOut *eo)
{
	SiftScopeEntityMonthHeader hdr = {.magic = SIFT_ENT_MONTH_MAGIC};

	sift_scope_write_pad(eo->out);
	hdr.nentries = eo->n;
	hdr.nfences = eo->nfences;
	hdr.cubes_off = 0;
	hdr.fences_off = eo->out->len - eo->base;
	if (eo->nfences > 0)
		sift_scope_write(eo->out, eo->fences, (uint64) eo->nfences * sizeof(int64));
	hdr.entries_off = eo->out->len - eo->base;
	if (eo->n > 0)
		sift_scope_write(eo->out, eo->entries, (uint64) eo->n * sizeof(*eo->entries));
	sift_scope_write(eo->out, &hdr, sizeof(hdr));
}

/* Per-run cursor for k-way heap merge of spilled BufFiles + optional in-memory sorted slots */
typedef struct EmCursor
{
	BufFile    *f;
	EmSlot	   *mem;
	uint32		mem_pos;
	uint32		rem;
	EmKey		k;
	SiftScopeCubeAcc cube;
	char	   *buf;
	uint32		buf_cap;
	bool		valid;
} EmCursor;

static void
em_cursor_next(EmCursor *c)
{
	uint32		clen;

	if (c->valid)
	{
		if (c->mem == NULL)
			sift_scube_free(&c->cube);
	}
	c->valid = false;
	if (c->rem == 0)
		return;
	c->rem--;
	if (c->mem != NULL)
	{
		c->k = c->mem[c->mem_pos].k;
		c->cube = c->mem[c->mem_pos].cube;
		c->mem_pos++;
		c->valid = true;
		return;
	}
	BufFileReadExact(c->f, &c->k, sizeof(EmKey));
	BufFileReadExact(c->f, &clen, sizeof(clen));
	if (clen > c->buf_cap)
	{
		c->buf_cap = Max(clen, 1024);
		c->buf = c->buf == NULL ? palloc(c->buf_cap) : repalloc(c->buf, c->buf_cap);
	}
	BufFileReadExact(c->f, c->buf, clen);
	SIFT_INVARIANT(sift_scube_read(c->buf, clen, &c->cube), "entity_month: damaged spill cube");
	c->valid = true;
}

static void
em_heap_sift_down(uint32 *heap, uint32 hsize, uint32 pos, const EmCursor *cur)
{
	uint32		v = heap[pos];

	for (;;)
	{
		uint32		ch = 2 * pos + 1;

		if (ch >= hsize)
			break;
		if (ch + 1 < hsize && em_key_cmp(&cur[heap[ch + 1]].k, &cur[heap[ch]].k) < 0)
			ch++;
		if (em_key_cmp(&cur[v].k, &cur[heap[ch]].k) <= 0)
			break;
		heap[pos] = heap[ch];
		pos = ch;
	}
	heap[pos] = v;
}

static void
em_heap_push(uint32 *heap, uint32 *hsize, uint32 id, const EmCursor *cur)
{
	uint32		pos = (*hsize)++;

	while (pos > 0)
	{
		uint32		p = (pos - 1) / 2;

		if (em_key_cmp(&cur[heap[p]].k, &cur[id].k) <= 0)
			break;
		heap[pos] = heap[p];
		pos = p;
	}
	heap[pos] = id;
}

bool
sift_em_finish(SiftEntityMonthAcc *a, SiftScopeWrite *out)
{
	EmOut		eo;
	bool		ok = true;

	if (a->sparse)
		return false;
	if (a->n == 0 && a->nruns == 0)
		return true;
	em_out_init(&eo, out);
	if (a->nruns == 0)
	{
		qsort(a->slots, a->n, sizeof(*a->slots), em_slot_cmp);
		for (uint32 i = 0; i < a->n; i++)
		{
			em_out_emit_cube(&eo, &a->slots[i].k, &a->slots[i].cube);
			sift_scube_free(&a->slots[i].cube);
		}
		a->n = 0;
	}
	else
	{
		uint32		nc = a->nruns + (a->n > 0 ? 1 : 0);
		EmCursor   *cur = palloc0(nc * sizeof(EmCursor));
		uint32	   *heap = palloc(nc * sizeof(uint32));
		uint32		hsize = 0;

		if (a->n > 0)
			qsort(a->slots, a->n, sizeof(*a->slots), em_slot_cmp);
		for (uint32 r = 0; r < a->nruns; r++)
		{
			SIFT_INVARIANT(BufFileSeek(a->runs[r].f, 0, 0, SEEK_SET) == 0, "entity_month: rewind failed");
			cur[r].f = a->runs[r].f;
			cur[r].rem = a->runs[r].n;
			em_cursor_next(&cur[r]);
			if (cur[r].valid)
				em_heap_push(heap, &hsize, r, cur);
		}
		if (a->n > 0)
		{
			uint32		mr = a->nruns;

			cur[mr].mem = a->slots;
			cur[mr].rem = a->n;
			em_cursor_next(&cur[mr]);
			if (cur[mr].valid)
				em_heap_push(heap, &hsize, mr, cur);
		}
		while (hsize > 0)
		{
			uint32		top = heap[0];
			EmKey		best = cur[top].k;
			SiftScopeCubeAcc acc;

			sift_scube_init(&acc, a->shape);
			while (hsize > 0 && em_key_cmp(&cur[heap[0]].k, &best) == 0)
			{
				uint32		r = heap[0];

				sift_scube_merge(&acc, &cur[r].cube, NULL);
				if (cur[r].mem != NULL)
					sift_scube_free(&cur[r].cube);
				em_cursor_next(&cur[r]);
				if (cur[r].valid)
					em_heap_sift_down(heap, hsize, 0, cur);
				else
				{
					hsize--;
					if (hsize > 0)
					{
						heap[0] = heap[hsize];
						em_heap_sift_down(heap, hsize, 0, cur);
					}
				}
			}
			if (eo.n >= a->max_entries)
			{
				sift_scube_free(&acc);
				ok = false;
				break;
			}
			em_out_emit_cube(&eo, &best, &acc);
			sift_scube_free(&acc);
		}
		for (uint32 r = 0; r < nc; r++)
		{
			if (cur[r].valid)
				sift_scube_free(&cur[r].cube);
			if (cur[r].mem != NULL)
				while (cur[r].mem_pos < a->n)
					sift_scube_free(&a->slots[cur[r].mem_pos++].cube);
			if (cur[r].buf != NULL)
				pfree(cur[r].buf);
		}
		pfree(heap);
		pfree(cur);
		a->n = 0;
	}
	em_close_runs(a);
	if (ok)
		em_out_finish(&eo);
	em_out_free(&eo);
	return ok;
}

static bool
em_open_sec_hdr(const SiftScopeSection *sec, SiftScopeEntityMonthHeader *hdr)
{
	uint64		body_end;

	if (sec->len < sizeof(*hdr))
		return false;
	body_end = sec->len - sizeof(*hdr);
	sift_scope_bytes_read(sec, body_end, sizeof(*hdr), hdr);
	return hdr->magic == SIFT_ENT_MONTH_MAGIC &&
		hdr->nfences == (hdr->nentries + SIFT_ENT_MONTH_FENCE - 1) / SIFT_ENT_MONTH_FENCE &&
		hdr->cubes_off <= body_end &&
		hdr->fences_off <= body_end &&
		hdr->entries_off <= body_end &&
		(uint64) hdr->nfences * sizeof(int64) <= body_end - hdr->fences_off &&
		(uint64) hdr->nentries * sizeof(SiftScopeEntityMonthEntry) <= body_end - hdr->entries_off;
}

static bool
em_open_hdr(const SiftScopeMeta *m, SiftScopeEntityMonthHeader *hdr)
{
	return em_open_sec_hdr(&m->entity_month, hdr);
}

uint32
sift_em_nentries(const SiftScopeSection *sec)
{
	SiftScopeEntityMonthHeader hdr;

	return em_open_sec_hdr(sec, &hdr) ? hdr.nentries : 0;
}

static uint32
em_find_entity(const SiftScopeMeta *m, const SiftScopeEntityMonthHeader *hdr, int64 entity_id)
{
	uint32		lo = 0,
				hi = hdr->nfences,
				f;

	if (hdr->nentries == 0)
		return 0;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		fv;

		sift_scope_bytes_read(&m->entity_month, hdr->fences_off + (uint64) mid * sizeof(fv), sizeof(fv), &fv);
		if (fv < entity_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	f = lo == 0 ? 0 : lo - 1;
	lo = f * SIFT_ENT_MONTH_FENCE;
	hi = Min(hdr->nentries, lo + SIFT_ENT_MONTH_FENCE);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeEntityMonthEntry e;

		sift_scope_bytes_read(&m->entity_month, hdr->entries_off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.entity_id < entity_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

bool
sift_scope_entity_month_cube(const SiftScopeMeta *m, int64 entity_id, int32 month_lo, int32 month_hi,
							 bool include_live, bool include_excl, SiftScopeShape shape, SiftScopeCubeAcc *out)
{
	SiftScopeEntityMonthHeader hdr;
	uint32		at;
	bool		any = false;

	if (!em_open_hdr(m, &hdr))
		return false;
	at = em_find_entity(m, &hdr, entity_id);
	for (; at < hdr.nentries; at++)
	{
		SiftScopeEntityMonthEntry e;
		char	   *owned;
		const char *bytes;
		SiftScopeCubeAcc c;

		sift_scope_bytes_read(&m->entity_month, hdr.entries_off + (uint64) at * sizeof(e), sizeof(e), &e);
		if (e.entity_id != entity_id)
			break;
		if ((e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl))
			continue;
		if (month_lo != SIFT_SCOPE_NO_MONTH && (e.month_id < month_lo || e.month_id > month_hi))
			continue;
		if (!sift_scope_bytes_fit(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len))
			continue;
		bytes = sift_scope_bytes_view(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len, &owned);
		if (sift_scube_read(bytes, e.cube_len, &c))
		{
			if (!any)
			{
				*out = c;
				any = true;
			}
			else
			{
				sift_scube_merge(out, &c, NULL);
				sift_scube_free(&c);
			}
		}
		if (owned != NULL)
			pfree(owned);
	}
	if (!any)
		(void) shape;
	return any;
}

uint32
sift_scope_entity_months(const SiftScopeMeta *m, int64 entity_id, bool include_live, bool include_excl, int32 *months, uint32 max)
{
	SiftScopeEntityMonthHeader hdr;
	uint32		at,
				n = 0;
	int32		last_month = SIFT_SCOPE_NO_MONTH;

	if (!em_open_hdr(m, &hdr))
		return 0;
	at = em_find_entity(m, &hdr, entity_id);
	for (; at < hdr.nentries; at++)
	{
		SiftScopeEntityMonthEntry e;

		sift_scope_bytes_read(&m->entity_month, hdr.entries_off + (uint64) at * sizeof(e), sizeof(e), &e);
		if (e.entity_id != entity_id)
			break;
		if ((e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl))
			continue;
		if (e.month_id == SIFT_SCOPE_NO_MONTH)
			continue;
		if (n == 0 || last_month != e.month_id)
		{
			if (n < max)
				months[n] = e.month_id;
			last_month = e.month_id;
			n++;
		}
	}
	return n;
}

#define EM_SEC_BATCH 64

typedef struct EmSecCur
{
	const SiftScopeSection *sec;
	SiftScopeEntityMonthHeader hdr;
	uint32		pos;
	uint32		buf_at;
	uint32		buf_n;
	SiftScopeEntityMonthEntry buf[EM_SEC_BATCH];
	EmKey		k;
	SiftScopeEntityMonthEntry cur;
	bool		valid;
} EmSecCur;

static void
em_seccur_next(EmSecCur *c)
{
	c->valid = false;
	if (c->pos >= c->hdr.nentries)
		return;
	if (c->buf_at >= c->buf_n)
	{
		uint32		take = Min((uint32) EM_SEC_BATCH, c->hdr.nentries - c->pos);

		sift_scope_bytes_read(c->sec, c->hdr.entries_off + (uint64) c->pos * sizeof(SiftScopeEntityMonthEntry),
							  (uint64) take * sizeof(SiftScopeEntityMonthEntry), c->buf);
		c->buf_at = 0;
		c->buf_n = take;
	}
	c->cur = c->buf[c->buf_at++];
	c->pos++;
	c->k = (EmKey) {c->cur.entity_id, c->cur.month_id, c->cur.is_excl};
	c->valid = true;
}

static void
em_secheap_sift_down(uint32 *heap, uint32 hsize, uint32 pos, const EmSecCur *cur)
{
	uint32		v = heap[pos];

	for (;;)
	{
		uint32		ch = 2 * pos + 1;

		if (ch >= hsize)
			break;
		if (ch + 1 < hsize && em_key_cmp(&cur[heap[ch + 1]].k, &cur[heap[ch]].k) < 0)
			ch++;
		if (em_key_cmp(&cur[v].k, &cur[heap[ch]].k) <= 0)
			break;
		heap[pos] = heap[ch];
		pos = ch;
	}
	heap[pos] = v;
}

static void
em_secheap_push(uint32 *heap, uint32 *hsize, uint32 id, const EmSecCur *cur)
{
	uint32		pos = (*hsize)++;

	while (pos > 0)
	{
		uint32		p = (pos - 1) / 2;

		if (em_key_cmp(&cur[heap[p]].k, &cur[id].k) <= 0)
			break;
		heap[pos] = heap[p];
		pos = p;
	}
	heap[pos] = id;
}

/* Single k-way min-heap streaming merge of nsecs sorted SEC_SCOPE_ENTITY_MONTH sections */
void
sift_em_merge_sections(const SiftScopeSection *secs, uint32 nsecs, SiftScopeWrite *out)
{
	EmSecCur   *cur;
	uint32	   *heap;
	uint32		hsize = 0;
	EmOut		eo;

	if (nsecs == 0)
		return;
	cur = palloc0(nsecs * sizeof(EmSecCur));
	heap = palloc(nsecs * sizeof(uint32));
	for (uint32 s = 0; s < nsecs; s++)
	{
		if (secs[s].len == 0 || !em_open_sec_hdr(&secs[s], &cur[s].hdr) || cur[s].hdr.nentries == 0)
			continue;
		cur[s].sec = &secs[s];
		em_seccur_next(&cur[s]);
		if (cur[s].valid)
			em_secheap_push(heap, &hsize, s, cur);
	}
	if (hsize == 0)
	{
		pfree(heap);
		pfree(cur);
		return;
	}
	em_out_init(&eo, out);
	while (hsize > 0)
	{
		uint32		s0 = heap[0];
		EmKey		best = cur[s0].k;
		SiftScopeEntityMonthEntry e0 = cur[s0].cur;

		em_seccur_next(&cur[s0]);
		if (cur[s0].valid)
			em_secheap_sift_down(heap, hsize, 0, cur);
		else
		{
			hsize--;
			if (hsize > 0)
			{
				heap[0] = heap[hsize];
				em_secheap_sift_down(heap, hsize, 0, cur);
			}
		}
		if (hsize == 0 || em_key_cmp(&cur[heap[0]].k, &best) != 0)
		{
			uint64		off = eo.out->len - eo.base;

			sift_scope_stream_range(eo.out, cur[s0].sec, cur[s0].hdr.cubes_off + e0.cube_off, e0.cube_len);
			em_out_push(&eo, &best, off, e0.cube_len);
		}
		else
		{
			SiftScopeCubeAcc acc;
			char	   *owned;
			const char *bytes = sift_scope_bytes_view(cur[s0].sec, cur[s0].hdr.cubes_off + e0.cube_off, e0.cube_len, &owned);
			bool		have = sift_scube_read(bytes, e0.cube_len, &acc);

			if (owned != NULL)
				pfree(owned);
			while (hsize > 0 && em_key_cmp(&cur[heap[0]].k, &best) == 0)
			{
				uint32		sr = heap[0];
				SiftScopeEntityMonthEntry er = cur[sr].cur;
				SiftScopeCubeAcc cb;
				char	   *ob;
				const char *bb = sift_scope_bytes_view(cur[sr].sec, cur[sr].hdr.cubes_off + er.cube_off, er.cube_len, &ob);

				if (sift_scube_read(bb, er.cube_len, &cb))
				{
					if (!have)
					{
						acc = cb;
						have = true;
					}
					else
					{
						sift_scube_merge(&acc, &cb, NULL);
						sift_scube_free(&cb);
					}
				}
				if (ob != NULL)
					pfree(ob);
				em_seccur_next(&cur[sr]);
				if (cur[sr].valid)
					em_secheap_sift_down(heap, hsize, 0, cur);
				else
				{
					hsize--;
					if (hsize > 0)
					{
						heap[0] = heap[hsize];
						em_secheap_sift_down(heap, hsize, 0, cur);
					}
				}
			}
			if (have)
			{
				em_out_emit_cube(&eo, &best, &acc);
				sift_scube_free(&acc);
			}
		}
	}
	em_out_finish(&eo);
	em_out_free(&eo);
	pfree(heap);
	pfree(cur);
}
