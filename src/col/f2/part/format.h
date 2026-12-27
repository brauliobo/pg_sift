#ifndef SIFT_PART_FORMAT_H
#define SIFT_PART_FORMAT_H

#include "core/host.h"
#include "core/bounds.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/manifest.h"
#include "core/span.h"

/* Section directory entry flags (SiftSecDirEntry.flags) */
#define SIFT_SEC_FLAG_REQUIRED		(UINT16_C(1) << 0)	/* a reader that does not know the tag refuses the part */
#define SIFT_SEC_FLAG_INLINE		(UINT16_C(1) << 1)
#define SIFT_SEC_FLAG_COMPRESSED	(UINT16_C(1) << 2)
#define SIFT_SEC_FLAG_NO_CRC		(UINT16_C(1) << 3)	/* self-checksummed payload (SEC_GRANULES only) */
#define SIFT_SEC_FLAG_BLOCKED		(UINT16_C(1) << 4)	/* Format 2.4 64 KiB independently compressed per-block-CRC32C section */
#define SIFT_SEC_FLAG_KNOWN_MASK	(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE | SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_BLOCKED)

#define SIFT_SEC_FLAGS_BASE			(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE)
#define SIFT_SEC_FLAGS_COMP			(SIFT_SEC_FLAGS_BASE | SIFT_SEC_FLAG_COMPRESSED)
#define SIFT_SEC_FLAGS_BLOCKED		(SIFT_SEC_FLAGS_COMP | SIFT_SEC_FLAG_BLOCKED)
#define SIFT_SEC_FLAGS_SELF_CRC		(SIFT_SEC_FLAGS_BASE | SIFT_SEC_FLAG_NO_CRC)

/* Permitted section compression codecs (bitmask matching SIFT_CC_ALG_LZ4=1, SIFT_CC_ALG_ZSTD=2) */
#define SIFT_SEC_CODEC_NONE			UINT8_C(0)
#define SIFT_SEC_CODEC_LZ4			(UINT8_C(1) << 1)
#define SIFT_SEC_CODEC_ZSTD			(UINT8_C(1) << 2)
#define SIFT_SEC_CODEC_ALL			(SIFT_SEC_CODEC_LZ4 | SIFT_SEC_CODEC_ZSTD)

typedef struct SiftSectionWireSpec
{
	uint16		tag;
	uint16		allowed_flags;
	uint16		min_ver;		/* 0 = unversioned / struct array */
	uint16		max_ver;
	uint8		allowed_codecs;
} SiftSectionWireSpec;

/*
 * Single authoritative section wire registry shared by enum SiftSectionTag,
 * sift_section_known(), section compression, and part header validation.
 * Retired/reserved tags (0x020A, 0x0301, 0x0302, 0x0303, 0x0304) are intentionally omitted.
 *
 * Columns: (name, tag, allowed_flags, min_ver, max_ver, allowed_codecs)
 */
