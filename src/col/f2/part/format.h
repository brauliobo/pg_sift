/*
 * col/part_format.h - an immutable part of format major 2: one SIFT_PT_PARTHDR page (the header, the table of sections and the extents of the stream), the SIFT_PT_EXTLIST
 * pages when the extents do not fit it, and a byte stream in SIFT_PT_DATA pages.
 *
 * The table of sections is a list of (tag, flags, crc, offset, length) sorted by tag, so a reader finds what it needs and skips the rest: a section it does not know
 * is ignored unless it is marked required, and then the part is refused. The sections replace the fixed slots, the version ladders and the trailers of the formats before.
 */
#ifndef SIFT_PART_FORMAT_H
#define SIFT_PART_FORMAT_H

#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/part/tags.h"

#include "core/f2/io_stream.h"
#include "core/f2/manifest/manifest.h"
#include "core/span.h"

#define SIFT_PARTHDR_MAGIC		0x50484432U		/* "PHD2" */
#define SIFT_PARTHDR_VERSION_2_0 1
#define SIFT_PARTHDR_VERSION_2_1 2
#define SIFT_PARTHDR_VERSION_2_3 3
#define SIFT_PARTHDR_VERSION_2_4 4

/* Format 2.1 per-part feature capability bits stored in SiftPartHeaderData.fmt21_flags (0 on Format 2.0 parts) */
#define SIFT_PART_F21_WIDE			(UINT32_C(1) << 0)
#define SIFT_PART_F21_DYN_JSONB		(UINT32_C(1) << 1)
#define SIFT_PART_F21_COPART_HYBRID	(UINT32_C(1) << 2)
#define SIFT_PART_F21_SEC_COMP		(UINT32_C(1) << 3)
#define SIFT_PART_F24_BLOCKED_SEC	(UINT32_C(1) << 4)
#define SIFT_PART_F24_COMPACT_VERS	(UINT32_C(1) << 5)
#define SIFT_PART_F21_KNOWN_MASK	(SIFT_PART_F21_WIDE | SIFT_PART_F21_DYN_JSONB | SIFT_PART_F21_COPART_HYBRID | SIFT_PART_F21_SEC_COMP | SIFT_PART_F24_BLOCKED_SEC | SIFT_PART_F24_COMPACT_VERS)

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

#define SIFT_INLINE_EXTENT_RESERVE	256	/* the most bytes of the header page the sections leave for extents: 32 of them */
#define SIFT_SEC_BLK_MAGIC		UINT32_C(0x53464253)	/* "SFBS" */
#define SIFT_SEC_BLK_VER		1
#define SIFT_SEC_BLOCK_SIZE		UINT32_C(65536)			/* 64 KiB independently compressed block */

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
/* bit 2 is retired and never written */
#define SIFT_PART_FLAG_UNKEYED	(UINT32_C(1) << 3)
#define SIFT_PART_FLAG_L0_MICRO	(UINT32_C(1) << 4)	/* level 0 only */
#define SIFT_PART_FLAG_BUILT	SIFT_PART_FLAG_L0_MICRO	/* level 1 and up: written whole by CREATE INDEX, a compaction does not merge it with its neighbours by count */
#define SIFT_PART_FLAG_TIME_HOT	(UINT32_C(1) << 5)	/* output of the hot side of a compaction: every row of it is newer than the hot watermark */
#define SIFT_PART_FLAG_TIME_COLD (UINT32_C(1) << 6)	/* output of the cold side: the rows older than the watermark (late arrivals, history) */
#define SIFT_PART_FLAG_HAS_TIME0 (UINT32_C(1) << 7)	/* SiftPartDesc.time_min[0] and time_max[0] are valid */
#define SIFT_PART_FLAG_HAS_TIME1 (UINT32_C(1) << 8)	/* SiftPartDesc.time_min[1] and time_max[1] are valid */
#define SIFT_PART_FLAG_HAS_TIME(slot) ((slot) == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1)
/* The part has rows in a range of time column slot: one whose time column is all null has the flag and an empty range (time_min > time_max), which a union of ranges ignores */
#define sift_part_has_time(d, slot) (((d)->flags & SIFT_PART_FLAG_HAS_TIME(slot)) && (d)->time_min[slot] <= (d)->time_max[slot])
/* Of the descriptor in the manifest only (the header of a part is immutable): sift_part_try_seal sets them without rewriting a page of the part */
#define SIFT_PART_FLAG_ALL_VISIBLE (UINT32_C(1) << 9)	/* every inserter of the part is frozen or known committed: that it is older than a snapshot says it is there for it */
#define SIFT_PART_FLAG_DV_SETTLED (UINT32_C(1) << 10)	/* every deleter of the deletion vector is committed (SIFT_DV_FLAG_ALL_SETTLED): its rows are dead for the snapshots past dv_max_xid */
#define SIFT_PART_FLAG_PACKED_SLOT (UINT32_C(1) << 11)	/* of the descriptor only: the part is a slot of a SIFT_PT_PACKED_PART page, the slot index in bits 12..15 */
#define SIFT_PART_PACK_SLOT_SHIFT 12
#define SIFT_PART_PACK_SLOT_MASK (UINT32_C(0xF) << SIFT_PART_PACK_SLOT_SHIFT)
#define SIFT_PART_PACK_SLOT(flags) (((flags) & SIFT_PART_PACK_SLOT_MASK) >> SIFT_PART_PACK_SLOT_SHIFT)
#define SIFT_PART_PACK_FLAGS(slot) (SIFT_PART_FLAG_PACKED_SLOT | (((uint32) (slot) & 0xF) << SIFT_PART_PACK_SLOT_SHIFT))
/* Of the header only: every section is inline and the part has no data page, its bytes are those of the header page (or of a slot of a packed page) */
#define SIFT_PART_FLAG_INLINE_STREAM (UINT32_C(1) << 16)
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

