/*
 * col/f2/scope/lz4file.c - unconditional 64 KiB block LZ4 compression over
 * PostgreSQL BufFiles (including SharedFileSet files without SEEK_END).
 */
/* check-memory: allow-allocs block offset directory grows by 9 bytes per 64 KiB block */
#include "postgres.h"

#include "col/compress.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/lz4file.h"

#define SIFT_LZ4F_MAGIC UINT32_C(0x534C5A34)	/* "SLZ4" */

typedef struct SiftLz4Footer
{
	uint32		magic;
	uint32		nblks;
	uint64		raw_len;
	uint64		dir_off;
} SiftLz4Footer;

static void
lz4w_flush_block(SiftLz4Writer *w)
{
	char	   *packed = NULL;
	const char *src = w->wbuf;
	uint32		wbytes = w->wlen;
	uint8		lz4 = 0;

	if (w->wlen == 0)
		return;
	if (w->nblks + 1 >= w->cap_blks)
	{
		uint32		ncap = w->cap_blks == 0 ? 64 : w->cap_blks * 2;

		if ((Size) ncap > MaxAllocSize / sizeof(uint64))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("lz4 temp file block index exceeds memory limit"),
							errhint("Use fewer scope keys or partitions per summary build.")));
		w->cap_blks = ncap;
		w->blk_off = w->blk_off == NULL ? palloc(sizeof(uint64) * (Size) w->cap_blks)
			: repalloc(w->blk_off, sizeof(uint64) * (Size) w->cap_blks);
		w->blk_lz4 = w->blk_lz4 == NULL ? palloc((Size) w->cap_blks)
			: repalloc(w->blk_lz4, (Size) w->cap_blks);
	}
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, w->wlen);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 3, w->wbuf, w->wlen, packed, cap);
		if (clen > 0 && clen < (Size) w->wlen)
		{
			src = packed;
			wbytes = (uint32) clen;
			lz4 = 1;
		}
	}
	BufFileWrite(w->file, src, wbytes);
	if (packed != NULL)
		pfree(packed);
	w->blk_off[w->nblks] = w->disk_len;
	w->blk_lz4[w->nblks] = lz4;
	w->disk_len += wbytes;
	w->nblks++;
	w->blk_off[w->nblks] = w->disk_len;
	w->wlen = 0;
}

void
sift_lz4w_init(SiftLz4Writer *w, BufFile *f)
{
	memset(w, 0, sizeof(*w));
	w->file = f;
	w->wbuf = palloc(SIFT_LZ4F_BLK);
}

void
sift_lz4w_write(void *arg, const void *bytes, uint64 len)
{
	SiftLz4Writer *w = arg;
	const char *src = (const char *) bytes;

	w->raw_len += len;
	while (len > 0)
	{
		uint32		take = (uint32) Min((uint64) (SIFT_LZ4F_BLK - w->wlen), len);

		memcpy(w->wbuf + w->wlen, src, take);
		w->wlen += take;
		src += take;
		len -= take;
		if (w->wlen == SIFT_LZ4F_BLK)
			lz4w_flush_block(w);
	}
}

uint64
sift_lz4w_finish(SiftLz4Writer *w)
{
	SiftLz4Footer ft;
	uint64		dir_off;
	uint64		total;

	lz4w_flush_block(w);
	dir_off = w->disk_len;
	if (w->nblks > 0)
	{
		Size		off_bytes = sizeof(uint64) * ((Size) w->nblks + 1);

		BufFileWrite(w->file, w->blk_off, off_bytes);
		BufFileWrite(w->file, w->blk_lz4, w->nblks);
		w->disk_len += off_bytes + w->nblks;
	}
	ft = (SiftLz4Footer) {
		.magic = SIFT_LZ4F_MAGIC,
		.nblks = w->nblks,
		.raw_len = w->raw_len,
		.dir_off = dir_off
	};
	BufFileWrite(w->file, &ft, sizeof(ft));
	total = w->disk_len + sizeof(ft);
	if (w->wbuf != NULL)
		pfree(w->wbuf);
	if (w->blk_off != NULL)
		pfree(w->blk_off);
	if (w->blk_lz4 != NULL)
		pfree(w->blk_lz4);
	memset(w, 0, sizeof(*w));
	return total;
}

/* The bytes of the directory of nblks blocks: the offsets of their starts and of the end, and a flag each */
static uint64
lz4_dir_bytes(uint32 nblks)
{
	return nblks == 0 ? 0 : sizeof(uint64) * ((uint64) nblks + 1) + nblks;
}

