/*
 * col/f2/cube/record.h - on-disk record layouts and static size checks of the immutable scope summary (col/f2/cube/meta.h). Portable (core/host.h only).
 */
#ifndef SIFT_COL_CUBE_RECORD_H
#define SIFT_COL_CUBE_RECORD_H

#include "core/host.h"

#include "col/f2/part/tags.h"

#define SEC_SCOPE_DAYBLOCKS		0x040C
#define SEC_SCOPE_L2_YEAR		0x040D
#define SEC_SCOPE_EXCL			0x040E
#define SEC_SCOPE_ENTITY_MONTH	0x040F
#define SEC_SCOPE_DIMS_META		0x0410
#define SEC_SCOPE_BASE_BINS		0x0411
#define SEC_SCOPE_LIST_MEAS		0x0412

#define SIFT_PART_CONTRIB_MAGIC	0x53504331U
#define SIFT_SCOPE_ROOT_V3_MAGIC	0x53525633U		/* "SRV3" */
#define SIFT_SCOPE_ROOT_V3_VER		3
#define SIFT_SCOPE_KEY_ROUTE_MAGIC	0x534B5233U		/* "SKR3" */
#define SIFT_SRV3_NO_GLOBAL_L2		(UINT16_C(1) << 0)
#define SIFT_SSTREAM_PART_CUBES		1
#define SIFT_SSTREAM_KEY_ROUTE		2

typedef struct ScopeRootV3
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint64		owner_gen;
	uint64		epoch;
	uint64		live_granules;
	uint64		directory_off;
	uint64		npartitions;
	uint64		nstreams;
	uint32		crc32c;
	uint32		reserved;
} ScopeRootV3;

typedef struct ScopePartitionV3
{
	uint64		partition_id;
	uint64		generation_runs_off;
	uint64		generation_runs_count;
	uint64		key_directory_off;
	uint64		key_count;
} ScopePartitionV3;

typedef struct ScopeGenerationRunV3
{
	uint64		local_base;
	uint64		part_gen;
	uint32		physical_first;
	uint32		granule_count;
} ScopeGenerationRunV3;

typedef struct ScopeStreamV3
{
	uint64		logical_off;
	uint64		stored_off;
	uint32		raw_len;
	uint32		stored_len;
	uint32		crc32c;
	uint16		kind;
	uint16		flags;
} ScopeStreamV3;

typedef struct ScopeKeyPartRouteHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nentries;
	uint32		nkeys_routed;
	uint64		entries_off;
	uint64		payload_bytes;
} ScopeKeyPartRouteHdr;

typedef struct ScopeKeyPartEntry
{
	uint32		key_ord;
	uint32		cube_len;
	uint64		partition_id;
	uint64		cube_off;
} ScopeKeyPartEntry;

typedef struct SiftScopePartContribHdr
{
	uint32		magic;
	uint32		nentries;
	uint64		dir_off;
} SiftScopePartContribHdr;

typedef struct SiftScopePartContribEntry
{
	uint32		key_ord;
	uint32		cube_len;
	uint64		part_id;
	uint64		cube_off;
} SiftScopePartContribEntry;

#define SIFT_PCONTRIB_FLAG_BOUNDS	(UINT32_C(1) << 0)

typedef struct SiftScopePartContribBlobHdr
{
	uint32		all_len;
	uint32		nmonths;
	uint32		months_len;
	uint32		days_len;
	uint32		excl_len;
	uint32		flags;
} SiftScopePartContribBlobHdr;

typedef struct SiftScopePartContribBounds
{
	int32		min_month;
	int32		max_month;
	int32		min_day;
	int32		max_day;
	uint32		sub_blocks;
	uint32		sub_span_bytes;
} SiftScopePartContribBounds;