#define SIFT_SECTION_REGISTRY(X) \
	X(SEC_SCHEMA, 0x0001, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULE_DIR, 0x0002, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULES, 0x0003, SIFT_SEC_FLAGS_SELF_CRC, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_DICTS, 0x0004, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_VERS, 0x0100, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_TID_INDEX, 0x0101, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_DELVEC, 0x0102, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_TID_HASH, 0x0103, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_ROW_PACK, 0x0104, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_TID_OFFSETS, 0x0105, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULE_TSTRIDE, 0x0110, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_VARIANT_EXC, 0x0111, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_WIDE_STREAMS, 0x0112, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_DYN_JSONB, 0x0113, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_ZONES, 0x0200, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG, 0x0201, SIFT_SEC_FLAGS_BLOCKED, 2, 8, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_SUPER, 0x0202, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_ROLLUP, 0x0203, SIFT_SEC_FLAGS_BLOCKED, 2, 8, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_EXCEPT, 0x0204, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SETS, 0x0205, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_HLL, 0x0206, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_KTAB, 0x0207, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_RUNS, 0x0208, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_POINT, 0x0209, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_SKIP_INDEX, 0x020B, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_KLL, 0x020C, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_KEY_MARKS, 0x020D, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_COL_STATS, 0x020E, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_RANGE_ZONES, 0x020F, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_DERIVED_LIST, 0x0210, SIFT_SEC_FLAGS_BLOCKED, 1, 2, SIFT_SEC_CODEC_ALL) \
	X(SEC_JOIN_SOURCE_GENS, 0x0211, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_COMPACT_SOURCE_GENS, 0x0212, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_GRANULE_SOURCE_GENS, 0x0213, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_COMPACT_LINEAGE, 0x0214, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_CD_STAMPS, 0x0215, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_AGG_TOTALS, 0x0216, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_UNIQUE_FILTER, 0x0217, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_TRANSFORM_EVENT, 0x0218, SIFT_SEC_FLAGS_COMP, 1, 1, SIFT_SEC_CODEC_ALL) \
	X(SEC_TRANSFORM_CORRECTIONS, 0x0219, SIFT_SEC_FLAGS_COMP, 1, 1, SIFT_SEC_CODEC_ALL) \
	X(SEC_GRANULE_STATE, 0x021A, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_LOOKUP_DEPS, 0x021B, SIFT_SEC_FLAGS_BLOCKED, 1, 2, SIFT_SEC_CODEC_ALL) \
	X(SEC_LOOKUP_RAW_CUBE, 0x021C, SIFT_SEC_FLAGS_BLOCKED, 0, 0, SIFT_SEC_CODEC_ALL) \
	X(SEC_MERGEABLE_STATS, 0x021D, SIFT_SEC_FLAGS_COMP, 0, 0, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_FAMILY_META, 0x021E, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_COND_STREAMS, 0x021F, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_PREAGG_CONTRIB, 0x0220, SIFT_SEC_FLAGS_COMP, 0, 0, SIFT_SEC_CODEC_ALL) \
	X(SEC_PREAGG_CELL_COUNTS, 0x0221, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_LOOKUP_ROUTE, 0x0222, SIFT_SEC_FLAGS_COMP, 1, 2, SIFT_SEC_CODEC_ALL) \
	X(SEC_TIME_DAYMASK, 0x0223, SIFT_SEC_FLAGS_BASE, 1, 1, SIFT_SEC_CODEC_NONE) \
	X(SEC_LEAF_STATS, 0x0300, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCHEMA_DEFAULTS, 0x0305, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_HDR, 0x0401, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_DICT, 0x0402, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_L0_SLICE, 0x0403, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_L1, 0x0404, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_TOPK, 0x0405, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MONTHMAP, 0x0406, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_L2, 0x0407, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_KEYDIR, 0x0408, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_ENT_ROUTE, 0x0409, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MAP_MEAS, 0x040A, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MEMBER_KEYS, 0x040B, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_ROOT, 0x0413, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_CHUNK, 0x0414, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_DIR, 0x0415, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_CHUNK, 0x0416, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_EM, 0x0417, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_COW_MM, 0x0418, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_LINEAGE, 0x0419, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_OWNER, 0x041A, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_CONTRIB, 0x041B, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_DIR, 0x041C, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PART_CUBES, 0x041D, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_DSET_STREAMS, 0x041E, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_PAIR_CKPT_V2, 0x041F, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_MEMBER_POSTINGS, 0x0420, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_LAZY_GROUPS, 0x0421, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_KEY_PART_ROUTE, 0x0422, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_ABSORBED, 0x0423, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_OPT_DIR, 0x0424, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_LIST_CUBE, 0x0425, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE) \
	X(SEC_SCOPE_DELTA_JOURNAL, 0x0426, SIFT_SEC_FLAGS_BASE, 0, 0, SIFT_SEC_CODEC_NONE)

typedef enum SiftSectionTag
{
#define SIFT_SEC_TAG_ENUM(name, val, fl, minv, maxv, codecs) name = (val),
	SIFT_SECTION_REGISTRY(SIFT_SEC_TAG_ENUM)
#undef SIFT_SEC_TAG_ENUM
} SiftSectionTag;

