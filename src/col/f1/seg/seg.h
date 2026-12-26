/*
 * col/f1/seg/seg.h - L2 of the column engine: immutable column segments over the page store.
 * Writer (build, promotion, merge), reader (units, dictionaries, zones, liveness), VACUUM, verification.
 *
 * A segment is the SEGHEADER page, the stream (UNITS, DICTS, ZONES, SBDIR,
 * SCHEMA) and the LIVE pages. The stream is written through sift_sw_*; sift_store_immutable_extents / sift_store_referenced_blocks / the
 * orphan sweep see it as a BM25 segment.
 */
#ifndef SIFT_COL_SEG_H
#define SIFT_COL_SEG_H

#include "core/host.h"
#include "core/f1/live/live.h"

#include "col/f1/enc/enc.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/runs.h"
#include "core/f1/store/store.h"

struct SiftCGOrdBuf;

/* SBDIR entry. id: the superblock of a segment cut by superblock, the sequence number of a unit of a segment cut by key: sift_cseg_unit_sb and sift_cseg_unit_of_block are the readers of the first meaning */
typedef struct SiftColSBRef
{
	uint32		id;
	uint32		nrows;
	uint64		off;			/* of the unit record in the UNITS section, 8-byte aligned */
	uint64		rank_base;		/* liveness rank of the unit's first row */
	uint32		len;
	uint32		pad;
} SiftColSBRef;

typedef struct SiftColSegWriter SiftColSegWriter;

/*
 * The column format minor a segment of schema is written as under the setting sift.col_format_minor (or the minor a sift_table needs: its
 * groups with versions are at least SIFT_COL_FORMAT_VERS): a wide schema is at least SIFT_COL_FORMAT_WIDE; the setting SIFT_COL_FORMAT_KINDS
 * gives SIFT_COL_FORMAT_KINDS to a schema with shredded leaves when kinds_exact (every segment the rows come from keeps its kinds, sift_cseg_kinds_exact;
 * rows of a heap or a write buffer do), SIFT_COL_FORMAT_TAGS to the others. A merge that cannot say so passes false.
 */
/* The writer holds its state in a context of its own, a child of parent, and measures it against budget bytes (sift_colw_full). schema must outlive the writer. */
/* pol[ncols]: the compression policy of each leaf (NULL: plain FOR/PACK chunks), valid until sift_colw_finish; format: the column format minor written (sift_col_write_minor of the setting) */
extern SiftColSegWriter *sift_colw_begin(SiftWriteTarget *wt, uint64 gen, const SiftColSchema *schema, const SiftCcPolicy *pol,
										 int format, MemoryContext parent, Size budget);
/*
 * Rows that are not final (a sift_table group written while its transactions run, docs/COL-TAM.md section 7): a batch whose rows carry a
 * version (sift_cbatch_add_ver) is written with a version section and the entry flag SIFT_SEG_VERS; entry->reserved is the
 * smallest xmin (the largest is in the version section: sum_dl of a directory entry is the owner's, as the metapage totals it). The owner
 * clears the flag in the directory when the rows are final.
 */
/*
 * The pre-aggregates the writer computes for every unit (docs/COL-PREAGG.md): the default spec unless the owner sets one (the reloption
 * `preagg`). Set before the first sift_colw_add.
 */
