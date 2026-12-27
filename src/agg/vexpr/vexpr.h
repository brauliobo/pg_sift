#ifndef SIFT_AGG_VEXPR_H
#define SIFT_AGG_VEXPR_H

#include "agg/kern/kern.h"
#include "core/host.h"
#include "agg/vec.h"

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

/* The inputs of a program: columns by index, and the booleans (bits = the rows that are true where valid; valid NULL = all valid) */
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

/* What a program gave: a value register, or a boolean as the rows that are true and the rows that are known (the same bits outside the live rows mean nothing) */
typedef struct SiftVexprOut
{
	bool		is_bool;
	const SiftVec *vec;
	const uint64 *true_bits;
	const uint64 *known_bits;
} SiftVexprOut;

/* false when the tree is not one the machine runs */
extern bool sift_vexpr_compile(const SiftVexprNode *root, SiftVexprProg *out);

/* The register file (SIFT_VEXPR_MAX_REGS * 16 KB and the slots), allocated once per scan, in cxt */
extern SiftVexprCtx *sift_vexpr_ctx_new(MemoryContext cxt);
extern void sift_vexpr_ctx_free(SiftVexprCtx *ctx);

/* Runs prog over the n <= SIFT_VEC_LEN rows of the batch, those of active (the bits >= n zero); raises what PostgreSQL raises for the first row that has an error */
extern void sift_vexpr_eval(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVexprIn *in, const uint64 *active, uint16 n, SiftVexprOut *out);

/* active &= the rows for which the boolean program is true (an unknown row is not); returns the rows left */
extern uint16 sift_vexpr_filter(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVexprIn *in, uint64 *active, uint16 n);

/* ---- strings ---- */

static inline const char *
sift_vstr_bytes(const SiftStrView *v)
{
	return v->len <= 12 ? (const char *) v + 4 : v->u.ptr;
}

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

/* the first row of the batch that has an error, and its kind; an operation that finds one in a lower row than the noted takes its place. An operation that calls a function of the host
 * keeps the row it is at in at: an error the function raises for that row is the host error host (E_HOST) */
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

#endif	/* SIFT_AGG_VEXPR_H */
