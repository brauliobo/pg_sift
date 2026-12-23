/*
 * col/f2/scope/scope.h - the scope summaries of a relation of format major 2, a sift_col index or a sift_table (col/f2/cube/meta.h): one object for each declared scope, kept as a part of the
 * relation (SIFT_PART_FLAG_SCOPE) that the scope directory of the metapage names. The entity parts are written once; the summary is built from their granules and holds every scope key's
 * aggregates, the newest rows of every key and the granules each key takes, so that a scope key never costs a copy of its rows.
 *
 * rel is the index or the table. The rows of an index are decided by its heap and the pairs by the journal its scope index depends on (track_changes); those of a table by its own versions, its
 * deletion vectors and pending deletes, no heap page being read, and by a journal of the pairs relation that nothing records for it.
 */
#ifndef SIFT_F2_SCOPE_H
#define SIFT_F2_SCOPE_H

#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/scope/scope.h"
#include "col/f2/cube/meta.h"
#include "col/f2/cube/overlay.h"
#include "col/f2/scope/storage.h"

/* The map of the codes of the key of scope ord (a text, varchar or uuid key; NULL for an integer key), the reader's own for a statement: made in the current memory context */
extern SiftKeyMap *sift_f2_scope_keymap(Relation rel, int ord);

struct SiftScopeMembers;

/* The scopes the relation declares, and whether it declares any */
extern int	sift_f2_nscopes(Relation rel);
/* The members of the pairs of scope ord of the index for the scope keys, as the snapshot sees them: values of the member column's type (member_type), with how many of the keys each has. keys
 * (ascending, distinct) are codes of km, the map the reader coded them with (NULL for an integer key): the codes of a key no store holds are the map's own */
extern void sift_f2s_key_members(Relation heap, Relation index, Relation summary, int ord, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type, bool by_key, struct SiftScopeMembers *out);
extern bool sift_f2_scoped(Relation rel);

/*
 * The summaries an index build writes with its parts (build_fused.c): begun by the leader before the parallel mode of the build (the pairs, NULL when a scope is built after the
 * parts), decided from the rows of the first phase before the parts are written (each scope those rows cannot decide is left to be built after them; false: every one is), placed in shared
 * memory for the participants of a parallel build, fed each part a participant wrote, and finished by the leader once the parts are in the manifest: the scopes whose decisions the parts
 * confirm published under flags, a bit each by ordinal; the others are built after the parts (sift_f2_scope_build, sift_f2_scope_prebuild).
 */
typedef struct SiftF2ScopeFuse SiftF2ScopeFuse;
struct SiftBuildSharedCodecs;
struct FileSet;
extern SiftF2ScopeFuse *sift_f2_scope_fuse_begin(Relation heap, Relation index, int nranges, int max_participants);
extern bool sift_f2_scope_fuse_decide(SiftF2ScopeFuse *fz, const struct SiftBuildSharedCodecs *codecs, int nparticipants);
extern Size sift_f2_scope_fuse_size(const SiftF2ScopeFuse *fz);
extern void sift_f2_scope_fuse_share(SiftF2ScopeFuse *fz, void *at, struct FileSet *fs, struct ParallelContext *pcxt);
extern SiftF2ScopeFuse *sift_f2_scope_fuse_attach(Relation heap, Relation index, void *at, struct FileSet *fs, int who);
extern void sift_f2_scope_fuse_part(SiftF2ScopeFuse *fz, int range, uint64 part_id, const SiftPartDesc *d);
extern void sift_f2_scope_fuse_flush(SiftF2ScopeFuse *fz);
extern uint32 sift_f2_scope_fuse_finish(SiftF2ScopeFuse *fz, uint8 flags);
extern void sift_f2_scope_fuse_end(SiftF2ScopeFuse *fz);
/* sift_f2_scope_fuse_end in a PG_CATCH after sift_error_take (core/tempfile.h): the files are closed quietly */
extern void sift_f2_scope_fuse_abort(SiftF2ScopeFuse *fz);

