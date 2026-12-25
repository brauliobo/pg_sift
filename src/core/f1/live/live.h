/*
 * core/f1/live/live.h - the liveness pages of an immutable segment: a SiftLiveHeaderData, a dirty bit per
 * superblock of the segment's range, then one bit per row in rank order (1 = live), over a contiguous run of SIFT_PT_LIVE pages. Shared by
 * the BM25 segments (docs in rank order) and the column segments (rows in rank order).
 */
#ifndef SIFT_LIVE_H
#define SIFT_LIVE_H

#include "core/f1/store/store.h"

/* Offset of the first liveness bit in the LIVE run of a segment spanning nsb superblocks */
#define SIFT_LIVE_START(nsb)	TYPEALIGN(8, sizeof(SiftLiveHeaderData) + ((nsb) + 7) / 8)

typedef struct SiftLive
{
	Relation	index;
	uint64		gen;
	BlockNumber first;			/* first LIVE page */
	uint32		npages;
	uint32		nsb;			/* superblocks of the segment's range: the bits of the dirty bitmap */
	uint64		nbits;			/* rows */
} SiftLive;

/* A palloc'd copy of the SEGHEADER page of a segment, its size checked against the extents it lists */
extern SiftSegHeaderData *sift_seg_read_header(Relation index, const SiftSegEntry *entry);
/* ... and the bytes of the page it copied: those after the extents are the mirror of a column segment (col/f1/seg/int.h) */
extern SiftSegHeaderData *sift_seg_read_header_used(Relation index, const SiftSegEntry *entry, uint32 *used);

/*
 * The order in which a pass that clears liveness bits visits the segments of a directory: the entries of the log (SIFT_SEG_TOMB) are left out, the scope segments come first, the
 * others follow in the order of the directory. Each unit is cleared by a record of its own, so a crash keeps a prefix of the pass (P8): a scope segment holds copies of rows of
 * the others, and the prefix may end a copy before its row (never the reverse). Returns the number of indexes written to order, which has room for snap->nsegs.
 */
extern int sift_dir_clear_order(const SiftDirSnapshot *snap, int *order);

/* Sets the directory's dirty flag of the segment, and that of the entry, unless set: rows may be cleared from then on */
extern void sift_seg_mark_dirty(Relation index, SiftSegEntry *entry);

/* Writes the LIVE run of a new segment, all rows live and no SB dirty; returns its first block and page count */
extern void sift_live_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb, uint64 nbits, BlockNumber *first, uint32 *npages);

/* ERRCODE_INDEX_CORRUPTED if the run does not hold the header, the dirty bitmap and nbits bits */
extern void sift_live_check(const SiftLive *l);

/* Byte b of the run (logical offset over the page payloads); *buf is the share-locked page kept between calls (release it with UnlockReleaseBuffer when valid) */
extern uint8 sift_live_byte(const SiftLive *l, uint64 b, Buffer *buf);

/* The same byte, read under a share lock taken for the read: *pin is the page kept pinned (not locked) between calls, which the caller releases with ReleaseBuffer when valid */
extern uint8 sift_live_byte_kept(const SiftLive *l, uint64 b, Buffer *pin);

/* len bytes of the run from logical byte b, a page at a time */
extern void sift_live_copy(const SiftLive *l, uint64 b, uint64 len, uint8 *out);

/* The dirty bitmap, (nsb + 7) / 8 bytes, bit sb - sb_lo */
extern void sift_live_dirty(const SiftLive *l, uint8 *out);

/* Dead rows counted by the header */
extern uint32 sift_live_ndead(const SiftLive *l);

/* n liveness bits from rank on into out (bit 0 = rank); the nwords >= (n + 63) / 64 words are zeroed first */
extern void sift_live_bits(const SiftLive *l, uint64 rank, uint32 n, uint64 *out, uint32 nwords);

/*
 * Sets the SB's dirty bit (sbidx = sb - sb_lo; a record of its own, the bitmap may span pages), then clears the bits of the ranks
 * dead[0..nd) (ascending, within one superblock: at most two bit pages) and counts them dead, in one generic WAL record. The caller
 * marks the directory entry SIFT_SEG_DIRTY first (bits cleared under a clean flag would be ignored by readers).
 */
extern void sift_live_clear(const SiftLive *l, uint32 sbidx, const uint64 *dead, int nd);

/* A unit of a segment: its rows are the liveness bits rank_base .. rank_base + nrows - 1, and the dirty bit sbidx says that one of them may be clear */
typedef struct SiftLiveUnit
{
	uint32		sbidx;
	uint32		nrows;
	uint64		rank_base;
} SiftLiveUnit;

