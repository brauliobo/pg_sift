/*
 * core/f2/tier.h - format major 2: the directory of the parts that live in object storage (SIFT_PT_TIERDIR = 45), the page of it and the checks of that page.
 *
 * A part of level 2 that was moved to an object keeps its descriptor in the part list (SIFT_PART_EXT_REMOTE, header_blk invalid); the directory says which object holds it, how long it is and what its
 * bytes hash to. The pages are immutable once published and copy on write, like the scope directory: a commit of the manifest writes a new chain and the metapage names it (tier_dir_blk, ntier_parts,
 * tier_dir_gen). The refs are ordered by part_gen, which is unique in the relation. No secret and no URI is stored: the object key is derived from the relation and the part (f2_tier.h) and the
 * location from the policy (sift.tier_policies).
 */
#ifndef SIFT_TIER_H
#define SIFT_TIER_H

#include "core/host.h"

#include "core/f2/meta.h"
#include "core/page.h"

typedef struct SiftTierRefV2
{
	uint64		root_off;		/* byte offset of the bounded metadata root in the object */
	uint32		root_len;		/* byte length of the metadata root (target <= 64 KiB) */
	uint32		root_crc32c;	/* CRC32C of the metadata root bytes */
	uint64		root_digest;	/* 64-bit digest prefix (first 8 bytes of SHA-256 of the metadata root) */
} SiftTierRefV2;

StaticAssertDecl(sizeof(SiftTierRefV2) == 24, "SiftTierRefV2 must be 24 bytes");

typedef struct SiftTierPartRef
{
	uint64		part_gen;
	uint32		part_id;		/* the partition the part is listed in */
	uint32		flags;			/* SIFT_TIER_* */
	uint64		byte_len;		/* bytes of the whole object */
	uint32		header_len;		/* the image of the part header page that follows the object header */
	uint32		stream_crc32c;	/* CRC32C of the whole object */
	uint64		obj_hash[2];	/* the first 128 bits of the SHA-256 of the whole object */
	uint32		policy_id;		/* sift.tier_policies */
	uint32		rel_number;		/* the relfilenumber the relation had when the object was put: the key of the object names it, so a rewrite that restarts the generations never overwrites it */
	TimestampTz tiered_at;
	TimestampTz expires_at;		/* 0: the part has no TTL deadline; with SIFT_TIER_DELETE_PENDING: when the object may be deleted */
	union
	{
		uint8		etag[24];	/* v1: the ETag the store returned, cut to 24 bytes, NUL padded */
		SiftTierRefV2 v2;		/* v2 (SIFT_TIER_OBJ_V2): bounded metadata root offset/length/digest for 1-GET cold open */
	};
} SiftTierPartRef;

StaticAssertDecl(sizeof(SiftTierPartRef) == 96, "SiftTierPartRef must be 96 bytes");

/* One page of the directory: refs in ascending part_gen; the next page of the chain follows them (same header layout as SiftScopeDirPageData) */
typedef struct SiftTierDirPageData
{
	uint32		magic;
	uint16		nentries;
	uint16		version;		/* SIFT_TIERDIR_VERSION */
	uint32		crc32c;
	BlockNumber next_blk;		/* the next SIFT_PT_TIERDIR page, or InvalidBlockNumber */
	uint64		manifest_version;
	uint64		tier_dir_gen;
	SiftTierPartRef refs[FLEXIBLE_ARRAY_MEMBER];
} SiftTierDirPageData;

StaticAssertDecl(offsetof(SiftTierDirPageData, refs) == 32, "SiftTierDirPageData header is 32 bytes");
StaticAssertDecl(offsetof(SiftTierDirPageData, crc32c) == SIFT_PAGE_CRC_OFF, "the checksum of the page sits where the metadata pages have it");

#define SIFT_TIERDIR_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftTierDirPageData, refs)) / sizeof(SiftTierPartRef))

StaticAssertDecl(SIFT_TIERDIR_CAP == 84, "a directory page holds 84 refs");

/* How long the object of a part that left the relation stays in the store, and with it every object a rewrite of the relation left: a standby that replays the change, or a recovery, may read it */
extern int64 sift_tier_grace_us(void);

/* The refs in ascending part_gen without duplicates, every flag known and every byte_len and header_len set: NULL, else the first fault */
#endif							/* SIFT_TIER_H */
