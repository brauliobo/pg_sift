/*
 * col/f1/seg/seg.h - L2 of the column engine: immutable column segments over the page store.
 * Writer (build, promotion, merge), reader (units, dictionaries, zones, liveness), VACUUM, verification.
 *
 * A segment is the SEGHEADER page, the stream (UNITS, DICTS, ZONES, SBDIR,
 * SCHEMA) and the LIVE pages. The stream is written through sift_sw_*; sift_store_immutable_extents / sift_store_referenced_blocks / the
 * orphan sweep see it as a BM25 segment.
 */
#ifndef SIFT_COL_SEG_H
#define SIFT_COL_SEG_H
#include "core/host.h"
#include "core/f1/live/live.h"
#include "col/f1/enc/enc.h"
/*
 * col/f1/gorder/gorder.h - the global order of a leaf in a segment: every row of the segment with a value, sorted by
 * (key, heap address), as chunks of SIFT_CGORD_ROWS entries, then the rows without a value by address. ORDER BY .. LIMIT n reads the first n entries of the segment,
 * whatever the number of its units, where the sorted run of a unit (col/f1/portable.h) opens every unit. The entries name heap
 * rows, not rows of the segment: the scan that reads them has the heap say whether a row is live and what it holds. Portable (core/host.h only).
 *
 * Block (little endian): header {u32 magic, u32 version, u32 entries, u32 values, u32 chunks, u32 chunk rows, u32 0, u32 0}, a directory of 24 bytes per
 * chunk {i64 first key, u32 offset of the chunk from the start of the block, u32 bytes of its keys, u32 bytes of its addresses, u32 0}, the chunks (the
 * keys and then the addresses as two codec blobs, each padded to 8), padded to 8. Entry i < values has the key of the chunk and an address; an entry
 * from values on has no key (it is a NULL) and keys 0.
 *
 * Ends only (column format minor 40, a block of version 1 whose header word 7 is not 0): the block holds the first head and the last values - head value entries of the
 * segment, which has word 7 of them in all, then the first NULL rows by address (all of them when the segment has no more than SIFT_CGORD_ENDS of them), in the order
 * of a complete block. Word 6 is head. The entries left out lie between the two ends and, as neither end splits a run of equal keys, their keys are after every key
 * of the head and before every key of the tail. A scan reads an end and stops at its edge (agg/gord.h), a range count or a bitmap reads the units.
 *
 * Version 2, a block grouped by another leaf (option order_array_group): the entries are sorted by (group, key, address) and the NULL rows by (group, address); rows with no
 * group are not in it. After the chunks come the groups, 24 bytes each {i64 group, u32 first value entry, u32 value entries, u32 first NULL entry, u32 NULL entries} ascending by
 * group; header words 6 and 7 are their number and the group leaf + 1. The keys of a group ascend, so a scan that pins the group reads its entries only, as a b-tree
 * on (group, key) would; a scan that does not pin it cannot use the block.
 *
 * Version 4, a block of the layout compact (column format minor 41, option order_layout): the chunks of the first and last 2 * SIFT_CGORD_ENDS (8,192) entries of the segment and the chunks that
 * hold NULL rows are as in version 1; every other chunk (SIFT_CGORD_COMPACT in the directory's pad word) has the bucket of every key instead of the key (col/f1/portable.h: about 0.6 bytes an entry
 * where the key takes 4), the exact key of its first entry in the directory, and the addresses of all its entries as block << ob | offset, the offset bits of the whole chunk. Header word 6 is
 * the buckets per mean gap the writer chose (SIFT_GQ_Q; the reader does not need it), word 7 is 0. The key of an entry is in its bucket; where a search or a scan needs it exact it is the one of
 * the row at the entry's address (sift_cseg_gorder_fill reads it from the heap). A row that bulkdelete cleared may have a new tenant at its address: the addresses of such rows
 * are listed once for the segment (col/f1/seg/probe.c) and an entry at one is answered as a dead row, without the heap.
 *
 * Version 3, a block of a text leaf: the key of an entry is the rank of its string among the distinct strings of the segment in the order of the leaf's collation (then
 * the bytes), so equal keys are equal strings and a scan merges the segments by comparing their strings, not their keys. Header words 6 and 7 are the collation (an OID) and
 * the bytes of the strings, which end the block: {u32 strings, u32 strings in a block, u32 blocks, u32 0}, u32 offset[blocks + 1] from the start of this section, then the
 * blocks of SIFT_CGORD_STR_BLK strings in rank order, each string a front coded {varint bytes shared with the one before, varint bytes of its own, the bytes}. A string is
 * at most SIFT_COL_DICT_MAX_ENTRY bytes (a leaf with a longer one, which a unit stores inline, gets no block).
 *
 * Version 5, a text block of column format minor 42: as version 3, but the section that ends the block holds no strings, only where to find them: {u32 strings, u32 bits, u32 0, u32 0},
 * then the dictionary code of the string of every rank, `bits` wide each, lowest first, padded to 8 bytes. The string of a rank is the one the segment's dictionary of the leaf holds for
 * that code (a dictionary of CDICT_LOOKUP_MIN strings or more is written in blocks to be read in place), so the block does not keep a second copy of the strings.
 *
 * Seekable chunk (column format minor SIFT_COL_FORMAT_SEEKORD, SIFT_CGORD_SEEK in the pad word of the directory entry; any version, and a block may mix them with plain chunks): the m <= 512 entries are in
 * sub-blocks of SIFT_CGORD_SUB (32), and the first key of a sub-block is a fence, so a window of 32 entries is decoded without the 512 of its chunk. The key blob is
 * {u8 fence width, u8 flags (bit 0: scaled, bit 1: fence deltas zigzag), u64 scale if scaled, u8 per sub-block (bit 7: its deltas zigzag, bits 0..6: their width), the fence deltas (the key of the first entry
 * of sub-block s less that of s - 1, divided by the scale; one width), then for each sub-block its deltas from entry to entry, each width bits, packed, rounded up to bytes}; the first key of
 * the chunk is the directory's. The address blob is {u8 width wa, u64 minimum of the codes, per sub-block {u8 gap width gw or 0xFF, u8 bytes}, then for each sub-block its entries, rounded up to bytes}: a code
 * (block << ob | offset, ob in the pad word) less the minimum, wa bits; where gw is not 0xFF an entry after the first whose key is that of the entry before it is the gap to it less 1 (gw bits), the others are
 * whole codes. A chunk that mixes NULL rows (key 0) with values has fences that do not ascend (zigzag).
 *
 * Positional chunk (SIFT_CGORD_POS, a chunk of a grouped block, version 2 or 6, written beside the complete plain block of the same leaf, which has no compact chunk): the entry is the
 * position of its row in the plain block (value rows by key and address, then the NULL rows by address), so its key and address are the plain block's. The key blob is that of a seekable chunk
 * over the positions (the positions of a group ascend, those of the next start again: zigzag in the sub-block where they do), the address blob is {u32 position of the first entry, u32 0}; the
 * directory's first key is the key of the first entry, as in any chunk. The pad word is SIFT_CGORD_POS | 1 << 8. The writer keeps a chunk positional where the positions of a group are at most
 * SIFT_CGORD_POS_MAX_GAP apart on the mean (the entries a scan reads are then a few chunks of the plain order, not one chunk for each) and the chunk takes at most SIFT_CGORD_POS_MAX_PCT percent of the
 * bytes of the form it would have had. A scan reads the entries of a positional chunk a few at a time, each from the plain order's chunk that holds its position.
 */
