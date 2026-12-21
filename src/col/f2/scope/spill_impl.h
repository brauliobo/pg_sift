#ifndef SIFT_F2_SCOPE_SPILL_IMPL_H
#define SIFT_F2_SCOPE_SPILL_IMPL_H

#include "core/limits.h"
#include "core/bounds.h"
#include "core/damage.h"
#include "core/tempfile.h"
#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/scope/spill.h"

/*
 * A spill of blocks of blk bytes, nslots of them kept decompressed: a reader of many places at once (a merge of the runs of a
 * build) wants more, smaller blocks
 */
static inline void
sift_scope_spill_init_blk(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name, uint32 blk, uint32 nslots)
{
	*s = (SiftScopeSpill) {.file = file, .mcxt = mcxt, .name = name, .blk = blk, .nslots = Min(nslots, SIFT_SCOPE_SPILL_SLOTS)};
}

static inline void
sift_scope_spill_init(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name)
{
	sift_scope_spill_init_blk(s, file, mcxt, name, sift_limit(scope_spill_blk, SIFT_SCOPE_SPILL_BLK),
							  SIFT_SCOPE_SPILL_SLOTS_DEFAULT);
}

static inline void
sift_scope_spill_position(SiftScopeSpill *s, BufFile *file, uint64 off)
{
	int64		blk = (int64) (off / BLCKSZ);
	off_t		rem = (off_t) (off % BLCKSZ);

	if (BufFileSeekBlock(file, blk) != 0 || (rem != 0 && BufFileSeek(file, 0, rem, SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in %s file: %m", s->name)));
}

static inline uint64
spill_file_offset(const SiftScopeSpill *s, uint64 off)
{
	return off - Min(off, s->prefix_cap);
}

static inline void
sift_scope_spill_seek(SiftScopeSpill *s, uint64 off)
{
	sift_scope_spill_position(s, s->file, spill_file_offset(s, off));
}

/* The first page stays inline. Longer streams spool the two columns in footer order. */
static inline void
sift_scope_spill_index(SiftScopeSpill *s, uint32 bytes, uint8 lz4)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_index_visits, count));
	const uint32 n = s->nblks;
	const uint64 end = s->disk_len + bytes;

	if (n == UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s has too many blocks", s->name),
							errhint("Use fewer scope keys or partitions per summary build.")));
	if (n < SIFT_SCOPE_SPILL_PAGE)
	{
		s->blk_off[n + 1] = end;
		s->blk_lz4[n] = lz4;
		s->count++;
	}
	else
	{
		if (n == SIFT_SCOPE_SPILL_PAGE)
		{
			s->offsets = BufFileCreateTemp(false);
			s->flags = BufFileCreateTemp(false);
			BufFileWrite(s->offsets, s->blk_off, sizeof(s->blk_off));
			BufFileWrite(s->flags, s->blk_lz4, sizeof(s->blk_lz4));
		}
		if (s->dir_seek)
		{
			sift_scope_spill_position(s, s->offsets, sizeof(uint64) * ((uint64) n + 1));
			sift_scope_spill_position(s, s->flags, n);
			s->dir_seek = false;
		}
		BufFileWrite(s->offsets, &end, sizeof(end));
		BufFileWrite(s->flags, &lz4, 1);
	}
	s->disk_len = end;
	s->nblks++;
}

/* On a forward scan the last offset of a page is already the first of the next. */
static inline uint32
sift_scope_spill_window(SiftScopeSpill *s, uint32 blk)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_window_visits, count));
	if (blk - s->first >= s->count)
	{
		const uint32 first = blk - blk % SIFT_SCOPE_SPILL_PAGE;
		const uint32 count = Min(SIFT_SCOPE_SPILL_PAGE, s->nblks - first);

		if (s->nslots > 1 && s->nblks > SIFT_SCOPE_SPILL_PAGE)
		{
			if (s->wins == NULL)
			{
				s->nwins = Min(s->nslots, SIFT_SCOPE_SPILL_SLOTS);
				s->wins = MemoryContextAllocZero(s->mcxt, sizeof(SiftScopeSpillWin) * s->nwins);
			}
			for (uint32 w = 0; w < s->nwins; w++)
			{
				if (s->wins[w].count != 0 && s->wins[w].first == first)
				{
					s->wins[w].lru = ++s->win_clock;
					s->first = s->wins[w].first;
					s->count = s->wins[w].count;
					memcpy(s->blk_off, s->wins[w].blk_off, (s->count + 1) * sizeof(uint64));
					memcpy(s->blk_lz4, s->wins[w].blk_lz4, s->count);
					return blk - s->first;
				}
			}
		}

		const uint32 keep = s->count && first == s->first + s->count;
		const bool local = s->offsets != NULL;
		const uint64 base = local ? 0 : s->disk_len;
		const uint64 flags = local ? 0 : base + ((uint64) s->nblks + 1) * sizeof(uint64);
		BufFile    *off_file = local ? s->offsets : s->file;
		BufFile    *flag_file = local ? s->flags : s->file;

		if (keep)
			s->blk_off[0] = s->blk_off[s->count];
		sift_scope_spill_position(s, off_file, base + (uint64) (first + keep) * sizeof(uint64));
		BufFileReadExact(off_file, s->blk_off + keep, (count + 1 - keep) * sizeof(uint64));
		sift_scope_spill_position(s, flag_file, flags + first);
		BufFileReadExact(flag_file, s->blk_lz4, count);
		s->dir_seek = local;
		s->first = first;
		s->count = count;
		s->refills++;
		if (s->wins != NULL)
		{
			uint32		victim = 0;

			for (uint32 w = 0; w < s->nwins; w++)
			{
				if (s->wins[w].count == 0 || (s->wins[victim].count != 0 && s->wins[w].lru < s->wins[victim].lru))
					victim = w;
			}
			s->wins[victim].first = first;
			s->wins[victim].count = count;
			s->wins[victim].lru = ++s->win_clock;
			memcpy(s->wins[victim].blk_off, s->blk_off, (count + 1) * sizeof(uint64));
			memcpy(s->wins[victim].blk_lz4, s->blk_lz4, count);
		}
	}
	return blk - s->first;
}

