#ifndef SIFT_COMPACT_H
#define SIFT_COMPACT_H

#include "core/host.h"
#include "col/f2/key/marks.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/manifest/manifest.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/runtime.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"

typedef enum SiftEpochKind
{
	SIFT_EPOCH_NONE = 0,
	SIFT_EPOCH_DAY,
	SIFT_EPOCH_WEEK,
	SIFT_EPOCH_MONTH,
	SIFT_EPOCH_QUARTER,
	SIFT_EPOCH_YEAR
} SiftEpochKind;

/*
 * Where a compaction cuts its rows along the time column of manifest slot:
 *   - epoch_kind != SIFT_EPOCH_NONE: N-epoch time_slice partitioning into deterministic epochs
 *     (SIFT_PART_FLAG_TIME_HOT for epochs reaching >= at, SIFT_PART_FLAG_TIME_COLD for older epochs).
 *   - epoch_kind == SIFT_EPOCH_NONE && at != PG_INT64_MIN: binary cut at `at` (hot/cold tier when
 *     tier == true, TTL cut without tier flags when tier == false).
 *   - epoch_kind == SIFT_EPOCH_NONE && at == PG_INT64_MIN: no time cut.
 */
typedef struct SiftCompactCut
{
	int			slot;
	int64		at;
	bool		tier;
	SiftEpochKind epoch_kind;
	uint32		epoch_mult;
	int64		time_unit;
} SiftCompactCut;

#define SIFT_COMPACT_HOT_CUT(hot_cut) \
	((SiftCompactCut) {.slot = 0, .at = (hot_cut), .tier = true, .epoch_kind = SIFT_EPOCH_NONE, .epoch_mult = 1, .time_unit = 0})

#define SIFT_EPOCH_NULL		PG_INT64_MIN
#define SIFT_EPOCH_NEG_INF	(PG_INT64_MIN + 1)
#define SIFT_EPOCH_POS_INF	PG_INT64_MAX

/* Parses time_slice option ('', 'off', 'day|week|month|quarter|year', or '<N> <unit>s'); returns NULL on success or error text. */
extern const char *sift_epoch_parse(const char *spec, SiftEpochKind *kind, uint32 *mult);

/* Deterministic epoch id for a non-NULL date/timestamp value in cut->time_unit units. */
extern int64 sift_epoch_of(const SiftCompactCut *cut, int64 val);

/* Epoch id for row r of rb (handles binary hot/cold, N-epoch, and NULLs). */
extern int64 sift_epoch_of_row(const SiftCompactCut *cut, const SiftPartSpec *spec, const SiftRowBuf *rb, int r);

/* Epoch id for a single granule from its time zone map; sets *ok = false if granule straddles epochs or mixes NULL/non-NULL. */
struct SiftZone;
extern int64 sift_epoch_of_granule(const SiftCompactCut *cut, const struct SiftZone *z, uint16 nrows, bool *ok);

/* True if every row of part p belongs to a single epoch (stored in *epoch_out); false if it straddles or bounds do not hold. */
extern bool sift_epoch_of_part(const SiftPartDesc *p, const SiftCompactCut *cut, bool bounds_hold, int64 *epoch_out);

/* True if epoch_id is strictly older than cut->at (cold tier). */

/* True if hot part p has aged past cut->at and should be rewritten/re-tiered to cold; bounds_hold: no column delta patches the time column of the cut (sift_epoch_bounds_hold) */
extern bool sift_epoch_part_aged(const SiftPartDesc *p, const SiftCompactCut *cut, bool bounds_hold);

/* The time bounds of the parts hold for the column of the cut: the column deltas of the partition (their SIFT_CDLA_DIRTY_TIME* flags) patch no value of it */
extern bool sift_epoch_bounds_hold(const SiftCompactCut *cut, uint16 dirty_time);

/* SIFT_PART_FLAG_TIME_HOT / _TIME_COLD / 0 for an output part of epoch_id. */
extern uint32 sift_epoch_part_flag(const SiftCompactCut *cut, int64 epoch_id);

/* Per-epoch output state for streaming compaction (compact.c). */
#define SIFT_EPOCH_JOIN_MAX 16

