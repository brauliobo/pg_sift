#ifndef SIFT_COL_F1_FFI_H
#define SIFT_COL_F1_FFI_H
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
extern void (*const sift_vtbl_table_host[])(void);
#include "access/genam.h"
#include "access/transam.h"
#include "executor/tuptable.h"
#include "nodes/pg_list.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "col/pg.h"
#include "col/f1/portable.h"
#include "core/f1/tomb/tomb.h"
typedef struct SiftConnGen SiftConnGen;
extern uint64 sift_conn_enable(Relation parent_heap, Relation parent_index, bool read_after, AttrNumber tag_att);
extern void sift_conn_connect(Relation child_index, Relation parent_heap, Relation parent_index);
extern SiftConnWhy sift_conn_take(Relation parent_heap, Relation parent_index, Snapshot resolve, SiftConnStamp *stamp, SiftConnGen *gen);
extern uint64 sift_conn_inserted_rows(Relation parent_heap, Relation parent_index, const SiftConnStamp *stamp);
extern uint32 sift_conn_horizon(Relation parent_index);
#define sift_conn_changed ((SiftConnWhy (*)(Relation parent_heap, Relation parent_index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out)) sift_vtbl_f1_host_pg[21])
typedef struct SiftConnTags
{
	AttrNumber	att;			/* the column the tags are of */
	bool		all;			/* too many keys: every record is wanted */
	bool		saw_untagged;	/* a record of no tag of this column was wanted: it may be of any key */
	uint32		n;				/* the keys in the map */
	void		(*fill) (struct SiftConnTags *tags, void *arg);	/* sets the keys at the first record that has a tag, for a read that has none to look at (NULL: the map is whole) */
	void	   *arg;
	uint64		page_tags[SIFT_PJ_TAG_WORDS];
	uint8		map[(SIFT_TOMB_TAG_MAX + 8) / 8];	/* the tags of the keys: bit tag */
} SiftConnTags;
extern SiftConnTags *sift_conn_tags(AttrNumber att, const int64 *keys, uint32 nkeys, SiftKeyMap *km);
#define sift_conn_tags_lazy ((SiftConnTags *(*)(AttrNumber att, void (*fill) (SiftConnTags *tags, void *arg), void *arg)) sift_vtbl_f1_host_pg[24])
extern SiftConnWhy sift_conn_changed_by(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool adds, SiftConnTags *tags, SiftConnKeys *out);
extern void sift_conn_ended_row(Relation index, Relation heap, HeapTuple old, bool hot);
extern void sift_conn_added_row(Relation index, Relation heap, const Datum *values, const bool *isnull);
extern bool sift_conn_journal_on(Relation index);
extern bool sift_conn_record(Relation index, Oid keytype, Datum key, uint16 flags, SiftTomb *rec);
extern SiftConnWhy sift_conn_vouches(Relation parent_heap, Relation parent_index, const SiftConnStamp *stamp, Snapshot snap);
extern int	sift_conn_leaves(Relation child_index, SiftColDef *defs, int n, int max, int *found, int *nconn);
extern PGDLLIMPORT int sift_col_connect_refresh_pct;
struct SiftColFill;
extern struct SiftColFill *sift_conn_fill_begin(Relation child_index, MemoryContext mcxt, uint64 rows);
extern void sift_conn_fill_end(struct SiftColFill *fill);
extern double sift_conn_rows_of(Relation rel);
typedef struct SiftConnKeySet SiftConnKeySet;
#define sift_conn_keyset_has_one ((bool (*)(const SiftConnKeySet *set, int64 k)) sift_vtbl_f1_host_pg[23])
extern bool sift_conn_slot_word(TupleTableSlot *slot, AttrNumber att, int64 *w);
typedef void (*SiftConnKeyFn) (void *arg, int64 k, int64 k2);
extern void sift_conn_scan_pairs(Relation rel, Oid pred_index, AttrNumber key, SiftKeyMap *km1, AttrNumber key2, SiftKeyMap *km2, Snapshot snap, SiftConnKeyFn f, void *arg);
#include "core/sift.h"
#include "catalog/pg_type_d.h"
#include "col/col.h"
#include "core/f1/page.h"
#include "col/ffi.h"
#include "nodes/bitmapset.h"
#include "core/host.h"
#include "core/runtime.h"
#include "datatype/timestamp.h"
#include "nodes/execnodes.h"
#include "port/atomics.h"
#include "storage/s_lock.h"
#include "postgres.h"
#include "storage/itemptr.h"
#include "utils/relcache.h"
#include "agg/planning.h"
#include "storage/condition_variable.h"
#include "core/f1/lane.h"
struct SiftCGOrdBuf;
struct SiftCGOrdWant;
struct SiftCGOrdCuts;
#define SIFT_COLSRC_MAX_LEAVES		128
typedef struct SiftSrcLeaf SiftSrcLeaf;
typedef struct SiftSrcLayout
{
	Oid			heapoid;		/* the table the rows belong to */
	bool		is_table;		/* a sift_table table (rows already visible) rather than an index over a heap */
	int			natts;			/* attributes of the index (table: columns of the table) */
	List	   *attexprs;		/* natts expressions over the heap row (Var nodes with varno 1, or the index expressions
								 * with varno 1); a jsonb attribute's leaves are described by path. Copies, palloc'd */
	List	   *attalias;		/* NIL or natts entries: a second expression that denotes the same attribute (NULL: none). A sift_table keeps the
								 * generation expression of a stored generated column, so that the column is read where the query writes the expression */
	int			nleaves;
	SiftSrcLeaf *leaf;
} SiftSrcLayout;
typedef struct SiftSrcStats
{
	double		nrows;			/* rows in the source (dead included) */
	double		nunits;			/* units */
	double		bytes;			/* stored (compressed) bytes of the leaves together, 0 when unknown */
	double		keyed_frac;		/* share of the rows in units a declared key cuts: they span the whole heap (0 for a table) */
	double		allvisible_frac;	/* share of the heap pages that are all-visible (1 for a table) */
	double		row_frac;		/* share of the pages of a table that are write buffer rows, which no zone prunes (0 for an index) */
	double		exact_frac;		/* share of the units whose pre-aggregates may answer: those on all-visible pages of a heap, the plain superblocks of a table */
	bool		scope;			/* the statistics of the scope units of a scope index (SiftSrcProvider.scope_stats): the fields a read of them prices by its units, not the entity units' */
	double		ndistinct[SIFT_COLSRC_MAX_LEAVES];	/* distinct values of a scalar leaf: its dictionary's, or the span of an integer range no wider than its rows (0: unknown) */
	double		null_frac[SIFT_COLSRC_MAX_LEAVES];	/* the share of the values of a leaf that are NULL (of its elements, for a child) */
	double		min[SIFT_COLSRC_MAX_LEAVES];		/* numeric leaves: smallest and largest value as double (0, 0 unknown) */
	double		max[SIFT_COLSRC_MAX_LEAVES];
	double		set_cover[SIFT_COLSRC_MAX_LEAVES];	/* the share of the units that hold a small-set summary of the leaf (0: none do) */
	double		set_keys[SIFT_COLSRC_MAX_LEAVES];	/* ... and the distinct keys such a unit holds on average */
	double		head_cover[SIFT_COLSRC_MAX_LEAVES];	/* the share of the units whose sorted run of the leaf holds a head, the best 32 keys at each end with their heap addresses (order_columns): ORDER BY .. LIMIT 32 or less reads the head of a few units (0: none does) */
	double		gord_cover[SIFT_COLSRC_MAX_LEAVES];	/* the share of the values of a leaf that the segments keep in a plain global order (order_array_columns): ORDER BY .. LIMIT reads n entries of it, not the units (0: none does) */
	double		gord_free[SIFT_COLSRC_MAX_LEAVES];	/* ... of which the rows of the segments that keep no order of the leaf (written lean): a walk of the order sorts them in memory, a few instructions a row (AGG_GORD_MEM_ROW), and counts them as covered */
	uint32		gord_coll[SIFT_COLSRC_MAX_LEAVES];	/* the collation of the text order arrays of a leaf (UINT32_MAX: they differ), 0: the leaf's are not text */
	bool		gord_bygroup[SIFT_COLSRC_MAX_LEAVES];	/* the leaf, with a value in every row, is the group of the second order of a leaf that holds every row: ORDER BY it reads those orders group after group (gord_open) */
	int			gord_group[SIFT_COLSRC_MAX_LEAVES];	/* the leaf by which most of the values are also (or only) kept in an order sorted by group (order_array_group): a scan that pins that leaf reads n entries of its group, -1: none */
	double		elems_per_row[SIFT_COLSRC_MAX_LEAVES];	/* group leaves: average elements per row */
	double		unheld_rows[SIFT_COLSRC_MAX_LEAVES];	/* estimated rows whose overflow values need a heap read */
	bool		ovf[SIFT_COLSRC_MAX_LEAVES];	/* some unit holds values the leaf cannot store (overflow): reading it raises an error, a numeric leaf's NaNs apart */
	bool		jnull[SIFT_COLSRC_MAX_LEAVES];	/* some unit may hold a JSON null in the leaf (a write buffer, or a segment that cannot tell it from a missing key, may): its cast to a number raises before PostgreSQL 18 */
	double		rootless[SIFT_COLSRC_MAX_LEAVES];	/* the share of the rows that lie where a document that is a string cannot be told from a missing key (doc ? 'k' reads them again from the heap) */
	bool		nokinds[SIFT_COLSRC_MAX_LEAVES];	/* some segment may not tell a JSON null from a missing key in the leaf, or the type of an astext value: a test that needs it raises the REINDEX error */
} SiftSrcStats;
typedef struct SiftSrcDict
{
	const void *id;
	uint32		n;
	const uint32 *off;			/* n + 1 entries */
	const char *bytes;
	const uint32 *(*order) (const void *octx, uint64 rows);	/* the codes in byte order of their strings (SiftColDict.order), NULL: none */
	const void *octx;
	const char *(*get) (const void *gctx, uint32 code, uint32 *len, char *buf);
	void		(*full) (const void *gctx, struct SiftSrcDict *self);
	const void *gctx;
} SiftSrcDict;
typedef struct SiftSrcVec
{
	const void *data;			/* int32[n] / int64[n] / double[n] / uint32[n] by the leaf's vtype; SIFT_SIMD_ALIGN aligned */
	const uint8 *isnull;		/* NULL: none is null; else n flags, 1 = null (the data slot is readable, content undefined) */
	const SiftSrcDict *dict;	/* SCV_CODE leaves */
	int64		n;
	const uint64 *ovf;
	const uint32 *eoff;
} SiftSrcVec;
typedef struct SiftSrcUnit
{
	uint32		sb;
	int			nrow;
	uint32		nsu;			/* a superunit (sift_colsrc_super): the units it stands for; it has pre-aggregates only. 0 for a unit */
	void	   *priv;			/* the source's */
} SiftSrcUnit;
typedef struct SiftSrcPrune SiftSrcPrune;
typedef struct SiftSrcZone SiftSrcZone;
typedef __int128 SiftSrcI128 __attribute__((aligned(8)));
#define SIFT_SRC_MAX_DIMS		32
#define SIFT_SRC_MAX_MEAS		8
#define SIFT_SRC_MAX_RDIMS		6
#define SIFT_SRC_MAX_ROLLUPS	8
typedef struct SiftSrcUnitAgg SiftSrcUnitAgg;
typedef struct SiftSrcPresence SiftSrcPresence;
typedef struct SiftSrcHist SiftSrcHist;
typedef struct SiftSrcRollup SiftSrcRollup;
typedef struct SiftSrcRollupNeed SiftSrcRollupNeed;
typedef struct SiftSrcPreagg SiftSrcPreagg;
typedef struct SiftXStamp
{
	TransactionId next;			/* InvalidTransactionId: the segment does not say */
	TransactionId base;
	uint64		open;
} SiftXStamp;
static inline bool
sift_seg_xstamp(const SiftSegEntry *e, TransactionId *xid)
{
	if (!(e->flags & SIFT_SEG_XSTAMP))
		return false;
	*xid = e->reserved;
	return true;
}
#define sift_xstamp_pack ((SiftXStamp (*)(TransactionId top, const TransactionId *xid, int n)) sift_vtbl_f1_host[53])
#define sift_xstamp_union ((bool (*)(SiftXStamp *a, const SiftXStamp *b)) sift_vtbl_f1_host[54])
typedef struct SiftSrcZoneTests SiftSrcZoneTests;
typedef struct SiftSrcConst SiftSrcConst;
#define sift_srczone_preds ((int (*)(SiftSrcZoneTests *z, MemoryContext cxt, const int *col, const SiftSrcConst *absent, const SiftSrcPrune *prune, int nprune, SiftColPred *out)) sift_vtbl_f1_host[52])
#define sift_ktab_spec ((void (*)(const SiftColSchema *s, SiftCPaggSpec *spec)) sift_vtbl_table_host[11])
#define SIFT_CSET_EXACT			1		/* the sorted distinct keys, as offsets from the smallest in 1, 2, 4 or 8 bytes each */
#define SIFT_CSET_BLOOM			2		/* a bloom filter of the keys */
#define SIFT_CSET_LIMIT			32		/* up to this many distinct keys a unit keeps them exactly in a summary, a bloom filter beyond (a key list has no such limit: it takes the bytes of the unit's share) */
#define SIFT_CSET_LIMIT_MAX		1024	/* a stored exact summary has at most this many keys */
#define SIFT_CSET_PRES_PCT		3		/* the key lists and bitmaps of all the leaves of a unit take at most this share of its bytes together */
typedef struct SiftCSet
{
	uint8		kind;
	uint8		aux;			/* EXACT: bytes of a key offset; BLOOM: probes */
	uint32		n;				/* distinct keys */
	int64		base;			/* EXACT, RUNS: the smallest key; PRES: the key of bit 0 (a multiple of 64) */
	uint64		nbits;			/* BLOOM, PRES: bits */
	const uint8 *data;			/* PRES: little endian words, not aligned */
	uint32		dlen;			/* RUNS: bytes of data */
} SiftCSet;
#define sift_cset_build ((bool (*)(const int64 *keys, uint32 nd, uint32 limit, StringInfo out)) sift_vtbl_table_host[6])
#define sift_cset_build_pres ((bool (*)(const SiftCPaggCol *c, Size max_bytes, StringInfo out)) sift_vtbl_table_host[7])
#define sift_cset_open ((bool (*)(const uint8 *blob, uint32 len, SiftCSet *s)) sift_vtbl_table_host[9])
#define sift_cset_matches ((bool (*)(const SiftCSet *s, const int64 *keys, uint32 nd)) sift_vtbl_table_host[8])
extern int sift_f1_max_leaves(void);
extern void sift_f1_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names);
extern bool sift_f1_stored_layout(Relation index, uint32 *hash, uint32 *flags);
extern bool sift_f1_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
extern void sift_f1_alter_check(Relation index, Datum before);
extern int sift_f1_derived_leaves(Relation index, SiftColRel *r, SiftColDef *defs, int n, int max);
extern void sift_f1_check_build_features(Relation heap, Relation index);
extern int	sift_col_unit_net_rows(const SiftColUnit *unit);
typedef struct SiftColRange SiftColRange;
struct RelationData;
#define sift_col_pagg_spec ((void (*)(struct RelationData *index, SiftCPaggSpec *spec)) sift_vtbl_f1_host_pg[11])
typedef struct SiftCWbufHint
{
	uint64		gen;			/* 0: unknown */
	BlockNumber hdr;
	BlockNumber tail[SIFT_LANES];
	uint64		ovf_gen;		/* the write buffer whose overflow leaves ovf_known describes */
	uint32		ovf_known;
	uint32		jnull_known;	/* the same for the leaves with a JSON null */
	uint64		ref_gen;		/* the write buffer whose directory entry is marked as one that holds references (SIFT_COL_FORMAT_REFBUF) */
	uint16		format;			/* the format of the buffer gen: the head of its pages (SIFT_COL_FORMAT_WBUFKEY) */
} SiftCWbufHint;
typedef struct SiftCWbufKeys
{
	int			leaf;
	int64		lo;
	int64		hi;
} SiftCWbufKeys;
#ifdef SIFT_TESTING
extern int sift_test_wbuf_key_leaf;
#endif
extern bool sift_cwbuf_append(Relation index, SiftCWbufHint *hint, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref);
extern PGDLLIMPORT bool sift_col_wbuf_ref;
extern PGDLLIMPORT bool sift_col_wbuf_key_range;
extern bool sift_cwbuf_pend(Relation index, SiftCWbufHint *hint, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref, bool *crossed);
extern bool sift_cwbuf_flush(Relation index);
extern bool sift_cwbuf_pending(Oid *index);
extern bool sift_col_maint_make_room(Relation index);
#define sift_cwbuf_arena_gc_wanted ((bool (*)(void)) sift_vtbl_f1_host_pg[32])
extern void sift_cwbuf_arena_gc(void);
extern uint64 sift_cwbuf_seal(Relation index, bool force);
extern uint64 sift_cwbuf_seal_vacuum(Relation index);
extern uint64 sift_cwbuf_rotate(Relation index);
typedef struct SiftCWbufToken SiftCWbufToken;
extern void sift_cwbuf_summary(Relation index, const SiftSegEntry *entry, uint64 *nrows, uint64 *npages);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_cwbuf_fail_grow;
#endif
typedef struct SiftColF1Rel
{
	int			nconn;			/* connections of the index (col/f1/conn/conn.h) and the leaves of each */
	int			conn_found[SIFT_CONN_MAX_CONNECTIONS];	/* the leaf of the found flag of each connection */
	SiftCcPolicy *policy;		/* [ncols] compression policy of each leaf (the compression option) */
	SiftCPaggSpec pagg;			/* the pre-aggregates of every unit the index writes (the preagg option, docs/COL-PREAGG.md) */
	SiftCWbufHint hint;
	int			cut[SIFT_COL_CUT_MAX];	/* the leaves of the option key_cut, most significant first; ncut 0: units are cut by superblock */
	int			ncut;
	uint16		journal_tagatt;	/* the column the records of the journal are tagged by (SIFT_TOMB_KEYS_TAGATT): 0 for none */
} SiftColF1Rel;
struct SiftTombLog;
extern struct SiftTombLog *sift_col_log(Relation index);
extern struct SiftTombLog *sift_col_log_header(Relation index);
extern void sift_col_log_create(Relation index);
extern struct SiftTombLog *sift_col_log_appender(Relation index);
#define sift_col_tomb_hold_tid ((void (*)(Relation index, ItemPointer tid)) sift_vtbl_f1_host_pg[16])
extern void sift_col_track_old_keys(Relation index, Relation heap, Relation old_rel, struct Tuplestorestate *old_rows, bool tombstone);
typedef struct SiftColDead SiftColDead;
extern SiftColDead *sift_col_dead_begin(Relation index, struct SiftTombLog *log, Relation old_rel);
extern void sift_col_dead_note_row(SiftColDead *d, TupleTableSlot *old, AttrNumber upto);
extern void sift_col_dead_add(SiftColDead *d, uint64 key);
extern void sift_col_dead_end(SiftColDead *d);
static inline bool
sift_col_key_cut(const SiftColRel *r)
{
	return r->f1->ncut > 0 && sift_col_format_minor >= SIFT_COL_FORMAT_PRESENCE;
}
static inline int
sift_col_int_cut_leaf(const SiftColRel *r)
{
	const SiftColDef *def;
	if (!sift_col_key_cut(r))
		return -1;
	def = &r->schema->cols[r->f1->cut[0]];
	return def->parent < 0 && def->kind == SIFT_COLK_SCALAR && def->store == SIFT_COLS_INT ? r->f1->cut[0] : -1;
}
extern uint32 sift_colk_aim_rows(Relation index);
extern uint64 sift_colk_heap_sbs(Relation index);
extern void sift_col_merge_segments(Relation rel, const SiftColSchema *schema, const SiftCcPolicy *policy, const SiftCPaggSpec *pagg, const SiftSegEntry *in, int n, int format, SiftColFreezeFn freeze, void *freeze_arg);
extern void sift_col_maint_after_seal(Relation index);
extern bool sift_col_maint_make_room(Relation index);
extern void sift_col_reads_flush(Relation index);
struct SiftColSource;
extern void sift_col_scan_note(Relation index, const struct SiftColSource *src);
extern bool sift_col_fold_tick(Relation index);
extern PGDLLIMPORT int sift_col_unit_rows;	/* sift.col_unit_rows */
extern Size sift_col_merge_writer_budget(int nparticipants);
extern void sift_col_merge_slice(Relation index, const SiftSegEntry *in, int n, int i, int nslices, int nparticipants, int nmax, SiftSegEntry *out);
extern SiftSegEntry *sift_col_merge_from(Relation index, Relation from, const SiftSegEntry *in, int n, int nfrom, int *nout);
#define sift_col_merge_switch ((void (*)(Relation index, const SiftSegEntry *in, int n, const SiftSegEntry *out, int nout, TimestampTz start, int part_first, int part_n, const SiftBound *lo0, const uint8 (*known)[SIFT_BOUND_BYTES])) sift_vtbl_f1_host_pg[9])
extern void sift_col_maint_tick(Oid indexoid, int64 dirty_rows);
extern bool sift_col_promote_tick(Relation index);
#define SIFT_BUILD_SOURCE_AUTO	0
#define SIFT_BUILD_SOURCE_HEAP	1
extern PGDLLIMPORT int sift_col_build_source;
#define sift_col_build_define_gucs ((void (*)(void)) sift_vtbl_f1_host_pg[5])
#define SIFT_COL_BTREE_WORKERS	15
#define SIFT_COL_SCAN_LEAVES	64
typedef struct ColScanAcc
{
	slock_t		mutex;
	SiftCcScanSum sum[SIFT_SCAN_KINDS][SIFT_COL_SCAN_LEAVES][2];
} ColScanAcc;
#define sift_colp_merge ((bool (*)(Relation index, const SiftSegEntry *in, int n, int nworkers, int nslices, TimestampTz start, bool partitions)) sift_vtbl_f1_host_pg[20])
#ifdef SIFT_TESTING
extern PGDLLIMPORT char sift_test_col_open_stats[256];	/* what the last build by open units did */
extern PGDLLIMPORT int sift_test_col_merge_workers;	/* workers that merge the segments of a parallel build (-1 = those that built them, 0 = the leader alone) */
extern PGDLLIMPORT int sift_test_col_build_source_used;
extern PGDLLIMPORT int sift_test_col_build_spill_said;	/* 1: the NOTICE of the last build's choice said that the segment writer sorts entries on temporary files */
extern PGDLLIMPORT int sift_test_col_choose_mutant;
extern PGDLLIMPORT int sift_test_col_build_btree;	/* the build by a btree on the key (col/f1/build/btree.c): 0 the chooser decides, 1 whenever a btree can, -1 never */
extern PGDLLIMPORT int sift_test_col_btree_entries;	/* entries of the btree the last build read, tuples it found visible and heap blocks it asked for */
extern PGDLLIMPORT int sift_test_col_btree_visible;
extern PGDLLIMPORT int sift_test_col_btree_blocks;
extern PGDLLIMPORT bool sift_test_col_btree_gate_open;	/* a mutant: any btree passes for one that gives the key's order */
extern PGDLLIMPORT int sift_test_col_pick_cache_blocks;	/* heap blocks the cache of the choice holds (-1 = shared_buffers), and what the last choice walked and predicted (col/f1/build/btree_pick.c) */
extern PGDLLIMPORT int sift_test_col_pick_entries;
extern PGDLLIMPORT int sift_test_col_pick_blocks;
extern PGDLLIMPORT int sift_test_col_pick_reads;
extern PGDLLIMPORT int sift_test_col_pick_random;
extern PGDLLIMPORT int sift_test_col_pick_walk_bytes;	/* the bytes the walk of the last choice held: the simulated cache and the keys of the boundaries */
extern PGDLLIMPORT int sift_test_col_pick_spool_bytes;	/* the bytes the last choice estimated the key ranges write */
extern PGDLLIMPORT double sift_test_col_pick_random_us;	/* the costs the choice is made at, in microseconds (-1: measured) */
extern PGDLLIMPORT double sift_test_col_pick_seq_us;
#define sift_col_btree_test_gucs ((void (*)(void)) sift_vtbl_runtime_host_pg_testing[0])
#endif
typedef struct SiftF1ReaderOps
{
	SiftSrcLayout *(*layout) (Relation rel);
	void		(*stats) (Relation rel, SiftSrcStats *st);
	void		(*preagg) (Relation rel, SiftSrcPreagg *pa);
	int			(*key_leaf) (Relation rel);
	void	   *(*open) (Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view);
	Size		(*view_size) (void *impl);
	void		(*view_export) (void *impl, void *buf);
	void		(*close) (void *impl);
	void		(*pruned) (void *impl, SiftAggGranCounts *out);
	const SiftSrcLayout *(*source_layout) (const void *impl);
	uint32		(*nsb) (void *impl);
	void		(*select) (void *impl, const SiftFilter *keep);
	void		(*begin) (void *impl, uint32 sb_lo, uint32 sb_hi, const SiftSrcPrune *prune, int nprune);
	void		(*elems) (void *impl, const SiftColPrune *z);
	bool		(*next) (void *impl, SiftSrcUnit *unit);
	void		(*zone) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcZone *z);
	void		(*live) (void *impl, const SiftSrcUnit *unit, uint64 *bits);
	bool		(*vet_needed) (void *impl, const SiftSrcUnit *unit);
	void		(*vet) (void *impl, const SiftSrcUnit *unit, uint64 *bits);
	bool		(*filter_types) (void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known);
	void		(*read) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec);
	bool		(*dict_match) (void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut);
	bool		(*filter_text) (void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left);
	void		(*tids) (void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids);
	bool		(*unit_head) (void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out);
	int			(*unit_rows) (void *impl, const SiftSrcUnit *unit);
	bool		(*unit_agg) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg);
	bool		(*unit_hist) (void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h);
	bool		(*unit_rollup) (void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *r);
	bool		(*unit_presence) (void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p);
	const void *(*unit_seg) (void *impl, const SiftSrcUnit *unit);
	void		(*super) (void *impl, bool on);
	void		(*split) (void *impl, const SiftSrcUnit *unit);
	bool		(*unit_except) (void *impl, const SiftSrcUnit *unit, int leaf);
	bool		(*unit_keeps_except) (void *impl, const SiftSrcUnit *unit, int leaf);	/* the unit keeps exceptions of leaf, whether or not unit_except can answer net of them */
	bool		(*unit_hll) (void *impl, const SiftSrcUnit *unit, int leaf, const uint8 **blob);
	bool		(*unit_bridge) (void *impl, const SiftSrcUnit *unit, const struct SiftTidBridge *bridge);
	bool		(*seg_count) (void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *rows);
	bool		(*seg_elem_count) (void *impl, const SiftSrcUnit *unit, const SiftColPred *p, uint64 *rows);
	bool		(*seg_range_count) (void *impl, const SiftSrcUnit *unit, int leaf, const SiftColRange *r, MemoryContext cx, uint64 *rows, Bitmapset **read);
	bool		(*seg_hist) (void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h);
} SiftF1ReaderOps;
extern const SiftF1ReaderOps sift_f1_idx_reader;
extern const SiftF1ReaderOps sift_f1_tbl_reader;
#define sift_f1_idx_colsource ((SiftColSource *(*)(void *impl)) sift_vtbl_f1_host_pg[35])
extern SiftSrcLayout *sift_f1_idx_layout(Relation index);
extern void sift_f1_idx_stats(Relation index, SiftSrcStats *st);
extern bool sift_f1_idx_scope_stats(Relation index, SiftSrcStats *st);
typedef struct SiftColParGate
{
	pg_atomic_uint32 ready;
	ConditionVariable readycv;
	slock_t		mutex;
	double		reltuples;
	double		indexed;
} SiftColParGate;
typedef struct SiftColPageHead
{
	SiftLanePageHead lane;
	int64		kmin;
	int64		kmax;
} SiftColPageHead;
#define SiftColPageKeys(page)	((SiftColPageHead *) SiftPageGetData(page))
typedef struct WbufKey
{
	int			leaf;
	bool		has;
	bool		unknown;
	int64		v;
} WbufKey;
static inline uint64
elem_count(const SiftColValue *v)
{
	return v->isnull ? 0 : v->v.i;
}
#define wbuf_put_piece ((void (*)(Page page, const ItemPointerData *tid, uint16 flags, const char *payload, Size len, const WbufKey *key)) sift_vtbl_f1_host_pg[122])
typedef struct FlipCtx {
	Relation index;
	const SiftSegEntry *entry;
	uint64 at;
	uint8 mask;
	MemoryContext cx;
	bool super_only;
} FlipCtx;
extern void sift_test_flip_segment(void *arg);
typedef struct OrderCtx OrderCtx;
typedef struct BoundKey BoundKey;
extern bool sift_colk_segment_bound(SiftColSegment *seg, bool last, SiftBound *out);
extern bool sift_colk_rows_within(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi);
extern uint32 sift_colk_first_unit(const OrderCtx *ctx, SiftColSegment *seg, const BoundKey *lo);
extern void sift_colk_unit_head(const OrderCtx *ctx, SiftColSegment *seg, uint32 u, BoundKey *bk);
extern BoundKey *sift_colk_slice_bounds(const OrderCtx *ctx, SiftColSegment *const *seg, int nseg, uint64 *n);
#ifdef SIFT_TESTING
extern int64 sift_test_cut_sort_rows;	/* sift._test_col_cut_sorts(): the rows the merges of this backend sorted by a sort, and the kB of temporary files it used */
extern int64 sift_test_cut_sort_disk_kb;
extern int64 sift_test_cut_sort_cut;	/* ... and the rows of an input a window of the merge cut, which the sort did not take */
#endif
#include "core/span.h"
#undef corrupt
#define corrupt(...) SIFT_DAMAGE_INDEX(NULL, errmsg("sift_col unit is corrupted"), errdetail(__VA_ARGS__))
typedef struct ColCursor ColCursor;
typedef struct ColMem ColMem;
typedef struct ColGroup ColGroup;
typedef struct ColSelCache
{
	uint32		gen;			/* bumped for each new selection */
	uint32		n;
	uint32		count;
	uint64	   *bits;			/* copy of the selection */
	uint32	   *idx;			/* its row positions */
} ColSelCache;
typedef struct ColInline ColInline;
typedef struct ColUnit
{
	SiftColSource *src;
	SiftColSegment *seg;		/* NULL for an in-memory unit */
	uint32		u;
	uint32		nsu;			/* a group of units: the units [u, u + nsu) of seg; v.nrows is their rows and nothing else of the unit is loaded */
	uint32		sb;
	uint32		memid;
	uint8	   *loaded;			/* [ncols] the chunk's bytes are in the unit buffer (a stored unit reads the chunks it needs) */
	ColInline  *istr;			/* [ncols] stored units */
	SiftColBatch *batch;
	SiftCUnitView v;
	SiftCZone  *mzones;			/* in-memory units: the encoder's zones */
	bool		dict_lazy;		/* sift_col_unit_lazy_dict: a STR leaf may be read with a dictionary that stays in the segment (SiftColDict.get) */
	const uint32 *prow;			/* the rows of this unit the point directory lists (segment rows), when the cursor has one: ppred is its predicate */
	uint32		nprow;
	int			ppred;
	const SiftKey *ptid;		/* the addresses of ptidv that lie in this unit's superblock, when the cursor has some (nptid may be 0 only for a unit the directory lists nothing in) */
	uint32		nptid;
	bool		lane;			/* a batch of the write buffer: no all-visible page (unit_allvisible) */
	TransactionId xstamp;		/* ... and the xid before which every transaction that inserted a row of it committed, none when not known */
	bool		roots;			/* a batch of memory: ColMem.roots (a stored unit says it with its segment, sift_col_unit_roots) */
	bool		clean;			/* no dead row: valid once clean_ready (unit_clean) */
	bool		clean_ready;
	uint32		net_dead;
	uint64	   *live;			/* the liveness bits of the unit, when col/f1/delta.c has read them (SIFT_COL_NWORDS(nrows) words): the selection of its rows copies them */
	SiftKey    *keys;
	uint8		sparse;			/* 0 not looked at, 1 no page has a sparse offset bitmap, 2 some has */
	bool		av_ready;
	uint64		av[SIFT_PAGEMASK_WORDS];
	bool		avvm_ready;
	uint64		avvm[SIFT_PAGEMASK_WORDS];	/* the pages the visibility map holds all-visible, no page the log added (unit_allvisible_vm) */
	uint64	   *avk;			/* a key-cut unit: the all-visible bit of its p-th page (unit_allvisible_keyed) */
	bool		marked;			/* a mark of the log lies in the heap blocks of the unit's pages, so the unit is read page by page (valid with av_ready) */
	ColGroup   *grp;
	ColSelCache selc;
	struct
	{
		int			col;		/* the leaf whose run was looked for last (valid with known) */
		bool		known;
		bool		found;
		SiftCRun	r;
		uint64		at;
	}			run;
} ColUnit;
typedef struct ColTest
{
	const SiftColSegment *seg;
	SiftColPred pred;			/* a copy, constants included */
	SiftColValue *vals;
	SiftCTest	t;
} ColTest;
#define COL_TEST_CACHE	16
struct SiftColSource
{
	Relation	heap;
	Relation	index;
	MemoryContext mcxt;
	MemoryContext arena;		/* reset by sift_col_next */
	MemoryContext scan;			/* reset by sift_col_begin */
	Snapshot	snap;
	uint32		flags;
	const SiftColSchema *schema;
	uint32		dir_checked;	/* the directory version segments_current last compared with, and its answer */
	bool		dir_current;
	SiftKeyRange keys;			/* the keys a partial directory (SiftDirSnapshot.partial) was read for */
	Buffer		dirbuf;			/* the directory page, pinned while the source is open: segments_current reads its version without a buffer access */
	SiftVis		vis;
	SiftColVisibility visibility;
	struct SiftTombLog *hflog;
	SiftTombMemo hfmemo;		/* verdicts of the log's transactions for snap */
	uint64		hfgen;
	struct ColHfBlocks *hfblocks;	/* what the log says of each heap block the scan asked about (scan_unit.c), in mcxt */
	struct ColDvOv *dvov;		/* the deletion records of the log that the segments of the scan read their liveness through (scan/dvec.c): NULL when the log has none */
	int			hf;
	bool		begun;			/* a begin ran: sift_col_rescan refuses */
	bool		super;			/* sift_col_super */
	MemoryContext gxcx;		/* the exactness of the units (sift_col_gorder_exact: their dead rows and all-visible pages), which sift_col_rescan keeps; made on first use */
	MemoryContext gcx;			/* what sift_col_gorder_open and the reads of the global order make (the lists of dead rows, the orders of the write buffers and their holds), reset by sift_col_rescan; made on first use */
	struct SiftKeyMap *sd_map;
	uint32	   *chunk_units;	/* [ncols] in how many stored units of this source the leaf's chunk was read (unit_chunk_raw); NULL: none yet */
	uint32		units_loaded;	/* the stored units this source loaded (load_stored) */
	uint8	   *plan_want;		/* [ncols] scratch of load_stored: the leaves every earlier unit read */
	bool		plan_cold;		/* the last head or plan read blocks: the scan is on blocks that are not cached */
	uint64	   *ahead_kept;		/* the superblocks of the units the whole scan reads (sift_col_kept_map), for the read-ahead of its cursors; NULL: none */
	int			nseg;
	ColCursor  *seg;
	uint64	   *chead;			/* [nseg] the cursors that have a kept unit left, as a min-heap of (superblock of the next, cursor) (scan.c, cursor_heap_pop); NULL before the first unit */
	int			nchead;
	bool		hvalid;			/* chead holds the heads of every cursor */
	bool		hstale;			/* the cursor on top gave the last unit: its next head is not looked up yet */
	const struct SiftF2Bound *bound;	/* a Top-N that keeps the best rows by leaf bound_col (sift_col_set_bound): a stored unit whose zone cannot beat it is not read; NULL: none */
	int			bound_col;
	bool		back;			/* the cursors walk their units from the last one (begin: the best rows of the bound are at the end) */
	ColMem	   *mem;
	int			nmem;
	uint32		memseq;			/* the id of the last batch fed: it is not the place of the batch, which sift_col_drop_batches moves */
	int			capmem;
	bool		mem_loaded;
	bool		mem_partial;	/* the batches of the write buffers are the rows that may have a key in mem_keys (scan_load_wbuf_keys): a walk that needs every row does not use them */
	SiftCWbufKeys mem_keys;
	SiftColBatch **gb;			/* the rows of the segments without an order block of leaf gb_leaf (and of group leaf gb_gleaf), one batch for each unit, in gcx */
	int			ngb;
	int			gb_leaf,
				gb_gleaf;
	bool		gfsrc;			/* the segments without an order block of an integer leaf are one source of the global order, between the stored segments and the write buffers: gfmem[v] for value v of the group (gord_mem_load) */
	int			gf_leaf,
				gf_gleaf,
				gf_n;
	int64		gf_vals[SIFT_GORD_PIN_MAX];
	struct ColGOrdMem *gfmem[SIFT_GORD_PIN_MAX];
	struct SiftCWbufToken *wtok;	/* the state of each kept batch set the write buffer batches came from, in the order of the segments; NULL when some batch came from elsewhere (sift_col_add_batches) */
	int			nwtok;
	ColMem	  **order;
	int			norder;
	int			ocur;
	uint32		heap_sbs;
	ColUnit		cu;
	SiftColSegment *unit_seg;	/* the segment whose unit record buffer holds the unit last returned: the next unit of another segment gives it back */
	uint64		inl_seq;		/* ids of the dictionaries of inline chunks */
	MemoryContext sigcx;		/* the predicates of the last begin and the bitmaps the cursors made under them */
	SiftColPred *sig;
	int			nsig;
	const SiftColValue **sigsrc;	/* the array of values each predicate of sig was copied from */
	SiftCTest **sigtest;		/* the test of each predicate of sig that is a long list, made when first asked for (num_test), in sigcx */
	const SiftColPrune *sigzone;	/* the zone trees of the last begin: made once for the entries of a scan, so a pointer tells them */
	uint32		sig_gen;
	uint32		counted;		/* the sig_gen whose pruned units sift_col_kept_map counted for the whole scan: a cursor counts none of them (0: none) */
	int			ntests;			/* the slots of tests that hold a test, at most COL_TEST_CACHE */
	SiftRing	test_ring;		/* the slot of the next test */
	SiftColCounters cnt;
	SiftKey    *ptid;			/* the heap addresses the point directories answered since the last begin, in sift_col_begin's memory (SIFT_COLO_POINT_TIDS) */
	bool		ptid_unsorted;	/* a segment's run of addresses started below the last address of the segments before it: sorted at the end of the begin */
	uint32		nptid;
	uint32		capptid;
	int			pstream;		/* the first cursor that may still have addresses to hand over (SIFT_COLO_POINT_LAZY) */
	int			gpin_leaf;		/* the leaf the global order blocks are grouped by and the group the scan pinned (sift_col_gorder_open), -1: none */
	int			galeaf1;		/* 1 + the leaf whose second order the scan reads group after group in place of the order of a group leaf that has none (sift_col_gorder_open), 0: none */
	int			gpin_n;			/* the values of the group the scan reads (an IN list reads each in turn), in gpin_vals */
	int64		gpin_vals[SIFT_GORD_PIN_MAX];
	SiftDirSnapshot *dir;		/* the directory the source reads: its own copy in mcxt (a table source: the copy of its caller) */
	int			gper;			/* the sources of one value: the stored segments, then the segments without the block when they are one source, then the write buffers when they hold rows (value v of source i is i / gper) */
	struct ColGOrdMem *gmem[SIFT_GORD_PIN_MAX];	/* the rows of the write buffers sorted for the global order, one for each value of the group (sift_col_gorder_open), in mcxt */
	ColTest		tests[COL_TEST_CACHE];	/* in mcxt: a begin does not drop them, a segment stays open as long as the source */
};
extern bool unit_pages_allvisible(ColUnit *cu);
#include "utils/jsonb.h"
#include "agg/ext.h"
#include "agg/vec.h"
#include "core/store/ops.h"
#include "access/tableam.h"
#include "core/span.h"
#include "col/ffi.h"
typedef struct SiftF1Rel
{
	Relation	rel;
	Relation	heap;
} SiftF1Rel;
#include "table/f1/ffi.h"
struct SiftF1ReaderOps;
extern const struct SiftF1ReaderOps *sift_f1_reader_of(bool is_table);
extern const SiftZoneOps sift_f1_zone_ops;
extern const SiftDictOps sift_f1_dict_ops;
extern const SiftStoreParOps sift_f1_par_ops;
extern const SiftConnOps sift_f1_conn_ops;
extern const SiftSrcLeaf *sift_f1_found_leaf(Relation index, const SiftSrcLayout *lay, int attno);
extern Jsonb *sift_f1_json_member(Datum doc, const char *key);
extern const SiftOrderOps f1_order_ops;
extern const SiftPreaggOps f1_preagg_ops;
extern const SiftJsonbOps f1_jsonb_ops;
extern const SiftStoreParOps sift_f1_unnest_par_ops;
extern void sift_f1_unnest_run(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap,
							   const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star);
