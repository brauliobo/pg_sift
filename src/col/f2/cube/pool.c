/*
 * col/f2/cube/pool.c - hybrid inline-or-LZ4-compressed-BufFile byte pools for scope summary builds and refreshes (col/f2/cube/int.h).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/cube/int.h"
#include "core/tempfile.h"
#include "col/f2/scope/spill_impl.h"

void
sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit)
{
	sift_scpool_init_blk(p, mcxt, limit, SIFT_SCOPE_POOL_BLK, SIFT_SCOPE_SPILL_SLOTS);
}

void
sift_scpool_init_blk(SiftScopePool *p, MemoryContext mcxt, uint64 limit, uint32 blk, uint32 nslots)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);

	memset(p, 0, sizeof(*p));
	p->mcxt = mcxt;
	p->limit = limit;
	sift_scope_spill_init_blk(&p->spill, NULL, mcxt, "scope pool", blk, nslots);
	initStringInfo(&p->bytes);
	MemoryContextSwitchTo(old);
}

/* Fixed-width directories need no block index. The writer and reader share the BufFile buffer. */
void
sift_scpool_init_entries(SiftScopePool *p, MemoryContext parent)
{
	const int	cap = SIFT_SCOPE_POOL_BLK * 3 / 4;

	sift_phase_visit(sift_resource_id(scope_build_merge, scpool_init_entries_visits, count));
	*p = (SiftScopePool) {.mcxt = parent, .limit = cap - 1, .spill.name = "scope slice directory",
		.bytes = {.data = MemoryContextAlloc(parent, cap), .maxlen = cap}};
	p->bytes.data[0] = '\0';
}

static uint64
pool_next_cap(const StringInfoData *buf, uint64 len)
{
	const uint64 need = (uint64) buf->len + len + 1;
	const uint64 cap = (uint64) Max(buf->maxlen, 1024);
	uint64		ratio;
	int			shift;

	if (need <= cap)
		return cap;
	if (need >= (uint64) MaxAllocSize)
		return (uint64) MaxAllocSize;
	ratio = (need - 1) / cap;
	shift = 64 - __builtin_clzll(ratio);
	if (shift >= 30 || cap > ((uint64) MaxAllocSize >> shift))
		return (uint64) MaxAllocSize;
	return cap << shift;
}

static uint64
pool_budget_live(const SiftScopePoolBudget *budget)
{
	const uint64 live = budget->live_cx != NULL
		? (uint64) MemoryContextMemAllocated((MemoryContext) budget->live_cx, true)
		: 0;

	return Max(budget->used, live);
}

static bool
pool_budget_charge(SiftScopePool *p, uint64 want_cap)
{
	uint64		delta;
	uint64		cur;

	if (p->shared == NULL || want_cap <= p->shared_held)
		return true;
	delta = want_cap - p->shared_held;
	cur = pool_budget_live(p->shared);
	if (delta > p->shared->limit || cur > p->shared->limit - delta)
		return false;
	p->shared->used += delta;
	p->shared_held += delta;
	if (cur + delta > p->shared->peak)
		p->shared->peak = cur + delta;
	return true;
}

static void
pool_budget_release(SiftScopePool *p)
{
	if (p->shared != NULL && p->shared_held > 0)
	{
		p->shared->used -= Min(p->shared->used, p->shared_held);
		p->shared_held = 0;
	}
}

void
sift_scpool_attach_budget(SiftScopePool *p, SiftScopePoolBudget *budget)
{
	pool_budget_release(p);
	p->shared = budget;
	if (budget != NULL && p->bytes.data != NULL && p->bytes.maxlen > 0)
	{
		const uint64 init = (uint64) p->bytes.maxlen;

		p->shared_held = init;
		budget->used += init;
		if (budget->used > budget->peak)
			budget->peak = budget->used;
	}
}

/* What a spill of a pool of limit bytes holds in memory beside its file's buffer of BLCKSZ: its write buffer and the blocks it reads back */
static uint64
spill_room(uint64 limit)
{
	return limit - Min(limit, (uint64) BLCKSZ);
}

