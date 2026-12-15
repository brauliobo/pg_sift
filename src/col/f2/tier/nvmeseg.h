/*
 * col/f2/tier/nvmeseg.h - Persistent local NVMe multi-64 KiB segment store for
 * cold-tier cached chunks, with CRC32C-protected segment indexes and
 * single-owner incremental restart recovery.
 */
#ifndef SIFT_COL_F2_TIER_NVMESEG_H
#define SIFT_COL_F2_TIER_NVMESEG_H

#include "col/f2/tier/cache_int.h"

#define SIFT_NVME_SEG_MAGIC		UINT32_C(0x534E564D)	/* "SNVM" */
#define SIFT_NVME_FTR_MAGIC		UINT32_C(0x534E5646)	/* "SNVF" */
#define SIFT_NVME_SEG_VERSION	1
#define SIFT_NVME_SEG_UNIT		UINT32_C(65536)			/* 64 KiB segment unit */

typedef struct SiftNvmeSegHeader
{
	uint32		magic;
	uint16		version;
	uint16		hdr_size;
	uint32		seg_id;
	uint32		flags;
	uint64		data_end;
	uint64		index_off;
	uint32		index_count;
	uint32		index_crc32c;
	uint64		created_ns;
	uint32		total_payload_bytes;
	uint32		pad[2];
	uint32		hdr_crc32c;
} SiftNvmeSegHeader;

StaticAssertDecl(sizeof(SiftNvmeSegHeader) == 64, "SiftNvmeSegHeader must be 64 bytes");

typedef struct SiftNvmeSegEntry
{
	uint64		hash_hi;
	uint64		hash_lo;
	uint32		idx;
	uint32		off;
	uint32		bytes;
	uint32		payload_crc32c;
	uint64		pad;
} SiftNvmeSegEntry;

StaticAssertDecl(sizeof(SiftNvmeSegEntry) == 40, "SiftNvmeSegEntry must be 40 bytes");

typedef struct SiftNvmeSegFooter
{
	uint32		magic;
	uint32		seg_id;
	uint64		index_off;
	uint32		index_count;
	uint32		index_crc32c;
	uint32		pad;
	uint32		footer_crc32c;
} SiftNvmeSegFooter;

StaticAssertDecl(sizeof(SiftNvmeSegFooter) == 32, "SiftNvmeSegFooter must be 32 bytes");

extern void sift_nvme_seg_path(const char *dir, uint32 seg_id, char *out, size_t cap);
extern bool sift_nvme_store_chunk(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx,
								  const char *payload, uint32 bytes, SiftFcLoc *loc_out);
extern bool sift_nvme_read_chunk(SiftTierCache *c, const SiftFcLoc *loc,
								 uint32 from, uint32 n, char *dst, char **scratch);
extern bool sift_nvme_recover_incremental(SiftTierCache *c, SiftTierErr *err);

#endif							/* SIFT_COL_F2_TIER_NVMESEG_H */