/* Does a scope of the index read one of the leaves: a column delta that patches none of them leaves every summary as it is */
extern bool sift_f2_scope_reads_any(Relation rel, const int16 *leaves, int n);

/*
 * The summaries of the scopes of the relation a summary can be made of (an integer member) but those of done (a bit each by ordinal, as sift_f2_scope_fuse_finish gives them), built
 * over the entity parts of the manifest as it is, replace the ones the directory names, in one commit; heap: the table of the index, rel for a table
 */
extern void sift_f2_scope_build(Relation heap, Relation rel, uint32 done);
/* The first pass of a concurrent build: the summaries are written as SIFT_SCOPEREF_PREBUILT, which no read opens */
extern void sift_f2_scope_prebuild(Relation heap, Relation rel, uint32 done);
/* Does a scope of rel a summary can be made of remain to be built after those of done */
extern bool sift_f2_scope_pending(Relation rel, uint32 done);
/* True when at least one scope of rel can be patched/flipped in CIC Phase 2 (not unconditionally rejected by patchable()) */
extern bool sift_f2_scope_prebuildable(Relation rel);
/* The validation pass: each prebuilt summary flipped in-place or patched with what changed since (sift_spm_diff) and published active; true if any old summary extents were replaced */
extern bool sift_f2_scope_validate(Relation heap, Relation rel);
/* A refresh asked of the maintenance queue when a summary is due (P2) or urgent (P1); false when the queue is not there */
extern bool sift_f2_scope_request_refresh(Relation rel);
#ifdef SIFT_TESTING
extern int sift_test_f2_scope_cas_misses;
extern bool sift_test_scope_no_dsets;
extern bool sift_test_scope_no_checkpoint_diff;
#endif
/* True when any active scope summary on rel names a part generation no longer present in the manifest */

/* Releases summaries built in refs[0..nrefs-1] that were never committed, disarming each entry and ignoring secondary errors */
extern void sift_f2s_release_made_quiet(Relation rel, SiftManifestScopeRef *refs, int nrefs);
/* After a compaction, an insert or an edit of the pairs: the summaries that no longer describe the parts or the pairs are built again; the number of them. A table the summary of whose scope cannot be built now (no journal of its pairs, a column delta, a part of another schema) is left as it is */
extern int	sift_f2_scope_refresh(Relation rel);
extern int	sift_f2_scope_refresh_merged(Relation rel);
#ifdef SIFT_TESTING
extern int	sift_f2_scope_refresh_stale(Relation rel);
#endif

/* A compaction names the summaries again in its own commit: for the edit e (part_id, drop_gens, add_parts and the rest set), the summaries that name a part it drops are refreshed against the parts the commit leaves, and e gets them as update_scopes and the extents of the ones they replace in release; call it before sift_manifest_commit(rel, e), with the partition locked. A summary that needs no refresh, or cannot be built now, is left as it is */

/* The summary of scope ord written again as it is into the extents sift_part_prefer_extents holds, the blocks it was in released: the move of the part that holds the end of the file */
extern void sift_f2_scope_move(Relation rel, int ord);
/* Move the stream blocks of scope ord at or above cut into to[0..nto) and rewrite its header/extlist; returns false and releases new blocks if the scope changed concurrently */
extern bool sift_f2_scope_move_tail(Relation rel, int ord, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto);
extern bool sift_f2_scope_move_chunk(Relation rel, int ord, uint32 slot, uint64 gen, BlockNumber header, BlockNumber cut,
									 const SiftExtent *to, int nto, const SiftExtent *root_to, int nroot_to);

/* The blocks of the summary of scope ord (the extents of its part), and the rows of its part header: false when the scope has none */
extern SiftExtent *sift_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n);