static inline bool
sift_section_wire_spec(uint16 tag, SiftSectionWireSpec *out)
{
	switch (tag)
	{
#define SIFT_SEC_SPEC_CASE(name, val, fl, minv, maxv, codecs) \
		case name: \
			if (out != NULL) \
				*out = (SiftSectionWireSpec) {(val), (fl), (minv), (maxv), (codecs)}; \
			return true;
		SIFT_SECTION_REGISTRY(SIFT_SEC_SPEC_CASE)
#undef SIFT_SEC_SPEC_CASE
		default:
			return false;
	}
}

static inline bool
sift_section_allows_compress(uint16 tag)
{
	SiftSectionWireSpec spec;

	return sift_section_wire_spec(tag, &spec) && (spec.allowed_flags & SIFT_SEC_FLAG_COMPRESSED) != 0;
}

static inline bool
sift_section_allows_no_crc(uint16 tag)
{
	SiftSectionWireSpec spec;

	return sift_section_wire_spec(tag, &spec) && (spec.allowed_flags & SIFT_SEC_FLAG_NO_CRC) != 0;
}

static inline bool
sift_section_flags_allowed(uint16 tag, uint16 flags)
{
	SiftSectionWireSpec spec;

	if ((flags & ~SIFT_SEC_FLAG_KNOWN_MASK) != 0)
		return false;
	if (!sift_section_wire_spec(tag, &spec))
		return (flags & ~(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE)) == 0;
	if ((flags & ~spec.allowed_flags) != 0)
		return false;
	if ((flags & SIFT_SEC_FLAG_COMPRESSED) && (flags & (SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_BLOCKED)))
		return false;
	return true;
}

typedef struct SiftSecDirEntry
{
	uint16		tag;			/* SiftSectionTag */
	uint16		flags;
	uint32		crc32c;			/* of the payload; 0 with SIFT_SEC_FLAG_NO_CRC */
	uint64		off;			/* in the stream (in the payload of the header page with SIFT_SEC_FLAG_INLINE) */
	uint64		len;
} SiftSecDirEntry;

StaticAssertDecl(sizeof(SiftSecDirEntry) == 24, "SiftSecDirEntry must be 24 bytes");
StaticAssertDecl(offsetof(SiftSecDirEntry, tag) == 0, "SiftSecDirEntry.tag at offset 0");
StaticAssertDecl(offsetof(SiftSecDirEntry, flags) == 2, "SiftSecDirEntry.flags at offset 2");
StaticAssertDecl(offsetof(SiftSecDirEntry, crc32c) == 4, "SiftSecDirEntry.crc32c at offset 4");
StaticAssertDecl(offsetof(SiftSecDirEntry, off) == 8, "SiftSecDirEntry.off at offset 8");
StaticAssertDecl(offsetof(SiftSecDirEntry, len) == 16, "SiftSecDirEntry.len at offset 16");

typedef struct SiftSecBlockHdr
{
	uint32		magic;
	uint16		version;
	uint16		alg;
	uint32		block_size;
	uint32		nblocks;
	uint64		raw_len;
	uint32		dir_crc32c;
	uint32		reserved;
} SiftSecBlockHdr;

StaticAssertDecl(sizeof(SiftSecBlockHdr) == 32, "SiftSecBlockHdr must be 32 bytes");

typedef struct SiftSecBlockDesc
{
	uint64		off;			/* byte offset from start of section payload */
	uint32		comp_len;
	uint32		raw_len;
	uint32		crc32c;			/* CRC32C of stored block bytes */
	uint16		alg;			/* SIFT_CC_ALG_NONE, SIFT_CC_ALG_LZ4, or SIFT_CC_ALG_ZSTD */
	uint16		flags;
} SiftSecBlockDesc;

StaticAssertDecl(sizeof(SiftSecBlockDesc) == 24, "SiftSecBlockDesc must be 24 bytes");

