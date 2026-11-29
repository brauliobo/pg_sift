/*
 * col/v1/seg/seg.h - L2 of the column engine: immutable column segments over the page store.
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

#include "col/v1/enc/enc.h"
#include "col/v1/gorder/gorder.h"
#include "col/v1/preagg/preagg.h"
#include "col/v1/runs.h"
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
extern int sift_col_write_minor(const SiftColSchema *schema, int setting, bool kinds_exact);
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
/* The units come in the order they are written, not in the order of the key: no record of the cut is made (after set_keyed, before the first unit) */
extern void sift_colw_set_arrival(SiftColSegWriter *w);
/* Encodes and writes the batch as the unit of its superblock; superblocks strictly ascending, batch non-empty */
extern void sift_colw_add(SiftColSegWriter *w, const SiftColBatch *b);
/* A segment of a connected index: the found flags of the units added from now on are filled by fill (a host fill, col/v1/conn/conn.h) and its stamps are written with the segment; without it the leaves are what the batches hold and the stamps are empty */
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
	int			nconn;			/* connections of the schema (col/v1/conn/conn.h) and the stamp of each (lineage 0: the segment holds no value of the parent for it) */
	SiftConnStamp conn[SIFT_CONN_MAX_CONNECTIONS];
	int			nscope;			/* scopes of the schema (col/scope/scope.h) and the stamps of each, one for each journal of the scope (lineage 0: none): the snapshot of the relations the segment's entries were expanded under */
	SiftConnStamp scope[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
	int			scope_journals[SIFT_SCOPE_MAX];	/* the stamps the segment holds for each scope: 1, or one for each journal of a scope of two paths */
	int			ncut;			/* the leaves the units of a segment cut by a key (SIFT_SEG_BYKEY) are in the order of, most significant first; 0: none recorded (a segment written before SIFT_SEG_CUTREC, or not cut by a key) */
	int			cut[SIFT_COL_CUT_MAX];
} SiftColSegment;

/* Reads the header, SCHEMA and SBDIR; ERRCODE_INDEX_CORRUPTED on inconsistencies (type/gen checks included). Everything lives in mcxt. */
extern SiftColSegment *sift_cseg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt);

/*
 * Versions of the rows (the rows of a sift_table group that are not final; frozen = xmin 0). A segment has them while its directory entry
 * says SIFT_SEG_VERS (format 1.4), or, for a group of 3.0.1 (format 1.3), while entry.reserved holds the xid of the one command that wrote all
 * of it (cmin in the header): the reader returns that as constant vectors, so the owner has one case.
 */
extern bool sift_cseg_vers(const SiftColSegment *seg);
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

/* What the unit's versions are without decoding them */
extern void sift_cseg_ver_sum(SiftColSegment *seg, uint32 u, SiftColVerSum *sum);
/* The xmin and cmin of every row of unit u in key order (nrows entries each); frozen rows are 0 */
extern void sift_cseg_ver_unit(SiftColSegment *seg, uint32 u, uint32 *xmin, uint32 *cmin);
/* The rows of the page blk inside unit u: the ordinal of the first one and the bit mask (SIFT_OFFMASK_WORDS words) of their offsets; false when the unit has no row on the page */
extern bool sift_cseg_page_rows(SiftColSegment *seg, uint32 u, BlockNumber blk, uint32 *first, uint64 *offmask);
/* The stored segment and unit a unit of a source is read from (a table source: a column group); false for an in-memory unit */
extern bool sift_col_unit_ref(const SiftColUnit *unit, SiftColSegment **seg, uint32 *u);
/* The keys (blk << 16 | off) of the rows of unit u in order, nrows entries */
extern void sift_cseg_unit_keys(SiftColSegment *seg, uint32 u, SiftKey *keys);
extern void sift_cseg_close(SiftColSegment *seg);		/* releases buffers only */
extern void sift_cseg_unit_release(SiftColSegment *seg);	/* the unit record buffer goes back to the backend's spare ones: the unit it read is no longer the scan's */
extern Size sift_cseg_unit_bytes(const SiftColSegment *seg);	/* what its unit record buffer holds, kept until the segment's context ends */

/* The superblocks the immutable segments of the directory cover (an upper bound of their units) */
extern uint64 sift_cseg_dir_units(const SiftDirSnapshot *dir);
extern uint64 sift_cseg_dir_shared(const SiftDirSnapshot *dir, uint64 *listed);

/* A scope segment holds the fact rows replicated once per scope key (col/scope/scope.h): the readers of the rows of the index never see it */
static inline bool
sift_seg_is_scope(const SiftSegEntry *e)
{
	return e->kind == SIFT_SEG_IMMUTABLE && (e->flags & SIFT_SEG_SCOPE) != 0;
}

/* The scope (its ordinal among those the index declares) a scope segment holds the entries of; the entries of one segment are all of one scope */
static inline int
sift_seg_scope_ordinal(const SiftSegEntry *e)
{
	return (int) e->pad;
}

/* sift_dir_read for one family of readers: the entity family (everything but the scope segments: the readers of the rows of the index), or the scope segments alone (no write buffer, no log) */
extern SiftDirSnapshot *sift_col_dir_read(Relation index, bool scope);
/* ... of the partitions that may hold the keys only (sift_dir_read_range) */
extern SiftDirSnapshot *sift_col_dir_read_range(Relation index, bool scope, const SiftKeyRange *keys);
/* the segments of the family only (sift_dir_read_segs): for a caller that does not hand the snapshot to a scan */
extern SiftDirSnapshot *sift_col_dir_read_segs(Relation index, bool scope);
/* ... of a directory read already: keeps the segments of that family */
extern void sift_col_dir_family(SiftDirSnapshot *snap, bool scope);
/* both families from one read of the directory: the entity family into entity, the scope segments into scope */
extern void sift_col_dir_read_families(Relation index, SiftDirSnapshot **entity, SiftDirSnapshot **scope);

/* Index of the first unit whose id >= id, nsb if none (the id of a unit is a superblock of a segment cut by superblock and a sequence number of one cut by key) */
extern uint32 sift_cseg_unit_lower_bound(const SiftColSegment *seg, uint32 id);

/*
 * The unit that holds the rows of superblock sb (of the block blk) of a segment cut by superblock, nsb if it has none. A segment cut by key has no such unit: its units hold
 * a range of keys, whatever the blocks, and the answer is SIFT_CUNIT_UNKNOWN: the caller reads every unit that sift_cseg_sb_in_spans names for the block.
 * Both are at least nsb, so a caller that tests only `u >= nsb` takes a key-cut segment for one that holds no row of the block: ask for UNKNOWN first wherever that is wrong.
 */