#define SIFT_PAIR_CKPT_V2_MAGIC		0x50434B32U
#define SIFT_PAIR_CKPT_V2_VER		2
#define SIFT_PAIR_CKPT_V2_BLOCK		256
#define SIFT_PCK2_EXACT				(UINT16_C(1) << 0)
#define SIFT_PCK2_MULT				(UINT16_C(1) << 1)
#define SIFT_PCK2_BLK_SINGLETON		(UINT16_C(1) << 0)
#define SIFT_PCK2_BLK_HAS_MULT		(UINT16_C(1) << 1)

typedef struct SiftPairCkptV2Hdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint64		nmembers;
	uint64		npairs;
	uint64		nblocks;
	uint64		blocks_off;
	uint64		data_off;
} SiftPairCkptV2Hdr;

typedef struct SiftPairBlockV2
{
	int64		first_member;
	uint64		data_off;
	uint32		data_len;
	uint16		nmembers;
	uint16		flags;
} SiftPairBlockV2;

#define SIFT_MPOST_MAGIC			0x534D5031U	/* "SMP1" */
#define SIFT_MPOST_VER				1
#define SIFT_MPOST_V2_MAGIC			0x534D5032U	/* "SMP2" */
#define SIFT_MPOST_V2_VER			2
#define SIFT_MPOST_BLOCK			256
#define SIFT_MPOST_HDR_RDEP			(UINT16_C(1) << 0)
#define SIFT_MPOST_PART_COARSE		(UINT16_C(1) << 0)
#define SIFT_MPOST_PART_BITMAP		(UINT16_C(1) << 1)

typedef struct SiftMemberPostHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nparts;
	uint32		reserved;
	uint64		parts_off;
	uint64		blocks_off;
	uint64		data_off;
} SiftMemberPostHdr;

typedef struct SiftMemberPostPart
{
	uint64		part_id;
	uint64		part_gen_hash;
	int64		member_lo;
	int64		member_hi;
	uint32		base_granule;
	uint32		ngranules;
	uint32		block_first;
	uint32		block_count;
	uint32		nmembers;
	uint16		flags;
	uint16		pad;
} SiftMemberPostPart;

typedef struct SiftMemberPostBlock
{
	int64		first_member;
	uint64		data_off;
	uint32		data_len;
	uint16		nmembers;
	uint16		flags;
} SiftMemberPostBlock;

typedef struct SiftScopeBaseBinsHdr
{
	uint32		bin_meas;
	uint32		pad;
} SiftScopeBaseBinsHdr;

#define SIFT_DAYBLOCK_LZ4		(UINT8_C(1) << 0)
#define SIFT_DAYBLOCK_SPARSE	(UINT8_C(1) << 1)	/* single-month block with compact singleton/mixed day encoding */
#define SIFT_DAYBLOCK_KEY_PACK	(UINT8_C(1) << 2)	/* multi-month key-packed block: month_id=first_mo, day_mask=last_mo-first_mo */
#define SIFT_DAYBLOCK_KNOWN		(SIFT_DAYBLOCK_LZ4 | SIFT_DAYBLOCK_SPARSE | SIFT_DAYBLOCK_KEY_PACK)

/* Section footer f[1] & per-node/root offset layout flags (backwards-compatible with 32-bit legacy objects) */
#define SIFT_SEC_FOOTER_OFF64	(UINT32_C(1) << 0)	/* uint32 hi[count] precedes 16-byte section footer */
#define SIFT_L1_REL_OFF			(UINT32_C(1) << 5)	/* L1 offsets relative to ((uint64) hi[node_id] << 32) | ref_off */
#define SIFT_L1_CELL_REL		(UINT32_C(1) << 6)	/* L1 SiftScopeMonthCell.cube_off is block-relative (0-based) */
#define SIFT_L2_REL_OFF			(UINT32_C(1) << 8)	/* L2 offsets relative to ((reserved1[1] >> 32) << 32) | all_cube_off */
#define SIFT_L2_CELL_REL		(UINT32_C(1) << 9)	/* L2 SiftScopeMonthCell.cube_off is block-relative (0-based) */
#define SIFT_L2_PART_LOCAL		(UINT32_C(1) << 10)	/* Format 2.3: key cubes live once in SEC_SCOPE_PART_CUBES via SEC_SCOPE_KEY_PART_ROUTE */

