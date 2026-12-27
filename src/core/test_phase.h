#ifndef SIFT_CORE_TEST_PHASE_H
#define SIFT_CORE_TEST_PHASE_H

#include "core/host.h"

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_phase_gate;
extern void sift_test_phase_wait(int phase);
extern void sift_test_phase_wait_id(int phase);

/*
 * The one registry of the phase gates: with sift.test_phase_gate = G, phase P waits on the advisory lock G + P in testing builds.
 * Every ID is unique (scripts/check/gate-phases.sh); two sites that share one gate on purpose name one entry through an alias. The tests hold a gate by the
 * name of its entry: phase NAME in a TAP test (test/t/lib/common.bash), sift._test_phase('NAME') in SQL (pg_sift_test).
 */
#define SIFT_PHASES(X) \
	X(SIFT_TEST_PHASE_COL_BUILD_SCAN, 2)	/* a build of sift_col scans the table (a worker of a parallel build waits, the leader does not) */ \
	X(SIFT_TEST_PHASE_COL_BUILD_WRITE, 3)	/* a build of sift_col writes its parts or segments */ \
	X(SIFT_TEST_PHASE_COL_TAIL, 4)	/* a build of either format, before the locks of its end are taken */ \
	X(SIFT_TEST_PHASE_COL_FILL, 5)	/* the stamp of the scopes of a concurrent build */ \
	X(SIFT_TEST_PHASE_COL_JOURNAL, 6)	/* the validation of the journal a build made, before it reads */ \
	X(SIFT_TEST_PHASE_TOMB, 7)	/* the rewrite of a tombstone log of Format 1 took its new generation */ \
	X(SIFT_TEST_PHASE_SRUN_WRITE, 8)	/* a writer of a sorted run writes it */ \
	X(SIFT_TEST_PHASE_SRUN_MERGE, 9)	/* a writer of sorted runs merges them */ \
	X(SIFT_F2_GATE_MANIFEST, 10)	/* a commit of the manifest, before it takes a page */ \
	X(SIFT_F2_GATE_COMPACT, 11)	/* the outputs of a compaction are written and nothing names them */ \
	X(SIFT_F2_GATE_TIER, 12)	/* a part is in the object store and the manifest does not name it */ \
	X(SIFT_F2_GATE_SCOPE, 13)	/* the summaries of the scopes are written and the manifest does not name them */ \
	X(SIFT_F2_GATE_COL_DELTA, 14)	/* the column deltas of a partition are appended and no commit has published them */ \
	X(SIFT_F2_GATE_SLAB_FLUSH, 15)	/* a flush of a slab has read nothing of the partition and holds no lock of it */ \
	X(SIFT_F2_GATE_COL_DELTA_RUN, 16)	/* the column deltas of a partition are encoded and its lock is not taken */ \
	X(SIFT_F2_GATE_BULK_INSERT, 17)	/* a bulk insert (a COPY) staged a pack of its rows: the parts its stage wrote are not committed */ \
	X(SIFT_F2_GATE_L0_SHARD, 18)	/* a writer pauses before entering the hot-shard combiner */ \
	X(SIFT_TEST_PHASE_COL_SORT_SPILL, 19)	/* an ordered scan of sift_col spills its sort */ \
	X(SIFT_TEST_PHASE_COL_JOURNAL_LOCK, 20)	/* a journal a build makes: its relation is locked, the index not made */ \
	X(SIFT_F2_GATE_SLAB_REREAD, 21)	/* a process reads again a slab of a view that it did not keep the rows of */ \
	X(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK, 22)	/* a key store a scope needs: its table is locked to the end of the transaction */ \
	X(SIFT_F2_GATE_SCOPE_NEXT, 23)	/* a build wrote the summary of a scope it summarized with its parts and not the next one's */ \
	X(SIFT_F2_GATE_SCOPE_EM, 24)	/* a scope build opened the output file for entity-month spill compaction */ \
	X(SIFT_F2_GATE_TAIL_SHRINK, 25)	/* a tail pass has yet to touch the allocator or take its cut lock */ \
	X(SIFT_F2_GATE_TRUNCATE, 26)	/* a tail pass completed allocator reclamation under the cut lock */ \
	X(SIFT_F2_GATE_HOT_FLUSH_PREPARE, 27)	/* a budgeted hot slab flush reads and encodes its candidate with writers unpaused */ \
	X(SIFT_F2_GATE_VACUUM_BULK_SETTLED, 28) \
	X(SIFT_F2_GATE_PROJ_SCAN_REST, 29)	/* a projection sort scan opened its projection streams and has not started its remainder scan */ \
	X(SIFT_F2_GATE_CD_LOCATE, 30)	/* a writer found a candidate before checking its generation */ \
	X(SIFT_F2_GATE_CD_FETCH, 31)	/* a table fetch found a candidate before reading its column deltas */ \
	X(SIFT_F2_GATE_BITMAP_VIEW, 32) \
	X(SIFT_F2_GATE_LOCKED_FETCH, 33) \
	X(SIFT_F2_GATE_SCAN_VIEW, 34) \
	X(SIFT_F2_GATE_ROW_STATE, 35) \
	X(SIFT_F2_GATE_CD_WRITERS, 36) \
	X(SIFT_F2_GATE_POINT_DELETE, 37) \
	X(SIFT_F2_GATE_CD_LOG, 38) \
	X(SIFT_F2_GATE_LOCATE_META, 39) \
	X(SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT, 40) \
	X(SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT, 41) \
	X(SIFT_F2_GATE_KLL_VIEW, 42)	/* a quantile reader took its view of the manifest and has not read the parts */ \
	X(SIFT_F2_GATE_SCOPE_DELTAS, 43)	/* routing has a manifest version and is about to check the deltas */ \
	X(SIFT_F2_GATE_VALIDATE_MOVED, 44)	/* a concurrent validation found no row written at a candidate's address, before it looks for one moved there */ \
	X(SIFT_TEST_PHASE_COL_DELETE, 45)	/* a delete of Format 1 found the units of its rows, before it appends their deletion records */ \
	X(SIFT_F2_GATE_COMPACT_PAR_SHARE, 46)	/* a participant of a parallel compaction has written a share and takes the next */ \
	X(SIFT_TEST_PHASE_TOMB_SWAPPED, 47)	/* the rewrite of a tombstone log of Format 1 switched the new generation in */ \
	X(SIFT_TEST_PHASE_BM25_MERGE_SPILL, 48)	/* a merge of bm25 segments spills */ \
	X(SIFT_F2_GATE_UNIQ_ABORT, 49)	/* a rolled back subtransaction left the running xids and has not let go of its unique entries */ \
	X(SIFT_TEST_PHASE_BM25_SCAN, 50)	/* a bm25 build enters its progress phase "scanning table" */ \
	X(SIFT_TEST_PHASE_BM25_SPILL, 51)	/* a bm25 build enters its progress phase "spilling runs" */ \
	X(SIFT_TEST_PHASE_BM25_MERGE, 52)	/* a bm25 build enters its progress phase "merging runs" */ \
	X(SIFT_TEST_PHASE_BM25_WRITE, 53)	/* a bm25 build enters its progress phase "writing segments" */ \
	X(SIFT_TEST_PHASE_BM25_WRITE_PROGRESS, 54)	/* a bm25 build reported the progress of its writing */ \
	X(SIFT_TEST_PHASE_BM25_ATTR_SOURCE, 55)	/* a bm25 build reads the source of an attribute */ \
	X(SIFT_TEST_PHASE_BM25_FST_PROGRESS, 56)	/* a bm25 build writes the term dictionary of a range */ \
	X(SIFT_TEST_PHASE_BM25_MERGE_PROGRESS, 57)	/* a bm25 build reported the progress of a merge of runs */ \
	X(SIFT_TEST_PHASE_BM25_MERGE_DONE, 58)	/* a bm25 build finished a merge of runs */ \
	X(SIFT_TEST_PHASE_BM25_SCAN_DONE, 59)	/* a bm25 build finished its scan */ \
	X(SIFT_F2_GATE_CIC_PROBE, 60)	/* a concurrent validation has its candidates and has not probed the heap for them */ \
	X(SIFT_F2_GATE_COMPACT_ROWS, 61) \
	X(SIFT_F2_GATE_HOT_FLUSH, 62)	/* a hot-dir flush sealed the new directory and released the partition lock while holding the slab-flush lock */ \
	X(SIFT_F2_GATE_DEL_FINISH, 63)	/* a forced delete finish loop paused between sift_del_bulk() and next_forced_slab_blocker() */ \
	X(SIFT_F2_GATE_VACUUM_COMPACTED, 64) \
	X(SIFT_F2_GATE_COMBINE, 65)	/* a combiner leader took its queue lock, before it detaches the batch */ \
	X(SIFT_F2_GATE_SCOPE_HANDOFF, 81) \
	X(SIFT_F2_GATE_SCOPE_HANDOFF_END, 110) \
	X(SIFT_F2_GATE_SCOPE_LOOKUP, 66) \
	X(SIFT_F2_GATE_HOT_SEAL, 67)	/* a hot-dir flush counted the slab it seals and has not committed the anchor that drains it */ \
	X(SIFT_TEST_PHASE_FACET_SPILL, 93) \
	X(SIFT_TEST_PHASE_TBL_LOAD, 68)	/* a participant of a load of Format 1 writes a group */ \
	X(SIFT_TEST_PHASE_TBL_PUBLISH, 69)	/* the backend of a load is about to publish the segments taken */ \
	X(SIFT_F2_GATE_REHOME_WINDOW, 108) \
	X(SIFT_F2_GATE_REHOME_FINISH, 109) \
	X(SIFT_TEST_PHASE_TBL_STOP, 70)	/* the backend of a load is about to publish the last segments */ \
	X(SIFT_F2_GATE_VALIDATE_PLAN, 82) \
	X(SIFT_F2_GATE_VALIDATE_DONE, 83) \
	X(SIFT_F2_GATE_LOCATE_PUBLISHED, 71) \
	X(SIFT_F2_GATE_LOCATE_MISS, 72) \
	X(SIFT_F2_GATE_LOCATE_VISIBLE, 73) \
	X(SIFT_F2_GATE_LOCATE_AGAIN, 74) \
	X(SIFT_TEST_PHASE_AGG_INPUT, 111) \
	X(SIFT_TEST_PHASE_AGG_HANDOFF, 112) \
	X(SIFT_TEST_PHASE_MEM_SLOTS, 113) \
	X(SIFT_TEST_PHASE_DERIVED_WORKER, 114) \
	X(SIFT_TEST_PHASE_DERIVED_PART, 115) \
	X(SIFT_TEST_PHASE_DERIVED_RANGE_DONE, 117)	/* a worker of a parallel derived refresh built a dirty range */ \
	X(SIFT_TEST_PHASE_DERIVED_COLLECT, 141)	/* the helpers of a parallel derived refresh are done and the leader has not collected their records */ \
	X(SIFT_TEST_PHASE_DERIVED_ROOT, 142)	/* a derived ledger is published in the metapage and the records it replaced are not retired */ \
	X(SIFT_TEST_PHASE_DERIVED_RETIRED, 143)	/* a derived ledger is published and the records it replaced are retired */ \
	X(SIFT_F2_GATE_DEL_PREP, 116)	/* a lock-free bulk delete finished DV prep and has not taken the partition lock to validate and publish */ \
	X(SIFT_F2_GATE_MANIFEST_BUILT, 144)	/* a manifest change took its generations and has not taken the publish lock */ \
	X(SIFT_F2_GATE_MANIFEST_CHECK_OWNERS, 145)	/* manifest check read its snapshot and is about to verify packed owners */

/* a test holds one gate for a build of either format */
#define SIFT_PHASE_ALIASES(X) \
	X(SIFT_F2_GATE_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_SCAN) \
	X(SIFT_F2_GATE_BUILD_WRITE, SIFT_TEST_PHASE_COL_BUILD_WRITE)

#define SIFT_PHASE_ENUM(name, id) name = id,
typedef enum SiftTestPhase
{
	SIFT_PHASES(SIFT_PHASE_ENUM)
	SIFT_PHASE_ALIASES(SIFT_PHASE_ENUM)
} SiftTestPhase;
#undef SIFT_PHASE_ENUM
#else
#define sift_test_phase_wait_id(phase) ((void) 0)
#endif

#ifdef SIFT_TESTING
extern void sift_test_bm25_spool_wait(void);

#define SIFT_SPILL_GATE(phase) sift_test_phase_wait(phase)
#define SIFT_BM25_SPOOL_GATE() sift_test_bm25_spool_wait()
#else
#define SIFT_SPILL_GATE(phase) ((void) 0)
#define SIFT_BM25_SPOOL_GATE() ((void) 0)
#endif

#endif
