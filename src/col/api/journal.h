#ifndef SIFT_COL_JOURNAL_H
#define SIFT_COL_JOURNAL_H

#include "access/genam.h"
#include "executor/tuptable.h"
#include "nodes/pg_list.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

#include "col/col.h"
#include "col/ixscan.h"

/* Why the parent cannot vouch (SIFT_CONN_OK: it can). EXPLAIN says it as "fallback: <why>" */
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
/* The distinct values of a[0..n), ascending: sorts in place and returns how many */
extern uint32 sift_conn_keys_sort_unique(int64 *a, uint32 n);

/* The changed keys of changed(S, X): sorted, unique, as int64 (the value of the parent key column widened) */
typedef struct SiftConnKeys
{
	int64	   *keys;
	bool	   *kept;			/* [n] every record of the key is of an update that wrote a new version of the same key (no delete, no key change): a row holds the key for every snapshot */
	bool	   *added;			/* [n] the last record of the key is of an entry inserted (changed_by with adds): the key probably has an entry now, which a read of a scope expects to patch */
	uint32		n;
	uint32		cap;
	uint64		nkept;			/* sift_conn_moved: the records of updates that kept their key, which it leaves out (each wrote an entry the insert horizon counts, for a key the index held) */
} SiftConnKeys;

/* Is key in the set (binary search) */
extern bool sift_conn_has(const SiftConnKeys *k, int64 key);
extern void sift_conn_keys_free(SiftConnKeys *k);

/* Short words for EXPLAIN and the tests */
extern const char *sift_conn_why_name(SiftConnWhy why);

/*
 * ---- the declaration: WITH (connect = 'fk -> [schema.]parent(key); fk2 -> parent2(key)') ----
 *
 * One connection for each column of the index that holds a parent key (the same parent twice through two columns is two connections); each has its own parent index and stamp, and
 * the journal of one parent that does not vouch leaves the others as they are.
 */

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

/* Parses the option text without the catalog (after an 'auto:'); NULL with *err set to what is wrong */
extern SiftConnSpecs *sift_conn_parse(const char *text, const char **err);
/* What the declarations of connect and scope (col/scope/scope.h) share: the name and blank readers of their grammar, the column of the index of a table column, the integer types, and the oid of a named table */
extern const char *sift_conn_skip_ws(const char *p);
extern const char *sift_conn_read_name(const char *p, char **out, const char **err);
extern const char *sift_conn_read_qualified(const char *p, char **schema, char **name, const char **err);
extern AttrNumber sift_conn_index_column(Relation index, AttrNumber heap_att);
/* The column the records of the journal of the index are tagged by (0: none) */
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

/* Binding-time Format 2 journal identity resolver (explicit -> referenced -> PK -> sole unique NOT NULL integer) */
extern SiftJournalIdentity sift_f2_journal_resolve(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header);
extern SiftJournalIdentity sift_f2_journal_bind_lock(Relation heap, Relation index, AttrNumber referenced_key, const char *context);
extern void sift_f2_journal_check_drop_notnull(Oid heap, AttrNumber att);
extern void sift_check_alter_table_deps(Node *parse, Oid named, LOCKMODE lock);
/* The connections a child index declares (ERROR for text that does not parse), NULL when it declares none */
extern SiftConnSpecs *sift_conn_specs(Relation child_index);
extern void sift_conn_specs_free(SiftConnSpecs *all);
extern AttrNumber sift_conn_parent_key(Relation child_index, Oid parent);
/* The text of one connection, as the option writes it */
extern char *sift_conn_text(const SiftConnSpec *s);
/* The indexes connected to or journaling from the parent index (sift_col, sift_scope, sift_preagg on other tables) */
struct SiftDependEdge;
extern bool sift_conn_is_consumer_edge(const struct SiftDependEdge *e, Oid parent_heap);
extern List *sift_conn_children(Oid parent_index);
extern List *sift_conn_build_children(Relation heap, Relation index, Oid *origin_out);
extern void sift_conn_depend(Relation child_index, Relation parent_index);
/* CREATE INDEX, REINDEX and ALTER INDEX of the child: connects to the parent indexes the option names, or removes the connections */
extern void sift_conn_resolve(Relation child_heap, Relation child_index);
/*
 * CREATE INDEX and REINDEX of a child index that has no connect option (or connect = 'auto'): connects it to the parents of its validated foreign keys when sift.col_auto_connect is
 * on, writing the choice into the option as 'auto: <connections>' (what pg_dump writes, so that a restore does not need the constraints) and saying it in a NOTICE.
 */
extern void sift_conn_auto(Relation child_heap, Relation child_index);
extern PGDLLIMPORT bool sift_col_auto_connect;
/* The btree probe of the keys of a batch (col/f1/conn/probe.c): the other way to know whether the parent has one visible row for a key */
typedef struct SiftConnProbe SiftConnProbe;
extern SiftConnProbe *sift_conn_probe_begin(MemoryContext cx, Relation parent, AttrNumber key, Snapshot snap);
extern void sift_conn_probe_batch(SiftConnProbe *p, const int64 *keys, const uint64 *nulls, uint32 nrows, bool *one);

