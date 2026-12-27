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

typedef struct SiftUniqFilterBuild SiftUniqFilterBuild;

extern void sift_uniq_filter_add_cols(SiftUniqFilterBuild *b, const SiftColIn *cols, int ncols, uint32 nrows);

#endif							/* SIFT_COL_F2_UNIQ_BLOOM_H */