uint32
sift_scpool_read_slots(uint64 limit, uint32 blk)
{
	const uint64 blks = spill_room(limit) / blk;

	return (uint32) Min((uint64) SIFT_SCOPE_SPILL_SLOTS, blks - Min(blks, 1));
}

/* The blocks of a spill within the limit of its pool, of BLCKSZ at least, one at least to read */
static void
pool_fit_spill(SiftScopePool *p)
{
	SiftScopeSpill *s = &p->spill;
	uint64		room = spill_room(p->limit);

	if (s->blk >= SIFT_SCOPE_SPILL_BLK && p->shared != NULL && p->shared->limit / 24 > room)
		room = Min(p->shared->limit / 24, (uint64) 48 * 1024);
	if (p->shared != NULL && pool_budget_live(p->shared) + Min((uint64) s->blk, Max(room, (uint64) BLCKSZ)) + BLCKSZ > p->shared->limit)
		room = Min(room, (uint64) 32 * 1024);
	s->blk = (uint32) Min((uint64) s->blk, Max(room, (uint64) BLCKSZ));
	s->nslots = Max(1, Min(s->nslots, sift_scpool_read_slots(p->limit, s->blk)));
}

static void
pool_write(SiftScopePool *p, const char *data, uint64 len)
{
	sift_phase_visit(sift_resource_id(scope_build_merge, pool_write_visits, count));
	if (p->spill.blk == 0)
	{
		BufFileWrite(p->spill.file, data, len);
		p->spill.disk_len += len;
	}
	else
		sift_scope_spill_append(&p->spill, data, len);
}

void
sift_scpool_append(SiftScopePool *p, const void *data, uint64 len)
{
	if (len == 0)
		return;
	if (p->spill.file == NULL)
	{
		const bool	over_own = (len > p->limit || p->owned_len > p->limit - len);
		uint64		want_cap = over_own ? 0 : pool_next_cap(&p->bytes, len);
		bool		over_shared = !over_own && !pool_budget_charge(p, want_cap);

		if (over_shared && temp_file_limit == 0 && p->shared != NULL)
		{
			const uint64 need = (uint64) p->bytes.len + len + 1;
			const uint64 cur = pool_budget_live(p->shared);
			const uint64 max_cap = cur < p->shared->limit
				? Min((uint64) MaxAllocSize, p->shared_held + (p->shared->limit - cur))
				: p->shared_held;

			if (need <= max_cap)
			{
				const uint64 step = (uint64) Max(p->bytes.maxlen, BLCKSZ) / 4;
				const uint64 grow = Max(need, (uint64) p->bytes.maxlen + Max(step, (uint64) BLCKSZ));

				want_cap = Min(max_cap, grow);
				if (pool_budget_charge(p, want_cap))
				{
					MemoryContext old = MemoryContextSwitchTo(p->mcxt);

					p->bytes.data = (char *) repalloc(p->bytes.data, (Size) want_cap);
					p->bytes.maxlen = (int) want_cap;
					MemoryContextSwitchTo(old);
					over_shared = false;
				}
			}
		}

		if (over_own || over_shared)
		{
			MemoryContext old;

			if (temp_file_limit == 0)
			{
				const uint64 need = over_shared
					? pool_budget_live(p->shared) + (want_cap > p->shared_held ? want_cap - p->shared_held : 0)
					: p->owned_len + len;
				const uint64 lim = over_shared ? p->shared->limit : p->limit;

				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("scope build pool \"%s\" needs %llu bytes, more than its %llu-byte memory budget with temp_file_limit = 0",
									   p->spill.name ? p->spill.name : "scope pool",
									   (unsigned long long) need, (unsigned long long) lim),
								errhint("Raise maintenance_work_mem or temp_file_limit.")));
			}
			old = MemoryContextSwitchTo(p->mcxt);
			p->spill.file = BufFileCreateTemp(false);
#ifdef SIFT_TESTING
			if (p->spill.blk == 0)
				elog(DEBUG1, "scope directory transition pid=%d bytes=%zu", MyProcPid,
					 sizeof(*p) + GetMemoryChunkSpace(p->bytes.data) + GetMemoryChunkSpace(p->spill.file));
#endif
			if (p->spill.blk != 0)
			{
				pool_fit_spill(p);
				if (!over_shared &&
					(p->shared == NULL ||
					 pool_budget_live(p->shared) + p->spill.blk + BLCKSZ <= p->shared->limit))
				{
					p->spill.prefix = p->bytes.data;
					p->spill.prefix_cap = Min(p->limit, (uint64) p->bytes.maxlen);
					p->spill.owns_prefix = true;
				}
			}
			if (p->bytes.len > 0)
				pool_write(p, p->bytes.data, p->bytes.len);
			if (!p->spill.owns_prefix)
			{
				pfree(p->bytes.data);
				pool_budget_release(p);
			}
			p->bytes = (StringInfoData) {0};
			MemoryContextSwitchTo(old);
		}
	}
	if (p->spill.file != NULL)
		pool_write(p, data, len);
	else
	{
		appendBinaryStringInfo(&p->bytes, data, (int) len);
		if (p->shared != NULL && (uint64) p->bytes.maxlen < p->shared_held)
		{
			const uint64 refund = p->shared_held - (uint64) p->bytes.maxlen;

			p->shared->used -= Min(p->shared->used, refund);
			p->shared_held -= refund;
		}
	}
	p->len += len;
	p->owned_len += len;
}

