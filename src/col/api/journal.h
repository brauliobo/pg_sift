#ifndef SIFT_COL_JOURNAL_H
#define SIFT_COL_JOURNAL_H
#include "access/genam.h"
#include "executor/tuptable.h"
#include "nodes/pg_list.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "col/col.h"
#include "col/pg.h"
typedef enum SiftConnWhy
{
	SIFT_CONN_OK = 0,
	SIFT_CONN_NO_JOURNAL,		/* the parent index keeps no journal (no connection was made to it), or is not ready, or is a table that cannot be tracked */
	SIFT_CONN_NOT_COMPLETE,		/* the tombstone log is not complete for this snapshot: triggers, baseline, concurrent build, subscription target */
	SIFT_CONN_LINEAGE,			/* the parent index was rebuilt (REINDEX, TRUNCATE, a new file): the stamp names another journal */
	SIFT_CONN_TRIMMED,			/* records at or after the stamp's horizon were dropped (VACUUM, size cap, a log made complete again) */
	SIFT_CONN_SNAPSHOT,			/* the snapshot is not an MVCC one, or SERIALIZABLE, or a standby snapshot that cannot be compared with the stamp */
	SIFT_CONN_OLDER,			/* S.xmin < X: the snapshot may not see what the value was derived from */
	SIFT_CONN_AGED,				/* the stamp is too old to compare with a current transaction id (wrap-around guard) */
	SIFT_CONN_OVERFLOW			/* more changed keys than the caller's cap: no keys are returned */
} SiftConnWhy;
typedef struct SiftConnKeys
{
	int64	   *keys;
	bool	   *kept;			/* [n] every record of the key is of an update that wrote a new version of the same key (no delete, no key change): a row holds the key for every snapshot */
	bool	   *added;			/* [n] the last record of the key is of an entry inserted (changed_by with adds): the key probably has an entry now, which a read of a scope expects to patch */
	uint32		n;
	uint32		cap;
	uint64		nkept;			/* sift_conn_moved: the records of updates that kept their key, which it leaves out (each wrote an entry the insert horizon counts, for a key the index held) */
} SiftConnKeys;
extern void sift_conn_keys_free(SiftConnKeys *k);
typedef struct SiftConnSpec
{
	char	   *fk;				/* column of the child index that holds the parent key */
	char	   *parent_schema;	/* NULL: the schema of the child's table */
	char	   *parent_table;
	char	   *parent_key;
} SiftConnSpec;
typedef struct SiftConnSpecs
{
	int			n;
	bool		automatic;		/* the option is 'auto: ..': the connections were chosen from the foreign keys (sift_conn_auto) */
	SiftConnSpec *c[SIFT_CONN_MAX_CONNECTIONS];
} SiftConnSpecs;
extern AttrNumber sift_conn_index_column(Relation index, AttrNumber heap_att);
extern AttrNumber sift_conn_journal_tagatt(Relation index);
extern bool sift_conn_integer_type(Oid typid);
extern Oid	sift_conn_relation_oid(Oid index_table, const char *schema, const char *name, LOCKMODE lock, bool missing_ok);
typedef enum SiftJournalIdentityStatus
{
	SIFT_JID_OK = 0,
	SIFT_JID_NONE,
	SIFT_JID_NOT_INTEGER,
	SIFT_JID_AMBIGUOUS,
	SIFT_JID_CONFLICT
} SiftJournalIdentityStatus;
typedef struct SiftJournalIdentity
{
	SiftJournalIdentityStatus status;
	AttrNumber	attnum;
	Oid			unique_oid;
	AttrNumber	bound_attnum;
} SiftJournalIdentity;
extern SiftJournalIdentity sift_f2_journal_resolve(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header);
extern SiftJournalIdentity sift_f2_journal_bind_lock(Relation heap, Relation index, AttrNumber referenced_key, const char *context);
extern void sift_check_alter_table_deps(Node *parse, Oid named, LOCKMODE lock);
extern SiftConnSpecs *sift_conn_specs(Relation child_index);
extern void sift_conn_specs_free(SiftConnSpecs *all);
extern AttrNumber sift_conn_parent_key(Relation child_index, Oid parent);
extern char *sift_conn_text(const SiftConnSpec *s);
struct SiftDependEdge;
extern bool sift_conn_is_consumer_edge(const struct SiftDependEdge *e, Oid parent_heap);
extern List *sift_conn_children(Oid parent_index);
extern List *sift_conn_build_children(Relation heap, Relation index, Oid *origin_out);
extern void sift_conn_depend(Relation child_index, Relation parent_index);
extern void sift_conn_resolve(Relation child_heap, Relation child_index);
extern void sift_conn_auto(Relation child_heap, Relation child_index);
extern PGDLLIMPORT bool sift_col_auto_connect;
typedef struct SiftConnProbe SiftConnProbe;
typedef struct SiftKeyMap SiftKeyMap;
struct SiftCDict;
typedef struct SiftConnPred
{
	struct EState *estate;
	struct ExprState *qual;
} SiftConnPred;
extern void sift_conn_pred_begin(SiftConnPred *pr, Oid btree);
extern bool sift_conn_pred_test(const SiftConnPred *pr, TupleTableSlot *slot);
extern void sift_conn_pred_end(SiftConnPred *pr);
typedef struct SiftConnProbeScan
{
	Relation	heap,
				idx;
	SiftIxScan	ix;
} SiftConnProbeScan;
typedef bool (*SiftConnProbeFn) (void *arg, TupleTableSlot *slot);
extern SiftConnProbe *sift_conn_probe_begin_on(MemoryContext cx, Relation parent, Oid btree, AttrNumber key, Snapshot snap);
extern void sift_conn_probe_reads(SiftConnProbe *p, AttrNumber a, AttrNumber b);
extern void sift_conn_probe_codec(SiftConnProbe *p, SiftKeyMap *km);
extern void sift_conn_probe_open(SiftConnProbe *p, SiftConnProbeScan *s);
extern void sift_conn_probe_key(SiftConnProbe *p, SiftConnProbeScan *s, int64 key, SiftConnProbeFn each, void *arg);
extern void sift_conn_probe_keys(SiftConnProbe *p, SiftConnProbeScan *s, const int64 *keys, uint32 n, SiftConnProbeFn each, void *arg);
extern void sift_conn_probe_close(SiftConnProbeScan *s);
extern void sift_keymap_batch_codes(SiftKeyMap *m, const struct SiftCDict *dict, const int64 *key, const uint64 *nulls, uint32 nrows, bool intern, int64 *out);
extern bool sift_keymap_type(Oid typid);
extern const char *sift_keymap_column_refusal(Oid typid, Oid collation);
extern uint64 sift_member_hash(Oid typid, Datum d);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_member_hash_bits;
#endif
extern SiftKeyMap *sift_keymap_transient(Relation rel, AttrNumber att);
extern void sift_keymap_forget(SiftKeyMap *m);
extern SiftKeyMap *sift_keymap_open(Relation rel, AttrNumber att, bool write);
extern Oid	sift_keymap_collation(const SiftKeyMap *m);
extern Oid	sift_keymap_typid(const SiftKeyMap *m);
extern void sift_keymap_collect_begin(SiftKeyMap *m);
extern uint32 *sift_keymap_collect_end(SiftKeyMap *m, bool keep_codes);
extern void sift_keymap_hold(SiftKeyMap *m);
extern void sift_keymap_release(SiftKeyMap *m);
extern bool sift_keymap_code(SiftKeyMap *m, Datum d, int64 *code);
extern const char *sift_keymap_bytes(SiftKeyMap *m, int64 code, uint32 *len);
extern bool sift_keymap_find_bytes(SiftKeyMap *m, const char *s, uint32 len, int64 *code);
extern Datum sift_keymap_datum(SiftKeyMap *m, int64 code);
extern void sift_list_lookup_reset(Relation index, Datum before);
#endif
