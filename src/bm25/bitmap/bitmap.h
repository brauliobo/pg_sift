/*
 * sift_bitmap: ctid posting codec (no PostgreSQL dependency).
 *
 * A posting set is a sorted set of heap tids (block << 16 | offset, offset
 * 1..SIFT_MAX_OFF).  Heap pages are partitioned into aligned groups of 256
 * pages (gid = block >> 8).  Every operation works group by group on a
 * decoded view, sift_grp: a 256-bit page bitmap plus, for each set page in
 * page order, an offset bitmap of w bytes (bit off-1).  Invariant: every set
 * page has a non-zero offset bitmap.
 *
 * Encoded term blob (little endian, 4-byte aligned start):
 *   u8 kind | flags << 4, then
 *   LIST:    u8 ob, varint n, [u8 max ub if tf], Elias-Fano blocks of 256 postings over
 *            key = blk << ob | (off - 1): varint (x0 - previous block's last
 *            key), varint (u - 1), cnt * l low bits, high-bits bitmap of
 *            cnt + ((u - 1) >> l) bits; l = floor(log2(u / cnt))
 *   GROUPED: u8 0[3], u32 n, u32 ng, u32 key[ng] (gid << 8 | ctype), u32 poff[ng + 1],
 *            u32 base[ng + 1], payload; ctype = w | 0x80 if ARRAY, 0xE0 | index of w if PACKED
 *            BITMAP payload: u64 pages[4], popcount(pages) * w bytes
 *            ARRAY payload:  u16 (page << 8 | off - 1) if w <= 32, else
 *                            u32 (page << 16 | off - 1)
 *   tf (flags & SIFT_F_TF): GROUPED adds u8 ub[ng] (max per-posting bound) and
 *            u8 blk[ng][8]: per 16-page block, nibble q = ceil(15 * block max / ub);
 *            both add n tf nibbles
 *            (posting order, low nibble first, 1..15 saturating).
 * Singletons (df == 1) are meant to live inline in the dictionary: open them
 * with sift_cur_tids().
 *
 * Callers own all memory: no allocation inside the library.  The only global
 * state is the kernel dispatch table chosen by sift_init().
 */