#define SIFT_CUNIT_UNKNOWN	PG_UINT32_MAX
extern uint32 sift_cseg_unit_of_sb(const SiftColSegment *seg, uint32 sb);

static inline uint32
sift_cseg_unit_of_block(const SiftColSegment *seg, BlockNumber blk)
{
	return sift_cseg_unit_of_sb(seg, sift_block_sb(blk));
}

/* The record of unit u, 8-byte aligned, valid until the next call on seg */
extern const uint8 *sift_cseg_unit(SiftColSegment *seg, uint32 u, uint32 *len);

/*
 * Lazy form of sift_cseg_unit for scans that need some columns: the buffer has the unit's full length but only its first *avail
 * (SIFT_COL_UNIT_HEAD at most) bytes are read; sift_cseg_unit_fill reads the bytes [off, off + len) of the record (a chunk) into it. Valid
 * until the next call of any of the three on seg.
 */
extern const uint8 *sift_cseg_unit_head(SiftColSegment *seg, uint32 u, uint32 *len, uint32 *avail);
extern void sift_cseg_unit_fill(SiftColSegment *seg, uint32 u, uint32 off, uint32 len);
extern bool sift_cseg_unit_view(SiftColSegment *seg, uint32 u, SiftCUnitView *v);

/* The bytes of the unit records at the start of the segment stream, and the range of it sift_cseg_unit_head reads of unit u, for sift_sr_ahead */
extern uint64 sift_cseg_units_len(const SiftColSegment *seg);
extern void sift_cseg_unit_head_span(const SiftColSegment *seg, uint32 u, uint64 *off, uint64 *len);
extern uint64 sift_cseg_unit_plan(SiftColSegment *seg, uint32 u, const SiftCUnitView *v, const uint8 *want, uint32 next);

/* The segment's dictionary of a STR leaf (loaded on first use, NULL for other leaves) */
extern SiftCDict *sift_cseg_dict(SiftColSegment *seg, int col);
/* The dictionary of leaf col for a maintenance read of the whole segment, unit after unit: the cache's or the ring's when it has it, else parsed into a context of the segment that
 * sift_cseg_dict_release (the last unit, the close) gives back, and kept out of the cache */
extern SiftCDict *sift_cseg_dict_stream(SiftColSegment *seg, int col);
extern void sift_cseg_dict_release(SiftColSegment *seg);
/*
 * The dictionary a test of a STR leaf is made over: the parsed one when it is at hand, else a dictionary of n codes that find and match search in the stream, without parsing it; else the parsed one. Only n, find and
 * match may be used, and it is valid for the life of the segment.
 */
extern SiftCDict *sift_cseg_dict_search(SiftColSegment *seg, int col, SiftColOp op);
/* sift.col_verify: the signatures stored for the dictionary d of leaf col are the ones its strings make (a no-op without signatures) */
extern void sift_cseg_dict_tsig_check(SiftColSegment *seg, int col, const SiftCDict *d);
/* For each of the dictionary of leaf col: the blocks the signatures leave for a substring test of needle, and all its blocks (false: no signatures) */
extern bool sift_cseg_dict_tsig(SiftColSegment *seg, int col, const char *needle, uint32 len, uint32 *passed, uint32 *total);
/* sift.col_verify: the counts of the leaf's dictionary against the rows of each code that the units hold */
extern void sift_cseg_dict_count_check(SiftColSegment *seg, int col, const uint32 *rows);
/* Whether the dictionary of the leaf holds the counts */
extern bool sift_cseg_dict_counted(SiftColSegment *seg, int col);
/* Whether the dictionary of leaf col has the hash of its strings (DICT_HASHED); the verify of the hash against the strings d of the leaf (sift.col_verify) */
extern bool sift_cseg_dict_hashed(SiftColSegment *seg, int col);
extern void sift_cseg_dict_verify_hash(SiftColSegment *seg, int col, SiftCDict *d);
/* The rows whose string of the leaf passes op (EQ, LT, LE, GT, GE, PREFIX) against c, from the counts a dictionary of the option count_columns holds; false: none stored */
extern bool sift_cseg_dict_count(SiftColSegment *seg, int col, SiftColOp op, const SiftColValue *c, uint64 *rows);
/*
 * The strings of a few codes without parsing the dictionary of the leaf: whether that is cheaper for want more strings (the dictionary is not at
 * hand, is stored plain or for a lookup, and has more than DICT_LAZY_RATIO times as many codes as the strings read so far from this open segment),
 * and the string of a code, read in place into buf (SIFT_COL_DICT_MAX_ENTRY bytes) or, when the dictionary is at hand, from it. Valid until the next call.
 */
#define DICT_LAZY_RATIO			16
extern bool sift_cseg_dict_lazy(SiftColSegment *seg, int col, uint32 want);
extern bool sift_cseg_dict_inplace(SiftColSegment *seg, int col);
extern PGDLLIMPORT bool sift_col_table_lookup;	/* sift.table_dict_lookup: the order of a dictionary of a sift_table is stored too */
extern PGDLLIMPORT bool sift_col_table_key_table;	/* sift.table_key_table: the segments of a sift_table keep a key table of each key leaf */
/*
 * Whether the dictionary of a STR leaf is given to a reader of codes as a view that reads the strings of the codes it is asked for (SiftColDict.get): it is stored in blocks, is
 * not at hand, and the blocks decompressed for such views are fewer than 1/DICT_LAZY_LOADS of its blocks (a view then asks for the whole dictionary, which the cache keeps).
 * Fills n, get and gctx of `view`.
 */
#define DICT_LAZY_LOADS			8
extern bool sift_cseg_dict_view_lazy(SiftColSegment *seg, int col, SiftColDict *view);
extern const char *sift_cseg_dict_get(SiftColSegment *seg, int col, uint32 code, uint32 *len, char *buf);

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
/* The bytes the dictionary of a STR leaf takes in the stream (0 for other leaves), as stored: smaller than its parsed size when it is compressed */
extern uint64 sift_cseg_dict_stored(SiftColSegment *seg, int col);

/* The zone of leaf col in unit u (the zone arrays of the leaf are read on first use) */
extern void sift_cseg_zone(SiftColSegment *seg, int col, uint32 u, SiftCZone *z);
/* Units an equality on the integer leaf col reads on average over the units of the n segments (1 when the leaf is sorted across them), from their zones; false when no unit has a usable zone (col/v1/cluster.c) */
extern bool sift_col_zone_point(SiftColSegment **seg, int n, int col, int64 units, double *point);

