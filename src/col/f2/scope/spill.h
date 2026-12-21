#ifndef SIFT_F2_SCOPE_SPILL_H
#define SIFT_F2_SCOPE_SPILL_H

#include "core/host.h"

#define SIFT_SCOPE_SPILL_BLK (64 * 1024)
#define SIFT_SCOPE_SPILL_SLOTS 32
#define SIFT_SCOPE_SPILL_SLOTS_DEFAULT 2
#define SIFT_SCOPE_SPILL_PAGE 64

typedef struct SiftScopeSpillWin
{
	uint32		first;
	uint32		count;
	uint64		lru;
	uint64		blk_off[SIFT_SCOPE_SPILL_PAGE + 1];
	uint8		blk_lz4[SIFT_SCOPE_SPILL_PAGE];
} SiftScopeSpillWin;

typedef struct SiftScopeSpill
{
	BufFile    *file;
	MemoryContext mcxt;
	const char *name;
	uint32		blk;			/* the raw bytes of a block */
	uint32		nslots;			/* the blocks it keeps decompressed, at most SIFT_SCOPE_SPILL_SLOTS */
	uint64		raw_len;
	uint64		disk_len;
	char	   *prefix;
	uint64		prefix_cap;
	bool		owns_prefix;
	uint32		nblks;
	uint32		first;
	uint32		count;
	uint64		blk_off[SIFT_SCOPE_SPILL_PAGE + 1];
	uint8		blk_lz4[SIFT_SCOPE_SPILL_PAGE];
	SiftScopeSpillWin *wins;	/* cached offset/flag windows for multi-cursor reads */
	uint32		nwins;
	uint64		win_clock;
	BufFile    *offsets;
	BufFile    *flags;
	bool		dir_seek;
	uint64		refills;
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