#ifndef SIFT_BITMAP_H
#define SIFT_BITMAP_H
#include <stddef.h>
#include <stdint.h>
#include "core/popcount.h"
#define SIFT_GROUP_PAGES 256
#define SIFT_MAX_OFF     512
#define SIFT_MAX_W       64
#define SIFT_LIST_BLOCK  256
/* an Elias-Fano block of a LIST blob: keys x0 + [0, u), cnt postings with l low bits each */
typedef struct
{
	uint64_t x0, u;
	uint32_t cnt, l;
	const uint8_t *lows, *highs, *end;
} ef_blk;
#define SIFT_GRP_BYTES   (SIFT_GROUP_PAGES * SIFT_MAX_W)
#define SIFT_CUR_BUF     (2 * SIFT_GRP_BYTES)
#define SIFT_GRP_MAXTIDS (SIFT_GROUP_PAGES * SIFT_MAX_OFF)
typedef uint64_t sift_tid;
#define SIFT_TID(blk, off) ((uint64_t)(blk) << 16 | (off))
enum { SIFT_LIST = 1, SIFT_GROUPED = 2 };
enum { SIFT_F_TF = 1, SIFT_F_POFF64 = 2 };
enum { SIFT_ISA_SCALAR, SIFT_ISA_AVX2, SIFT_ISA_AVX512, SIFT_NISA };
enum { SIFT_CT_AUTO, SIFT_CT_BITMAP, SIFT_CT_ARRAY, SIFT_CT_PACKED };
typedef struct {
	uint32_t gid;
	uint32_t w;          /* bytes per offset bitmap: 1, 2, 4, 8, 16, ..., 64 */
	uint32_t base;       /* rank of the group's first posting in its term */
	uint32_t n;          /* postings in the group, 0 if not known */
	uint64_t pages[4];
	const uint8_t *off;
} sift_grp;
typedef struct {
	int kind;            /* 0 = smaller of LIST/GROUPED (with bias), else forced */
	int ctype;           /* SIFT_CT_*: container choice inside GROUPED */
	double bias;         /* pick GROUPED when its size <= bias * LIST size (0 = 1.0) */
	int tf;              /* store tf nibbles (requires tf input) */
	int poff64;          /* GROUPED: 64-bit payload offsets (SIFT_F_POFF64) */
} sift_enc_opts;
typedef struct sift_cur sift_cur;
struct sift_cur {
	const sift_grp *(*seek)(sift_cur *c, uint32_t gid);
	sift_grp g;
	int state;           /* 0 unpositioned, 1 positioned, 2 exhausted */
	uint8_t cur_kind;    /* 0 other, 1 grouped, 2 and */
	uint8_t *buf;        /* SIFT_CUR_BUF bytes, caller owned */
	const uint8_t *tf, *ub, *blk;  /* ub: per-group bounds, blk: 16-page block nibbles (GROUPED) */
	const uint8_t *(*group_read)(sift_cur *c, uint64_t off, uint32_t len);
	void (*group_peek)(const sift_cur *c, uint64_t off, uint8_t out[32]);
	uint32_t ub1;               /* term bound (LIST), 255 if unknown */
	union {
		struct {
			const uint8_t *payload, *poff64;
			const uint32_t *key, *poff, *base;
			uint64_t plen;
			uint32_t ng, i, pi, first, total; /* i and pi are absolute, first is the index of key[0] */
			uint8_t poff_is_64;
			uint32_t (*locate)(sift_cur *, uint32_t, uint32_t);
		} gr;
		struct {
			const sift_tid *t;          /* raw tids, or NULL for a LIST blob */
			const uint8_t *p;           /* next LIST block */
			const uint8_t *end;         /* end of the blob */
			uint64_t prev, lim;         /* last key of the block before p; keys are below lim, a power of two */
			uint32_t n, i, bi, bn, w, ob;  /* postings, position, window [bi, bi + bn) of decoded postings */
			ef_blk cb;                  /* the block the window comes from: its first posting cstart, the postings decoded or passed ck, the next slice's size cw, */
			uint32_t cstart, ck, cw;
			uint64_t cpos;              /* and the bit of its high bits after the last posting decoded */
			sift_tid blk[SIFT_LIST_BLOCK];
		} ls;
		struct {
			sift_cur **kid;
			int k;
			sift_cur **hp;          /* OR of more than SIFT_OR_HEAP_MIN kids: k pointers of room for a heap of the kids, NULL without */
			int hlen;               /* hp[0, hlen) is a min-heap on the group each kid is at */
			uint8_t heapified;      /* hp and hlen are current */
			uint64_t est;           /* the postings the cursor can yield at most (cur_est), known when it is made */
		} op;
	};
};
int sift_init(void);                 /* picks the best supported ISA and returns it */
int sift_set_isa(int isa);           /* returns 0 if unsupported */
int sift_isa(void);
const char *sift_isa_name(int isa);
size_t sift_encode_bound(uint32_t n);
size_t sift_encode(const sift_tid *tids, const uint8_t *tf, const uint8_t *ub, uint32_t n, const sift_enc_opts *o, uint8_t *out);
uint32_t sift_blob_n(const uint8_t *blob);
const char *sift_blob_check(const uint8_t *blob, size_t len);
int sift_blob_kind(const uint8_t *blob);
uint32_t sift_tf_quant(uint32_t tf);
/*
 * Raises ERRCODE_DATA_CORRUPTED (the host provides it; it does not return) for bytes a decoder found to be damaged: a length, offset, count
 * or parameter that does not lie inside the blob it came from. Cursors check them at the granularity they read (the blob header, a group,
 * a LIST block), not per posting.
 */
