#ifndef SIFT_COLCODEC_H
#define SIFT_COLCODEC_H
#include "core/sift.h"
#include "core/cpu.h"
#include "col/col.h"
#include "core/par/portable.h"
#define SIFT_CC_HDRLEN		24		/* magic, version, kind, flags, u32 n, i64 min, i64 max; then the root node, then u32 check */
typedef enum SiftCcKind
{
	SIFT_CC_INT = 0,			/* keys are the integers */
	SIFT_CC_F4 = 1,				/* keys of promoted float4 values */
	SIFT_CC_F8 = 2				/* keys of float8 values */
} SiftCcKind;
#define SIFT_CCN_CONST		1
#define SIFT_CCN_FORBIT		2
#define SIFT_CCN_FORBYTE	3
#define SIFT_CCN_DELTA		4
#define SIFT_CCN_RLE		5
#define SIFT_CCN_DICT		6
#define SIFT_CCN_ALP		7
#define SIFT_CCN_WRAP		8
#define SIFT_CCN_SCALE		9		/* base + g * child: common divisor of the offsets from the minimum */
#define SIFT_CCN_DELTA_BYTE	10		/* first value, smallest step, checkpoints, then the steps above the smallest in 1..4 bytes each: written under a general-purpose layer only */
#define SIFT_CCN_BSS		11		/* base, then plane b of byte b of every offset: written under a general-purpose layer only */
#define SIFT_CC_ALG_LZ4		1
#define SIFT_CC_ALG_ZSTD	2
#define SIFT_CC_ALG_AUTO	0xFF	/* policy only: LZ4 or zstd, whichever the cost rule accepts */
typedef struct SiftCcScan
{
	bool		seen;			/* LZ4 was tried against zstd: the bytes below are filled */
	bool		lz4;			/* LZ4 replaced the zstd */
	double		raw,			/* bytes of the strings */
				z,				/* ... with zstd */
				l;				/* ... with LZ4 */
} SiftCcScan;
typedef struct SiftCcScanSum
{
	uint64		n;
	double		raw,
				z,
				l;
} SiftCcScanSum;
typedef enum SiftCcMode
{
	SIFT_CCM_AUTO = 0,			/* cascade + cost rule */
	SIFT_CCM_NONE,				/* FORBYTE at the natural width, no wrapper: the engine's plain FOR chunk */
	SIFT_CCM_LAYER				/* cascade + the named algorithm on every stream that shrinks by SIFT_CC_MIN_GAIN */
} SiftCcMode;
typedef struct SiftCcPolicy
{
	uint8		mode;			/* SiftCcMode */
	uint8		alg;			/* SIFT_CC_ALG_*; with AUTO mode and ALG_AUTO the rule picks */
	uint8		level;			/* algorithm level, 0 = the default (lz4 1, zstd 3) */
	uint8		explicit_encs;	/* 1: only the encodings in encs (plus CONST and FORBYTE) */
	uint16		encs;			/* bit (1 << tag) per allowed lightweight encoding when explicit_encs */
	uint8		fast_decode;	/* a rule that picks: LZ4 (which decodes five times faster) unless zstd is a quarter smaller on a stream of at least SIFT_CC_ZSTD_MIN_RAW bytes, or half the size of a shorter one */
} SiftCcPolicy;
extern const char *sift_cc_policy_parse(const char *spec, SiftCcPolicy *p);
extern const char *sift_cc_policy_validate_list(const char *spec);
extern const char *sift_cc_policy_for_column(const char *spec, const char *colname, SiftCcPolicy *p);
extern const char *sift_cc_policy_for_columns(const char *spec, const char *const *colnames, int ncols, SiftCcPolicy *policies, SiftCcPolicy *def_out);
extern char *sift_cc_policy_name(const SiftCcPolicy *p);
extern void sift_cc_policy_default(SiftCcPolicy *p);
typedef struct SiftCcInfo
{
	uint32		n;
	int64		min;			/* of the non-NULL keys; 0 when all NULL */
	int64		max;
	uint32		nnull;
	uint8		tag;			/* root node tag (8 = wrapped) */
	uint8		inner;			/* tag of the lightweight encoding under a wrapper */
	uint32		bytes;			/* length of the blob */
} SiftCcInfo;
extern void sift_cc_encode(StringInfo out, SiftCcKind kind, const int64 *keys, uint32 n, const uint64 *nulls, const SiftCcPolicy *pol,
						   SiftCcInfo *info);
