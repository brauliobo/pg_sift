/*
 * bm25/posting/int.h - shared between the posting files (posting.c, postw/, pos.c).
 */
#ifndef SIFT_POSTING_INT_H
#define SIFT_POSTING_INT_H

#include "bm25/kernels/kernels.h"
#include "bm25/posting/posting.h"
#include "core/spool.h"

extern float4 sift_post_bmw128_ub_scan(const SiftBmw128 *arr, uint32 n, float4 k1_1mb, float4 k1_b_inv, float4 w_scale);

/* LEB128 at *pp; false when it runs past end */
static inline bool
get_v32(const uint8 **pp, const uint8 *end, uint32 *x)
{
	const uint8 *p = *pp;
	uint32		v = 0;

	for (int s = 0; s < 35; s += 7)
	{
		if (p >= end)
			return false;
		v |= (uint32) (*p & 0x7f) << s;
		if (!(*p++ & 0x80))
		{
			*pp = p;
			*x = v;
			return true;
		}
	}
	return false;
}

/* A position block opened for reading: where its parts are, and the scan of its unary codes */
typedef struct SiftPosBlk
{
	const uint8 *b;
	uint64		nbits;
	uint64		first_bp;		/* of the first positions */
	uint64		end_bp;			/* of the end of them */
	uint64		rb;				/* of the low bits of the gaps */
	uint64		ub;				/* of the unary codes of the gaps */
	uint64		upos;			/* of the code of gap ug, where the last read stopped */
	uint64		ug;
	uint64		uck_g[4];		/* checkpoints of the scan at the gaps of postings 0, 8, 16 and 24, as the reads pass them: a seek back starts from the last one before its gap */
	uint64		uck_pos[4];
	uint8		uck_valid;		/* bit c: checkpoint c is set */
	uint32		k;
	uint32		wf;
	uint32		multi;			/* bit i: posting i has several occurrences */
	uint32		kr;
	uint32		cnt[SIFT_POS_EVERY];
	uint64		gofs[SIFT_POS_EVERY + 1];	/* gaps before each posting */
} SiftPosBlk;

/* A window of the records of a term's position stream, with 8 readable bytes behind it for the bit reads of posblk.c */
typedef struct PosWin
{
	uint8	   *buf;
	uint64		lo;				/* offset in the records */
	Size		len;
	Size		cap;
} PosWin;

/* Growable byte buffer supporting >1 GiB allocations */
typedef struct SiftPosBytes
{
	uint8	   *data;
	Size		len;
	Size		cap;
	MemoryContext mcxt;
} SiftPosBytes;

typedef struct SiftPostWindow
{
	uint32		first;
	uint32		n;
	uint32		row;
	uint32		rows;
	bool		loaded;
	uint32		key[SIFT_POST_WINDOW];
	uint32		base[SIFT_POST_WINDOW + 1];
	union
	{
		uint32		short_off[SIFT_POST_WINDOW + 1];
		uint64		long_off[SIFT_POST_WINDOW + 1];
	}			poff;
	SiftGroupScore score[SIFT_POST_WINDOW];
	uint32		next_nib;
	uint32		next_esc;
	SiftGroupBounds bounds[SIFT_POST_WINDOW];
} SiftPostWindow;

typedef struct SiftPostWinSummary
{
	uint32		row;			/* packed blk_bound rows before this window */
	uint8		max_score_bound;	/* max SiftGroupScore.bound across the window's groups */
} SiftPostWinSummary;

typedef struct SiftPostStream
{
	SiftPostWindow win[2];
	SiftPostWinSummary *wins;	/* [nwin] per-window summary built in stream_scores */
	uint32		nwin;
	uint64		offsets;
	uint64		bases;
	uint64		scores;
	uint64		plen;
	uint32		nrows;
	bool		wide;
	uint64		groups;
	uint64		blkrows;
	uint64		bmw;			/* Format 2.1: stream offset of SiftBmw128[nbmw] */
	uint64		l1;
	uint64		nib;
	uint64		esc;
	uint64		end;
	bool		has_windir;		/* Format 11: GROUPED window directory present */
	uint64		windir;
	uint64		tf_ckpts;
	uint32		ntf_ckpts;
	bool		is_list;		/* Format 11: streamed LIST cursor */
	uint8		list_ob;
	uint32		list_w;
	uint64		list_head_len;
	uint64		list_restarts;
	uint32		nlist_restart;
	uint32		list_span_idx;	/* loaded span index + 1 (0 = none) */
	uint32		list_span_lo;
	uint32		list_span_hi;
	uint64		list_span_prev;
	const sift_grp *(*ls_seek) (sift_cur *, uint32_t);
	uint8	   *payload;
	Size		payload_cap;
	uint8	   *tf;
	Size		tf_cap;
} SiftPostStream;

