#ifndef SIFT_HOST_PG_REQUESTS_H
#define SIFT_HOST_PG_REQUESTS_H

#include "postgres/ffi.h"
#include "postgres/pg_plan_calls.h"
#include "postgres/pg_storage.h"
#include "postgres/pg_exec_group.h"
#include "postgres/requests_expr.h"

/* === f2_test_requests.h === */

typedef struct F2tArgument
{
	void *fcinfo;
	int64 index;
	int64 nargs;
	uint64 datum;
	bool is_null;
} F2tArgument;
extern SiftStatus sift_f2t_argument(F2tArgument *c, SiftErrBuf *err);
typedef struct F2tTextArgument
{
	void *fcinfo;
	void *data;
	int64 index;
	uint64 length;
} F2tTextArgument;
extern SiftStatus sift_f2t_text_argument(F2tTextArgument *c, SiftErrBuf *err);
typedef struct F2tArrayArgument
{
	void *fcinfo;
	void *elements;
	int64 index;
	int64 text_array;
	uint64 count;
	bool has_nulls;
} F2tArrayArgument;
extern SiftStatus sift_f2t_array_argument(F2tArrayArgument *c, SiftErrBuf *err);
typedef struct F2tByteaDatum
{
	void *bytes;
	uint64 length_or_datum;
} F2tByteaDatum;
extern SiftStatus sift_f2t_bytea_datum(F2tByteaDatum *c, SiftErrBuf *err);
typedef struct F2tIntegerArray
{
	void *values;
	int64 count;
	uint64 datum;
} F2tIntegerArray;
extern SiftStatus sift_f2t_integer_array(F2tIntegerArray *c, SiftErrBuf *err);
typedef struct F2tRecordDatum
{
	void *fcinfo;
	void *values;
	void *nulls;
	uint64 datum;
} F2tRecordDatum;
extern SiftStatus sift_f2t_record_datum(F2tRecordDatum *c, SiftErrBuf *err);
typedef struct F2tBeginSet
{
	void *fcinfo;
	void *result;
} F2tBeginSet;
extern SiftStatus sift_f2t_begin_set(F2tBeginSet *c, SiftErrBuf *err);
typedef struct F2tAppendRow
{
	void *result;
	void *values;
	void *nulls;
} F2tAppendRow;
extern SiftStatus sift_f2t_append_row(F2tAppendRow *c, SiftErrBuf *err);
typedef struct F2tItemPointer
{
	uint64 tid;
} F2tItemPointer;
extern SiftStatus sift_f2t_item_pointer(F2tItemPointer *c, SiftErrBuf *err);
typedef struct F2tPayloadText
{
	void *bytes;
	uint64 length_or_datum;
	bool path;
	bool numeric;
} F2tPayloadText;
extern SiftStatus sift_f2t_payload_text(F2tPayloadText *c, SiftErrBuf *err);
typedef struct F2tSubtransaction
{
	void *relation;
	int64 kind;
	int64 mode;
	uint64 result;
	bool check;
} F2tSubtransaction;
extern SiftStatus sift_f2t_subtransaction(F2tSubtransaction *c, SiftErrBuf *err);
typedef struct F2tUsage
{
	int64 hits;
	int64 reads;
	int64 dirtied;
	int64 written;
	int64 temp_reads;
	int64 temp_writes;
	uint64 wal_bytes;
} F2tUsage;
extern SiftStatus sift_f2t_usage(F2tUsage *c, SiftErrBuf *err);
typedef struct F2tTransaction
{
	void *snapshot;
	void *context;
	int64 flags;
	uint64 xid;
	uint64 top_xid;
	uint64 next_xid;
	uint64 database;
	uint64 sub_xid;
} F2tTransaction;
extern SiftStatus sift_f2t_transaction(F2tTransaction *c, SiftErrBuf *err);
typedef struct F2tMemoryContext
{
	void *context;
	void *name;
	int64 action;
} F2tMemoryContext;
extern SiftStatus sift_f2t_memory_context(F2tMemoryContext *c, SiftErrBuf *err);
typedef struct F2tCString
{
	void *text;
	uint64 datum;
} F2tCString;
extern SiftStatus sift_f2t_c_string(F2tCString *c, SiftErrBuf *err);
typedef struct F2tOpenRelation
{
	void *relation;
	int64 lock;
	int64 kind;
	uint64 oid;
} F2tOpenRelation;
extern SiftStatus sift_f2t_open_relation(F2tOpenRelation *c, SiftErrBuf *err);
typedef struct F2tRelationInfo
{
	void *relation;
	void *locator;
	void *name;
	int64 kind;
	int64 major;
	uint64 oid;
	uint64 heap;
	uint64 blocks;
	uint64 database;
	uint64 lock_id;
	bool local;
	bool column_index;
	bool resolve_major;
} F2tRelationInfo;
extern SiftStatus sift_f2t_relation_info(F2tRelationInfo *c, SiftErrBuf *err);
typedef struct F2tBuffer
{
	void *relation;
	void *page;
	void *data;
	int64 mode;
	int64 lock;
	int64 buffer;
	uint64 block;
	uint64 used;
	bool seal;
	bool meta;
	bool wal;
	bool dirty;
} F2tBuffer;
extern SiftStatus sift_f2t_buffer(F2tBuffer *c, SiftErrBuf *err);
typedef struct F2tPageUpdate
{
	void *relation;
	void *log;
	void *page;
	void *data;
	int64 mode;
	int64 buffer;
	uint64 size;
	bool seal;
	bool meta;
} F2tPageUpdate;
extern SiftStatus sift_f2t_page_update(F2tPageUpdate *c, SiftErrBuf *err);
typedef struct F2tBulkWrite
{
	void *relation;
	void *extents;
	void *data;
	int64 count;
	uint64 generation;
	uint64 length;
} F2tBulkWrite;
extern SiftStatus sift_f2t_bulk_write(F2tBulkWrite *c, SiftErrBuf *err);
typedef struct F2tAbortStream
{
	void *relation;
	uint64 block;
	uint64 holdoff;
} F2tAbortStream;
extern SiftStatus sift_f2t_abort_stream(F2tAbortStream *c, SiftErrBuf *err);
typedef struct F2tLock
{
	void *relation;
	int64 action;
	int64 key;
	uint64 database;
	uint64 oid;
	uint64 block;
	bool held;
} F2tLock;
extern SiftStatus sift_f2t_lock(F2tLock *c, SiftErrBuf *err);
typedef struct F2tInsert
{
	void *index;
	void *heap;
	int64 value;
	bool unique;
} F2tInsert;
extern SiftStatus sift_f2t_insert(F2tInsert *c, SiftErrBuf *err);
typedef struct F2tCommitManifest
{
	void *relation;
	void *key;
	void *drop_gens;
	void *parts;
	void *release;
	void *scopes;
	int64 drop_count;
	int64 add_count;
	int64 release_count;
	int64 update_count;
	uint64 part_id;
	uint64 signature;
} F2tCommitManifest;
extern SiftStatus sift_f2t_commit_manifest(F2tCommitManifest *c, SiftErrBuf *err);
typedef struct F2tFindVersion
{
	void *relation;
	void *key;
	void *entry;
	uint64 part_id;
	uint64 version;
	bool found;
} F2tFindVersion;
extern SiftStatus sift_f2t_find_version(F2tFindVersion *c, SiftErrBuf *err);
typedef struct F2tBeginRead
{
	void *relation;
	void *reader;
	bool lock;
} F2tBeginRead;
extern SiftStatus sift_f2t_begin_read(F2tBeginRead *c, SiftErrBuf *err);
typedef struct F2tOpenSource
{
	void *entry;
	void *cursor;
} F2tOpenSource;
extern SiftStatus sift_f2t_open_source(F2tOpenSource *c, SiftErrBuf *err);
typedef struct F2tNextSource
{
	void *relation;
	void *entry;
	void *cursor;
	void *page;
	int64 depth;
	bool found;
} F2tNextSource;
extern SiftStatus sift_f2t_next_source(F2tNextSource *c, SiftErrBuf *err);
typedef struct F2tReleaseUnpublished
{
	void *relation;
	void *guard;
	int64 mode;
} F2tReleaseUnpublished;
extern SiftStatus sift_f2t_release_unpublished(F2tReleaseUnpublished *c, SiftErrBuf *err);
typedef struct F2tReclaimBatch
{
	void *relation;
} F2tReclaimBatch;
extern SiftStatus sift_f2t_reclaim_batch(F2tReclaimBatch *c, SiftErrBuf *err);
typedef struct F2tShareRoot
{
	void *relation;
	int64 buffer;
	uint64 holdoff;
	uint64 head;
} F2tShareRoot;
extern SiftStatus sift_f2t_share_root(F2tShareRoot *c, SiftErrBuf *err);
typedef struct F2tCatchRelease
{
	int64 buffer;
	uint64 holdoff;
} F2tCatchRelease;
extern SiftStatus sift_f2t_catch_release(F2tCatchRelease *c, SiftErrBuf *err);
typedef struct F2tMaintenance
{
	void *relation;
	int64 phase;
	bool progress;
	bool step;
} F2tMaintenance;
extern SiftStatus sift_f2t_maintenance(F2tMaintenance *c, SiftErrBuf *err);
typedef struct F2tCacheStats
{
	uint64 count;
	bool reset;
} F2tCacheStats;
extern SiftStatus sift_f2t_cache_stats(F2tCacheStats *c, SiftErrBuf *err);
typedef struct F2tTrySeal
{
	void *relation;
	void *part;
	uint64 flags;
	bool sealed;
} F2tTrySeal;
extern SiftStatus sift_f2t_try_seal(F2tTrySeal *c, SiftErrBuf *err);
typedef struct F2tOpenPreagg
{
	void *relation;
	void *part;
} F2tOpenPreagg;
extern SiftStatus sift_f2t_open_preagg(F2tOpenPreagg *c, SiftErrBuf *err);
typedef struct F2tVisibility
{
	void *relation;
	void *guard;
	void *visibility;
	uint64 generation;
	uint64 heap_pages_offset;
} F2tVisibility;
extern SiftStatus sift_f2t_visibility(F2tVisibility *c, SiftErrBuf *err);
typedef struct F2tStorage
{
	void *relation;
	void *store;
	void *schema;
	void *first;
	void *leaves;
	int64 kind;
} F2tStorage;
extern SiftStatus sift_f2t_storage(F2tStorage *c, SiftErrBuf *err);
typedef struct F2tScanPlan
{
	void *relation;
	void *plan;
} F2tScanPlan;
extern SiftStatus sift_f2t_scan_plan(F2tScanPlan *c, SiftErrBuf *err);
typedef struct F2tBeginPull
{
	void *relation;
	void *snapshot;
	void *spec;
	void *pull;
} F2tBeginPull;
extern SiftStatus sift_f2t_begin_pull(F2tBeginPull *c, SiftErrBuf *err);
typedef struct F2tNextPull
{
	void *pull;
	void *batch;
} F2tNextPull;
extern SiftStatus sift_f2t_next_pull(F2tNextPull *c, SiftErrBuf *err);
typedef struct F2tEndPull
{
	void *pull;
} F2tEndPull;
extern SiftStatus sift_f2t_end_pull(F2tEndPull *c, SiftErrBuf *err);
typedef struct F2tCardView
{
	void *view;
	uint64 oid;
	bool exact;
} F2tCardView;
extern SiftStatus sift_f2t_card_view(F2tCardView *c, SiftErrBuf *err);
typedef struct F2tPinWindow
{
	void *relation;
	void *snapshot;
	void *window;
	void *schema;
	void *predicates;
	int64 count;
} F2tPinWindow;
extern SiftStatus sift_f2t_pin_window(F2tPinWindow *c, SiftErrBuf *err);
typedef struct F2tTakeTable
{
	void *window;
	void *relation;
	void *schema;
	void *pin;
} F2tTakeTable;
extern SiftStatus sift_f2t_take_table(F2tTakeTable *c, SiftErrBuf *err);
typedef struct F2tWindowStats
{
	void *window;
	uint64 stats;
} F2tWindowStats;
extern SiftStatus sift_f2t_window_stats(F2tWindowStats *c, SiftErrBuf *err);
typedef struct F2tFeedWindow
{
	void *window;
	void *arena;
	void *selection;
	uint64 rows;
	uint64 count;
	bool found;
} F2tFeedWindow;
extern SiftStatus sift_f2t_feed_window(F2tFeedWindow *c, SiftErrBuf *err);
typedef struct F2tCreateArena
{
	void *context;
	void *arena;
	uint64 bytes;
} F2tCreateArena;
extern SiftStatus sift_f2t_create_arena(F2tCreateArena *c, SiftErrBuf *err);
typedef struct F2tUnpackGranule
{
	void *cube;
	void *data;
	void *buffer;
	uint64 size;
	uint64 count;
	bool valid;
} F2tUnpackGranule;
extern SiftStatus sift_f2t_unpack_granule(F2tUnpackGranule *c, SiftErrBuf *err);
typedef struct F2tReadLedger
{
	void *relation;
	void *meta;
	void *ledger;
} F2tReadLedger;
extern SiftStatus sift_f2t_read_ledger(F2tReadLedger *c, SiftErrBuf *err);
typedef struct F2tLedgerRecord
{
	void *ledger;
	void *record;
	int64 index;
} F2tLedgerRecord;
extern SiftStatus sift_f2t_ledger_record(F2tLedgerRecord *c, SiftErrBuf *err);
typedef struct F2tDerivedPart
{
	void *relation;
	uint64 part_id;
} F2tDerivedPart;
extern SiftStatus sift_f2t_derived_part(F2tDerivedPart *c, SiftErrBuf *err);
typedef struct F2tWriteLedger
{
	void *relation;
	void *before;
	void *after;
	void *guard;
} F2tWriteLedger;
extern SiftStatus sift_f2t_write_ledger(F2tWriteLedger *c, SiftErrBuf *err);

