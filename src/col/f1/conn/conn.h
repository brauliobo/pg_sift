#ifndef SIFT_COL_CONN_H
#define SIFT_COL_CONN_H
#include "access/genam.h"
#include "access/transam.h"
#include "executor/tuptable.h"
#include "nodes/pg_list.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "col/api/journal.h"
#include "col/f1/enc/enc.h"
#include "core/f1/tomb/tomb.h"
typedef struct SiftConnGen
{
	uint64		lineage;
	uint64		records;		/* journal and tombstone records appended so far */
	TransactionId trim;			/* first horizon the journal vouches for */
} SiftConnGen;
/*
 * The parent index gets its journal (a connection is being made to it): created under the lock that holds writers of the parent table out (the caller holds ShareLock
 * on the table: CREATE INDEX and REINDEX of the child do). Idempotent; the parent index must track a key column (sift_col_row_key_on) and be complete. Returns the
 * lineage. tag_att: the column of the relation whose values tag the records of a scope relation's journal (0: none), recorded when the journal is made here.
 */
extern uint64 sift_conn_enable(Relation parent_heap, Relation parent_index, bool read_after, AttrNumber tag_att);
extern void sift_conn_connect(Relation child_index, Relation parent_heap, Relation parent_index);
extern SiftConnWhy sift_conn_take(Relation parent_heap, Relation parent_index, Snapshot resolve, SiftConnStamp *stamp, SiftConnGen *gen);
extern uint64 sift_conn_inserted_rows(Relation parent_heap, Relation parent_index, const SiftConnStamp *stamp);
extern uint32 sift_conn_horizon(Relation parent_index);
extern SiftConnWhy sift_conn_changed(Relation parent_heap, Relation parent_index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out);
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
extern SiftConnTags *sift_conn_tags_lazy(AttrNumber att, void (*fill) (SiftConnTags *tags, void *arg), void *arg);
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
extern bool sift_conn_keyset_has_one(const SiftConnKeySet *set, int64 k);
extern bool sift_conn_slot_word(TupleTableSlot *slot, AttrNumber att, int64 *w);
typedef void (*SiftConnKeyFn) (void *arg, int64 k, int64 k2);
extern void sift_conn_scan_pairs(Relation rel, Oid pred_index, AttrNumber key, SiftKeyMap *km1, AttrNumber key2, SiftKeyMap *km2, Snapshot snap, SiftConnKeyFn f, void *arg);
#endif							/* SIFT_COL_CONN_H */
