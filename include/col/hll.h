#ifndef SIFT_COL_HLL_H
#define SIFT_COL_HLL_H
extern void (*const sift_vtbl_col_host[])(void);
extern void (*const sift_vtbl_core_host[])(void);
extern void (*const sift_vtbl_f1_wide[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_runtime_host[])(void);
typedef struct SiftColSchema SiftColSchema;
typedef struct SiftColDef SiftColDef;
#include "core/sift.h"
#include "core/cpu.h"
#include "col/col.h"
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
#define sift_cc_policy_parse ((const char *(*)(const char *spec, SiftCcPolicy *p)) sift_vtbl_core_host[24])
#define sift_cc_policy_validate_list ((const char *(*)(const char *spec)) sift_vtbl_core_host[25])
#define sift_cc_policy_for_column ((const char *(*)(const char *spec, const char *colname, SiftCcPolicy *p)) sift_vtbl_core_host[21])
#define sift_cc_policy_for_columns ((const char *(*)(const char *spec, const char *const *colnames, int ncols, SiftCcPolicy *policies, SiftCcPolicy *def_out)) sift_vtbl_core_host[22])
#define sift_cc_policy_name ((char *(*)(const SiftCcPolicy *p)) sift_vtbl_core_host[23])
#define sift_cc_policy_default ((void (*)(SiftCcPolicy *p)) sift_vtbl_core_host[20])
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
#define sift_cc_encode ((void (*)(StringInfo out, SiftCcKind kind, const int64 *keys, uint32 n, const uint64 *nulls, const SiftCcPolicy *pol, SiftCcInfo *info)) sift_vtbl_runtime_host[18])
typedef struct SiftCc SiftCc;
#define sift_cc_open ((SiftCc *(*)(MemoryContext mcxt, const uint8 *blob, Size len, bool verify)) sift_vtbl_runtime_host[30])
#define sift_cc_open_rows ((SiftCc *(*)(MemoryContext mcxt, const uint8 *blob, Size len, bool verify, uint32 nrows)) sift_vtbl_runtime_host[31])	/* the same, for a blob of exactly nrows values */
#define sift_cc_close ((void (*)(SiftCc *c)) sift_vtbl_runtime_host[0])			/* frees what open allocated */
#define sift_cc_kind ((SiftCcKind (*)(const SiftCc *c)) sift_vtbl_runtime_host[26])
#define sift_cc_nrows ((uint32 (*)(const SiftCc *c)) sift_vtbl_runtime_host[29])
#define sift_cc_min ((int64 (*)(const SiftCc *c)) sift_vtbl_runtime_host[28])
#define sift_cc_max ((int64 (*)(const SiftCc *c)) sift_vtbl_runtime_host[27])
#define sift_cc_tag ((uint8 (*)(const SiftCc *c)) sift_vtbl_runtime_host[36])		/* tag of the root node under any wrapper */
#define sift_cc_decode ((void (*)(const SiftCc *c, int64 *dst)) sift_vtbl_runtime_host[1])
#define sift_cc_decode_head ((void (*)(const SiftCc *c, uint32 w, int64 *dst)) sift_vtbl_runtime_host[7])
#define sift_cc_decode_u32 ((void (*)(const SiftCc *c, uint32 *dst)) sift_vtbl_runtime_host[16])
#define sift_cc_decode_f8 ((void (*)(const SiftCc *c, double *dst)) sift_vtbl_runtime_host[5])
#define sift_cc_decode_range ((void (*)(const SiftCc *c, uint32 start, uint32 n, int64 *dst)) sift_vtbl_runtime_host[11])
#define sift_cc_decode_sel ((void (*)(const SiftCc *c, const uint32 *idx, uint32 m, int64 *dst)) sift_vtbl_runtime_host[12])
#define sift_cc_get ((int64 (*)(const SiftCc *c, uint32 row)) sift_vtbl_runtime_host[24])
#define sift_cc_order ((int (*)(const SiftCc *c)) sift_vtbl_runtime_host[33])
#define sift_cc_decode_off32 ((bool (*)(const SiftCc *c, uint32 *dst)) sift_vtbl_runtime_host[9])
#define sift_cc_filter ((void (*)(const SiftCc *c, int64 lo, int64 hi, uint64 *bits)) sift_vtbl_runtime_host[21])
#define sift_cc_sum ((uint64 (*)(const SiftCc *c, const uint64 *bits, int64 *sum)) sift_vtbl_runtime_host[34])
#define SIFT_CC_CAP32(n)	((((uint64) (n) + 31) / 32) * 32 + SIFT_COL_PAD / 4)
extern void sift_cc_encode_strs(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, SiftCcScan *scan);
#define sift_cc_encode_strs_dict ((bool (*)(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, const void *cdict)) sift_vtbl_runtime_host[20])
#define sift_cc_decode_strs ((void (*)(MemoryContext mcxt, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off, char **bytes)) sift_vtbl_runtime_host[14])
extern void sift_cc_decode_strs_dict(MemoryContext mcxt, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off, char **bytes, const void *ddict);
extern uint32 sift_cc_strs_bytes(const uint8 *blob, Size len, uint32 n);
extern void sift_cc_decode_strs_into(const uint8 *blob, Size len, uint32 n, uint32 *off, char *bytes, Size capacity);
#define sift_cc_encode_bits ((void (*)(StringInfo out, const uint64 *words, uint32 nbits, const SiftCcPolicy *pol)) sift_vtbl_runtime_host[19])
#define sift_cc_decode_bits ((void (*)(const uint8 *blob, Size len, uint32 nbits, uint64 *words)) sift_vtbl_runtime_host[3])
#define sift_cc_open_rows_a ((bool (*)(SiftArena *a, SiftErr *err, const uint8 *blob, Size len, bool verify, uint32 nrows, SiftCc **cc)) sift_vtbl_runtime_host[32])
#define sift_cc_decode_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, int64 *dst)) sift_vtbl_runtime_host[2])
#define sift_cc_decode_head_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 w, int64 *dst)) sift_vtbl_runtime_host[8])
#define sift_cc_decode_u32_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 *dst)) sift_vtbl_runtime_host[17])
#define sift_cc_decode_f8_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, double *dst)) sift_vtbl_runtime_host[6])
#define sift_cc_decode_sel_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, const uint32 *idx, uint32 m, int64 *dst)) sift_vtbl_runtime_host[13])
#define sift_cc_get_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 row, int64 *key)) sift_vtbl_runtime_host[25])
#define sift_cc_decode_off32_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, uint32 *dst, bool *fits)) sift_vtbl_runtime_host[10])
#define sift_cc_filter_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, int64 lo, int64 hi, uint64 *bits)) sift_vtbl_runtime_host[22])
#define sift_cc_filter_member_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, const uint64 *member, uint32 nmember, uint64 *bits)) sift_vtbl_runtime_host[23])
#define sift_cc_sum_a ((bool (*)(SiftArena *a, SiftErr *err, const SiftCc *c, const uint64 *bits, int64 *sum, uint64 *count)) sift_vtbl_runtime_host[35])
#define sift_cc_decode_strs_dict_a ((bool (*)(SiftArena *a, SiftErr *err, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off, char **bytes, const void *ddict)) sift_vtbl_runtime_host[15])
#define sift_cc_decode_bits_a ((bool (*)(SiftArena *a, SiftErr *err, const uint8 *blob, Size len, uint32 nbits, uint64 *words)) sift_vtbl_runtime_host[4])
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
#define SIFT_HLL_P			14
#define SIFT_HLL_M			(1 << SIFT_HLL_P)
#define SIFT_HLL_HDR		8
typedef struct SiftHll
{
	MemoryContext cxt;
	uint32		n;				/* entries in e (unsorted, a register may repeat) while sparse */
	uint32		cap;
	uint32	   *e;				/* register << 6 | rank */
	uint8	   *r;				/* the register array once dense, else NULL */
} SiftHll;
#define sift_hll_simd_init ((void (*)(void)) sift_vtbl_core_host[56])
#define sift_hll_init ((void (*)(SiftHll *h, MemoryContext cxt)) sift_vtbl_core_host[52])
#define sift_hll_add ((void (*)(SiftHll *h, uint64 hash)) sift_vtbl_core_host[47])
#define sift_hll_merge_blob ((void (*)(SiftHll *h, const uint8 *blob)) sift_vtbl_core_host[55])
#define sift_hll_merge ((void (*)(SiftHll *h, const SiftHll *o)) sift_vtbl_core_host[54])
#define sift_hll_estimate ((int64 (*)(SiftHll *h)) sift_vtbl_core_host[50])
#define sift_hll_encode_buf ((uint32 (*)(SiftHll *h, uint8 *out, uint32 cap)) sift_vtbl_core_host[49])
static inline bool
sift_hll_encode(SiftHll *h, StringInfo out)
{
	uint32		cap = SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8;
	uint32		n;
	enlargeStringInfo(out, (int) cap);
	n = sift_hll_encode_buf(h, (uint8 *) out->data + out->len, cap);
	if (n == 0)
		return false;
	out->len += (int) n;
	out->data[out->len] = '\0';
	return true;
}
#define sift_hll_check ((bool (*)(const uint8 *blob, uint32 len)) sift_vtbl_core_host[48])
#define sift_hll_hash_i64 ((uint64 (*)(int64 v)) sift_vtbl_core_host[51])
#define sift_hll_leaf_ok ((bool (*)(const SiftColSchema *s, const SiftColDef *d)) sift_vtbl_core_host[53])
#define SIFT_SHRED_MAX_SPEC_BYTES	(64 * 1024)
#define SIFT_SHRED_MAX_COLS			SIFT_F2_MAX_COLS
#define SIFT_SHRED_MAX_GROUPS		256
#define SIFT_SHRED_MAX_STEPS		16
#define SIFT_SHRED_MAX_TEXT			(1024 * 1024)
#define SIFT_SHRED_DEFAULT_ELEMS	(1 << 20)
#define SIFT_SHRED_DEFAULT_BYTES	(16 << 20)
#define SIFT_SHRED_DEFAULT_KEYS		65536
#define SIFT_SHRED_MAX_KEY_BYTES	255
#define SIFT_SHRED_NO_KEY			PG_UINT32_MAX
typedef enum SiftShredType
{
	SIFT_SHRED_BOOL,
	SIFT_SHRED_INT2,
	SIFT_SHRED_INT4,
	SIFT_SHRED_INT8,
	SIFT_SHRED_FLOAT4,
	SIFT_SHRED_FLOAT8,
	SIFT_SHRED_TEXT,
	SIFT_SHRED_ASTEXT			/* the text `->>` gives for any scalar: a string as it is, a number as numeric_out prints it, true / false */
} SiftShredType;
typedef enum SiftShredState
{
	SIFT_SHRED_ABSENT = 0,		/* the path is missing (or a scalar / null is on the way) */
	SIFT_SHRED_NULL = 1,		/* JSON null */
	SIFT_SHRED_VALUE = 2,		/* a typed value (lists: an array / object, possibly empty) */
	SIFT_SHRED_OVERFLOW = 3		/* exists but not representable: the heap has to be asked */
} SiftShredState;
typedef enum SiftShredGroupKind
{
	SIFT_SHRED_ROOT,
	SIFT_SHRED_LIST,			/* key[] */
	SIFT_SHRED_MAP				/* key.* */
} SiftShredGroupKind;
typedef struct SiftShredColDef
{
	const char *name;			/* canonical flat path: items[].category */
	SiftShredType type;
	int			group;
	uint32		maxlen;			/* text: bytes allowed */
	bool		explicit_len;	/* text(N) was written */
} SiftShredColDef;
typedef struct SiftShredGroupDef
{
	const char *name;			/* "" for the root, else the path of the list: items[], metrics.* */
	SiftShredGroupKind kind;
	int			parent;			/* -1 for the root */
	int			ncols;
	int		   *cols;			/* columns of the group, declaration order */
	int			nchildren;
	int		   *children;		/* groups whose parent this is */
} SiftShredGroupDef;
typedef struct SiftShredNode SiftShredNode;
typedef struct SiftShredSpec
{
	int			ncols;
	int			ngroups;
	SiftShredColDef *cols;
	SiftShredGroupDef *groups;
	char	   *canonical;		/* sift_shred_spec_deparse */
	uint64		fingerprint;	/* sift_term_hash64 of canonical */
	SiftShredNode *root;
} SiftShredSpec;
#define sift_shred_spec_parse ((SiftShredSpec *(*)(const char *text)) sift_vtbl_runtime_host[37])
#define sift_shred_spec_deparse ((const char *(*)(const SiftShredSpec *spec)) sift_vtbl_f2_storage_host[12])
typedef union SiftShredVal
{
	int64		i;				/* bool, int2, int4, int8 */
	double		f;				/* float4 (exact, widened), float8 */
	struct
	{
		uint32		off;		/* text: bytes at SiftShredDoc.text + off */
		uint32		len;
	}			s;
} SiftShredVal;
typedef struct SiftShredCol
{
	uint8	   *state;			/* [group n] SiftShredState */
	SiftShredVal *val;			/* [group n] */
	uint8	   *tag;			/* [group n] SIFT_COLTAG_*: the JSON type of the value of an OVERFLOW slot (0: not known), SIFT_COLTAG_JNULL for a NULL slot that is a JSON null, the type of the value of an ASTEXT slot that is a number or a boolean; else 0 */
	uint32		ovf;			/* SIFT_SHRED_OVF_* seen in this document, also by lists below that overflowed */
} SiftShredCol;
typedef struct SiftShredGroup
{
	uint32		n;				/* elements in this document (root: 1) */
	uint32		pn;				/* elements of the parent group: the length of end and lstate */
	uint32	   *end;			/* [pn] exclusive end of the elements of each parent element */
	uint8	   *lstate;			/* [pn] SiftShredState of the list under each parent element */
	uint8	   *ltag;			/* [pn] SIFT_COLTAG_* of the value of an OVERFLOW list (SIFT_COLTAG_NONE: its path leads to no value; 0: not known), SIFT_COLTAG_JNULL of a NULL one that is a JSON null */
	uint32	   *keyid;			/* [n] maps: dictionary id of the member name, or SIFT_SHRED_NO_KEY */
	uint32		cap;			/* slots allocated for n (columns, keyid) */
	uint32		pcap;			/* slots allocated for pn (end, lstate, ltag) */
} SiftShredGroup;
typedef struct SiftShredPay
{
	int32		key;
	uint32		slot;
	uint32		off;
	uint32		len;
	uint8		tag;
	uint32		hslot;			/* where pay_ht holds it, while the document has one */
	const char *ptr;			/* standalone buffer for large payloads in sh->mcxt (NULL when in paytext) */
} SiftShredPay;
typedef struct SiftShredDoc
{
	SiftShredCol *col;			/* [spec->ncols] */
	SiftShredGroup *grp;		/* [spec->ngroups] */
	char	   *text;			/* the bytes of the text values */
	uint32		ntext;
	uint32		textcap;
	uint32		nelems;			/* list and map elements so far, against max_elems */
	SiftShredPay *pay;          /* the payloads of the OVERFLOW slots of this document */
	uint32 npay;
	uint32 paycap;
	uint32 *pay_ht;             /* once there are more than a few: open addressing by (key, slot), 1 + the index in pay of the last payload of a pair, 0: empty */
	uint32 pay_ht_cap;          /* a power of 2 */
	char	   *paytext;		/* their bytes */
	uint32		npaytext;
	uint32		paytextcap;
	uint64		pay_own_bytes;	/* sum of standalone ptr lengths kept in sh->mcxt */
} SiftShredDoc;
typedef struct SiftShredLimits
{
	uint32		max_elems;		/* list / map elements per document */
	uint32		max_bytes;		/* text bytes per document */
	uint32		max_keys;		/* distinct wildcard keys of the dictionary */
} SiftShredLimits;
typedef enum SiftShredKey
{
	SIFT_SHRED_SKIP,			/* not declared: ignore the value */
	SIFT_SHRED_TAKE,			/* deliver the value */
	SIFT_SHRED_STOP				/* deliver the value, then the rest of the object is irrelevant */
} SiftShredKey;
typedef struct SiftShredFrame
{
	const SiftShredNode *node;
	const SiftShredNode *pending;
	uint32		keyid;
	uint32		matched;
	bool		truncated;
	const void *ev;				/* the container this frame is, as the driver holds it */
	uint8		evtag;
} SiftShredFrame;
typedef struct SiftShred
{
	const SiftShredSpec *spec;
	SiftShredDoc doc;			/* the output of the document being shredded / last shredded */
	struct SiftCDict *dict;			/* wildcard keys: the id of a map member is its code */
	SiftShredLimits limits;
	MemoryContext mcxt;
	MemoryContext dict_cx;
	SiftShredFrame *frames;
	int			nframes;
	int			maxframes;
	bool		root_done;
	int			docdepth;		/* the frames above a document: 1 for the row of the index (each jsonb column is a member of it), else 0 */
	bool		any_length;		/* a text leaf takes a string of any length (the recheck of a row, col/shred/recheck.c): no LENGTH overflow */
	uint8		evtag;			/* SIFT_COLTAG_* of the value the current event delivers: what an overflow slot it makes records */
	const void *ev;				/* the value the current event delivers, as the driver holds it (NULL: the driver keeps no payloads) */
	const char *(*pay_fn) (const void *ev, uint32 *len);	/* the bytes of that value in a palloc'd buffer the shredder frees, called only for the slot it makes OVERFLOW */
} SiftShred;
extern SiftShred *sift_shred_create(const SiftShredSpec *spec, const SiftShredLimits *limits, bool cached);
#define sift_shred_reset_keys ((void (*)(SiftShred *sh)) sift_vtbl_col_host[12])
#define sift_shred_free ((void (*)(SiftShred *sh)) sift_vtbl_col_host[7])
extern void sift_shred_begin(SiftShred *sh);
extern SiftShredKey sift_shred_key(SiftShred *sh, const char *key, int len);
extern bool sift_shred_enter(SiftShred *sh, bool is_array);
#define sift_shred_leave ((void (*)(SiftShred *sh)) sift_vtbl_col_host[9])
#define sift_shred_full ((bool (*)(const SiftShred *sh)) sift_vtbl_col_host[8])
#define sift_shred_object_keys ((int (*)(const SiftShred *sh)) sift_vtbl_col_host[11])
#define sift_shred_object_key ((const char *(*)(const SiftShred *sh, int i, int *len)) sift_vtbl_col_host[10])
#define sift_shred_wants_number ((bool (*)(const SiftShred *sh)) sift_vtbl_col_host[13])
extern void sift_shred_null(SiftShred *sh);
extern void sift_shred_bool(SiftShred *sh, bool b);
extern void sift_shred_string(SiftShred *sh, const char *s, int len);
extern void sift_shred_number(SiftShred *sh, const char *text, int len);
extern void sift_shred_finish(SiftShred *sh);
#define sift_shred_expand_parents ((void (*)(const SiftShredDoc *doc, int g, uint32 *parent)) sift_vtbl_col_host[6])
#define SIFT_COL_PAD			64
#define SIFT_COL_SELWORDS		8	/* bit vectors are padded to 512 bits */
#define SIFT_COL_IDXPAD			16	/* entries of room bits_to_idx needs after the last position it returns */
#define SIFT_COL_NWORDS(n)		((((uint64) (n) + 511) / 512) * SIFT_COL_SELWORDS)
static inline bool
sift_col_bit_test(const uint64 *bits, uint32 i)
{
	return bits != NULL && ((bits[i >> 6] >> (i & 63)) & 1) != 0;
}
static inline void
sift_col_bit_clear(uint64 *bits, uint32 i)
{
	bits[i >> 6] &= ~(UINT64CONST(1) << (i & 63));
}
#include "core/host.h"
typedef __int128 sift_w128 __attribute__((aligned(8)));
typedef unsigned __int128 sift_wu128 __attribute__((aligned(8)));
#define SIFT_COL_USECS_PER_DAY	INT64CONST(86400000000)
#define SIFT_COL_SIGN64			UINT64CONST(0x8000000000000000)
#define SIFT_COL_MAX_WIDE_SCALE	38			/* numeric(p <= 38, s <= 38): the scaled value fits a signed 128-bit integer */
static inline int64
sift_col_wide_hi(sift_w128 v)
{
	return (int64) (v >> 64);
}
static inline int64
sift_col_wide_lo(sift_w128 v)
{
	return (int64) ((uint64) v ^ SIFT_COL_SIGN64);
}
static inline sift_w128
sift_col_wide_join(int64 hi, int64 lo)
{
	return (sift_w128) (((sift_wu128) (uint64) hi << 64) | ((uint64) lo ^ SIFT_COL_SIGN64));
}
static inline int
sift_col_wide_cmp(int64 hi1, int64 lo1, int64 hi2, int64 lo2)
{
	return hi1 != hi2 ? (hi1 < hi2 ? -1 : 1) : (lo1 < lo2 ? -1 : lo1 > lo2);
}
typedef enum SiftW128Status
{
	SIFT_W128_OK = 0,
	SIFT_W128_ABOVE = 1,		/* greater than every 128-bit integer */
	SIFT_W128_BELOW = -1,		/* less than every 128-bit integer */
	SIFT_W128_INEXACT = 2,		/* a fraction digit other than 0 past the scale: not an integer after the shift */
	SIFT_W128_BAD = 3			/* not "[+-]digits[.digits]" */
} SiftW128Status;
#define sift_col_decimal_to_w128 ((SiftW128Status (*)(const char *txt, int scale, sift_w128 *out)) sift_vtbl_f1_wide[0])
#define SIFT_COL_W128_TEXT		48
#define sift_col_w128_to_decimal ((int (*)(sift_w128 v, int scale, char *buf)) sift_vtbl_f1_wide[4])
static inline sift_w128
sift_col_interval_total(int64 time, int32 day, int32 month)
{
	return (sift_w128) month * 30 * SIFT_COL_USECS_PER_DAY + (sift_w128) day * SIFT_COL_USECS_PER_DAY + time;
}
static inline int64
sift_col_interval_md(int32 day, int32 month)
{
	return (int64) ((uint64) (uint32) month << 32 | (uint32) day);
}
static inline void
sift_col_interval_raw(sift_w128 total, int64 md, int64 *time, int32 *day, int32 *month)
{
	int32		m = (int32) (md >> 32),
				d = (int32) (uint32) md;
	*month = m;
	*day = d;
	*time = (int64) ((uint64) total - (uint64) (int64) m * 30 * (uint64) SIFT_COL_USECS_PER_DAY - (uint64) (int64) d * (uint64) SIFT_COL_USECS_PER_DAY);
}
#define SIFT_NIMG_EXP_MAX		131072		/* digits before the point of a PostgreSQL numeric */
#define SIFT_NIMG_DSCALE_MAX	16383		/* NUMERIC_DSCALE_MAX */
#define SIFT_NIMG_MAXLEN(ndigits)	(1 + 3 + ((ndigits) + 1) / 2 + 1)
#define SIFT_NIMG_TEXT_MAX		(1 + SIFT_NIMG_EXP_MAX + 1 + SIFT_NIMG_DSCALE_MAX + 1)
#define sift_col_numimg_from_text ((uint32 (*)(const char *txt, uint8 *out, int32 *dscale)) sift_vtbl_f1_wide[1])
#define sift_col_numimg_to_text ((uint32 (*)(const uint8 *img, uint32 len, int32 dscale, char *buf, uint32 cap)) sift_vtbl_f1_wide[2])
#define sift_col_numimg_valid ((bool (*)(const uint8 *img, uint32 len)) sift_vtbl_f1_wide[3])
#endif /* SIFT_COL_HLL_H */
