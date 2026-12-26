/*
 * col/f2/preagg/overlay_rs.h - the sift-f2-preagg entry points behind the condition, correction, quantile and global rollup glue.
 */
#ifndef SIFT_PREAGG_OVERLAY_RS_H
#define SIFT_PREAGG_OVERLAY_RS_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/v2.h"

typedef enum SiftCondLiteralKind
{
	SIFT_LIT_NONE = 0,
	SIFT_LIT_INT,
	SIFT_LIT_BOOL,
	SIFT_LIT_TEMPORAL,
	SIFT_LIT_NUMERAL,
	SIFT_LIT_FLOAT,
	SIFT_LIT_TEXT
} SiftCondLiteralKind;

typedef struct SiftCondLiteral
{
	int			kind;			/* SiftCondLiteralKind */
	int64		i;
	double		f;
	const char *s;
	size_t		len;
} SiftCondLiteral;

typedef struct SiftGlobalTally
{
	uint64		total_nrows;
	uint64		largest;
	int			retained;
	int			added;
} SiftGlobalTally;

typedef enum SiftGlobalStep
{
	SIFT_GLOBAL_DROP = 0,
	SIFT_GLOBAL_REUSE,
	SIFT_GLOBAL_SUBTRACT_MEMBERS,
	SIFT_GLOBAL_SUBTRACT_ROWS
} SiftGlobalStep;

#endif							/* SIFT_PREAGG_OVERLAY_RS_H */