/* Adds what the zones and the dictionary of the segment say about leaf col to acc (sift_col_leaf_stats_init first). Reads the leaf's zone arrays and four bytes of its dictionary, no chunk */
extern void sift_col_leaf_stats_init(SiftColLeafStats *acc);
/* Does the segment keep the kinds of every leaf: a segment of column format SIFT_COL_FORMAT_KINDS, or one of an older format with no NULL slot and no astext value in a leaf filled from a jsonb path. Reads the zone arrays */
extern bool sift_cseg_kinds_exact(SiftColSegment *seg);
extern void sift_cseg_leaf_stats(SiftColSegment *seg, int col, SiftColLeafStats *acc);
/* The leaf statistics block of the segment, when it has one, is what the zones of its units add up to (corruption error otherwise) */
extern void sift_cseg_verify_lst(SiftColSegment *seg);
/* The mirror of the header page, when the segment has one, is what the stream holds (corruption error otherwise) */
extern void sift_cseg_verify_mirror(SiftColSegment *seg);
#ifdef SIFT_TESTING
extern bool sift_cseg_mirror_range(const SiftColSegment *seg, uint32 i, uint64 *off, uint32 *len, uint32 *block);
#endif
/* The mirror a header page that lists nextents extents keeps for the segment (the stream does not change when its header page is written again), NULL with *len 0: none */
extern const void *sift_cseg_mirror_for(const SiftColSegment *seg, uint32 nextents, uint32 *len);
/* The zones of the segment's units (INT scalar leaves) into the sample, thinned to keep SIFT_COL_ZONE_SAMPLE units over the segments added; the caller allocates the arrays of the leaves that are sampled (lo[col] not NULL) */
extern void sift_cseg_zone_sample(SiftColSegment *seg, SiftColZones *zs);

/*
 * Pre-aggregates of unit u (a segment of this format always has the sidecar). sift_cseg_agg: the zone and, for an INT leaf, the exact sum and
 * sum of squares. sift_cseg_cube: the unit's cube blob for sift_cpagg_decode (NULL: the unit has none), valid until the next call on seg.
 * sift_cseg_ecube: the unit's element blob (column format minor 4; NULL: none, or a segment of minor 3), valid until the next call of it on seg.
 * sift_cseg_dim_cube: the blob that holds the histogram of dim, the cube or the list's part of the element blob, for sift_cpagg_decode_dim.
 * Sizes of the whole sidecar and the units that have a cube or element cubes, for sift.col_index_info.
 */
extern void sift_cseg_agg(SiftColSegment *seg, int col, uint32 u, SiftCAgg *a);
extern const uint8 *sift_cseg_cube(SiftColSegment *seg, uint32 u, uint32 *len);
extern const uint8 *sift_cseg_ecube(SiftColSegment *seg, uint32 u, uint32 *len);
/* the exception cube and element blob of unit u (column format minor 19; NULL: the unit has none): same formats, over the unit's exception rows; the first varint of each is the exception leaf */
extern const uint8 *sift_cseg_xcube(SiftColSegment *seg, uint32 u, uint32 *len);
extern const uint8 *sift_cseg_xecube(SiftColSegment *seg, uint32 u, uint32 *len);
extern const uint8 *sift_cseg_dim_cube(SiftColSegment *seg, uint32 u, int dim, uint32 *len);
/*
 * Superunits (docs/COL-PREAGG.md section 10): the units in groups of fan consecutive ones, group k = units [k * fan, min((k + 1) * fan, nsb)), with the page
 * masks of the units, the merged sums of every INT leaf and the merged cube of the dims all of them hold. fan 0: the segment has none. A scope segment's groups
 * are the key groups (docs/COL-SCOPE.md): the runs of units of one key, a key group and the groups of fan units inside it; its cube is the merge of those of its units, and apart the cube of the dims of its rows that they lack.
 * sift_cseg_super_agg: false when the leaf has no summary in the group (not INT, an overflow value, one unit). sift_cseg_super_cube: NULL when the group has none,
 * else valid until the next call on seg.
 */
extern uint32 sift_cseg_super_fan(SiftColSegment *seg);
extern bool sift_cseg_unit_pagemask(SiftColSegment *seg, uint32 u, uint64 *pm);

/*
 * The superblocks the rows of a segment are in, as ascending disjoint ranges [lo, hi], read once and kept with the segment. A unit cut by superblock gives its own; a unit cut by key or
 * by TID range, the blocks from the first to the last of its summary (the whole heap when the segment has none)
 */
typedef struct SiftCSbSpan
{
	uint32		lo;
	uint32		hi;
} SiftCSbSpan;
extern uint32 sift_cseg_sb_spans(SiftColSegment *seg, const SiftCSbSpan **spans);
/* Is superblock sb inside one of the spans? */
extern bool sift_cseg_sb_in_spans(SiftColSegment *seg, uint32 sb);
/* The page masks of n units from the first (4 words each, at most SIFT_SUPER_MAX_FAN units), of any segment with a superunit block */
extern void sift_cseg_unit_pagemasks(SiftColSegment *seg, uint32 first, uint32 n, uint64 *pm);
/*
 * The groups by index k: their number, the first unit and the units of one, the skip-th largest that starts at unit u (a fan of units: at multiples of the fan only; the key groups
 * of a scope segment: a key group and the groups of fan units inside it start at the same unit), and the group of units [first, first + n). False: none
 */
extern uint32 sift_cseg_super_count(SiftColSegment *seg);
extern void sift_cseg_super_range(SiftColSegment *seg, uint32 k, uint32 *first, uint32 *n);
/* The unit a range of units that starts or ends at u starts or ends at instead, so that no group of a scope segment is cut by it: u, or the end of the group it is inside */
extern uint32 sift_cseg_super_align(SiftColSegment *seg, uint32 u);
extern bool sift_cseg_super_at(SiftColSegment *seg, uint32 u, uint32 skip, uint32 *k);
extern bool sift_cseg_super_of(SiftColSegment *seg, uint32 first, uint32 n, uint32 *k);
/* Are the groups the key groups of a scope segment */
extern bool sift_cseg_super_keyed(SiftColSegment *seg);
extern bool sift_cseg_super_agg(SiftColSegment *seg, int col, uint32 k, SiftCAgg *a);
extern const uint8 *sift_cseg_super_cube(SiftColSegment *seg, uint32 k, uint32 *len);
/* The cube of the dims of the rows of a key group that the cubes of its units lack, NULL when it has none (and for any other group) */
extern const uint8 *sift_cseg_super_extra(SiftColSegment *seg, uint32 k, uint32 *len);
extern const uint8 *sift_cseg_super_rollup(SiftColSegment *seg, uint32 k, uint32 *len);
/* The key groups that hold a rollup of the rows and the units they cover (the groups of a fan of units inside a run hold none) */
/*
 * The word of a key group in the block: the bytes of the merged cube (bits 0-31), and with the rollup of the rows (bit 63, which follows them) the bytes of the dims of the rows (24 bits); without it,
 * the rest of the blob is those dims. Bits 56-62: the leaves the id sets of the group hold, by their order among the leaves sift_cdsets_leaf_ok takes (a read that wants others reads nothing)
 */
