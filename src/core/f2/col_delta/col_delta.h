#ifndef SIFT_CORE_F2_COL_DELTA_H
#define SIFT_CORE_F2_COL_DELTA_H
#include "postgres.h"
#include "core/bounds.h"
#include "core/runtime.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "col/f2/sink/ext.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/manifest.h"
#include "core/sift.h"
#include "col/f2/gbuf/gbuf.h"
#define SIFT_COL_DELTA_MAX_COLS_PER_REC	32		/* the changed columns of a sift_table record */
#define SIFT_COL_DELTA_MAX_PAYLOAD		3840	/* the bytes of the column headers and values of one record, before the padding */
#define SIFT_COL_DELTA_MAX_REC_BYTES	4096	/* what a record of the format may hold: the bound of a reader */
#define SIFT_COL_DELTA_HIGH_FOLD_BUDGET	(16 * 1024 * 1024)
#define SIFT_COL_DELTA_MAX_PAGES		60000	/* what the 16 bits of the anchor's page count can name (480 MB): no update is admitted to a chain that would pass it; a fold is asked for long before */
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_col_delta;
#define SIFT_COL_DELTA_ENABLED()		(sift_test_col_delta)
#else
#define SIFT_COL_DELTA_ENABLED()		true
#endif
#define SIFT_COL_DELTA_MAGIC			0x43444C54U		/* "CDLT" */
#define SIFT_CDPG_SEALED				(UINT16_C(1) << 0)
typedef struct SiftColDeltaPageData
{
	uint32		magic;
	uint16		flags;			/* SIFT_CDPG_* */
	uint16		nentries;
	uint32		crc32c;			/* at SIFT_PAGE_CRC_OFF */
	BlockNumber prev_blk;		/* the next older page, or InvalidBlockNumber */
	uint16		version;
	uint16		chain_pages;	/* 1 for the oldest page of the chain, one more for each newer one */
	uint32		chain_mask;
	FullTransactionId min_xid;	/* the writers of the records of this page */
	FullTransactionId max_xid;
	uint64		part_gen_bloom;
	uint64		attnum_bloom;
	uint64		tid_bloom;
} SiftColDeltaPageData;
StaticAssertDecl(sizeof(SiftColDeltaPageData) == 64, "SiftColDeltaPageData must be 64 bytes");
StaticAssertDecl(offsetof(SiftColDeltaPageData, crc32c) == SIFT_PAGE_CRC_OFF, "SiftColDeltaPageData.crc32c must sit at SIFT_PAGE_CRC_OFF");
StaticAssertDecl(offsetof(SiftColDeltaPageData, min_xid) == 24, "SiftColDeltaPageData.min_xid must sit at byte 24");
StaticAssertDecl(sizeof(SiftColDeltaPageData) % 8 == 0, "the records of a page start at a multiple of 8 bytes");
StaticAssertDecl(offsetof(SiftPartListPageData, parts) + SIFT_PARTLIST_CAP * sizeof(SiftPartDesc) + sizeof(SiftColDeltaAnchor) <= SIFT_PAGE_PAYLOAD,
				 "SiftColDeltaAnchor must fit in the PartList page behind a full list of parts");
