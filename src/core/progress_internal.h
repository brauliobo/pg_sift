#ifndef SIFT_PROGRESS_INTERNAL_H
#define SIFT_PROGRESS_INTERNAL_H

#include "datatype/timestamp.h"
#include "core/phase.h"
#include "core/progress.h"

#define PROGRESS_PARTICIPANTS 5
#define PROGRESS_CELLS 5
#define PROGRESS_HISTORY 31

#define PROGRESS_BUFFERS(X) \
	X(shared_blks_hit) X(shared_blks_read) X(shared_blks_dirtied) X(shared_blks_written) \
	X(local_blks_hit) X(local_blks_read) X(local_blks_dirtied) X(local_blks_written) \
	X(temp_blks_read) X(temp_blks_written)

#define PROGRESS_WAL(X) X(wal_records) X(wal_fpi) X(wal_bytes)

typedef enum ProgressIO
{
#define X(name) IO_##name,
	PROGRESS_BUFFERS(X)
	PROGRESS_WAL(X)
#undef X
	IO_REQUESTS,
	IO_PAGES,
	IO_CACHE,
	IO_COUNT
} ProgressIO;

typedef enum ProgressState
{
	PROGRESS_STARTING,
	PROGRESS_RUNNING,
	PROGRESS_WAITING,
	PROGRESS_SPILLING,
	PROGRESS_COMPLETE,
	PROGRESS_FAILED
} ProgressState;

typedef enum ProgressLoss
{
	PROGRESS_OK,
	PROGRESS_SATURATED,
	PROGRESS_UNAVAILABLE,
	PROGRESS_TRUNCATED,
	PROGRESS_OVERFLOW,
	PROGRESS_MISSING,
	PROGRESS_PARTIAL
} ProgressLoss;

typedef struct ProgressSample
{
	int			pid;
	ProgressState state;
	uint64		seq;
	TimestampTz updated;
	uint64		done;
	uint64		bytes;
	uint64		mem_bytes;
	uint64		mem_budget;
	uint64		spills;
	uint64		io[IO_COUNT];
	uint64		value[PROGRESS_CELLS];
	uint64		peak[PROGRESS_CELLS];
	uint64		reserved[PROGRESS_CELLS];
	uint8		measured;
	uint8		grants;
	ProgressLoss loss;
	uint32		wait_event;
} ProgressSample;

typedef struct ProgressRow
{
	SiftProgressHandle handle;
	uint64		parent;
	uint64		seq;
	uint64		phase_seq;
	uint64		pass;
	uint64		prior_bytes;
	Oid			db;
	Oid			role;
	Oid			session;
	Oid			rel;
	Oid			heap;
	Oid			file;
	int			leader;
	int			proc;
	TimestampTz leader_start;
	TimestampTz started;
	int			planned;
	int			launched;
	SiftJob		job;
	SiftPhaseId phase;
	char		label[16];
	char		subphase[20];
	bool		refresh_recorded;
	bool		inputs_recorded;
	bool		step_more;
	SiftBoundValue goal;
	SiftResourceId ids[PROGRESS_CELLS];
	int			ncells;
	SiftBoundValue bounds[PROGRESS_CELLS];
	uint64		prior_temp;
	uint64		prior_spills;
	uint64		copied;
	uint64		carried;
	uint64		inputs_published;
	uint64		inputs_remaining;
	uint32		candidate_granules;
	uint32		decoded_granules;
	uint64		candidate_bytes;
	uint64		decoded_bytes;
	uint64		unique_written_bytes;
	Oid			am;
	uint16		rebuild_reasons;
	uint16		defer_reasons;
	ProgressSample participants[PROGRESS_PARTICIPANTS];
} ProgressRow;

typedef struct ProgressHistory
{
	SubTransactionId sub;
	int			count;
	bool		truncated;
	ProgressRow rows[PROGRESS_HISTORY];
} ProgressHistory;

extern ProgressSample sift_progress_sum(const ProgressRow *row);
extern void sift_progress_legacy(const ProgressRow *row, void *arg);
extern void sift_progress_notice(const ProgressRow *row, const char *name, TimestampTz since, const char *next);
extern const ProgressHistory *sift_progress_last(void);
extern void sift_progress_visit(void (*visit) (const ProgressRow *, void *), void *arg, uint64 *loss, TimestampTz *epoch);
#ifdef SIFT_TESTING
extern void sift_progress_test_state(bool *idle, SiftProgressHandle *handle, int *ordinal, uint64 *seq);
#endif

#endif