#ifndef SIFT_COL_GORDER_H
#define SIFT_COL_GORDER_H
#include "core/limits.h"
#include "core/par/portable.h"
#define SIFT_CGORD_SUB	32		/* the entries of a sub-block of a seekable chunk: its first key is a fence */
#define SIFT_CGORD_SUBS	(SIFT_CGORD_ROWS_FINE / SIFT_CGORD_SUB)
#define SIFT_CGORD_STR_MAX	256		/* bytes of the buffer for a string of a text block (SIFT_COL_DICT_MAX_ENTRY + 1) */
#define SIFT_CGORD_ROWS		1024		/* the entries of a chunk written below column format minor 30, and the most a chunk holds (the slots of the arrays) */
#define SIFT_CGORD_ROWS_FINE	512		/* from minor 30: a seek and a cursor decode half of the entries */
#define SIFT_GORD_PIN_MAX	16		/* the values of a group a scan reads at once: the elements of an IN list, or the equalities of a conjunction (a scan with more reads the plain order or the units) */
#define SIFT_CGORD_MEM_ROWS	16384		/* rows of the write buffers a scan sorts for the order of a text key under a locale, at least (sift_col_gorder_open) */
#define SIFT_CGORD_MEM_MAX	2097152		/* rows the scan sorts in memory for an order, those of the write buffers and of the segments without an order block, past which it reads units: the memory of their order (about 64 bytes a row), not the time of it */
#define SIFT_CGORD_FREE_MAX	65536		/* ... of which those of the segments without an order block, for a key of numbers or times: a backend makes their order once and keeps it while the segments are the same (160 to 320 instructions a row for the first scan, nothing for the next), and the cheapest read of the units a top-N falls back to is 6.9 M instructions of 1 and of 5 million rows (a top-N by key; an OFFSET, a range and an IN list cost 14 to 48 M), so more rows than this lose to the units in every class; a text key costs about 10 times as much a row (strings of a dictionary compared by the collation) */
#define SIFT_CGORD_MEM_CAP(locale_text, rows)	((locale_text) ? Max(SIFT_CGORD_MEM_ROWS, 8 * (uint64) (rows)) : (uint64) sift_limit(gord_mem_rows, SIFT_CGORD_MEM_MAX))
#define SIFT_CGORD_FREE_CAP(text)	((uint64) sift_limit(gord_free_rows, SIFT_CGORD_FREE_MAX) >> ((text) ? 4 : 0))
#define SIFT_CGORD_CAP		(SIFT_CGORD_ROWS + 8)		/* slots of the arrays sift_cgord_decode fills */
typedef struct SiftCGOrdBuf
{
	uint32		at;				/* the position of the chunk's first entry */
	uint32		cm;				/* the keys of the chunk decoded: the first cm */
	uint32		afrom;			/* the addresses of entries [afrom, afrom + an) of the chunk are in addr[] (a window: a cursor that reads a few entries of a chunk decodes those; of a seekable chunk, the sub-blocks of the window) */
	uint32		an;
	bool		desc;			/* the cursor that owns the buffer reads the chunk backwards: its window ends at the entry asked for */
	uint32		rows;			/* the entries of the chunk */
	uint32		kfrom;			/* the exact keys of entries [kfrom, kfrom + kn) of the chunk are in key[] (a chunk that is not compact: the first cm; a window of a seekable one: [afrom, cm)) */
	uint32		kn;
	bool		stored;			/* the chunk is of a stored segment: it stays as it is for the next merge over the same segments (a write buffer's is rebuilt by each) */
	bool		compact;		/* the chunk is compact: kmin[] holds the first key of the bucket of each entry (if kmin_ok), sh the bucket's bits, key[] the keys read from the heap so far (the bits of exact) */
	bool		kmin_ok;
	uint32		sh;
	int64		key[SIFT_CGORD_CAP];
	uint64		addr[SIFT_CGORD_CAP];
	int64		kmin[SIFT_CGORD_CAP];
	uint64		exact[SIFT_CGORD_ROWS / 64];
} SiftCGOrdBuf;
typedef struct SiftCGOrdHdr
{
	uint32		entries;
	uint32		values;
	uint32		chunks;
	uint32		crows;
	uint32		ngroups;		/* version 2: the groups of the end of the block, and the leaf they are the values of; else 0 and -1 */
	int			gcol;
	uint32		collid;			/* version 3: the collation of the strings, and the bytes of them at the end of the block; else 0 */
	uint32		strbytes;
	uint32		head;			/* a block of the ends only: the entries of the first end (the others of the values are the last end); else 0 */
	uint32		vtotal;			/* ... and the values the segment has in all; 0: the block is complete */
	uint32		quant;			/* version 4: the buckets per mean gap the writer chose; else 0 */
	bool		strperm;		/* version 5: the section after the chunks holds the dictionary code of each rank, not the strings */
	uint8		gbits;			/* version 2 with a packed table of groups (SIFT_CGORD_GRP_PACKED): the bits of a group and of the start of its entries; else 0 */
	uint8		sbits;
} SiftCGOrdHdr;
/* What a scan wants of the blocks (sift_col_gorder_open): a block of the ends only answers a scan of few rows that starts at an end of it */
typedef struct SiftCGOrdWant
{
	int			rows;
	bool		desc;
	bool		nulls_first;
	bool		has_lo;
	bool		has_hi;
	int64		lo;
	int64		hi;
	bool		bygroup;		/* the scan has no condition at all: a leaf with no order of its own may be read through the second order of another leaf (gorder_by_group), which lists every row and tests nothing */
} SiftCGOrdWant;
/* Where the entries of a source that is an end of a block stop being the segment's (sift_col_gorder_cuts): the values [lo, hi) it offers, and which of the sides is not the segment's own end */
typedef struct SiftCGOrdCuts
{
	uint32		lo;
	uint32		hi;
	bool		lo_cut;			/* entries before lo exist and are not in the block */
	bool		hi_cut;
	bool		null_cut;		/* the NULL rows are not all in the block */
} SiftCGOrdCuts;
typedef struct SiftCGOrdGrp
{
	int64		group;
	uint32		vstart;
	uint32		vcount;
	uint32		nstart;
	uint32		ncount;
} SiftCGOrdGrp;
/*
 * The block of a text leaf (version 3): the key of an entry is the rank of its string, which the caller maps its segment codes to (sift_cgord_text_ranks over the order of d under collid
 * (0: the bytes), which it says how to compare: the library of the host knows the collations); otherwise as sift_cgord_build.
 */
