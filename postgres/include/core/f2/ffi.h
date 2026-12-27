#ifndef SIFT_CORE_F2_FFI_H
#define SIFT_CORE_F2_FFI_H
extern void (*const sift_vtbl_core_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_manifest[])(void);
extern void (*const sift_vtbl_table_host_pg[])(void);
#include "postgres.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/v2.h"
#include "core/f2/meta.h"
#include "core/sift.h"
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
#define sift_col_delta_encode ((uint32 (*)(uint8 *dst, uint32 cap, const SiftColDeltaTarget *t, TransactionId xmin, CommandId cid, uint8 flags, const SiftColDeltaCol *cols, int ncols)) sift_vtbl_f2_storage_host_pg[22])
#define sift_col_delta_decode_col ((const uint8 *(*)(const uint8 *p, const uint8 *end, SiftColDeltaPatch *out)) sift_vtbl_f2_storage_host_pg[20])
#define sift_col_delta_rec_check ((const char *(*)(const uint8 *rec, uint32 avail)) sift_vtbl_f2_storage_host_pg[28])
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
#define sift_col_delta_batch_add ((void (*)(SiftColDeltaBatch *b, FullTransactionId next, const uint8 *rec)) sift_vtbl_f2_storage_host_pg[14])
#define sift_col_delta_batch_free ((void (*)(SiftColDeltaBatch *b)) sift_vtbl_f2_storage_host_pg[16])
typedef struct SiftColDeltaWriter
{
	void	   *ctx;
	bool		(*append_head) (void *ctx, BlockNumber head, BlockNumber dir_head, SiftColDeltaBatch *b, FullTransactionId next);
	BlockNumber (*dir_data_head) (void *ctx, BlockNumber dir_head);
	BlockNumber (*dir_promote) (void *ctx, BlockNumber data_head, int npages);
	BlockNumber (*dir_add) (void *ctx, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n);
	uint64		(*reserve_gens) (void *ctx, uint32 n);
	BlockNumber (*new_page) (void *ctx, const SiftColDeltaBatch *b, BlockNumber prev, uint16 depth, uint64 gen);
	void		(*commit_anchor) (void *ctx, const SiftColDeltaAnchor *a);
} SiftColDeltaWriter;
#define sift_col_delta_chain_append ((uint32 (*)(const SiftColDeltaWriter *w, SiftColDeltaAnchor *a, SiftColDeltaBatch *b, FullTransactionId next, uint32 max_pages)) sift_vtbl_f2_storage_host_pg[17])
#define sift_col_delta_page_check ((const char *(*)(const char *page)) sift_vtbl_f2_storage_host_pg[25])
static inline const SiftColDeltaPageData *
sift_col_delta_page_hdr(const char *page)
{
	return (const SiftColDeltaPageData *) SiftPageGetData(page);
}
typedef struct SiftColDeltaPageReader
{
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
#define sift_col_delta_chain_read ((const char *(*)(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaChain *out)) sift_vtbl_f2_storage_host_pg[19])
#define sift_col_delta_chain_extents ((SiftExtent *(*)(const SiftColDeltaChain *c, int *n)) sift_vtbl_table_host_pg[7])
extern void sift_col_delta_page_summary(const char *page, SiftColDeltaBatch *seen);
#define sift_col_delta_chain_free ((void (*)(SiftColDeltaChain *c)) sift_vtbl_f2_storage_host_pg[18])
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
extern SiftColDeltaPartMap *sift_col_delta_build_part_map(SiftColDeltaChain *chain, uint64 part_gen, uint32 ngranules, const SiftColDeltaOps *ops, const char **why, const SiftColDeltaMapObserver *observer);
extern SiftColDeltaPartMap *sift_col_delta_build_gran_map_at_cut(SiftColDeltaChain *chain, uint64 part_gen, uint32 ngranules, uint32 granule, uint64 max_cut, const SiftColDeltaOps *ops, const char **why);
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
#define sift_col_delta_patches_of ((void (*)(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm, int16 attnum)) sift_vtbl_f2_storage_host_pg[27])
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
#define sift_epq_ack_matches ((bool (*)(const RelFileLocator *loc, uint64 tid, CommandId cid, const SiftColDeltaLast *last)) sift_vtbl_table_host_pg[10])
extern void sift_epq_init(void);
#define sift_col_delta_merge_records ((uint32 (*)(uint8 *dst, uint32 cap, const uint8 *first, const uint8 *second)) sift_vtbl_f2_storage_host_pg[24])
#define sift_col_delta_patch_bits ((int64 (*)(const SiftColDeltaPatch *p)) sift_vtbl_table_host_pg[8])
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
#define sift_col_delta_recs_init ((void (*)(SiftColDeltaRecs *it, const uint8 *p, const uint8 *end)) sift_vtbl_f2_storage_host_pg[30])
#define sift_col_delta_recs_init_hdrs ((void (*)(SiftColDeltaRecs *it, const uint8 *p, const uint8 *end)) sift_vtbl_f2_storage_host_pg[31])
typedef struct SiftColDeltaMove
{
	uint64		part_gen;
	uint64		new_tid;
	uint32		granule_id;
	uint16		row_ordinal;
} SiftColDeltaMove;
#define sift_col_delta_decode_move ((bool (*)(const SiftColDeltaRecs *it, const uint8 *rec, const SiftColDeltaEntryHdr *h, SiftColDeltaMove *out)) sift_vtbl_f2_storage_host_pg[21])
#define sift_col_delta_recs_next ((bool (*)(SiftColDeltaRecs *it, const uint8 **rec, SiftColDeltaEntryHdr *h)) sift_vtbl_f2_storage_host_pg[32])
#define sift_col_delta_rec_rows ((uint32 (*)(const uint8 *rec)) sift_vtbl_f2_storage_host_pg[29])
#define sift_col_delta_batch_check ((const char *(*)(const uint8 *rec, uint32 avail, SiftColDeltaBatch *summary)) sift_vtbl_f2_storage_host_pg[15])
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
#define sift_col_delta_run_init ((void (*)(SiftColDeltaRun *r)) sift_vtbl_f2_storage_host_pg[34])
#define sift_col_delta_run_feed ((uint32 (*)(SiftColDeltaRun *r, const uint8 *rec, uint8 *out)) sift_vtbl_f2_storage_host_pg[33])
#define SIFT_COL_DELTA_RUN_OUT_BYTES	(2 * SIFT_COL_DELTA_MAX_REC_BYTES)
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/host.h"
#include "col/f2/meta.h"
#include "core/span.h"
#include "utils/rel.h"
#include "core/scan_types.h"
#include "access/visibilitymapdefs.h"
#include "storage/buf.h"
#include "storage/bufpage.h"
#include "storage/relfilelocator.h"
#include "utils/relcache.h"
#include "access/genam.h"
#include "utils/timestamp.h"
#include "col/granule/granule.h"
#include "core/ffi.h"
typedef struct SiftF2Codecs
{
	uint64_t	constant;
	uint64_t	delta;
	uint64_t	packed;
	uint64_t	inlined;
	uint64_t	coded;
} SiftF2Codecs;
typedef struct SiftF2Census
{
	uint64_t	parts;
	uint64_t	granules;
	SiftF2Codecs codecs;
} SiftF2Census;
typedef struct SiftF2Choices
{
	bool		key_order;
	bool		paths;
	bool		scope;
} SiftF2Choices;
#define sift_bits_scatter_valid ((void (*)(uint64 *row_bits, const uint64 *dense_bits, const uint64 *valid_bits, uint32 nrows)) sift_vtbl_core_host[4])
typedef struct SiftWalk
{
	Relation	rel;
	const char *what;			/* the chain, for the report: "the L0 slab chain", ... */
	uint64		steps;
	uint64		bound;
} SiftWalk;
typedef void (*SiftPagesFill) (char *img, int p, const BlockNumber *blks, int n, void *arg);
extern void sift_f2_pages_write(Relation rel, const BlockNumber *blks, int n, SiftPagesFill fill, void *arg);
typedef BlockNumber (*SiftBlkAlloc) (Relation rel, void *arg);
typedef void (*SiftChainFill) (char *img, int from, int cnt, BlockNumber next, void *arg);
typedef BlockNumber (*SiftChainPageFn) (Relation rel, BlockNumber blk, Page page, void *arg);
typedef struct SiftChainReadSpec SiftChainReadSpec;
typedef struct SiftF2Counts
{
	int64		parts;
	int64		slabs;
	int			partitions;
} SiftF2Counts;
typedef bool (*SiftF2PartitionFn) (Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *parts, int nparts, void *arg);
extern bool sift_f2_maintenance_busy(Relation rel);
extern bool sift_f2_l0_backlog_due(Relation rel);
#define sift_f2_quarantine_info ((bool (*)(Relation index, int *sqlerrcode, char *reason, Size reason_len)) sift_vtbl_f2_storage_host_pg[150])
typedef enum SiftF2BlockKind
{
	SIFT_BLK_META,
	SIFT_BLK_DIR,
	SIFT_BLK_LIST,
	SIFT_BLK_PART_TAIL,
	SIFT_BLK_PART,
	SIFT_BLK_PACKED,
	SIFT_BLK_DV,
	SIFT_BLK_SLAB,
	SIFT_BLK_PEND,
	SIFT_BLK_DELTA,
	SIFT_BLK_SCOPE_DIR,
	SIFT_BLK_SCOPE,
	SIFT_BLK_PROJ_DIR,
	SIFT_BLK_PROJ,
	SIFT_BLK_JRNL,
	SIFT_BLK_WIDE,
	SIFT_BLK_TIER,
	SIFT_BLK_FSM_LIST,
	SIFT_BLK_SLAB_FREE,
	SIFT_BLK_FREE,
	SIFT_BLK_POOL,
	SIFT_BLK_STRUCT_PENDING,
	SIFT_NBLK_KINDS
} SiftF2BlockKind;
typedef void (*SiftF2BlockEmit) (void *ctx, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks);
#ifdef SIFT_TESTING
#define SIFT_F2_GATE(phase)		sift_test_phase_wait(phase)
#else
#define SIFT_F2_GATE(phase)		((void) 0)
#endif
typedef struct SiftExtentListPageData
{
	uint32		magic;
	uint16		nentries;
	uint16		flags;
	uint32		crc32c;
	BlockNumber next_blk;
	uint64		part_gen;
	SiftExtent	ext[FLEXIBLE_ARRAY_MEMBER];
} SiftExtentListPageData;
StaticAssertDecl(offsetof(SiftExtentListPageData, ext) == 24, "SiftExtentListPageData header is 24 bytes");
struct SiftUncommittedGuard;
extern SiftExtent *sift_extlist_read(Relation rel, BlockNumber head, uint64 part_gen, uint32 part_id, int n, BlockNumber **pages, int *npages);
typedef struct SiftBulkRun SiftBulkRun;
extern Oid	sift_bulk_run_set_building(Oid relid);
extern bool sift_bulk_run_file_private(Relation rel);
extern bool sift_bulk_run_eligible(Relation rel);
extern SiftBulkRun *sift_bulk_run_begin(Relation rel, const SiftExtent *ext, int next);
extern SiftBulkRun *sift_bulk_run_start_fresh(Relation rel, const SiftExtent *ext, int next);
extern bool sift_bulk_run_fresh(const SiftBulkRun *run, BlockNumber blk);
extern Page sift_bulk_run_page(SiftBulkRun *run);
extern void sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page page);
extern void sift_bulk_run_end(SiftBulkRun *run);
extern void sift_bulk_run_abort(SiftBulkRun *run);
#define SIFT_BULK_PAGES		XLR_MAX_BLOCK_ID
typedef struct SiftPartBulkWriter
{
	Relation	rel;
	int			n, limit;
	Buffer		buf[SIFT_BULK_PAGES];
	PGIOAlignedBlock *page;
} SiftPartBulkWriter;
extern void sift_bulk_extend(Relation rel, const SiftExtent *ext, int next);
extern void sift_bulk_begin(SiftPartBulkWriter *w, Relation rel);
extern Page sift_bulk_page(SiftPartBulkWriter *w, BlockNumber blk);
extern void sift_bulk_end(SiftPartBulkWriter *w);
extern void sift_bulk_abort(SiftPartBulkWriter *w, uint32 holdoff);
typedef struct SiftVisF2Guard
{
	Relation	index;
	uint64		scan_ver;		/* the version of the manifest the parts were read from (or one before it) */
	uint64		checked_ver;	/* the last version the part was found current in: scan_ver when the part is begun */
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint64		part_gen;
	uint64		dv_gen;
	BlockNumber dv_blk;
	uint32		dv_len;			/* the bytes of a vector that takes delta tails and had none when the part was begun: a delta changes them and not the manifest */
	bool		moved;			/* the part is no longer current (or a delta tail it had may be newer than the vector the scan read): the map is not trusted for the rest of it */
	bool		remapped;		/* a column delta moved rows of the part off its range of addresses (sift_vis_f2_desc): the map of that range says nothing of them */
} SiftVisF2Guard;
#define sift_vis_f2_begin ((void (*)(SiftVisF2Guard *g, Relation index, uint64 manifest_ver)) sift_vtbl_f2_storage_host_pg[428])
#define sift_vis_f2_manifest_now ((uint64 (*)(Relation index)) sift_vtbl_f2_storage_manifest[12])
extern void sift_vis_f2_part(SiftVisF2Guard *g, const SiftPartitionEntry *e, const SiftPartDesc *d);
#define sift_vis_f2_desc ((void (*)(SiftVisF2Guard *g, const SiftPartDesc *d)) sift_vtbl_f2_storage_manifest[11])
#define sift_vis_f2_current ((bool (*)(SiftVisF2Guard *g)) sift_vtbl_f2_storage_manifest[10])
typedef struct SiftParPartRef
{
	SiftParPartHdr hdr;
	SiftPartDesc desc;
	uint64		part_id;
	uint64		manifest_gen;	/* where the chain's anchor is read: the partition's list (core/f2/manifest/manifest.h) */
	uint64		manifest_ver;	/* the version of the manifest the leader read the parts at: a participant's visibility fence starts from it */
	SiftColDeltaAnchor col_delta;	/* hydrated column delta anchor (or anchor_none) */
	BlockNumber l0_slab_blk;
	BlockNumber pend_del_blk;
	uint32		g_base;			/* the first granule of the unit, in its part */
	uint32		entry_flags;	/* SIFT_PARTENTRY_* of its partition: a participant reads the column delta chain the partition has, as the serial scan does */
	BlockNumber manifest_blk;
	BlockNumber l0_head;		/* L0 unit anchor (a slab or one shard) */
	BlockNumber pd_head;		/* hydrated pending-delete head (legacy == pend_del_blk; tail-backed == tv.pd_head) */
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint32		cd_view_off;	/* byte offset of the captured column delta directory in the table's parallel view, zero when absent */
} SiftParPartRef;
StaticAssertDecl(offsetof(SiftParPartRef, hdr) == 0, "the scheduler reads the header at the start of a ref");
StaticAssertDecl(sizeof(SiftParPartRef) == 456, "a scan unit fits within eight cache lines");
static inline SiftPartitionEntry
sift_par_part_entry(const SiftParPartRef *ref)
{
	SiftPartitionEntry e = {
		.part_id = ref->part_id,
		.l0_slab_blk = ref->l0_slab_blk,
		.pend_del_blk = ref->pend_del_blk,
		.flags = ref->entry_flags,
		.manifest_gen = ref->manifest_gen,
		.manifest_blk = ref->manifest_blk,
	};
	memcpy(e.key_lo, ref->key_lo, SIFT_BOUND_BYTES);
	return e;
}
static inline SiftPartTailView
sift_par_part_tail_view(const SiftParPartRef *ref)
{
	return (SiftPartTailView) {
		.tail_blk = (ref->entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 ? ref->pend_del_blk : InvalidBlockNumber,
		.l0_head = ref->l0_head,
		.pd_head = ref->pd_head,
		.col_delta = ref->col_delta,
		.tail_backed = (ref->entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0,
		.has_col_delta = (ref->entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0,
	};
}
#define SIFT_RMGR_ID				142
#define SIFT_RMGR_NAME				"pg_sift_table_vm"
#define SIFT_XLOG_VM_SET			0x10	/* bits set on one page of the map, with the horizon the standby must not hold a snapshot below */
#define SIFT_XLOG_CD_APPEND			0x30	/* records of column deltas appended in place to the newest page of a chain (table/f2/col_delta/ffi.h) */
#define SIFT_XLOG_CD_APPEND_ONE		0x40
#define SIFT_XLOG_L0_APPEND			0x50	/* logical L0 micro-slab batch append / new slab page (col/f2/l0/xlog.c) */
#define SIFT_XLOG_PD_APPEND			0x60	/* logical pending-delete append / new pend_del page (col/f2/del/pend_xlog.c) */
#define SIFT_XLOG_STRUCT_REUSE		0x80
#define SIFT_XLOG_CDDIR_APPEND		0xA0	/* in-place append to active SIFT_PT_COL_DELTA_DIR + PartTail anchor (table/f2/col_delta/ffi.h) */
typedef struct SiftXlVmSet
{
	RelFileLocator locator;
	BlockNumber vm_blkno;			/* the page of the map fork */
	TransactionId snapshotConflictHorizon;	/* the newest transaction the bits hide from no snapshot; invalid: none to wait for */
	uint16		nwords;				/* the 64-bit words of the page that change */
	uint8		flags;				/* VISIBILITYMAP_ALL_VISIBLE, with VISIBILITYMAP_ALL_FROZEN where a bit of that kind is set */
	uint8		pad;
} SiftXlVmSet;
StaticAssertDecl(sizeof(SiftXlVmSet) == 24, "SiftXlVmSet must be 24 bytes");
StaticAssertDecl(offsetof(SiftXlVmSet, vm_blkno) == 12, "SiftXlVmSet.vm_blkno at offset 12");
StaticAssertDecl(offsetof(SiftXlVmSet, snapshotConflictHorizon) == 16, "the horizon of SiftXlVmSet sits at byte 16");
StaticAssertDecl(offsetof(SiftXlVmSet, nwords) == 20, "SiftXlVmSet.nwords at offset 20");
StaticAssertDecl(offsetof(SiftXlVmSet, flags) == 22, "SiftXlVmSet.flags at offset 22");
typedef struct SiftXlVmClear
{
	RelFileLocator locator;
	BlockNumber vblock;				/* the virtual block whose bits are cleared */
	uint8		flags;				/* VISIBILITYMAP_VALID_BITS */
	uint8		pad[3];
} SiftXlVmClear;
StaticAssertDecl(sizeof(SiftXlVmClear) == 20, "SiftXlVmClear must be 20 bytes");
StaticAssertDecl(offsetof(SiftXlVmClear, vblock) == 12, "SiftXlVmClear.vblock at offset 12");
StaticAssertDecl(offsetof(SiftXlVmClear, flags) == 16, "SiftXlVmClear.flags at offset 16");
extern void sift_vm_xlog_init(void);
extern bool sift_vm_rmgr_active(void);
extern bool sift_vm_apply_set(Relation rel, Buffer vmbuf, uint8 flags, TransactionId horizon, const uint16 *word_idx, const uint64 *bit_or, int nwords);
extern bool sift_vm_apply_clear(Relation rel, Buffer vmbuf, BlockNumber vblock);
extern void sift_vm_apply_clear_words(Relation rel, Buffer vmbuf, const uint64 *words);
struct XLogReaderState;
extern void sift_l0_xlog_redo(struct XLogReaderState *r);
extern void sift_l0_xlog_desc(StringInfo buf, struct XLogReaderState *r);
#define sift_pd_xlog_redo ((void (*)(struct XLogReaderState *r)) sift_vtbl_f2_storage_host_pg[274])
extern void sift_pd_xlog_desc(StringInfo buf, struct XLogReaderState *r);
extern void sift_fsm_struct_reuse_redo(struct XLogReaderState *r);
extern void sift_cddir_xlog_append_redo(struct XLogReaderState *r);
extern void sift_cddir_xlog_append_desc(StringInfo buf, struct XLogReaderState *r);
#ifdef SIFT_TESTING
#include "access/xlogreader.h"
extern void sift_vm_redo_test(XLogReaderState *r);
#endif
#define SIFT_F2_PHASE_SCAN		11	/* scanning table */
#define SIFT_F2_PHASE_TRACK		14	/* installing change tracking */
#define sift_f2_ambuildphasename ((char *(*)(int64 phase)) sift_vtbl_f2_storage_host_pg[98])
extern SiftF2Choices sift_f2_choices(Relation index);
extern void sift_f2_progress_phase(int phase);
extern void sift_f2_progress_heap(Relation heap);
extern void sift_f2_progress_parts(Relation index, uint64 rows, int parts);
#ifdef SIFT_TESTING
extern void sift_f2_build_add_derived_temp(uint64 bytes);
#endif
typedef struct SiftF2RowTicker
{
	uint32		pending;
} SiftF2RowTicker;
#define sift_f2_progress_rows_flush ((void (*)(SiftF2RowTicker *t)) sift_vtbl_f2_storage_host_pg[149])
extern void sift_f2_progress_scopes(Relation heap, Relation index);
extern void sift_f2_progress_scopes_done(Relation heap, Relation index);
extern void sift_f2_say_build(Relation heap, Relation index, TimestampTz start, uint64 rows, SiftF2Choices choices);
typedef struct SiftF2Trace
{
	Relation	index;
	TimestampTz start;
	uint64		pages_before;
	SiftF2Census before;
	bool		began;
	bool		census;
} SiftF2Trace;
extern void sift_f2_trace_begin(SiftF2Trace *t, Relation index, SiftJob job, bool census);
extern void sift_f2_trace_phase(const SiftF2Trace *t, const char *phase);
extern void sift_f2_trace_step(int64 done, uint64 bytes);
extern void sift_f2_trace_end(SiftF2Trace *t);
extern void sift_f2_say_maintain(const SiftF2Trace *t);
extern void sift_f2_vacuum_progress_total(Relation rel);
typedef struct SiftF2TableTrace SiftF2TableTrace;
extern void sift_f2_table_trace_begin(SiftF2TableTrace *t, Relation rel);
extern void sift_f2_say_table_vacuum(const SiftF2TableTrace *t, Relation rel, int elevel, uint64 removed, uint32 batches, double live, double dead);
extern void sift_fsm_struct_reuse_log(Relation rel, const SiftFsmExtent *ext, uint32 n);
typedef struct SiftQueueDirectory
{
	FullTransactionId min_safexid;
	FullTransactionId children_min;
	uint32		children_count;
	uint32		rank;
	BlockNumber right;
	BlockNumber after;
	BlockNumber repair_tree;
	uint32		repair_path;
} SiftQueueDirectory;
StaticAssertDecl(sizeof(SiftQueueDirectory) <= 3 * sizeof(SiftFsmExtent), "queue directory fits its trailer");
#define FSMM(page)	((SiftFsmMetaPageData *) SiftPageGetData(page))
typedef struct FsmCtx
{
	Relation	rel;
	Buffer		buf0;
	bool		exclusive;		/* the caller holds AccessExclusiveLock on the relation: no scan, and so no reader of an older manifest, exists, whatever the safexid of a retired extent (core/f1/freelist/freelist.c, space mode) */
	FullTransactionId standby_horizon;	/* valid with exclusive: a standby streams, whose queries a scan of this primary does not see, and an extent is reclaimed once its safexid precedes this */
	bool		reclaimed_batch;
	bool		recycled_empty;
	bool		coalesced;		/* sift_fsm_coalesce_lists ran: one bounded pass per call of the allocator */
	bool		in_reclaim;		/* reclaim_locked is under way: it needs pages of the slabs itself and must not be asked to reclaim from inside */
	bool		trim_inner_slabs;
	bool		keep_empty;		/* the slabs with no page in use are not given back (sift_fsm_recycle_empty_slabs): the caller made them to fill them */
	bool		shared;			/* block 0 is held shared: an allocation from the lists, which sift_fsm_ctx_exclusive turns into an exclusive hold where it must */
	FullTransactionId horizon;	/* what the queue of released extents is matured against, taken before block 0 (sift_fsm_ctx_horizon); invalid: nothing in it is matured */
	FullTransactionId standby_lag;	/* the standby-safe horizon taken with it while a physical standby streams (invalid: none streams) */
	bool		vacuum_reading;	/* a VACUUM read lock-free when horizon was taken */
} FsmCtx;
#define sift_fsm_ctx_horizon ((void (*)(FsmCtx *c)) sift_vtbl_f2_storage_manifest[32])
#define sift_fsm_ctx_try ((void (*)(FsmCtx *c, void (*fn)(FsmCtx *, void *), void *arg, uint32 holdoff)) sift_vtbl_f2_storage_host_pg[211])
#define sift_fsm_reclaim_batch ((void (*)(FsmCtx *c)) sift_vtbl_f2_storage_manifest[33])
#define SIFT_UNCOMMITTED_EXT_INLINE		8
#define SIFT_UNCOMMITTED_PART_INLINE	4
typedef struct SiftUncommittedPart
{
	SiftPartDesc desc;
	uint32		part_id;
} SiftUncommittedPart;
typedef struct SiftUncommittedGuard
{
	Relation	rel;
	MemoryContext cx;
	SiftExtent *ext;
	int			next;
	int			cap_ext;
	SiftExtent	ext_inline[SIFT_UNCOMMITTED_EXT_INLINE];
	SiftUncommittedPart *parts;
	int			nparts;
	int			cap_parts;
	SiftUncommittedPart part_inline[SIFT_UNCOMMITTED_PART_INLINE];
	bool		armed;
	bool		may_orphan;
} SiftUncommittedGuard;
extern void sift_uncommitted_guard_init(SiftUncommittedGuard *g, Relation rel);
extern BlockNumber sift_uncommitted_guard_alloc_meta(SiftUncommittedGuard *g, Relation rel);
extern void sift_uncommitted_guard_track_extents(SiftUncommittedGuard *g, const SiftExtent *ext, int n);
extern void sift_uncommitted_guard_track_blocks(SiftUncommittedGuard *g, const BlockNumber *blks, int n);
extern void sift_uncommitted_guard_track_part(SiftUncommittedGuard *g, const SiftPartDesc *d, uint32 part_id);
extern void sift_uncommitted_guard_disarm(SiftUncommittedGuard *g);
extern void sift_uncommitted_guard_abort_quiet(SiftUncommittedGuard *g);
extern void sift_uncommitted_guard_rethrow(SiftUncommittedGuard *g, bool committed);
extern void sift_uncommitted_guard_finish(SiftUncommittedGuard *g, bool committed);
#include "core/pg.h"
typedef struct SiftOwnerStats
{
	uint64		probes;
	uint64		checks;
	uint64		reads;
	uint64		writes;
	uint64		staged;
	uint64		retired;
	uint64		conflicts;
	uint64		publications;
	uint64		list_pages;
	uint64		descriptors;
	uint64		locked_pages;
	uint64		spill_read;
	uint64		spill_written;
	uint64		alloc_pages;
	uint64		alloc_wal;
	uint64		queue_pages;
	uint64		queue_wal;
	uint64		node_wal;
	uint64		peak;
} SiftOwnerStats;
extern SiftOwnerStats sift_owner_stats;
#define sift_manifest_rehome_owners ((bool (*)(Relation rel, BlockNumber cut, uint64 *cursor, int *moved)) sift_vtbl_f2_storage_manifest[55])
#define sift_manifest_require_owners ((void (*)(Relation rel)) sift_vtbl_f2_storage_host_pg[248])
typedef struct SiftManifestBatch SiftManifestBatch;
#define sift_manifest_batch_begin ((SiftManifestBatch * (*)(Relation rel, const SiftPartitionEntry *before, uint64 version, uint32 key_sig)) sift_vtbl_f2_storage_manifest[51])
#define sift_manifest_batch_put ((void (*)(SiftManifestBatch *batch, const SiftPartDesc *part)) sift_vtbl_f2_storage_manifest[54])
#define sift_manifest_batch_expect ((void (*)(SiftManifestBatch *batch, const SiftPartDesc *input, uint32 dv_len)) sift_vtbl_f2_storage_manifest[0])
#define sift_manifest_batch_retire ((void (*)(SiftManifestBatch *batch, const SiftExtent *ext, int n)) sift_vtbl_f2_storage_manifest[1])
#define sift_manifest_batch_publish ((bool (*)(SiftManifestBatch *batch, volatile bool *committed)) sift_vtbl_f2_storage_manifest[53])
#define sift_manifest_batch_end ((void (*)(SiftManifestBatch *batch)) sift_vtbl_f2_storage_manifest[52])
typedef struct SiftManifestWalk
{
	Relation	rel;
	SiftPartitionEntry *inl;
	int			ninl;
	BlockNumber root;
	int			level;
	uint64		version;
	uint32		npartitions;
} SiftManifestWalk;
typedef bool (*SiftManifestPartVisit)(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg);
extern SiftManifestWalk sift_manifest_walk_open(const SiftStructRead *read);
extern bool sift_manifest_walk_partitions(const SiftManifestWalk *walk, SiftManifestPartVisit visit, void *arg);
extern void sift_manifest_walk_close(SiftManifestWalk *walk);
typedef struct SiftSourceDelta
{
	uint64		gen;
	uint64		low;
	uint64		high;
	BlockNumber block;
	uint16		drops;
	uint16		updates;
	uint16		adds;
} SiftSourceDelta;
typedef struct SiftSourceCursor
{
	BlockNumber next;
	uint64		gen;
	uint32		ordinal;
	SiftWalk	chain;
	uint64		reads;
	Size		peak;
	bool		checkpoint;
	Page		image;
	uint16		offset;
	int			depth;
	int			add;
	SiftSourceDelta deltas[SIFT_PARTLIST_DELTA_MAX_DEPTH + 4];
} SiftSourceCursor;
#define SIFT_SOURCE_PAGE_PARTS 16
typedef struct SiftSourcePage
{
	uint32		first;
	uint32		n;
	SiftPartDesc parts[SIFT_SOURCE_PAGE_PARTS];
} SiftSourcePage;
#define sift_source_begin ((void (*)(SiftSourceCursor *cursor, const SiftPartitionEntry *entry)) sift_vtbl_f2_storage_manifest[46])
#define sift_source_next ((bool (*)(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *cursor, SiftSourcePage *page)) sift_vtbl_f2_storage_manifest[48])
#define sift_source_close ((void (*)(SiftSourceCursor *cursor)) sift_vtbl_f2_storage_manifest[47])
#ifdef SIFT_TESTING
extern uint64 sift_test_manifest_partlist_reads;
#endif
static const uint8 sift_mf_zero_bound[SIFT_BOUND_BYTES];
#define sift_mf_recheck_version ((uint64 (*)(const SiftStructRead *read)) sift_vtbl_f2_storage_manifest[66])
extern void sift_mf_xlog_init_page(Relation rel, BlockNumber blk, const char *image);
#define sift_mf_walk_owners ((void (*)(Relation rel, void (*visit) (void *, BlockNumber), void *arg)) sift_vtbl_f2_storage_host_pg[254])
extern void sift_mf_write_image(Relation rel, BlockNumber blk, const char *image);
#endif /* SIFT_CORE_F2_FFI_H */