extern void sift_colw_set_preagg(SiftColSegWriter *w, const SiftCPaggSpec *spec);
/* The rows of the whole index the segment belongs to (a build: the heap's estimate; a merge or promotion: the directory's): the writer signs the dictionaries when those of the index overflow the cache of parsed dictionaries. 0: unknown */
extern void sift_colw_set_index_rows(SiftColSegWriter *w, uint64 rows);
/* The rows the segment will hold, from the table's estimate or the partition the merge cuts: the arrays of the entries of the point directories and orders are allocated at that size, not grown by doubling */
/* The units added from now on are key-cut (SiftColBatch.keyed) by the leaves cut[ncut], most significant first (none: by TID range); after set_preagg, before the first unit. The segment records them (SIFT_SEG_CUTREC) */
extern void sift_colw_set_keyed(SiftColSegWriter *w, uint32 aim_rows, const int *cut, int ncut);
/* fn sees the first unit the writer is given, as the batch it encodes (a merge takes the lower bound of its segment from it): before the first unit */
typedef void (*SiftColFirstUnitFn) (void *arg, const SiftColBatch *b);
extern void sift_colw_on_first_unit(SiftColSegWriter *w, SiftColFirstUnitFn fn, void *arg);
/* Encodes and writes the batch as the unit of its superblock; superblocks strictly ascending, batch non-empty */
extern void sift_colw_add(SiftColSegWriter *w, const SiftColBatch *b);
/* A segment of a connected index: the found flags of the units added from now on are filled by fill (a host fill, col/f1/conn/conn.h) and its stamps are written with the segment; without it the leaves are what the batches hold and the stamps are empty */
typedef struct SiftColFill
{
	void		(*batch) (struct SiftColFill *f, SiftColBatch *view);			/* fills the found flags of the rows of the view */
	SiftConnStamp (*stamp) (const struct SiftColFill *f, int i);			/* the stamp connection i was filled under (lineage 0: none) */
	int			(*scope_journals) (const struct SiftColFill *f, int scope);	/* the stamps of a scope (1, or 3 for one of two paths); NULL: a fill of connections only, no scopes */
	SiftConnStamp (*scope_stamp) (const struct SiftColFill *f, int scope, int journal);	/* the stamp of journal j of the scope */
	void		(*end) (struct SiftColFill *f);									/* the owner is done with it (sift_conn_fill_end) */
} SiftColFill;
extern void sift_colw_set_fill(SiftColSegWriter *w, SiftColFill *fill);
extern uint64 sift_colw_rows(const SiftColSegWriter *w);
/* Bytes of units written to the stream so far (the rest of the segment, dictionaries, zones and the like, comes at sift_colw_finish): where a merge cuts its output into partitions */
extern uint64 sift_colw_bytes(const SiftColSegWriter *w);
/* The memory the writer holds until the segment ends, as its allocator counts it (zones, unit directory, dictionaries, the entries of the point directories and orders that are not on temp files) */
extern Size sift_colw_held(SiftColSegWriter *w);
/* The segment is done: its writer holds the soft limit of its budget or SIFT_CPOINT_BUILD_ROWS rows; the caller cuts it */
extern bool sift_colw_full(SiftColSegWriter *w);
extern int sift_colw_entry_leaves(const SiftCPaggSpec *spec, int ncols, int *ords);
/* The budget the segments still to come need: the rows left over the segments left, at the rows per budget the last segment reached; never less than budget */
/* Writes DICTS, ZONES, SBDIR, SCHEMA, the all-live LIVE pages and the header; fills the directory entry (kind IMMUTABLE, format, header_blk, sb_lo/hi, ndocs = rows, bytes) */
extern void sift_colw_finish(SiftColSegWriter *w, SiftSegEntry *entry);

#define SIFT_COL_CUT_MAX 4	/* the leaves of a key_cut (or a scope's cut) at most */

struct SiftColSegment;

/*
 * The rows of a unit that the deletion records of the tombstone log (core/f1/tomb/dv.h) end for the snapshot of a scan: bits is the unit's rows with those set, ndead how many. A scan attaches
 * a source of them to the segments it opens, and every read of the liveness of a unit (sift_cseg_dirty, sift_cseg_live and what is built on them) then sees them cleared; no other reader has one.
 */
typedef struct SiftColDvUnit
{
	uint32		ndead;
	const uint64 *bits;
} SiftColDvUnit;

typedef struct SiftColDv
{
	const SiftColDvUnit *(*unit) (struct SiftColDv *dv, const struct SiftColSegment *seg, uint32 u);	/* NULL: no record of the snapshot ends a row of the unit */
} SiftColDv;