struct SiftPostingCursor
{
	SiftTermInfo info;
	sift_cur	cur;
	uint8	   *curbuf;
	const uint8 *blob;
	SiftPostStream *stream;
	const SiftGroupScore *gs;	/* GROUPED */
	uint32		ng;
	const uint8 *blkrows;
	const SiftWinDirEnt *windir;	/* Format 11: GROUPED window directory */
	uint32		nwin;
	const SiftTfCkpt *tf_ckpts;	/* Format 11: dense group TF checkpoints */
	uint32		ntf_ckpts;
	const uint8 *list_restarts;	/* Format 11: LIST restart records (4-byte aligned, read via memcpy) */
	uint32		nlist_restart;
	const sift_grp *(*ls_seek) (sift_cur *, uint32_t);
	const SiftBmw128 *bmw;		/* Format 2.1: 128-doc BMW headers (in-memory blob or loaded lazily for stream) */
	uint32		nbmw;
	const uint8 *l1;
	const uint8 *nib;
	const uint8 *esc;
	Size		bloblen;		/* the blob without its position stream */
	SiftStreamReader *sr;		/* the position stream is read on demand */
	bool		uncached;		/* a segment read once: its bytes are not kept by the backend */
	uint64		posoff;			/* its offset in the segment stream */
	uint64		poslen;
	uint32		nck;
	PosWin		win;
	uint32		cblk;			/* position blocks: the block open in bk, + 1 (0 = none) */
	SiftPosBlk	bk;
	SiftTfPos	next;			/* LIST: where the last decoded group ended */
	SiftGroupBounds *bounds;
	int			nbounds;
	MemoryContext mcxt;
};

/* bm25/posblk.c */
extern void sift_posbuf_grow(SiftPosBuf *out, uint32 n);

static inline void
sift_posbuf_reserve(SiftPosBuf *out, uint32 n)
{
	if (n > out->cap)
		sift_posbuf_grow(out, n);
}
extern bool sift_posblk_open(SiftPosBlk *bk, const uint8 *b, uint32 len, uint32 k);
extern bool sift_posblk_get(SiftPosBlk *bk, uint32 i, uint32 *v);
extern void sift_posblk_put(const uint8 *p, Size len, uint32 k, SiftPosBytes *out);
extern Size sift_posblk_stream(BufFile *src, SiftSpool *dst, Size len, uint32 k);
extern bool sift_posblk_record(SiftPosBlk *bk, uint32 i, SiftPosBytes *out);
extern bool sift_posblk_leb(const uint8 *b, uint32 len, uint32 k, SiftPosBytes *out, Size *lend);

/* The keys of a term, as deltas in a spool (bm25/posting/keys.c) */
typedef struct SiftKeySpool
{
	SiftSpool  *sp;
	SiftKey		last;
	uint32		maxoff;
	uint32		n;
} SiftKeySpool;

/* A read of the keys of a spool from its start: head is the next key, n the keys not handed out yet */
typedef struct SiftKeyRead
{
	SiftSpool  *sp;
	uint64		left;			/* bytes of the spool not read yet */
	uint32		at;
	uint32		len;
	uint32		n;
	SiftKey		last;
	SiftKey		head;
	uint8		buf[1024];
} SiftKeyRead;

extern void sift_keyspool_add(SiftKeySpool *ks, const SiftKey *keys, uint32 n);
extern void sift_keyspool_read(SiftKeySpool *ks, SiftKeyRead *r);
/* The keys of the next group (one SIFT_GID) into keys, as many as it has; 0 past the last */
extern uint32 sift_keyspool_group(SiftKeyRead *r, SiftKey *keys);
/* The LIST codec of the n keys: its size, also written to sw when there is one */
extern uint64 sift_keyspool_list(SiftKeySpool *ks, SiftStreamWriter *sw);
/* As sift_keyspool_list, also writing Format 11 SiftListRestart records using tf_restarts (u32[2] nib/esc per restart) */
extern uint64 sift_keyspool_list_restarts(SiftKeySpool *ks, SiftStreamWriter *sw, SiftSpool *tf_restarts, SiftSpool *out_restarts);

#endif							/* SIFT_POSTING_INT_H */