extern void sift_codec_corrupt(const char *what) __attribute__((noreturn));
void sift_cur_blob(sift_cur *c, const uint8_t *blob, size_t len, uint8_t *buf);
void sift_cur_tids(sift_cur *c, const sift_tid *t, uint32_t n, uint8_t *buf);
void sift_cur_and(sift_cur *c, sift_cur **kid, int k, uint8_t *buf);
void sift_cur_or(sift_cur *c, sift_cur **kid, int k, uint8_t *buf);
#define SIFT_OR_HEAP_MIN 8
void sift_cur_or_heap(sift_cur *c, sift_cur **hp);
void sift_cur_andnot(sift_cur *c, sift_cur **kid, uint8_t *buf);   /* kid[0] AND NOT kid[1] */
static inline const sift_grp *sift_seek(sift_cur *c, uint32_t gid) { return c->seek(c, gid); }
const sift_grp *sift_seek_eq(sift_cur *c, uint32_t gid);
static inline const sift_grp *sift_next(sift_cur *c) { return c->seek(c, c->state ? c->g.gid + 1 : 0); }
uint64_t sift_cur_count(sift_cur *c);                  /* 2-way AND/OR use count kernels, no materialization */
size_t sift_tids(sift_cur *c, sift_tid *out);      /* all tids in heap order */
uint64_t sift_grp_count(const sift_grp *g);
uint64_t sift_grp_count_mask(const sift_grp *g, const uint64_t mask[4]);
uint32_t sift_grp_tids(const sift_grp *g, const uint64_t *mask, sift_tid *out);  /* mask may be NULL */
uint64_t sift_grp_and_count(const sift_grp *a, const sift_grp *b);
uint32_t sift_grp_ranks(const sift_grp *src, const sift_grp *sub, uint32_t *rank);
static inline uint32_t sift_tf_at(const sift_cur *c, uint32_t rank) { return c->tf[rank >> 1] >> ((rank & 1) * 4) & 15; }
static inline uint32_t sift_grp_ub(const sift_cur *c) { return c->ub ? c->ub[c->gr.i] : c->ub1; }
#ifndef SIFT_PAGEMASK_WORDS		/* core/sift.h defines it too, as SIFT_SB_PAGES / 64 */
#define SIFT_PAGEMASK_WORDS 4
#endif
#define SIFT_OFFMASK_WORDS  8
size_t sift_chunk_bound(uint32_t npages);   /* for SIFT_CT_AUTO / SIFT_CT_BITMAP */
size_t sift_chunk_encode(const uint64_t pagemask[4], const uint64_t *offmasks, int ctype, uint8_t *out);
const char *sift_chunk_check(const uint8_t *chunk, uint32_t len);   /* NULL, or what is wrong; the readers below take no length: check first */
uint32_t sift_chunk_count(const uint8_t *chunk);
void sift_chunk_pagemask(const uint8_t *chunk, uint64_t pagemask[4]);
uint32_t sift_chunk_offsets(const uint8_t *chunk, const uint64_t pagesel[4], uint64_t *offmasks);  /* returns pages written */
void sift_chunk_grp(const uint8_t *chunk, uint32_t gid, sift_grp *g, uint8_t *buf);              /* zero-copy for bitmaps */
size_t sift_keylist_encode(const sift_tid *t, uint32_t n, uint8_t *out);                          /* a LIST blob */
uint32_t sift_keylist_decode(const uint8_t *blob, size_t len, sift_tid *out);
void sift_offmask_and(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t npages);
void sift_offmask_or(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t npages);
void sift_offmask_andnot(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t npages);
uint64_t sift_offmask_popcount(const uint64_t *a, size_t npages);
typedef struct {
	uint64_t (*popcount)(const uint8_t *p, size_t n);
	void (*and2)(const sift_grp *a, const sift_grp *b, const uint64_t *mask, sift_grp *o, uint8_t *buf);
	void (*or2)(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf);
	void (*andnot)(const sift_grp *a, const sift_grp *b, sift_grp *o, uint8_t *buf);
	uint64_t (*and_count)(const sift_grp *a, const sift_grp *b);
	uint64_t (*count_mask)(const sift_grp *g, const uint64_t *mask);
	uint32_t (*tids)(const sift_grp *g, const uint64_t *mask, sift_tid *out);
	uint32_t (*ranks)(const sift_grp *src, const sift_grp *sub, uint32_t *rank);
	void (*vop)(uint64_t *o, const uint64_t *a, const uint64_t *b, size_t nwords, int op);
	uint64_t (*ef_rank)(const uint8_t *highs, const uint8_t *end, uint64_t h, uint64_t *pos);
	uint32_t (*tids_below)(const sift_tid *t, uint32_t n, uint64_t lim);
	uint32_t (*max_off)(const sift_tid *t, uint32_t n);
	void (*grp_scan)(const sift_tid *t, uint32_t n, uint32_t gid, uint32_t *cnt, uint32_t *npages, uint32_t *maxoff);
	void (*ef_pack)(const sift_tid *t, uint32_t cnt, uint32_t ob, uint64_t x0, uint32_t l, uint8_t *lows, uint8_t *highs);
	void (*om_scan)(const uint64_t *om, uint32_t nwords, uint32_t *count, uint32_t *maxbit);
	void (*postw_stats)(const uint8_t *bound, const uint8_t *tf, uint32_t n, uint8_t *max_bound, uint32_t *nnib, uint32_t *nesc);
	void (*bmw_minmax)(const uint8_t *tf, const uint16_t *dl, uint32_t n, int dl_unknown, uint8_t *max_tf, uint16_t *min_dl);
} sift_kernels;
enum { SIFT_VOP_AND, SIFT_VOP_OR, SIFT_VOP_ANDNOT };
extern const sift_kernels sift_kern_scalar, sift_kern_avx2, sift_kern_avx512, sift_kern_neon;
extern const sift_kernels *sift_k;
#endif