typedef struct SiftEpochSinkSlot
{
	int64		epoch_id;
	SiftRowBuf *rb;
	SiftPreaggShare *preagg;
	int			join_slots[SIFT_EPOCH_JOIN_MAX];
	int			join_count;
	uint64		join_bytes;
} SiftEpochSinkSlot;

typedef struct SiftEpochSink
{
	SiftEpochSinkSlot *items;
	int			nbuckets;
	int			cap;
	uint64		slack;
	MemoryContext cx;
	int		   *ht;
	int			ht_cap;
} SiftEpochSink;

typedef SiftRowBuf *(*SiftEpochNewRbFn)(void *ctx, const SiftPartSpec *spec);

extern void sift_epoch_sink_init(SiftEpochSink *es, MemoryContext cx, uint64 slack);
/* Splits sorted/clustered src rows by epoch into es when multiple epochs exist; returns false with *single_ep set if all rows share one epoch. */
extern bool sift_epoch_split_rb(const SiftCompactCut *cut, const SiftPartSpec *spec, SiftRowBuf *src, SiftEpochSink *es,
								SiftEpochNewRbFn new_rb, void *rb_ctx, int64 *single_ep);

/* Distinct output epochs for hybrid compaction (hybrid.c). */
typedef struct SiftHybEpochInfo
{
	int64		epoch_id;
	SiftRowBuf *rb;
	bool		has_pass;
	bool		has_rew;
	bool		cross_granule;
} SiftHybEpochInfo;

typedef struct SiftHybEpochs
{
	SiftHybEpochInfo *items;
	int			nbuckets;
	int			cap;
	int		   *ht;
	int			ht_cap;
} SiftHybEpochs;

extern void sift_hyb_epochs_init(SiftHybEpochs *he);
extern int	sift_hyb_epochs_find(const SiftHybEpochs *he, int64 epoch_id);
extern int	sift_hyb_epochs_ensure(SiftHybEpochs *he, int64 epoch_id);

/* The dead rows of a deletion vector as a bit for each row of the granules that have any (none for the others): what a compaction asks of a vector, in a twelfth of its bytes */
typedef uint64 **DeadBits;

/*
 * all: every row the vector names; settled: the rows whose deleter committed before the horizon, which the outputs drop; committed: those and the rows whose deleter committed after
 * it, which a join carries and a delete made meanwhile never names again
 */
typedef struct SiftCompactDead
{
	DeadBits all;
	DeadBits settled;
	DeadBits committed;
	FullTransactionId stripped;
	uint32 stream_len;
	bool unsettled;
} SiftCompactDead;

extern PGDLLIMPORT int sift_dead_rewrite_pct;

#ifdef SIFT_TESTING
/* Testing: the rows the next compaction deletes from its first input between its two steps, as a deleter that reaches the partition meanwhile does (0: none) */
extern PGDLLIMPORT int sift_test_compact_delete;
#endif

/* Parts of a level are merged into one of the next level when this many are there */
#define SIFT_COMPACT_FANOUT			4
/* A part above level 0 under this is a stray (a row an UPDATE moved in the key): the VACUUM of a table merges it with the last-level parts it overlaps */
#define SIFT_COMPACT_STRAY_BYTES	(SIFT_COMPACT_FLOOR_BYTES / 16)
#define SIFT_HYBRID_PART_MAX_BYTES		(UINT64_C(512) << 20)

/*
 * The parts of level 0 wait for this many of them or this many bytes before they are merged (a part written once is not rewritten at once), and no part is of a level above SIFT_MAX_PART_LEVEL.
 * Beside parts of a level above a few small ones are not worth a merge, which writes them again and the summaries that name them: they wait until they are a SIFT_COMPACT_L0_SHARE-th of those parts,
 * or until SIFT_COMPACT_L0_MAX of them are there.
 */
/* STOR[STOR-F2-01]: L0 fanout 6 and direct L1 from 1024 rows write each row once fewer (F5 WA, B/row) */
#define SIFT_COMPACT_L0_FANOUT		6
#define SIFT_COMPACT_L0_MAX			(4 * SIFT_COMPACT_L0_FANOUT)
#define SIFT_COMPACT_L1_MAX			3

typedef enum SiftCompactFailReason
{
	SIFT_COMPACT_FAIL_NONE = 0,
	SIFT_COMPACT_FAIL_LOCK_BUSY,
	SIFT_COMPACT_FAIL_UNSETTLED_DV
} SiftCompactFailReason;

