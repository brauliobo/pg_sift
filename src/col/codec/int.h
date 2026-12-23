/*
 * col/codec/int.h - shared between col/codec/codec.c and the per-level kernel files (the vertical bit-packing layout and the tables), and between
 * the files of the codec itself: codec.c (decode, filters), codec_parse.c, codec_write.c, codec_policy.c, codec_blob.c.
 */
#ifndef SIFT_COLCODEC_INT_H
#define SIFT_COLCODEC_INT_H

#include "col/codec/codec.h"
#include "core/par/arena.h"
#include "core/par/sbuf.h"

extern const SiftCcKernels sift_cc_kernels_scalar;
extern const SiftCcKernels sift_cc_kernels_avx2;
extern const SiftCcKernels sift_cc_kernels_avx512;

#if defined(SIFT_HAVE_NEON)
extern const SiftCcKernels sift_cc_kernels_neon;
extern void sift_cc_unpack32_neon(const uint32 *src, uint32 W, uint32 rows, uint32 base, uint32 *dst);
extern void sift_cc_pack32_neon(const uint32 *src, uint32 W, uint32 rows, uint32 *dst);
extern void sift_cc_i64_stats_delta_neon(const int64 *v, uint32 n, int64 *mn, int64 *mx, int64 *dmin, int64 *dmax, uint32 *nruns);
extern void sift_cc_sub_base_u32_neon(const int64 *v, uint32 n, int64 base, uint32 *dst);
extern void sift_cc_delta_u32_neon(const int64 *v, uint32 n, int64 dmin, uint32 *dst);
extern void sift_cc_unpack_range32_neon(const uint32 *src, uint32 W, uint32 rows, uint32 lo, uint32 span, uint64 *bits);
extern void sift_cc_prefix32_neon(const uint32 *a, uint32 n, uint32 *dst, uint32 first, uint32 add);
extern void sift_cc_prefix64_neon(const uint32 *a, uint32 n, int64 *dst, int64 first, int64 add);
extern uint32 sift_cc_max32_neon(const uint32 *a, uint32 n);
extern void sift_cc_alp_keys_f8_neon(int64 *dst, const uint32 *u, uint32 n, int64 dbase, double div);
extern void sift_cc_alp_keys_f4_neon(int64 *dst, const uint32 *u, uint32 n, int64 dbase, float div);
extern void sift_cc_rle_expand32_neon(const uint32 *vals, const uint32 *lens, uint32 nruns, uint32 *dst);
extern void sift_cc_scale32_neon(uint32 *a, uint32 n, uint32 base, uint32 mul);
extern void sift_cc_scale64_neon(int64 *a, uint32 n, int64 base, int64 mul);
extern void sift_cc_alp_f8_neon(double *dst, const uint32 *u, uint32 n, int64 dbase, double div);
extern void sift_cc_alp_f4_neon(double *dst, const uint32 *u, uint32 n, int64 dbase, float div);
extern void sift_cc_range_u8_neon(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u16_neon(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u32_neon(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u64_neon(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_for_i64_u8_neon(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u16_neon(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u32_neon(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u64_neon(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u8_neon(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u16_neon(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u32_neon(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u64_neon(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_gather_u32_neon(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst);
extern void sift_cc_f8_from_keys_neon(int64 *a, uint32 n);
extern void sift_cc_bss_decode_f8_neon(const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out);
extern void sift_cc_bss_encode_f8_neon(const double *vals, uint32 n, uint8 *planes);
extern void sift_cc_bytes_to_bits_neon(const uint8 *flags, uint32 n, bool invert, uint8 *out);
extern uint32 sift_cc_count_nonzero_u8_neon(const uint8 *a, uint32 n);
extern bool sift_cc_alprd_decode_f8_neon(const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
										 const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
										 uint32 k0, uint32 n, double *out);
#endif

#if defined(__clang__)
#define SIFT_CC_UNROLL(n)	_Pragma("clang loop unroll(full)")
#else
#define SIFT_CC_UNROLL(n)	SIFT_CC_PRAGMA(GCC unroll n)
#define SIFT_CC_PRAGMA(x)	_Pragma(#x)
#endif

#define SIFT_CC_BIT_WORDS(n) (((uint32) (n) + 63) / 64)

static inline uint64
sift_cc_bit_tail(uint32 n, uint32 w)
{
	uint32		r = n - w * 64;

	return r >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << r) - 1;
}

static inline void
sift_cc_zero_pad(uint64 *bits, uint32 from, uint32 n)
{
	for (uint64 w = from; w < SIFT_COL_NWORDS(n); w++)
		bits[w] = 0;
}

#define SIFT_CC_WORDS_OF(T, a, n, bits, word, ...) \
	do { \
		const T    *p_ = (a); \
		uint32		i_ = 0; \
		for (; i_ + 64 <= (n); i_ += 64) \
			(bits)[i_ / 64] = word(p_ + i_, __VA_ARGS__); \
		if (i_ < (n)) \
		{ \
			T			tmp_[64]; \
			uint32		r_ = (n) - i_; \
			memcpy(tmp_, p_ + i_, r_ * sizeof(T)); \
			memset(tmp_ + r_, 0, (64 - r_) * sizeof(T)); \
			(bits)[i_ / 64] = word(tmp_, __VA_ARGS__) & sift_cc_bit_tail(n, i_ / 64); \
		} \
	} while (0)

#define SIFT_CC_BITS_OF(T, a, n, bits, word, ...) \
	do { \
		SIFT_CC_WORDS_OF(T, a, n, bits, word, __VA_ARGS__); \
		sift_cc_zero_pad(bits, SIFT_CC_BIT_WORDS(n), n); \
	} while (0)

extern void sift_cc_range_u8_scalar(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u16_scalar(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u32_scalar(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u64_scalar(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_for_i64_u8_scalar(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u16_scalar(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u32_scalar(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u64_scalar(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u8_scalar(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u16_scalar(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u32_scalar(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u64_scalar(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_gather_u32_scalar(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst);
extern void sift_cc_f8_from_keys_scalar(int64 *a, uint32 n);
extern void sift_cc_bss_decode_f8_scalar(const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out);
extern void sift_cc_bss_encode_f8_scalar(const double *vals, uint32 n, uint8 *planes);
extern void sift_cc_bytes_to_bits_scalar(const uint8 *flags, uint32 n, bool invert, uint8 *out);
extern uint32 sift_cc_count_nonzero_u8_scalar(const uint8 *a, uint32 n);
extern bool sift_cc_alprd_decode_f8_scalar(const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
										   const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
										   uint32 k0, uint32 n, double *out);
#if defined(__x86_64__)
extern void sift_cc_range_u8_avx2(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u16_avx2(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u32_avx2(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u64_avx2(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_for_i64_u8_avx2(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u16_avx2(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u32_avx2(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u64_avx2(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_sel_u64_avx2(const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
extern void sift_cc_gather_u32_avx2(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst);
extern void sift_cc_f8_from_keys_avx2(int64 *a, uint32 n);
extern void sift_cc_bss_decode_f8_avx2(const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out);
extern void sift_cc_bss_encode_f8_avx2(const double *vals, uint32 n, uint8 *planes);
extern void sift_cc_bytes_to_bits_avx2(const uint8 *flags, uint32 n, bool invert, uint8 *out);
extern uint32 sift_cc_count_nonzero_u8_avx2(const uint8 *a, uint32 n);
extern bool sift_cc_alprd_decode_f8_avx2(const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
										 const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
										 uint32 k0, uint32 n, double *out);
extern void sift_cc_range_u8_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u16_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u32_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_range_u64_avx512(const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
extern void sift_cc_for_i64_u8_avx512(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u16_avx512(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u32_avx512(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_for_i64_u64_avx512(const void *a, uint32 n, int64 base, int64 *dst);
extern void sift_cc_gather_u32_avx512(const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst);
extern void sift_cc_f8_from_keys_avx512(int64 *a, uint32 n);
extern void sift_cc_bytes_to_bits_avx512(const uint8 *flags, uint32 n, bool invert, uint8 *out);
extern uint32 sift_cc_count_nonzero_u8_avx512(const uint8 *a, uint32 n);
#endif

/* Rows of 32 values for n values */
#define SIFT_CC_ROWS(n)		(((uint64) (n) + 31) >> 5)

/* u32 words of n values bit-packed at width W in the vertical layout: full blocks of 32 rows take 32 * W, a tail of R rows 32 * ceil(R * W / 32) */
static inline uint64
sift_cc_words(uint32 n, uint32 W)
{
	uint64		rows = SIFT_CC_ROWS(n),
				w = (rows / 32) * 32 * W;

	if (rows % 32)
		w += 32 * (((rows % 32) * W + 31) / 32);
	return w;
}

static inline uint32
sift_cc_bits_of(uint64 x)
{
	uint32		w = 0;

	for (; x; x >>= 1)
		w++;
	return w;
}

static inline uint32
sift_cc_ld32(const uint32 *p)
{
	uint32		x;

	memcpy(&x, p, sizeof(x));
	return x;
}

/* The decimal exponents of the ALP node: 10^e exactly as double and float (e <= 18, resp. 10) */
extern const double sift_cc_p10[19];
extern const float sift_cc_p10f[11];
#define SIFT_CC_ALP_EMAX_F8	18
#define SIFT_CC_ALP_EMAX_F4	10

#define CC_CORRUPT(...) \
	SIFT_FAIL_CORRUPT("invalid column chunk: " __VA_ARGS__)

#define CC_UPGRADE_HINT \
	"Install, on every node that reads the index, the pg_sift release that wrote it (built with lz4 and zstd when a compression algorithm is missing)."

extern void *cc_alloc(MemoryContext cx, size_t n);

#define CC_BIT(tag)			(1 << (tag))
#define CC_NHDR				16
#define CC_RUP8(x)			(((size_t) (x) + 7) & ~(size_t) 7)
#define CC_CAP32(n)			((size_t) SIFT_CC_CAP32(n))

static inline uint32
get32(const uint8 *p)
{
	uint32		x;

	memcpy(&x, p, 4);
	return x;
}

static inline int64
get64(const uint8 *p)
{
	int64		x;

	memcpy(&x, p, 8);
	return x;
}

static inline void
clear_tail(uint64 *bits, uint32 n)
{
	if (n % 64)
		bits[n / 64] &= (UINT64CONST(1) << (n % 64)) - 1;
}

static inline uint32
rows_for(uint32 n)
{
	return (uint32) SIFT_CC_ROWS(n);
}

typedef enum CcRole
{
	CCR_HOT,					/* streams a scan filters */
	CCR_COLD					/* dictionaries, blobs, exception lists */
} CcRole;

typedef struct CcW
{
	const SiftCcPolicy *pol;
	SiftCcKind	kind;			/* of the root node; children are plain integers */
} CcW;

/* What the choice of a node reads of the values it codes */
typedef struct CcStats
{
	int64		min,
				max;
	uint64		range;			/* max - min */
	int64		dmin,
				dmax;			/* of v[i] - v[i - 1] */
	uint64		drange;
	uint32		nruns;
	bool		same;
} CcStats;

/* The low B bytes of v[i] - base for each value, one after the other: each value is stored whole, the next one over its high bytes */
static inline void
cc_put_widths(StringInfo s, const int64 *v, uint32 n, int64 base, uint32 B)
{
	char	   *p;

	sift_sb_need(s, (int) ((Size) n * B + 8));
	p = s->data + s->len;
	for (uint32 i = 0; i < n; i++)
	{
		uint64		x = (uint64) v[i] - (uint64) base;

		memcpy(p + (Size) i * B, &x, 8);
	}
	s->len += (int) ((Size) n * B);
	s->data[s->len] = '\0';
}

typedef struct CcZTry
{
	int			alg;
	char	   *buf;
	Size		len;
	double		cost;
} CcZTry;

typedef struct CcNode
{
	uint8		tag;
	uint8		alg;
	uint8		kind;
	uint8		W,
				B,
				e;
	uint32		n;
	int64		base,			/* FORBIT, FORBYTE; CONST value; DELTA first */
				mind,
				dmin,
				dmax;
	uint32		nruns,
				d,
				nexc;
	const uint8 *words;			/* packed words (FORBIT, DELTA) or bytes (FORBYTE) */
	const uint8 *chk;
	const uint8 *ekeys;
	struct CcNode *a,
			   *b;
	uint32	   *rstart;			/* RLE: nruns + 1 */
	int64	   *dict;			/* DICT: d, ascending */
	uint8	   *wrap;
	uint32	   *pos;			/* ALP: nexc, ascending */
} CcNode;

struct SiftCc
{
	bool		arena;
	SiftCcKind	kind;
	uint32		n;
	int64		min,
				max;
	uint8		flags;
	CcNode	   *root;
};

static inline const CcNode *
unwrap(const CcNode *nd)
{
	while (nd->tag == SIFT_CCN_WRAP)
		nd = nd->a;
	return nd;
}

/* The writer (codec_write.c) the blobs use */
extern void put32(StringInfo s, uint32 x);
extern void check_policy(const SiftCcPolicy *pol);
extern bool wrap_choose(const CcW *w, const uint8 *raw, uint32 rawlen, CcRole role, CcZTry *best);
extern bool wrap_choose_scan(const CcW *w, const uint8 *raw, uint32 rawlen, CcZTry *z, SiftCcScan *scan);
extern int	enc_node(const CcW *w, StringInfo out, const int64 *v, uint32 n, int depth, CcRole role);
extern void cc_put_head(StringInfo s, uint8 tag, uint8 aux, uint32 f1);
extern void cc_put64(StringInfo s, int64 x);
extern void cc_emit_forbyte(StringInfo out, const int64 *v, uint32 n, int64 base, uint32 B);
extern void cc_emit_wrap(StringInfo out, const CcZTry *z, uint32 rawlen);

/* The nodes DELTA_BYTE and BSS and the cold-tier choice of a leaf (codec_cold.c) */
extern bool cc_cold_active(const CcW *w, CcRole role);
extern int	cc_cold_leaf(const CcW *w, StringInfo out, int start, const int64 *v, uint32 n, const CcStats *st, int tag, uint32 W, CcRole role);
extern size_t cc_parse_delta_byte(const uint8 *p, size_t avail, uint32 n, CcNode *nd);
extern size_t cc_parse_bss(const uint8 *p, size_t avail, uint32 n, CcNode *nd);
extern void cc_delta_byte_decode(const CcNode *nd, int64 *dst);
extern void cc_delta_byte_decode_u32(const CcNode *nd, uint32 off, uint32 *dst);
extern void cc_delta_byte_block(const CcNode *nd, uint32 b, uint32 upto, int64 *run);
extern int64 cc_delta_byte_get(const CcNode *nd, uint32 i);
extern void cc_bss_decode(const CcNode *nd, int64 *dst);
extern void cc_bss_decode_u32(const CcNode *nd, uint32 off, uint32 *dst);
extern void cc_bss_range(const CcNode *nd, uint32 s, uint32 len, int64 *dst);
extern int64 cc_bss_get(const CcNode *nd, uint32 i);

/* The parser of a chunk (codec_parse.c) the blobs use */
extern void need(size_t have, size_t want);
extern void cc_node_free(CcNode *n);
extern CcNode *parse_node(MemoryContext cx, SiftCcKind kind, const uint8 *p, size_t avail, uint32 n, int depth, size_t *used);

/* Decoding and the bit helpers (codec.c) the parser and the blobs use */
extern void nd_u32(const CcNode *nd, int64 sub, uint32 *dst);
extern void nd_i64(const CcNode *nd, int64 *dst);
extern void forbyte_u32(const CcNode *nd, uint32 off, uint32 *dst);
extern void sift_cc_set_ones(uint64 *bits, uint32 n);

static inline size_t
sift_cc_pack_stride(uint32 R, uint32 W)
{
	return R == 32 ? (size_t) 32 * W : (size_t) 32 * ((R * W + 31) / 32);
}

static inline void
sift_cc_fill_u32(uint32 *dst, uint32 rows, uint32 base)
{
	for (uint64 i = 0; i < (uint64) rows * 32; i++)
		dst[i] = base;
}

static inline void
sift_cc_i64_stats_delta_tail(const int64 *v, uint32 i, uint32 n,
							 int64 lo, int64 hi, int64 dlo, int64 dhi, uint32 runs,
							 int64 *mn, int64 *mx, int64 *dmin, int64 *dmax, uint32 *nruns)
{
	for (; i < n; i++)
	{
		int64		d = (int64) ((uint64) v[i] - (uint64) v[i - 1]);

		lo = v[i] < lo ? v[i] : lo;
		hi = v[i] > hi ? v[i] : hi;
		dlo = d < dlo ? d : dlo;
		dhi = d > dhi ? d : dhi;
		runs += d != 0;
	}
	*mn = lo;
	*mx = hi;
	*dmin = dlo;
	*dmax = dhi;
	*nruns = runs;
}

#endif							/* SIFT_COLCODEC_INT_H */