typedef int (*SiftCStrCmp) (const char *a, uint32 la, const char *b, uint32 lb, uint32 collid);
extern SiftCStrCmp sift_cgord_strcmp;
/* The order of the strings of a text block: the collation, then the bytes (what the b-tree of the column does) */
extern int sift_cgord_str_order(const char *a, uint32 la, const char *b, uint32 lb, uint32 collid);
/* Where the decode of a front coded block of strings stands: the next string to decode, its place in the block, and the bytes of the string before it, which out holds */
typedef struct SiftCStrPos
{
	uint32		next;
	uint32		pos;
	uint32		olen;
} SiftCStrPos;
#ifdef SIFT_TESTING
extern int64 sift_col_gorder_decoded;	/* the entries of order array chunks decoded (sift._test_gorder_decoded) */
extern int64 sift_col_gorder_answered;	/* the ORDER BY .. LIMIT scans the order array answered (sift._test_gorder_answered) */
extern bool sift_test_col_gorder_noskip;	/* sift.test_col_gorder_noskip: an OFFSET walks the entries it throws away (sift_gord_skip takes none) */
#endif
/* A seekable chunk parsed: the fences (the first key of each sub-block) and where the sub-blocks are; the keys and addresses of a sub-block decode from here alone */
typedef struct SiftCGOrdSeek
{
	const uint8 *kb;
	const uint8 *ab;
	uint32		m;
	uint32		nb;				/* sub-blocks */
	uint32		ob;
	uint32		wa;
	uint64		scale;
	uint64		amin;
	int64		fence[SIFT_CGORD_SUBS];
	uint32		koff[SIFT_CGORD_SUBS + 1];	/* the bytes of the deltas of each sub-block, in kb */
	uint32		aoff[SIFT_CGORD_SUBS + 1];	/* ... and of its addresses, in ab */
	const uint8 *kw;			/* per sub-block: its delta width and zigzag bit */
	const uint8 *am;			/* per sub-block: the gap width of its addresses and their bytes */
} SiftCGOrdSeek;
#endif
#include "col/f1/preagg/preagg.h"
#include "col/f1/portable.h"
#include "core/f1/store/store.h"
/* SBDIR entry. id: the superblock of a segment cut by superblock, the sequence number of a unit of a segment cut by key: sift_cseg_unit_sb and sift_cseg_unit_of_block are the readers of the first meaning */
typedef struct SiftColSBRef
{
	uint32		id;
	uint32		nrows;
	uint64		off;			/* of the unit record in the UNITS section, 8-byte aligned */
	uint64		rank_base;		/* liveness rank of the unit's first row */
	uint32		len;
	uint32		pad;
} SiftColSBRef;
typedef void (*SiftColFirstUnitFn) (void *arg, const SiftColBatch *b);
typedef struct SiftColFill
{
	void		(*batch) (struct SiftColFill *f, SiftColBatch *view);			/* fills the found flags of the rows of the view */
	SiftConnStamp (*stamp) (const struct SiftColFill *f, int i);			/* the stamp connection i was filled under (lineage 0: none) */
	int			(*scope_journals) (const struct SiftColFill *f, int scope);	/* the stamps of a scope (1, or 3 for one of two paths); NULL: a fill of connections only, no scopes */
	SiftConnStamp (*scope_stamp) (const struct SiftColFill *f, int scope, int journal);	/* the stamp of journal j of the scope */
	void		(*end) (struct SiftColFill *f);									/* the owner is done with it (sift_conn_fill_end) */
} SiftColFill;
#define SIFT_COL_CUT_MAX 4	/* the leaves of a key_cut (or a scope's cut) at most */
struct SiftColSegment;
typedef struct SiftColDvUnit
{
	uint32		ndead;
	const uint64 *bits;
} SiftColDvUnit;
typedef struct SiftColDv
{
	const SiftColDvUnit *(*unit) (struct SiftColDv *dv, const struct SiftColSegment *seg, uint32 u);	/* NULL: no record of the snapshot ends a row of the unit */
} SiftColDv;
typedef struct SiftColSegment
{
	SiftColDv  *dv;				/* the records of the scan that opened the segment, NULL for the others */
	Relation	index;
	SiftSegEntry entry;
	SiftSegHeaderData *hdr;		/* copy of the header page */
	SiftStreamReader sr;
	MemoryContext mcxt;
	const SiftColSchema *schema;
	uint32		nsb;			/* units */
	const SiftColSBRef *sbdir;
	void	   *priv;			/* zone arrays, dictionaries, liveness: loaded on demand */
	int			nconn;			/* connections of the schema (col/f1/conn/conn.h) and the stamp of each (lineage 0: the segment holds no value of the parent for it) */
	SiftConnStamp conn[SIFT_CONN_MAX_CONNECTIONS];
	int			nscope;			/* scopes of the schema (col/scope/ffi.h) and the stamps of each, one for each journal of the scope (lineage 0: none): the snapshot of the relations the segment's entries were expanded under */
	SiftConnStamp scope[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
	int			scope_journals[SIFT_SCOPE_MAX];	/* the stamps the segment holds for each scope: 1, or one for each journal of a scope of two paths */
	int			ncut;			/* the leaves the units of a segment cut by a key (SIFT_SEG_BYKEY) are in the order of, most significant first; 0: none recorded (a segment written before SIFT_SEG_CUTREC, or not cut by a key) */
	int			cut[SIFT_COL_CUT_MAX];
} SiftColSegment;
extern SiftColSegment *sift_cseg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt);
extern void sift_cseg_close(SiftColSegment *seg);		/* releases buffers only */
/* The superblocks the immutable segments of the directory cover (an upper bound of their units) */
extern uint64 sift_cseg_dir_units(const SiftDirSnapshot *dir);
extern SiftDirSnapshot *sift_col_dir_read(Relation index, bool scope);
extern SiftDirSnapshot *sift_col_dir_read_segs(Relation index, bool scope);
extern void sift_col_dir_read_families(Relation index, SiftDirSnapshot **entity, SiftDirSnapshot **scope);
extern uint64 sift_cseg_units_len(const SiftColSegment *seg);
extern void sift_cseg_zone(SiftColSegment *seg, int col, uint32 u, SiftCZone *z);
extern const void *sift_cseg_mirror_for(const SiftColSegment *seg, uint32 nextents, uint32 *len);
/*
 * The superblocks the rows of a segment are in, as ascending disjoint ranges [lo, hi], read once and kept with the segment. A unit cut by superblock gives its own; a unit cut by key or
 * by TID range, the blocks from the first to the last of its summary (the whole heap when the segment has none)
 */
