#ifndef SIFT_AGG_VEC_H
#define SIFT_AGG_VEC_H
extern void (*const sift_vtbl_agg_exec_host[])(void);
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_core_host[])(void);
#include "core/host.h"
typedef struct SiftConjunctInit
{
	int			col;			/* the column it reads: conjuncts of one column share the read */
	uint8		barrier_group;	/* 0: it cannot raise an error; 1 and up: it can, and keeps its place */
	double		pass_prior;		/* the share of rows expected to pass */
	double		cpu_ns_row;
	double		io_bytes_row;	/* bytes of the column's chunk for each row of a granule */
} SiftConjunctInit;
typedef struct SiftConjunctState
{
	int			col;
	uint8		barrier_group;
	bool		seen;
	bool		seen_cpu;
	double		pass;			/* smoothed share of input rows passed */
	double		cpu;			/* smoothed ns per input row */
	double		io;				/* smoothed bytes of the chunk per row of the granule */
	uint64		total_rows_in;
	uint64		total_rows_out;
	uint64		total_skipped;	/* granules in which it was not reached: an earlier conjunct left no row */
} SiftConjunctState;
typedef struct SiftAdaptiveFilter
{
	int			n;
	bool		io_cold;
	int		   *order;	/* the order the conjuncts are in */
	int		   *cur;	/* the order of the granule being scanned: order, with the conjunct being explored first in its group */
	int		   *seg_start;	/* of each position the first and the end of the group of conjuncts that may trade places with it */
	int		   *seg_end;
	int			explore_cursor;
	int			explore_slot;	/* -1: none */
	uint32		granules_seen;
	uint32		n_reorders;
	uint32		window;			/* a bit for each of the last SIFT_AFILT_WINDOW granules: 1 where a row survived every conjunct */
	SiftConjunctState *st;
} SiftAdaptiveFilter;
#define SIFT_VEC_LEN		2048
#define SIFT_VEC_WORDS		(SIFT_VEC_LEN / 64)
#define SIFT_VEC_ALIGN		64
#define SIFT_VEC_PAD		64
#define SIFT_SEL_SLACK		8
typedef enum SiftVecType
{
	SVEC_BOOL,					/* uint8[n], 0 or 1 */
	SVEC_I32,					/* int32[n]: int2, int4, date */
	SVEC_I64,					/* int64[n]: int8, timestamp, timestamptz, time */
	SVEC_F64,					/* double[n]: float4 (widened on decode), float8 */
	SVEC_NUM64,					/* int64[n]: numeric(p <= 18, s) scaled by 10^s */
	SVEC_NUM128,				/* SiftI128[n]: numeric(19 <= p <= 38, s) scaled by 10^s */
	SVEC_UUID,					/* SiftUuid16[n] */
	SVEC_STRVIEW,				/* SiftStrView[n] */
	SVEC_DICT32,				/* uint32[n]: a dictionary code */
	SVEC_INTERVAL,				/* SiftInterval16[n] */
	SVEC_DATUM,					/* Datum[n]: arbitrary PostgreSQL type fallback (typid/typlen/typbyval on SiftVec) */
	SVEC_NUM256					/* SiftI256[n]: the scaled integer of a numeric product past 2^95 (agg/expr/pg.h); only the groups of SUM and AVG read it */
} SiftVecType;
typedef struct __attribute__((aligned(16))) SiftI128
{
	uint64		lo;
	int64		hi;
} SiftI128;
typedef struct __attribute__((aligned(16))) SiftI256
{
	uint64		l[4];
} SiftI256;
typedef struct __attribute__((aligned(16))) SiftUuid16
{
	uint64		hi;				/* bytes 0..7, big endian: an unsigned compare of (hi, lo) is the uuid order */
	uint64		lo;				/* bytes 8..15 */
} SiftUuid16;
typedef struct __attribute__((aligned(16))) SiftInterval16
{
	int64		time;
	int32		day;
	int32		month;
} SiftInterval16;
typedef struct __attribute__((aligned(16))) SiftStrView
{
	uint32		len;
	uint8		prefix[4];
	union
	{
		uint8		tail[8];
		const char *ptr;
		uint64		offset;
	}			u;
} SiftStrView;
_Static_assert(sizeof(SiftI128) == 16, "SiftI128 is 16 bytes");
_Static_assert(sizeof(SiftI256) == 32, "SiftI256 is 32 bytes");
_Static_assert(sizeof(SiftUuid16) == 16, "SiftUuid16 is 16 bytes");
_Static_assert(sizeof(SiftInterval16) == 16, "SiftInterval16 is 16 bytes");
_Static_assert(sizeof(SiftStrView) == 16, "SiftStrView is 16 bytes");
typedef struct SiftVec
{
	void	   *data;			/* SIFT_VEC_ALIGN aligned, SIFT_VEC_PAD readable bytes after the last element */
	uint64	   *valid;
	uint16	   *sel;
	uint16		len;
	bool		all_valid;
	bool		dense;
	SiftVecType type;
	int16		scale;
	const void *dict;
	const uint64 *nan;			/* a numeric: bit set = the row holds a NaN, which valid says is NULL; NULL when no row of the batch does */
	uint32		typid;			/* SVEC_DATUM: PostgreSQL Oid of the Datum values (InvalidOid for native vectors) */
	int16		typlen;			/* SVEC_DATUM: pg_type.typlen */
	bool		typbyval;		/* SVEC_DATUM: pg_type.typbyval */
} SiftVec;
static inline int64
sift_vec_int(const SiftVec *v, uint32 r)
{
	switch (v->type)
	{
		case SVEC_I32:
			return ((const int32 *) v->data)[r];
		case SVEC_BOOL:
			return ((const uint8 *) v->data)[r];
		default:
			return ((const int64 *) v->data)[r];
	}
}
typedef struct SiftBatchSel
{
	uint64		mask[SIFT_VEC_WORDS] __attribute__((aligned(64)));
	uint16		sel[SIFT_VEC_LEN + SIFT_SEL_SLACK] __attribute__((aligned(64)));
	uint16		n_raw;
	uint16		n_active;
	bool		all_active;
	bool		has_sel;
} SiftBatchSel;
typedef struct SiftVariantExcEntry
{
	uint16		row_idx;		/* in [0, 8191] */
	uint8		kind;			/* SiftVariantKind */
	uint8		reserved;
	uint32		payload_off;
} SiftVariantExcEntry;
_Static_assert(sizeof(SiftVariantExcEntry) == 8, "SiftVariantExcEntry is 8 bytes");
typedef struct SiftVariantExcStream
{
	uint16		n_entries;
	uint16		pad;
	uint32		payload_bytes;
	const uint64 *exc_mask;		/* 128 words: bit row_idx set = the row is an exception */
	const SiftVariantExcEntry *entries;	/* n_entries + 1, the last one only gives the end of the payload */
	const uint8 *payload_buf;
} SiftVariantExcStream;
typedef struct SiftArrayLayout
{
	uint32		n_parents;		/* <= 8192 */
	uint32		n_elems;
	const uint32 *block_elem_off;	/* [ceil(n_parents / 64) + 1] */
	const uint32 *lengths;		/* [n_parents] */
	const uint32 *offsets;		/* [n_parents + 1]: the prefix sums of lengths */
} SiftArrayLayout;
#include "core/cpu.h"
#define SIFT_SBBF_BLOCK_BYTES	32
typedef struct __attribute__((aligned(32))) SiftSbbfBlock
{
	uint32		w[8];
} SiftSbbfBlock;
_Static_assert(sizeof(SiftSbbfBlock) == SIFT_SBBF_BLOCK_BYTES, "a split block is 256 bits");
static const uint32 SIFT_SBBF_SALT[8] __attribute__((aligned(32))) = {
	0x47b6137bU, 0x44974d91U, 0x8824ad5bU, 0xa2b7289dU,
	0x705495c7U, 0x2df1424bU, 0x9efc4947U, 0x5c6bfb31U
};
typedef struct SiftSbbfOps
{
	void		(*insert) (void *blocks, uint32 nblocks, uint64 hash);
	uint64		(*probe_word) (const void *blocks, uint32 nblocks, const uint64 *hashes, uint64 mask);
} SiftSbbfOps;
extern const SiftSbbfOps sift_sbbf_ops_scalar;
#define sift_sbbf_ops_for ((const SiftSbbfOps *(*)(SiftSimdLevel level)) sift_vtbl_core_host[95])
#define sift_sbbf_insert_scalar ((void (*)(void *blocks, uint32 nblocks, uint64 hash)) sift_vtbl_core_host[94])
#define sift_sbbf_probe_scalar ((bool (*)(const void *blocks, uint32 nblocks, uint64 hash)) sift_vtbl_core_host[100])
#define sift_sbbf_insert_atomic ((void (*)(void *blocks, uint32 nblocks, uint64 hash)) sift_vtbl_core_host[93])
extern void sift_sbbf_insert(void *blocks, uint32 nblocks, uint64 hash);
#define sift_sbbf_probe ((bool (*)(const void *blocks, uint32 nblocks, uint64 hash)) sift_vtbl_core_host[96])
#define sift_sbbf_probe_batch_at ((uint16 (*)(const SiftSbbfOps *ops, const void *blocks, uint32 nblocks, const uint64 *hashes, uint64 *io_mask, uint16 n)) sift_vtbl_core_host[99])
#define sift_sbbf_probe_any ((bool (*)(const void *blocks, uint32 nblocks, const uint64 *hashes, uint32 n)) sift_vtbl_core_host[98])
#define sift_sbbf_probe_all ((bool (*)(const void *blocks, uint32 nblocks, const uint64 *hashes, uint32 n)) sift_vtbl_core_host[97])
#define sift_sbbf_blocks_for ((uint32 (*)(uint64 n_keys, uint32 bits_per_key)) sift_vtbl_core_host[91])
#define sift_sbbf_fpr ((double (*)(uint64 n_keys, uint32 nblocks)) sift_vtbl_core_host[92])
typedef enum SiftCmpOp
{
	SCMP_EQ = 0,
	SCMP_NE = 1,
	SCMP_LT = 2,
	SCMP_LE = 3,
	SCMP_GT = 4,
	SCMP_GE = 5
} SiftCmpOp;
#define SIFT_AK_LUT_PAD	4
typedef struct SiftAggKernels
{
	uint16		(*mask_andn_del) (uint64 *dst, const uint64 *del, uint16 n);
	uint16		(*mask_and) (uint64 *dst, const uint64 *a, const uint64 *b, uint16 n);
	uint16		(*mask_to_sel16) (uint16 *sel, const uint64 *mask, uint16 n);
	uint16		(*key_present_apply) (uint64 *dst, const uint64 *kp, const uint64 *doc_valid, uint16 n, bool negate);
	void		(*cmp_i32) (uint64 *out, const int32 *v, uint16 n, SiftCmpOp op, int32 c);
	void		(*cmp_i64) (uint64 *out, const int64 *v, uint16 n, SiftCmpOp op, int64 c);
	void		(*cmp_f64) (uint64 *out, const double *v, uint16 n, SiftCmpOp op, double c);
	void		(*cmp_i128) (uint64 *out, const SiftI128 *v, uint16 n, SiftCmpOp op, SiftI128 c);
	void		(*cmp2_i32) (uint64 *out, const int32 *a, const int32 *b, uint16 n, SiftCmpOp op);
	void		(*cmp2_i64) (uint64 *out, const int64 *a, const int64 *b, uint16 n, SiftCmpOp op);
	void		(*cmp2_f64) (uint64 *out, const double *a, const double *b, uint16 n, SiftCmpOp op);
	void		(*lut_u32) (uint64 *out, const uint32 *v, uint16 n, uint32 base, uint32 nlut, const uint8 *lut);
	void		(*in_set_i64) (uint64 *out, const int64 *v, uint16 n, const int64 *set, uint8 nset);
	void		(*cmp_strview_eq) (uint64 *out, const SiftStrView *v, const uint64 *valid, uint16 n, SiftStrView target);
	void		(*stream_run_ne_i64) (uint64 *out, const int64 *v, const uint64 *valid, uint16 n);
	void		(*hash_i32) (uint64 *h, const int32 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_i64) (uint64 *h, const int64 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_i128) (uint64 *h, const SiftI128 *v, const uint16 *sel, uint16 n, bool mix);
	void		(*hash_strview) (uint64 *h, const SiftStrView *v, const uint16 *sel, uint16 n, bool mix);
	int64		(*sum_i32) (const int32 *v, const uint64 *mask, uint16 n);
	bool		(*sum_i64_checked) (const int64 *v, const uint64 *mask, uint16 n, int64 *out);
	SiftI128	(*sum_i64_to_i128) (const int64 *v, const uint64 *mask, uint16 n, SiftI128 init);
	SiftI128	(*sum_i128) (const SiftI128 *v, const uint64 *mask, uint16 n, SiftI128 init);
	double		(*sum_f64_fast) (const double *v, const uint64 *mask, uint16 n, double init);
	bool		(*minmax_i32) (int32 *mn, int32 *mx, const int32 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_i64) (int64 *mn, int64 *mx, const int64 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_i128) (SiftI128 *mn, SiftI128 *mx, const SiftI128 *v, const uint64 *mask, uint16 n);
	bool		(*minmax_f64) (double *mn, double *mx, const double *v, const uint64 *mask, uint16 n);
	void		(*count_gid) (int64 *cnt, const uint32 *gid, const uint16 *sel, uint16 n);
	void		(*sum_gid_i32) (int64 *acc, const uint32 *gid, const int32 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i64) (int64 *acc, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i64_to_i128) (SiftI128 *acc, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_i128) (SiftI128 *acc, const uint32 *gid, const SiftI128 *v, const uint16 *sel, uint16 n);
	void		(*sum_gid_f64_fast) (double *acc, const uint32 *gid, const double *v, const uint16 *sel, uint16 n);
	void		(*minmax_gid_i64) (int64 *mn, int64 *mx, const uint32 *gid, const int64 *v, const uint16 *sel, uint16 n);
	void		(*minmax_gid_f64) (double *mn, double *mx, const uint32 *gid, const double *v, const uint16 *sel, uint16 n);
	void		(*lin_i64) (int64 *dst, const int64 *a, int32 ka, const int64 *b, int32 kb, uint16 n);
	void		(*mulw_i64) (int64 *dst, const int64 *a, const int64 *b, uint16 n);
	uint16		(*mask_and_gran) (uint64 *dst, const uint64 *a, const uint64 *b, uint16 n);
	void		(*dict_pair_gid) (uint32 *gid, const uint32 *c0, const uint64 *valid0, uint32 null0, const uint32 *c1, const uint64 *valid1,
								  uint32 null1, uint32 dom1, const uint16 *sel, uint16 n);
	bool		(*sbbf_probe_any) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint32 nhashes);
	bool		(*sbbf_probe_all) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint32 nhashes);
	uint16		(*sbbf_probe_vec_hash) (const SiftSbbfBlock *blocks, uint32 nblocks, const uint64 *hashes, uint64 *io_mask, uint16 n);
	uint16		(*sbbf_probe_vec_i64) (const SiftSbbfBlock *blocks, uint32 nblocks, int64 min_key, int64 max_key, const int64 *keys, uint64 *io_mask,
									   uint16 n);
} SiftAggKernels;
#define SIFT_GRAN_ROWS		8192
extern PGDLLIMPORT const SiftAggKernels *sift_aggk;
extern const SiftAggKernels sift_aggkern_scalar;
#define sift_aggkern_for ((const SiftAggKernels *(*)(SiftSimdLevel level)) sift_vtbl_agg_exec_host[4])
#define sift_aggkern_init ((void (*)(void)) sift_vtbl_agg_exec_host[5])
#define sift_aggk_hash_init ((void (*)(void)) sift_vtbl_agg_exec_host[2])
static inline uint64
sift_aggk_hash1(uint64 x)
{
	x = (x ^ (x >> 32)) * UINT64CONST(0x9E3779B97F4A7C15);
	x = (x ^ (x >> 29)) * UINT64CONST(0xBF58476D1CE4E5B9);
	return x ^ (x >> 32);
}
#define sift_aggk_hash_bytes ((uint64 (*)(const void *p, uint32 len)) sift_vtbl_agg_exec_host[1])
#define sift_aggk_hash_lenpfx ((uint64 (*)(const void *p, uint32 len)) sift_vtbl_agg_exec_host[3])
#define SIFT_HASH_RADIX(h, bits)	((uint32) ((h) >> (64 - (bits))))
#define SIFT_STREAM_NO_LIMIT	UINT64_MAX
typedef struct SiftStreamBatch
{
	uint16		n;
	const SiftVec *const *keys;
	int			nvals;			/* the aggregate slots */
	const SiftVec *const *val;	/* SVEC_I32, SVEC_I64 or SVEC_F64; NULL: the slot counts rows */
	const uint64 *const *filter;	/* the rows that pass the slot's FILTER, NULL: every row */
	const uint64 *mask;			/* the active rows, NULL: all n */
} SiftStreamBatch;
typedef bool (*SiftStreamNext) (void *src, SiftStreamBatch *out);
typedef struct SiftStreamVal
{
	uint64		n;
	uint64		n_nan;			/* of n, the NaNs of a numeric: its sum, its average and its max are NaN, and its min when every value is */
	SiftI128	sum;
	int64		min;
	int64		max;
	double		fsum;
	bool		fsum_overflow;	/* the sum of finite values overflowed: float8 sum and avg raise, count, min and max do not */
	double		fmin;
	double		fmax;
} SiftStreamVal;
typedef struct SiftStreamGroup
{
	int64		   *key;
	bool	   *key_nulls;
	uint64		rows;
	SiftStreamVal *v;
} SiftStreamGroup;
typedef struct SiftStreamRow
{
	int64		   *key;
	bool	   *key_nulls;
	int64		val;
	bool		val_null;
} SiftStreamRow;
typedef struct SiftPartCursor
{
	SiftStreamNext next;
	void	   *src;
	SiftStreamBatch batch;
	uint16		pos;
	bool		live;
} SiftPartCursor;
typedef struct SiftStreamExec
{
	SiftPartCursor *cursors;
	uint32		n_parts;
	int			nkeys;
	int			nvals;
	SiftStreamRow scratch[3];
	bool		descending;
	bool		rows_mode;		/* Top-N: every row is emitted, not grouped */
	bool		done;
	SiftStreamGroup cur_group;
	bool		has_cur_group;
	uint64		offset_count;
	uint64		limit_count;
	uint64		emitted;		/* the groups or rows out, those of the offset included */
	void		(*emit_group) (void *arg, const SiftStreamGroup *g);
	void		(*emit_row) (void *arg, const SiftStreamRow *r);
	void	   *arg;
} SiftStreamExec;
extern void sift_stream_init(SiftStreamExec *se, int nkeys, int nvals, bool descending, bool rows_mode, uint64 offset, uint64 limit,
							 void (*emit_group) (void *, const SiftStreamGroup *), void (*emit_row) (void *, const SiftStreamRow *),
							 void *arg);
