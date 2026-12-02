/*
 * col/f2/scope/lz4file.h - block-compressed LZ4 BufFile writer/reader for
 * parallel and fused scope build intermediates (SharedFileSet or local temp files).
 */
#ifndef SIFT_F2_SCOPE_LZ4FILE_H
#define SIFT_F2_SCOPE_LZ4FILE_H

#include "storage/buffile.h"

#define SIFT_LZ4F_BLK (64 * 1024)
#define SIFT_LZ4F_CACHE_SLOTS 8

typedef struct SiftLz4Writer
{
	BufFile    *file;
	uint64		raw_len;
	uint64		disk_len;
	uint64	   *blk_off;
	uint8	   *blk_lz4;
	uint32		nblks;
	uint32		cap_blks;
	char	   *wbuf;
	uint32		wlen;
} SiftLz4Writer;

typedef struct SiftLz4Reader
{
	BufFile    *file;
	uint64		raw_len;
	uint64	   *blk_off;
	uint8	   *blk_lz4;
	uint32		nblks;
	uint32		nslots;
	char	   *rbuf;			/* nslots * SIFT_LZ4F_BLK contiguous LRU cache */
	uint32		rblk[SIFT_LZ4F_CACHE_SLOTS];
	uint64		rlru[SIFT_LZ4F_CACHE_SLOTS];
	uint64		lru_clock;
	uint64		blks_decompressed;
	uint64		bytes_decompressed;
} SiftLz4Reader;

extern void sift_lz4w_init(SiftLz4Writer *w, BufFile *f);
extern void sift_lz4w_write(void *arg, const void *bytes, uint64 len);
/* Flushes final block and trailer; returns total physical bytes written to f */
extern uint64 sift_lz4w_finish(SiftLz4Writer *w);

/* Opens a finished LZ4 BufFile using disk_len (no SEEK_END required) */
extern void sift_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len);
extern void sift_lz4r_read(void *arg, uint64 off, uint64 len, void *dst);
extern void sift_lz4r_close(SiftLz4Reader *r);

#endif							/* SIFT_F2_SCOPE_LZ4FILE_H */
