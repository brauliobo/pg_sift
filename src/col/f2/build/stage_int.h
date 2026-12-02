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
	uint64		key_hi;
	uint64		key_lo;
} SiftLoserNode;

typedef struct SiftLoserTree
{
	int			k;
	int			k_pow2;
	SiftLoserNode *tree;
	StageSliceCursor **cursors;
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
extern void sift_stage_sort_perm(const SiftRowBuf *rb, const SiftPartSpec *spec, int *perm);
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

extern Size sift_f2_stage_stream_begin(BufFile *out, int *fileno, int64 *offset);
extern Size sift_f2_stage_stream_chunk(const SiftRowBuf *rb, const SiftF2StageDel *dels, int ndels, BufFile *out);
extern Size sift_f2_stage_stream_end(BufFile *out);

extern SiftLoserTree *sift_loser_tree_create(MemoryContext cx, StageSliceCursor **cursors, int k, bool keys_cover_order);
extern StageSliceCursor *sift_loser_tree_winner(const SiftLoserTree *lt);
extern void sift_loser_tree_advance(SiftLoserTree *lt, int *exhausted_idx);

#endif							/* SIFT_F2_BUILD_STAGE_INT_H */