typedef struct SiftScopeDayBlockEntry
{
	uint32		key_ord;
	int32		month_id;
	uint32		day_mask;		/* bit d (0..30): day_in_month has active rows */
	uint32		len;			/* stored bytes (LZ4 if SIFT_DAYBLOCK_LZ4) */
	uint64		off;			/* byte offset in SEC_SCOPE_DAYBLOCKS payload */
	uint32		raw_len;		/* uncompressed bytes */
	uint8		flags;			/* SIFT_DAYBLOCK_LZ4 */
	uint8		pad[3];
} SiftScopeDayBlockEntry;

typedef struct SiftScopeYearCell
{
	uint32		key_ord;
	int32		year;
	uint64		cube_off;
	uint32		cube_len;
	uint32		pad;
} SiftScopeYearCell;

typedef struct SiftScopeExclMonthCell
{
	int32		month_id;
	uint32		cube_len;
	uint64		cube_off;
} SiftScopeExclMonthCell;

typedef struct SiftScopeExclKey
{
	uint32		key_ord;
	uint32		all_len;
	uint64		all_off;
	uint16		nyears;
	uint16		nmonths;
	uint32		year_dir_off;
	uint32		month_dir_off;
	uint32		pad;
	uint64		ring_excl_mask[4];	/* bit j set if entry j of ring r is excluded */
} SiftScopeExclKey;

typedef struct SiftScopeExclFooter
{
	uint32		nkeys;
	uint32		nyears;
	uint32		nmonths;
	uint32		ndayblocks;
	uint64		keys_off;
	uint64		years_off;
	uint64		months_off;
	uint64		dayblocks_off;
} SiftScopeExclFooter;

typedef struct SiftScopeEntityMonthHeader
{
	uint32		magic;
	uint32		nentries;
	uint32		nfences;
	uint32		npart_ids;		/* 0 = legacy global entries; >0 = uint64[npart_ids] precedes header */
	uint64		fences_off;
	uint64		entries_off;
	uint64		cubes_off;
} SiftScopeEntityMonthHeader;

typedef struct SiftScopeEntityMonthEntry
{
	int64		entity_id;
	int32		month_id;
	uint32		cube_len;
	uint64		cube_off;
	uint8		is_excl;
	uint8		day_mask_len;	/* 0 = none (legacy/unknown); >0 = SiftEmDayMaskHdr + part_masks at cube_off + cube_len */
	uint8		pad[2];
	uint32		part_slot;		/* 0 = unpartitioned; 1..npart_ids = part_ids[part_slot - 1] */
} SiftScopeEntityMonthEntry;

typedef struct SiftEmDayMaskHdr
{
	uint32		day_mask;		/* bit d (0..30): entity has >= 1 row on day d of month_id */
	uint32		full_meas_mask;	/* bit m: measure m is non-NULL on every day in day_mask */
	uint32		part_meas_mask;	/* bit m: measure m has a distinct non-zero day mask following this header */
	uint32		skip_mask;		/* bit m: measure m saw SIFT_MEAS_ASIDE/skip */
} SiftEmDayMaskHdr;

#define SIFT_ENT_MONTH_MAGIC	0x454D4E32U
#define SIFT_ENT_MONTH_FENCE	256
#define SIFT_ENT_MONTH_MIN_ROWS	64		/* the rows of a full build each entry of the summary must stand for on average, or reading them costs less */

#define SIFT_SCOPE_DIM_NULL		PG_INT64_MIN
#define SIFT_SCOPE_DIM_DICT_NULL	(-1)
#define SIFT_SCOPE_DIM_DICT_UNSEEN	(-2)

typedef struct SiftScopeDimsMetaHdr
{
	uint16		ndims;
	uint16		nrollups;
	uint32		pad;
} SiftScopeDimsMetaHdr;