#define SUPER_X(merged, extra, rollup, sets)	((uint64) (merged) | (uint64) (extra) << 32 | (uint64) (sets) << 56 | (uint64) (rollup) << 63)
#define SUPER_X_MERGED(x)	((x) & UINT32_MAX)
#define SUPER_X_EXTRA(x)	((x) >> 32 & 0xFFFFFF)
#define SUPER_X_SETS(x)	((x) >> 56 & 0x7F)
#define SUPER_X_ROLLUP(x)	((x) >> 63)
/* The sets blob: u32 nleaves, u32 0, then per leaf a record, its month cells (int64, ascending) and per cell nwords bitmap words from the key wbase * 64 */
typedef struct SiftCSetsLeaf
{
	uint32		leaf;
	uint32		nmonths;
	int64		wbase;
	uint32		nwords;
	uint32		pad;
} SiftCSetsLeaf;
extern const uint8 *sift_cseg_super_days(SiftColSegment *seg, uint32 k, uint32 *len);
extern bool sift_cseg_super_has_sets(SiftColSegment *seg, uint32 k);
extern uint32 sift_cseg_super_dset_mask(SiftColSegment *seg, uint32 k);
extern bool sift_cseg_super_has_dsets(SiftColSegment *seg, uint32 k, uint64 leaves);
/* The key groups that keep id sets and the units they cover */
extern void sift_cseg_super_sets_count(SiftColSegment *seg, uint32 *groups, uint32 *units);
/* The id sets of key group k by calendar month (docs/COL-SCOPE.md), valid until the next call on seg; NULL: the group has none */
extern const uint8 *sift_cseg_super_sets(SiftColSegment *seg, uint32 k, uint32 *len);
extern bool sift_cseg_super_has_rollup(SiftColSegment *seg, uint32 k);
extern void sift_cseg_super_rollups(SiftColSegment *seg, uint32 *groups, uint32 *units);
/* sift.col_verify: the superunit block says what the units say (page masks, sums, cubes); an error otherwise, nothing when the segment has none */
extern void sift_cseg_verify_super(SiftColSegment *seg);
#ifdef SIFT_TESTING
/* tests: one byte of the stream is read as its value xor the mask (sift_test_seg_flip_at UINT64_MAX: none); the span of the superunit block in the stream */
extern uint64 sift_test_seg_flip_at;
extern uint8 sift_test_seg_flip_mask;
extern bool sift_cseg_test_super_span(SiftColSegment *seg, uint64 *off, uint64 *len);
extern bool sift_cseg_test_run_span(SiftColSegment *seg, uint64 *off, uint64 *len, uint8 **used);
extern bool sift_cseg_test_set_span(SiftColSegment *seg, uint64 *off, uint64 *len, uint8 **used);
extern bool sift_cseg_test_ktab_span(SiftColSegment *seg, uint64 *off, uint64 *len, uint8 **used);
extern bool sift_cseg_test_point_span(SiftColSegment *seg, uint64 *off, uint64 *len, uint8 **used);
#endif
/* the rollup blob of a list in unit u (NULL, len 0: none), for sift_cpagg_rollup_decode */
extern const uint8 *sift_cseg_rollup(SiftColSegment *seg, uint32 u, int list, uint32 *len);
extern double sift_cseg_rollup_bytes(SiftColSegment *seg, uint32 sample);
extern uint64 sift_cseg_preagg_bytes(SiftColSegment *seg);
extern uint32 sift_cseg_preagg_units(SiftColSegment *seg);
/* What the sidecar of the segment holds against the spec an index writes now, and whether a rewrite can give it what it lacks (sift_col_refresh); setting: sift.col_format_minor */
/* sample 0: every unit; else that many of them, evenly spread (c->units says how many were counted) */
extern void sift_cseg_pre_census(SiftColSegment *seg, const SiftCPaggSpec *spec, int setting, uint32 sample, SiftCPaggCensus *c);
extern double sift_cseg_gorder_chunks(SiftColSegment *seg, int col, uint32 flags, bool complete_only);	/* the chunks of the order blocks of leaf col (complete ones only, with a compact header: for the compact flag) with a flag of flags in the pad word, read from their directories */
extern bool sift_cseg_pre_stale(SiftColSegment *seg, const SiftCPaggSpec *spec, int setting, const SiftCPaggCensus *c);

/* Clears the bits (one per unit, nsb bits) of the units whose zone cannot satisfy the test, with the zone kernels */
extern void sift_cseg_prune(SiftColSegment *seg, int col, const SiftCTest *t, uint64 *keep, uint32 ulo, uint32 uhi, uint64 *setcut, bool sets);
/*
 * The small-set summary of the leaf alone on the units [ulo, uhi): clears the units it shows cannot hold a match, and sets their bits in
 * setcut (nsb bits, NULL: not told), which sift_cseg_prune does for the tests it takes; the units the tests before it kept are those it can count as its own.
 */
/*
 * The rows of the segment, ascending, that the point directory of leaf col lists under a fingerprint of one of the nkeys keys (the keys of the stored
 * values: the code of a dictionary leaf), palloc'd. The rows may hold other values; the caller checks them. False: the leaf has no directory in the
 * segment, or the keys find more than SIFT_CPOINT_MAX_ROWS rows.
 */