typedef struct SiftColSegment
{
	SiftColDv  *dv;				/* the records of the scan that opened the segment, NULL for the others */
	Relation	index;
	SiftSegEntry entry;
	SiftSegHeaderData *hdr;		/* copy of the header page */
	SiftStreamReader sr;
	MemoryContext mcxt;
	const SiftColSchema *schema;
	uint32		nsb;			/* units */
	const SiftColSBRef *sbdir;
	void	   *priv;			/* zone arrays, dictionaries, liveness: loaded on demand */
	int			nconn;			/* connections of the schema (col/f1/conn/conn.h) and the stamp of each (lineage 0: the segment holds no value of the parent for it) */
	SiftConnStamp conn[SIFT_CONN_MAX_CONNECTIONS];
	int			nscope;			/* scopes of the schema (col/scope/scope.h) and the stamps of each, one for each journal of the scope (lineage 0: none): the snapshot of the relations the segment's entries were expanded under */
	SiftConnStamp scope[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
	int			scope_journals[SIFT_SCOPE_MAX];	/* the stamps the segment holds for each scope: 1, or one for each journal of a scope of two paths */
	int			ncut;			/* the leaves the units of a segment cut by a key (SIFT_SEG_BYKEY) are in the order of, most significant first; 0: none recorded (a segment written before SIFT_SEG_CUTREC, or not cut by a key) */
	int			cut[SIFT_COL_CUT_MAX];
} SiftColSegment;

/* Reads the header, SCHEMA and SBDIR; ERRCODE_INDEX_CORRUPTED on inconsistencies (type/gen checks included). Everything lives in mcxt. */
extern SiftColSegment *sift_cseg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt);

/* The range of the xmins (in the order of xids) of a segment that has versions */
extern void sift_cseg_ver_range(SiftColSegment *seg, uint32 *xmin_lo, uint32 *xmin_hi);

typedef struct SiftColVerSum
{
	bool		any;			/* some row of the unit is not frozen */
	bool		frozen_rows;	/* some row is frozen */
	uint32		xmin_lo;		/* over the unfrozen rows (the order of xids) */
	uint32		xmin_hi;
	uint32		cmin_hi;
} SiftColVerSum;

/* The stored segment and unit a unit of a source is read from (a table source: a column group); false for an in-memory unit */
extern bool sift_col_unit_ref(const SiftColUnit *unit, SiftColSegment **seg, uint32 *u);
/* The keys (blk << 16 | off) of the rows of unit u in order, nrows entries */
extern void sift_cseg_close(SiftColSegment *seg);		/* releases buffers only */
extern void sift_cseg_unit_release(SiftColSegment *seg);	/* the unit record buffer goes back to the backend's spare ones: the unit it read is no longer the scan's */

/* The superblocks the immutable segments of the directory cover (an upper bound of their units) */
extern uint64 sift_cseg_dir_units(const SiftDirSnapshot *dir);

/* sift_dir_read for one family of readers: the entity family (everything but the scope segments: the readers of the rows of the index), or the scope segments alone (no write buffer, no log) */
extern SiftDirSnapshot *sift_col_dir_read(Relation index, bool scope);
/* ... of the partitions that may hold the keys only (sift_dir_read_range) */
extern SiftDirSnapshot *sift_col_dir_read_range(Relation index, bool scope, const SiftKeyRange *keys);
/* the segments of the family only (sift_dir_read_segs): for a caller that does not hand the snapshot to a scan */
extern SiftDirSnapshot *sift_col_dir_read_segs(Relation index, bool scope);
/* both families from one read of the directory: the entity family into entity, the scope segments into scope */
extern void sift_col_dir_read_families(Relation index, SiftDirSnapshot **entity, SiftDirSnapshot **scope);

/*
 * The unit that holds the rows of superblock sb (of the block blk) of a segment cut by superblock, nsb if it has none. A segment cut by key has no such unit: its units hold
 * a range of keys, whatever the blocks, and the answer is SIFT_CUNIT_UNKNOWN: the caller scans every unit of the segment whose key range overlaps the block.
 * Both are at least nsb, so a caller that tests only `u >= nsb` takes a key-cut segment for one that holds no row of the block: ask for UNKNOWN first wherever that is wrong.
 */
#define SIFT_CUNIT_UNKNOWN	PG_UINT32_MAX
extern uint32 sift_cseg_unit_of_sb(const SiftColSegment *seg, uint32 sb);

/*
 * Lazy form of sift_cseg_unit for scans that need some columns: the buffer has the unit's full length but only its first *avail
 * (SIFT_COL_UNIT_HEAD at most) bytes are read; sift_cseg_unit_fill reads the bytes [off, off + len) of the record (a chunk) into it. Valid
 * until the next call of any of the three on seg.
 */