typedef struct SiftScopeDimDesc
{
	int16		leaf;
	uint8		kind;			/* SiftScopeDimKind */
	uint8		nflag_codes;
	uint32		wide_dict;		/* a single-dimension dictionary, excluded from automatic rollups */
	uint32		flag_codes[3];
	uint32		pad2;
} SiftScopeDimDesc;

#define SIFT_ENT_ROUTE_HAS_PARTS (UINT16_C(1) << 0)
#define SIFT_ENT_ROUTE_MULT      (UINT16_C(1) << 1)
#define SIFT_ENT_ROUTE_EXACT     (UINT16_C(1) << 2)
#define SIFT_ENT_ROUTE_PARTS_MAGIC 0x45525032U

typedef struct SiftEntRoutePartsHdr
{
	uint32		magic;
	uint32		nparts;			/* unique part_gens in table */
	uint32		nentries;		/* (entity_idx, home_idx, part_idx) triples */
	uint32		pad;
} SiftEntRoutePartsHdr;

typedef struct SiftEntRoutePartTriple
{
	uint32		entity_idx;
	uint32		home_idx;
	uint32		part_idx;
} SiftEntRoutePartTriple;

typedef struct SiftScopeStampImage
{
	uint8		raw[24];		/* the byte image of the SiftConnStamp of one journal */
} SiftScopeStampImage;

typedef struct SiftScopePartMapEntry
{
	uint64		part_gen;
	uint32		base_granule_idx;
	uint32		ngranules;
} SiftScopePartMapEntry;

typedef struct SiftScopeMetaHeader
{
	uint32		magic;
	uint16		version;
	uint8		scope_ord;
	uint8		njournals;
	uint32		flags;
	int16		member_leaf;
	int16		time_leaf;
	uint32		nkeys;
	uint32		nl1_nodes;
	uint32		nl0_slices;
	uint32		nparts;
	uint64		total_granules;
	uint64		max_part_gen;
	uint64		schema_hash;
	uint64		meta_epoch;
	SiftScopeStampImage stamps[3];
	uint64		reserved[2];
#ifdef WORDS_BIGENDIAN
	uint32		reserved_tail;
	uint16		topk;
	uint16		dset_filter_meas_p1;
#else
	uint16		dset_filter_meas_p1;
	uint16		topk;			/* 0: adaptive ring depth */
	uint32		reserved_tail;
#endif
} SiftScopeMetaHeader;

typedef struct SiftScopeGranRef
{
	uint32		global_granule_idx;
	uint32		slice_id;
} SiftScopeGranRef;

typedef struct SiftScopeL0SliceEntry
{
	uint32		global_granule_idx;
	uint32		row_count;
	uint32		cube_off;
	uint32		cube_len;
	int64		time_min;
	int64		time_max;
} SiftScopeL0SliceEntry;

typedef struct SiftScopeCubeHeader
{
	uint16		flags;
	uint16		nleaf_aggs;
	uint16		ndims;
	uint16		nrollups;
	uint32		raw_len;
	uint32		comp_len;
	uint64		row_count;
} SiftScopeCubeHeader;

typedef struct SiftScopeMonthCell
{
	int32		month_id;
	uint32		cube_off;
	uint32		cube_len;
} SiftScopeMonthCell;

typedef struct SiftScopeL1Node
{
	uint32		node_id;
	uint32		key_ordinal;
	uint16		nrefs;
	uint16		nmonths;
	uint32		flags;
	int64		member_lo;
	int64		member_hi;
	int64		time_min;
	int64		time_max;
	uint64		row_count;
	uint32		ref_off;
	uint32		ref_len;
	uint32		bloom_off;
	uint32		bloom_len;
	uint32		all_cube_off;
	uint32		all_cube_len;
	uint32		month_dir_off;
	uint32		member_count;
	uint32		day_off;		/* compressed L1 day cubes inside block (0 if none) */
	uint32		day_len;
	uint32		excl_off;		/* compressed L1 excluded cubes inside block (0 if none) */
	uint32		excl_len;
} SiftScopeL1Node;