/* What a LIVE run holds against what sift_live_clear keeps true of it (sift_live_audit) */
typedef struct SiftLiveAudit
{
	uint32		pages_damaged;	/* pages whose type, flags, reserved or generation are not those of a LIVE page of the segment */
	BlockNumber first_damaged;
	uint32		units_lost;		/* units with a cleared liveness bit and no dirty bit: scans read their rows as live */
	uint64		cleared;		/* the cleared liveness bits */
	uint64		ndead_header;	/* the dead rows the header counts */
	uint32		pages_written;	/* sift_live_repair: the pages it wrote */
} SiftLiveAudit;

/*
 * Reads the whole run without checking the special spaces and fills *a. ERRCODE_INDEX_CORRUPTED when a page has an invalid layout or a size that is not its
 * share of the run (what no repair restores).
 */
extern void sift_live_audit(const SiftLive *l, const SiftLiveUnit *units, uint32 nunits, SiftLiveAudit *a);

/*
 * Makes the run what sift_live_clear keeps it: the special space of every page, the dirty bit of every unit that has a cleared bit, the header's count of the cleared bits.
 * One generic WAL record a page that differs, the first page first; running it again finds nothing to write. The caller holds the maintenance lock. *a is what the audit found.
 */
extern void sift_live_repair(const SiftLive *l, const SiftLiveUnit *units, uint32 nunits, SiftLiveAudit *a);

/*
 * Writes the LIVE run of a new segment of format 2, all docs live and no SB dirty: reg[nsb + 1] are the region starts and the end
 * (reg[nsb] bytes long), rows the spool holding the regions (closed after), nslots the terms with a slot (their counters are zero)
 */
typedef struct SiftLive2RegionRef
{
	uint32		after;
	uint64		end;
} SiftLive2RegionRef;

extern void sift_live2_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb, uint32 nslots, SiftSpool *regions, SiftSpool *rows, bool fields,
							 BlockNumber *first, uint32 *npages);

/* The header, checked against the run (ERRCODE_INDEX_CORRUPTED when the run cannot hold what it lists) */
extern void sift_live2_header(const SiftLive *l, SiftLive2HeaderData *h);

/* The dirty bitmap, (nsb + 7) / 8 bytes, bit sb - sb_lo */
extern void sift_live2_dirty(const SiftLive *l, const SiftLive2HeaderData *h, uint8 *out);

/* The byte of the run where the region of SB sbidx starts, and its length */
extern uint64 sift_live2_region(const SiftLive *l, const SiftLive2HeaderData *h, uint32 sbidx, uint64 *len);

/*
 * Clears the bits (bit numbers of the run) of nd docs of SB sbidx, counts them and their dl dead and sets the SB's dirty bit,
 * in one generic WAL record. The caller marks the directory entry SIFT_SEG_DIRTY first.
 */
typedef struct SiftLive2Dead
{
	uint64		dl;
	uint64		fdl[SIFT_MAX_FIELDS];
} SiftLive2Dead;

static inline uint64
sift_live2_dirty_start(const SiftLive2HeaderData *h)
{
	return h->reg_off - TYPEALIGN(8, (h->nsb + 7) / 8);
}

extern bool sift_live2_dead_fields(const SiftLive *l, const SiftLive2HeaderData *h, uint64 *out);
extern void sift_live2_clear(const SiftLive *l, const SiftLive2HeaderData *h, uint32 sbidx, const uint64 *bits, int nd, SiftLive2Dead *dead);

/* The dead postings of the term with this slot */
extern uint32 sift_live2_dead(const SiftLive *l, const SiftLive2HeaderData *h, uint32 slot);

/* The dead postings of every slot */
extern void sift_live2_dead_all(const SiftLive *l, const SiftLive2HeaderData *h, uint32 *out);

/* Stores the table (the pages that differ, a generic WAL record each) and then sets tbl_ndead to ndead, with the header read again */
extern void sift_live2_set_dead(const SiftLive *l, const SiftLive2HeaderData *h, uint32 slot, uint32 nslots, const uint32 *dead);

/* Persisted dirty-block bound override sidecar in the live2 run (false when absent on legacy segments) */
extern uint32 sift_live2_bounds_checksum(const SiftLive2BoundEntry *entries, uint32 nentries);
extern bool sift_live2_bounds_header(const SiftLive *l, const SiftLive2HeaderData *h, SiftLive2BoundsHdr *bh);
extern uint32 sift_live2_bounds_read(const SiftLive *l, const SiftLive2HeaderData *h, SiftLive2BoundEntry **out, MemoryContext mcxt);
extern void sift_live2_set_bounds(const SiftLive *l, const SiftLive2HeaderData *h, const SiftLive2BoundEntry *entries,
								  uint32 nentries, uint32 ndead);

#endif							/* SIFT_LIVE_H */
