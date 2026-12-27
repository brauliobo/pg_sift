#ifndef SIFT_QUERY_H
#define SIFT_QUERY_H
extern void (*const sift_vtbl_bm25_host[])(void);
extern void (*const sift_vtbl_bm25_kernels[])(void);
#include "core/sift.h"
#define SIFT_TERM_TAIL	(3 + 16)
typedef enum SiftStemmer
{
	SIFT_STEM_NONE = 0,
	SIFT_STEM_EN,				/* Snowball English (Porter2) */
	SIFT_STEM_TS				/* the dictionaries of a PostgreSQL text search configuration (cfg->tsconfig) */
} SiftStemmer;
typedef struct SiftAnalyzerConfig
{
	bool		case_fold;
	bool		accent_fold;
	uint8		stemmer;		/* SiftStemmer */
	uint8		prefix_len;		/* the bag also holds the first 1..prefix_len characters of every word, SEP prefix */
	uint8		nfields;		/* the bag also holds the words of the first nfields sections apart (SIFT_FIELD_BYTE) */
	char		field_names[SIFT_FIELDS_BYTES];	/* their names, comma separated; not part of the hash */
	char		tsconfig[SIFT_TSCONFIG_BYTES];	/* stemmer SIFT_STEM_TS: the text search configuration, as written in the option */
	bool		keyword;		/* the whole text, folded, is the only token (none when it folds to nothing) */
	uint32		hash;			/* of the version and the fields above (prefix_len, nfields, keyword only when set) */
} SiftAnalyzerConfig;
typedef struct SiftToken
{
	const char *str;
	uint16		len;
	uint32		pos;			/* token ordinal, 0-based */
	uint32		start;			/* byte offsets into the source text */
	uint32		end;
} SiftToken;
typedef struct SiftAnalyzer SiftAnalyzer;
typedef struct SiftTermFreq
{
	const char *term;
	uint16		len;
	uint8		tf;				/* saturated at SIFT_MAX_TF */
	uint32		hash;			/* sift_term_hash(term, len) */
	const uint8 *pos;			/* word terms with positions enabled: the occurrences, see sift_analyze_doc; else NULL */
	uint32		poslen;			/* bytes at pos */
	uint32		ref;			/* the inverted buffer's lookup of the term, see sift_inv_admit */
} SiftTermFreq;
typedef struct SiftTokenStream
{
	const char *text;
	int			len;
	int			off;
	uint32		pos;
} SiftTokenStream;
#define sift_analyzer_config_set ((void (*)(SiftAnalyzerConfig *cfg, bool case_fold, bool accent_fold, SiftStemmer stemmer)) sift_vtbl_bm25_host[7])
#define sift_analyzer_config_set_synthetic ((void (*)(SiftAnalyzerConfig *cfg, int prefix_len, const char *fields)) sift_vtbl_bm25_host[8])
extern int	sift_analyzer_prefix_len(const SiftAnalyzer *a);
extern int	sift_analyzer_field(const SiftAnalyzer *a, const char *name, int len);
extern int	sift_analyzer_nfields(const SiftAnalyzer *a);
extern const char *sift_analyzer_field_names(const SiftAnalyzer *a);
extern int	sift_term_encode_field(char *dst, int field, const char *word, int n);
#define sift_analyze_validate_fields ((void (*)(const char *names)) sift_vtbl_bm25_host[4])
#define sift_analyzer_config_default ((void (*)(SiftAnalyzerConfig *cfg)) sift_vtbl_bm25_host[5])
#define sift_analyzer_config_from_options ((void (*)(const SiftOptions *opts, SiftAnalyzerConfig *cfg)) sift_vtbl_bm25_host[6])
#define sift_analyzer_spare_terms ((SiftTermFreq *(*)(SiftAnalyzer *a, size_t n)) sift_vtbl_bm25_host[12])
extern void sift_analyzer_config_from_index(Relation index, SiftAnalyzerConfig *cfg);
typedef struct SiftTsStem SiftTsStem;
extern SiftTsStem *sift_ts_open(const char *config, MemoryContext mcxt);
extern void sift_ts_begin(SiftTsStem *ts);
extern int	sift_ts_stem(SiftTsStem *ts, char *w, int len);
#define sift_analyzer_create ((SiftAnalyzer *(*)(const SiftAnalyzerConfig *cfg, MemoryContext mcxt)) sift_vtbl_bm25_host[9])
#define sift_analyzer_reset ((void (*)(SiftAnalyzer *a)) sift_vtbl_bm25_host[10])
extern int	sift_analyze_tokens(SiftAnalyzer *a, const char *text, int len, SiftToken **out);
#define sift_analyze_begin ((void (*)(SiftTokenStream *ts, const char *text, int len)) sift_vtbl_bm25_host[0])
#define sift_analyze_next ((bool (*)(SiftAnalyzer *a, SiftTokenStream *ts, SiftToken *tok)) sift_vtbl_bm25_host[2])
#define sift_analyzer_set_positions ((void (*)(SiftAnalyzer *a, bool on)) sift_vtbl_bm25_host[11])
#define sift_analyze_doc ((int (*)(SiftAnalyzer *a, const char *text, int len, SiftTermFreq **out, uint32 *dl)) sift_vtbl_bm25_host[1])
#define sift_field_dl ((void (*)(const SiftTermFreq *terms, int nterms, int nfields, uint16 *dl)) sift_vtbl_bm25_host[16])
extern int	sift_analyze_fold(SiftAnalyzer *a, const char *s, int len, char **out);
#define sift_term_hash64 ((uint64 (*)(const char *term, int len)) sift_vtbl_bm25_host[85])
#define sift_term_hash ((uint32 (*)(const char *term, int len)) sift_vtbl_bm25_host[84])
#define sift_analyze_stem_en ((int (*)(char *w, int len)) sift_vtbl_bm25_host[3])
#include <stddef.h>
#include <stdint.h>
#include "core/cpu.h"
#define SIFT_GROUP_PAGES 256
#define SIFT_MAX_OFF     512
#define SIFT_MAX_W       64
#define SIFT_LIST_BLOCK  256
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
enum { SIFT_VOP_AND, SIFT_VOP_OR, SIFT_VEC_PRED_ANDNOT };
extern const sift_kernels sift_kern_scalar, sift_kern_avx2, sift_kern_avx512, sift_kern_neon;
extern const sift_kernels *sift_k;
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
#define sift_kernels_for ((const SiftKernels *(*)(SiftSimdLevel level)) sift_vtbl_bm25_kernels[11])
#define sift_kernels_init ((void (*)(void)) sift_vtbl_bm25_kernels[12])
#define sift_kern_bm25_init ((void (*)(SiftBm25 *bm, float4 k1, float4 b, float4 avgdl)) sift_vtbl_bm25_kernels[0])
#define sift_kern_idf ((float4 (*)(double ndocs, double df)) sift_vtbl_bm25_kernels[2])
#define sift_kern_term_weight ((float4 (*)(float4 boost, float4 idf, float4 k1)) sift_vtbl_bm25_kernels[3])
#define sift_kern_bound_u8 ((uint8 (*)(const SiftBm25 *ref, uint32 tf, uint32 dl)) sift_vtbl_bm25_kernels[1])
#define sift_kern_ub_weight ((float4 (*)(float4 w, double avgdl_now, double avgdl_ref, int nterms)) sift_vtbl_bm25_kernels[10])
#define sift_kern_tf_encode ((void (*)(uint8 *l1, uint8 *nib, uint8 *esc, SiftTfPos *pos, const uint8 *tf, uint32 count)) sift_vtbl_bm25_kernels[4])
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
#define sift_kern_topk_init ((void (*)(SiftTopK *t, SiftHit *buf, int64 cap, int64 k)) sift_vtbl_bm25_kernels[5])
#define sift_kern_topk_theta ((float4 (*)(const SiftTopK *t)) sift_vtbl_bm25_kernels[8])
static inline bool
sift_kern_topk_admits(const SiftTopK *t, float4 s, SiftKey key)
{
	return t->n < t->k || sift_hit_better(s, key, &t->hit[0]);
}
#define sift_kern_topk_push ((void (*)(SiftTopK *t, float4 s, SiftKey key)) sift_vtbl_bm25_kernels[6])
#define sift_kern_topk_sort ((int64 (*)(SiftTopK *t)) sift_vtbl_bm25_kernels[7])
extern const SiftKernels sift_kernels_scalar;
extern const SiftKernels sift_kernels_avx2;
extern const SiftKernels sift_kernels_avx2_nopdep;	/* microcoded PDEP/PEXT */
extern const SiftKernels sift_kernels_avx512;
extern const SiftKernels sift_kernels_neon;
#define sift_kern_ub_accum ((void (*)(float4 *ub, const uint8 *bounds, float4 w, int n)) sift_vtbl_bm25_kernels[9])
#define BELOW(m, j)	__builtin_popcount((m) & ((1 << (j)) - 1))
#define SIFT_KERN_WORDS(npages)	((npages) * SIFT_OFFMASK_WORDS)
#define SIFT_QUERY_MAX_BYTES	(256 * 1024)
#define SIFT_QUERY_ANY_MAX_BYTES (1024 * 1024)
#define SIFT_MAX_BOOST			1e18
#define SIFT_MAX_REGEX_BYTES	1000	/* as Elasticsearch's max_regex_length */
typedef enum SiftQKind
{
	SQ_TERM,					/* analyzed term */
	SQ_PREFIX,					/* folded literal prefix: foo* */
	SQ_WILDCARD,				/* folded pattern with * and ? */
	SQ_REGEX,					/* POSIX ARE, whole-term match */
	SQ_FUZZY,					/* term~1 / term~2 */
	SQ_PHRASE,					/* analyzed terms, adjacency rechecked */
	SQ_ALL,						/* matches every document with a value: NOT of nothing */
	SQ_AND,
	SQ_OR,
	SQ_NOT,
	SQ_NOTHING					/* matches no document */
} SiftQKind;
typedef struct SiftQNode
{
	SiftQKind	kind;
	float4		boost;			/* 1.0 unless ^n given */
	int			loc;			/* 1-based char position in the source */
	int			fuzzy;			/* SQ_FUZZY: 1 or 2 */
	char	   *text;			/* leaf text (NUL-terminated, length textlen) */
	int			textlen;
	int			nterms;			/* SQ_PHRASE: analyzed terms */
	char	  **terms;
	int		   *termlens;
	int		   *offs;			/* SQ_PHRASE: position of term i from the first (stop words take one); NULL: the terms are adjacent */
	int			nchild;			/* SQ_AND / SQ_OR / SQ_NOT */
	struct SiftQNode **child;
	char	   *fieldname;		/* name: qualifier of a leaf or group, else NULL */
	uint8		field;			/* analyzed leaves: the index field it searches (1..), 0 = all text */
	bool		gram;			/* analyzed SQ_PREFIX of at most the index's prefix_index characters: the term SEP text */
	int			leafno;			/* analyzed leaves: canonical number, else -1 */
	void	   *re;				/* analyzed SQ_REGEX: compiled regex_t */
	int			headlen;		/* analyzed SQ_FUZZY: bytes of the first character, which a term must share */
	pg_wchar   *tail;			/* analyzed SQ_FUZZY: the characters after it, widened once */
	int			ntail;
} SiftQNode;
typedef struct SiftQuery
{
	SiftQNode  *root;
	int			nleaves;
	bool		analyzed;
	bool		needs_recheck;	/* contains a phrase */
} SiftQuery;
#define sift_query_parse ((SiftQuery *(*)(const char *src, int len)) sift_vtbl_bm25_host[56])
#define sift_query_analyze ((SiftQuery *(*)(const SiftQuery *raw, SiftAnalyzer *a)) sift_vtbl_bm25_host[52])
#define sift_query_deparse ((char *(*)(const SiftQuery *q)) sift_vtbl_bm25_host[53])
#define sift_query_leaf_match ((bool (*)(const SiftQNode *leaf, const char *term, int len)) sift_vtbl_bm25_host[54])
#define sift_query_match_doc ((bool (*)(const SiftQuery *q, SiftAnalyzer *a, const char *text, int len)) sift_vtbl_bm25_host[55])
#define sift_query_recheck_doc ((bool (*)(const SiftQuery *q, SiftAnalyzer *a, const char *text, int len)) sift_vtbl_bm25_host[57])
typedef struct SiftPageMatch
{
	BlockNumber blk;
	uint64		offmask[SIFT_OFFMASK_WORDS];
	uint64		sure[SIFT_OFFMASK_WORDS];	/* subset of offmask, only with recheck */
	uint64		attr_sure[SIFT_OFFMASK_WORDS];
	bool		recheck;
} SiftPageMatch;
static inline bool
sift_page_sure(const SiftPageMatch *pm, int off)
{
	return pm->sure[(off - 1) / 64] >> ((off - 1) % 64) & 1;
}
typedef struct SiftMatchIter SiftMatchIter;
#endif /* SIFT_QUERY_H */