extern bool sift_cseg_point_rows(SiftColSegment *seg, int col, const int64 *keys, int nkeys, uint32 **rows, uint32 *nrows);
/* Does the directory list the row (in the segment) under the key */
/* Does the directory list the row under the key? *dense: the key has no list (any row may hold it) */
extern bool sift_cseg_point_has(SiftColSegment *seg, int col, int64 key, uint32 row, bool *dense);
extern uint32 sift_cseg_point_ndense(SiftColSegment *seg, int col);
/*
 * A point directory of heap addresses (column format minor 16; sift_cseg_point_rows and _has refuse its leaves): whether leaf col has one, the addresses it lists,
 * ascending, under a fingerprint of one of the keys (false when there are too many), and whether it lists each non-NULL row (key[i], tid[i]) of a unit, with the
 * rows counted into listed. Every address is checked to lie in a unit of the segment.
 */
extern bool sift_cseg_point_is_tid(SiftColSegment *seg, int col);
extern bool sift_cseg_point_tids(SiftColSegment *seg, int col, const int64 *keys, int nkeys, const uint64 *keep, SiftKey **tids, uint32 *ntids);
/*
 * The addresses of the same lookup read as far as the caller goes, for a scan that may stop early: a cursor over each list the keys name (at most 8), merged, in
 * pieces. NULL when the keys name more lists, more rows than a point lookup takes, or the leaf has no addresses (sift_cseg_point_tids answers or refuses then).
 * Every address ascends, once; the caller checks that it lies in a unit.
 */
typedef struct SiftPointStream SiftPointStream;
/* The places [from, to) of the byte order of leaf col's dictionary that pass op against c (false: the dictionary is not read in place), and a stream, or the codes, of those places */
extern bool sift_cseg_dict_places(SiftColSegment *seg, int col, SiftColOp op, const SiftColValue *c, uint32 *from, uint32 *to);
extern SiftPointStream *sift_cseg_point_stream_open_places(SiftColSegment *seg, int col, uint32 from, uint32 to);
extern void sift_cseg_dict_codes(SiftColSegment *seg, int col, uint32 from, uint32 to, int64 *keys);
extern SiftPointStream *sift_cseg_point_stream_open(SiftColSegment *seg, int col, const int64 *keys, int nkeys);
extern uint32 sift_cseg_point_stream_next(SiftPointStream *s, SiftKey *out, uint32 max);
extern bool sift_cseg_point_check_tids(SiftColSegment *seg, int col, const int64 *key, const uint64 *nulls, const SiftKey *tid, uint32 n, uint64 *listed);
/* The rows the point directory of leaf col lists (0: it has none), and the check of the blocks of every leaf: slots and lists in range, ascending, as many keys, rows and words as the records say */
extern uint32 sift_cseg_point_count(SiftColSegment *seg, int col);
extern uint32 sift_cseg_point_nkeys(SiftColSegment *seg, int col);
extern void sift_cseg_verify_points(SiftColSegment *seg);
/*
 * The global order of leaf col (col/v1/gorder/gorder.h, column format minor 21): false when the segment has none. entries: its rows, values: those with a value (the first ones in
 * the order of (key, heap address), then the rows without a value by address). _chunk: the entries [c * SIFT_CGORD_ROWS, + the count it returns) as keys and heap
 * addresses (SIFT_CGORD_CAP slots each; the keys of a NULL row are 0). _find: the place of the first value at or after key (past it when after), the number of values when none.
 */