extern bool sift_cseg_unit_view(SiftColSegment *seg, uint32 u, SiftCUnitView *v);

/* The bytes of the unit records at the start of the segment stream, and the range of it sift_cseg_unit_head reads of unit u, for sift_sr_ahead */
extern uint64 sift_cseg_units_len(const SiftColSegment *seg);
extern uint64 sift_cseg_unit_plan(SiftColSegment *seg, uint32 u, const SiftCUnitView *v, const uint8 *want, uint32 next);

/*
 * The strings of a few codes without parsing the dictionary of the leaf: whether that is cheaper for want more strings (the dictionary is not at
 * hand, is stored plain or for a lookup, and has more than DICT_LAZY_RATIO times as many codes as the strings read so far from this open segment),
 * and the string of a code, read in place into buf (SIFT_COL_DICT_MAX_ENTRY bytes) or, when the dictionary is at hand, from it. Valid until the next call.
 */
#define DICT_LAZY_RATIO			16
/*
 * Whether the dictionary of a STR leaf is given to a reader of codes as a view that reads the strings of the codes it is asked for (SiftColDict.get): it is stored in blocks, is
 * not at hand, and the blocks decompressed for such views are fewer than 1/DICT_LAZY_LOADS of its blocks (a view then asks for the whole dictionary, which the cache keeps).
 * Fills n, get and gctx of `view`.
 */
#define DICT_LAZY_LOADS			8

/* The backend's cache (col/dictcache.c) of the element structure of a list leaf of a unit: the lengths of the lists of its rows, 16 bit (a unit with a longer list is not kept), and the elements they add up to; the running ends are summed again from them */
typedef struct SiftCLens
{
	uint32		nelems;
	const uint16 *counts;
} SiftCLens;
/* the entry, pinned until the memory context arena is reset (the next unit), or NULL */
extern const SiftCLens *sift_cseg_lens_find(SiftColSegment *seg, uint32 unit, int col, MemoryContext arena);
/* a copy of the lengths a scan just decoded for n rows (counts[n]), when the cache has room */
extern void sift_cseg_lens_keep(SiftColSegment *seg, uint32 unit, int col, uint32 n, const uint32 *counts, uint32 nelems);

/* The zone of leaf col in unit u (the zone arrays of the leaf are read on first use) */
extern void sift_cseg_zone(SiftColSegment *seg, int col, uint32 u, SiftCZone *z);
/* Units an equality on the integer leaf col reads on average over the units of the n segments (1 when the leaf is sorted across them), from their zones; false when no unit has a usable zone (col/f1/cluster.c) */
extern bool sift_col_zone_point(SiftColSegment **seg, int n, int col, int64 units, double *point);

/* Adds what the zones and the dictionary of the segment say about leaf col to acc (sift_col_leaf_stats_init first). Reads the leaf's zone arrays and four bytes of its dictionary, no chunk */
extern void sift_col_leaf_stats_init(SiftColLeafStats *acc);
/* Does the segment keep the kinds of every leaf: a segment of column format SIFT_COL_FORMAT_KINDS, or one of an older format with no NULL slot and no astext value in a leaf filled from a jsonb path. Reads the zone arrays */
#ifdef SIFT_TESTING
extern bool sift_cseg_mirror_range(const SiftColSegment *seg, uint32 i, uint64 *off, uint32 *len, uint32 *block);
#endif
/* The mirror a header page that lists nextents extents keeps for the segment (the stream does not change when its header page is written again), NULL with *len 0: none */
extern const void *sift_cseg_mirror_for(const SiftColSegment *seg, uint32 nextents, uint32 *len);

/*
 * The superblocks the rows of a segment are in, as ascending disjoint ranges [lo, hi], read once and kept with the segment. A unit cut by superblock gives its own; a unit cut by key or
 * by TID range, the blocks from the first to the last of its summary (the whole heap when the segment has none)
 */