#define sift_stream_add_source ((void (*)(SiftStreamExec *se, SiftStreamNext next, void *src)) sift_vtbl_agg_exec_host_pg[179])
#define sift_stream_free ((void (*)(SiftStreamExec *se)) sift_vtbl_agg_exec_host_pg[180])
#define SIFT_VEXPR_MAX_REGS		16
#define SIFT_VEXPR_MAX_MASKS	16
#define SIFT_VEXPR_MAX_OPS		1024
#define SIFT_VEXPR_MAX_ARGS		255
#define SIFT_VEXPR_MAX_IN_ELEMS	4096
typedef enum SiftVexprKind
{
	SVX_COL,					/* column aux of the input, of type (a numeric: scale and prec) */
	SVX_CONST,					/* i64 (int4, int8, a numeric of scale) or f64 (float8) of type */
	SVX_NULL,					/* NULL of type (a numeric: scale) */
	SVX_CAST,					/* args[0] to type: int4 to int8, float8, numeric or int8 to float8, numeric, a numeric to float8 */
	SVX_ADD,
	SVX_SUB,
	SVX_MUL,
	SVX_DIV,
	SVX_MOD,					/* of integers */
	SVX_NEG,
	SVX_ABS,
	SVX_CMP,					/* aux = SiftCmpOp, flag = IS DISTINCT FROM */
	SVX_IN,						/* membership in set, flag = NOT IN */
	SVX_AND,					/* flag = top-level conjunction: drop FALSE and NULL (VOP_ACT_AND) */
	SVX_OR,
	SVX_NOT,
	SVX_IS_NULL,
	SVX_IS_NOT_NULL,
	SVX_MASK_IN,				/* the boolean input aux: a boolean column, or jsonb_exists(doc, key) */
	SVX_BOOL_CONST,				/* flag */
	SVX_COALESCE,				/* two or more arguments of one type */
	SVX_CASE,					/* aux = the WHENs: args = cond, then, ..., and an else when flag */
	SVX_DATE_TRUNC,				/* aux = SiftVxUnit of args[0], a timestamp (type int64); zone: set for a timestamptz, the zone its instants are read in */
	SVX_EXTRACT,				/* aux = SiftVxField of args[0], a timestamp or timestamptz (int64) or a date (int32); zone as of date_trunc */
	SVX_STR_UNARY,				/* aux: 0 = LOWER, 1 = UPPER; collid */
	SVX_STR_SUBSTR,				/* args: text, start [, count] */
	SVX_STR_CONCAT,				/* args: a, b; flag: strict (||) vs NULL-skipping (concat) */
	SVX_JSONB_TEXT,				/* args: jsonb doc (SVEC_DATUM), text key (SVEC_STRVIEW) -> SVEC_STRVIEW */
	SVX_STR_MATCH				/* args: text; ext: SiftVexprPat; flags: REGEX/ICASE/NEGATE; collid */
} SiftVexprKind;
typedef enum SiftVxField
{
	SVF_YEAR,
	SVF_QUARTER,
	SVF_MONTH,
	SVF_DAY,
	SVF_DOW,
	SVF_ISODOW,
	SVF_DOY,
	SVF_HOUR,
	SVF_MINUTE,
	SVF_EPOCH
} SiftVxField;
typedef struct SiftVexprNode
{
	SiftVexprKind kind;
	SiftVecType type;			/* of the value: SVEC_BOOL for a boolean (it is told of a COALESCE or a CASE by it) */
	int16		scale;			/* a numeric: the digits after the point */
	uint8		prec;			/* a numeric column: the most digits of a value (0: 18 for SVEC_NUM64, 38 for SVEC_NUM128) */
	int32		aux;
	int64		i64;
	double		f64;
	bool		flag;
	uint16		flags;
	uint32		collid;
	struct ZoneOff *zone;
	const struct SiftInSet *set;
	const void *ext;
	Datum		value;
	uint16		nargs;
	const struct SiftVexprNode *args[SIFT_VEXPR_MAX_ARGS];
} SiftVexprNode;
typedef enum SiftVecOpCode
{
	VOP_LOAD_COL,
	VOP_LOAD_CONST,
	VOP_LOAD_NULL,
	VOP_CAST,
	VOP_ADD,
	VOP_SUB,
	VOP_MUL,
	VOP_DIV,
	VOP_NEG,
	VOP_ABS,
	VOP_CMP,
	VOP_IS_NULL,
	VOP_MASK_AND,
	VOP_MASK_OR,
	VOP_MASK_NOT,
	VOP_MASK_IN,
	VOP_MASK_CONST,
	VOP_INIT_NULL,				/* dst has no valid row (the start of a CASE) */
	VOP_COPY,					/* dst = a, in a buffer of dst (a column is read in place until something needs to write it) */
	VOP_BLEND,					/* the rows of mask c: dst takes a with its validity */
	VOP_ACT_COPY,				/* live rows of slot dst = those of slot a */
	VOP_ACT_AND,				/* dst = a and the rows of slot b that are true */
	VOP_ACT_ANDN,				/* dst = a and not the rows of slot b that are true */
	VOP_ACT_NOTFALSE,			/* dst = a and the rows of slot b that are not false (true or unknown) */
	VOP_ACT_NOTVALID,			/* dst = a and the rows where register b is NULL */
	VOP_SKIP_IF_EMPTY,			/* when the live rows of slot a are none, the next aux operations are jumped over */
	VOP_RESCALE,				/* a numeric times 10^aux, in type */
	VOP_DATE_TRUNC,				/* aux = SiftVxUnit, zone = that of a timestamptz */
	VOP_EXTRACT,				/* aux = SiftVxField, zone = that of a timestamptz, type = the input (int32 a date, int64 a timestamp), type_to numeric of scale */
	VOP_MASK_BLEND,				/* the rows of slot c take the true and known bits of slot a: a boolean CASE and COALESCE */
	VOP_MASK_UNKNOWN,			/* slot dst has no known row (the start of a boolean CASE) */
	VOP_MASK_ISNULL,			/* slot dst: the rows where boolean slot a is unknown are true, aux = 1 for IS NOT NULL */
	VOP_ACT_UNKNOWN,			/* dst = a and the rows where boolean slot b is unknown */
	VOP_MOD,					/* an integer remainder: not in the device kernels (agg/gpu/emit.c) */
	VOP_IN,
	VOP_MASK_CMP,
	VOP_STR_UNARY,
	VOP_STR_SUBSTR,
	VOP_STR_CONCAT,
	VOP_JSONB_TEXT,
	VOP_STR_MATCH
} SiftVecOpCode;
#define VOP_FLAG_CONST_B		1	/* the second operand is imm_i64 / imm_f64 */
typedef struct SiftVecOp
{
	uint8		op;				/* SiftVecOpCode */
	uint8		type;			/* SiftVecType: of the operands (the target of a CAST is type_to) */
	uint8		type_to;		/* SiftVecType */
	uint8		dst;
	uint8		a;
	uint8		b;
	uint8		c;
	uint8		act;			/* the slot of the rows that are live for this operation */
	uint16		flags;
	int16		scale;			/* of a numeric result, or the source of a cast of a numeric to float8 */
	int32		aux;
	uint32		collid;
	struct ZoneOff *zone;
	union
	{
		int64		imm_i64;
		double		imm_f64;
		const struct SiftInSet *set;
		const void *ext;
		Datum		value;
	};
} SiftVecOp;
typedef struct SiftVexprProg
{
	SiftVecOp	ops[SIFT_VEXPR_MAX_OPS];
	uint16		n_ops;
	uint8		n_regs;
	uint8		n_masks;
	bool		out_is_bool;
	bool		wide;			/* a register holds 128-bit values: the register file is made for them at the first run */
	uint8		out;			/* the register of the value, or the slot of the boolean */
	SiftVecType out_type;
	int16		out_scale;
} SiftVexprProg;
typedef struct SiftVexprMaskIn
{
	const uint64 *bits;
	const uint64 *valid;
} SiftVexprMaskIn;
typedef struct SiftVexprIn
{
	const SiftVec *cols;
	const SiftVexprMaskIn *masks;
} SiftVexprIn;
typedef struct SiftVexprCtx SiftVexprCtx;
typedef struct SiftVexprOut
{
	bool		is_bool;
	const SiftVec *vec;
	const uint64 *true_bits;
	const uint64 *known_bits;
} SiftVexprOut;
#define sift_vexpr_compile ((bool (*)(const SiftVexprNode *root, SiftVexprProg *out)) sift_vtbl_agg_exec_host_pg[212])
#define sift_vexpr_ctx_new ((SiftVexprCtx * (*)(MemoryContext cxt)) sift_vtbl_agg_exec_host_pg[214])
#define sift_vexpr_ctx_free ((void (*)(SiftVexprCtx *ctx)) sift_vtbl_agg_exec_host_pg[213])
#define sift_vexpr_eval ((void (*)(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVexprIn *in, const uint64 *active, uint16 n, SiftVexprOut *out)) sift_vtbl_agg_exec_host_pg[215])
extern uint16 sift_vexpr_filter(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVexprIn *in, uint64 *active, uint16 n);
static inline SiftStrView
sift_vstr_make(const char *p, uint32 len)
{
	SiftStrView v;
	memset(&v, 0, sizeof(v));
	v.len = len;
	if (len > 12)
	{
		memcpy(v.prefix, p, 4);
		v.u.ptr = p;
	}
	else if (len > 0)
		memcpy((char *) &v + 4, p, len);
	return v;
}
typedef struct Fail
{
	int32		row;
	uint8		kind;
	int32		at;
	void	   *host;
} Fail;
#define VX_BINARY_PROTO(NAME, T) \
	extern void NAME(T *d, const T *a, const T *b, T bc, bool bk, const uint64 *chk, uint16 n, Fail *f)