#define SIFT_PART_FLAG_UNFROZEN	(UINT32_C(1) << 0)	/* some inserter is not frozen: SEC_VERS holds the transactions of the granules that are not of one transaction and command */
#define SIFT_PART_FLAG_SCOPE	(UINT32_C(1) << 1)
#define SIFT_PART_FLAG_L0_MICRO	(UINT32_C(1) << 4)	/* level 0 only */
#define SIFT_PART_FLAG_BUILT	SIFT_PART_FLAG_L0_MICRO	/* level 1 and up: written whole by CREATE INDEX, a compaction does not merge it with its neighbours by count */
#define SIFT_PART_FLAG_TIME_HOT	(UINT32_C(1) << 5)	/* output of the hot side of a compaction: every row of it is newer than the hot watermark */
#define SIFT_PART_FLAG_TIME_COLD (UINT32_C(1) << 6)	/* output of the cold side: the rows older than the watermark (late arrivals, history) */
#define SIFT_PART_FLAG_HAS_TIME0 (UINT32_C(1) << 7)	/* SiftPartDesc.time_min[0] and time_max[0] are valid */
#define SIFT_PART_FLAG_HAS_TIME1 (UINT32_C(1) << 8)	/* SiftPartDesc.time_min[1] and time_max[1] are valid */
#define SIFT_PART_FLAG_HAS_TIME(slot) ((slot) == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1)
/* Of the descriptor in the manifest only (the header of a part is immutable): sift_part_try_seal sets them without rewriting a page of the part */
#define SIFT_PART_FLAG_ALL_VISIBLE (UINT32_C(1) << 9)	/* every inserter of the part is frozen or known committed: that it is older than a snapshot says it is there for it */
#define SIFT_PART_FLAG_DV_SETTLED (UINT32_C(1) << 10)	/* every deleter of the deletion vector is committed (SIFT_DV_FLAG_ALL_SETTLED): its rows are dead for the snapshots past dv_max_xid */
#define SIFT_PART_FLAG_PACKED_SLOT (UINT32_C(1) << 11)	/* of the descriptor only: the part is a slot of a SIFT_PT_PACKED_PART page, the slot index in bits 12..15 */
#define SIFT_PART_PACK_SLOT_SHIFT 12
#define SIFT_PART_PACK_SLOT_MASK (UINT32_C(0xF) << SIFT_PART_PACK_SLOT_SHIFT)
StaticAssertDecl((SIFT_PART_FLAG_PACKED_SLOT | SIFT_PART_PACK_SLOT_MASK) <= PG_UINT16_MAX, "SiftPartDesc.flags bits must fit uint16");

typedef struct SiftPartHeaderData
{
	uint32		magic;
	uint16		version;
	uint16		nsec;
	uint32		crc32c;
	uint32		flags;

	uint64		part_gen;
	uint32		part_id;
	uint16		level;
	uint16		ncols;

	uint64		nrows;
	uint64		stream_bytes;
	uint32		ngranules;
	uint32		granule_rows;

	FullTransactionId min_xid;
	FullTransactionId max_xid;

	uint32		total_extents;
	uint32		ninline_extents;
	BlockNumber extlist_blk;
	uint32		inline_meta_off;
	uint32		inline_meta_len;
	uint32		secdir_off;
	uint32		extents_off;
	uint32		fmt21_flags;	/* Format 2.1 per-part capability bits (SIFT_PART_F21_*); 0 in Format 2.0 parts */
} SiftPartHeaderData;

StaticAssertDecl(sizeof(SiftPartHeaderData) == 104, "SiftPartHeaderData must be 104 bytes");
StaticAssertDecl(offsetof(SiftPartHeaderData, magic) == 0, "SiftPartHeaderData.magic at offset 0");
StaticAssertDecl(offsetof(SiftPartHeaderData, version) == 4, "SiftPartHeaderData.version at offset 4");
StaticAssertDecl(offsetof(SiftPartHeaderData, crc32c) == 8, "SiftPartHeaderData.crc32c at offset 8");
StaticAssertDecl(offsetof(SiftPartHeaderData, part_gen) == 16, "SiftPartHeaderData.part_gen at offset 16");
StaticAssertDecl(offsetof(SiftPartHeaderData, fmt21_flags) == 100, "SiftPartHeaderData.fmt21_flags at offset 100");