typedef struct SiftCSbSpan
{
	uint32		lo;
	uint32		hi;
} SiftCSbSpan;
/* sift.col_verify: the superunit block says what the units say (page masks, sums, cubes); an error otherwise, nothing when the segment has none */
extern void sift_cseg_verify_super(SiftColSegment *seg);
#ifdef SIFT_TESTING
/* tests: one byte of the stream is read as its value xor the mask (sift_test_seg_flip_at UINT64_MAX: none); the span of the superunit block in the stream */
extern uint64 sift_test_seg_flip_at;
extern uint8 sift_test_seg_flip_mask;
#endif
/* the rollup blob of a list in unit u (NULL, len 0: none), for sift_cpagg_rollup_decode */
extern uint64 sift_cseg_preagg_bytes(SiftColSegment *seg);

/*
 * The addresses of the same lookup read as far as the caller goes, for a scan that may stop early: a cursor over each list the keys name (at most 8), merged, in
 * pieces. NULL when the keys name more lists, more rows than a point lookup takes, or the leaf has no addresses (sift_cseg_point_tids answers or refuses then).
 * Every address ascends, once; the caller checks that it lies in a unit.
 */
typedef struct SiftPointStream SiftPointStream;
/* The reader of the heap rows that the compact blocks of the global order take their exact keys from (col/f1/seg/probe.c) */
extern void sift_cseg_probe_init(void);
/* The histogram of the key leaf col over the whole segment, from its key table (col/f1/ktab.h), kept with the segment; NULL when the leaf has none */
struct SiftCHistDim;
/*
 * The key presence of leaf col in unit u: a bitmap (the key of bit 0 divided by 64, the words and their number, valid until the next call on seg) or a list
 * (nkeys > 0: the ascending keys, in memory of the caller's context). False when the unit has neither.
 */
typedef struct SiftCPresence
{
	int64		wbase;
	uint64		nwords;
	const uint8 *words;
	uint32		nkeys;
	int64	   *keys;
} SiftCPresence;

/* Liveness: is any row of the SB's unit dead; the live bits of unit u's rows (nrows bits, padded words) */
extern bool sift_cseg_dirty(SiftColSegment *seg, uint32 u);

/*
 * The pre-aggregates of a dirty unit net of its dead rows (col/f1/seg/net.c): sift_cseg_net_has says the unit has them for exactly ndead dead rows (its cube, rollups and sums
 * are then those of its live rows), sift_cseg_net_stale that the unit has more dead rows than the sidecar knows. sift_cseg_net_due says a new sidecar is worth writing, sift_cseg_net_build is the sidecar of the segment as it is
 * now (NULL when no unit has net pre-aggregates: nothing to write), sift_cseg_net_finish ends it for the stream, whose pages start at at; sift_cseg_net_pages is how many the segment's own sidecar takes and where it starts.
 */
extern uint32 sift_cseg_live_dead(SiftColSegment *seg, uint32 u, uint64 *live);
extern bool sift_cseg_net_has(SiftColSegment *seg, uint32 u, uint32 ndead);
extern bool sift_cseg_net_due(SiftColSegment *seg);
extern StringInfo sift_cseg_net_build(SiftColSegment *seg);
extern uint64 sift_col_net_write(SiftWriteTarget *wt, SiftColSegment *seg, const SiftSegEntry *entry, StringInfo net, int *nextents);
extern uint64 sift_cseg_live_rows(SiftColSegment *seg);

/*
 * The same, and a row that is not frozen becomes frozen when freeze(arg, xmin, cmin) says so: the owner knows it committed before every snapshot.
 * Rows are never dropped by it: a row of an aborted writer stays until the owner's VACUUM cleared its liveness (the indexes forgot it first).
 */
typedef bool (*SiftColFreezeFn) (void *arg, uint32 xmin, uint32 cmin);
/* The live rows of unit u with only the scalar leaves want names (their keys, nulls and overflow flags, dictionaries of strings): the keys of the rows are complete, no version is read */
extern void sift_cseg_decode_unit_leaves(SiftColSegment *seg, uint32 u, const bool *want, SiftColBatch *dst);

/*
 * The rows of the units that flag an overflow value that hold one and that dead reports gone from the heap (dead to every snapshot) lose
 * their liveness bit, as in a bulk delete: a VACUUM that skips the vacuuming of the indexes never tells the index which rows died, and the flag
 * would stay with them. Caller holds the maintenance lock. Returns the rows cleared.
 */
