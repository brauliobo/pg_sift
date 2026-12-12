#ifndef SIFT_F2_SCOPE_SPILL_H
#define SIFT_F2_SCOPE_SPILL_H

#include "core/host.h"

#define SIFT_SCOPE_SPILL_BLK (64 * 1024)
#define SIFT_SCOPE_SPILL_SLOTS 32
#define SIFT_SCOPE_SPILL_SLOTS_DEFAULT 8
#define SIFT_SCOPE_SPILL_LZ4_LEVEL 3

typedef struct SiftScopeSpill
{
	BufFile    *file;
	MemoryContext mcxt;
	const char *name;
	uint32		blk;			/* the raw bytes of a block */
	uint32		nslots;			/* the blocks it keeps decompressed, at most SIFT_SCOPE_SPILL_SLOTS */
	int			lz4_level;
	uint64		raw_len;
	uint64		disk_len;
	uint64	   *blk_off;
	uint8	   *blk_lz4;
	uint32		nblks;
	uint32		cap_blks;
	char	   *wbuf;
	uint32		wlen;
	bool		need_seek;
	char	   *rbuf[SIFT_SCOPE_SPILL_SLOTS];
	uint32		rblk[SIFT_SCOPE_SPILL_SLOTS];
	uint64		rlru[SIFT_SCOPE_SPILL_SLOTS];
	uint64		lru_clock;
	uint64		blks_decompressed;
	uint64		bytes_decompressed;
} SiftScopeSpill;

#endif
