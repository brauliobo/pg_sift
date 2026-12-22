#ifndef SIFT_MAINT_HISTORY_H
#define SIFT_MAINT_HISTORY_H

#include "datatype/timestamp.h"

#define SIFT_MAINT_HISTORY_SLOTS 256

#define SIFT_MHIST_MANUAL		(1U << 0)
#define SIFT_MHIST_HAS_BLOCKS	(1U << 1)

typedef struct SiftMaintHistoryEntry
{
	uint64		seq;
	Oid			db;
	Oid			rel;
	TimestampTz started_at;
	TimestampTz finished_at;
	int64		duration_ms;
	int64		scanned_rows;
	int64		copied_rows;
	int64		carried_rows;
	int64		bytes_written;
	int64		wal_bytes;
	int64		blocks_before;
	int64		blocks_after;
	int64		blocks_shrunk;
	uint32		sqlstate;
	uint16		rebuild_reasons;
	uint16		shrink_blocked;
	uint8		kind;
	uint8		tier;
	uint8		step;
	uint8		trigger;
	uint8		am;
	uint8		flags;
	uint8		pad[10];
} SiftMaintHistoryEntry;

#endif							/* SIFT_MAINT_HISTORY_H */