/* === bm25_pg_a.h (part 3) === */
typedef struct
{
	int64 action, argument, result;
	void *shared;
} Bm25PgRangeLock;
extern SiftStatus bm25_pg_range_lock(Bm25PgRangeLock *a, SiftErrBuf *err);
typedef struct
{
	bool ready;
	int64 start, end;
	void *shared;
} Bm25PgPublishRange;
extern SiftStatus bm25_pg_publish_range(Bm25PgPublishRange *a, SiftErrBuf *err);
typedef struct
{
	bool flag;
	int64 action, index, field, number;
	void *shared;
	void *data;
	void *output;
	uint64 value, size;
} Bm25PgRangeField;
extern SiftStatus bm25_pg_range_field(Bm25PgRangeField *a, SiftErrBuf *err);
typedef struct
{
	int64 action, worker;
	void *shared;
	void *leader;
	void *queue;
	void *process;
	void *segment;
	void *handle;
	uint64 size;
} Bm25PgAttachQueue;
extern SiftStatus bm25_pg_attach_queue(Bm25PgAttachQueue *a, SiftErrBuf *err);
typedef struct
{
	int64 flags, count, limit;
	void *node;
	void *estate;
	void *scan;
	void *context;
	void *index;
	void *heap;
	void *slot;
} Bm25PgInitScan;
extern SiftStatus bm25_pg_init_scan(Bm25PgInitScan *a, SiftErrBuf *err);
typedef struct
{
	bool flag;
	void *scan;
	void *node;
	void *context;
	void *temporary;
	void *index;
	void *heap;
	void *slot;
} Bm25PgInspectScan;
extern SiftStatus bm25_pg_inspect_scan(Bm25PgInspectScan *a, SiftErrBuf *err);

extern void bm25a_build_storage(const void *shared, BuildStorage *out);

extern SiftStatus bm25a_rs_own_try(MemoryContext cx, void *p, void (*d) (void *), void **o, SiftErrBuf *e);
extern SiftStatus bm25a_run_in_subxact_try(void (*cb) (void *), void *arg, bool *had_err, SiftErrBuf *e);
extern Oid bm25a_rel_must_exist(Oid r);
extern bool bm25a_relid_is_sift_table(Oid r);
#endif