typedef struct SiftCompactResult
{
	uint64		new_gen;		/* 0: no row was left, no part written */
	uint64		rows_in;
	uint64		rows_out;
	uint64		dead_dropped;
	uint64		aborted_dropped;
	uint64		frozen;
	FullTransactionId stripped;	/* the greatest transaction whose commit the compaction made invisible to the snapshots that precede it (a row frozen, a delete made plain): invalid when none */
	uint64		granules_copied;	/* the granules of the new part that are those of the parts it replaces, byte for byte */
	uint64		granules_written;	/* the granules of the new part */
	uint64		bytes_out;
	uint64		writer_bytes;	/* what the writer of a joined part held at most: the metadata of its sections and one granule, whatever the size of the part */
	uint64		dict_cols_remapped;	/* the string columns written as the codes of the input dictionaries sent into their merge, no string read */
	uint64		dict_codes_remapped;	/* the values of those columns */
	int			nparts_in;
	int			nparts_out;
	bool		promoted;
	SiftCompactFailReason fail_reason;
} SiftCompactResult;

/* Off, a compaction reads the strings of every column (what the tests compare the remapped codes with) */
extern PGDLLIMPORT bool sift_compact_dict_remap;

struct SiftLineageFoldBuf;
struct SiftExtVec;

/* The parts one compaction takes: of one level, all together, they become one part of the level above (unless keep_level stays at the input level) */
typedef struct SiftCompactGroup
{
	uint64	   *gens;
	uint64		output_bytes;
	int			n;
	bool		join;			/* the parts are joined as they are (sift_partition_join_cut_online), their rows not read */
	bool		drain_l1;
	bool		keep_level;		/* rewrite at the input level without promoting or pulling large L2 overlaps */
} SiftCompactGroup;

/* The parts of a partition whose dead rows are at least sift.dead_rewrite_pct of their rows: their generations, in the order of the list */
extern uint64 *sift_compact_candidates(const SiftPartDesc *parts, int nparts, int *n);

/*
 * What to compact, by level: every part of level 0 once SIFT_COMPACT_L0_FANOUT of them are there and are enough beside the parts above them (SIFT_COMPACT_L0_SHARE), or two once the
 * index is crowded with them (SiftCompactChain.l0_crowded); the parts of a level above once SIFT_COMPACT_FANOUT of them are there; the parts of a level that are under
 * SIFT_COMPACT_FLOOR_BYTES, when two are; the parts with sift.dead_rewrite_pct of dead rows; and the hot parts that aged past hot_cut (PG_INT64_MIN: none). The cold parts of a level are
 * planned apart from the others. A group holds at most budget bytes of parts (the smallest first).
 */
extern SiftCompactGroup *sift_compact_plan(const SiftPartDesc *parts, int nparts, uint64 budget, int64 hot_cut, int *ngroups);
extern SiftCompactGroup *sift_compact_plan_cut(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, int *ngroups);

/*
 * What the column-delta chain of the partition adds to the plan: the parts it has records for (fold_gens) are taken with the others of their level, and the time bounds of the parts do not hold
 * while it patches a time column (dirty_time, SIFT_CDLA_DIRTY_TIME0/1). The parts of the last level are not merged by count: a merge of them rewrites rows that are in place.
 */
typedef enum SiftCompactMode
{
	SIFT_COMPACT_FOREGROUND,
	SIFT_COMPACT_AUTOVACUUM,
	SIFT_COMPACT_LIGHT,
	SIFT_COMPACT_BACKGROUND
} SiftCompactMode;

typedef struct SiftCompactRanges SiftCompactRanges;

typedef struct SiftCompactPolicy
{
	int			l0_threshold;
	double		dead_scale;
} SiftCompactPolicy;

typedef struct SiftCompactChain
{
	SiftCompactPolicy policy;
	const uint64 *fold_gens;
	int			nfold;
	uint16		dirty_time;
	bool		l0_crowded;		/* this partition was selected to relieve relation-wide level-0 pressure */
	bool		defer_l2_tiered;
	bool		rewrite_dead;
	bool		keep_dead;		/* keep dead/aborted rows without physical excision (bgworker on indexed sift_table) */
	SiftCompactMode mode;
	SiftCompactRanges *ranges;
	Relation	rel;
	uint64		part_id;
} SiftCompactChain;

