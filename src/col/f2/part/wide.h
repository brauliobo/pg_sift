/*
 * col/f2/part/wide.h - Format 2.1 wide column-stream parts (SIFT_PART_F21_WIDE).
 *
 * Immutable L1+ Format 2.1 parts lay out each column's chunks contiguously in its own
 * 64 KB compressed stream inside WAL-logged PostgreSQL relation extents (SIFT_PT_DATA),
 * indexed by a CRC32C-checked footer and adaptive byte-sized granule marks
 * (index_granularity_bytes). Reads project O(projected cols) contiguous extent ranges
 * through core/f2/io_stream.h while preserving 100% WAL, streaming replication, PITR,
 * crash recovery, DROP/TRUNCATE, and FSM quarantine horizon safety.
 */
#ifndef SIFT_F2_PART_WIDE_H
#define SIFT_F2_PART_WIDE_H

#include "col/f2/part/format.h"
#include "core/f2/io_stream.h"

#define SIFT_WIDE_META_MAGIC			UINT32_C(0x53465750)	/* "SFWP" */
#define SIFT_WIDE_STREAM_MAGIC			UINT32_C(0x53465753)	/* "SFWS" */
#define SIFT_WIDE_IDX_MAGIC				UINT32_C(0x53465749)	/* "SFWI" */
#define SIFT_WIDE_FORMAT_VER			2
#define SIFT_WIDE_MIN_COLS				32		/* minimum columns for automatic Format 2.1 wide column-stream parts */
#define SIFT_WIDE_DEFAULT_GRANULE_BYTES	(UINT32_C(10) << 20)	/* 10 MiB adaptive granule target */

/* Inline payload of SEC_WIDE_STREAMS stored in the SIFT_PT_PARTHDR page */
typedef struct SiftWideMeta
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nstreams;				/* nchunks = ncols + 1 */
	uint32		ngranules;
	uint32		block_size;				/* SIFT_WIDE_BLOCK_SIZE (65536) */
	uint32		granule_bytes_target;	/* index_granularity_bytes */
	uint32		n_adaptive_marks;
	uint32		crc32c;
	uint64		idx_phys_off;			/* physical offset of WideIdxHdr in part->extents[] */
	uint64		idx_phys_len;			/* physical byte length of footer index blob */
	uint64		phys_bytes;				/* total physical bytes stored in SIFT_PT_DATA pages */
	uint64		granules_sec_off;		/* virtual offset of SEC_GRANULES in logical stream */
	uint64		granules_sec_len;		/* virtual length of SEC_GRANULES */
	uint64		stream_bytes;			/* total logical stream bytes */
} SiftWideMeta;

StaticAssertDecl(sizeof(SiftWideMeta) == 80, "SiftWideMeta must be 80 bytes");

/* Physical location of one contiguous column stream inside part->extents[] */
typedef struct SiftWideStreamLoc
{
	uint64		phys_off;
	uint64		phys_len;
} SiftWideStreamLoc;

StaticAssertDecl(sizeof(SiftWideStreamLoc) == 16, "SiftWideStreamLoc must be 16 bytes");

/* Header of each contiguous per-column stream (and hdr_stream) */
typedef struct SiftWideStreamHdr
{
	uint32		magic;
	uint16		version;
	uint16		pad;
	uint32		stream_id;
	uint32		block_size;
	uint32		nblocks;
	uint32		crc32c;
	uint64		raw_bytes;
	uint64		disk_bytes;
} SiftWideStreamHdr;

StaticAssertDecl(sizeof(SiftWideStreamHdr) == 40, "SiftWideStreamHdr must be 40 bytes");

/* 64-bit offset descriptor for one 64 KB compressed block inside its stream */
typedef struct SiftWideBlockDesc
{
	uint64		file_off;				/* offset relative to stream start */
	uint32		comp_len;
	uint32		raw_len;
	uint32		crc32c;
	uint16		alg;					/* SIFT_CC_ALG_NONE or SIFT_CC_ALG_LZ4 */
	uint16		flags;
} SiftWideBlockDesc;

StaticAssertDecl(sizeof(SiftWideBlockDesc) == 24, "SiftWideBlockDesc must be 24 bytes");

/* Non-granule stream section stored inside hdr_stream */
typedef struct SiftWideNonGranSeg
{
	uint64		virt_off;
	uint64		len;
	uint64		hdr_raw_off;
} SiftWideNonGranSeg;

