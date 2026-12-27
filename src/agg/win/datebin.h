#ifndef SIFT_AGG_WIN_DATEBIN_H
#define SIFT_AGG_WIN_DATEBIN_H

#include "core/host.h"
#include "core/runtime.h"
#include "agg/vec.h"
#include "agg/planning.h"

/* 128-bit members of structs that palloc gives: palloc aligns to 8, not to the 16 of the plain types, and the compiler moves the plain ones with aligned instructions */
typedef __int128 SiftWinI128 __attribute__((aligned(8)));
typedef unsigned __int128 SiftWinU128 __attribute__((aligned(8)));

typedef enum SiftDateBinStatus
{
	SDB_OK = 0,
	SDB_ORIGIN_RANGE,			/* origin out of range (infinite) */
	SDB_STRIDE_MONTHS,			/* timestamps cannot be binned into intervals containing months or years */
	SDB_INTERVAL_RANGE,			/* interval out of range: the stride's microseconds, or the difference of the source and the origin, overflow */
	SDB_STRIDE_NOT_POSITIVE,	/* stride must be greater than zero */
	SDB_TS_RANGE				/* timestamp out of range */
} SiftDateBinStatus;

typedef struct SiftDateBin
{
	int64		stride_us;
	int64		origin;
	bool		date_source;
	bool		out_date;
	SiftDateBinStatus stride_status;	/* what the stride and the origin raise for any finite source */
} SiftDateBin;

extern SiftDateBinStatus sift_datebin_one(const SiftDateBin *b, int64 ts, int64 *out);
/* The active rows of the batch whose input is not NULL into out[row]; on an error *err_row is the first row that raised it and the rest of the batch is not computed */
extern SiftDateBinStatus sift_datebin_batch(const SiftDateBin *b, const SiftBatchSel *bs, const SiftVec *in, int64 *out, uint32 *err_row);
extern const char *sift_datebin_message(SiftDateBinStatus s);

#define SIFT_WINX_MAX_OFFSET	4096

#endif	/* SIFT_AGG_WIN_DATEBIN_H */