typedef struct SiftCSbSpan
{
	uint32		lo;
	uint32		hi;
} SiftCSbSpan;
/* sift.col_verify: the superunit block says what the units say (page masks, sums, cubes); an error otherwise, nothing when the segment has none */
extern void sift_cseg_verify_super(SiftColSegment *seg);
#ifdef SIFT_TESTING
/* tests: one byte of the stream is read as its value xor the mask (sift_test_seg_flip_at UINT64_MAX: none); the span of the superunit block in the stream */
extern uint64 sift_test_seg_flip_at;
extern uint8 sift_test_seg_flip_mask;
#endif
typedef struct SiftPointStream SiftPointStream;
/* The reader of the heap rows that the compact blocks of the global order take their exact keys from (col/f1/seg/probe.c) */
extern void sift_cseg_probe_init(void);
extern bool sift_cseg_dirty(SiftColSegment *seg, uint32 u);
extern uint32 sift_cseg_live_dead(SiftColSegment *seg, uint32 u, uint64 *live);
extern bool sift_cseg_net_has(SiftColSegment *seg, uint32 u, uint32 ndead);
extern bool sift_cseg_net_due(SiftColSegment *seg);
extern StringInfo sift_cseg_net_build(SiftColSegment *seg);
extern uint64 sift_col_net_write(SiftWriteTarget *wt, SiftColSegment *seg, const SiftSegEntry *entry, StringInfo net, int *nextents);
typedef bool (*SiftColFreezeFn) (void *arg, uint32 xmin, uint32 cmin);
extern void sift_cseg_decode_unit_leaves(SiftColSegment *seg, uint32 u, const bool *want, SiftColBatch *dst);
/*
 * The rows of the units that flag an overflow value that hold one and that dead reports gone from the heap (dead to every snapshot) lose
 * their liveness bit, as in a bulk delete: a VACUUM that skips the vacuuming of the indexes never tells the index which rows died, and the flag
 * would stay with them. Caller holds the maintenance lock. Returns the rows cleared.
 */