bool
sift_scpool_copy_blocks(SiftScopePool *p, SiftScopeSpill *src, uint64 off, uint64 len)
{
	SiftScopeSpill *dst = &p->spill;
	const uint32 blk = src->blk;
	char	   *buf;
	MemoryContext old;

	sift_phase_visit(sift_resource_id(scope_build_merge, scpool_copy_blocks_visits, count));
	if (src->file == NULL || len < blk || off % blk != 0 || p->owned_len % blk != 0 ||
		(dst->file == NULL && p->owned_len + len <= p->limit))
		return false;
	if (dst->file == NULL)
	{
		dst->blk = blk;
		dst->nslots = Max(1, Min(SIFT_SCOPE_SPILL_SLOTS, SIFT_SCOPE_SPILL_SLOTS * SIFT_SCOPE_POOL_BLK / blk));
		pool_fit_spill(p);
	}
	if (dst->blk != blk)
		return false;
	old = MemoryContextSwitchTo(p->mcxt);
	buf = palloc(blk);
	while (len > 0)
	{
		const uint32 take = Min(len, blk);

		CHECK_FOR_INTERRUPTS();
		if (dst->file != NULL && take == blk)
		{
			const uint32 b = off / blk;
			const uint32 i = sift_scope_spill_window(src, b);
			const uint32 span = spill_encoded_size(src, i, b, blk);

			Assert(dst->wlen == 0);
			sift_scope_spill_seek(src, src->blk_off[i]);
			spill_read_encoded(src, src->blk_off[i], buf, span);
			spill_write(dst, buf, span);
			sift_scope_spill_index(dst, span, src->blk_lz4[i]);
			dst->raw_len += blk;
			p->owned_len += blk;
			p->len += blk;
		}
		else
		{
			sift_scope_spill_read(src, off, take, buf);
			sift_scpool_append(p, buf, take);
		}
		off += take;
		len -= take;
	}
	pfree(buf);
	MemoryContextSwitchTo(old);
	return true;
}

void
sift_scpool_write_cb(void *arg, const void *bytes, uint64 len)
{
	sift_scpool_append(arg, bytes, len);
}

static uint32
next_pool_ref(const SiftScopePool *p, uint64 off)
{
	uint32		lo = 0, hi = p->nrefs;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		const SiftScopePoolRef *r = &p->refs[mid];

		if (r->off + r->len <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static void
append_ref(SiftScopePool *p, SiftScopeSection source, uint64 len)
{
	SiftScopePoolRef *prev = p->nrefs > 0 ? &p->refs[p->nrefs - 1] : NULL;

	if (prev != NULL && prev->off + prev->len == p->len && prev->source.off + prev->len == source.off)
		prev->len += len;
	else
	{
		if (p->nrefs == p->cap_refs)
		{
			uint32		cap = Max(16U, p->cap_refs * 2);

			if (cap > MaxAllocSize / sizeof(*p->refs))
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("scope pool reference index exceeds memory limit"),
								errhint("Use fewer scope keys or partitions per summary build.")));
			p->refs = p->refs == NULL ? MemoryContextAlloc(p->mcxt, cap * sizeof(*p->refs)) :
				repalloc(p->refs, cap * sizeof(*p->refs));
			p->cap_refs = cap;
		}
		p->refs[p->nrefs++] = (SiftScopePoolRef) {.off = p->len,.len = len,.owned_off = p->owned_len,.source = source};
	}
	p->len += len;
}

