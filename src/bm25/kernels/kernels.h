#ifndef SIFT_KERNELS_H
#define SIFT_KERNELS_H
#include "core/sift.h"
#include "core/cpu.h"
#define SIFT_KERN_SLOTS		(SIFT_OFFMASK_WORDS * 64)
#define SIFT_KERN_PAD		64
typedef struct SiftBm25
{
	float4		k1;
	float4		b;
	float4		avgdl;
	float4		c0;				/* k1 * (1 - b) */
	float4		c1;				/* (k1 * b) / avgdl */
} SiftBm25;
typedef struct SiftTfPos
{
	uint32		rank;			/* next posting = next L1 bit */
	uint32		nib;			/* next nibble */
	uint32		esc;			/* next escape byte */
} SiftTfPos;
typedef struct SiftAttrCodes
{
	uint64		lo1;
	uint64		hi1;
	uint64		lo2;
	uint64		hi2;
	uint64		unk;
	const uint8 *table;
} SiftAttrCodes;
typedef struct SiftKernels
{
	int			(*expand) (uint64 *out, const uint64 *mask, const uint64 *base, const uint64 *rankbits,
						   uint32 pos, int nwords);
	void		(*tf_decode) (uint8 *tf, const uint8 *l1, const uint8 *nib, const uint8 *esc,
							  SiftTfPos *pos, uint32 count);
	void		(*knorm) (float4 *knorm, const uint16 *const *dl, const uint64 *mask, int npages,
						  const SiftBm25 *bm);
	int			(*bm25_accum) (float4 *scores, const uint64 *mask, int npages, const uint8 *tf,
							   const float4 *knorm, float4 w);
	int			(*bm25_sel) (float4 *scores, const uint64 *mask, const uint64 *cand, int npages,
							 const uint8 *tf, const float4 *knorm, float4 w);
	int			(*prune_gt) (uint64 *cand, const float4 *scores, int npages, float4 thr);
	void		(*max_merge) (float4 *scores, const float4 *other, const uint64 *mask, int npages);
	void		(*ub_accum) (float4 *ub, const uint8 *bounds, float4 w, int n);
	int			(*select_gt) (uint16 *slot, float4 *vals, const float4 *scores,
							  const uint64 *mask, int npages, float4 theta);
	void		(*vm_allvisible) (uint64 *pagemask, const uint8 *vmbytes);
	void		(*attr_mask) (uint64 *mask, const uint8 *row, int width, int nslots, const SiftAttrCodes *c);
} SiftKernels;
extern PGDLLIMPORT const SiftKernels *sift_kern;
extern const SiftKernels *sift_kernels_for(SiftSimdLevel level);
extern void sift_kernels_init(void);
extern void sift_kern_bm25_init(SiftBm25 *bm, float4 k1, float4 b, float4 avgdl);
extern float4 sift_kern_idf(double ndocs, double df);
extern float4 sift_kern_term_weight(float4 boost, float4 idf, float4 k1);
extern uint8 sift_kern_bound_u8(const SiftBm25 *ref, uint32 tf, uint32 dl);
extern float4 sift_kern_ub_weight(float4 w, double avgdl_now, double avgdl_ref, int nterms);
extern void sift_kern_tf_encode(uint8 *l1, uint8 *nib, uint8 *esc, SiftTfPos *pos,
								const uint8 *tf, uint32 count);
typedef struct SiftHit
{
	SiftKey		key;
	float4		score;
} SiftHit;
typedef struct SiftLazyHit
{
	SiftKey		key;
	float4		score;
	int32		seg;
} SiftLazyHit;
typedef struct SiftTopK
{
	SiftHit    *hit;
	int64		k;
	int64		n;
	int64		cap;			/* slots of hit, at least k or n + 1 */
	SiftHit    *tie;			/* a tie-inclusive search: the verified hits that tie with the worst kept one and are not kept (rank_search.c) */
	int64		ntie;
	int64		tiecap;
	SiftLazyHit *lazy;			/* ... and the candidates that tie with it and are not verified yet: their score is exact, the verification waits for the final worst score */
	int64		nlazy;
	int64		lazycap;
	float4		floor;			/* the K-th score is at least this: the K-th score of a search that read fewer terms (-infinity: none known) */
} SiftTopK;
static inline bool
sift_hit_better(float4 s, SiftKey key, const SiftHit *h)
{
	return s > h->score || (s == h->score && key < h->key);
}
extern void sift_kern_topk_init(SiftTopK *t, SiftHit *buf, int64 cap, int64 k);
extern float4 sift_kern_topk_theta(const SiftTopK *t);
static inline bool
sift_kern_topk_admits(const SiftTopK *t, float4 s, SiftKey key)
{
	return t->n < t->k || sift_hit_better(s, key, &t->hit[0]);
}
extern void sift_kern_topk_push(SiftTopK *t, float4 s, SiftKey key);
extern int64 sift_kern_topk_sort(SiftTopK *t);
extern const SiftKernels sift_kernels_scalar;
extern const SiftKernels sift_kernels_avx2;
extern const SiftKernels sift_kernels_avx2_nopdep;	/* microcoded PDEP/PEXT */
extern const SiftKernels sift_kernels_avx512;
extern const SiftKernels sift_kernels_neon;
extern void sift_kern_ub_accum(float4 *ub, const uint8 *bounds, float4 w, int n);
#define BELOW(m, j)	__builtin_popcount((m) & ((1 << (j)) - 1))
#define SIFT_KERN_WORDS(npages)	((npages) * SIFT_OFFMASK_WORDS)
#endif	/* SIFT_KERNELS_H */