extern MemoryContext sift_part_compress_sections(SiftSecInput *secs, int nsec, bool allow_blocked);
extern MemoryContext sift_part_prepare_sections(SiftSecInput *secs, int nsec, uint16 hdr_ver,
												uint32 *fmt21_flags, uint64 *req_compat_out);
extern void sift_part_publish_caps(Relation rel, uint16 hdr_ver, uint32 fmt21_flags, uint64 req_compat);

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
	bool		bulk_tail;		/* the pages of the stream past the end of the file are written with smgr_bulk_write (core/extlock.h): a part that is written once, whole, by one backend */
	uint32		fmt21_flags;	/* Format 2.1 per-part capability bits (SIFT_PART_F21_*); 0 for default */
	const SiftPartAdmission *admission;
	bool		compress_sections;
	SiftPartWriteOut *write_out;
} SiftPartIn;

/* Part header version (SIFT_PARTHDR_VERSION_2_0 or _2_1) to write for rel: preserves 2.0 on existing 2.0 relations unless upgraded or fmt21_flags != 0 */
extern void sift_part_alloc(Relation rel, const SiftPartIn *in, uint64 npages, uint64 chunk, SiftExtent *ext,
							volatile int *next_out, volatile int *taken, volatile bool *pre_extended);

extern uint16 sift_part_write_version(Relation rel, uint32 fmt21_flags);
/* Maps SIFT_PART_F21_* + header version to SiftPartDesc.section_flags Format 2.1/2.3/2.4 bits */
static inline uint32
sift_part_desc_f21_flags(uint16 hdr_version, uint32 fmt21_flags)
{
	return (hdr_version >= SIFT_PARTHDR_VERSION_2_1 ? SIFT_PART_DESC_F21_FORMAT21 : 0) |
		(hdr_version >= SIFT_PARTHDR_VERSION_2_3 ? SIFT_PART_DESC_FORMAT23 : 0) |
		(hdr_version >= SIFT_PARTHDR_VERSION_2_4 ? SIFT_PART_DESC_FORMAT24 : 0) |
		((fmt21_flags & SIFT_PART_F21_WIDE) ? SIFT_PART_DESC_F21_WIDE : 0) |
		((fmt21_flags & SIFT_PART_F21_DYN_JSONB) ? SIFT_PART_DESC_F21_DYN_JSONB : 0) |
		((fmt21_flags & SIFT_PART_F21_COPART_HYBRID) ? SIFT_PART_DESC_F21_COPART_HYBRID : 0);
}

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

/* Whether extents of the relation file are preferred, and up to *want of their blocks in extents of at most chunk blocks (col/f2/part/preferred.c) */
extern bool sift_part_preferred_of(Relation rel);
extern int	sift_part_take_preferred(Relation rel, uint64 *want, uint64 chunk, SiftExtent *out);

/* The extents preferred for the relation file are forgotten, not released: the file they are blocks of is gone (core/f2/fsm/cache.c) */
extern void sift_part_discard_preferred(const RelFileLocator *locator);

