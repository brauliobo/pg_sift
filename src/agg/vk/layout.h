/*
 * agg/vk/layout.h - the words the host and the shaders exchange (agg/vk/shaders/common_decode.glsl, common_vexpr.glsl, vk_decode.comp
 * name the same numbers). Plain C, no PostgreSQL headers.
 */
#ifndef SIFT_AGG_VK_LAYOUT_H
#define SIFT_AGG_VK_LAYOUT_H

/* the aggregate kinds the kernels know */
#define SIFT_VK_AK_COUNT_STAR	0u
#define SIFT_VK_AK_COUNT		1u
#define SIFT_VK_AK_SUM_I		2u
#define SIFT_VK_AK_SUM_F		3u
#define SIFT_VK_AK_MIN			4u
#define SIFT_VK_AK_MAX			5u
#define SIFT_VK_AK_MIN_F		6u
#define SIFT_VK_AK_MAX_F		7u

/* the encodings of a chunk (SiftChunkEnc of col/granule/granule.h) the decoder takes */
#define SIFT_VK_ENC_INT_FOR		2u
#define SIFT_VK_ENC_INT_DELTA	3u
#define SIFT_VK_ENC_INT_CONST	4u
#define SIFT_VK_ENC_DICT_CODE	5u
#define SIFT_VK_ENC_FLOAT_RAW	7u
#define SIFT_VK_ENC_ALL_NULL	9u
#define SIFT_VK_ENC_BOOL_BITS	10u
#define SIFT_VK_ENC_NUM64		11u
#define SIFT_VK_ENC_RLE			15u
#define SIFT_VK_ENC_ALP			16u
#define SIFT_VK_ENC_ALP_RD		25u

/* chunk flags */
#define SIFT_VK_CF_LZ4			1u		/* the record is {algorithm, raw length} and an LZ4 block of the validity and the body */
#define SIFT_VK_CF_ALL_VALID	2u
#define SIFT_VK_CF_ALL_NULL		4u
#define SIFT_VK_CF_NULL_SPARSE	8u		/* the validity is a count and a list of the rows that are null */
#define SIFT_VK_CF_NONNULL_SPARSE 16u	/* ... of the rows that hold a value */

/* the operations of a program: those of SiftVecOpCode (agg/vexpr/vexpr.h), and the membership of a set */
enum SiftVkOp
{
	SIFT_VK_OP_LOAD_COL, SIFT_VK_OP_LOAD_CONST, SIFT_VK_OP_LOAD_NULL, SIFT_VK_OP_CAST, SIFT_VK_OP_ADD, SIFT_VK_OP_SUB,
	SIFT_VK_OP_MUL, SIFT_VK_OP_DIV, SIFT_VK_OP_NEG, SIFT_VK_OP_ABS, SIFT_VK_OP_CMP, SIFT_VK_OP_IS_NULL, SIFT_VK_OP_MASK_AND,
	SIFT_VK_OP_MASK_OR, SIFT_VK_OP_MASK_NOT, SIFT_VK_OP_MASK_COL, SIFT_VK_OP_MASK_CONST, SIFT_VK_OP_INIT_NULL, SIFT_VK_OP_COPY,
	SIFT_VK_OP_BLEND, SIFT_VK_OP_ACT_COPY, SIFT_VK_OP_ACT_AND, SIFT_VK_OP_ACT_ANDN, SIFT_VK_OP_ACT_NOTFALSE,
	SIFT_VK_OP_ACT_NOTVALID, SIFT_VK_OP_SKIP_IF_EMPTY, SIFT_VK_OP_RESCALE, SIFT_VK_OP_DATE_TRUNC, SIFT_VK_OP_EXTRACT,
	SIFT_VK_OP_MASK_BLEND, SIFT_VK_OP_MASK_UNKNOWN, SIFT_VK_OP_MASK_ISNULL, SIFT_VK_OP_ACT_UNKNOWN,
	SIFT_VK_OP_IN_SET = 40
};

/* the types of the operands */
enum SiftVkType { SIFT_VK_T_I32, SIFT_VK_T_I64, SIFT_VK_T_NUM, SIFT_VK_T_F64 };

enum SiftVkCmp { SIFT_VK_CMP_EQ, SIFT_VK_CMP_NE, SIFT_VK_CMP_LT, SIFT_VK_CMP_LE, SIFT_VK_CMP_GT, SIFT_VK_CMP_GE };

/* the errors a program raises (the first word of the error of a result) */
enum SiftVkProgErr
{
	SIFT_VK_PE_INT4 = 1, SIFT_VK_PE_INT8, SIFT_VK_PE_DIV0, SIFT_VK_PE_FLOAT_OVF, SIFT_VK_PE_FLOAT_UNF,
	SIFT_VK_PE_UNSUP, SIFT_VK_PE_RANGE, SIFT_VK_PE_TIME, SIFT_VK_PE_DATE
};

#define SIFT_VK_OP_WORDS		8u

#endif
