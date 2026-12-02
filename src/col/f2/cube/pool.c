/*
 * col/f2/cube/pool.c - hybrid inline-or-LZ4-compressed-BufFile byte pools for scope summary builds and refreshes (col/f2/cube/int.h).
 */
/* check-memory: allow-allocs block offset table grows by 9 bytes per 64 KiB spilled block */
#include "core/host.h"

#include "col/compress.h"
#include "col/f2/cube/int.h"

static void
pool_seek(BufFile *f, uint64 off)
{
	if (BufFileSeekBlock(f, (int64) (off / BLCKSZ)) != 0 ||
		(off % BLCKSZ != 0 && BufFileSeek(f, 0, (off_t) (off % BLCKSZ), SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope pool file: %m")));
}

static void
pool_flush_block(SiftScopePool *p)
{
	MemoryContext old = MemoryContextSwitchTo(p->mcxt);
	char	   *packed = NULL;
	const char *src = p->wbuf;
	uint32		wbytes = SIFT_SCPOOL_BLK;
	uint8		flags = 0;

	if (p->nblks + 1 >= p->cap_blks)
	{
		uint32		ncap = p->cap_blks == 0 ? 64 : p->cap_blks * 2;

		if ((Size) ncap > MaxAllocSize / sizeof(uint64))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope pool block index exceeds memory limit"),
							errhint("Use fewer scope keys or partitions per summary build.")));
		p->cap_blks = ncap;
		p->blk_off = p->blk_off == NULL ? palloc(sizeof(uint64) * (Size) p->cap_blks)
			: repalloc(p->blk_off, sizeof(uint64) * (Size) p->cap_blks);
		p->blk_flags = p->blk_flags == NULL ? palloc((Size) p->cap_blks)
			: repalloc(p->blk_flags, (Size) p->cap_blks);
	}
	if (p->need_seek)
	{
		pool_seek(p->file, p->disk_len);
		p->need_seek = false;
	}
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, SIFT_SCPOOL_BLK);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, p->wbuf, SIFT_SCPOOL_BLK, packed, cap);
		if (clen > 0 && clen < SIFT_SCPOOL_BLK)
		{
			src = packed;
			wbytes = (uint32) clen;
			flags = 1;
		}
	}
	BufFileWrite(p->file, src, wbytes);
	if (packed != NULL)
		pfree(packed);
	p->blk_off[p->nblks] = p->disk_len;
	p->blk_flags[p->nblks] = flags;
	p->disk_len += wbytes;
	p->nblks++;
	p->blk_off[p->nblks] = p->disk_len;
	p->wlen = 0;
	MemoryContextSwitchTo(old);
}

static void
pool_append_file(SiftScopePool *p, const char *src, uint64 len)
{
	while (len > 0)
	{
		uint32		take = (uint32) Min((uint64) (SIFT_SCPOOL_BLK - p->wlen), len);

		memcpy(p->wbuf + p->wlen, src, take);
		p->wlen += take;
		src += take;
		len -= take;
		if (p->wlen == SIFT_SCPOOL_BLK)
			pool_flush_block(p);
	}
}

void
sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);

	memset(p, 0, sizeof(*p));
	p->mcxt = mcxt;
	p->limit = limit;
	p->rblk = UINT32_MAX;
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
		p->wbuf = palloc(SIFT_SCPOOL_BLK);
		p->rbuf = palloc(SIFT_SCPOOL_BLK);
		p->rblk = UINT32_MAX;
		if (p->bytes.len > 0)
			pool_append_file(p, p->bytes.data, (uint64) p->bytes.len);
		pfree(p->bytes.data);
		p->bytes = (StringInfoData) {0};
		MemoryContextSwitchTo(old);
	}
	if (p->file != NULL)
		pool_append_file(p, (const char *) data, len);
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
	char	   *out = (char *) dst;

	if (len == 0)
		return;
	if (p->file == NULL)
	{
		memcpy(dst, p->bytes.data + off, len);
		return;
	}
	while (len > 0)
	{
		uint32		blk = (uint32) (off / SIFT_SCPOOL_BLK);
		uint32		boff = (uint32) (off % SIFT_SCPOOL_BLK);
		uint32		take = (uint32) Min((uint64) (SIFT_SCPOOL_BLK - boff), len);

		if (blk == p->nblks)
			memcpy(out, p->wbuf + boff, take);
		else
		{
			if (p->rblk != blk)
			{
				uint64		foff = p->blk_off[blk];
				uint32		clen = (uint32) (p->blk_off[blk + 1] - foff);

				pool_seek(p->file, foff);
				p->need_seek = true;
				if (p->blk_flags[blk] & 1)
				{
					char	   *cbuf = palloc(clen);

					BufFileReadExact(p->file, cbuf, clen);
					SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, cbuf, clen, p->rbuf, SIFT_SCPOOL_BLK),
								   "scope pool: damaged LZ4 block");
					pfree(cbuf);
				}
				else
					BufFileReadExact(p->file, p->rbuf, SIFT_SCPOOL_BLK);
				p->rblk = blk;
			}
			memcpy(out, p->rbuf + boff, take);
		}
		off += take;
		out += take;
		len -= take;
	}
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
	if (p->blk_off != NULL)
		pfree(p->blk_off);
	if (p->blk_flags != NULL)
		pfree(p->blk_flags);
	if (p->wbuf != NULL)
		pfree(p->wbuf);
	if (p->rbuf != NULL)
		pfree(p->rbuf);
	p->blk_off = NULL;
	p->blk_flags = NULL;
	p->wbuf = p->rbuf = NULL;
	p->nblks = p->cap_blks = p->wlen = 0;
	p->rblk = UINT32_MAX;
	p->len = p->disk_len = 0;
	p->need_seek = false;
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