typedef struct SiftScopeL2Root
{
	int64		scope_key;
	uint64		row_count;
	uint32		member_count;
	uint32		l1_first;
	uint32		l1_count;
	uint32		flags;
	int64		time_min;
	int64		time_max;
	uint32		all_cube_off;
	uint32		all_cube_len;
	uint32		month_dir_off;
	uint16		nmonths;
	uint16		topk_count;		/* the entries of the ring that are set: all it stores */
	uint32		topk_off;
	uint32		monthmap_off;
	uint32		monthmap_len;
	uint32		reserved0;
	uint64		key_epoch;
	uint64		reserved1[2];	/* [0]: SiftScopeL2ExtraTopK; [1] low 32 bits: monthmap_off >> 32 when SIFT_SMETA_OFF64; 104 bytes in all */
} SiftScopeL2Root;

typedef struct __attribute__((packed)) SiftScopeTopKEntry
{
	int64		time_key;
	uint32		loc;			/* (global_granule_idx << SIFT_GRANULE_ROW_BITS) | row_ord */
} SiftScopeTopKEntry;

/* The ring entry of an object of more than SIFT_TOPK_COMPACT_GRANS granules (SIFT_SMETA_TOPK_WIDE) */
typedef struct SiftScopeTopKEntryWide
{
	int64		time_key;
	uint32		global_granule_idx;
	uint16		row_ord;
	uint16		pad;
} SiftScopeTopKEntryWide;

/* Rings 1..3 (SIFT_SMETA_MULTI_TOPK): the order leaves of the extra rings, in SiftScopeMetaHeader.reserved[0] */
typedef struct SiftScopeTopKDesc
{
	uint8		ntopk_rings;	/* 1..SIFT_SCOPE_TOPK_RINGS_CAP; 0 reads as 1 */
	uint8		nulls_last_mask;	/* bit r: ring r is ORDER BY leaf DESC NULLS LAST: it keeps the non-NULL rows only (every ring is; see sift_scope_ring_serves) */
	int16		extra_leaf[3];	/* the order leaf of ring 1..3, -1 for a ring that is not there */
} SiftScopeTopKDesc;

/* The rings of a key beyond the first, in SiftScopeL2Root.reserved1[0] */
typedef struct SiftScopeL2ExtraTopK
{
	uint16		extra_count[3];	/* the entries of ring 1..3 that are set */
	uint16		extra_flags;	/* SIFT_L2X_* */
} SiftScopeL2ExtraTopK;

#define SIFT_L2X_PRESENT(ring)		(1U << ((ring) - 1))
#define SIFT_L2X_PARTIAL(ring)		(1U << (3 + (ring)))

#define SIFT_ENT_ROUTE_MAGIC		0x45525436U
#define SIFT_ENT_ROUTE_VER			1
#define SIFT_ENT_ROUTE_MULTI		(UINT32_C(1) << 31)		/* part_ref: an index into the overflow pool, the entity has several keys */
#define SIFT_ENT_ROUTE_FENCE		256

/* SEC_SCOPE_ENT_ROUTE: for each entity with rows in the entity parts up to max_part_gen, the key its rows are stored under; sorted by entity with a fence every SIFT_ENT_ROUTE_FENCE; an entity stored under several keys points into the overflow pool */
typedef struct SiftEntRouteHeader
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nentities;
	uint32		noverflow;		/* uint32 words in the overflow pool */
	uint32		nhome_keys;
	uint32		nfences;
	uint64		max_part_gen;
} SiftEntRouteHeader;

typedef struct SiftScopeMonthMapHeader
{
	uint32		ngranules;
	uint16		nmonths;
	uint16		pad;
} SiftScopeMonthMapHeader;

typedef struct SiftScopeMonthBucket
{
	int32		month_id;
	uint16		flags;
	uint16		count;
	uint32		data_off;
} SiftScopeMonthBucket;

#define SIFT_GRANULE_STRIDES	((1U << SIFT_GRANULE_ROW_BITS) / SIFT_TSTRIDE_ROWS)

