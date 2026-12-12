/*
 * col/keystore/keystore.h - the scope key store of a column: the relation <table>_<column>_sift_values that holds the keys of a text, varchar or uuid scope
 * key (docs/COL-SCOPE.md "Key types") and gives each the code, an int8, by which the scope machinery names it. It has the table access method sift_values
 * (no rows: the pages are the store layout of core/f1/store/store.h) and depends on its table; the scope index that uses it depends on it.
 */
#ifndef SIFT_COL_KEYSTORE_H
#define SIFT_COL_KEYSTORE_H

#include "postgres.h"

#include "nodes/pg_list.h"
#include "storage/lockdefs.h"
#include "utils/relcache.h"

#include "col/codec/codec.h"

#define SIFT_KEYSTORE_AM_NAME		"sift_values"
#define SIFT_KEYSTORE_LABEL			"sift_values"
#define SIFT_KEYSTORE_META_FLAG		0x00040000	/* SiftMetaPageData.flags: this relation is a scope key store */
#define SIFT_KEYSTORE_MAX_CODES		(UINT64CONST(1) << 30)	/* keys of one store: a code is 32 bits (all ones: no code) and the table of a view holds two slots for each */

/* The store of the column of the table: found by its dependency on the table, else adopted by its name (a restored dump has no dependency), else made; the index depends on it */
/* Adds the store of the column of the table to the needs of an index, which sift_keystore_ensure_all ensures */
extern List *sift_keystore_need(List *needs, Relation heap, AttrNumber attno);
/* sift_keystore_ensure of each need once, in the order of the OIDs of the tables: two indexes that need the same stores lock their tables in one order, and do not deadlock */
extern void sift_keystore_ensure_all(List *needs, Relation index);
/* The store of the column, InvalidOid when there is none */
extern Oid	sift_keystore_find(Relation heap, AttrNumber attno);
/* Whether a relation is a scope key store */
extern bool sift_keystore_is_store(Oid relid);
/* Drops the stores of the table that no index depends on any more */
/* The owner of the stores of the table follows the table's */
extern void sift_keystore_follow_owner(Oid heapoid);
/* The stores of a table take the names its name and schema give them */
extern void sift_keystore_follow_names(Oid heapoid);

/* The hooks of src/core/ops.c: the library loads (the transaction callback that drops a store with its last index), an index is being dropped */
typedef struct SiftDropStats
{
	uint64		events;
	uint64		owners;
	uint64		deferred;
	uint64		unique_heaps;
	uint64		cleanups;
	uint64		runs;
	uint64		temp_read;
	uint64		temp_written;
	uint64		queued;
	uint64		peak_bytes;
} SiftDropStats;

extern SiftDropStats sift_drop_stats;
extern void sift_keystore_init(void);
extern void sift_keystore_note_drop(Oid heapoid);
extern bool sift_keystore_finish_drops(void);

extern void sift_keystore_finish_layout(Relation rel);

/*
 * The keys of a store (col/keystore/run.c). A store is opened with a lock for the length of the call that uses it; the view of its keys
 * is kept by the backend and read up to the newest run when it is asked for.
 */
typedef struct SiftKeyStore SiftKeyStore;
struct SiftCDict;

extern SiftKeyStore *sift_keystore_open(Oid store, LOCKMODE lock);
/* ... the runs of an epoch: a 5.x store reached the epoch of its compactions, a store 6.0 writes has epoch 0 */
extern SiftKeyStore *sift_keystore_open_epoch(Oid store, LOCKMODE lock, uint64 epoch);
extern void sift_keystore_close(SiftKeyStore *ks);
/* map[i] = the code in the store of the key i of the batch; the keys it has not got are appended as one run; returns how many were */
extern uint32 sift_keystore_intern(SiftKeyStore *ks, const struct SiftCDict *batch, const SiftCcPolicy *pol, uint32 *map);

/* The view up to the newest run (sift_keystore_find_code looks in the view as it was last refreshed: a reader refreshes once), and the code of a string in it, -1 when the store has none */
extern void sift_keystore_refresh(SiftKeyStore *ks);
extern int64 sift_keystore_find_code(SiftKeyStore *ks, const char *s, uint32 len);
/* Resolves the journal words[0..nwords) against the indexed store view in O(nwords); false if matches pass limit */
extern bool sift_keystore_word_codes(SiftKeyStore *ks, const int64 *words, uint32 nwords, int64 **out, uint32 *nout, uint32 *cap, bool *all_matched, uint32 limit);

/* The string of a code, after reading the runs again when the view has fewer codes; valid until the store is read again */
extern const char *sift_keystore_string(SiftKeyStore *ks, uint32 code, uint32 *len);

#endif
