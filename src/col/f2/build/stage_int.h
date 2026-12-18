/*
 * col/f2/build/stage_int.h - private declarations shared across stage.c, stage_slice.c, loser.c, and stream_write.c.
 */
#ifndef SIFT_F2_BUILD_STAGE_INT_H
#define SIFT_F2_BUILD_STAGE_INT_H

#include "col/f2/build/stage.h"

typedef struct StageSliceHdr
{
	uint32		magic;
	uint32		nchunks;
	uint32		nrows;
	uint32		ndels;
} StageSliceHdr;

typedef struct StageChunkHdr
{
	uint32		comp_len;
	uint32		raw_len;
	uint32		nrows;
	uint32		ndels;
	uint8		alg;
	uint8		pad[3];
} StageChunkHdr;

typedef struct StageColView
{
	bool		all_null;
	const bool *isnull;
	const uint8 *tag;
	const int64 *i;
	const double *f;
	const char **s;
	const uint32 *slen;
	const char **xpay;
	const uint32 *xplen;
	uint32	   *estart;			/* nrows + 1 for group columns; NULL otherwise */
} StageColView;

typedef struct StageScratchSlab
{
	struct StageScratchSlab *next;
	Size		cap;
	Size		used;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} StageScratchSlab;

typedef struct StageSliceCursor
{
	const SiftF2StageSlice *slice;
	const SiftPartSpec *spec;
	const bool *is_group_parent;
	const char *mem_base;
	BufFile    *spill_file;
	bool		owns_file;
	int			next_fileno;
	int64		next_offset;
	Size		mem_off;
	uint32		nchunks;
	uint32		chunk_idx;
	StageChunkHdr *chunk_hdrs;
	bool		streaming;

	char	   *io_buf;
	uint32		io_pos;
	uint32		io_len;
	uint32		io_cap;

	char	   *comp_buf;
	uint32		comp_cap;
	StringInfo	comp_scratch;
	char	   *raw_buf;
	uint32		raw_cap;
	char	   *scratch_buf;
	Size		scratch_used;
	Size		scratch_cap;
	StageScratchSlab *scratch_ovf;
	Size		scratch_ovf_bytes;

	uint32		chunk_nrows;
	uint32		row;
	const uint8 (*keys)[SIFT_BOUND_BYTES];
	const uint64 *tid;
	const uint32 *xmin;
	const uint32 *cmin;
	StageColView *cols;
	uint32		ndels;
	uint32		del_at;
	const SiftF2StageDel *dels;
	bool		all_frozen;
	bool		done;

	uint64		key_hi;
	uint64		key_lo;
} StageSliceCursor;

typedef struct SiftLoserNode
{
	int32		cursor_idx;
	int64		epoch;
	uint64		key_hi;
	uint64		key_lo;
} SiftLoserNode;

typedef struct SiftLoserTree
{
	int			k;
	int			k_pow2;
	SiftLoserNode *tree;
	StageSliceCursor **cursors;
	const SiftCompactCut *cut;
	bool		keys_cover_order;
} SiftLoserTree;

#define STAGE_SLICE_MAGIC		0x53544732U /* "STG2" */

#define STAGE_CHUNK_ALL_FROZEN	(UINT8_C(1) << 0)

#define STAGE_COL_EMPTY			(UINT8_C(1) << 0)
#define STAGE_COL_ALL_NULL		(UINT8_C(1) << 1)
#define STAGE_COL_ALL_VALID		(UINT8_C(1) << 2)
#define STAGE_COL_HAS_TAG		(UINT8_C(1) << 3)
#define STAGE_COL_HAS_XPAY		(UINT8_C(1) << 4)
#define STAGE_COL_EMPTY_GROUP	(UINT8_C(1) << 5)

#define STAGE_ENC_CONST			0
#define STAGE_ENC_U8			1
#define STAGE_ENC_U16			2
#define STAGE_ENC_U32			3
#define STAGE_ENC_RAW			4

typedef struct StageDelHash
{
	const SiftPendDelRec *ended;
	uint32	   *slots;
	size_t		mask;
} StageDelHash;

extern bool *sift_stage_group_parents(MemoryContext cx, const SiftPartSpec *spec);
extern int	sift_stage_find_split_perm(const SiftRowBuf *rb, const int *perm, int lo, int hi, const uint8 *bound);
extern StageDelHash sift_stage_del_hash_build(const SiftPendDelRec *ended, int nended);
extern const SiftPendDelRec *sift_stage_del_hash_find(const StageDelHash *dh, uint64 tid);

extern StageSliceCursor *sift_f2_stage_cursor_open(MemoryContext merge_cx, const SiftF2StageSlice *slice,
												   const SiftPartSpec *spec, const bool *is_group_parent,
												   uint32 io_cap, const void *mem_base, BufFile *spill_file, bool owns_file,
												   StringInfo comp_scratch);
extern void sift_f2_stage_cursor_close(StageSliceCursor *cur);
extern int	sift_f2_stage_cursor_cmp_tail(const StageSliceCursor *a, const StageSliceCursor *b, bool keys_cover_order);
extern void sift_f2_stage_cursor_emit(StageSliceCursor *cur, SiftRowBuf *dst_rb, SiftF2StageDel *del_out, bool *has_del_out);
extern bool sift_f2_stage_cursor_advance(StageSliceCursor *cur);
extern const SiftF2StageSlice *sift_f2_stage_cursor_slice(const StageSliceCursor *cur);
extern Size sift_f2_stage_chunk_scratch(const SiftPartSpec *spec, uint32 nrows, uint32 ndels, uint32 raw_len);