/* An encoded block never exceeds its input, so the writer can reuse the consumed prefix in place. */
static inline void
spill_write(SiftScopeSpill *s, const char *src, uint32 bytes)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, spill_write_visits, count));
	if (s->need_seek)
	{
		sift_scope_spill_seek(s, s->disk_len);
		s->need_seek = false;
	}
	if (s->owns_prefix && s->disk_len + bytes > s->prefix_cap)
	{
		BufFileWrite(s->file, s->prefix, s->disk_len);
		pfree(s->prefix);
		s->prefix = NULL;
		s->prefix_cap = 0;
		s->owns_prefix = false;
	}
	if (s->disk_len < s->prefix_cap)
	{
		const uint32 take = Min(bytes, s->prefix_cap - s->disk_len);

		memcpy(s->prefix + s->disk_len, src, take);
		src += take;
		bytes -= take;
	}
	if (bytes != 0)
		BufFileWrite(s->file, src, bytes);
}

static inline void
sift_scope_spill_flush(SiftScopeSpill *s)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_flush_visits, count));
	MemoryContext old;
	char	   *packed = NULL;
	const char *src = s->wbuf;
	uint32		bytes = s->wlen;
	bool		lz4 = false;

	if (bytes == 0)
		return;
	old = MemoryContextSwitchTo(s->mcxt);
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		const Size cap = sift_colz_bound(SIFT_CC_ALG_LZ4, s->wlen);

		packed = palloc(cap);
		const Size clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 1, src, s->wlen, packed, cap);

		if (clen > 0 && clen < bytes)
		{
			src = packed;
			bytes = (uint32) clen;
			lz4 = true;
		}
	}
	spill_write(s, src, bytes);
	if (packed != NULL)
		pfree(packed);
	sift_scope_spill_index(s, bytes, lz4);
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
spill_read_encoded(SiftScopeSpill *s, uint64 off, char *dst, Size len)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, spill_read_encoded_visits, count));
	if (off < s->prefix_cap)
	{
		const Size take = Min(len, s->prefix_cap - off);

		memcpy(dst, s->prefix + off, take);
		dst += take;
		len -= take;
	}
	if (len != 0)
		BufFileReadExact(s->file, dst, len);
}

static inline uint32
spill_encoded_size(SiftScopeSpill *s, uint32 i, uint32 blk, uint32 raw)
{
	const uint64 span = s->blk_off[i + 1] - s->blk_off[i];
	const bool lz4 = s->blk_lz4[i] != 0;

	if (lz4 ? span == 0 || span >= raw : span != raw)
		SIFT_DAMAGE_OTHER_DATA(errmsg("%s: block %u spans %llu bytes for %u", s->name, blk, (unsigned long long) span, raw),
						errhint("Retry the scope build and check temporary storage."));
	return (uint32) span;
}

static inline void
sift_scope_spill_read_block(SiftScopeSpill *s, uint32 blk, uint32 raw, char *dst, char **compressed, Size *capacity)
{
	const uint32 i = sift_scope_spill_window(s, blk);
	const uint32 span = spill_encoded_size(s, i, blk, raw);

	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_read_block_visits, count));
	if (s->blk_lz4[i])
	{
		if (span > *capacity)
		{
			*compressed = *compressed == NULL ? palloc((Size) span) : repalloc(*compressed, (Size) span);
			*capacity = (Size) span;
		}
		spill_read_encoded(s, s->blk_off[i], *compressed, (Size) span);
		SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, *compressed, (Size) span, dst, raw),
					   "%s: damaged LZ4 block", s->name);
	}
	else
		spill_read_encoded(s, s->blk_off[i], dst, raw);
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

	const uint32 i = sift_scope_spill_window(s, blk);

	sift_scope_spill_seek(s, s->blk_off[i]);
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
	if (s->owns_prefix)
		pfree(s->prefix);
	if (s->wins != NULL)
		pfree(s->wins);
	sift_buffile_close(&s->offsets);
	sift_buffile_close(&s->flags);
	for (uint32 i = 0; i < SIFT_SCOPE_SPILL_SLOTS; i++)
		if (s->rbuf[i] != NULL)
			pfree(s->rbuf[i]);
	*s = (SiftScopeSpill) {0};
}

#endif