typedef bool (*SiftCsegDead) (const ItemPointerData *tid, void *arg);

/*
 * The live rows of seg at the heap addresses keys (ascending, once each; idx, when the caller made one for them, finds them in the key-cut units), a unit at a time (units with none are skipped): fn gets the unit, its rows ascending, the addresses they hold in the same
 * order, and how many. No bit is changed; the caller does not hold the maintenance lock and the segment is the one it opened, so a row may die while it looks (a record of it is then no harm).
 */
typedef void (*SiftCsegFoundFn) (uint32 u, const uint32 *rows, const SiftKey *at, uint32 nrows, void *arg);

/*
 * Verification (sift.col_verify): header, schema, SBDIR order and ranks, every unit parses, chunks decode with n = nrows (children: the sum
 * of the counts), zones equal the recomputed ones (C4), row keys ascending and inside the SB, dictionary codes in range, liveness
 * ndead. ERRCODE_INDEX_CORRUPTED. Returns the number of live rows.
 */
extern uint64 sift_cseg_verify(SiftColSegment *seg);

/* drops what the backend's dictionary cache keeps of the segments the directory no longer lists (col/dictcache.c) */
extern void sift_cdict_retire(Relation index, const SiftDirSnapshot *snap);

/*
 * The source over the column segments of a sift_table (docs/COL-TAM.md section 6; col/f1/scan/scan.c): dir is the caller's directory copy, which it keeps for as long as
 * the source lives and shares between the sources of its layouts (no snapshot is registered, the caller keeps its own), only the segments whose layout (layouts[i], the schema each immutable entry of dir was
 * written for) is schema are opened, the visibility is the table's (vis), heap_sbs the superblocks of the table now. No write buffers: the table feeds its delta
 * rows with sift_col_add_batches.
 */
extern SiftColSource *sift_col_open_table(Relation rel, const SiftColSchema *schema, SiftDirSnapshot *dir, const SiftColSchema *const *layouts,
										  const SiftColVisibility *vis, uint32 heap_sbs, MemoryContext mcxt);

#ifdef SIFT_TESTING
/* The counts of sift_test_cube_damage (col/f1/test/core.c) over the cube blobs it was given */
typedef struct SiftTestDamage
{
	int64		blobs,
				intact,
				minmax,
				calendar,
				cut,
				cut_accepted,
				damaged,
				accepted,
				unsound,
				census_cut_odd,
				census_odd;
} SiftTestDamage;

extern void sift_test_cube_damage(const SiftColSchema *sc, const SiftCPaggSpec *spec, const uint8 *blob, uint32 len, const uint8 *eblob, uint32 elen,
								  MemoryContext cx, SiftTestDamage *r);
#endif

/* Are the segment's units cut by a declared key? Not told by the minor: a later minor (a segment may have several of the optional records) is no more keyed than an earlier one; the first keyed segments had no flag and are minor 17 */
static inline bool
sift_cseg_keyed(const SiftSegEntry *e)
{
	return (e->flags & SIFT_SEG_KEYED) != 0 || e->format == SIFT_COL_FORMAT_KEYED;
}

/* ... by the leaves cut[ncut], or by the TIDs for none. A segment cut by superblock is in the order of the TIDs; one cut by TID range (SIFT_SEG_BYTID) is; one cut by a key is in the order of that key and no other */

#ifdef SIFT_TESTING
extern int64 sift_test_cut_probes;	/* sift._test_col_cut_probes(): the segments whose units sift_colk_streams has checked in this backend */
extern bool sift_test_col_loose_inputs;	/* sift.test_col_loose_inputs: sift_colk_streams takes no keyed input as a stream */
extern bool sift_test_col_merge_eager;	/* sift.test_col_merge_eager: a merge of streams reads the first unit of every input before its first row, as before the inputs waited for their key range */
#endif

/* The superblock of unit u of a segment cut by superblock (a unit of a segment cut by key has none: its id is a sequence number) */
static inline uint32
sift_cseg_unit_sb(const SiftColSegment *seg, uint32 u)
{
	Assert(!sift_cseg_keyed(&seg->entry));
	return seg->sbdir[u].id;
}

#endif							/* SIFT_COL_SEG_H */