struct SiftAggFuseCohort;
struct SiftAggScanArm;
extern void sift_f1_unnest_run_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
extern const SiftHybridOps f1_hybrid_ops;
extern const SiftScopeOps sift_f1_scope_ops;
struct SiftStoreQuals
{
	List	   *clauses;
	EState	   *estate;
};
struct SiftCardStatsView;
extern const struct SiftCardStatsView *sift_f1_card_view(Oid relid, bool is_table);
extern int sift_f1_card_leaf(Oid relid, int col);
extern const SiftSrcLeaf *sift_f1_att_leaf(const SiftSrcLayout *lay, int att);
typedef struct SiftF1Range
{
	const void *view;
	uint32		sb_lo;
	uint32		sb_hi;
} SiftF1Range;
extern void sift_f1_par_plan(Relation heap, Relation index, Snapshot snap, MemoryContext cx, SiftParPlan *out);
typedef struct SiftF1TypeTest
{
	int			leaf;
	uint32		types;
	bool		key;
	bool		rootless;
} SiftF1TypeTest;
#define SIFT_F1_MAX_TYPE_TESTS	8
typedef struct SiftF1UnitSink
{
	bool		(*offer) (void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit);
	void	   *arg;
} SiftF1UnitSink;
#define SIFT_F1_MAX_ELEM_COLS	16	/* the columns of the elements of a shredded array a source reads (SIFT_AGG_XELEM_COLS of the engine) */
#define SIFT_F1_MAX_ELEM_ARRAYS	4	/* the shredded arrays of a row a source reads (SIFT_AGG_XSTREAMS of the engine) */
StaticAssertDecl(SIFT_F1_MAX_ELEM_COLS == SIFT_AGG_XELEM_COLS, "the element columns of a source are those of the unnest");
StaticAssertDecl(SIFT_F1_MAX_ELEM_ARRAYS == SIFT_AGG_XSTREAMS, "the arrays of a source are the streams of the unnest");
typedef struct SiftF1ElemSpec
{
	bool		objects;		/* the elements are the objects of a jsonb array: one with a value in none of the columns may be no object */
	SiftArrKind image;			/* the group leaf is the image of an array of elements of this kind (SiftAggXElem.image), its one child the same leaf: the elements are walked from the images; 0: none */
	bool		null_arrays;	/* the column is of an array type, which has no JSON null: a NULL lengths value is a NULL array, which the leaves hold */
	bool		none_is_null;	/* the array of a row whose path has no value is NULL (`doc -> 'key'`; a lax jsonpath finds the key in the elements of a document that is an array) */
	int			group_leaf;
	int			nchild;
	int			child_leaf[SIFT_F1_MAX_ELEM_COLS];
	SiftVecType child_type[SIFT_F1_MAX_ELEM_COLS];
	bool		child_kind[SIFT_F1_MAX_ELEM_COLS];	/* the column is the kind of the member (SIFT_ELEM_KIND_VALUE) the leaf holds, not its value: a row that has an element without one cannot tell a missing member from a JSON null */
	bool		child_null_raises[SIFT_F1_MAX_ELEM_COLS];
	uint8		child_int_bits[SIFT_F1_MAX_ELEM_COLS];	/* a float8 column read as the integers of this many bits its jsonb cast gives: a row with an element the cast of the leaf cannot give (sift_unnest_float_int) is not held; 0: as it is */
} SiftF1ElemSpec;
typedef struct SiftF1ElemBatch
{
	SiftArrayLayout layout;
	const uint64 *poison;
	const uint64 *doc_valid;
	const void *child_data[SIFT_F1_MAX_ELEM_COLS];
	const uint64 *child_valid[SIFT_F1_MAX_ELEM_COLS];
} SiftF1ElemBatch;
typedef struct SiftF1Scan
{
	const SiftF1Range *range;
	const SiftFilter *keep;
	const SiftF1ElemSpec *elem;	/* the arrays whose elements the source reads, nelem of them (NULL: none) */
	int			nelem;
	const struct SiftTidBridge *bridge;
	int			ntypes;
	SiftF1TypeTest types[SIFT_F1_MAX_TYPE_TESTS];
	int			nprunes;
	SiftSrcPrune *prunes;		/* what the scan keys and the quals of an index say of its units: text equalities and IN lists (SiftSrcPrune.strs), the lanes of containment tests (col/shape.c) */
	const SiftF1UnitSink *cube;	/* answers the units whose pre-aggregates stand for their rows (NULL: every unit is read) */
	const struct SiftAggBq *texts;	/* the batch quals of the fold: a unit no string of whose dictionary passes one of their text quals is not read (NULL: none) */
	bool		tid_range;
	uint64		tid_lo;
	uint64		tid_hi;
	const SiftF2Bound *bound;	/* a row Top-N by the leaf of index attribute bound_att: the units that cannot beat it are not read (sift_col_set_bound); NULL: none */
	int			bound_att;
	const SiftColPrune *elems;	/* of an index: a unit it rules out holds no row the elements of whose list the statement keeps (col/f1_engine/store_ops_unnest.c); NULL: none. It outlives the source */
} SiftF1Scan;
struct SiftAggSpec;
#define sift_f1_spec_scan ((SiftF1Scan (*)(const SiftF1Scan *scan, const struct SiftAggSpec *spec)) sift_vtbl_f1_host_pg[38])
struct SiftSrcFoldArgs;
extern SiftF1UnitSink *sift_f1_cube_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx);
extern void sift_f1_cube_set_group(SiftF1UnitSink *sink, struct SiftAggGroup *g);
extern SiftF1UnitSink *sift_f1_ktab_begin(const struct SiftSrcFoldArgs *a, MemoryContext cx, SiftF1UnitSink *cube);
extern SiftF1UnitSink *sift_f1_dict_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
extern SiftF1UnitSink *sift_f1_range_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
extern void sift_f1_source_range(SiftAggSource *src, const SiftF1Range *range, const SiftF1UnitSink *cube);
extern SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan);
#define sift_f1_source_elems ((const SiftF1ElemBatch *const *(*)(SiftAggSource *src)) sift_vtbl_f1_host_pg[37])
typedef struct SiftF1Member SiftF1Member;
typedef struct SiftF1Elems SiftF1Elems;
typedef struct SiftF1TextTest
{
	int			leaf;
	const struct SiftTextQual *q;
	const void *dict;
	bool	   *pass;
} SiftF1TextTest;
#define SIFT_F1_MAX_TEXT_TESTS	8
typedef struct SiftF1SrcElems
{
	SiftF1Elems *elems;
	int			group;
	int			nchild;
	int			child[SIFT_F1_MAX_ELEM_COLS];
} SiftF1SrcElems;
typedef struct SiftF1Src
{
	SiftAggSource base;
	MemoryContext cx;
	MemoryContext unit_cx;		/* what one unit needs: the bits of its rows, reset when the next one starts */
	MemoryContext batch_cx;		/* the bytes of the long strings and the datums of one batch, reset when the next one starts */
	SiftF1Rel	rels;
	Snapshot	snap;
	SiftDeltaReader delta;
	const SiftF1ReaderOps *rd;
	void	   *src;
	uint64		units_read;		/* the units whose leaves the source decoded */
	uint64		units_search;	/* the units skipped unread: the bridge holds no TID of their rows */
	uint64		rows_bridge;	/* the rows of the units read that the bridge keeps */
	uint64		rows_read;		/* ... and their rows */
	uint64		rows_reread;	/* ... and the rows of the batches whose value of a JSON key or member the leaves could not hold, read again from the heap row */
	uint64		reread[SIFT_VEC_WORDS];	/* those rows of the batch in hand */
	SiftAggInput in;
	const SiftSrcLayout *lay;
	const SiftSrcLeaf *col_leaf[SIFT_AGG_MAX_COLS];
	int			col_read[SIFT_AGG_MAX_COLS];		/* of each column and boolean of the input, the entry of read_vec that holds its leaf */
	SiftF1Member *col_mem[SIFT_AGG_MAX_COLS];	/* of each column of the input that is the float8 of a member of a map of a document, its reader: the heap row gives the rows the leaves cannot hold */
	AttrNumber	mem_att[SIFT_AGG_MAX_COLS];
	uint8		jkind[SIFT_AGG_MAX_COLS];	/* of a column that is the leaf of a key of a document: SIFT_F1_JSON_VALUE, whose rows the leaf cannot hold are read from the heap row if the batch keeps them, SIFT_F1_JSON_TYPE, its JSON type, SIFT_F1_JSON_PRESENT, doc ? 'k', or SIFT_F1_JSON_HELD, the value the leaf holds (NULL where it could not) */
	const SiftSrcLeaf *jleaf[SIFT_AGG_MAX_COLS];
	uint64	   *unheld[SIFT_AGG_MAX_COLS];	/* the rows of the batch whose leaf could not hold the value */
	bool		has_unheld[SIFT_AGG_MAX_COLS];
	uint64	   *raises[SIFT_AGG_MAX_COLS];	/* of a JSON value column, the rows of the batch whose value the cast raises for (SiftAggBatch.raises) */
	bool		has_raises;
	uint8	   *jtag[SIFT_AGG_MAX_COLS];	/* the JSON type of each row of the unit (the index of json_types), or of a presence column 1 where the document has the key */
	bool		jrootless[SIFT_AGG_MAX_COLS];	/* SiftF1TypeTest.rootless of a presence column */
	int			ndocs;			/* the columns of the input that are a jsonb document, read from the heap row of each row the batch keeps */
	int			doc_col[SIFT_AGG_MAX_COLS];
	AttrNumber	doc_att[SIFT_AGG_MAX_COLS];
	const SiftSrcLeaf *mask_leaf[SIFT_AGG_MAX_MASKS];
	int			mask_read[SIFT_AGG_MAX_MASKS];
	int			nread;
	int			read_leaf[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1)];	/* the distinct leaves of a unit that are read: one read of a leaf is valid until the next of the same leaf */
	SiftSrcVec	read_vec[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1)];
	int			nelem;			/* the shredded arrays of the scan */
	SiftF1SrcElems elem[SIFT_F1_MAX_ELEM_ARRAYS];
	const SiftF1ElemBatch *elem_batch[SIFT_F1_MAX_ELEM_ARRAYS];
	SiftSrcUnit unit;
	bool		in_unit;
	bool		vet_unit;		/* the unit has rows on a heap page that is not all-visible: its rows end the batch, which checks the ones its quals keep (sift_f1_src_vet) */
	int			vet_from;		/* the first row of the batch that is of a unit to vet, the last unit of the batch; -1 when the batch has none */
	uint64	   *bits;			/* the rows of the unit the tombstones leave and nothing has been taken of */
	int			pos;
	SiftAggVexpr *quals;
	const SiftSrcPrune *prune;	/* what the quals and the scan say of the units, for every range the source begins */
	int			nprune;
	const void *view;			/* the directory view the reader was opened on (SiftF1Range.view) */
	const SiftTidBridge *bridge;
	const SiftTombLog *hot;		/* a sift_table with HOT chains: the bridge holds a row by the TID of its chain's root */
	const SiftF1UnitSink *cube;
	bool		tid_range;		/* SiftF1Scan.tid_range */
	uint64		tid_lo;
	uint64		tid_hi;
	int			ntypes;
	SiftF1TypeTest types[SIFT_F1_MAX_TYPE_TESTS];
	int			ntexts;
	SiftF1TextTest texts[SIFT_F1_MAX_TEXT_TESTS];
	int			score_col;		/* the column of the input that holds the scores of the bridge, -1 for none */
	uint64		kept[SIFT_VEC_WORDS];
	float4		score[SIFT_VEC_LEN];
	SiftVexprCtx *vctx;
	TupleTableSlot *fslot;
	EState	   *doc_estate;
	ExprState **doc_expr;
	IndexFetchTableData *index_fetch;	/* an index entry names the root of a chain of versions of the heap row; a sift_table row is its own */
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	void	   *data[SIFT_AGG_MAX_COLS];
	uint64	   *valid[SIFT_AGG_MAX_COLS];
	uint64	   *nan[SIFT_AGG_MAX_COLS];
	bool		has_nan[SIFT_AGG_MAX_COLS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	SiftVexprMaskIn masks[SIFT_AGG_MAX_MASKS];
	uint64	   *mbits[SIFT_AGG_MAX_MASKS];
	uint64	   *mvalid[SIFT_AGG_MAX_MASKS];
	uint64		mask[SIFT_VEC_WORDS];
	uint64		tag[SIFT_VEC_LEN];
	uint32		ords[SIFT_VEC_LEN];
	ItemPointerData tids[SIFT_VEC_LEN];
} SiftF1Src;
extern const SiftDeltaOps sift_f1_delta_ops;
extern void *sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range);
extern bool sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
extern bool sift_f1_src_fetch_row(SiftF1Src *s, uint64 tag);
extern void sift_f1_src_bridge_begin(SiftF1Src *s, const SiftTidBridge *bridge);
extern bool sift_f1_src_bridge_unit(SiftF1Src *s);
extern bool sift_f1_src_tid_narrow(SiftF1Src *s, SiftAggBatch *b);
extern const SiftFilter *sift_f1_src_tid_pages(SiftF1Src *s);
extern void sift_f1_src_fill_docs(SiftF1Src *s, const SiftAggBatch *b);
extern void sift_f1_src_put_f8_int(SiftF1Src *s, int i, int n, double f);
#define sift_f1_src_raise ((void (*)(SiftAggSource *base, int col, uint64 tag)) sift_vtbl_f1_host_pg[39])
extern void sift_f1_src_bind_tests(SiftF1Src *s, const SiftF1Scan *scan);
extern bool sift_f1_src_text_pass(SiftF1Src *s);
extern bool sift_f1_src_filter_types(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits);
extern bool sift_f1_src_filter_key(SiftF1Src *s, const SiftF1TypeTest *t, uint64 *bits);
extern void sift_f1_src_read_types(SiftF1Src *s, int i);
extern void sift_f1_src_put_num_match(SiftF1Src *s, int i, uint32 r, int n);
extern void sift_f1_src_read_presence(SiftF1Src *s, int i);
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#define MERGE_MAX_FANIN			64
extern int maint_merge_workers;
extern bool maint_after_build;
extern const SiftMaintOps maint_col_ops;
extern void	maint_vacuum_log(IndexVacuumInfo *info);
typedef struct DvSettle DvSettle;
extern DvSettle *sift_col_dv_settle_begin(Relation index);
extern bool sift_col_dv_settled(DvSettle *st, const SiftTomb *slots, uint32 n);
extern uint32 sift_col_dv_record_keys(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys);
extern void sift_col_dv_settle_end(DvSettle *st);
extern uint64 sift_col_dv_fold(Relation index, SiftTombLog *log, TransactionId horizon);
extern void	maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);
#endif /* SIFT_COL_F1_FFI_H */