extern SiftCompactGroup *sift_compact_plan_chained_cut(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, const SiftCompactChain *chain, int *ngroups);

/* What the VACUUM of a table adds to the parts it chose itself (those with dead rows, old or of level 0): the small parts that are not frozen merged, the parts of a bulk insert re-tiered, the parts joined */
extern SiftCompactGroup *sift_compact_plan_rewrites_cut(const SiftPartDesc *parts, int nparts, const SiftPartDesc *before, int nbefore, uint64 budget, const SiftCompactCut *cut, int *ngroups);

/* Some key both parts may hold */
/* The size-ratio tiered selector of L2 parts (tiered.c) */
/*
 * What a host folds into the parts a compaction rewrites besides their rows: a table, the column deltas of the partition (table/f2/col_delta/ffi.h). The host installs it once; with none,
 * a compaction is what it was. A record may reach the partition while the outputs are written, so open serves every compaction, prepare reads the host's records again and commit, under the lock, the ones that came after.
 */
struct SiftGranuleColDigest;

typedef struct SiftCompactFold
{
	/* Before the rows are read: the fold of what the partition holds for the parts of gens (ascending), as of the horizon; parts are all the partition's */
	void	   *(*open) (Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, FullTransactionId horizon);
	/* The leaves whose values are folded in: read as strings, not as the codes of a merged dictionary */
	const bool *(*folded_leaves) (void *fold);
	uint64		(*folded_watermark) (void *fold);
	/* Of a part folds_part names: the digest of the cells its folded records leave (sift_col_delta_fold_idx_part_digest) */
	uint64		(*folded_part_digest) (void *fold, uint64 part_gen);
	bool		(*folded_granule_state) (void *fold, uint64 part_gen, uint32 granule_id,
										 uint64 *delta_cut, uint64 *hash_lo, uint64 *hash_hi,
										 struct SiftGranuleColDigest **cols_out, uint32 *ncols_out);
	bool		(*folds_part) (void *fold, uint64 part_gen);
	bool		(*folds_granule) (void *fold, uint64 part_gen, uint32 granule_id);
	/* Rows of a granule of the part from row0 on, as stored, with the folds written over them; the extents of the wide values they replace are added to *release */
	void		(*apply) (void *fold, uint64 part_gen, uint32 granule_id, uint32 row0, SiftRowBuf *rows, SiftExtent **release, int *nrelease);
	/* The addresses the n rows of a granule of the part have in the outputs: the address changes that apply folds, laid over the stored ones in tids */
	void		(*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n);
	/* With the outputs written, before the partition lock: what stays of the host's records as they are now is written, so that commit takes only the ones that come after */
	void		(*prepare) (void *fold, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *out, int nout);
	/*
	 * Under the partition lock, with the outputs written: what stays of the host's records goes with them into edit; *stripped is raised to the greatest writer folded, the pages of what it replaced
	 * join *release. false, with edit unchanged: two rows of the outputs have an address a record that stays names, so the record cannot tell which of them it is for; the horizon of a later
	 * compaction is past the writers of the records of the row the heap gave the address away from, and folds them.
	 */
	bool		(*commit) (void *fold, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, const SiftPartDesc *out, int nout, SiftManifestEdit *edit,
						   SiftExtent **release, int *nrelease, FullTransactionId *stripped);
	/* Release private chain blocks after publication or abandonment. */
	void		(*finish) (void *fold, bool published, uint32 holdoff);
} SiftCompactFold;

extern PGDLLIMPORT const SiftCompactFold *sift_compact_fold;

typedef enum SiftCompactAction
{
	SIFT_COMPACT_TRY_JOIN,
	SIFT_COMPACT_JOIN_ONLY,
	SIFT_COMPACT_DROP_DEAD
} SiftCompactAction;

/*
 * Compacts the parts of the given generations of the partition (at least one, each of a part of it, else an error); false (nothing changed) when a deletion in them is not settled
 * yet (it neither committed nor aborted before the horizon), which a later pass finds settled. With a time column in the spec and a hot_cut, the rows are written as a hot and a cold
 * part (one when only one side has rows).
 */
