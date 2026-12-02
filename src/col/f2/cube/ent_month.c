/*
 * col/f2/cube/ent_month.c - shared per-entity monthly summary (SEC_SCOPE_ENTITY_MONTH).
 * Stored once per scope object to accelerate GROUP BY entity_id queries across all scope keys.
 * Portable (core/host.h only).
 */
/* check-memory: allow-allocs entity-month accumulator spills sorted runs to BufFile past budget */
#include "core/host.h"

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
	int			file;
	off_t		off;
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
	BufFile    *spill;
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

static int
em_slot_cmp(const void *a, const void *b)
{
	const EmSlot *x = a,
			   *y = b;

	if (x->k.entity_id != y->k.entity_id)
		return x->k.entity_id < y->k.entity_id ? -1 : 1;
	if (x->k.month_id != y->k.month_id)
		return x->k.month_id < y->k.month_id ? -1 : 1;
	return (x->k.is_excl > y->k.is_excl) - (x->k.is_excl < y->k.is_excl);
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

/* The entries hold too few rows each or a granule was skipped: drop the summary so reads scan the parts */
void
sift_em_drop(SiftEntityMonthAcc *a)
{
	if (a == NULL || a->sparse)
		return;
	for (uint32 i = 0; i < a->n; i++)
		sift_scube_free(&a->slots[i].cube);
	a->n = 0;
	a->nruns = 0;
	a->sparse = true;
	if (a->spill != NULL)
		BufFileClose(a->spill);
	a->spill = NULL;
}

static void
em_spill(SiftEntityMonthAcc *a)
{
	EmSpillRun	run = {0};
	MemoryContext old;

	if (a->n == 0)
		return;
	if (temp_file_limit == 0)
	{
		sift_em_drop(a);
		return;
	}
	old = MemoryContextSwitchTo(a->mcxt);
	qsort(a->slots, a->n, sizeof(*a->slots), em_slot_cmp);
	if (a->spill == NULL)
		a->spill = BufFileCreateTemp(false);
	BufFileTell(a->spill, &run.file, &run.off);
	run.n = a->n;
	for (uint32 i = 0; i < a->n; i++)
	{
		StringInfoData cb;
		uint32		clen;

		initStringInfo(&cb);
		sift_scube_write(&cb, &a->slots[i].cube);
		clen = cb.len;
		BufFileWrite(a->spill, &a->slots[i].k, sizeof(EmKey));
		BufFileWrite(a->spill, &clen, sizeof(clen));
		BufFileWrite(a->spill, cb.data, clen);
		pfree(cb.data);
		sift_scube_free(&a->slots[i].cube);
	}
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
	if (a->bytes > a->budget)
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
	if (a->bytes > a->budget)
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

typedef struct EmCursor
{
	BufFile    *f;
	int			cur_file;
	pgoff_t		cur_off;
	uint32		rem;
	EmKey		k;
	SiftScopeCubeAcc cube;
	bool		valid;
} EmCursor;

static void
em_cursor_next(EmCursor *c)
{
	uint32		clen;
	char	   *buf;

	if (c->valid)
		sift_scube_free(&c->cube);
	c->valid = false;
	if (c->rem == 0)
		return;
	c->rem--;
	SIFT_INVARIANT(BufFileSeek(c->f, c->cur_file, c->cur_off, SEEK_SET) == 0, "entity_month: seek failed");
	BufFileReadExact(c->f, &c->k, sizeof(EmKey));
	BufFileReadExact(c->f, &clen, sizeof(clen));
	buf = palloc(Max(clen, 1));
	BufFileReadExact(c->f, buf, clen);
	BufFileTell(c->f, &c->cur_file, &c->cur_off);
	SIFT_INVARIANT(sift_scube_read(buf, clen, &c->cube), "entity_month: damaged spill cube");
	pfree(buf);
	c->valid = true;
}

static void
em_emit_one(const EmKey *k, const SiftScopeCubeAcc *cube, StringInfo cubes,
			SiftScopeEntityMonthEntry **entries, uint32 *n, uint32 *cap,
			int64 **fences, uint32 *nfences, uint32 *cap_fences)
{
	uint32		off = cubes->len;
	SiftScopeEntityMonthEntry e;

	sift_scube_write(cubes, cube);
	e = (SiftScopeEntityMonthEntry) {
		.entity_id = k->entity_id,
		.month_id = k->month_id,
		.is_excl = k->is_excl,
		.cube_off = off,
		.cube_len = cubes->len - off
	};
	if (*n == *cap)
	{
		*cap = *cap == 0 ? 256 : *cap * 2;
		/* check-memory: allow bounded by entity-month spill run */
		*entries = *entries == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) *cap * sizeof(**entries)) :
			repalloc_huge(*entries, (Size) *cap * sizeof(**entries));	/* check-memory: allow bounded by entity-month spill run */
	}
	if ((*n % SIFT_ENT_MONTH_FENCE) == 0)
	{
		if (*nfences == *cap_fences)
		{
			*cap_fences = *cap_fences == 0 ? 16 : *cap_fences * 2;
			*fences = *fences == NULL ? palloc(*cap_fences * sizeof(int64)) : repalloc(*fences, *cap_fences * sizeof(int64));
		}
		(*fences)[(*nfences)++] = k->entity_id;
	}
	(*entries)[(*n)++] = e;
}