#define VX_UNARY_PROTO(NAME, T) \
	extern void NAME(T *d, const T *a, const uint64 *chk, uint16 n, Fail *f)
VX_BINARY_PROTO(vx_add_i32, int32);
VX_BINARY_PROTO(vx_sub_i32, int32);
VX_BINARY_PROTO(vx_mul_i32, int32);
VX_BINARY_PROTO(vx_div_i32, int32);
VX_BINARY_PROTO(vx_mod_i32, int32);
VX_BINARY_PROTO(vx_add_i64, int64);
VX_BINARY_PROTO(vx_sub_i64, int64);
VX_BINARY_PROTO(vx_mul_i64, int64);
VX_BINARY_PROTO(vx_div_i64, int64);
VX_BINARY_PROTO(vx_mod_i64, int64);
VX_BINARY_PROTO(vx_add_f64, double);
VX_BINARY_PROTO(vx_sub_f64, double);
VX_BINARY_PROTO(vx_mul_f64, double);
VX_BINARY_PROTO(vx_div_f64, double);
VX_BINARY_PROTO(vx_add_i16, int32);
VX_BINARY_PROTO(vx_sub_i16, int32);
VX_BINARY_PROTO(vx_mul_i16, int32);
VX_BINARY_PROTO(vx_div_i16, int32);
VX_BINARY_PROTO(vx_mod_i16, int32);
VX_BINARY_PROTO(vx_add_f32, double);
VX_BINARY_PROTO(vx_sub_f32, double);
VX_BINARY_PROTO(vx_mul_f32, double);
VX_BINARY_PROTO(vx_div_f32, double);
VX_UNARY_PROTO(vx_neg_i16, int32);
VX_UNARY_PROTO(vx_abs_i16, int32);
VX_UNARY_PROTO(vx_neg_i32, int32);
VX_UNARY_PROTO(vx_abs_i32, int32);
VX_UNARY_PROTO(vx_neg_i64, int64);
VX_UNARY_PROTO(vx_abs_i64, int64);
#define SIFT_WIN_MAX_OFFSET		4096
typedef enum SiftWinFuncKind
{
	SWIN_ROW_NUMBER,
	SWIN_RANK,
	SWIN_DENSE_RANK,
	SWIN_LAG,
	SWIN_LEAD,
	SWIN_FIRST_VALUE,
	SWIN_LAST_VALUE,
	SWIN_NTH_VALUE,
	SWIN_NTILE,
	SWIN_PERCENT_RANK,
	SWIN_CUME_DIST,
	SWIN_COUNT_STAR,
	SWIN_COUNT,
	SWIN_SUM,
	SWIN_AVG,
	SWIN_MIN,
	SWIN_MAX
} SiftWinFuncKind;
typedef enum SiftWinFrameMode
{
	SWIN_FRAME_RANGE = 0,
	SWIN_FRAME_ROWS,
	SWIN_FRAME_GROUPS
} SiftWinFrameMode;
typedef enum SiftWinBoundKind
{
	SWIN_BND_UNBOUNDED_PRECEDING = 0,
	SWIN_BND_OFFSET_PRECEDING,
	SWIN_BND_CURRENT_ROW,
	SWIN_BND_OFFSET_FOLLOWING,
	SWIN_BND_UNBOUNDED_FOLLOWING
} SiftWinBoundKind;
typedef enum SiftWinExcludeKind
{
	SWIN_EXCL_NONE = 0,
	SWIN_EXCL_CURRENT_ROW,
	SWIN_EXCL_GROUP,
	SWIN_EXCL_TIES
} SiftWinExcludeKind;
typedef struct SiftWinFrame
{
	SiftWinFrameMode mode;
	SiftWinBoundKind start_kind;
	SiftWinBoundKind end_kind;
	SiftWinExcludeKind exclude;
	int64		start_off;
	int64		end_off;
} SiftWinFrame;
typedef enum SiftWinMode
{
	SWIN_MODE_WINDOW,
	SWIN_MODE_DISTINCT_FIRST,
	SWIN_MODE_DISTINCT_LAST
} SiftWinMode;
typedef struct SiftWinNum
{
	uint64		coef_lo;
	int32		coef_hi;
	int32		scale;
} SiftWinNum;
typedef union SiftWinVal
{
	int64		i;
	double		f;
	SiftI128	w;
	SiftWinNum	num;
} SiftWinVal;
typedef struct SiftWinFuncSpec
{
	SiftWinFuncKind kind;
	SiftVecType arg_type;		/* vector type of the argument column; unused by ranks, COUNT(*), PERCENT_RANK, CUME_DIST */
	bool		range_frame;	/* COUNT .. MAX: RANGE (the default with an ORDER BY) and not ROWS; needs n_ord > 0 */
	bool		rows_frame;		/* FIRST_VALUE, COUNT .. MAX: bounded/custom ROWS BETWEEN frame_start AND frame_end */
	int32		frame_start;	/* SIFT_WIN_FRAME_UNBOUNDED or signed offset (-N PRECEDING, 0 CURRENT ROW, +N FOLLOWING) */
	int32		frame_end;		/* signed offset (-M PRECEDING, 0 CURRENT ROW, +M FOLLOWING) */
	uint32		offset;			/* LAG, LEAD: the offset (1 where the SQL has none), 0 .. SIFT_WIN_MAX_OFFSET */
	bool		has_default;	/* LAG, LEAD: default_val is the value of a row outside the partition, NULL otherwise */
	SiftWinVal	default_val;
	bool		nth_const;		/* NTILE, NTH_VALUE: constant/param n is in nth_null / nth_val (else from batch arg/arg2) */
	bool		nth_null;
	int64		nth_val;
	uint32		arg_typid;		/* PostgreSQL type OID when arg_type is SVEC_STRVIEW / SVEC_DATUM / SVEC_NUM* */
	int16		arg_scale;		/* numeric scale for SVEC_NUM64 / SVEC_NUM128 */
} SiftWinFuncSpec;
typedef struct SiftWinTopK
{
	bool		active;
	int			func;			/* the ROW_NUMBER, RANK or DENSE_RANK function */
	int64		k;				/* rows (ranks) <= k are wanted */
} SiftWinTopK;
typedef struct SiftWindowSpec
{
	SiftWinMode mode;
	int			n_part;
	int			n_ord;
	int			n_funcs;
	SiftWinFuncSpec *funcs;
	SiftWinTopK topk;
	bool		has_frame;
	SiftWinFrame frame;
	uint64		offset;			/* rows skipped before the first one emitted */
	uint64		limit;			/* rows emitted, SIFT_WIN_NO_LIMIT for all: the source is not read past them */
} SiftWindowSpec;
typedef struct SiftWinBatch
{
	uint16		n;
	const SiftVec **part;
	const SiftVec **ord;
	const SiftVec **arg;	/* the argument column of each function that has one, NULL for the others */
	const SiftVec **arg2;	/* NTH_VALUE: non-constant second argument column, NULL when constant */
	const uint64 *tag;			/* a number per row, given back with it (the row of the input, a row id): NULL = none */
	const uint64 *mask;			/* the rows taken, NULL = all n */
} SiftWinBatch;
typedef struct SiftWinRow SiftWinRow;
typedef bool (*SiftWinNext) (void *src, SiftWinBatch *out);
typedef void (*SiftWinSkip) (void *src, const int64 *part_key, const bool *part_nulls);
typedef void (*SiftWinEmit) (void *arg, const SiftWinRow *row);
typedef struct SiftWindowExec SiftWindowExec;
extern SiftWindowExec *sift_window_create(MemoryContext cxt, const SiftWindowSpec *spec, uint64 max_bytes, SiftWinNext next, SiftWinSkip skip, void *src, SiftWinEmit emit, void *emit_arg);
#endif /* SIFT_AGG_VEC_H */