/* Bytes [off, off + n) of a section whose payload is not in memory, written to out; called in ascending order, each byte once */
typedef void (*SiftSecFill) (void *arg, uint64 off, uint64 n, char *out);

/*
 * What a writer gives for a section: the payload, and whether it goes in the header page. A section that is large and made of what is already stored (the granules of parts that are joined) is
 * given as fill. The writer fills the header for a single-page part or fills one data page at a time, computing the checksum as it writes.
 */
typedef struct SiftSecInput
{
	uint16		tag;
	uint16		flags;			/* REQUIRED, COMPRESSED, NO_CRC */
	const void *data;
	uint64		len;
	bool		inline_in_header;
	SiftSecFill fill;
	void	   *fill_arg;
} SiftSecInput;

typedef struct SiftPartAdmission
{
	uint64		started;
	bool		(*before_write) (Relation rel, uint64 bytes, void *arg);
	void	   *arg;
} SiftPartAdmission;

typedef struct SiftPartWriteOut
{
	uint32		total_extents;
	uint32		extlist_pages;
	uint64		data_pages;
} SiftPartWriteOut;

typedef struct SiftPartIn
{
	uint32		part_id;
	uint64		part_gen;
	uint16		level;
	uint16		ncols;
	uint32		flags;
	uint64		nrows;
	uint32		ngranules;
	uint32		granule_rows;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	const SiftSecInput *sections;
	int			nsections;
	int			inline_extent_cap;	/* the extents kept in the header page; < 0: as many as fit */
	uint32		max_extent_blocks;	/* the most blocks one extent of the stream takes; 0: the largest class */
	bool		bulk_tail;		/* the pages of the stream past the end of the file are written with smgr_bulk_write (core/ffi.h): a part that is written once, whole, by one backend */
	uint32		fmt21_flags;	/* Format 2.1 per-part capability bits (SIFT_PART_F21_*); 0 for default */
	const SiftPartAdmission *admission;
	bool		compress_sections;
	SiftPartWriteOut *write_out;
} SiftPartIn;

/* Sets SIFT_PART_DESC_EXACT_MASK and variant_exact_mask from SEC_VARIANT_EXC entries */
static inline void
sift_part_desc_set_exact_mask(SiftPartDesc *d, const void *exc_data, uint64 exc_len, bool has_exc)
{
	uint64		mask = UINT64_MAX;

	sift_phase_visit(sift_resource_id(col_wire_build, exact_mask_visits, count));

	if (!has_exc)
	{
		d->variant_exact_mask = mask;
		d->section_flags |= SIFT_PART_DESC_EXACT_MASK;
		return;
	}
	d->section_flags |= SIFT_PART_DESC_VARIANT_EXC;
	if (exc_data == NULL || exc_len % 16 != 0)
	{
		d->section_flags &= ~SIFT_PART_DESC_EXACT_MASK;
		d->variant_exact_mask = 0;
		return;
	}
	for (uint64 off = 0; off < exc_len; off += 16)
	{
		uint16		col;

		memcpy(&col, (const char *) exc_data + off + 4, sizeof(col));
		if (col < 64)
			mask &= ~(UINT64_C(1) << col);
	}
	d->variant_exact_mask = mask;
	d->section_flags |= SIFT_PART_DESC_EXACT_MASK;
}

/*
 * The next parts this backend writes take the blocks of their streams from these extents first (the allocator gives the rest): what moves a part to blocks below its own, which it asked
 * sift_fsm_alloc_below for. sift_part_release_preferred gives back what the writes did not use.
 */
extern void sift_part_prefer_extents(Relation rel, const SiftExtent *ext, int n);
extern void sift_part_release_preferred(Relation rel);

/* One block of the preferred extents for a page of the manifest; false when none is preferred (the allocator is then asked) */
extern bool sift_part_take_preferred_page(Relation rel, BlockNumber *blk);

/* Writes the stream, the extent list and the header page of a part; fills in the descriptor of everything but the sort key range and returns the header block in it */
extern SiftPartDesc sift_part_write(Relation rel, const SiftPartIn *in);

#define SIFT_PACKED_MAX_SLOTS		16