#define SIFT_COL_DELTA_PAGE_ROOM		(SIFT_PAGE_PAYLOAD - sizeof(SiftColDeltaPageData))
/* The three blooms of a page: the part generations it patches, the attributes and the virtual blocks of the rows */
static inline uint64
sift_cd_att_bit(int16 attnum)
{
	return UINT64CONST(1) << ((uint32) attnum & 63U);
}
static inline uint64
sift_cd_tid_bit(uint64 tid)
{
	return sift_tid_block_bit(tid);
}
#define SIFT_CDENT_FLAG_LEAF_ADDR		(UINT8_C(1) << 4)	/* sift_col: col.attnum is a leaf of the index plus one (1..ncols), or SIFT_CD_ATT_TID_REMAP: not a pg_attribute number */
#define SIFT_CDENT_FLAG_TAG_BYTE		(UINT8_C(1) << 5)	/* the pad byte of a column is the tag of its cell when SIFT_CDCOL_HAS_TAG is set */
#define SIFT_CD_ATT_TID_REMAP			((int16) 0)
typedef struct SiftColDeltaEntryHdr
{
	uint64		part_gen;
	uint32		granule_id;
	BlockNumber tid_blk;
	OffsetNumber tid_off;
	uint16		row_ordinal;
	uint16		rec_bytes;		/* the record, header and padding included: a multiple of 8, 32..SIFT_COL_DELTA_MAX_REC_BYTES */
	uint8		ncols;
	uint8		flags;			/* SIFT_CDENT_FLAG_* */
	TransactionId xmin;
	CommandId	cid;
} SiftColDeltaEntryHdr;
StaticAssertDecl(sizeof(SiftColDeltaEntryHdr) == 32, "SiftColDeltaEntryHdr must be 32 bytes with no padding");
StaticAssertDecl(offsetof(SiftColDeltaEntryHdr, xmin) == 24, "SiftColDeltaEntryHdr.xmin must sit at byte 24");
#define SIFT_CDCOL_HAS_TAG				(UINT8_C(1) << 3)	/* the pad byte holds the tag of the cell (needs SIFT_CDENT_FLAG_TAG_BYTE) */
#define SIFT_CDCOL_KEY_ABSENT			(UINT8_C(1) << 4)	/* the leaf of a top-level key of a document: the document has no such key (a null cell; LEAF_ADDR records only) */
typedef struct SiftColDeltaColHdr
{
	int16		attnum;			/* pg_attribute.attnum: it names the column through ADD, DROP and RENAME */
	uint8		flags;
	uint8		pad;
} SiftColDeltaColHdr;
StaticAssertDecl(sizeof(SiftColDeltaColHdr) == 4, "SiftColDeltaColHdr must be 4 bytes");
StaticAssertDecl(sizeof(SiftColDeltaEntryHdr) + SIFT_COL_DELTA_MAX_PAYLOAD + 7 <= SIFT_COL_DELTA_MAX_REC_BYTES, "a record at the payload bound fits the bound of a reader");
StaticAssertDecl(SIFT_COL_DELTA_MAX_REC_BYTES <= SIFT_COL_DELTA_PAGE_ROOM, "a record of the format fits an empty page");
typedef struct SiftColDeltaCol
{
	int16		attnum;
	SiftCellKind kind;
	SiftCell	cell;
	bool		key_absent;
	bool		group_replace;
} SiftColDeltaCol;
typedef struct SiftColDeltaTarget
{
	uint64		part_gen;
	uint32		granule_id;
	uint16		row_ordinal;
	uint64		tid;
} SiftColDeltaTarget;
typedef struct SiftColDeltaPatch
{
	uint16		row_ordinal;
	int16		attnum;
	uint8		flags;			/* SIFT_CDCOL_IS_NULL | the kind | SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_KEY_ABSENT */
	uint8		tag;			/* the tag of the cell when SIFT_CDCOL_HAS_TAG is set, else 0 */
	uint16		vlen;			/* the bytes of a string; 0 for the others */
	union
	{
		int64		i;
		double		f;
		const char *s;
	}			val;
} SiftColDeltaPatch;
static inline uint64
sift_col_delta_hdr_tid(const SiftColDeltaEntryHdr *h)
{
	return ((uint64) h->tid_blk << 16) | h->tid_off;
}
extern uint32 sift_col_delta_encode(uint8 *dst, uint32 cap, const SiftColDeltaTarget *t, TransactionId xmin, CommandId cid, uint8 flags, const SiftColDeltaCol *cols, int ncols);
extern const uint8 *sift_col_delta_decode_col(const uint8 *p, const uint8 *end, SiftColDeltaPatch *out);
extern const char *sift_col_delta_rec_check(const uint8 *rec, uint32 avail);
typedef struct SiftColDeltaBatch
{
	uint8	   *bytes;
	uint32		nbytes;
	uint32		cap;
	uint16		nentries;
	uint16		page_flags;		/* SIFT_CDPG_DIRTY_* of the records */
	uint16		dir_flags;		/* SIFT_CDD_FLAG_* the records add to the directory entry of their page */
	uint64		part_gen;		/* the part of every record, 0 for several */
	uint32		granule_lo;
	uint32		granule_hi;
	FullTransactionId min_xid;
	FullTransactionId max_xid;
	uint64		part_gen_bloom;
	uint64		attnum_bloom;
	uint64		tid_bloom;
} SiftColDeltaBatch;
extern void sift_col_delta_batch_add(SiftColDeltaBatch *b, FullTransactionId next, const uint8 *rec);
extern void sift_col_delta_batch_free(SiftColDeltaBatch *b);
typedef struct SiftColDeltaWriter
{
	void	   *ctx;
	/* The records of b that fit the newest page, appended to it in place and logged as one change, with the widening of its directory entry in dir_head (InvalidBlockNumber: no directory); false when none fits (b is as it was) */
	bool		(*append_head) (void *ctx, BlockNumber head, BlockNumber dir_head, SiftColDeltaBatch *b, FullTransactionId next);
	BlockNumber (*dir_data_head) (void *ctx, BlockNumber dir_head);
	BlockNumber (*dir_promote) (void *ctx, BlockNumber data_head, int npages);
	BlockNumber (*dir_add) (void *ctx, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n);
	uint64		(*reserve_gens) (void *ctx, uint32 n);
	/* A page of its own, of generation gen, for the records of b (at most one page of them) after the page prev, whose depth is depth - 1; its block */
	BlockNumber (*new_page) (void *ctx, const SiftColDeltaBatch *b, BlockNumber prev, uint16 depth, uint64 gen);
	void		(*commit_anchor) (void *ctx, const SiftColDeltaAnchor *a);
} SiftColDeltaWriter;
extern uint32 sift_col_delta_chain_append(const SiftColDeltaWriter *w, SiftColDeltaAnchor *a, SiftColDeltaBatch *b, FullTransactionId next, uint32 max_pages);
extern const char *sift_col_delta_page_check(const char *page);
static inline const SiftColDeltaPageData *
sift_col_delta_page_hdr(const char *page)
{
	return (const SiftColDeltaPageData *) SiftPageGetData(page);
}
typedef struct SiftColDeltaPageReader
{
	/* Copies block blk, a page of the chain checked as such, to dst (BLCKSZ bytes); NULL why on success */
	const char *(*read) (void *ctx, BlockNumber blk, char *dst);
	const char *(*read_dir) (void *ctx, BlockNumber blk, char *dst);
	void	   *ctx;
} SiftColDeltaPageReader;
typedef struct SiftColDeltaPrune
{
	uint64		part_gen;		/* 0: every part */
	bool		by_granule;
	uint32		granule_lo;
	uint32		granule_hi;
	uint64		attnum_bloom;	/* 0: every attribute */
} SiftColDeltaPrune;
typedef struct SiftColDeltaChain
{
	int			npages;
	char	   *arena;			/* npages pages, the oldest first */
	BlockNumber *blks;			/* the block of each */
	int			ndir;			/* the directory pages of an indexed chain */
	BlockNumber *dir_blks;
	int			nchain;			/* the pages the chain has: npages, unless a pruned read left some out */
} SiftColDeltaChain;
extern const char *sift_col_delta_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaChain *out);
extern SiftExtent *sift_col_delta_chain_extents(const SiftColDeltaChain *c, int *n);
extern void sift_col_delta_page_summary(const char *page, SiftColDeltaBatch *seen);
extern void sift_col_delta_chain_free(SiftColDeltaChain *c);
typedef struct SiftColDeltaOps
{
	void	   *ctx;
	bool		(*visible) (void *ctx, TransactionId xmin, CommandId cid);	/* the patch is there for the snapshot (and tells a serializable reader of the writer it cannot see) */
	bool		(*is_current) (void *ctx, TransactionId xid);
	bool		(*in_progress) (void *ctx, TransactionId xid);
	bool		(*is_aborted) (void *ctx, TransactionId xid);
} SiftColDeltaOps;
typedef struct SiftColDeltaGranMap
{
	uint32		granule_id;
	uint32		npatches;		/* of patches: the granule's own */
	uint64		attnum_bloom;	/* of its own patches and of those of under */
	uint64		delta_cut;		/* durable monotonic cut of newest record for this granule */
	SiftColDeltaPatch *patches;	/* ascending by (attnum, row_ordinal), one for each */
	const struct SiftColDeltaGranMap *under;	/* the granule in the map this one lies over: its patches of the cells patches does not name show through; NULL: none */
} SiftColDeltaGranMap;
typedef struct SiftColDeltaPartMap
{
	uint64		part_gen;
	uint64		dirty_attnum_bloom;
	uint64		dirty_tid_bloom;
	uint64		delta_cut;		/* durable monotonic cut of newest record in this map */
	uint32		ngranules;
	uint32		ndirty_granules;
	uint64	   *granule_dirty_bits;
	SiftColDeltaGranMap *grans;	/* ascending by granule_id */
	SiftColDeltaPatch *patch_pool;	/* the own patches of every granule, which the maps of the granules point into */
	uint64		npatches;		/* of patch_pool */
	char	   *strpool;		/* the bytes of the strings of the patches */
	MemoryContext cx;			/* of a shared map: the context that holds all of it, under the cache of core/cachebudget.h; NULL for a map one owner frees */
	SiftLruHold *owners[2];		/* the two snapshot kinds can share a map */
	uint32		refcnt;			/* of a shared map: its holders */
	struct SiftColDeltaPartMap *under;	/* the shared map this one lies over and holds, its granules the under of grans; NULL: the map holds every patch itself */
	int			nlayers;		/* 1 + those of under */
	Size		bytes;			/* of a shared map: what its context and those of the maps beneath it hold, which a shared map never changes */
} SiftColDeltaPartMap;
typedef struct SiftColDeltaMapObserver
{
	uint64	   *pages_read;
	void		(*before_release) (void *arg);
	void	   *arg;
} SiftColDeltaMapObserver;
extern SiftColDeltaPartMap *sift_col_delta_build_part_map(SiftColDeltaChain *chain, uint64 part_gen, uint32 ngranules, const SiftColDeltaOps *ops,
														  const char **why, const SiftColDeltaMapObserver *observer);