typedef struct SiftScopeSecEntry
{
	uint16		tag;
	uint16		flags;
	uint32		pad;
	uint64		off;
	uint64		len;
} SiftScopeSecEntry;

#define SIFT_OPT_STREAM_MAGIC_DSET	0x53445331U /* "SDS1" */
#define SIFT_OPT_STREAM_MAGIC_GROUP	0x534C4731U /* "SLG1" */
#define SIFT_OPT_DIR_MAGIC			0x534F4432U /* "SOD2" */
#define SIFT_OPT_STREAM_VER			1
#define SIFT_OPT_STREAM_VER_V2		2
#define SIFT_OPT_STREAM_RESTART		256U

typedef struct SiftScopeOptStreamFooter
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nframes;
	uint32		nrestarts;
	uint64		restarts_off;
	uint64		lengths_off;
} SiftScopeOptStreamFooter;

/* Format 2.5 separated opt-stream directory header (SEC_SCOPE_OPT_DIR, 0x0424) */
typedef struct SiftScopeOptDirHdr
{
	uint32		magic;			/* SIFT_OPT_DIR_MAGIC */
	uint16		version;		/* SIFT_OPT_STREAM_VER_V2 */
	uint16		flags;
	SiftScopeOptStreamFooter dset;
	SiftScopeOptStreamFooter group;
} SiftScopeOptDirHdr;

#define SIFT_SCOPE_DELTA_MAGIC		0x53444A31U /* "SDJ1" */
#define SIFT_SCOPE_DELTA_VER		1
#define SIFT_SCOPE_DJ_LZ4			(UINT16_C(1) << 0)
#define SIFT_SCOPE_DJ_ZSTD			(UINT16_C(1) << 1)

/* Format 2.5 persistent O(delta) journal header (SEC_SCOPE_DELTA_JOURNAL, 0x0426) */
typedef struct ScopeDeltaJournalHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint64		base_part_gen;
	uint32		base_header_blk;
	uint32		base_nbytes;
	uint32		nkeys;
	uint32		raw_len;
	uint32		comp_len;
	uint32		crc32c;
	uint64		total_delta_bytes;
	uint64		reserved[2];
} ScopeDeltaJournalHdr;

typedef struct SiftScopeTrailer
{
	uint32		magic;
	uint32		nsec;
	uint64		dir_off;
} SiftScopeTrailer;

