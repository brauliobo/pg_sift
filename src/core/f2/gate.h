/*
 * core/f2/gate.h - the gates of the durable steps of format major 2 in the testing build: with sift.test_phase_gate = G a backend that enters phase P waits for the advisory lock G + P
 * that the test holds (the fault matrix ends it there by terminate, cancel or an immediate stop). A release build has no gate. Phases 2 to 9 belong to the builds and the
 * logs of the tables (bm25/build/build.c, table/f1/load, core/f1/tomb/write.c, core/sortruns.h).
 */
#ifndef SIFT_CORE_F2_GATE_H
#define SIFT_CORE_F2_GATE_H

#ifdef SIFT_TESTING
extern void sift_test_phase_wait(int phase);

#define SIFT_F2_GATE_CD_LOCATE	30	/* a writer found a candidate before checking its generation */
#define SIFT_F2_GATE_CD_FETCH	31	/* a table fetch found a candidate before reading its column deltas */

#define SIFT_F2_GATE_BITMAP_VIEW	32
#define SIFT_F2_GATE_LOCKED_FETCH	33
#define SIFT_F2_GATE_SCAN_VIEW	34
#define SIFT_F2_GATE_ROW_STATE	35
#define SIFT_F2_GATE_CD_WRITERS	36
#define SIFT_F2_GATE_POINT_DELETE	37
#define SIFT_F2_GATE_CD_LOG		38
#define SIFT_F2_GATE_LOCATE_META	39
#define SIFT_F2_GATE_COMBINE	65	/* a combiner leader took its queue lock, before it detaches the batch */
#define SIFT_F2_GATE_SCOPE_LOOKUP	66
#define SIFT_F2_GATE_KLL_VIEW	42	/* a quantile reader took its view of the manifest and has not read the parts */
#define SIFT_F2_GATE_SCOPE_DELTAS	43	/* routing has a manifest version and is about to check the deltas */
#define SIFT_F2_GATE_VALIDATE_MOVED	44	/* a concurrent validation found no row written at a candidate's address, before it looks for one moved there */

#define SIFT_F2_GATE_BUILD_SCAN	2	/* a build scans the table: the number of the phase of format major 1 (col/f1/build.h), so a test holds one gate for either format */
#define SIFT_F2_GATE_BUILD_WRITE	3	/* a build writes a run of parts */
#define SIFT_F2_GATE_MANIFEST	10	/* a commit of the manifest, before it takes a page */
#define SIFT_F2_GATE_COMPACT	11	/* the outputs of a compaction are written and nothing names them */
#define SIFT_F2_GATE_TIER		12	/* a part is in the object store and the manifest does not name it */
#define SIFT_F2_GATE_SCOPE		13	/* the summaries of the scopes are written and the manifest does not name them */
#define SIFT_F2_GATE_COL_DELTA	14	/* the column deltas of a partition are appended and no commit has published them */
#define SIFT_F2_GATE_SLAB_FLUSH	15	/* a flush of a slab has read nothing of the partition and holds no lock of it */
#define SIFT_F2_GATE_COL_DELTA_RUN	16	/* the column deltas of a partition are encoded and its lock is not taken */
#define SIFT_F2_GATE_BULK_INSERT	17	/* a bulk insert (a COPY) staged a pack of its rows: the parts its stage wrote are not committed */
#define SIFT_F2_GATE_L0_SHARD		18	/* a writer pauses before entering the hot-shard combiner */
#define SIFT_F2_GATE_SCOPE_NEXT	23	/* a build wrote the summary of a scope it summarized with its parts and not the next one's (20 to 22 are col/scope/scope.h and col/f2) */

#define SIFT_F2_GATE_TRUNCATE	26	/* a tail pass completed allocator reclamation under the cut lock */
#define SIFT_F2_GATE_TAIL_SHRINK	25	/* a tail pass has yet to touch the allocator or take its cut lock */
#define SIFT_F2_GATE_HOT_FLUSH_PREPARE 27	/* a budgeted hot slab flush reads and encodes its candidate with writers unpaused */
#define SIFT_F2_GATE_SCOPE_EM	24	/* a scope build opened the output file for entity-month spill compaction */
#define SIFT_F2_GATE_HOT_FLUSH	62	/* a hot-dir flush sealed the new directory and released the partition lock while holding the slab-flush lock */
#define SIFT_F2_GATE_HOT_SEAL	67	/* a hot-dir flush counted the slab it seals and has not committed the anchor that drains it */
#define SIFT_F2_GATE_DEL_FINISH	63	/* a forced delete finish loop paused between sift_del_bulk() and next_forced_slab_blocker() */
#define SIFT_F2_GATE_PROJ_SCAN_REST	29	/* a projection sort scan opened its projection streams and has not started its remainder scan */

#define SIFT_F2_GATE_COMPACT_ROWS	61
#define SIFT_F2_GATE_VACUUM_COMPACTED	64
#define SIFT_F2_GATE_VACUUM_BULK_SETTLED	28

#define SIFT_F2_GATE(phase)		sift_test_phase_wait(phase)
#else
#define SIFT_F2_GATE(phase)		((void) 0)
#endif

#endif