bool
sift_scpool_borrow(void *arg, const SiftScopeSection *s, uint64 off, uint64 len)
{
	SiftScopePool *p = arg;
	const SiftScopePool *from;

	if (p->borrow_source == NULL || s->p != NULL || len == 0)
		return false;
	if (s->arg == p->borrow_source)
	{
		SiftScopeSection source = *s;

		sift_scope_bytes_check(s, off, len);
		source.off += off;
		append_ref(p, source, len);
		return true;
	}
	if (s->read != sift_scpool_read)
		return false;
	from = s->arg;
	if (from->borrow_source != p->borrow_source || from->nrefs == 0)
		return false;
	sift_scope_bytes_check(s, off, len);
	off += s->off;
	for (uint32 i = next_pool_ref(from, off); len > 0;)
	{
		const SiftScopePoolRef *r = i < from->nrefs ? &from->refs[i] : NULL;
		uint64		take;

		if (r == NULL || off < r->off)
		{
			SiftScopeSection owned = {.len = from->len,.read = sift_scpool_read,.arg = s->arg};

			take = r != NULL ? Min(len, r->off - off) : len;
			sift_scpool_append_section(p, &owned, off, take);
		}
		else
		{
			SiftScopeSection source = r->source;

			take = Min(len, r->off + r->len - off);
			source.off += off - r->off;
			append_ref(p, source, take);
			i++;
		}
		off += take;
		len -= take;
	}
	return true;
}

bool
sift_scpool_find_source(const SiftScopeSection *s, uint64 off, uint64 len, const void *source, uint64 *source_off)
{
	const SiftScopePool *p;
	const SiftScopePoolRef *r;
	uint32		i;

	if (s->read != sift_scpool_read || len == 0)
		return false;
	p = s->arg;
	if (p->borrow_source != source)
		return false;
	off += s->off;
	i = next_pool_ref(p, off);
	if (i == p->nrefs)
		return false;
	r = &p->refs[i];
	if (off < r->off || len > r->off + r->len - off)
		return false;
	*source_off = r->source.off + (off - r->off);
	return true;
}

bool
sift_scpool_same_source(const SiftScopeSection *s, uint64 off, uint64 len, const void *source, uint64 source_off)
{
	uint64		found;

	return sift_scpool_find_source(s, off, len, source, &found) && found == source_off;
}

void
sift_scpool_append_section(SiftScopePool *p, const SiftScopeSection *s, uint64 off, uint64 len)
{
	char		buf[8192];

	if (len == 0)
		return;
	if (s->p != NULL)
	{
		SIFT_INVARIANT(sift_scope_bytes_fit(s, off, len), "scope pool: byte range outside section");
		sift_scpool_append(p, s->p + off, len);
		return;
	}
	for (uint64 at = 0; at < len;)
	{
		uint64		take = Min(sizeof(buf), len - at);

		sift_scope_bytes_read(s, off + at, take, buf);
		sift_scpool_append(p, buf, take);
		at += take;
	}
}

static void
pool_read_owned(SiftScopePool *p, uint64 off, uint64 len, void *dst)
{
	sift_phase_visit(sift_resource_id(scope_build_merge, pool_read_owned_visits, count));
	if (p->spill.file == NULL)
		memcpy(dst, p->bytes.data + off, len);
	else if (p->spill.blk == 0)
	{
		if (off != p->spill.disk_len)
			sift_scope_spill_seek(&p->spill, off);
		BufFileReadExact(p->spill.file, dst, len);
		p->spill.disk_len = off + len;
	}
	else
		sift_scope_spill_read(&p->spill, off, len, dst);
}

