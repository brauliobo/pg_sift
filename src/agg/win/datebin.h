/*
 * agg/win/datebin.h - date_bin() as a vector kernel, the exact quotient of a NUMERIC average, and the window executor SiftWinx that takes FILTER (WHERE ..) and the exact NUMERIC AVG.
 *
 * date_bin(stride, source, origin) of a timestamp or timestamptz is integer arithmetic on microseconds when the stride has no months (a day is 24 hours, as in timestamp_bin): the bin of
 * a source is origin + floor((source - origin) / stride) * stride. sift_datebin_* is that arithmetic with PostgreSQL's checks and the order of them (infinite source: itself; infinite origin, months in the
 * stride, a stride that overflows or is not positive, an overflow of the difference or the result: the errors of timestamp_bin), over the active rows of a batch; a stride with months or years is an error in
 * PostgreSQL too, so no calendar or DST rule enters (a timestamptz is binned in UTC microseconds, as timestamptz_bin does). The strides of every dashboard (1 s, 1, 5, 10, 15, 30 min, 1, 6, 12 h, 1, 7 d) run as
 * divisions by a constant. The kernel reports the first row that raises and why; the caller raises it only for a row that survives its predicates, and raises what PostgreSQL does.
 *
 * sift_numavg_exact is numeric_avg of a sum and a count: the quotient of numeric_div with the display scale select_div_scale gives it and the rounding half away from zero, in 128-bit integers; no float8
 * enters, so a NUMERIC average has no drift (EXT-24). The result is sign, magnitude and scale: it is not ok (and PostgreSQL's own numeric_div is to be used) when the quotient does not fit 128 bits.
 *
 * SiftWinx is the window executor for the aggregates the executor of agg/window.h does not take: COUNT, SUM, AVG, MIN and MAX with a FILTER (WHERE ..) clause, over int2, int4, int8, float8 and numeric
 * columns (a numeric is the scaled integer of agg/vec.h), from the start of the partition to the current row as ROWS or as RANGE (the rows of the same ORDER BY value are in the frame: their value
 * is the one after the last of them, so a peer group is held, by its row ids only, until it ends). ROW_NUMBER, RANK and DENSE_RANK are there so that one window clause is one executor. LAG, LEAD and
 * FIRST_VALUE of any of those column types (a date or a timestamp is an integer here) take no frame: LAG keeps a ring of the last offset values of its argument, LEAD holds the rows that wait for the
 * rows it looks ahead to (a ring of the most offset + 1 of them, bounded by max_pending), FIRST_VALUE the first row of the partition. VAR_POP, VAR_SAMP, STDDEV_POP and STDDEV_SAMP are the exact
 * state of agg/win/x_var.h folded over the frame as the other aggregates are. The input
 * is in the order of the partition keys and then of the window order (as for agg/window.h); a FILTER is a bitmap of the rows that pass it, the form agg/vexpr.h makes. An aggregate ignores a row
 * that does not pass its filter or whose argument is NULL, and has no value (NULL) while it has seen none, except the counts, which are 0.
 */
#ifndef SIFT_AGG_WIN_DATEBIN_H
#define SIFT_AGG_WIN_DATEBIN_H

#include "core/calendar.h"

#include "agg/vec.h"
#include "agg/batch.h"
#include "agg/win/x_var.h"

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

#endif							/* SIFT_AGG_WIN_DATEBIN_H */
