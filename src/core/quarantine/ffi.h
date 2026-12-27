#ifndef SIFT_CORE_QUARANTINE_FFI_H
#define SIFT_CORE_QUARANTINE_FFI_H

#include "core/host.h"
#include "nodes/pathnodes.h"
#include "storage/relfilelocator.h"
#include "port/atomics.h"
#include "storage/lwlock.h"
#include "utils/timestamp.h"
#include "core/sift.h"

/* Persisted SQLSTATE and reason from block 0 (false when absent or unreadable) */
extern bool sift_quar_meta_info(Relation index, int *sqlerrcode, char *reason, Size reason_len);

typedef enum SiftOnCorruption
{
	SIFT_ON_CORRUPTION_ERROR,
	SIFT_ON_CORRUPTION_QUARANTINE
} SiftOnCorruption;

extern PGDLLIMPORT int sift_on_corruption;

/* The planner hook that leaves a quarantined index out of the index list of its relation (core/quarantine/plan.c); first of the planner hooks of sift to be installed */
extern void sift_quarantine_plan_init(void);

/* The index is out of service: recorded in this backend or in the registry, or flagged in its metapage */
extern bool sift_index_quarantined(Relation index);
/* Recorded in this backend or in the registry: no page is read. The callbacks PostgreSQL makes while it plans (amcanreturn) ask this, as the planner has not left the index out yet */
extern bool sift_index_known_out(Relation index);
/* A plan that left the index out of its index list: asks for the worker that flags the metapage when it is not flagged yet */
extern void sift_quarantine_planned(Relation index);
/*
 * The amcostestimate of an index that is out of service: it is given the price no path beats and the worker that flags the metapage is asked for; false when the index is in service. PostgreSQL asks
 * the callbacks of an access method while it plans, before a session that did not preload sift has installed the planner hook that leaves the index out of the list of its relation.
 */
extern bool sift_quarantine_cost(Relation index, double index_pages, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages);
/* The first cause that this server recorded for the index being out of service (what sift.quarantine says), a copy in the current memory context; NULL when none is recorded: a flag in the metapage that no backend met */
extern char *sift_quarantine_reason(Relation index);
/* The same for a caller that read the metapage already (meta_flags) */
extern bool sift_index_out(Relation index, uint32 meta_flags);

/* What a statement that skipped a quarantined index counts for sift.quarantine */
typedef enum SiftQuarSkip
{
	SIFT_SKIP_WRITE,
	SIFT_SKIP_VACUUM,
	SIFT_SKIP_SCAN
} SiftQuarSkip;

/*
 * Runs fn(arg), the work of a write or a VACUUM on the index, unless the index is out of service: that one is skipped (false is returned, counted for sift.quarantine and said with a
 * WARNING). There is no subtransaction around fn, as a write and a VACUUM would pay it every time: damage fn finds is recorded where it is raised and fails the statement once, and the
 * statements that follow skip the index.
 */
typedef void (*SiftGuarded) (void *arg);
/* A caller that catches errors asks of each: is it the damage recorded since it last asked (it is, once). Such an error ends the work on the index, and is not a failure to retry */
extern bool sift_damage_caught(const ErrorData *e);
/* The work on the index ended because it is out of service: counted for sift.quarantine, and said once a minute with a WARNING */
extern void sift_quarantine_stopped(Relation index, SiftQuarSkip kind);
/* The entry of a write or a VACUUM into an index of any format: true, after the work was counted and said as stopped, when the index is out of service (a plain index or a table never is) */
extern bool sift_quarantine_skips(Relation index, SiftQuarSkip kind);
extern bool sift_quarantine_run(Relation index, SiftQuarSkip kind, SiftGuarded fn, void *arg);

/*
 * Where a scan opens, after it read the directory (meta_flags: the flags of its metapage): a plan made before the index left service is refused with SQLSTATE 40001, the one a
 * client retries, and the plans of this backend that name the index and its table are dropped, so the retry is planned without it.
 */
extern void sift_quarantine_net(Relation index, uint32 meta_flags);

/* The worker that flags the metapage of an index the registry holds out of service (main_arg: the oid of the index) */
extern void sift_quarantine_main(Datum main_arg);

extern void sift_qset_add(const RelFileLocator *loc);

#define QUAR_ENTRIES	1024
#define QUAR_HASH_SLOTS (2 * QUAR_ENTRIES)
#define QUAR_LOCAL		8
#define QUAR_SPILL		64
#define QUAR_REASON_LEN	SIFT_MAINT_ERRMSG_LEN

/* One index file. Counters are what the backend that skipped it has not handed over yet (an entry of the registry holds the totals) */
typedef struct QuarKey
{
	Oid			db;
	Oid			spc;
	RelFileNumber rel;
} QuarKey;

typedef struct QuarEntry
{
	bool		used;
	bool		confirmed;
	bool		persisted;
	bool		unflaggable;	/* the metapage cannot be written (it is damaged): the registry alone holds the index out of service, and no worker is asked for it again */
	QuarKey		file;
	Oid			indexoid;
	TimestampTz detected_at;
	TimestampTz asked_at;
	int			sqlerrcode;
	char		reason[QUAR_REASON_LEN];
	uint32		detections;
	uint64		skipped_writes;
	uint64		skipped_vacuums;
	uint64		refused_scans;
} QuarEntry;

typedef struct QuarShm
{
	LWLock		lock;
	uint16		index[QUAR_HASH_SLOTS];
	uint16		nused;
	pg_atomic_uint32 active_count;	/* the entries in force: the test that costs nothing while no index is quarantined */
	pg_atomic_uint32 overflowed;	/* refused evictions when every slot holds !persisted or unflaggable */
	pg_atomic_uint64 gen;		/* bumped, under the mutex, whenever the set of files in force changes: a backend's copy of the set is good while it equals this */
	pg_atomic_uint32 nspill;
	QuarKey		spill[QUAR_SPILL];
	QuarEntry	entry[QUAR_ENTRIES];
} QuarShm;

extern QuarEntry sift_quar_local[QUAR_LOCAL];

extern QuarShm *sift_quar_table(void);

#endif	/* SIFT_CORE_QUARANTINE_FFI_H */