extern uint32 sift_cseg_gorder_collation(SiftColSegment *seg, int col);	/* the collation of the strings of a text block, 0 for any other */
extern const char *sift_cseg_gorder_str(SiftColSegment *seg, int col, uint32 rank, uint32 *len);	/* the string of a key of a text block, valid until the next call for the leaf */
extern uint32 sift_cseg_gorder_strrank(SiftColSegment *seg, int col, const char *s, uint32 len, bool after);	/* the strings of a text block that come before s (after: before or equal), which is the rank of the first one that does not */
/* Does the segment keep an order block of leaf col at all (plain or grouped)? A segment that does not is read as a memory source by a scan of the global order */
extern bool sift_cseg_gorder_has(SiftColSegment *seg, int col);
extern int	sift_cseg_gorder_slot(SiftColSegment *seg, int col, bool grouped);	/* the slot of the block of a leaf, sorted by group or plain, to pass as col to the others; -1: none */
extern bool sift_cseg_gorder(SiftColSegment *seg, int col, uint32 *entries, uint32 *values);
extern bool sift_cseg_gorder_compact(SiftColSegment *seg, int col);
extern bool sift_cseg_gorder_pay(SiftColSegment *seg, int col, SiftCGOrdPay *out);	/* what sift_cgord_pay says of the units' zones of an integer leaf */
extern bool sift_cseg_gorder_ends(SiftColSegment *seg, int col, uint32 *entries, uint32 *values, uint32 *head, uint32 *vtotal);	/* a block of the ends only (minor 40), not a complete one */
extern uint32 sift_cseg_gorder_chunk(SiftColSegment *seg, int col, uint32 c, int64 *key, uint64 *addr);
extern void sift_cseg_gorder_fill(SiftColSegment *seg, int col, uint32 p, uint32 w, struct SiftCGOrdBuf *buf);	/* _head for the chunk that holds entry p, into buf */
extern uint32 sift_cseg_gorder_head(SiftColSegment *seg, int col, uint32 c, uint32 w, int64 *key, uint64 *addr);	/* _chunk for the first w entries of the chunk only */
extern int	sift_cseg_gorder_group(SiftColSegment *seg, int col);	/* the leaf the block is grouped by, -1 when it is not */
extern void sift_cseg_gorder_range(SiftColSegment *seg, int col, int64 group, uint32 *vs, uint32 *ve, uint32 *ns, uint32 *ne);	/* the entries of a group (all of a block that is not grouped) */
extern uint32 sift_cseg_gorder_ngroups(SiftColSegment *seg, int col);	/* the groups of a grouped block */
extern void sift_cseg_gorder_group_at(SiftColSegment *seg, int col, uint32 gi, int64 *group, uint32 *vs, uint32 *ve, uint32 *ns, uint32 *ne);	/* the group at place gi and its entries */
extern bool sift_cseg_gorder_strkeys(SiftColSegment *seg, int col, uint32 collid, const char *lo, uint32 lolen, bool lo_excl, const char *hi, uint32 hilen, bool hi_excl, int64 *klo, int64 *khi);	/* the keys of the entries of a text block between two bounds (a NULL one: none) */
extern uint32 sift_cseg_gorder_count(SiftColSegment *seg, int col, bool str, bool group, int64 lo, int64 hi);
extern int sift_cseg_gorder_group_slot(SiftColSegment *seg, int col);
extern bool sift_cseg_gorder_each(SiftColSegment *seg, int col, bool str, bool group, int64 lo, int64 hi, uint32 limit, void (*fn) (void *arg, SiftKey tid), void *arg);
extern bool sift_cseg_gorder_tids(SiftColSegment *seg, int col, bool str, int64 lo, int64 hi, uint32 limit, SiftKey **tids, uint32 *ntids);
extern uint32 sift_cseg_gorder_count_group(SiftColSegment *seg, int col, int gcol, int64 group, int64 lo, int64 hi);
extern bool sift_cseg_gorder_each_group(SiftColSegment *seg, int col, int gcol, int64 group, int64 lo, int64 hi, uint32 limit, void (*fn) (void *arg, SiftKey tid), void *arg);
extern bool sift_cseg_gorder_grouped_by(SiftColSegment *seg, int col, int gcol);
extern bool sift_cseg_gorder_tids_group(SiftColSegment *seg, int col, int gcol, int64 group, int64 lo, int64 hi, uint32 limit, SiftKey **tids, uint32 *ntids);
extern bool sift_cseg_gorder_tids_groups(SiftColSegment *seg, int gcol, const int64 *set, uint32 nset, uint32 limit, SiftKey **tids, uint32 *ntids);	/* every row of the groups of set, from the second order of any leaf grouped by gcol */
extern bool sift_cseg_gorder_tids_group_range(SiftColSegment *seg, int gcol, int64 lo, int64 hi, uint32 limit, SiftKey **tids, uint32 *ntids);	/* every row of the groups in [lo, hi] */
extern bool sift_cseg_gorder_tids_keys(SiftColSegment *seg, int col, const int64 *keys, uint32 nkeys, uint32 limit, SiftKey **tids, uint32 *ntids);
extern bool sift_cseg_gorder_before(SiftColSegment *seg, int col, uint32 vs, uint32 ve, int64 v, bool desc, uint32 *clo, uint32 *chi, struct SiftCGOrdBuf *memo);	/* of the entries [vs, ve), how many come before v in a scan from the front (desc: the back): clo certainly, chi at most; a compact block answers from its buckets */
/* The reader of the heap rows that the compact blocks of the global order take their exact keys from (col/v1/seg/probe.c) */
extern void sift_cseg_probe_init(void);
extern uint32 sift_cseg_gorder_seek(SiftColSegment *seg, int col, uint32 vs, uint32 ve, int64 key, bool after, struct SiftCGOrdBuf *keep);	/* the first entry of [vs, ve) with key >= key (after: > key); ve when none; the chunk it ends in is left in keep */
extern void sift_cseg_prune_sets(SiftColSegment *seg, int col, const SiftCTest *t, uint64 *keep, uint32 ulo, uint32 uhi, uint64 *setcut);
/* The bytes the point directories and the global order arrays of the segment take in its DICT section */
extern uint64 sift_cseg_point_bytes(SiftColSegment *seg);
extern uint64 sift_cseg_gorder_bytes(SiftColSegment *seg);
/* The bytes the summaries of the segment take */
extern uint64 sift_cseg_set_bytes(SiftColSegment *seg);
/* The bytes the sorted runs of the segment take */
extern uint64 sift_cseg_run_bytes(SiftColSegment *seg);
extern uint64 sift_cseg_hll_bytes(SiftColSegment *seg);
/* The histogram of the key leaf col over the whole segment, from its key table (col/v1/ktab.h), kept with the segment; NULL when the leaf has none */
struct SiftCHistDim;
extern const struct SiftCHistDim *sift_cseg_ktab(SiftColSegment *seg, int col);
/* The stored sketch of leaf col in unit u (len bytes, well formed: sift_hll_check), NULL when the unit has none; valid until the next call */
extern const uint8 *sift_cseg_hll(SiftColSegment *seg, int col, uint32 u, uint32 *len);
/* HLL_LIST | HLL_DENSE: the forms of sketch some unit of the leaf has (0: none) */
extern uint32 sift_cseg_hll_kinds(SiftColSegment *seg, int col);
/* The kinds (RUNS_ORD, RUNS_IDENT) the record of the leaf says some unit has; 0 when the leaf has no run */
extern uint32 sift_cseg_run_kinds(SiftColSegment *seg, int col);
/* the kinds (SETS_EXACT, SETS_BLOOM, SETS_PRES) the record of leaf col in the small-set summaries lists */
extern uint32 sift_cseg_set_kinds(SiftColSegment *seg, int col);
/*
 * The sorted run of leaf col in unit u (col/v1/runs.h): its header in r and where its bytes start in at; false when the unit has none. Then the entries
 * [pos, pos + cnt) of it as the ordinals of rows (sift_cseg_run_read), each checked to be a row of the unit.
 */
extern bool sift_cseg_run(SiftColSegment *seg, int col, uint32 u, SiftCRun *r, uint64 *at);
extern void sift_cseg_run_bytes_read(SiftColSegment *seg, uint64 at, const SiftCRun *r, uint32 pos, uint32 cnt, uint8 *dst);
extern void sift_cseg_run_read(SiftColSegment *seg, uint64 at, const SiftCRun *r, uint32 pos, uint32 cnt, uint32 *out);
/* The head of the run (r->heads > 0): sift_crun_head_counts entries, the low end first, then the high end from the last of the run */
extern void sift_cseg_run_heads(SiftColSegment *seg, uint64 at, const SiftCRun *r, SiftCHeadEnt *out);
/*
 * The page mask and the run head of leaf col in unit u, the two reads of a head bypass (col/v1/scan/unit.c), kept by the backend for the next query (col/dictcache.c:
 * a segment never changes). False when the segment has no page masks; else has: the unit has a head, nlo + nhi entries of ent (sift_cseg_run_heads).
 */
typedef struct SiftCSbHead
{
	bool		has;
	uint32		nlo;
	uint32		nhi;
	uint64		pm[SIFT_PAGEMASK_WORDS];
	SiftCHeadEnt ent[2 * SIFT_CRUN_HEAD_MAX];
} SiftCSbHead;

extern bool sift_cseg_sbhead(SiftColSegment *seg, uint32 u, int col, SiftCSbHead *out);
/* The whole stored run with its head, sift_crun_total(r) bytes (the verifier) */
extern void sift_cseg_run_blob(SiftColSegment *seg, uint64 at, const SiftCRun *r, uint8 *dst);
/* The small-set summary of leaf col in unit u for sift_cset_open (NULL: the unit has none), valid until the next call on seg */
extern const uint8 *sift_cseg_set(SiftColSegment *seg, int col, uint32 u, uint32 *len);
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
extern bool sift_cseg_presence(SiftColSegment *seg, int col, uint32 u, SiftCPresence *p);
/* The same of leaf col in the month of day cell of date leaf cal in key group k: the id sets of the group; false when it has none of the leaf */
extern bool sift_cseg_super_dset(SiftColSegment *seg, uint32 k, int cal, int col, int64 cell, SiftCPresence *p);