/* Writes the stream, the extent list and the header page of a part; fills in the descriptor of everything but the sort key range and returns the header block in it */
extern SiftPartDesc sift_part_write(Relation rel, const SiftPartIn *in);
extern uint64 sift_part_write_cost(Relation rel, uint64 pages, uint32 ninline);
extern bool sift_part_admission_accept(Relation rel, const SiftPartAdmission *admission, uint64 bytes);
extern bool sift_part_admit(Relation rel, SiftPartIn *in, uint64 pages, uint32 ninline);

/*
 * A part of at most SIFT_PACKED_SLOT_MAX_BYTES with every section inline is a slot of a SIFT_PT_PACKED_PART page: the bytes of its header page payload, kept next to those of up to 15 others
 * (sift_compact_pack_tails). The page is written once, sealed, and never changed; it is released when no descriptor of the manifest names it.
 */
#define SIFT_PACKED_MAGIC			UINT32_C(0x5346504B)
#define SIFT_PACKED_VERSION			1
#define SIFT_PACKED_MAX_SLOTS		16
#define SIFT_PACKED_SLOT_MAX_BYTES	2000
#define SIFT_PACKED_MIN_BATCH		2

static inline bool
sift_part_packable(const SiftPartDesc *d)
{
	return !(d->ext_flags & SIFT_PART_EXT_REMOTE) &&
		((d->flags & SIFT_PART_FLAG_PACKED_SLOT) || (d->level > 0 && d->nbytes <= SIFT_PACKED_SLOT_MAX_BYTES));
}

/* A part under the floor is merged with another one under it: the compaction merges small parts once SIFT_COMPACT_SMALL_MIN are there */
#define SIFT_COMPACT_FLOOR_BYTES	(256 * 1024)
#define SIFT_COMPACT_SMALL_MIN		2
StaticAssertDecl(SIFT_COMPACT_SMALL_MIN <= SIFT_PARTENTRY_SMALL_L1_MAX, "the manifest summary counts enough small L1 parts");

/* A part a build or compaction consolidated. Dead rows and tier changes can still require rewriting it. */
static inline bool
sift_part_consolidated(const SiftPartDesc *d)
{
	return d->level > 0 && (d->flags & SIFT_PART_FLAG_BUILT) != 0;
}

/* A part the compaction merges with the other small ones: a build packs whole granules into parts that can end under the floor, and those stay as they are */
static inline bool
sift_part_small(const SiftPartDesc *d)
{
	return !sift_part_consolidated(d) && d->nbytes < SIFT_COMPACT_FLOOR_BYTES;
}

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
extern void sift_tier_host_read_ranges(Relation rel, struct SiftTierRemote *remote, const struct SiftByteRange *ranges, int n, char *dst_base);

/* A batch of parts whose bytes are written as one packed page: the slot of item i is i */
typedef struct SiftPackItem
{
	uint64		part_gen;
	uint32		part_id;
	const char *image;
	uint16		len;
} SiftPackItem;

/* The block of the sealed page that holds the items (at most SIFT_PACKED_MAX_SLOTS of at most SIFT_PACKED_SLOT_MAX_BYTES, all together within a page) */
extern SiftPackItem sift_pack_item(Relation rel, const SiftPartDesc *d, uint32 part_id);
extern char *sift_pack_read(Relation rel, const SiftPackedSlot *slot, const char *bytes, uint32 *len);
extern BlockNumber sift_pack_write(Relation rel, const SiftPackItem *items, int n);

/* sift_section_known() lives in col/f2/part/tags.h */
extern int	sift_part_secin_cmp(const void *a, const void *b);
extern void sift_part_secdir_init(SiftSecDirEntry *dir, const SiftSecInput *sec);
extern SiftPartDesc sift_part_build_desc(const SiftPartIn *in, BlockNumber header_blk, uint64 nbytes,
										 uint16 hdr_version, uint32 fmt21_flags,
										 const uint64 *tid_bounds, const void *exc_data, uint64 exc_len, bool has_exc);
extern void sift_part_inline_sections(SiftSecInput *secs, int nsec, uint64 extent_reserve_bytes);
extern void sift_part_write_header_page(Relation rel, BlockNumber hdr_blk, uint16 hdr_ver, const SiftPartIn *in,
										const SiftSecInput *secs, SiftSecDirEntry *dir, int nsec, uint64 stream_bytes,
										const SiftExtent *ext, uint32 ninline, uint32 total_extents,
										BlockNumber extlist, uint32 inline_bytes, bool inline_stream);

/* The block of page p of the stream of an opened part */
extern BlockNumber sift_part_page_block(const SiftPart *part, uint64 page);
extern void sift_part_read_phys_bytes(Relation rel, const SiftPart *part, uint64 phys_off, uint64 len, void *dst);
extern const SiftSecDirEntry *sift_part_section(const SiftPart *part, uint16 tag);

