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

/* Opaque Rust-backed per-cursor position cache (`sift_bm25::posting::pos_driver`). */
typedef struct RsPosCache RsPosCache;

/* Growable byte buffer supporting >1 GiB allocations */
typedef struct SiftPosBytes
{
	uint8	   *data;
	Size		len;
	Size		cap;
	MemoryContext mcxt;
} SiftPosBytes;

/* Opaque Rust-backed streamed posting state (`sift_bm25::posting::stream_driver`). */
typedef struct RsPostStream SiftPostStream;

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
	RsPosCache *pos_cache;
	SiftTfPos	next;			/* LIST: where the last decoded group ended */
	SiftGroupBounds *bounds;
	int			nbounds;
	MemoryContext mcxt;
};

/* bm25/posblk.c */
extern void sift_posbuf_grow(SiftPosBuf *out, uint32 n);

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

/* A read of the keys of a spool from its start (backed by Rust `RsKeySpoolRead`). */
typedef struct RsKeySpoolRead RsKeySpoolRead;
typedef struct SiftKeyRead
{
	SiftSpool      *sp;
	RsKeySpoolRead *rs;
	void           *drop;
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
