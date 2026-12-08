/*
 * bm25/dict/fst_int.h - shared internal helpers between fst.c and fst_nfa.c.
 */
#ifndef SIFT_BM25_DICT_FST_INT_H
#define SIFT_BM25_DICT_FST_INT_H

#include "bm25/dict/fst.h"
#include "core/varint.h"

#define FST_FLAG_FINAL		0x01
#define FST_FLAG_FOUT		0x02
#define FST_FLAG_ONE_ARC	0x04
#define FST_ARC_OUT			0x01

/* Optional hash override for collision testing in unit tests */
typedef uint64 (*SiftFstHashFn) (const uint8 *p, Size n);
extern void sift_fst_builder_set_hash(SiftFstBuilder *b, SiftFstHashFn fn);

struct SiftFst
{
	const uint8 *data;
	uint64		len;
	uint64		root_off;
};

typedef struct FstStateHdr
{
	bool		is_final;
	uint64		final_out;
	uint32		narcs;
	const uint8 *arcs;
} FstStateHdr;

typedef struct FstEmit
{
	SiftFstBlockCb cb;
	void	   *arg;
	uint64		last_blk;
	bool		stop;
} FstEmit;

static inline void
fst_emit(FstEmit *e, uint64 blk)
{
	if (e->stop || blk == e->last_blk)
		return;
	e->last_blk = blk;
	if (!e->cb(e->arg, blk))
		e->stop = true;
}

static inline bool
fst_read_state(const SiftFst *fst, uint64 off, FstStateHdr *st)
{
	const uint8 *p,
			   *end;
	uint8		flags;
	uint64		v;

	if (off >= fst->len)
		return false;
	p = fst->data + off;
	end = fst->data + fst->len;
	flags = *p++;
	st->is_final = (flags & FST_FLAG_FINAL) != 0;
	st->final_out = 0;
	if (flags & FST_FLAG_FOUT)
	{
		p = sift_get_varint64_n(p, end, &v);
		if (!p)
			return false;
		st->final_out = v;
	}
	if (flags & FST_FLAG_ONE_ARC)
		st->narcs = 1;
	else
	{
		p = sift_get_varint64_n(p, end, &v);
		if (!p || v > 256)
			return false;
		st->narcs = (uint32) v;
	}
	st->arcs = p;
	return true;
}

static inline const uint8 *
fst_next_arc(const SiftFst *fst, uint64 state_off, const uint8 *p, uint8 *label, uint64 *target, uint64 *out)
{
	const uint8 *end = fst->data + fst->len;
	uint8		af;
	uint64		delta;

	if (end - p < 2)
		return NULL;
	*label = *p++;
	af = *p++;
	p = sift_get_varint64_n(p, end, &delta);
	if (!p || delta == 0 || delta > state_off)
		return NULL;
	*target = state_off - delta;
	if (af & FST_ARC_OUT)
	{
		p = sift_get_varint64_n(p, end, out);
		if (!p)
			return NULL;
	}
	else
		*out = 0;
	return p;
}

extern SIFT_INTERNAL bool sift_fst_scan_nfa(const SiftFst *fst, uint64 start_off, uint64 start_acc,
											const SiftQNode *leaf, FstEmit *em);

#endif							/* SIFT_BM25_DICT_FST_INT_H */