/* The packed summary and the reader of its stored part */
extern void sift_f2_scope_pack(const StringInfoData *obj, StringInfo out);
extern void sift_f2_scope_file_seek(struct BufFile *file, uint64 off);
extern void sift_f2_scope_file_read(void *arg, uint64 off, uint64 len, char *out);
extern bool sift_f2_scope_open_part(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags);
/* sift.check: every row the summary m of index leaves out is a deleted row of a part of base */
extern void sift_f2s_absorbed_verify(Relation index, Relation base, const SiftScopeMeta *m);
#ifdef SIFT_TESTING
extern bool sift_test_absorb_live_row;
#endif
extern void sift_f2_scope_open_ref(Relation rel, const SiftManifestScopeRef *ref, SiftScopeMeta *m, uint32 flags);
extern const SiftManifestScopeRef *sift_f2_scope_ref(const SiftPlanSnapshot *plan, int ord);

/* An opened summary: the object, the entity parts it describes and the entity side the queries over it read (deletion vectors, strides, cubes of whole granules) */
typedef struct SiftF2Scope SiftF2Scope;

struct SiftF2Scope
{
	const bool *patched_leaves;
	Relation    summary;
	Relation	rel;
	MemoryContext cx;
	int			ord;
	SiftScopeMeta meta;
	int64	   *changed;		/* the members whose pairs changed since the summary for the keys the read asked for, ascending, each a member the keys may have gained or lost (f2_scope_delta.c) */
	uint32		nchanged;
	SiftScopeEntity entity;
	SiftScopeGranSource source;	/* the zones and rows of the granules of the entity parts, for a read that looks for the granules of some members */
	Snapshot	snap;
	uint64		max_part_gen;
	Relation	heap;			/* the table of the index, rel itself for a table */
	int			member_leaf;	/* the leaf of the member of the pairs */
	int			dset_filter_meas;	/* -1: none, else measure slot filtering dset[1] */
	int			nrings;			/* the rings of the summary: its time leaf and the order leaves; ring_col[q] is the column of ring q */
	int			ring_col[SIFT_SCOPE_TOPK_RINGS_CAP];
};

/*
 * NULL when the scope has no summary yet; an ERROR when the parts it describes are gone (the refresh has not run). excl_col (a column of the relation, 0 for none) is a leaf of the query whose non-NULL
 * rows it leaves out (`WHERE deleted_at IS NULL`): the entity side counts them with the rows of the deletion vectors, so that the cubes read less them (sift_f2_scope_excl_ok).
 */
extern SiftF2Scope *sift_f2_scope_open(Relation rel, int ord, Snapshot snap, int excl_col);
extern SiftKeyMap *sift_f2_scope_plan_keymap(Relation rel, Oid summary_oid, int ord);
extern SiftF2Scope *sift_f2_scope_open_plan(Relation rel, Oid summary_oid, uint64 summary_gen, int ord, Snapshot snap, int excl_col, const int64 *keys,
											uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span,
											bool distinct, bool complete_maps, bool dim_bins);
extern SiftF2Scope *sift_f2_scope_open_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, int excl_col, const int64 *keys,
											uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span,
											bool distinct, bool complete_maps, bool dim_bins);
extern SiftScopeNeedMask sift_f2_scope_need(const SiftF2Scope *sc);
/* How the opened summary is served */
extern bool sift_f2_scope_prepare_exclusions(SiftF2Scope *sc, SiftScopeSpan span);
extern SiftScopeServeMode sift_f2_scope_mode(const SiftF2Scope *sc);
/* The rows the summary lacks that the snapshot sees (slabs, parts written since) hold some of the key that may rank among the first rows of a ring: its order leaf is not the time, or `missing` rows are still wanted, or one is as new as last */
extern bool sift_f2_scope_added_rank(const SiftF2Scope *sc, int64 key, int ring, int missing, const SiftScopeNewest *last);
/*
 * The cube of key for the query (q->month: one month, or all), the summary's with the rows the snapshot does not see out and the rows it lacks in, under the pairs as they are now. false: the key has no row
 * for the query. *exact false: a minimum or maximum the read needs cannot be kept after the edits: the read must not answer from the summary.
 */
