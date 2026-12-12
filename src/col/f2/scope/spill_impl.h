#ifndef SIFT_F2_SCOPE_SPILL_IMPL_H
#define SIFT_F2_SCOPE_SPILL_IMPL_H

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/scope/spill.h"

/*
 * A spill of blocks of blk bytes, nslots of them kept decompressed, compressed at lz4_level: a reader of many places at once (a merge of the runs of a
 * build) wants more, smaller blocks, and what it reads back once wants the fast level
 */
static inline void
sift_scope_spill_init_blk(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name, uint32 blk, uint32 nslots, int lz4_level)
{
	*s = (SiftScopeSpill) {.file = file, .mcxt = mcxt, .name = name, .blk = blk, .nslots = Min(nslots, SIFT_SCOPE_SPILL_SLOTS), .lz4_level = lz4_level};
}

static inline void
sift_scope_spill_init(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name)
{
	sift_scope_spill_init_blk(s, file, mcxt, name, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS_DEFAULT, SIFT_SCOPE_SPILL_LZ4_LEVEL);
}

static inline void
sift_scope_spill_seek(SiftScopeSpill *s, uint64 off)
{
	int64		blk = (int64) (off / BLCKSZ);
	off_t		rem = (off_t) (off % BLCKSZ);

	if (BufFileSeekBlock(s->file, blk) != 0 || (rem != 0 && BufFileSeek(s->file, 0, rem, SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in %s file: %m", s->name)));
}

/* check-memory: allow-allocs block offset directory grows by 9 bytes per 64 KiB block */
static inline void
sift_scope_spill_flush(SiftScopeSpill *s)
{
	MemoryContext old;
	char	   *packed = NULL;
	const char *src = s->wbuf;
	uint32		bytes = s->wlen;
	bool		lz4 = false;

	if (bytes == 0)
		return;
	old = MemoryContextSwitchTo(s->mcxt);
	if (s->nblks + 1 >= s->cap_blks)
	{
		uint32 cap = Max(64U, s->cap_blks * 2);

		if ((Size) cap > MaxAllocSize / sizeof(uint64))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("%s block index exceeds memory limit", s->name),
							errhint("Use fewer scope keys or partitions per summary build.")));
		s->cap_blks = cap;
		s->blk_off = s->blk_off == NULL ? palloc(sizeof(uint64) * (Size) cap) : repalloc(s->blk_off, sizeof(uint64) * (Size) cap);
		s->blk_lz4 = s->blk_lz4 == NULL ? palloc(cap) : repalloc(s->blk_lz4, cap);
	}
	if (s->need_seek)
	{
		sift_scope_spill_seek(s, s->disk_len);
		s->need_seek = false;
	}
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		const Size cap = sift_colz_bound(SIFT_CC_ALG_LZ4, s->wlen);

		packed = palloc(cap);
		const Size clen = sift_colz_compress(SIFT_CC_ALG_LZ4, s->lz4_level, src, s->wlen, packed, cap);

		if (clen > 0 && clen < bytes)
		{
			src = packed;
			bytes = (uint32) clen;
			lz4 = true;
		}
	}
	BufFileWrite(s->file, src, bytes);
	if (packed != NULL)
		pfree(packed);
	s->blk_off[s->nblks] = s->disk_len;
	s->blk_lz4[s->nblks++] = lz4;
	s->disk_len += bytes;
	s->blk_off[s->nblks] = s->disk_len;
	s->wlen = 0;
	MemoryContextSwitchTo(old);
}

static inline void
sift_scope_spill_append(SiftScopeSpill *s, const char *src, uint64 len)
{
	if (s->wbuf == NULL)
		s->wbuf = MemoryContextAlloc(s->mcxt, s->blk);
	s->raw_len += len;
	while (len > 0)
	{
		uint32 take = (uint32) Min((uint64) (s->blk - s->wlen), len);

		memcpy(s->wbuf + s->wlen, src, take);
		s->wlen += take;
		src += take;
		len -= take;
		if (s->wlen == s->blk)
		{
			sift_scope_spill_flush(s);
			CHECK_FOR_INTERRUPTS();
		}
	}
}

