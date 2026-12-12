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
	if (p->spill.file == NULL && (len > p->limit || p->owned_len > p->limit - len))
	{
		MemoryContext old = MemoryContextSwitchTo(p->mcxt);

		p->spill.file = BufFileCreateTemp(false);
#ifdef SIFT_TESTING
		if (p->spill.blk == 0)
			elog(DEBUG1, "scope directory transition pid=%d bytes=%zu", MyProcPid,
				 sizeof(*p) + GetMemoryChunkSpace(p->bytes.data) + GetMemoryChunkSpace(p->spill.file));
#endif
		if (p->spill.blk != 0)
		{
			p->spill.prefix = p->bytes.data;
			p->spill.prefix_cap = Min(p->limit, (uint64) p->bytes.maxlen);
			p->spill.owns_prefix = true;
		}
		if (p->bytes.len > 0)
			pool_write(p, p->bytes.data, p->bytes.len);
		if (p->spill.blk == 0)
			pfree(p->bytes.data);
		p->bytes = (StringInfoData) {0};
		MemoryContextSwitchTo(old);
	}
	if (p->spill.file != NULL)
		pool_write(p, data, len);
	else
		appendBinaryStringInfo(&p->bytes, data, (int) len);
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
sift_scpool_same_source(const SiftScopeSection *s, uint64 off, uint64 len, const void *source, uint64 source_off)
{
	const SiftScopePool *p;
	const SiftScopePoolRef *r;
	uint32		i;

	if (s->read != sift_scpool_read)
		return false;
	p = s->arg;
	if (p->borrow_source != source)
		return false;
	off += s->off;
	i = next_pool_ref(p, off);
	if (i == p->nrefs)
		return false;
	r = &p->refs[i];
	return off >= r->off && len <= r->off + r->len - off && r->source.off + (off - r->off) == source_off;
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
	if (p->spill.file != NULL)
		sift_scope_spill_seal(&p->spill);
}

static void
pool_free(SiftScopePool *p)
{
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