/* The payload of a section (a copy; its checksum is verified unless NO_CRC); NULL when the part has none */
extern void *sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len);

/* len bytes of the stream from byte off: through a stream of the blocks when they span pages (core/io_stream.h) */
extern void sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst);

/* Logical length, after validating and decoding a compressed section. */
extern uint64 sift_part_section_length(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec);
extern uint64 sift_part_decoded_size(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec);
extern char *sift_part_decompress_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
										const char *stored, MemoryContext cx, uint64 *len);
extern void sift_part_decompress_prefix(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
										const char *stored, void *dst, uint64 len);
typedef struct SiftSecBlockDir SiftSecBlockDir;

extern SiftSecBlockDir *sift_part_blocked_dir_open(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, MemoryContext cx);
extern uint64 sift_part_blocked_dir_raw_len(const SiftSecBlockDir *dir);
extern void sift_part_blocked_read_slice(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
										 SiftSecBlockDir *dir, uint64 off, uint64 len, void *dst);
extern char *sift_part_blocked_decompress_all(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
											  SiftSecBlockDir *dir, MemoryContext cx, uint64 *len);
extern void sift_part_check_blocked_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec);
#ifdef SIFT_TESTING
typedef struct SiftBlockedSecStats
{
	uint64		blocks_decoded;
	uint64		bytes_decoded;
	uint64		comp_bytes_read;
	uint64		dir_opens;
	uint64		cache_hits;
} SiftBlockedSecStats;

extern const SiftBlockedSecStats *sift_blocked_sec_stats(void);
extern void sift_blocked_sec_stats_reset(void);
#endif
extern void sift_part_read_section_prefix(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 len, void *dst);
extern const void *sift_part_view_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec);
/* A slice in logical section coordinates. Uncompressed slices do not checksum the rest of the section. */
extern void sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst);
/* The same bytes copied into cx once read: a read cut by an error or a cancel leaves nothing in cx a cache would keep */
extern void *sift_part_read_section_kept(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, MemoryContext cx);

/* Bytes of the stream and where they go in the buffer the caller gives */
typedef struct SiftByteRange
{
	uint64		off;
	uint32		len;
	uint32		dst_off;
} SiftByteRange;

/* The ranges read together: every block they touch is read once, by one stream, and each range copied from it into dst_base + dst_off */
extern void sift_part_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode);
/* the page reads (returned: how many) and the copies out of them of n byte ranges in order of offset */
extern uint32 sift_part_slice_ranges(const SiftPart *part, const SiftByteRange *sorted, int n, SiftBlockReq *reqs, SiftCopySlice *slices);

/* The blocks the part owns, for the release of a dropped part: header page, extent-list pages and the extents of the stream (none for a packed part or a part in object storage) */
extern SiftExtent *sift_part_blocks(const SiftPart *part, int *n);

/*
 * A part whose stream at and above block cut lies in other blocks: the extents `to` (what sift_fsm_alloc_below reserved, as many blocks as the stream has at or above cut) hold those pages as they
 * are, in the order of the stream, and a header page and extent list of its own name them with the extents below cut that stay. The generation, the sections and every byte of the stream are
 * those of the part, so a reader of the old header and one of the new read the same part; the descriptor of the manifest takes header_blk, and what the commit does not publish is given back
 * through `made`. `freed` is what the old header named that the new one does not: the header page, its extent-list pages and the pieces of the stream at and above cut.
 */
typedef struct SiftPartMove
{
	BlockNumber header_blk;
	SiftExtent *made;
	int			nmade;
	SiftExtent *freed;
	int			nfreed;
} SiftPartMove;

struct SiftUncommittedGuard;
extern SiftPartMove sift_part_move_tail_guarded(Relation rel, const SiftPart *part, BlockNumber cut, const SiftExtent *to, int nto, struct SiftUncommittedGuard *guard);
extern SiftPartMove sift_part_move_tail(Relation rel, const SiftPart *part, BlockNumber cut, const SiftExtent *to, int nto);

/* A huge-allocation byte buffer for sections and wide granules that can exceed the 1 GiB StringInfo limit */
typedef struct SiftPartBuf
{
	char	   *data;
	uint64		len;
	uint64		cap;
} SiftPartBuf;

static inline void
sift_part_buf_reset(SiftPartBuf *b)
{
	b->len = 0;
}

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

#endif							/* SIFT_PART_FORMAT_H */