bool
sift_em_finish(SiftEntityMonthAcc *a, StringInfo out)
{
	StringInfoData cubes;
	SiftScopeEntityMonthEntry *entries = NULL;
	int64	   *fences = NULL;
	uint32		n = 0,
				cap = 0,
				nfences = 0,
				cap_fences = 0;
	SiftScopeEntityMonthHeader hdr = {.magic = SIFT_ENT_MONTH_MAGIC};

	initStringInfo(out);
	if (a->sparse)
		return false;
	initStringInfo(&cubes);
	if (a->n == 0 && a->nruns == 0)
		return true;
	if (a->nruns == 0)
	{
		qsort(a->slots, a->n, sizeof(*a->slots), em_slot_cmp);
		for (uint32 i = 0; i < a->n; i++)
		{
			em_emit_one(&a->slots[i].k, &a->slots[i].cube, &cubes, &entries, &n, &cap, &fences, &nfences, &cap_fences);
			sift_scube_free(&a->slots[i].cube);
		}
	}
	else
	{
		uint32		nc;
		EmCursor   *cur;
		uint32		in_pos = 0;

		qsort(a->slots, a->n, sizeof(*a->slots), em_slot_cmp);
		nc = a->nruns;
		cur = palloc0(nc * sizeof(EmCursor));
		for (uint32 r = 0; r < nc; r++)
		{
			cur[r].f = a->spill;
			cur[r].cur_file = a->runs[r].file;
			cur[r].cur_off = a->runs[r].off;
			cur[r].rem = a->runs[r].n;
			em_cursor_next(&cur[r]);
		}
		for (;;)
		{
			EmKey		best = {0};
			bool		have = false;
			SiftScopeCubeAcc acc;
			bool		acc_init = false;

			if (in_pos < a->n)
			{
				best = a->slots[in_pos].k;
				have = true;
			}
			for (uint32 r = 0; r < nc; r++)
			{
				if (!cur[r].valid)
					continue;
				if (!have ||
					cur[r].k.entity_id < best.entity_id ||
					(cur[r].k.entity_id == best.entity_id && cur[r].k.month_id < best.month_id) ||
					(cur[r].k.entity_id == best.entity_id && cur[r].k.month_id == best.month_id && cur[r].k.is_excl < best.is_excl))
				{
					best = cur[r].k;
					have = true;
				}
			}
			if (!have)
				break;
			sift_scube_init(&acc, a->shape);
			if (in_pos < a->n && a->slots[in_pos].k.entity_id == best.entity_id &&
				a->slots[in_pos].k.month_id == best.month_id && a->slots[in_pos].k.is_excl == best.is_excl)
			{
				sift_scube_merge(&acc, &a->slots[in_pos].cube, NULL);
				sift_scube_free(&a->slots[in_pos].cube);
				in_pos++;
				acc_init = true;
			}
			for (uint32 r = 0; r < nc; r++)
			{
				if (cur[r].valid && cur[r].k.entity_id == best.entity_id &&
					cur[r].k.month_id == best.month_id && cur[r].k.is_excl == best.is_excl)
				{
					sift_scube_merge(&acc, &cur[r].cube, NULL);
					em_cursor_next(&cur[r]);
					acc_init = true;
				}
			}
			if (acc_init)
				em_emit_one(&best, &acc, &cubes, &entries, &n, &cap, &fences, &nfences, &cap_fences);
			sift_scube_free(&acc);
		}
		pfree(cur);
	}
	if (a->spill != NULL)
		BufFileClose(a->spill);
	if (n > a->max_entries)
	{
		pfree(cubes.data);
		pfree(entries);
		pfree(fences);
		return false;
	}
	hdr.nentries = n;
	hdr.nfences = nfences;
	hdr.cubes_off = sizeof(hdr);
	appendBinaryStringInfo(out, (char *) &hdr, sizeof(hdr));
	appendBinaryStringInfo(out, cubes.data, cubes.len);
	while (out->len % 8 != 0)
		appendStringInfoChar(out, '\0');
	hdr.fences_off = out->len;
	if (nfences > 0)
		appendBinaryStringInfo(out, (char *) fences, (int) (nfences * sizeof(int64)));
	hdr.entries_off = out->len;
	if (n > 0)
		appendBinaryStringInfo(out, (char *) entries, (int) ((Size) n * sizeof(*entries)));
	memcpy(out->data, &hdr, sizeof(hdr));
	pfree(cubes.data);
	if (entries != NULL)
		pfree(entries);
	if (fences != NULL)
		pfree(fences);
	return true;
}