extern SiftColDeltaPartMap *sift_col_delta_build_gran_map_at_cut(SiftColDeltaChain *chain, uint64 part_gen, uint32 ngranules, uint32 granule,
																 uint64 max_cut, const SiftColDeltaOps *ops, const char **why);
extern void sift_col_delta_part_map_free(SiftColDeltaPartMap *map);
typedef struct SiftColDeltaCollector SiftColDeltaCollector;
typedef SiftColDeltaCollector *(*SiftColDeltaCollectorForGen) (void *ctx, uint64 part_gen, uint32 granule_id);
extern void sift_col_delta_part_map_unref(SiftColDeltaPartMap *map);
extern const SiftColDeltaGranMap *sift_col_delta_gran_map(const SiftColDeltaPartMap *map, uint32 granule_id);
#define SIFT_COL_DELTA_MAP_LAYERS	4
typedef struct SiftColDeltaPatchIter
{
	int			n;
	const SiftColDeltaPatch *at[SIFT_COL_DELTA_MAP_LAYERS];	/* the newest layer first */
	const SiftColDeltaPatch *end[SIFT_COL_DELTA_MAP_LAYERS];
} SiftColDeltaPatchIter;
extern void sift_col_delta_patches_of(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm, int16 attnum);
extern void sift_col_delta_patches_all(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm);
static inline int
sift_col_delta_cell_cmp(const SiftColDeltaPatch *a, const SiftColDeltaPatch *b)
{
	if (a->attnum != b->attnum)
		return a->attnum < b->attnum ? -1 : 1;
	return a->row_ordinal < b->row_ordinal ? -1 : a->row_ordinal > b->row_ordinal;
}
static inline const SiftColDeltaPatch *
sift_col_delta_patch_next(SiftColDeltaPatchIter *it)
{
	const SiftColDeltaPatch *p = NULL;
	if (it->n == 1)
		return it->at[0] == it->end[0] ? NULL : it->at[0]++;
	for (int i = 0; i < it->n; i++)
		if (it->at[i] != it->end[i] && (p == NULL || sift_col_delta_cell_cmp(it->at[i], p) < 0))
			p = it->at[i];
	for (int i = 0; p != NULL && i < it->n; i++)
		if (it->at[i] != it->end[i] && sift_col_delta_cell_cmp(it->at[i], p) == 0)
			it->at[i]++;
	return p;
}
typedef struct SiftColDeltaLast
{
	bool		found;
	TransactionId xid;
	CommandId	cid;
} SiftColDeltaLast;
extern bool sift_epq_ack_matches(const RelFileLocator *loc, uint64 tid, CommandId cid, const SiftColDeltaLast *last);
extern void sift_epq_init(void);
typedef struct SiftStageColDelta
{
	uint64		part_id;
	uint64		manifest_gen;
	uint64		anchor_tid;
	uint8		key_lo[SIFT_BOUND_BYTES];
	SubTransactionId subxid;
	uint8	   *rec;
} SiftStageColDelta;
typedef struct SiftCdPartBytes
{
	uint64		part_id;
	uint64		bytes;
	bool		used;
} SiftCdPartBytes;
typedef struct SiftColDeltaStage
{
	SiftStageColDelta *items;
	MemoryContext records;
	int			n;
	int			cap;
	uint64		bytes;			/* of the records staged */
	int			sub_items;		/* the records a subtransaction staged: the events of one that staged none are free */
	SiftCdPartBytes *part_bytes_tab;	/* the bytes of each partition: open addressing, a partition keeps its slot */
	uint32		part_bytes_cap;
	uint32		part_bytes_n;
	uint64	   *tids;			/* the address of every row a record was staged for, plus one (open addressing); a released record leaves its row in until the stage is cleared */
	uint32		tids_cap;
	uint32		tids_n;
	bool		flushing;
} SiftColDeltaStage;
extern uint32 sift_col_delta_merge_records(uint8 *dst, uint32 cap, const uint8 *first, const uint8 *second);
struct SiftColDeltaStage;
extern int64 sift_col_delta_patch_bits(const SiftColDeltaPatch *p);
struct SiftGranuleColDigest;
#define SIFT_CDENT_FLAG_BATCH			(UINT8_C(1) << 7)	/* the record holds the rows of a run, see above */
typedef struct SiftColDeltaRecs
{
	const uint8 *p;				/* the next record of the page */
	const uint8 *end;
	const uint8 *rows;			/* the batch being read: where its next row starts, NULL when none */
	const uint8 *rows_end;
	SiftColDeltaEntryHdr bh;	/* its header */
	uint32		left;			/* its rows left */
	uint32		prev_ord;
	uint64		prev_tid;
	int			ncols;
	int16		attnum[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	uint8		cflags[SIFT_COL_DELTA_MAX_COLS_PER_REC];	/* SIFT_CDCOL_PACK_FLAGS of each column */
	int64		prev_i[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	const uint8 *prev_s[SIFT_COL_DELTA_MAX_COLS_PER_REC];	/* the string of the row before, with its length */
	uint16		prev_slen[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	SiftColDeltaCol cols[SIFT_COL_DELTA_MAX_COLS_PER_REC];	/* the columns of the row of the batch last read */
	bool		hdrs_only;		/* the rows of a batch come as their headers, with no record */
	uint8		buf[SIFT_COL_DELTA_MAX_REC_BYTES];	/* the record of a row of a batch, until the next */
} SiftColDeltaRecs;
extern void sift_col_delta_recs_init(SiftColDeltaRecs *it, const uint8 *p, const uint8 *end);
extern void sift_col_delta_recs_init_hdrs(SiftColDeltaRecs *it, const uint8 *p, const uint8 *end);
typedef struct SiftColDeltaMove
{
	uint64		part_gen;
	uint64		new_tid;
	uint32		granule_id;
	uint16		row_ordinal;
} SiftColDeltaMove;
extern bool sift_col_delta_decode_move(const SiftColDeltaRecs *it, const uint8 *rec,
									   const SiftColDeltaEntryHdr *h, SiftColDeltaMove *out);
extern bool sift_col_delta_recs_next(SiftColDeltaRecs *it, const uint8 **rec, SiftColDeltaEntryHdr *h);
extern uint32 sift_col_delta_rec_rows(const uint8 *rec);
extern const char *sift_col_delta_batch_check(const uint8 *rec, uint32 avail, SiftColDeltaBatch *summary);
typedef struct SiftColDeltaRun
{
	uint32		nrows;
	uint32		nbytes;			/* of the rows */
	uint32		prev_ord;
	uint64		prev_tid;
	SiftColDeltaEntryHdr first;	/* the header of the first row */
	int16		attnum[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	uint8		cflags[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	int64		prev_i[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	int32		prev_soff[SIFT_COL_DELTA_MAX_COLS_PER_REC];	/* where in rows the string of the row before starts, -1 for none */
	uint16		prev_slen[SIFT_COL_DELTA_MAX_COLS_PER_REC];
	uint8		rows[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint8		single[SIFT_COL_DELTA_MAX_REC_BYTES];	/* the first record as it came, for a run of one */
} SiftColDeltaRun;
extern void sift_col_delta_run_init(SiftColDeltaRun *r);
extern uint32 sift_col_delta_run_feed(SiftColDeltaRun *r, const uint8 *rec, uint8 *out);
#define SIFT_COL_DELTA_RUN_OUT_BYTES	(2 * SIFT_COL_DELTA_MAX_REC_BYTES)
#endif	/* SIFT_CORE_F2_COL_DELTA_H */
