/*
 * bm25/postw/int.h - what the files of the term blob writer share (postw.c encodes a term, spool.c stages a large one)
 */
#ifndef SIFT_BM25_POSTW_INT_H
#define SIFT_BM25_POSTW_INT_H

#include "core/host.h"
#include "bm25/kernels/kernels.h"
#include "bm25/posting/posting.h"
#include "bm25/posting/int.h"
#include "core/cmp.h"
#include "core/spill_gate.h"
#include "core/spool.h"

/*
 * The blob of a term staged group by group (SiftPostingWriter.spool_min), so that the memory of a term does not
 * grow with its postings: its keys, the scores of its groups, the three parts of the tf stream and the checkpoints and records
 * of the positions are spools, copied into the segment when the term ends; all but the keys and the records share one budget, which
 * takes the share of the records in a term without positions. Only the current group and the current position block
 * are held for encoding. A term is LIST or GROUPED as in memory (grouped_pays): its codec is encoded out of the keys when it ends.
 */
typedef struct TermSpool
{
	SiftSpoolPool pool;
	SiftKeySpool keys;
	SiftSpool  *l1;
	SiftSpool  *nib;
	SiftSpool  *esc;
	SiftSpool  *ckpt;
	SiftSpool  *pos;
	SiftSpool  *bmw;			/* Format 2.1: completed SiftBmw128 blocks */
	uint64		nstaged;		/* postings staged */
	uint32		nnib;			/* L1 members and escape bytes of the groups staged */
	uint32		nesc;
	uint32		tfnib;			/* nibbles written to the tf stream (nnib once the tf of every group is) */
	uint8		pend_l1;		/* the partial last byte of the L1 bits and of the nibbles */
	uint8		pend_nib;
	uint32		ng;
	SiftSpool  *gs;
	SiftSpool  *rows;			/* the block bound rows of the groups that have one */
	SiftSpool  *windir;			/* Format 11: 8-group window directory */
	SiftSpool  *tf_ckpts;		/* Format 11: dense group TF checkpoints */
	SiftSpool  *list_tf_restarts;	/* Format 11: u32[2] (nib, esc) at each LIST restart rank */
	uint32		nrows;
	uint32		ntf_ckpts;
	uint32		win_in;
	uint32		win_row_prefix;
	uint32		win_last_gid;
	uint8		win_max_bound;
	uint32		list_tf_nib;
	uint32		list_tf_esc;
	uint32		nbmw;			/* SiftBmw128 blocks written to sp->bmw */
	uint8		max_bound;
} TermSpool;

#define TF_PIECE		4096	/* postings of the tf stream encoded at once when staging */
#define POSTW_KEEP		65536	/* postings of a term whose arrays the writer keeps for the next one */

struct SiftPostingWriter
{
	SiftStreamWriter *sw;
	MemoryContext mcxt;
	SiftBm25	ref;
	SiftKey    *keys;
	uint8	   *tf;
	uint8	   *bound;
	uint32		n;
	uint32		cap;
	uint32		grouped_min;	/* df from which the term is GROUPED */
	uint64		expected;	/* live postings when the merge already knows the count */
	uint32		spool_min;		/* GROUPED terms of this many postings or more are staged (0 = never) */
	Size		pos_share;
	int			ctype;			/* container choice of GROUPED terms (SIFT_CT_*) */
	uint32		open_start;		/* first posting of the last group in keys (staging keeps it) */
	TermSpool  *sp;				/* the staging of the current term, once it reached spool_min */
	uint8	   *out;
	Size		outcap;
	uint8	   *pos;			/* position records of the term's postings, back to back (not with sp) */
	Size		poslen;			/* their bytes so far, staged or not */
	Size		poscap;
	uint64	   *ckpt;			/* offset in pos of every SIFT_POS_EVERY-th posting (not with sp) */
	uint32		nck;			/* checkpoints in ckpt */
	bool		haspos;
	bool		posblk;			/* the position stream of a term is written in blocks (segment format 4) */
	bool		fmt64;			/* Format 2.1: 64-bit poff/ckpt + 128-doc BMW headers */
	bool		fmt11;			/* Format 11: window directory, blk_mask, dense TF ckpts, LIST restarts */
	SiftBmw128 *bmw;			/* completed 128-doc BMW blocks in memory (not with sp) */
	uint32		nbmw;
	uint32		bmwcap;
	SiftBmw128	bmw_cur;		/* open 128-doc BMW block being accumulated */
	uint32		bmw_in;			/* postings in bmw_cur (0..127) */
	SiftPosBytes blk;
	SiftPosBytes raw;			/* records of the current position block */
	BufFile    *rawfile;		/* or these records, once a streamed record joined the block (rawstream) */
	Size		rawlen;
	bool		rawstream;
	uint8	   *bound1;			/* bound for tf 1 by dl, for the dls up to nbound1; 0 = not computed */
	uint32		nbound1;
	float4		avgdl;
	float4		avgdl_ref[SIFT_MAX_FIELDS];
	bool		field_length_unknown;
};