static bool
em_open_hdr(const SiftScopeMeta *m, SiftScopeEntityMonthHeader *hdr)
{
	if (m->entity_month.len < sizeof(*hdr))
		return false;
	sift_scope_bytes_read(&m->entity_month, 0, sizeof(*hdr), hdr);
	return hdr->magic == SIFT_ENT_MONTH_MAGIC &&
		hdr->nfences == (hdr->nentries + SIFT_ENT_MONTH_FENCE - 1) / SIFT_ENT_MONTH_FENCE &&
		hdr->entries_off + (uint64) hdr->nentries * sizeof(SiftScopeEntityMonthEntry) <= m->entity_month.len;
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
		if (n == 0 || months[n - 1] != e.month_id)
		{
			if (n < max)
				months[n] = e.month_id;
			n++;
		}
	}
	return n;
}

/* Two-pointer O(N + M) merge of two sorted SEC_SCOPE_ENTITY_MONTH sections (for L0 added-parts refresh) */
void
sift_em_merge_sections(const SiftScopeSection *sa, const SiftScopeSection *sb, StringInfo out)
{
	SiftScopeMeta ma = {.entity_month = *sa},
				mb = {.entity_month = *sb};
	SiftScopeEntityMonthHeader ha = {0},
				hb = {0};
	bool		oka = sa->len > 0 && em_open_hdr(&ma, &ha),
				okb = sb->len > 0 && em_open_hdr(&mb, &hb);
	uint32		ia = 0,
				ib = 0,
				na = oka ? ha.nentries : 0,
				nb = okb ? hb.nentries : 0;
	StringInfoData cubes;
	SiftScopeEntityMonthEntry *entries = NULL;
	int64	   *fences = NULL;
	uint32		n = 0,
				cap = 0,
				nfences = 0,
				cap_fences = 0;
	SiftScopeEntityMonthHeader hdr = {.magic = SIFT_ENT_MONTH_MAGIC};

	initStringInfo(out);
	if (na == 0 && nb == 0)
		return;
	initStringInfo(&cubes);
	while (ia < na || ib < nb)
	{
		SiftScopeEntityMonthEntry ea = {0},
					eb = {0};
		int			cmp;

		if (ia < na)
			sift_scope_bytes_read(sa, ha.entries_off + (uint64) ia * sizeof(ea), sizeof(ea), &ea);
		if (ib < nb)
			sift_scope_bytes_read(sb, hb.entries_off + (uint64) ib * sizeof(eb), sizeof(eb), &eb);
		if (ia == na)
			cmp = 1;
		else if (ib == nb)
			cmp = -1;
		else if (ea.entity_id != eb.entity_id)
			cmp = ea.entity_id < eb.entity_id ? -1 : 1;
		else if (ea.month_id != eb.month_id)
			cmp = ea.month_id < eb.month_id ? -1 : 1;
		else
			cmp = (ea.is_excl > eb.is_excl) - (ea.is_excl < eb.is_excl);

		if (cmp == 0)
		{
			SiftScopeCubeAcc ca,
						cb;
			char	   *oa,
					   *ob;
			const char *ba = sift_scope_bytes_view(sa, ha.cubes_off + ea.cube_off, ea.cube_len, &oa),
					   *bb = sift_scope_bytes_view(sb, hb.cubes_off + eb.cube_off, eb.cube_len, &ob);

			if (sift_scube_read(ba, ea.cube_len, &ca) && sift_scube_read(bb, eb.cube_len, &cb))
			{
				sift_scube_merge(&ca, &cb, NULL);
				em_emit_one(&(EmKey) {ea.entity_id, ea.month_id, ea.is_excl}, &ca, &cubes, &entries, &n, &cap, &fences, &nfences, &cap_fences);
				sift_scube_free(&ca);
				sift_scube_free(&cb);
			}
			if (oa != NULL)
				pfree(oa);
			if (ob != NULL)
				pfree(ob);
			ia++;
			ib++;
		}
		else
		{
			const SiftScopeSection *s = cmp < 0 ? sa : sb;
			const SiftScopeEntityMonthHeader *h = cmp < 0 ? &ha : &hb;
			SiftScopeEntityMonthEntry e = cmp < 0 ? ea : eb;
			uint32		off = cubes.len;
			char	   *owned;
			const char *bytes = sift_scope_bytes_view(s, h->cubes_off + e.cube_off, e.cube_len, &owned);

			appendBinaryStringInfo(&cubes, bytes, e.cube_len);
			if (owned != NULL)
				pfree(owned);
			e.cube_off = off;
			if (n == cap)
			{
				cap = cap == 0 ? 256 : cap * 2;
				/* check-memory: allow bounded by merged entity-month section */
				entries = entries == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) cap * sizeof(*entries)) :
					repalloc_huge(entries, (Size) cap * sizeof(*entries));	/* check-memory: allow bounded by merged entity-month section */
			}
			if ((n % SIFT_ENT_MONTH_FENCE) == 0)
			{
				if (nfences == cap_fences)
				{
					cap_fences = cap_fences == 0 ? 16 : cap_fences * 2;
					fences = fences == NULL ? palloc(cap_fences * sizeof(int64)) : repalloc(fences, cap_fences * sizeof(int64));
				}
				fences[nfences++] = e.entity_id;
			}
			entries[n++] = e;
			if (cmp < 0)
				ia++;
			else
				ib++;
		}
	}
	hdr.nentries = n;
	hdr.nfences = nfences;
	hdr.cubes_off = sizeof(hdr);
	appendBinaryStringInfo(out, (char *) &hdr, sizeof(hdr));
	appendBinaryStringInfo(out, cubes.data, cubes.len);
	while (out->len % 8 != 0)
		appendStringInfoChar(out, '\0');
	hdr.fences_off = out->len;
	if (nfences > 0)
		appendBinaryStringInfo(out, (char *) fences, (int) (nfences * sizeof(int64)));
	hdr.entries_off = out->len;
	if (n > 0)
		appendBinaryStringInfo(out, (char *) entries, (int) ((Size) n * sizeof(*entries)));
	memcpy(out->data, &hdr, sizeof(hdr));
	pfree(cubes.data);
	if (entries != NULL)
		pfree(entries);
	if (fences != NULL)
		pfree(fences);
}