extern bool sift_partition_compact_opts(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec,
										SiftCompactCut cut, FullTransactionId horizon, SiftCompactAction action, bool keep_level, bool keep_dead, bool scoped, SiftCompactResult *res);

/* Packs the tiny parts of the index into shared pages (col/f2/pack.c); the parts moved */
extern int	sift_compact_pack_tails(Relation rel);

/* Test-only totals of the compactions and packs this backend made (compact/stats_test.c); nothing in a release build */
#ifdef SIFT_TESTING
extern void sift_compact_note(const SiftCompactResult *res, bool join_only, bool done);
extern void sift_compact_note_pack(int parts, int pages);
#define SIFT_COMPACT_NOTE(res, join_only, done)	sift_compact_note(res, join_only, done)
#define SIFT_COMPACT_NOTE_PACK(parts, n)	sift_compact_note_pack(parts, n)
#else
#define SIFT_COMPACT_NOTE(res, join_only, done)	((void) 0)
#define SIFT_COMPACT_NOTE_PACK(parts, n)	((void) 0)
#endif

#ifdef SIFT_TESTING
extern int sift_test_compact_parallel_workers;
#endif

#define SIFT_COMPACT_ADOPT_MAX	(INT_MAX / 2)

#ifdef SIFT_TESTING
/* Whether the deletes made meanwhile are this transaction's (a normal deleter) rather than settled ones */
extern bool sift_test_compact_delete_xid;
/* The first n rows of the input of generation gen deleted by a subtransaction that rolls back: a vector that names rows whose deleter aborted */
extern void sift_compact_test_delete_aborted(Relation rel, uint64 part_id, const uint8 *key_lo, uint64 gen, const SiftPartSpec *spec, int n);
#endif

struct SiftHybridIn;

typedef struct SiftCompactLineageHdr
{
	uint32		magic;
	uint16		version;
	uint16		reserved;
	uint32		flags;
	uint32		nsources;
	uint32		ngranules;
	uint32		ndicts;
	uint32		ncodes;
	uint32		pad;
	uint64		folded_att_bloom;
	uint64		folded_delta_gen;
	uint64		out_nrows;
} SiftCompactLineageHdr;

StaticAssertDecl(sizeof(SiftCompactLineageHdr) == 56, "SiftCompactLineageHdr must be 56 bytes");

typedef struct SiftCompactLineageSrc
{
	uint64		src_gen;
	uint64		dv_gen;
	uint64		live_rows;
	uint32		ndead;
	uint32		ngranules;
	uint32		flags;
	uint32		reserved;
} SiftCompactLineageSrc;

StaticAssertDecl(sizeof(SiftCompactLineageSrc) == 40, "SiftCompactLineageSrc must be 40 bytes");

typedef struct SiftCompactLineageGran
{
	uint32		src_idx;
	uint32		src_granule;
	uint32		flags;
	uint32		reserved;
} SiftCompactLineageGran;

StaticAssertDecl(sizeof(SiftCompactLineageGran) == 16, "SiftCompactLineageGran must be 16 bytes");

typedef struct SiftCompactLineageDict
{
	uint16		src_idx;
	uint16		leaf;
	uint32		ncodes;
	uint32		off;
	uint32		flags;
} SiftCompactLineageDict;

StaticAssertDecl(sizeof(SiftCompactLineageDict) == 16, "SiftCompactLineageDict must be 16 bytes");

struct SiftGranuleStateSec;

typedef struct SiftCompactLineageView
{
	SiftCompactLineageHdr hdr;
	const SiftCompactLineageSrc *sources;
	const SiftCompactLineageGran *grans;
	const SiftCompactLineageDict *dicts;
	const uint32 *codes;
	const uint64 *gran_att_bloom;				/* [hdr.ngranules] per-output-granule changed/folded attnum bloom (v2) */
	struct SiftGranuleStateSec *event_folded_gs;	/* per-granule folded col digests synthesized from v2 event (optional) */
	void	   *backing;
	bool		legacy_join;
} SiftCompactLineageView;

struct SiftDerivedLedger;
struct SiftHybridCtx;
struct SiftHybridOutGran;

struct SiftU64Set;

#endif	/* SIFT_COMPACT_H */
