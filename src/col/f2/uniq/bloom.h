/*
 * col/f2/uniq/bloom.h - Cache-line blocked Bloom filter for UNIQUE sift_col parts (SEC_UNIQUE_FILTER = 0x0217).
 *
 * Each 64-byte (512-bit) block holds SIFT_UNIQ_BLOOM_PROBES (5) independent 9-bit probes derived
 * from two full-avalanche 64-bit hashes of the 32-bit key tag, avoiding power-of-two low-bit
 * collisions and achieving ~2.40% false-positive rate at ~1 byte per row (8 bits/key).
 */
#ifndef SIFT_COL_F2_UNIQ_BLOOM_H
#define SIFT_COL_F2_UNIQ_BLOOM_H

#include "postgres.h"

#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/granule/granule.h"
#include "core/hash.h"

#define SIFT_UNIQ_FILTER_MAGIC		0x55464C54U	/* "UFLT" */
#define SIFT_UNIQ_FILTER_VERSION	1
#define SIFT_UNIQ_BLOOM_BLOCK_WORDS	8			/* 512 bits = 64 bytes per cache-line block */
#define SIFT_UNIQ_BLOOM_BLOCK_BITS	512
#define SIFT_UNIQ_BLOOM_BLOCK_BYTES	64U
#define SIFT_UNIQ_BLOOM_PROBES		5			/* 5 probes per 512-bit block (~2.38% FP at 8 bpk) */
#define SIFT_UNIQ_BLOOM_BPK			8U			/* ~1 byte per row on disk */
#define SIFT_UNIQ_BLOOM_MAX_BYTES	(1024U * 1024U)
#define SIFT_UNIQ_FILTER_MAX_ROWS	1048576U	/* matches PART_ROWS_MAX */

typedef struct SiftUniqFilterHdr
{
	uint32		magic;
	uint16		version;
	uint8		nprobes;
	uint8		flags;
	uint32		nblocks;
	uint32		nkeys;
} SiftUniqFilterHdr;

StaticAssertDecl(sizeof(SiftUniqFilterHdr) == 16, "SiftUniqFilterHdr must be 16 bytes");

static inline uint32
sift_uniq_bloom_tag(uint64 fp64)
{
	uint32		tag = (uint32) (fp64 >> 32);

	return tag != 0 ? tag : 1;
}

static inline uint32
sift_uniq_bloom_nblocks(uint32 nkeys, uint32 bpk)
{
	uint64		bits;
	uint32		nblocks;

	if (nkeys == 0)
		return 1;
	bits = (uint64) nkeys * bpk;
	nblocks = (uint32) ((bits + SIFT_UNIQ_BLOOM_BLOCK_BITS - 1) / SIFT_UNIQ_BLOOM_BLOCK_BITS);
	if (nblocks == 0)
		nblocks = 1;
	if ((uint64) nblocks * SIFT_UNIQ_BLOOM_BLOCK_BYTES > SIFT_UNIQ_BLOOM_MAX_BYTES)
		nblocks = SIFT_UNIQ_BLOOM_MAX_BYTES / SIFT_UNIQ_BLOOM_BLOCK_BYTES;
	return nblocks;
}

static inline Size
sift_uniq_bloom_bytes(uint32 nblocks)
{
	return (Size) nblocks * SIFT_UNIQ_BLOOM_BLOCK_BYTES;
}

static inline void
sift_uniq_bloom_hashes(uint32 tag, uint32 nblocks, uint32 *blk_out, uint64 *h2_out)
{
	uint64		h1 = sift_fmix64((uint64) tag * UINT64CONST(0x9E3779B97F4A7C15));
	uint64		h2 = sift_fmix64(h1 ^ UINT64CONST(0xD6E8FEB86659FD93));

	*blk_out = (uint32) (((uint64) (uint32) h1 * (uint64) nblocks) >> 32);
	*h2_out = h2;
}

static inline void
sift_uniq_bloom_put(uint64 *words, uint32 nblocks, uint32 tag)
{
	uint32		blk;
	uint64		h2;
	uint64	   *block;

	sift_uniq_bloom_hashes(tag, nblocks, &blk, &h2);
	block = &words[(Size) blk * SIFT_UNIQ_BLOOM_BLOCK_WORDS];
	for (int j = 0; j < SIFT_UNIQ_BLOOM_PROBES; j++)
	{
		uint32		b = (uint32) ((h2 >> (9 * j)) & 511);

		block[b >> 6] |= UINT64CONST(1) << (b & 63);
	}
}

static inline bool
sift_uniq_bloom_has(const uint64 *words, uint32 nblocks, uint32 tag)
{
	uint32		blk;
	uint64		h2;
	const uint64 *block;

	if (nblocks == 0 || words == NULL)
		return false;
	sift_uniq_bloom_hashes(tag, nblocks, &blk, &h2);
	block = &words[(Size) blk * SIFT_UNIQ_BLOOM_BLOCK_WORDS];
	for (int j = 0; j < SIFT_UNIQ_BLOOM_PROBES; j++)
	{
		uint32		b = (uint32) ((h2 >> (9 * j)) & 511);

		if ((block[b >> 6] & (UINT64CONST(1) << (b & 63))) == 0)
			return false;
	}
	return true;
}

static inline bool
sift_uniq_filter_parse(const void *buf, uint64 len, SiftUniqFilterHdr *hdr_out, const void **words_out)
{
	SiftUniqFilterHdr hdr;

	if (buf == NULL || len < sizeof(SiftUniqFilterHdr))
		return false;
	memcpy(&hdr, buf, sizeof(hdr));
	if (hdr.magic != SIFT_UNIQ_FILTER_MAGIC || hdr.version != SIFT_UNIQ_FILTER_VERSION ||
		hdr.nprobes != SIFT_UNIQ_BLOOM_PROBES || hdr.flags != 0 || hdr.nblocks == 0 ||
		(uint64) hdr.nblocks * SIFT_UNIQ_BLOOM_BLOCK_BYTES > SIFT_UNIQ_BLOOM_MAX_BYTES ||
		len != sizeof(SiftUniqFilterHdr) + (uint64) hdr.nblocks * SIFT_UNIQ_BLOOM_BLOCK_BYTES)
		return false;
	*hdr_out = hdr;
	*words_out = (const char *) buf + sizeof(SiftUniqFilterHdr);
	return true;
}

typedef struct SiftUniqFilterBuild SiftUniqFilterBuild;

extern SiftUniqFilterBuild *sift_uniq_filter_begin(Relation rel, uint64 est_rows, MemoryContext cx);
extern void sift_uniq_filter_add_cols(SiftUniqFilterBuild *b, const SiftColIn *cols, int ncols, uint32 nrows);
extern void *sift_uniq_filter_finish(SiftUniqFilterBuild *b, uint64 *len_out);

#endif							/* SIFT_COL_F2_UNIQ_BLOOM_H */