void
sift_scpool_read(void *arg, uint64 off, uint64 len, void *dst)
{
	SiftScopePool *p = arg;
	char	   *out = dst;

	for (uint32 i = next_pool_ref(p, off); len > 0;)
	{
		const SiftScopePoolRef *r = i < p->nrefs ? &p->refs[i] : NULL;
		uint64		take;

		if (r == NULL)
		{
			take = len;
			pool_read_owned(p, p->owned_len - (p->len - off), take, out);
		}
		else if (off < r->off)
		{
			take = Min(len, r->off - off);
			pool_read_owned(p, r->owned_off - (r->off - off), take, out);
		}
		else
		{
			take = Min(len, r->off + r->len - off);
			r->source.read(r->source.arg, r->source.off + (off - r->off), take, out);
			i++;
		}
		off += take;
		out += take;
		len -= take;
	}
}

SiftScopeSection
sift_scpool_section(const SiftScopePool *p)
{
	if (p->spill.file != NULL || p->nrefs > 0)
		return (SiftScopeSection) {.len = p->len, .read = sift_scpool_read, .arg = (void *) p};
	return (SiftScopeSection) {.p = p->bytes.data, .len = p->len};
}

void
sift_scpool_seal(SiftScopePool *p)
{
	SiftScopeSpill *s = &p->spill;

	if (s->file == NULL)
		return;
	sift_scope_spill_seal(s);
	/* wbuf is freed by sift_scope_spill_seal; allow a sealed pool to cache up to two blocks of compressed bytes. */
	if (s->prefix == NULL && s->disk_len > 0 &&
		s->disk_len <= (uint64) s->blk * Max(s->nslots, 2) &&
		pool_budget_charge(p, p->shared_held + s->disk_len))
	{
		s->prefix = MemoryContextAlloc(s->mcxt, (Size) s->disk_len);
		sift_scope_spill_seek(s, 0);
		BufFileReadExact(s->file, s->prefix, (Size) s->disk_len);
		s->prefix_cap = s->disk_len;
		s->owns_prefix = true;
	}
}

static void
pool_free(SiftScopePool *p)
{
	pool_budget_release(p);
	if (p->bytes.data != NULL)
	{
		pfree(p->bytes.data);
		p->bytes = (StringInfoData) {0};
	}
	sift_scope_spill_free(&p->spill);
	if (p->refs != NULL)
		pfree(p->refs);
	p->refs = NULL;
	p->nrefs = p->cap_refs = 0;
	p->len = p->owned_len = 0;
}

void
sift_scpool_close(SiftScopePool *p)
{
	sift_buffile_close(&p->spill.file);
	pool_free(p);
}

void
sift_scpool_close_unwind(SiftScopePool *p)
{
	sift_buffile_close_unwind(&p->spill.file);
	pool_free(p);
}

bool
sift_scope_sections_equal(const SiftScopeSection *a, const SiftScopeSection *b)
{
	char	   *oa,
			   *ob;
	bool		eq;

	if (a->len != b->len || a->len == 0)
		return a->len == b->len;
	eq = memcmp(sift_scope_bytes_view(a, 0, a->len, &oa), sift_scope_bytes_view(b, 0, b->len, &ob), a->len) == 0;
	if (oa != NULL)
		pfree(oa);
	if (ob != NULL)
		pfree(ob);
	return eq;
}

void
sift_scsort_init(SiftScopeSort *s, MemoryContext cx, SiftScopePoolBudget *budget, uint32 size,
				 int (*cmp) (const void *, const void *), bool unique)
{
	*s = (SiftScopeSort) {.cx = cx, .budget = budget, .size = size, .cmp = cmp, .unique = unique, .cap = BLCKSZ / size,
		.max_cap = Max(BLCKSZ, Min(budget->limit / 16, 16 * BLCKSZ)) / size};
}

static void
sort_pool(SiftScopeSort *s, SiftScopePool *p)
{
	sift_scpool_init_blk(p, s->cx, s->budget->limit, BLCKSZ, 2);
	sift_scpool_attach_budget(p, s->budget);
}

static void
sort_batch(SiftScopeSort *s)
{
	uint32		n = 0;

	sift_phase_visit(sift_resource_id(scope_build_windows, sort_batch_visits, count));
	qsort(s->items, s->n, s->size, s->cmp);
	if (!s->unique)
		return;
	for (uint32 i = 0; i < s->n; i++)
	{
		char	   *item = s->items + i * s->size;

		if (n > 0 && s->cmp(s->items + (n - 1) * s->size, item) == 0)
			continue;
		if (n != i)
			memcpy(s->items + n * s->size, item, s->size);
		n++;
	}
	s->n = n;
}