void
sift_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len)
{
	SiftLz4Footer ft;

	memset(r, 0, sizeof(*r));
	r->file = f;
	for (uint32 i = 0; i < SIFT_LZ4F_CACHE_SLOTS; i++)
		r->rblk[i] = UINT32_MAX;
	SIFT_INVARIANT(disk_len >= sizeof(ft), "lz4file: truncated file (%llu bytes)", (unsigned long long) disk_len);
	sift_f2_scope_file_seek(f, disk_len - sizeof(ft));
	BufFileReadExact(f, &ft, sizeof(ft));
	SIFT_INVARIANT(ft.magic == SIFT_LZ4F_MAGIC, "lz4file: bad footer magic");
	SIFT_INVARIANT(ft.dir_off <= disk_len - sizeof(ft) && disk_len - sizeof(ft) - ft.dir_off == lz4_dir_bytes(ft.nblks) &&
				   lz4_dir_bytes(ft.nblks) <= MaxAllocSize, "lz4file: a directory of %u blocks at %llu does not end a file of %llu bytes", ft.nblks,
				   (unsigned long long) ft.dir_off, (unsigned long long) disk_len);
	SIFT_INVARIANT(ft.nblks == 0 ? ft.raw_len == 0 :
				   ft.raw_len > (uint64) (ft.nblks - 1) * SIFT_LZ4F_BLK && ft.raw_len <= (uint64) ft.nblks * SIFT_LZ4F_BLK,
				   "lz4file: raw bytes %llu do not fill a directory of %u blocks", (unsigned long long) ft.raw_len, ft.nblks);
	r->nblks = ft.nblks;
	r->raw_len = ft.raw_len;
	if (r->nblks > 0)
	{
		Size		off_bytes = sizeof(uint64) * ((Size) r->nblks + 1);

		r->nslots = Min(r->nblks, (uint32) SIFT_LZ4F_CACHE_SLOTS);
		r->blk_off = palloc(off_bytes);
		r->blk_lz4 = palloc(r->nblks);
		r->rbuf = palloc((Size) r->nslots * SIFT_LZ4F_BLK);
		sift_f2_scope_file_seek(f, ft.dir_off);
		BufFileReadExact(f, r->blk_off, off_bytes);
		BufFileReadExact(f, r->blk_lz4, r->nblks);
	}
}

static uint32
lz4r_fetch_block(SiftLz4Reader *r, uint32 blk, uint32 blk_raw)
{
	uint32		victim = 0;
	uint64		foff,
				span;
	uint32		clen;
	char	   *slot_buf;

	for (uint32 i = 0; i < r->nslots; i++)
	{
		if (r->rblk[i] == blk)
		{
			r->rlru[i] = ++r->lru_clock;
			return i;
		}
		if (r->rblk[i] == UINT32_MAX || (r->rblk[victim] != UINT32_MAX && r->rlru[i] < r->rlru[victim]))
			victim = i;
	}
	foff = r->blk_off[blk];
	span = r->blk_off[blk + 1] - foff;
	SIFT_INVARIANT(r->blk_lz4[blk] ? span > 0 && span < blk_raw : span == blk_raw,
				   "lz4file: block %u spans %llu bytes for %u", blk, (unsigned long long) span, blk_raw);
	clen = (uint32) span;
	slot_buf = r->rbuf + (Size) victim * SIFT_LZ4F_BLK;
	sift_f2_scope_file_seek(r->file, foff);
	if (r->blk_lz4[blk])
	{
		char	   *cbuf = palloc(clen);

		BufFileReadExact(r->file, cbuf, clen);
		SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, cbuf, clen, slot_buf, blk_raw),
					   "lz4file: damaged LZ4 block");
		pfree(cbuf);
	}
	else
		BufFileReadExact(r->file, slot_buf, blk_raw);
	r->rblk[victim] = blk;
	r->rlru[victim] = ++r->lru_clock;
	r->blks_decompressed++;
	r->bytes_decompressed += blk_raw;
	return victim;
}

void
sift_lz4r_read(void *arg, uint64 off, uint64 len, void *dst)
{
	SiftLz4Reader *r = arg;
	char	   *out = (char *) dst;

	while (len > 0)
	{
		uint32		blk = (uint32) (off / SIFT_LZ4F_BLK);
		uint32		boff = (uint32) (off % SIFT_LZ4F_BLK);
		uint32		blk_raw = (uint32) Min((uint64) SIFT_LZ4F_BLK, r->raw_len - (uint64) blk * SIFT_LZ4F_BLK);
		uint32		take = (uint32) Min((uint64) (blk_raw - boff), len);
		uint32		slot = lz4r_fetch_block(r, blk, blk_raw);

		memcpy(out, r->rbuf + (Size) slot * SIFT_LZ4F_BLK + boff, take);
		off += take;
		out += take;
		len -= take;
	}
}

void
sift_lz4r_close(SiftLz4Reader *r)
{
	if (r->blk_off != NULL)
		pfree(r->blk_off);
	if (r->blk_lz4 != NULL)
		pfree(r->blk_lz4);
	if (r->rbuf != NULL)
		pfree(r->rbuf);
	memset(r, 0, sizeof(*r));
	for (uint32 i = 0; i < SIFT_LZ4F_CACHE_SLOTS; i++)
		r->rblk[i] = UINT32_MAX;
}
