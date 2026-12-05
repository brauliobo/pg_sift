/*
 * col/f2/cube/pool.c - hybrid inline-or-LZ4-compressed-BufFile byte pools for scope summary builds and refreshes (col/f2/cube/int.h).
 */
/* check-memory: allow-allocs block offset table grows by 9 bytes per 64 KiB spilled block */
#include "core/host.h"

#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "core/tempfile.h"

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
		{
			pool_flush_block(p);
			CHECK_FOR_INTERRUPTS();
		}
	}
}

static void
pool_cache_reset(SiftScopePool *p)
{
	for (uint32 i = 0; i < SIFT_SCPOOL_CACHE_SLOTS; i++)
	{
		p->rblk[i] = UINT32_MAX;
		p->rlru[i] = 0;
	}
	p->lru_clock = 0;
}

void
sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);

	memset(p, 0, sizeof(*p));
	p->mcxt = mcxt;
	p->limit = limit;
	pool_cache_reset(p);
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
		pool_cache_reset(p);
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

static uint32
pool_fetch_block(SiftScopePool *p, uint32 blk)
{
	uint32		victim = 0;
	uint64		foff,
				span;
	uint32		clen;

	for (uint32 i = 0; i < SIFT_SCPOOL_CACHE_SLOTS; i++)
	{
		if (p->rblk[i] == blk)
		{
			p->rlru[i] = ++p->lru_clock;
			return i;
		}
		if (p->rblk[i] == UINT32_MAX || (p->rblk[victim] != UINT32_MAX && p->rlru[i] < p->rlru[victim]))
			victim = i;
	}
	if (p->rbuf[victim] == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(p->mcxt);

		p->rbuf[victim] = palloc(SIFT_SCPOOL_BLK);
		MemoryContextSwitchTo(old);
	}
	foff = p->blk_off[blk];
	span = p->blk_off[blk + 1] - foff;
	SIFT_INVARIANT((p->blk_flags[blk] & 1) ? span > 0 && span < SIFT_SCPOOL_BLK : span == SIFT_SCPOOL_BLK,
				   "scope pool: block %u spans %llu bytes", blk, (unsigned long long) span);
	clen = (uint32) span;
	pool_seek(p->file, foff);
	p->need_seek = true;
	if (p->blk_flags[blk] & 1)
	{
		char	   *cbuf = palloc(clen);

		BufFileReadExact(p->file, cbuf, clen);
		SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, cbuf, clen, p->rbuf[victim], SIFT_SCPOOL_BLK),
					   "scope pool: damaged LZ4 block");
		pfree(cbuf);
	}
	else
		BufFileReadExact(p->file, p->rbuf[victim], SIFT_SCPOOL_BLK);
	p->rblk[victim] = blk;
	p->rlru[victim] = ++p->lru_clock;
	p->blks_decompressed++;
	p->bytes_decompressed += SIFT_SCPOOL_BLK;
	return victim;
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
			uint32		slot = pool_fetch_block(p, blk);

			memcpy(out, p->rbuf[slot] + boff, take);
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

static void
pool_free(SiftScopePool *p)
{
	if (p->bytes.data != NULL)
	{
		pfree(p->bytes.data);
		p->bytes = (StringInfoData) {0};
	}
	if (p->blk_off != NULL)
	{
		pfree(p->blk_off);
		p->blk_off = NULL;
	}
	if (p->blk_flags != NULL)
	{
		pfree(p->blk_flags);
		p->blk_flags = NULL;
	}
	if (p->wbuf != NULL)
	{
		pfree(p->wbuf);
		p->wbuf = NULL;
	}
	for (uint32 i = 0; i < SIFT_SCPOOL_CACHE_SLOTS; i++)
	{
		if (p->rbuf[i] != NULL)
		{
			pfree(p->rbuf[i]);
			p->rbuf[i] = NULL;
		}
	}
	p->blk_off = NULL;
	p->blk_flags = NULL;
	p->wbuf = NULL;
	p->nblks = p->cap_blks = p->wlen = 0;
	pool_cache_reset(p);
	p->len = p->disk_len = 0;
	p->blks_decompressed = p->bytes_decompressed = 0;
	p->need_seek = false;
}

void
sift_scpool_close(SiftScopePool *p)
{
	sift_buffile_close(&p->file);
	pool_free(p);
}

void
sift_scpool_close_unwind(SiftScopePool *p)
{
	sift_buffile_close_unwind(&p->file);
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