typedef bool (*SiftCsegDead) (const ItemPointerData *tid, void *arg);
/*
 * The live rows of seg at the heap addresses keys (ascending, once each; idx, when the caller made one for them, finds them in the key-cut units), a unit at a time (units with none are skipped): fn gets the unit, its rows ascending, the addresses they hold in the same
 * order, and how many. No bit is changed; the caller does not hold the maintenance lock and the segment is the one it opened, so a row may die while it looks (a record of it is then no harm).
 */
typedef void (*SiftCsegFoundFn) (uint32 u, const uint32 *rows, const SiftKey *at, uint32 nrows, void *arg);
extern uint64 sift_cseg_verify(SiftColSegment *seg);
extern void sift_cdict_retire(Relation index, const SiftDirSnapshot *snap);
#ifdef SIFT_TESTING
typedef struct SiftTestDamage
{
	int64		blobs,
				intact,
				minmax,
				calendar,
				cut,
				cut_accepted,
				damaged,
				accepted,
				unsound,
				census_cut_odd,
				census_odd;
} SiftTestDamage;
extern void sift_test_cube_damage(const SiftColSchema *sc, const SiftCPaggSpec *spec, const uint8 *blob, uint32 len, const uint8 *eblob, uint32 elen,
								  MemoryContext cx, SiftTestDamage *r);