/* A part under the floor is merged with another one under it: the compaction merges small parts once SIFT_COMPACT_SMALL_MIN are there */
#define SIFT_COMPACT_FLOOR_BYTES	(256 * 1024)
#define SIFT_COMPACT_SMALL_MIN		2
StaticAssertDecl(SIFT_COMPACT_SMALL_MIN <= SIFT_PARTENTRY_SMALL_L1_MAX, "the manifest summary counts enough small L1 parts");

typedef struct SiftPackedSlot
{
	uint64		part_gen;
	uint32		part_id;
	uint16		off;			/* from SiftPageGetData(page), MAXALIGNed */
	uint16		len;
} SiftPackedSlot;

typedef struct SiftPackedPageData
{
	uint32		magic;
	uint16		version;
	uint16		nslots;
	uint32		crc32c;			/* at SIFT_PAGE_CRC_OFF */
	uint16		used_end;
	uint16		reserved;
	SiftPackedSlot slots[SIFT_PACKED_MAX_SLOTS];
} SiftPackedPageData;

StaticAssertDecl(sizeof(SiftPackedSlot) == 16, "SiftPackedSlot must be 16 bytes");
StaticAssertDecl(offsetof(SiftPackedPageData, crc32c) == SIFT_PAGE_CRC_OFF, "SiftPackedPageData.crc32c must sit at SIFT_PAGE_CRC_OFF");
StaticAssertDecl(sizeof(SiftPackedPageData) == 272, "SiftPackedPageData must be 272 bytes");

typedef struct SiftPartReadPage
{
	const struct SiftPart *part;
	BlockNumber block;
	char		data[BLCKSZ];
} SiftPartReadPage;

/* An opened part: the header, the table of sections, the extents (inline and indirect) and where each page of the stream starts */
typedef struct SiftPart
{
	SiftPartHeaderData hdr;
	struct SiftF2PartPin *pin;
	SiftSecDirEntry *secdir;
	SiftExtent *extents;
	uint64	   *pagestart;		/* the first page of the stream in each extent */
	BlockNumber header_blk;
	BlockNumber *extlist_pages;
	int			nextlist_pages;
	char	   *inline_payload;	/* the payload area of the header page (the bytes of the slot of a packed part), for the sections kept in it */
	uint32		inline_len;		/* the bytes of inline_payload in use */
	bool		is_packed;
	uint8		pack_slot;
	struct SiftTierRemote *remote;	/* a part in object storage (SIFT_PART_EXT_REMOTE): the stream is read from the object; there are no extents */
	struct SiftWidePart *wide;		/* Format 2.1 wide column-stream direct part (SIFT_PART_F21_WIDE): per-column files, zero data extents */
	struct SiftPartDicts *dicts;	/* SEC_DICTS directory and loaded entries */
	void	   *key_marks;		/* SEC_KEY_MARKS opened (col/f2/marks.c), once key_marks_read; NULL: the part has none */
	bool		key_marks_read;
	bool		read_uncached;
	struct PartAux *aux;
	SiftPartReadPage *read_page;
	uint8		read_page_mask;
	struct SiftSecDecoded *decoded;
	void	  **zone_cache;			/* cached SEC_ZONES slices per physical column, in part's MemoryContext */
	SiftIoMode	io_mode;		/* how the reads that span pages are streamed: SIFT_IOS_FULL_SEQ unless the opener (a compaction) says otherwise */
} SiftPart;

static inline void
sift_part_set_read_page(SiftPart *part, SiftPartReadPage *rp, uint8 mask)
{
	part->read_page = rp;
	part->read_page_mask = rp != NULL ? mask : 0;
}

/* Reads and checks the header page of a part and its extent list; ERROR for a section the build does not know that is marked required */
extern SiftPart *sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id);

/* The part sift_part_write would write, kept in memory and written nowhere (a standby makes the part of a micro-slab so, for the statement that reads it); d gets what sift_part_write fills, with no header block */
extern SiftPart *sift_part_in_memory(Relation rel, const SiftPartIn *in, SiftPartDesc *d);