extern bool sift_f2_scope_key_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out, bool *exact);
/* The cube of key for the rows whose time is in [lo, hi), a part of one UTC month, under the pairs as they are now: exact for every aggregate whatever was deleted, moved or added (a minimum or maximum that the rows left out may have held is read from the rows of the window). false: the key has no row in it */
/* The query reads no dim and no distinct set: the day blocks serve its windows, as cubes of measures only (sift_scube_flatten_leaves) */
static inline bool
sift_f2_scope_flat_need(const SiftScopeQueryNeeds *q)
{
	return q->has_need && q->need.dim_mask == 0 && !q->distinct;
}

extern bool sift_f2_scope_window_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, int64 lo, int64 hi, SiftScopeCubeAcc *out);
extern bool sift_f2_scope_range_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q,
									 bool ranged, bool has_lo, bool hi_max, int64 lo, int64 hi,
									 SiftScopeCubeAcc *out, bool *served);
/* The ring (0: the time leaf) of an opened summary whose order leaf is the column col, -1 when it has none */
extern int	sift_f2_scope_ring_of(const SiftF2Scope *sc, int col);
/* Can the column be the order of a ring (a timestamp, a date or an integer), and can its NULLs be told from its values for a query that keeps the NULL rows of scope ord */
extern bool sift_f2_scope_ring_eligible(Relation rel, int col);
extern bool sift_f2_scope_excl_ok(Relation rel, int ord, int col);

/* One value of a leaf of a row: what the leaf holds (INT: i, F4 and F8: f, STR: s and len), isnull, and the tag of a value it could not hold (a NULL cell with a tag is not NULL, the heap has the value) */
typedef struct SiftF2ScopeCell
{
	int64		i;
	double		f;
	const char *s;
	uint32		len;
	bool		isnull;
	uint8		tag;
} SiftF2ScopeCell;

/* A row the summary lacks (of a slab, or of a part it does not name) that the snapshot sees: its time leaf and where its cells are */
typedef struct SiftF2ScopeAdded
{
	int64		time;
	uint32		src;
	uint32		g;
	uint32		row;
} SiftF2ScopeAdded;

/* The rows of the key the summary lacks with the n newest values of the time leaf (all that share the n-th), newest first; how many, UINT32_MAX when they are more than a read keeps */
extern bool sift_f2_scope_added_null_time(SiftF2Scope *sc, int64 key);
extern uint32 sift_f2_scope_added_keys(const SiftF2Scope *sc, int64 **keys);
/* The n rows the summary lacks of a key with the largest value of the order leaf of ring within [lo, hi], largest first; UINT32_MAX: more tie at the cut than a read keeps */
extern uint32 sift_f2_scope_added_top_ring(const SiftF2Scope *sc, int64 key, int ring, uint32 n, int64 lo, int64 hi, SiftF2ScopeAdded **out);

/* The leaves[0 .. nleaves - 1] of the rows of the entity parts that rows (gidx, row_ord of a ring) name, as cells[k * nleaves + j]; a string is made in the current memory context */
extern void sift_f2_scope_cells(SiftF2Scope *sc, const SiftScopeNewest *rows, int nrows, const int *leaves, int nleaves, SiftF2ScopeCell *cells);
/* Does the key own the member a cell of the member leaf holds, under the pairs of the read */
extern bool sift_f2_scope_owns_cell(SiftF2Scope *sc, const SiftF2ScopeCell *member, int64 key);
/* The same for rows of sift_f2_scope_added_top_ring */
extern void sift_f2_scope_added_cells(SiftF2Scope *sc, const SiftF2ScopeAdded *rows, int nrows, const int *leaves, int nleaves, SiftF2ScopeCell *cells);