typedef struct SiftCc SiftCc;
extern SiftCc *sift_cc_open(MemoryContext mcxt, const uint8 *blob, Size len, bool verify);
extern SiftCc *sift_cc_open_rows(MemoryContext mcxt, const uint8 *blob, Size len, bool verify, uint32 nrows);	/* the same, for a blob of exactly nrows values */
extern void sift_cc_close(SiftCc *c);			/* frees what open allocated */
extern SiftCcKind sift_cc_kind(const SiftCc *c);
extern uint32 sift_cc_nrows(const SiftCc *c);
extern int64 sift_cc_min(const SiftCc *c);
extern int64 sift_cc_max(const SiftCc *c);
extern uint8 sift_cc_tag(const SiftCc *c);		/* tag of the root node under any wrapper */
extern void sift_cc_decode(const SiftCc *c, int64 *dst);
extern void sift_cc_decode_head(const SiftCc *c, uint32 w, int64 *dst);
extern void sift_cc_decode_u32(const SiftCc *c, uint32 *dst);
extern void sift_cc_decode_f8(const SiftCc *c, double *dst);
extern void sift_cc_decode_range(const SiftCc *c, uint32 start, uint32 n, int64 *dst);
extern void sift_cc_decode_sel(const SiftCc *c, const uint32 *idx, uint32 m, int64 *dst);
extern int64 sift_cc_get(const SiftCc *c, uint32 row);
extern int	sift_cc_order(const SiftCc *c);
extern bool sift_cc_decode_off32(const SiftCc *c, uint32 *dst);
extern void sift_cc_filter(const SiftCc *c, int64 lo, int64 hi, uint64 *bits);
/* Number of rows with bit set (all rows when bits is NULL) and the sum of their keys as wrapping int64; run-length and constant chunks never expand. */
extern uint64 sift_cc_sum(const SiftCc *c, const uint64 *bits, int64 *sum);
#define SIFT_CC_CAP32(n)	((((uint64) (n) + 31) / 32) * 32 + SIFT_COL_PAD / 4)
extern void sift_cc_encode_strs(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, SiftCcScan *scan);
extern bool sift_cc_encode_strs_dict(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, const void *cdict);
extern void sift_cc_decode_strs(MemoryContext mcxt, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off, char **bytes);
extern void sift_cc_decode_strs_dict(MemoryContext mcxt, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off, char **bytes, const void *ddict);
extern uint32 sift_cc_strs_bytes(const uint8 *blob, Size len, uint32 n);
extern void sift_cc_decode_strs_into(const uint8 *blob, Size len, uint32 n, uint32 *off, char *bytes, Size capacity);
extern void sift_cc_encode_bits(StringInfo out, const uint64 *words, uint32 nbits, const SiftCcPolicy *pol);
extern void sift_cc_decode_bits(const uint8 *blob, Size len, uint32 nbits, uint64 *words);
extern bool sift_cc_open_rows_a(SiftArena *a, SiftErr *err, const uint8 *blob, Size len, bool verify, uint32 nrows, SiftCc **cc);
extern bool sift_cc_decode_a(SiftArena *a, SiftErr *err, const SiftCc *c, int64 *dst);
extern bool sift_cc_decode_head_a(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 w, int64 *dst);
extern bool sift_cc_decode_u32_a(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 *dst);
extern bool sift_cc_decode_f8_a(SiftArena *a, SiftErr *err, const SiftCc *c, double *dst);
extern bool sift_cc_decode_sel_a(SiftArena *a, SiftErr *err, const SiftCc *c, const uint32 *idx, uint32 m, int64 *dst);
extern bool sift_cc_get_a(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 row, int64 *key);
extern bool sift_cc_decode_off32_a(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 *dst, bool *fits);
extern bool sift_cc_filter_a(SiftArena *a, SiftErr *err, const SiftCc *c, int64 lo, int64 hi, uint64 *bits);
extern bool sift_cc_filter_member_a(SiftArena *a, SiftErr *err, const SiftCc *c, const uint64 *member, uint32 nmember, uint64 *bits);
extern bool sift_cc_sum_a(SiftArena *a, SiftErr *err, const SiftCc *c, const uint64 *bits, int64 *sum, uint64 *count);
extern bool sift_cc_decode_strs_dict_a(SiftArena *a, SiftErr *err, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off,
									   char **bytes, const void *ddict);