/* The same for a part named by its descriptor: a packed part finds its slot by the index the flags hold, a part in object storage (SIFT_PART_EXT_REMOTE) is opened from its object */
extern SiftPart *sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id);

/* A part in object storage (col/f2/tier/host.c): the image of its header page and the reader of its stream; ERROR when the object cannot be had; the bytes [off, off + len) of the stream */
struct SiftByteRange;
extern void sift_tier_host_open(Relation rel, const SiftPartDesc *d, char **image, uint32 *image_len, struct SiftTierRemote **remote);
extern void sift_tier_host_read(Relation rel, struct SiftTierRemote *remote, uint64 off, uint64 len, void *dst);

extern char *sift_pack_read(Relation rel, const SiftPackedSlot *slot, const char *bytes, uint32 *len);

/* The block of page p of the stream of an opened part */
extern BlockNumber sift_part_page_block(const SiftPart *part, uint64 page);
extern const SiftSecDirEntry *sift_part_section(const SiftPart *part, uint16 tag);

/* The payload of a section (a copy; its checksum is verified unless NO_CRC); NULL when the part has none */
extern void *sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len);

/* len bytes of the stream from byte off: through a stream of the blocks when they span pages (core/io_stream.h) */
extern void sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst);

/* Logical length, after validating and decoding a compressed section. */
extern uint64 sift_part_section_length(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec);

/* A slice in logical section coordinates. Uncompressed slices do not checksum the rest of the section. */
extern void sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst);

/* Bytes of the stream and where they go in the buffer the caller gives */
typedef struct SiftByteRange
{
	uint64		off;
	uint32		len;
	uint32		dst_off;
} SiftByteRange;

/* The ranges read together: every block they touch is read once, by one stream, and each range copied from it into dst_base + dst_off */
extern void sift_part_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode);

/* The blocks the part owns, for the release of a dropped part: header page, extent-list pages and the extents of the stream (none for a packed part or a part in object storage) */
extern SiftExtent *sift_part_blocks(const SiftPart *part, int *n);

/* A huge-allocation byte buffer for sections and wide granules that can exceed the 1 GiB StringInfo limit */
typedef struct SiftPartBuf
{
	char	   *data;
	uint64		len;
	uint64		cap;
} SiftPartBuf;

static inline void
sift_part_buf_reserve(SiftPartBuf *b, uint64 extra)
{
	if (b->len + extra > b->cap)
	{
		/* Power-of-2 growth up to 1 MiB keeps AllocSet freelists and glibc chunks aligned; 1.5x above avoids 2x jumps at multi-GiB */
		uint64		grown = b->cap <= (UINT64CONST(1) << 20) ? Max(b->cap * 2, UINT64CONST(1024)) :
			(b->cap > UINT64_MAX - b->cap / 2 ? UINT64_MAX : b->cap + b->cap / 2);

		b->cap = Max(grown, b->len + extra);
		/* check-memory: allow a part section or wide granule built across 1 GiB */
		b->data = b->data != NULL ? repalloc_huge(b->data, b->cap) : MemoryContextAllocHuge(CurrentMemoryContext, b->cap);
	}
}

static inline void
sift_part_buf_append(SiftPartBuf *b, const void *src, uint64 n)
{
	if (n == 0)
		return;
	sift_part_buf_reserve(b, n);
	memcpy(b->data + b->len, src, n);
	b->len += n;
}

static inline void
sift_part_buf_zero(SiftPartBuf *b, uint64 n)
{
	if (n == 0)
		return;
	sift_part_buf_reserve(b, n);
	memset(b->data + b->len, 0, n);
	b->len += n;
}

static inline void
sift_part_buf_pad8(SiftPartBuf *b)
{
	uint32		pad = (8 - (uint32) (b->len & 7)) & 7;

	if (pad != 0)
		sift_part_buf_zero(b, pad);
}

static inline void
sift_part_buf_free(SiftPartBuf *b)
{
	if (b->data != NULL)
		pfree(b->data);
	*b = (SiftPartBuf) {0};
}

#endif	/* SIFT_PART_FORMAT_H */