extern Size sift_f2_stage_stream_begin(BufFile *out, int *fileno, int64 *offset);
extern Size sift_f2_stage_stream_chunk(const SiftRowBuf *rb, const SiftF2StageDel *dels, int ndels, BufFile *out);
extern Size sift_f2_stage_stream_end(BufFile *out);

extern SiftLoserTree *sift_loser_tree_create(MemoryContext cx, StageSliceCursor **cursors, int k, bool keys_cover_order,
											  const SiftCompactCut *cut);
extern StageSliceCursor *sift_loser_tree_winner(const SiftLoserTree *lt);
extern void sift_loser_tree_advance(SiftLoserTree *lt, int *exhausted_idx);

/* The two temp files the merges of a participant wider than their fan-in reduce into, pass after pass, and where each pass of a partition ends */
typedef struct StageReduce
{
	BufFile    *files[2];
	int			end_fileno[2];
	int64		end_offset[2];
} StageReduce;

typedef union StageLink
{
	dsa_pointer shared;
	void	   *local;
} StageLink;

typedef struct StageNode
{
	SiftF2StageSlice slice;
	StageLink	next;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} StageNode;

typedef struct StagePosition
{
	int64		offset;
	int			fileno;
} StagePosition;

typedef struct StageHead
{
	StageLink	ram;
	StagePosition disk;
	uint64		weight;
	Size		resident;
	uint32		spilled;
} StageHead;

struct SiftF2Stage
{
	const SiftF2Rel *f;
	SiftCompactCut cut;
	int			epoch_rows;
	const SiftF2BuildRange *splits;
	int			nparts;
	Size		budget;
	Size		work_cap;
	Size		pool_cap;
	Size		pool_used;
	uint64		spilled_slices;
	pg_atomic_uint64 *shared_pool_used;
	bool		parallel;
	bool		direct_spill;
	bool		keys_cover_order;	/* the row keys hold the sort cells and the address: an unkeyed spec has all-zero keys and orders by address */
	SiftPartSpec key_spec;
	SiftCellKind key_kinds[INDEX_MAX_KEYS];
	uint16		key_order[INDEX_MAX_KEYS];
	int			worker_id;
	int			nparticipants;
	dsa_area   *dsa;
	SharedFileSet *fileset;
	SiftF2StageWorkerSlot *slots;
	MemoryContext cx;
	MemoryContext pool_cx;

	/* Per-partition (or per-bucket if nparts > 64) spill files */
	int			nbuckets;
	BufFile   **spill_buckets;

	/* Reusable Phase 1 sort/flush scratch (eliminates per-flush allocations & permute) */
	int		   *perm;
	int			perm_cap;
	StringInfoData slice_buf;
	SiftF2StageDel *dels_tmp;
	int			dels_cap;

	StageHead  *heads;
	StageReduce reduce;

	SiftP1WorkerSummary *p1;
	SiftBuildSharedCodecs *shared_codecs;
#ifdef SIFT_TESTING
	SiftF2StageStats *stats;
#endif
};

static inline uint64
sift_stage_rowbuf_used(const SiftRowBuf *rb)
{
	uint64		slot_alloc = (uint64) rb->max * rb->row_slot_bytes;
	uint64		var_bytes = rb->mem_bytes > slot_alloc ? rb->mem_bytes - slot_alloc : 0;

	return (uint64) rb->n * rb->row_slot_bytes + var_bytes;
}

extern void sift_stage_spill_bucket_name(char *buf, Size len, int bucket_id, int worker_id);
extern void sift_stage_drop_bucket(SiftF2Stage *st, int bucket_id);
extern void sift_f2_stage_claim_order(const SiftF2Stage *st, uint32 *order, uint32 *rem);

typedef struct StageSliceIter
{
	int			part;
	int			worker;
	StageHead	head;
	BufFile    *file;
	SiftF2StageSlice slice;
} StageSliceIter;

extern bool sift_stage_spilled(const SiftF2Stage *st, int part);
extern const SiftF2StageSlice *sift_stage_next(const SiftF2Stage *st, StageSliceIter *it);
extern int sift_f2_stage_collect_slices(const SiftF2Stage *st, int part_idx, SiftF2StageSlice **out, uint64 *total_rows_out);
struct SiftF2UniqueOrdered;
extern void sift_f2_stage_merge_partition(SiftF2Stage *st, SiftF2Build *bs, int part_idx, struct SiftF2UniqueOrdered *unique);
extern int	sift_f2_stage_merge_fanin(const SiftF2Stage *st, const SiftF2StageSlice *slices, int k, bool any_spilled);
extern int	sift_f2_stage_own_fds(Size budget, int k);
extern int	sift_f2_stage_reduce(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *slices, int k, int fanin, const bool *is_group_parent,
								 StageReduce *rd);
extern void sift_stage_free_slice(SiftF2Stage *st, const SiftF2StageSlice *slice);
extern void sift_stage_stats_add_spill(SiftF2Stage *st, uint64 bytes, uint64 files, uint64 slices);

#endif							/* SIFT_F2_BUILD_STAGE_INT_H */