StaticAssertDecl(sizeof(SiftScopePartMapEntry) == 16, "SiftScopePartMapEntry size");
StaticAssertDecl(sizeof(SiftScopeStampImage) * 3 == 72, "stamps size");
StaticAssertDecl(sizeof(SiftScopeMetaHeader) == 160, "SiftScopeMetaHeader size");
StaticAssertDecl(sizeof(SiftScopeGranRef) == 8, "SiftScopeGranRef size");
StaticAssertDecl(sizeof(SiftScopeL0SliceEntry) == 32, "SiftScopeL0SliceEntry size");
StaticAssertDecl(sizeof(SiftScopeCubeHeader) == 24, "SiftScopeCubeHeader size");
StaticAssertDecl(sizeof(SiftScopeMonthCell) == 12, "SiftScopeMonthCell size");
StaticAssertDecl(sizeof(SiftScopeL1Node) == 104, "SiftScopeL1Node size");
StaticAssertDecl(sizeof(SiftScopeL2Root) == 104, "SiftScopeL2Root size");
StaticAssertDecl(sizeof(SiftScopeTopKEntry) == 12, "SiftScopeTopKEntry size");
StaticAssertDecl(sizeof(SiftScopeTopKEntry) * SIFT_SCOPE_TOPK_CAP == 768, "the ring is 768 bytes");
StaticAssertDecl(sizeof(SiftScopeTopKEntryWide) == 16, "SiftScopeTopKEntryWide size");
StaticAssertDecl(sizeof(SiftScopeTopKEntryWide) * SIFT_SCOPE_TOPK_CAP == 1024, "the wide ring is 1024 bytes");
StaticAssertDecl(SEC_SCOPE_KEYDIR - SEC_SCOPE_HDR == 7 && SEC_SCOPE_HDR == 0x0401, "the scope sections are 0x0401..0x0408");
StaticAssertDecl(sizeof(SiftScopeTopKDesc) == sizeof(((SiftScopeMetaHeader *) 0)->reserved[0]), "SiftScopeTopKDesc fills reserved[0]");
StaticAssertDecl(sizeof(SiftScopeL2ExtraTopK) == sizeof(((SiftScopeL2Root *) 0)->reserved1[0]), "SiftScopeL2ExtraTopK fills reserved1[0]");
StaticAssertDecl(sizeof(SiftEntRouteHeader) == 32, "SiftEntRouteHeader size");
StaticAssertDecl(SEC_SCOPE_ENT_ROUTE == SEC_SCOPE_KEYDIR + 1, "the route follows the key directory");
StaticAssertDecl(sizeof(SiftScopeMonthMapHeader) == 8, "SiftScopeMonthMapHeader size");
StaticAssertDecl(sizeof(SiftScopeMonthBucket) == 12, "SiftScopeMonthBucket size");
StaticAssertDecl(sizeof(SiftScopeDayBlockEntry) == 32, "SiftScopeDayBlockEntry size");
StaticAssertDecl(sizeof(SiftScopeYearCell) == 24, "SiftScopeYearCell size");
StaticAssertDecl(sizeof(SiftScopeExclMonthCell) == 16, "SiftScopeExclMonthCell size");
StaticAssertDecl(sizeof(SiftScopeExclKey) == 64, "SiftScopeExclKey size");
StaticAssertDecl(sizeof(SiftScopeExclFooter) == 48, "SiftScopeExclFooter size");
StaticAssertDecl(sizeof(SiftScopeEntityMonthHeader) == 40, "SiftScopeEntityMonthHeader size");
StaticAssertDecl(sizeof(SiftScopeEntityMonthEntry) == 32, "SiftScopeEntityMonthEntry size");
StaticAssertDecl(sizeof(SiftEmDayMaskHdr) == 16, "SiftEmDayMaskHdr size");
StaticAssertDecl(sizeof(SiftScopeDimsMetaHdr) == 8, "SiftScopeDimsMetaHdr size");
StaticAssertDecl(sizeof(SiftScopeDimDesc) == 24, "SiftScopeDimDesc size");
StaticAssertDecl(sizeof(SiftScopePartContribHdr) == 16, "SiftScopePartContribHdr size");
StaticAssertDecl(sizeof(SiftScopePartContribEntry) == 24, "SiftScopePartContribEntry size");
StaticAssertDecl(sizeof(SiftScopePartContribBlobHdr) == 24, "SiftScopePartContribBlobHdr size");
StaticAssertDecl(sizeof(SiftScopePartContribBounds) == 24, "SiftScopePartContribBounds size");
StaticAssertDecl(sizeof(ScopeRootV3) == 64, "ScopeRootV3 size");
StaticAssertDecl(offsetof(ScopeRootV3, magic) == 0, "ScopeRootV3.magic at offset 0");
StaticAssertDecl(offsetof(ScopeRootV3, version) == 4, "ScopeRootV3.version at offset 4");
StaticAssertDecl(offsetof(ScopeRootV3, owner_gen) == 8, "ScopeRootV3.owner_gen at offset 8");
StaticAssertDecl(offsetof(ScopeRootV3, crc32c) == 56, "ScopeRootV3.crc32c at offset 56");
StaticAssertDecl(sizeof(ScopePartitionV3) == 40, "ScopePartitionV3 size");
StaticAssertDecl(offsetof(ScopePartitionV3, key_directory_off) == 24, "ScopePartitionV3.key_directory_off at offset 24");
StaticAssertDecl(sizeof(ScopeGenerationRunV3) == 24, "ScopeGenerationRunV3 size");
StaticAssertDecl(sizeof(ScopeStreamV3) == 32, "ScopeStreamV3 size");
StaticAssertDecl(offsetof(ScopeStreamV3, crc32c) == 24, "ScopeStreamV3.crc32c at offset 24");
StaticAssertDecl(sizeof(ScopeKeyPartRouteHdr) == 32, "ScopeKeyPartRouteHdr size");
StaticAssertDecl(offsetof(ScopeKeyPartRouteHdr, entries_off) == 16, "ScopeKeyPartRouteHdr.entries_off at offset 16");
StaticAssertDecl(sizeof(ScopeKeyPartEntry) == 24, "ScopeKeyPartEntry size");
StaticAssertDecl(sizeof(SiftScopeSecEntry) == 24, "SiftScopeSecEntry size");
StaticAssertDecl(offsetof(SiftScopeSecEntry, off) == 8, "SiftScopeSecEntry.off at offset 8");
StaticAssertDecl(offsetof(SiftScopeSecEntry, len) == 16, "SiftScopeSecEntry.len at offset 16");
StaticAssertDecl(sizeof(SiftScopeTrailer) == 16, "SiftScopeTrailer size");
StaticAssertDecl(offsetof(SiftScopeTrailer, magic) == 0, "SiftScopeTrailer.magic at offset 0");
StaticAssertDecl(offsetof(SiftScopeTrailer, dir_off) == 8, "SiftScopeTrailer.dir_off at offset 8");
StaticAssertDecl(sizeof(SiftScopeOptStreamFooter) == 32, "SiftScopeOptStreamFooter size");
StaticAssertDecl(offsetof(SiftScopeOptStreamFooter, magic) == 0, "SiftScopeOptStreamFooter.magic at offset 0");
StaticAssertDecl(offsetof(SiftScopeOptStreamFooter, restarts_off) == 16, "SiftScopeOptStreamFooter.restarts_off at offset 16");
StaticAssertDecl(sizeof(SiftScopeOptDirHdr) == 72, "SiftScopeOptDirHdr size");
StaticAssertDecl(offsetof(SiftScopeOptDirHdr, dset) == 8, "SiftScopeOptDirHdr.dset at offset 8");
StaticAssertDecl(offsetof(SiftScopeOptDirHdr, group) == 40, "SiftScopeOptDirHdr.group at offset 40");
StaticAssertDecl(sizeof(ScopeDeltaJournalHdr) == 64, "ScopeDeltaJournalHdr size");
StaticAssertDecl(offsetof(ScopeDeltaJournalHdr, base_part_gen) == 8, "ScopeDeltaJournalHdr.base_part_gen at offset 8");
StaticAssertDecl(offsetof(ScopeDeltaJournalHdr, total_delta_bytes) == 40, "ScopeDeltaJournalHdr.total_delta_bytes at offset 40");
StaticAssertDecl(sizeof(SiftPairCkptV2Hdr) == 48, "SiftPairCkptV2Hdr size");
StaticAssertDecl(offsetof(SiftPairCkptV2Hdr, magic) == 0, "SiftPairCkptV2Hdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftPairCkptV2Hdr, blocks_off) == 32, "SiftPairCkptV2Hdr.blocks_off at offset 32");
StaticAssertDecl(sizeof(SiftPairBlockV2) == 24, "SiftPairBlockV2 size");
StaticAssertDecl(sizeof(SiftMemberPostHdr) == 40, "SiftMemberPostHdr size");
StaticAssertDecl(offsetof(SiftMemberPostHdr, magic) == 0, "SiftMemberPostHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftMemberPostHdr, parts_off) == 16, "SiftMemberPostHdr.parts_off at offset 16");
StaticAssertDecl(sizeof(SiftMemberPostPart) == 56, "SiftMemberPostPart size");
StaticAssertDecl(sizeof(SiftMemberPostBlock) == 24, "SiftMemberPostBlock size");

#endif							/* SIFT_COL_CUBE_RECORD_H */