static void
sort_flush(SiftScopeSort *s)
{
	SiftScopePool *p = &s->pool[0];
	uint64		len = (uint64) s->n * s->size;

	if (s->runs++ == 0)
		sort_pool(s, p);
	sift_scpool_append(p, &len, sizeof(len));
	sift_scpool_append(p, s->items, len);
	s->n = 0;
}

/* A batch doubles up to its most while the budget of the sort admits it, else it is written as a run */
static bool
sort_grow(SiftScopeSort *s)
{
	const uint64 delta = (uint64) s->cap * s->size;

	sift_phase_visit(sift_resource_id(scope_build_windows, sort_grow_visits, count));
	if (s->cap * 2 > s->max_cap || pool_budget_live(s->budget) + delta > s->budget->limit)
		return false;
	s->items = repalloc(s->items, (Size) s->cap * 2 * s->size);
	s->cap *= 2;
	return true;
}

void
sift_scsort_put(SiftScopeSort *s, const void *record)
{
	sift_phase_visit(sift_resource_id(scope_build_windows, scsort_put_visits, count));
	if (s->items == NULL)
		s->items = MemoryContextAlloc(s->cx, (Size) s->size * s->cap);
	if (s->n == s->cap)
	{
		sort_batch(s);
		if (s->n >= s->cap / 2 && !sort_grow(s))
			sort_flush(s);
	}
	memcpy(s->items + s->n++ * s->size, record, s->size);
}

static void
sort_merge(SiftScopeSort *s)
{
	SiftScopePool *src = &s->pool[s->active];
	SiftScopePool *dst = &s->pool[1 - s->active];
	uint64		pos = 0;

	sift_phase_visit(sift_resource_id(scope_build_windows, sort_merge_visits, count));
	sift_scpool_seal(src);
	sort_pool(s, dst);
	while (pos < src->len)
	{
		uint64		at[2], end[2], total = 0;
		char	   *head[2] = {s->items, s->items + s->size};

		for (int i = 0; i < 2; i++)
		{
			uint64		len = 0;

			if (pos < src->len)
			{
				sift_scpool_read(src, pos, sizeof(len), &len);
				pos += sizeof(len);
				sift_scpool_read(src, pos, s->size, head[i]);
			}
			at[i] = pos;
			pos += len;
			end[i] = pos;
			total += len;
		}
		sift_scpool_append(dst, &total, sizeof(total));
		while (at[0] < end[0] || at[1] < end[1])
		{
			int			i = at[0] == end[0] || (at[1] < end[1] && s->cmp(head[0], head[1]) > 0);

			CHECK_FOR_INTERRUPTS();
			sift_scpool_append(dst, head[i], s->size);
			at[i] += s->size;
			if (at[i] < end[i])
				sift_scpool_read(src, at[i], s->size, head[i]);
		}
	}
	sift_scpool_close(src);
	s->active = 1 - s->active;
	s->runs = (s->runs + 1) / 2;
}

SiftScopeSection
sift_scsort_finish(SiftScopeSort *s)
{
	SiftScopePool *p;
	SiftScopeSection sec;

	sift_phase_visit(sift_resource_id(scope_build_windows, scsort_finish_visits, count));
	if (s->n > 0)
		sort_batch(s);
	if (s->runs == 0)
		return (SiftScopeSection) {.p = s->items, .len = (uint64) s->n * s->size};
	sort_flush(s);
	while (s->runs > 1)
		sort_merge(s);
	p = &s->pool[s->active];
	sift_scpool_seal(p);
	sec = sift_scpool_section(p);
	if (sec.p != NULL)
		sec.p += sizeof(uint64);
	sec.off += sizeof(uint64);
	sec.len -= sizeof(uint64);
	return sec;
}

void
sift_scsort_close(SiftScopeSort *s)
{
	if (s->items != NULL)
		pfree(s->items);
	if (s->runs > 0)
		sift_scpool_close(&s->pool[s->active]);
}