/* The refreshes this backend has made, by how: the whole summary again, the parts that changed, the keys whose pairs changed, both */
typedef struct SiftF2ScopeRefreshes
{
	int			full;
	int			parts;
	int			dirty;
	int			combined;		/* the parts that changed and the pairs of some keys in one pass */
	int			prebuilt_flipped;	/* a prebuilt summary the validation pass found unchanged: its header stamped, every chunk copied */
	int			prebuilt_patched;	/* a prebuilt summary patched by the validation pass of a concurrent build */
	int			prebuilt_rebuilt;	/* a prebuilt summary the validation pass could not patch, built again */
	int			par_built;		/* summaries built by the participants of a parallel build */
	int			par_workers;	/* the workers of the last of them */
	int			fused;			/* summaries an index build took from the parts it wrote, with no read of them, one a scope */
	int			fused_declined;	/* summaries of an index build built after the parts: the decisions of the write did not hold */
	int			fused_sources;	/* fused intermediate objects fed into sift_scope_merge for the last fused build */
	int64		reread_granules;	/* granules a build of a summary read from parts written before it (none for the summaries written with the parts) */
	int64		merge_peak_bytes;	/* peak memory allocated in the merge context of the last sift_scope_merge */
} SiftF2ScopeRefreshes;

extern SiftF2ScopeRefreshes sift_f2_scope_refreshes;

/*
 * Test-only telemetry of the summaries this backend builds and refreshes (scope/stats_test.c): SIFT_SCOPE_BUILD_STATS is where a serial build or a refresh leaves its counters, which
 * SIFT_SCOPE_NOTE adds to the totals under the name of what ran; NULL and nothing in a release build
 */
#ifdef SIFT_TESTING
extern SiftScopeBuildStats sift_f2_scope_last_build;
extern void sift_f2_scope_note_qual(void);
extern void sift_f2_scope_note(const char *mode, bool built);
extern void sift_f2_scope_note_validated(void);
extern void sift_f2_scope_note_fallback_reason(const char *reason);
extern void sift_f2_scope_note_full_build(const char *reason);
extern void sift_f2_scope_note_decoded(uint64 part_id, uint64 nrows);
extern void sift_f2_scope_note_metadata_swap(void);
extern void sift_f2_scope_note_folded_rows(uint64 nrows);
extern void sift_f2_scope_note_rebuilt_partitions(uint64 nparts);
extern uint64 sift_f2_scope_decoded_partition_count(void);
extern void sift_f2_scope_note_dirty(uint64 nkeys, uint64 nmembers);
extern void sift_f2_scope_note_lineage_replay(uint64 nevents);
extern void sift_f2_scope_note_par_workers(int nworkers);
extern void sift_f2_scope_note_map_sort_put(void);
extern void sift_f2_scope_note_granule_visits(uint64 n);
#define SIFT_SCOPE_BUILD_STATS		(&sift_f2_scope_last_build)
#define SIFT_SCOPE_NOTE(mode, built) sift_f2_scope_note(mode, built)
#define SIFT_SCOPE_NOTE_VALIDATED() sift_f2_scope_note_validated()
#define SIFT_SCOPE_NOTE_FALLBACK_REASON(reason) sift_f2_scope_note_fallback_reason(reason)
#define SIFT_SCOPE_NOTE_FULL_BUILD(reason) sift_f2_scope_note_full_build(reason)
#define SIFT_SCOPE_NOTE_DECODED(part_id, nrows) sift_f2_scope_note_decoded((part_id), (nrows))
#define SIFT_SCOPE_NOTE_METADATA_SWAP() sift_f2_scope_note_metadata_swap()
#define SIFT_SCOPE_NOTE_FOLDED_ROWS(nrows) sift_f2_scope_note_folded_rows(nrows)
#define SIFT_SCOPE_NOTE_REBUILT_PARTITIONS(nparts) sift_f2_scope_note_rebuilt_partitions(nparts)
#define SIFT_SCOPE_NOTE_DIRTY(nkeys, nmembers) sift_f2_scope_note_dirty((nkeys), (nmembers))
#define SIFT_SCOPE_NOTE_LINEAGE_REPLAY(nevents) sift_f2_scope_note_lineage_replay(nevents)
#define SIFT_SCOPE_NOTE_PAR_WORKERS(nworkers) sift_f2_scope_note_par_workers(nworkers)
#define SIFT_SCOPE_NOTE_MAP_SORT_PUT() sift_f2_scope_note_map_sort_put()
#define SIFT_SCOPE_NOTE_GRANULE_VISITS(n) sift_f2_scope_note_granule_visits(n)
#else
#define SIFT_SCOPE_BUILD_STATS		NULL
#define SIFT_SCOPE_NOTE(mode, built) ((void) 0)
#define SIFT_SCOPE_NOTE_VALIDATED() ((void) 0)
#define SIFT_SCOPE_NOTE_FALLBACK_REASON(reason) ((void) 0)
#define SIFT_SCOPE_NOTE_FULL_BUILD(reason) ((void) 0)
#define SIFT_SCOPE_NOTE_DECODED(part_id, nrows) ((void) 0)
#define SIFT_SCOPE_NOTE_METADATA_SWAP() ((void) 0)
#define SIFT_SCOPE_NOTE_FOLDED_ROWS(nrows) ((void) 0)
#define SIFT_SCOPE_NOTE_REBUILT_PARTITIONS(nparts) ((void) 0)
#define SIFT_SCOPE_NOTE_DIRTY(nkeys, nmembers) ((void) 0)
#define SIFT_SCOPE_NOTE_LINEAGE_REPLAY(nevents) ((void) 0)
#define SIFT_SCOPE_NOTE_PAR_WORKERS(nworkers) ((void) 0)
#define SIFT_SCOPE_NOTE_MAP_SORT_PUT() ((void) 0)
#define SIFT_SCOPE_NOTE_GRANULE_VISITS(n) ((void) 0)
#endif
extern void sift_f2_scope_close(SiftF2Scope *sc);
/* The rings of a summary the cache lent are readable: a statement that reads cubes only never unpacks them; false when the section is damaged */
extern bool sift_f2_scope_rings(SiftF2Scope *sc);