static inline void
sift_scope_spill_read_block(SiftScopeSpill *s, uint32 blk, uint32 raw, char *dst, char **compressed, Size *capacity)
{
	const uint64 span = s->blk_off[blk + 1] - s->blk_off[blk];
	const bool lz4 = s->blk_lz4[blk] != 0;

	SIFT_INVARIANT(lz4 ? span > 0 && span < raw : span == raw,
				   "%s: block %u spans %llu bytes for %u", s->name, blk, (unsigned long long) span, raw);
	if (lz4)
	{
		if (span > *capacity)
		{
			*compressed = *compressed == NULL ? palloc((Size) span) : repalloc(*compressed, (Size) span);
			*capacity = (Size) span;
		}
		BufFileReadExact(s->file, *compressed, (Size) span);
		SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, *compressed, (Size) span, dst, raw),
					   "%s: damaged LZ4 block", s->name);
	}
	else
		BufFileReadExact(s->file, dst, raw);
}

static inline const char *
sift_scope_spill_fetch(SiftScopeSpill *s, uint32 blk, uint32 raw)
{
	uint32 victim = 0;
	uint32 nslots = Min(s->nblks, s->nslots);
	char *compressed = NULL;
	Size capacity = 0;

	for (uint32 i = 0; i < nslots; i++)
	{
		if (s->rlru[i] != 0 && s->rblk[i] == blk)
		{
			s->rlru[i] = ++s->lru_clock;
			return s->rbuf[i];
		}
		if (s->rlru[i] == 0 || (s->rlru[victim] != 0 && s->rlru[i] < s->rlru[victim]))
			victim = i;
	}
	if (s->rbuf[victim] == NULL)
		s->rbuf[victim] = MemoryContextAlloc(s->mcxt, s->blk);

	sift_scope_spill_seek(s, s->blk_off[blk]);
	s->need_seek = true;
	sift_scope_spill_read_block(s, blk, raw, s->rbuf[victim], &compressed, &capacity);
	if (compressed != NULL)
		pfree(compressed);
	s->rblk[victim] = blk;
	s->rlru[victim] = ++s->lru_clock;
	s->blks_decompressed++;
	s->bytes_decompressed += raw;
	return s->rbuf[victim];
}

static inline void
sift_scope_spill_read(SiftScopeSpill *s, uint64 off, uint64 len, char *dst)
{
	while (len > 0)
	{
		uint32 blk = (uint32) (off / s->blk);
		uint32 boff = (uint32) (off % s->blk);
		uint32 raw = (uint32) Min((uint64) s->blk, s->raw_len - (uint64) blk * s->blk);
		uint32 take = (uint32) Min((uint64) (raw - boff), len);
		const char *block = blk == s->nblks ? s->wbuf : sift_scope_spill_fetch(s, blk, raw);

		memcpy(dst, block + boff, take);
		off += take;
		dst += take;
		len -= take;
	}
}

/* Writes the last block and keeps no write buffer: the spill takes no more bytes and is only read from now on */
static inline void
sift_scope_spill_seal(SiftScopeSpill *s)
{
	sift_scope_spill_flush(s);
	if (s->wbuf != NULL)
		pfree(s->wbuf);
	s->wbuf = NULL;
}

static inline void
sift_scope_spill_free(SiftScopeSpill *s)
{
	if (s->wbuf != NULL)
		pfree(s->wbuf);
	if (s->blk_off != NULL)
		pfree(s->blk_off);
	if (s->blk_lz4 != NULL)
		pfree(s->blk_lz4);
	for (uint32 i = 0; i < SIFT_SCOPE_SPILL_SLOTS; i++)
		if (s->rbuf[i] != NULL)
			pfree(s->rbuf[i]);
	*s = (SiftScopeSpill) {0};
}

#endif