#define GROUPED_PAYS(gbytes, lbytes)	((gbytes) * 10 <= (lbytes) * 11)

extern void postw_blob_too_big(bool fmt64);
extern uint8 *postw_out_buf(SiftPostingWriter *w, Size len);
extern void postw_pos_block_end(SiftPostingWriter *w, uint64 rank, uint32 n);
extern void postw_blob_begin(SiftPostingWriter *w, SiftTermInfo *info, SiftPostingHeader header, void *arg);
extern void postw_spool_begin(SiftPostingWriter *w);
extern void postw_spool_stage(SiftPostingWriter *w, uint32 upto);
extern void postw_spool_end(SiftPostingWriter *w, SiftTermInfo *info, SiftPostingHeader header, void *arg);

static inline void
check_blob_size(const SiftPostingWriter *w, uint64 bytes)
{
	if (unlikely(bytes > sift_blob_max(w->fmt64)))
		postw_blob_too_big(w->fmt64);
}

static inline void
ckpt_write_one(SiftSpool *sp, uint64 v, bool fmt64)
{
	uint32		v32 = (uint32) v;

	sift_spool_write(sp, fmt64 ? (const void *) &v : (const void *) &v32, fmt64 ? sizeof(uint64) : sizeof(uint32));
}

/*
 * The score entry of the group of postings [i, j), nib and esc being the L1 members and the escape bytes before it (advanced),
 * and its block bound row when it has one (returns whether it does). Format 11 also populates blk_mask and optional dense TF ckpt.
 */
static pg_attribute_always_inline bool
group_score(const SiftPostingWriter *w, uint32 i, uint32 n, uint32 *end, uint32 *nib, uint32 *esc, SiftGroupScore *gs,
			uint8 *row, uint32 gidx, SiftTfCkpt *ckpt, bool *has_ckpt)
{
	uint8		blk[SIFT_BLKS_PER_SB] = {0};
	uint16		blk_mask = 0;
	bool		tf1 = true;
	uint32		k,
				cnt;

	*gs = (SiftGroupScore) {.nib_base = *nib,.esc_base = *esc};
	for (k = i; k < n && SIFT_GID(w->keys[k]) == SIFT_GID(w->keys[i]); k++)
	{
		int			b = (SIFT_BLK(w->keys[k]) & (SIFT_SB_PAGES - 1)) >> SIFT_BLK_SHIFT;

		blk_mask |= (uint16) (1u << b);
		blk[b] = Max(blk[b], w->bound[k]);
		if (w->tf[k] > 1)
		{
			tf1 = false;
			(*nib)++;
			*esc += w->tf[k] >= 17;
		}
	}
	cnt = k - i;
	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
		gs->bound = Max(gs->bound, blk[b]);
	gs->flags = tf1 ? SIFT_GS_ALL_TF1 : 0;
	gs->blk_mask = w->fmt11 ? blk_mask : 0;
	*has_ckpt = false;
	if (w->fmt11 && !tf1 && cnt >= SIFT_TF_CKPT_MIN)
	{
		uint32		r[3] = {cnt / 4, cnt / 2, (3 * cnt) / 4};
		uint32		nr = 0,
					er = 0,
					ci = 0;

		gs->flags |= SIFT_GS_TF_CKPT;
		*ckpt = (SiftTfCkpt) {.group_idx = gidx};
		for (uint32 m = 0; m < r[2]; m++)
		{
			if (w->tf[i + m] > 1)
			{
				nr++;
				er += w->tf[i + m] >= 17;
			}
			while (ci < 3 && m + 1 == r[ci])
			{
				sift_put_u24(ckpt->nib_rel[ci], nr);
				sift_put_u24(ckpt->esc_rel[ci], er);
				ci++;
			}
		}
		*has_ckpt = true;
	}
	*end = k;
	if (cnt < SIFT_BLKBOUND_MIN)
		return false;
	gs->flags |= SIFT_GS_BLKBOUND;
	memcpy(row, blk, SIFT_BLKS_PER_SB);
	return true;
}

#endif