/* Liveness: is any row of the SB's unit dead; the live bits of unit u's rows (nrows bits, padded words) */
extern bool sift_cseg_dirty(SiftColSegment *seg, uint32 u);
extern void sift_cseg_dirty_units(SiftColSegment *seg, uint64 *bits);	/* all the units: nsb bits */
extern bool sift_cseg_dirty_any(SiftColSegment *seg, uint32 first, uint32 n);	/* any of the units [first, first + n) */

/*
 * The pre-aggregates of a dirty unit net of its dead rows (col/v1/seg/net.c): sift_cseg_net_has says the unit has them for exactly ndead dead rows (its cube, rollups and sums
 * are then those of its live rows), sift_cseg_net_stale that the unit has more dead rows than the sidecar knows. sift_cseg_net_due says a new sidecar is worth writing, sift_cseg_net_build is the sidecar of the segment as it is
 * now (NULL when no unit has net pre-aggregates: nothing to write), sift_cseg_net_finish ends it for the stream, whose pages start at at; sift_cseg_net_pages is how many the segment's own sidecar takes and where it starts.
 */
extern bool sift_cseg_net_has(SiftColSegment *seg, uint32 u, uint32 ndead);
extern bool sift_cseg_net_stale(SiftColSegment *seg, uint32 u, uint32 ndead);
extern bool sift_cseg_net_due(SiftColSegment *seg);
extern uint32 sift_cseg_net_uncovered(SiftColSegment *seg);
extern const uint8 *sift_cseg_net_blob(SiftColSegment *seg, uint32 u, int kind, uint32 *len);
extern const uint8 *sift_cseg_net_rollup(SiftColSegment *seg, uint32 u, int list, uint32 *len);
extern bool sift_cseg_net_agg(SiftColSegment *seg, int col, uint32 u, SiftCAgg *a);
extern StringInfo sift_cseg_net_build(SiftColSegment *seg);
extern void sift_cseg_net_finish(StringInfo net, uint64 at);
extern uint32 sift_cseg_net_pages(SiftColSegment *seg, uint64 *at);
extern uint64 sift_col_net_write(SiftWriteTarget *wt, SiftColSegment *seg, const SiftSegEntry *entry, StringInfo net, int *nextents);
extern void sift_cseg_net_verify(SiftColSegment *seg);
extern void sift_cseg_live(SiftColSegment *seg, uint32 u, uint64 *bits);
extern bool sift_cseg_unit_dead(SiftColSegment *seg, uint32 u, MemoryContext mcxt, SiftKey **dead, uint32 *ndead, uint32 *room);
extern uint64 sift_cseg_live_rows(SiftColSegment *seg);
/* Do the addresses of every dead row of the segment, listed for the scans of its global order (8 bytes a row), fit work_mem? A segment with more has none listed: its scans read the units and the heap */
extern bool sift_cseg_dead_fits(SiftColSegment *seg);

/* Replaces the contents of dst with the live rows of unit u (dst: a batch of the segment's schema); the rows keep their versions */
extern void sift_cseg_decode_unit(SiftColSegment *seg, uint32 u, SiftColBatch *dst);
/*
 * The same, and a row that is not frozen becomes frozen when freeze(arg, xmin, cmin) says so: the owner knows it committed before every snapshot.
 * Rows are never dropped by it: a row of an aborted writer stays until the owner's VACUUM cleared its liveness (the indexes forgot it first).
 */
typedef bool (*SiftColFreezeFn) (void *arg, uint32 xmin, uint32 cmin);
extern void sift_cseg_decode_unit_freeze(SiftColSegment *seg, uint32 u, SiftColBatch *dst, SiftColFreezeFn freeze, void *arg);
/* The live rows of unit u with only the scalar leaves want names (their keys, nulls and overflow flags, dictionaries of strings): the keys of the rows are complete, no version is read */
extern void sift_cseg_decode_unit_leaves(SiftColSegment *seg, uint32 u, const bool *want, SiftColBatch *dst);
/* ... and of those, only the m rows (ascending, live ones: the caller has read the liveness): the values of a plain leaf are decoded at their positions, not whole */
extern void sift_cseg_decode_unit_rows(SiftColSegment *seg, uint32 u, const bool *want, const uint32 *rows, uint32 m, SiftColBatch *dst);

/*
 * Does a unit flag the overflow of a leaf while no live row holds an overflow value in it (the rows that did are dead)? The flag stays with the
 * dead rows until the segment is rewritten, and a query that reads the leaf keeps the normal plan (docs/COL-PLAN.md): the rewrite is worth it
 */
extern bool sift_cseg_stale_ovf(SiftColSegment *seg);

/*
 * The rows of the units that flag an overflow value that hold one and that dead reports gone from the heap (dead to every snapshot) lose
 * their liveness bit, as in a bulk delete: a VACUUM that skips the vacuuming of the indexes never tells the index which rows died, and the flag
 * would stay with them. Caller holds the maintenance lock. Returns the rows cleared.
 */
typedef bool (*SiftCsegDead) (const ItemPointerData *tid, void *arg);
extern int64 sift_cseg_reap_overflow(SiftColSegment *seg, SiftCsegDead dead, void *arg);

/*
 * VACUUM: calls cb for every live row (its TID from the row directory) and clears the liveness bits of the ones it reports dead
 * (dirty flag first, then the bits, generic WAL, at most 4 pages per record). Caller holds the maintenance lock. Returns rows removed,
 * adds to stats like sift_seg_bulkdelete.
 */
extern int64 sift_cseg_clear_keys(SiftColSegment *seg, const SiftKey *keys, uint32 n);

/*
 * The live rows of seg at the heap addresses keys (ascending, once each; idx, when the caller made one for them, finds them in the key-cut units), a unit at a time (units with none are skipped): fn gets the unit, its rows ascending, the addresses they hold in the same
 * order, and how many. No bit is changed; the caller does not hold the maintenance lock and the segment is the one it opened, so a row may die while it looks (a record of it is then no harm).
 */
typedef void (*SiftCsegFoundFn) (uint32 u, const uint32 *rows, const SiftKey *at, uint32 nrows, void *arg);
extern void sift_cseg_find_live(SiftColSegment *seg, const SiftKey *keys, uint32 n, const SiftAddrIdx *idx, SiftCsegFoundFn fn, void *arg);

