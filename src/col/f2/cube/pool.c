/*
 * col/f2/cube/pool.c - hybrid inline-or-BufFile byte pools for scope summary builds and refreshes (col/f2/cube/int.h).
 */
#include "core/host.h"

#include "col/f2/cube/int.h"

void
sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);

	memset(p, 0, sizeof(*p));
	p->mcxt = mcxt;
	p->limit = limit;
	initStringInfo(&p->bytes);
	MemoryContextSwitchTo(old);
}

void
sift_scpool_append(SiftScopePool *p, const void *data, uint64 len)
{
	if (len == 0)
		return;
	if (p->file == NULL && (len > p->limit || p->len > p->limit - len))
	{
		MemoryContext old = MemoryContextSwitchTo(p->mcxt);

		p->file = BufFileCreateTemp(false);
		if (p->bytes.len > 0)
			BufFileWrite(p->file, p->bytes.data, p->bytes.len);
		pfree(p->bytes.data);
		p->bytes = (StringInfoData) {0};
		MemoryContextSwitchTo(old);
	}
	if (p->file != NULL)
		BufFileWrite(p->file, data, len);
	else
		appendBinaryStringInfo(&p->bytes, data, (int) len);
	p->len += len;
}

void
sift_scpool_write_cb(void *arg, const void *bytes, uint64 len)
{
	sift_scpool_append(arg, bytes, len);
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

void
sift_scpool_read(void *arg, uint64 off, uint64 len, void *dst)
{
	SiftScopePool *p = arg;

	if (len == 0)
		return;
	if (p->file == NULL)
	{
		memcpy(dst, p->bytes.data + off, len);
		return;
	}
	if (BufFileSeekBlock(p->file, (int64) (off / BLCKSZ)) != 0 ||
		(off % BLCKSZ != 0 && BufFileSeek(p->file, 0, (off_t) (off % BLCKSZ), SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope pool file: %m")));
	BufFileReadExact(p->file, dst, len);
}

SiftScopeSection
sift_scpool_section(const SiftScopePool *p)
{
	if (p->file != NULL)
		return (SiftScopeSection) {.len = p->len, .read = sift_scpool_read, .arg = (void *) p};
	return (SiftScopeSection) {.p = p->bytes.data, .len = p->len};
}

void
sift_scpool_close(SiftScopePool *p)
{
	if (p->file != NULL)
	{
		BufFileClose(p->file);
		p->file = NULL;
	}
	if (p->bytes.data != NULL)
	{
		pfree(p->bytes.data);
		p->bytes = (StringInfoData) {0};
	}
	p->len = 0;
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