/* The summary describes the entity parts of the manifest and the pairs as they are, and the schema of the leaves: false after a compaction, a part written since, an edit of the pairs or of the table */
extern bool sift_f2_scope_current(Relation rel, int ord);
/* The same for an inspection, which never waits: false, with *current unset, while another session holds a lock that conflicts with a read of the tables the scope reads */
extern bool sift_f2_scope_current_nowait(Relation rel, int ord, bool *current);

#include "core/store/ops.h"

/* The columns of the relation (1-based attributes) a summary is made of: the member, the time (0: none) and the measures of its cubes in the order the cubes keep them; false when the scope is not summarized */
typedef struct SiftF2ScopeLayout
{
	uint64		summary_gen;
	Bitmapset  *ring_cols;
	int         topk;
	int			member_col;
	int			time_col;
	bool		has_entity_month;
	bool		has_em_day_masks;
	bool		has_dsets;
	int			nmeas;
	int			meas_col[SIFT_SCOPE_MEAS_CAP];
	int			meas_path[SIFT_SCOPE_MEAS_CAP];
	char		meas_key[SIFT_SCOPE_MEAS_CAP][64];
	SiftMeasMask float_meas;
	SiftMeasMask bin_meas;
	SiftMeasMask complete_map_meas;
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	uint8		meas_scale[SIFT_SCOPE_MEAS_CAP];	/* a numeric measure: the digits after the point of its scaled integer */
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint8		nlist_cubes;
	SiftScopeLayoutListCube list_cubes[SIFT_SCOPE_LAYOUT_LIST_CUBES];
} SiftF2ScopeLayout;

extern bool sift_f2_scope_layout_storage(const SiftScopeStorage *storage, int ord, SiftF2ScopeLayout *out);
extern bool sift_f2_scope_layout(Relation rel, int ord, SiftF2ScopeLayout *out);
extern bool sift_f2_scope_list_cube_clean(const SiftF2Scope *sc);

#endif							/* SIFT_F2_SCOPE_H */