StaticAssertDecl(sizeof(SiftWideNonGranSeg) == 24, "SiftWideNonGranSeg must be 24 bytes");

/* Granule mapping entry in footer index */
typedef struct SiftWideGranIdx
{
	uint64		virt_off;		/* offset within full logical part stream */
	uint64		hdr_raw_off;	/* offset of granule header+chunk table in hdr_stream */
	uint32		data_len;
	uint32		hdr_len;
	uint32		chunk_base;		/* first entry in chunks[] */
	uint32		nchunks_stored;	/* non-empty chunks for this granule */
} SiftWideGranIdx;

StaticAssertDecl(sizeof(SiftWideGranIdx) == 32, "SiftWideGranIdx must be 32 bytes");

/* Per-chunk location mapping virtual granule offset to per-column stream */
typedef struct SiftWideChunkLoc
{
	uint32		virt_off;		/* offset relative to granule start */
	uint32		len;
	uint64		raw_off;		/* 64-bit uncompressed offset inside column stream */
	uint16		stream_id;
	uint16		pad;
	uint32		pad2;
} SiftWideChunkLoc;

StaticAssertDecl(sizeof(SiftWideChunkLoc) == 24, "SiftWideChunkLoc must be 24 bytes");

/* Adaptive byte-sized granule mark (index_granularity_bytes) */
typedef struct SiftWideAdaptiveMark
{
	uint64		row_start;
	uint64		cum_bytes;
	uint32		first_granule;
	uint32		ngranules;
} SiftWideAdaptiveMark;

StaticAssertDecl(sizeof(SiftWideAdaptiveMark) == 24, "SiftWideAdaptiveMark must be 24 bytes");

/* Runtime opened wide part state attached to SiftPart.wide */
typedef struct SiftWidePart SiftWidePart;

/* Whether a part write should use Format 2.1 wide column-stream storage */
extern bool sift_wide_should_write(Relation rel, const SiftPartIn *in, const SiftSecInput *secs, int nsec,
								   uint16 hdr_ver, bool inline_stream, uint64 stream_bytes);

/*
 * Stream all per-column 64 KB compressed blocks via a PG BufFile into WAL-logged
 * relation extents, insert inline SEC_WIDE_STREAMS, and return the allocated extents
 * and optional extlist block so sift_part_write can seal SIFT_PT_PARTHDR.
 */
extern void sift_wide_write(Relation rel, const SiftPartIn *in, SiftSecInput *secs, SiftSecDirEntry *dir,
							int *nsec, uint32 *inline_bytes, uint64 stream_bytes, uint64 chunk,
							SiftExtent *volatile *ext_out, volatile int *next_out, volatile int *taken_out,
							volatile BlockNumber *extlist_out, volatile uint32 *ninline_out, SiftWideMeta *meta_out);

/* Open a Format 2.1 wide part from its inline SEC_WIDE_STREAMS section and WAL-logged extents */
extern SiftWidePart *sift_wide_open(Relation rel, const SiftPart *part);

/* Column-major reads through core/f2/io_stream.h over WAL-logged extents */
extern void sift_wide_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst);
extern void sift_wide_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base,
								  SiftIoMode mode);

/* Collect up to max_pages sorted logical part pages covering the wanted streams across granule spans */
extern uint32 sift_wide_prefetch_pages(Relation rel, const SiftPart *part, const uint32 spans[][2], int nspans,
									   const bool *want, bool want_tids, uint64 *pages_out, uint32 max_pages);

/* Inspect adaptive marks count and physical compressed bytes of an opened wide part */
extern uint32 sift_wide_adaptive_marks(const SiftWidePart *wp);
extern uint64 sift_wide_disk_bytes(const SiftWidePart *wp);

/* sift.check() of a wide part: every stream's header, block bounds, checksums and decoding, and every chunk inside its stream */
extern void sift_wide_check(Relation rel, const SiftPart *part);

/* Build SEC_DYN_JSONB automatically for Format 2.1 sift_table parts with JSONBOID columns (col/f2/part/dyn_part.c) */
extern bool sift_dyn_part_build_sec(Relation rel, const SiftPartIn *in, SiftSecInput *secs, int *nsec, uint16 hdr_ver);

#endif							/* SIFT_F2_PART_WIDE_H */
