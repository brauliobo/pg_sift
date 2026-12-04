/*
 * col/f2/compact/epoch.h - N-epoch time_slice partitioning for Format 2.0 compaction and build:
 * parses time_slice reloption specs, maps timestamps/dates to deterministic calendar or interval
 * epochs, classifies parts/granules by epoch, and manages per-epoch output slots.
 */
#ifndef SIFT_COMPACT_EPOCH_H
#define SIFT_COMPACT_EPOCH_H

#include "core/host.h"

#include "col/f2/key/enc.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/manifest/manifest.h"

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

/* True when cut splits rows into multiple buckets (binary or N-epoch) on a valid time column in spec. */
extern bool sift_epoch_cut_splits(const SiftCompactCut *cut, const SiftPartSpec *spec);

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
extern bool sift_epoch_is_cold(const SiftCompactCut *cut, int64 epoch_id);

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
	SiftPreaggShare preagg;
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
extern int	sift_epoch_sink_find(const SiftEpochSink *es, int64 epoch_id);
extern int	sift_epoch_sink_ensure(SiftEpochSink *es, int64 epoch_id);
extern Size sift_epoch_sink_held(const SiftEpochSink *es);
extern int	sift_epoch_sink_largest(const SiftEpochSink *es);
/* Splits sorted/clustered src rows by epoch into es when multiple epochs exist; returns false with *single_ep set if all rows share one epoch. */
extern bool sift_epoch_split_rb(const SiftCompactCut *cut, const SiftPartSpec *spec, SiftRowBuf *src, SiftEpochSink *es,
								SiftEpochNewRbFn new_rb, void *rb_ctx, int64 *single_ep);

/* Per-epoch dirty key bounds for hybrid classification (hybrid.c). */
typedef struct SiftHybDirtyEntry
{
	int64		epoch_id;
	uint8		hi[SIFT_KEY_BYTES_MAX];
} SiftHybDirtyEntry;

typedef struct SiftHybDirtyMap
{
	bool		has_mixed;
	uint8		mixed_hi[SIFT_KEY_BYTES_MAX];
	SiftHybDirtyEntry *items;
	int			nbuckets;
	int			cap;
	int		   *ht;
	int			ht_cap;
} SiftHybDirtyMap;

extern void sift_hyb_dirty_reset(SiftHybDirtyMap *dm);
extern void sift_hyb_dirty_add(SiftHybDirtyMap *dm, bool epoch_known, int64 epoch_id, const uint8 *hi, uint8 kb);
extern bool sift_hyb_dirty_overlaps(const SiftHybDirtyMap *dm, int64 epoch_id, const uint8 *lo, uint8 kb);

/* Distinct output epochs for hybrid compaction (hybrid.c). */
typedef struct SiftHybEpochInfo
{
	int64		epoch_id;
	SiftRowBuf *rb;
	bool		has_pass;
	bool		has_rew;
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

#endif							/* SIFT_COMPACT_EPOCH_H */