extern bool sift_cc_decode_bits_a(SiftArena *a, SiftErr *err, const uint8 *blob, Size len, uint32 nbits, uint64 *words);
/*
 * FORBIT layout: blocks of 1024 values = 32 rows of 32 lanes; value i is row i / 32, lane i % 32; lane l is a bit stream of its rows (LSB
 * first, W bits each), word k of lane l is src[32 * k + l]. A full block takes 32 * W words, a tail of R < 32 rows takes 32 * ceil(R * W / 32).
 * "rows" below is the number of rows of 32 values (n / 32 rounded up); values past n are padding.
 */
typedef struct SiftCcKernels
{
	void		(*unpack32) (const uint32 *src, uint32 W, uint32 rows, uint32 base, uint32 *dst);
	void		(*pack32) (const uint32 *src, uint32 W, uint32 rows, uint32 *dst);
	void		(*i64_stats_delta) (const int64 *v, uint32 n, int64 *mn, int64 *mx, int64 *dmin, int64 *dmax, uint32 *nruns);
	void		(*sub_base_u32) (const int64 *v, uint32 n, int64 base, uint32 *dst);
	void		(*delta_u32) (const int64 *v, uint32 n, int64 dmin, uint32 *dst);
	void		(*unpack_range32) (const uint32 *src, uint32 W, uint32 rows, uint32 lo, uint32 span, uint64 *bits);
	void		(*prefix32) (const uint32 *a, uint32 n, uint32 *dst, uint32 first, uint32 add);
	void		(*prefix64) (const uint32 *a, uint32 n, int64 *dst, int64 first, int64 add);
	uint32		(*max32) (const uint32 *a, uint32 n);
	void		(*alp_keys_f8) (int64 *dst, const uint32 *u, uint32 n, int64 dbase, double div);
	void		(*alp_keys_f4) (int64 *dst, const uint32 *u, uint32 n, int64 dbase, float div);
	void		(*rle_expand32) (const uint32 *vals, const uint32 *lens, uint32 nruns, uint32 *dst);
	void		(*scale32) (uint32 *a, uint32 n, uint32 base, uint32 mul);
	void		(*scale64) (int64 *a, uint32 n, int64 base, int64 mul);
	void		(*alp_f8) (double *dst, const uint32 *u, uint32 n, int64 dbase, double div);
	void		(*alp_f4) (double *dst, const uint32 *u, uint32 n, int64 dbase, float div);
	void		(*range[4]) (const void *a, uint32 n, uint64 lo, uint64 span, uint64 *bits);
	void		(*for_i64[4]) (const void *a, uint32 n, int64 base, int64 *dst);
	void		(*for_i64_sel[4]) (const void *a, const uint32 *idx, uint32 n, int64 base, int64 *dst);
	void		(*gather_u32) (const uint32 *a, const uint32 *idx, uint32 n, uint32 *dst);
	void		(*f8_from_keys) (int64 *a, uint32 n);
	void		(*bss_decode_f8) (const uint8 *planes, uint32 nvals, uint32 k0, uint32 n, double *out);
	void		(*bss_encode_f8) (const double *vals, uint32 n, uint8 *planes);
	void		(*bytes_to_bits) (const uint8 *flags, uint32 n, bool invert, uint8 *out);
	uint32		(*count_nonzero_u8) (const uint8 *a, uint32 n);
	bool		(*alprd_decode_f8) (const uint8 *codes, uint64 clen, const uint8 *rights, uint64 rlen,
									const uint16 *dict, uint8 nd, uint8 rb, uint8 tz,
									uint32 k0, uint32 n, double *out);
} SiftCcKernels;
extern PGDLLIMPORT const SiftCcKernels *sift_cck;
extern const SiftCcKernels *sift_cc_kernels_for(SiftSimdLevel level);
extern void sift_cc_kernels_init(void);
static inline uint32
get32(const uint8 *p)
{
	uint32		x;
	memcpy(&x, p, 4);
	return x;
}
static inline void
clear_tail(uint64 *bits, uint32 n)
{
	if (n % 64)
		bits[n / 64] &= (UINT64CONST(1) << (n % 64)) - 1;
}
#endif	/* SIFT_COLCODEC_H */