#endif
static inline bool
sift_cseg_keyed(const SiftSegEntry *e)
{
	return (e->flags & SIFT_SEG_KEYED) != 0 || e->format == SIFT_COL_FORMAT_KEYED;
}
/* ... by the leaves cut[ncut], or by the TIDs for none. A segment cut by superblock is in the order of the TIDs; one cut by TID range (SIFT_SEG_BYTID) is; one cut by a key is in the order of that key and no other */
#ifdef SIFT_TESTING
extern int64 sift_test_cut_probes;	/* sift._test_col_cut_probes(): the segments whose units sift_colk_streams has checked in this backend */
extern bool sift_test_col_loose_inputs;	/* sift.test_col_loose_inputs: sift_colk_streams takes no keyed input as a stream */
extern bool sift_test_col_merge_eager;	/* sift.test_col_merge_eager: a merge of streams reads the first unit of every input before its first row, as before the inputs waited for their key range */
#endif
/* The superblock of unit u of a segment cut by superblock (a unit of a segment cut by key has none: its id is a sequence number) */
static inline uint32
sift_cseg_unit_sb(const SiftColSegment *seg, uint32 u)
{
	Assert(!sift_cseg_keyed(&seg->entry));
	return seg->sbdir[u].id;
}
#endif							/* SIFT_COL_SEG_H */