/* Clears the liveness bit of each of rows (ascending) of unit u that is set, as the index pass of a VACUUM does; the count cleared. The caller holds the maintenance lock */
extern int64 sift_cseg_clear_rows(SiftColSegment *seg, uint32 u, const uint32 *rows, uint32 n);

/* The addresses (blocks << 16 | offset) of rows of unit u of seg, ascending in rows: into out (nrows of them). Rows are the unit's own numbers */
extern void sift_cseg_row_keys(SiftColSegment *seg, uint32 u, const uint32 *rows, uint32 nrows, SiftKey *out);
extern int64 sift_cseg_bulkdelete(SiftColSegment *seg, IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats);

/*
 * Verification (sift.col_verify): header, schema, SBDIR order and ranks, every unit parses, chunks decode with n = nrows (children: the sum
 * of the counts), zones equal the recomputed ones (C4), row keys ascending and inside the SB, dictionary codes in range, liveness
 * ndead. ERRCODE_INDEX_CORRUPTED. Returns the number of live rows.
 */
extern uint64 sift_cseg_verify(SiftColSegment *seg);
/* The liveness run against what sift_live_clear keeps true of it (col/v1/seg/live.c): the audit reads it, the repair restores it, the verify raises on what the audit finds */
extern void sift_cseg_live_audit(SiftColSegment *seg, SiftLiveAudit *a);
extern void sift_cseg_live_repair(SiftColSegment *seg, SiftLiveAudit *a);
extern void sift_cseg_live_verify(SiftColSegment *seg);

/* drops what the backend's dictionary cache keeps of the segments the directory no longer lists (col/dictcache.c) */
extern void sift_cdict_retire(Relation index, const SiftDirSnapshot *snap);

/*
 * The source over the column segments of a sift_table (docs/COL-TAM.md section 6; col/v1/scan/scan.c): dir is the caller's directory copy, which it keeps for as long as
 * the source lives and shares between the sources of its layouts (no snapshot is registered, the caller keeps its own), only the segments whose layout (layouts[i], the schema each immutable entry of dir was
 * written for) is schema are opened, the visibility is the table's (vis), heap_sbs the superblocks of the table now. No write buffers: the table feeds its delta
 * rows with sift_col_add_batches.
 */
extern SiftColSource *sift_col_open_table(Relation rel, const SiftColSchema *schema, SiftDirSnapshot *dir, const SiftColSchema *const *layouts,
										  const SiftColVisibility *vis, uint32 heap_sbs, MemoryContext mcxt);

#ifdef SIFT_TESTING
/* The counts of sift_test_cube_damage (col/v1/test/core.c) over the cube blobs it was given */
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

/* Not marked as cut by a key in its directory entry (view.c: a segment cut by one is not an overlay by TID range) */
static inline bool
sift_cseg_tid_ordered(const SiftSegEntry *e)
{
	return (e->flags & SIFT_SEG_BYKEY) == 0;
}

/* Whether the units of a segment follow each other in the order a merge reads them: SIFT_CUT_NO, SIFT_CUT_YES, or SIFT_CUT_UNKNOWN for a keyed segment that does not record its cut (written before SIFT_SEG_CUTREC) */
typedef enum SiftCutOrder
{
	SIFT_CUT_NO,
	SIFT_CUT_YES,
	SIFT_CUT_UNKNOWN
} SiftCutOrder;

/* ... by the leaves cut[ncut], or by the TIDs for none. A segment cut by superblock is in the order of the TIDs; one cut by TID range (SIFT_SEG_BYTID) is; one cut by a key is in the order of that key and no other */
static inline SiftCutOrder
sift_cseg_cut_order(const SiftColSegment *seg, const int *cut, int ncut)
{
	const SiftSegEntry *e = &seg->entry;

	if (!sift_cseg_keyed(e) || (e->flags & SIFT_SEG_BYTID))
		return ncut == 0 ? SIFT_CUT_YES : SIFT_CUT_NO;
	if (seg->ncut > 0)
		return seg->ncut == ncut && memcmp(seg->cut, cut, ncut * sizeof(int)) == 0 ? SIFT_CUT_YES : SIFT_CUT_NO;
	return (e->flags & SIFT_SEG_BYKEY) && ncut == 0 ? SIFT_CUT_NO : SIFT_CUT_UNKNOWN;
}

#ifdef SIFT_TESTING
extern int64 sift_test_cut_probes;	/* sift._test_col_cut_probes(): the segments whose units sift_colk_streams has checked in this backend */
extern bool sift_test_col_loose_inputs;	/* sift.test_col_loose_inputs: sift_colk_streams takes no keyed input as a stream */
extern bool sift_test_col_merge_eager;	/* sift.test_col_merge_eager: a merge of streams reads the first unit of every input before its first row, as before the inputs waited for their key range */
extern int sift_test_col_cut_record;	/* sift.test_col_cut_record: 1 writes a segment cut by a key as the 5.0 development builds before SIFT_SEG_CUTREC did (the flag SIFT_SEG_BYKEY or SIFT_SEG_BYTID, no record of the cut), 2 as 4.3 and older (neither) */
extern bool sift_test_col_gorder_strings;	/* sift.test_col_gorder_strings: the global order of a text leaf keeps a copy of its strings (version 3, as before column format minor 42), not the dictionary codes of them */
extern bool sift_test_col_gorder_unpacked;	/* sift.test_col_gorder_unpacked: the chunks of a global order code their addresses with 9 bits of offset (column format minor 37), not the bits of the largest */
extern bool sift_test_col_dict_unpacked;	/* sift.test_col_dict_unpacked: the order of a dictionary searched in place takes 32 bits a code (as before column format minor 39) */
extern bool sift_test_col_point_unrooted;	/* sift.test_col_point_unrooted: the header and records of the point directories precede the tables (column format minor 35), not follow them */
extern bool sift_test_col_point_unpacked;	/* sift.test_col_point_unpacked: the point directories are written as tables of slots, not packed tables */
#endif

/* The superblock of unit u of a segment cut by superblock (a unit of a segment cut by key has none: its id is a sequence number) */
static inline uint32
sift_cseg_unit_sb(const SiftColSegment *seg, uint32 u)
{
	Assert(!sift_cseg_keyed(&seg->entry));
	return seg->sbdir[u].id;
}

#endif							/* SIFT_COL_SEG_H */