typedef struct SiftKeyMap SiftKeyMap;
struct SiftCDict;

/* The code of the column of the row: its integer, or its code in km (a text, varchar or uuid column); false for a NULL */
extern bool sift_conn_slot_code(TupleTableSlot *slot, AttrNumber att, SiftKeyMap *km, int64 *k);
/* The predicate of a partial btree (InvalidOid, or a plain one: none), tested on the rows of its table: a row that fails it is no row of the btree */
typedef struct SiftConnPred
{
	struct EState *estate;
	struct ExprState *qual;
} SiftConnPred;
extern void sift_conn_pred_begin(SiftConnPred *pr, Oid btree);
extern bool sift_conn_pred_test(const SiftConnPred *pr, TupleTableSlot *slot);
extern void sift_conn_pred_end(SiftConnPred *pr);

/*
 * The probe of any btree by one of its columns: a scan opened for a run of keys, each key looked up with each(arg, slot) called for every visible row of the table it names (the scan
 * stops when it returns false). sift_conn_probe_begin_on names the btree and the probed column of the table (a pair index of a scope relation holds it first or second).
 */
typedef struct SiftConnProbeScan
{
	Relation	heap,
				idx;
	SiftIxScan	ix;
} SiftConnProbeScan;
typedef bool (*SiftConnProbeFn) (void *arg, TupleTableSlot *slot);
extern SiftConnProbe *sift_conn_probe_begin_on(MemoryContext cx, Relation parent, Oid btree, AttrNumber key, Snapshot snap);
/* each reads only the columns a and b of a row (0: none): a btree that can return them is read index only (col/ixscan.h); without it, each reads the whole row */
extern void sift_conn_probe_reads(SiftConnProbe *p, AttrNumber a, AttrNumber b);
/* The probed column is a text, varchar or uuid column: the keys the probe is given and the codes of its map */
extern void sift_conn_probe_codec(SiftConnProbe *p, SiftKeyMap *km);
extern void sift_conn_probe_open(SiftConnProbe *p, SiftConnProbeScan *s);
extern void sift_conn_probe_key(SiftConnProbe *p, SiftConnProbeScan *s, int64 key, SiftConnProbeFn each, void *arg);
/* ... all the n keys in one search of the index (an array key: a sift_col index reads its segments once for them, a btree is asked for each) */
extern void sift_conn_probe_keys(SiftConnProbe *p, SiftConnProbeScan *s, const int64 *keys, uint32 n, SiftConnProbeFn each, void *arg);
extern void sift_conn_probe_close(SiftConnProbeScan *s);

extern void sift_keymap_batch_codes(SiftKeyMap *m, const struct SiftCDict *dict, const int64 *key, const uint64 *nulls, uint32 nrows, bool intern, int64 *out);

/*
 * The code of a column that is not an integer (col/scope/keys.c): a text, varchar or uuid column of a scope relation reaches the machinery as the codes of the value store of the column.
 * sift_keymap_code gives the code of a value in the store; for a value it lacks, a writer interns it and a reader gives it a negative code of the map's own, which no stored unit has; the datum of a code
 * is a palloc'd value of the column's type.
 */
extern bool sift_keymap_type(Oid typid);
extern const char *sift_keymap_column_refusal(Oid typid, Oid collation);
extern bool sift_keymap_same_kind(Oid a, Oid b);
extern uint64 sift_member_hash(Oid typid, Datum d);
extern uint64 sift_member_hash_bytes(const char *s, uint32 len);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_member_hash_bits;
#endif
/* A map with no store, for the values of a column that are known by their codes for the length of the map (the members of a scope) */
extern SiftKeyMap *sift_keymap_transient(Relation rel, AttrNumber att);
extern uint32 sift_keymap_transient_n(const SiftKeyMap *m);
/* Drops the transient codes of a reader's map: a new run of the statement names its values anew */
extern void sift_keymap_forget(SiftKeyMap *m);
extern SiftKeyMap *sift_keymap_open(Relation rel, AttrNumber att, bool write);
extern Oid	sift_keymap_collation(const SiftKeyMap *m);
extern Oid	sift_keymap_typid(const SiftKeyMap *m);
extern void sift_keymap_collect_begin(SiftKeyMap *m);
extern uint32 *sift_keymap_collect_end(SiftKeyMap *m, bool keep_codes);
/* Keeps the store of the map open for a loop that asks for many codes (every hold is released) */
extern void sift_keymap_hold(SiftKeyMap *m);
extern void sift_keymap_release(SiftKeyMap *m);
extern bool sift_keymap_code(SiftKeyMap *m, Datum d, int64 *code);
/* The bytes of the value of a transient code (a map with no store), and the journal word of the value of any code */
extern const char *sift_keymap_bytes(SiftKeyMap *m, int64 code, uint32 *len);
extern uint64 sift_keymap_member_hash(SiftKeyMap *m, int64 code);
extern bool sift_keymap_find_bytes(SiftKeyMap *m, const char *s, uint32 len, int64 *code);
extern Datum sift_keymap_datum(SiftKeyMap *m, int64 code);

extern void sift_list_lookup_reset(Relation index, Datum before);

#endif
