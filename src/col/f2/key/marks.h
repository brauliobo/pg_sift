#ifndef SIFT_KEY_MARKS_H
#define SIFT_KEY_MARKS_H

#include "core/host.h"

#define SIFT_KEY_COLS_MAX		8		/* SIFT_KEY_ORDER_MAX of core/range.h */
#define SIFT_KEY_BYTES_MAX		40

typedef enum SiftKeyKind
{
	SIFT_KK_BOOL = 1,
	SIFT_KK_INT2,
	SIFT_KK_INT4,
	SIFT_KK_INT8,
	SIFT_KK_FLOAT4,
	SIFT_KK_FLOAT8,
	SIFT_KK_UUID,
	SIFT_KK_NUMERIC,
	SIFT_KK_TEXT
} SiftKeyKind;

typedef struct SiftKeyCol
{
	uint8		kind;			/* SiftKeyKind */
	uint8		flags;			/* SIFT_KEYCOL_* */
} SiftKeyCol;

typedef struct SiftKeySpec
{
	uint8		ncols;			/* 1 .. SIFT_KEY_COLS_MAX */
	uint8		key_bytes;		/* bytes of a tuple kept in a mark: a multiple of 8 in SIFT_KEY_BYTES_MIN .. SIFT_KEY_BYTES_MAX */
	SiftKeyCol	cols[SIFT_KEY_COLS_MAX];
} SiftKeySpec;

/* A value of a key column: i for bool and the integers, f for the floats (a float4 promoted), p and len for the 16 bytes of a uuid, the bytes of a text, the decimal text of a numeric */
typedef struct SiftKeyVal
{
	bool		isnull;
	int64		i;
	double		f;
	const uint8 *p;
	uint32		len;
} SiftKeyVal;

#define SIFT_KEY_MARKS_MAGIC	0x4B4D524BU		/* "KMRK" */
#define SIFT_KEY_MARKS_VERSION	1
#define SIFT_KEY_MARKS_HAS_HI	1U		/* the last key of every granule follows its first; else the marks are the first keys only */

typedef struct SiftKeyMarksHdr
{
	uint32		magic;
	uint16		version;
	uint8		nkey_cols;		/* 1 .. SIFT_KEY_COLS_MAX */
	uint8		key_bytes;		/* the stride of a key: 8 .. 40, a multiple of 8 */
	uint32		ngranules;
	uint32		flags;
} SiftKeyMarksHdr;

StaticAssertDecl(sizeof(SiftKeyMarksHdr) == 16, "SiftKeyMarksHdr must be 16 bytes");

typedef struct SiftKeySubMarksHdr
{
	uint32		total_sub;		/* total 256-row sub-granule marks across all granules */
	uint16		frame_rows;		/* SIFT_KEY_SUBGRAN_ROWS (256) */
	uint16		time_col;		/* 1 + leaf index of primary time column, or 0 */
} SiftKeySubMarksHdr;

StaticAssertDecl(sizeof(SiftKeySubMarksHdr) == 8, "SiftKeySubMarksHdr must be 8 bytes");

/* A section that passed sift_key_marks_open: pointers into its bytes, which stay valid as long as they do */
typedef struct SiftKeyMarks
{
	const uint8 *base;
	uint32		ngranules;
	uint8		nkey;
	uint8		key_bytes;
	bool		has_hi;
	bool		exact;
	bool		has_sub;
	uint16		sub_frame_rows;
	uint16		sub_time_col;	/* 1 + leaf index of primary time column, or 0 */
	uint32		total_sub;
	uint32		sub_stride;		/* key_bytes * 2 + (sub_time_col > 0 ? 16 : 0) */
	const uint32 *sub_off;		/* ngranules + 1 offsets into sub_base */
	const uint8 *sub_base;
} SiftKeyMarks;

/* The writer: add the first and the last row of each granule, in the order of the granules (vals: spec->ncols values each); finish returns the section (palloc'd) and frees the builder */
typedef struct SiftKeyMarksBuilder SiftKeyMarksBuilder;

#endif	/* SIFT_KEY_MARKS_H */
