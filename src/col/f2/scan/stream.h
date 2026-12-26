/*
 * col/f2/scan/stream.h - the addresses of an unordered scan that returns no column (an index scan, or an index-only scan of no attribute), held in memory and handed to the executor in the order
 * of the addresses, in place of a sort that exists to spill. Past work_mem the scan moves to that sort (col/f2/scan/ret.c) with the addresses it holds.
 */
#ifndef SIFT_F2_SCAN_STREAM_H
#define SIFT_F2_SCAN_STREAM_H

#include "col/f2/scan/int.h"

/* Every key held, in order, to put; the stream is empty after it */
extern void sift_f2_stream_drain(F2Scan *s, void (*put) (F2Scan *s, uint64 key));

/* Ends the collection: the keys are put in order */
extern void sift_f2_stream_finish(F2Scan *s);

#endif							/* SIFT_F2_SCAN_STREAM_H */
