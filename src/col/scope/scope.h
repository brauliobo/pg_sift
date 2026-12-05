/*
 * col/scope/scope.h - scope indexes: a sift_col index on a fact table whose rows are also cut by a key the row reaches through a scope relation, a table of (member, scope)
 * pairs ("the entities a tenant sees"). WITH (scope = 'key_name: fk -> relation(member, scope_key)') declares one; opt-in, column format minor 45.
 *
 * Layout: the entity segments are as ever. For each scope the index also holds scope segments: key-cut segments (flag SIFT_SEG_SCOPE) whose rows are the fact
 * rows replicated once per scope key of their fk, cut by (scope key, time), each entry with the heap address of its fact row. The derived leaf "<key_name>#scope"
 * (SIFT_COLD_SCOPE) holds the scope key; it is NULL in an entity segment. A read of one scope key reads the scope units of that key (not the table), less the
 * rows of the members that changed in the scope relation since the stamp, which it reads through the entity path. The rule is the one of col/f1/conn/conn.h.
 */
#ifndef SIFT_COL_SCOPE_H
#define SIFT_COL_SCOPE_H

#include <math.h>

#include "utils/rel.h"
#include "utils/snapshot.h"

#include "col/col.h"
#include "col/api/journal.h"

#ifdef SIFT_TESTING
/* gates of sift.test_phase_gate of a build of either format that are no progress phase: before the locks of the end of the build are taken (the journal a concurrent build makes), before
 * the stamp of the scopes of a concurrent build, in the validation of the journal it made, and when it has locked the relation of a journal it makes */
#define SIFT_COL_GATE_TAIL		4
#define SIFT_COL_GATE_FILL		5
#define SIFT_COL_GATE_JOURNAL	6
#define SIFT_COL_GATE_JOURNAL_LOCK	20	/* a journal a build makes: its relation is locked, the index not made */
#define SIFT_COL_GATE_KEYSTORE_LOCK	22	/* a key store a scope needs: its table is locked to the end of the transaction */
extern void sift_test_phase_wait(int phase);
#endif

/* A relation of a declaration and the two columns it names: (member, scope key) for the pairs, (via, scope key) for the joined path, (via, member) for the via relation */
typedef struct SiftScopeRel
{
	char	   *schema;				/* NULL: the schema of the fact table */
	char	   *name;
	char	   *a;
	char	   *b;
	char	   *index_name;			/* using name: the btree of the relation that defines its rows, NULL: chosen by the rule (sift_scope_resolve) */
} SiftScopeRel;

typedef struct SiftScopeSpec
{
	char	   *key_name;			/* the name of the derived leaf, "<key_name>#scope" */
	char	   *fk;					/* column of the fact index that holds the member key */
	SiftScopeRel rel;				/* the pairs (member, scope_key) */
	SiftScopeRel *joined;			/* two-hop: | rel2(via, scope_key) via vrel(via, member): the pairs are those of rel and, for each row of rel2, the members of vrel with its via */
	SiftScopeRel *via;				/* ... vrel; both NULL for a scope of one path */
	List	   *cols;				/* cols(a, b, c): the columns of the index its scope segments keep (with the member key and the time column of the cut); NIL: all of them */
	double		max_multiplicity;	/* max_multiplicity(n): the most entries a row the scope accepts, recorded by CREATE INDEX from sift.scope_max_multiplicity when the declaration states none; 0: not stated yet */
	char	   *text;				/* the declaration of this scope as written, without the separator */
} SiftScopeSpec;

typedef struct SiftScopeSpecs
{
	int			n;
	SiftScopeSpec *s[SIFT_SCOPE_MAX];
} SiftScopeSpecs;

/* Parses the option text without the catalog; NULL with *err set to what is wrong */
extern SiftScopeSpecs *sift_scope_parse(const char *text, const char **err);
extern const char *sift_table_scope_option(Relation rel);
/* The scopes an index declares, or a sift_table (its option scope as its store holds it): ERROR for text that does not parse, NULL when it declares none */
extern SiftScopeSpecs *sift_scope_specs(Relation index);
/* The table the scopes are over: the heap of a sift_col index, a sift_table itself. A sift_table records no btree of its pairs: sift_scope_relation_index answers the plain unique one of the rule, InvalidOid with nothing open when there is none */
extern Oid	sift_scope_fact_oid(Relation owner);
/*
 * The leaves a scope index adds after its own and the connection leaves: one "<key_name>#scope" per scope. Appended to defs from n; returns the new count, leaf[] the leaf of each scope,
 * kept[s][leaf]: the leaves the scope segments of scope s store values of (the others are empty in them: no chunk, no directory, no summary)
 */
extern int	sift_scope_leaves(Relation index, SiftColDef *defs, int n, int max, int *leaf, int *nscope, bool (*kept)[SIFT_COL_MAX_COLS]);
/* The leaf the units of a scope are cut by after its key: the first date, timestamp or timestamptz column of the index, -1 when there is none */
extern int	sift_scope_time_leaf(const SiftColDef *defs, int n);
/* The checks of a declared scope's relation (ERROR with a hint when it does not qualify); left open in *rel, AccessShare */
extern void sift_scope_relation(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key);
/* ... and the btree on (member, scope_key) that defines its pairs: the one the index records (a dependency written by CREATE INDEX and REINDEX), never chosen again by a read */
extern Oid	sift_scope_relation_index(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key);
/* ... and those of the joined path and of the members of its via column of a scope of two paths (hop 1, 2): their columns (via, scope key) and (via, member) and their recorded btrees */
extern Oid	sift_scope_hop_index(Relation heap, Relation index, const SiftScopeSpec *s, int hop, Relation *rel, AttrNumber *a, AttrNumber *b);
/* How a relation of pairs without a journal gets one: made by a plain CREATE INDEX (holds the writers of the pairs for its build), left for later (a concurrent build before its end), or made empty and valid only after its validation pass */
typedef enum SiftJournalMake
{
	SIFT_JOURNAL_PLAIN,
	SIFT_JOURNAL_DEFER,
	SIFT_JOURNAL_EMPTY
} SiftJournalMake;
/*
 * CREATE INDEX, REINDEX (sticky false: chooses the btree by the rule and records it) and ALTER INDEX (sticky true: leaves the recorded one): resolves the declaration, writes the dependency, or removes it.
 * A relation of pairs without a journal index gets one
 */
extern void sift_scope_resolve(Relation heap, Relation index, bool sticky, SiftJournalMake make);
/* The scope key stores of the member and the scope key of a scope that are text or uuid columns (the codes of their values) added to the needs of sift_keystore_ensure_all: the index depends on them */
extern List *sift_scope_keystore_needs(List *keys, Relation rel, AttrNumber member, AttrNumber key);
/* Ensures the scope key stores of the text and uuid members and scope keys of the scopes of the index, in the order of sift_keystore_ensure_all */
extern void sift_scope_keystores(Relation heap, Relation index);
/* After ALTER INDEX of any option of a sift_col index: resolves again, so that scope = 'off' or RESET (scope) of an index with no segment removes the dependency */
extern void sift_scope_alter(Relation heap, Relation index);
/* col/scope/guard.c: what the declaration needs of its relations and journals, said when the index is made or altered */
/* The sift_col indexes with a scope that depend on the index (they took it for the journal or the btree of a relation of their scopes) */
extern List *sift_scope_users(Oid index);
/* Is the sift_col index a journal of a scope (it tracks the addresses of the rows, where the parent index of a connection tracks a key column) */
extern bool sift_scope_is_journal(Oid index);
/* col/scope/make.c: the journal index of a relation of pairs that has none, made by CREATE INDEX of the scope index (named by the rule, owned by the table's owner, marked by its comment); dropped with the last scope index that uses it */
extern Oid	sift_scope_journal_make(const SiftScopeSpec *s, Relation rel, int hop, AttrNumber member, AttrNumber key, Oid btree, SiftJournalMake make);
/* The build of the journal that a concurrent build makes reads no row: the rows come in the validation pass (sift_scope_journals_validate) */
extern bool sift_col_journal_empty;
/* Set while validate_index fills such a journal: the pairs it adds were written before the journal began, so it keeps no record of them (the records are those of the writers since) */
extern bool sift_col_journal_validating;
/* The validation pass of a concurrent build: the journals the build made empty are filled from the heap under ShareUpdateExclusiveLock, then made valid, as validate_index does for a CREATE INDEX CONCURRENTLY */
extern void sift_scope_journals_validate(void);
extern bool sift_scope_journal_pending(Oid index);
/* Did CREATE INDEX of a scope index make this journal index: a key log that is no column source of an aggregate */
extern bool sift_scope_journal_managed(Oid index);
extern void sift_scope_journal_drop_unused(void);
extern void sift_scope_notice_relation(const char *key_name, const char *name, Relation rel);
extern void sift_scope_journal_alter(Relation index);
extern void sift_scope_stamp_concurrent(Relation index);
/* The scope of the index from its column fk to the relation's columns: its ordinal, the leaf of its derived key and the btree; -1 when the index declares no such scope */
extern int	sift_scope_find(Relation heap, Relation index, AttrNumber fk, Oid rel, AttrNumber member, AttrNumber scope_key, int *leaf, Oid *btree);

/*
 * What the planner needs to prove that a query asks for the pairs of a scope (docs/COL-SCOPE.md): the paths that give pairs. A leg is the rows of rel that satisfy pred, the btree
 * that defines them (recorded when the scope segments were written); pred is the predicate of that btree as an implicit-AND list over Vars of varno 1 (NIL: every row).
 * The pairs of a scope are the distinct (member, key) of its legs.
 */
typedef struct SiftScopeLeg
{
	Oid			rel;
	AttrNumber	member;
	AttrNumber	key;
	Oid			btree;
	List	   *pred;
	/* a joined leg (via_rel valid): member is the column that joins via_rel by via_join, via_member the member key of via_rel; the pairs are (via_member, key) of the rows that join */
	Oid			via_rel;
	AttrNumber	via_join;
	AttrNumber	via_member;
	Oid			via_btree;
	List	   *via_pred;
} SiftScopeLeg;
/* Are the pairs of the scope (of one path) a multiset: its recorded btree is not unique (or none is recorded), so a join counts a fact once for each row of a pair */
extern bool sift_scope_pairs_multiset(Relation index, const SiftScopeSpec *s);
/* The legs of scope ordinal scope of the index: 1 (the pairs relation) or 2 (the pairs relation and the joined path); returns their number */
extern int	sift_scope_legs(Relation index, int scope, SiftScopeLeg legs[2]);
/* The same, found in the catalogs (not kept) */
extern int	sift_scope_legs_find(Relation index, int scope, SiftScopeLeg legs[2]);

/* The cut of the units of the segments of a scope: cut[] (SIFT_COL_CUT_MAX leaves) gets its derived key and the time column of the index if it has one; returns their number */
struct SiftColRel;
extern int	sift_scope_cut(const struct SiftColRel *r, int scope, int *cut);

/*
 * The journal of the scope relation (col/scope/journal.c, INTERFACE.md section 5): a sift_col index of the relation with track_changes = 'ctid' whose first column is the member key and
 * that holds the scope key (the journal index; the lowest oid that qualifies). Its tombstone log keeps a KEYCHG record for the member of every pair an UPDATE, DELETE or key change ended
 * and a KEYADD record for the member of every pair inserted; the rule that reads them is the one of the connections (col/f1/conn/conn.h, docs/COL-CONNECT.md). The scope is the ordinal of the
 * scope in the declaration of the fact index; a scope whose relation has no journal index vouches for nothing (SIFT_CONN_NO_JOURNAL).
 *
 * A scope of two paths depends on three journals, each with a stamp of its own (column format minor 49): J1, the pairs relation keyed by its member; J2, the joined relation keyed by its via
 * column (the groups whose keys changed); J3, the via relation keyed by its member column (the members whose groups changed). The members whose pairs changed are those of J1 and J3 and the
 * members of every group of J2, read from the recorded btree of the via relation under the reader's snapshot. The stamps of a scope are an array of its journals (sift_scope_njournals).
 */
#define sift_scope_njournals(s) ((s)->joined != NULL ? SIFT_SCOPE_JOURNALS : 1)
/* The journal index of the relation for the pairs defined by pair_btree: a plain index, or one whose predicate the predicate of pair_btree implies (every pair is in it); InvalidOid when it has none */
extern List *sift_scope_index_predicate(Oid indexoid);
extern Oid	sift_scope_journal_index(Relation rel, AttrNumber member, AttrNumber scope_key, Oid pair_btree);
/* ... and the one whose leaves list exactly the pairs, InvalidOid when there is none */
extern Oid	sift_scope_pairs_journal(Relation rel, AttrNumber member, AttrNumber scope_key, Oid pair_btree);
/* ... of relation hop of the declaration (0 the pairs relation, 1 the joined one, 2 the via one) with the columns (a, b) it names and the btree that defines its rows: the journaled column is a, and b for the via relation (its member) */
extern Oid	sift_scope_hop_journal(Relation rel, int hop, AttrNumber a, AttrNumber b, Oid btree);
/* The column the first scope of owner that journals heap by the first column of the journal index tags its records by (0: none): a journal made anew keeps it. Catalogs only, no lock */
extern AttrNumber sift_scope_journal_tagatt(Oid owner, Relation heap, Relation index);
extern bool sift_scope_has_journal(Relation index, int scope);
/* Does the index declare a scope of two paths (column format minor 49) */
extern bool sift_scope_two_paths(Relation index);
/* Does the index declare a scope whose key or member is a text, varchar or uuid column (column format minor 50) */
extern bool sift_scope_coded(Relation index);
extern bool sift_scope_member_text(Relation index, int scope);
/* Does the index declare a scope keyed by a date, timestamp or timestamptz column: only format major 2 holds it */
extern bool sift_scope_stamp_key(Relation index);
extern bool sift_scope_stamp_key_of(Relation index, int ord);
/*
 * The journals of the scopes of the index, made with the writers of the scope relations held out to the end of the statement. read_after: the build reads the relations under snapshots it takes
 * after this call, so that it stamps the segments with the journal it makes here (else the first scope index of a relation says "unfilled" until a REINDEX)
 */
extern void sift_scope_start(Relation heap, Relation index, bool read_after);
/* The stamps of the journals of the scope at snap (the journals of the scope, SIFT_SCOPE_JOURNALS at most): fill, promotion and merge take them before they read the relations (lineage 0 and the reason when a journal cannot vouch) */
extern SiftConnWhy sift_scope_take(Relation index, int scope, Snapshot snap, SiftConnStamp *stamp);
/* May a derivation stamped so be read by snap: every journal vouches for its stamp */
extern SiftConnWhy sift_scope_vouch(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap);
/*
 * The members whose pairs changed in (X, S], ended or inserted: sorted, unique, at most cap (SIFT_CONN_OVERFLOW), the keys palloc'd in the current context (sift_conn_keys_free). Of two paths: those of
 * the journals of the pairs relation and of the via relation and the members of every group of the joined relation's journal that the via relation lists under snap. keys: only the changes of the
 * pairs of those scope keys (ascending, distinct; NULL: any key): a journal made for the scope key column tags its records with the key of their pair, and the pairs of the other keys change no unit of these.
 */
extern SiftConnWhy sift_scope_changed(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *out);

/*
 * Refresh: is a scope segment of the index worth a rewrite for what its stamps say (sift_conn_stale for the scopes)? NULL from begin: the index declares no scope. The reason in
 * sift.col_maintenance_due is "stale scope".
 */
typedef struct SiftScopeStale SiftScopeStale;
extern SiftScopeStale *sift_scope_stale_begin(Relation index, MemoryContext mcxt);
struct SiftColSegment;
extern bool sift_scope_stale(SiftScopeStale *st, const struct SiftColSegment *seg);
/* ... of the floor of the stamps of the index, whatever its segments (a promotion that wrote none, an index with no scope segment): a refill makes it again */
extern bool sift_scope_floor_stale(SiftScopeStale *st);
/* What the reads paid for the changed pairs of the index and half of the refresh price: the rule of `stale scope` is paid >= half */
extern void sift_scope_refresh_balance(SiftScopeStale *st, uint64 *paid, double *half);
/* ... and the half alone, from a directory the caller read */
struct SiftDirSnapshot;
extern double sift_scope_refresh_half(Relation index, const struct SiftDirSnapshot *dir);
extern void sift_scope_stale_end(SiftScopeStale *st);

/*
 * The fill: the writer of a build, promotion or merge expands each batch of fact rows by the scope keys of their fk under one stamp of the scope relation (col/f1/scope/fill.c).
 * expand: for the nrows of the batch, the number of scope entries of each row (out_n[row]); the pairs are then taken in order by scope_fill_keys (n entries, row[i], key[i]).
 */
struct SiftScopeFill;
extern struct SiftScopeFill *sift_scope_fill_begin(Relation index, MemoryContext mcxt, uint64 rows);
extern void sift_scope_fill_end(struct SiftScopeFill *f);
/* A fill that expands nothing and gives the scopes of the index the stamps it is told (the writers of a merge); sift_scope_stamp_older: the stamp of a merge of segments stamped a and b */
extern struct SiftScopeFill *sift_scope_fill_carry(Relation index, MemoryContext mcxt, const SiftConnStamp (*stamp)[SIFT_SCOPE_JOURNALS]);
extern SiftConnStamp sift_scope_stamp_older(SiftConnStamp a, SiftConnStamp b);
/* The leaf of the fact index that holds the member key of the scope */
extern int	sift_scope_fill_fk_leaf(const struct SiftScopeFill *f, int scope);
/* The fill the writers of segments of the index are given: its stamps are those of the connections (conn, nconn of them: NULL and 0 for none, whose fill it also fills and ends) and then those of the scopes */
struct SiftColFill;
extern struct SiftColFill *sift_scope_fill_hook(struct SiftScopeFill *f, struct SiftColFill *conn, int nconn);
/* The scope entries of the first nrows fk values (nulls: bit set = NULL): fills row[] (index of the fact row in the batch) and key[] with the pairs, returns their number; *cap is grown through repalloc */
extern int64 sift_scope_fill_member(struct SiftScopeFill *f, int scope, Oid type, Datum d);
extern const int64 *sift_scope_fill_members(struct SiftScopeFill *f, int scope, const struct SiftColBatch *b);
extern uint32 sift_scope_fill_expand(struct SiftScopeFill *f, int scope, const int64 *fk, const uint64 *nulls, uint32 nrows, uint32 **row, int64 **key, uint32 *cap);

/*
 * The floor of the stamps of the index (col/f1/scope/floor.c): the oldest journal positions its scope entries, and the rows that have none, are exact as of, kept in the metapage so that it does not
 * depend on a scope segment existing. SiftScopeStamps: the stamps of a fill, for each scope its journals' (nj of them).
 */
typedef struct SiftScopeStamps
{
	int			n;
	int			nj[SIFT_SCOPE_MAX];
	SiftConnStamp stamp[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
} SiftScopeStamps;
extern void sift_scope_fill_stamps(const struct SiftScopeFill *f, SiftScopeStamps *out);
/* The floor of scope in the metapage of a directory read (lineage 0: not filled) */
extern void sift_scope_floor_get(const struct SiftMetaPageData *meta, int scope, SiftConnStamp *out);
/* A segment written under mine is about to be published (a promotion): the floor goes down to them, or is set when the index has no entity segment */
extern void sift_scope_floor_lower(Relation index, const SiftScopeStamps *mine);
/* In the switch of the directory of a refill that read the entity segments ents and wrote every scope segment under mine */
struct SiftDirectoryData;
extern void sift_scope_floor_raise(struct SiftMetaPageData *meta, const struct SiftDirectoryData *dir, const SiftScopeStamps *mine, const uint64 *ents, int nents);
/* The end of a build: the oldest stamp of the segments it wrote (that of a fill now for none) */
extern void sift_scope_floor_after_build(Relation index);

/*
 * The reader (col/f1/scan/scope.c): what a scan that has a scope conjunct of nkeys keys of the scope key_name reads. A row of the scope units of the keys counts when its member
 * is not in except (the members whose pairs changed since the stamp): the source leaves their stored entries out (sift_col_scope_except). The rows no scope entry describes are the delta:
 * those of the write buffers and the live rows of the entity segments of the members of patch (those of except that have a pair with a key now, read by member key), each read once
 * for each of its member's pairs with a key under the statement's snapshot (sift_col_scope_delta). With once and several keys,
 * the row of a member that has a pair with several of the keys counts in the units of the least of them only: drop[i] lists, for the key drop[i].key, the members whose rows
 * of that key's units are not counted, and the delta copies a row for the least key only. why != NULL: the scan reads the entity rows of the members the scope relation lists for the keys
 * (sift_scope_members) instead; the word is what EXPLAIN prints after "Scope Fallback". keys NULL (with !once): every key, a row for each of its member's pairs, which a scan groups by the derived leaf
 * "<key_name>#scope" (every row the scan reads has its key then). A leaf the scan reads (leaves[0..nleaves)) that the scope segments keep no values of (cols(..) of the scope) is a fallback.
 */
typedef struct SiftScopeDrop
{
	int64		key;
	int64	   *members;
	uint32		n;
} SiftScopeDrop;

/* A pair of the scope relation: the member key and the scope key */
typedef struct SiftScopePair
{
	int64		member;
	int64		key;
} SiftScopePair;
/* Sorts the pairs by (member, key) and keeps each once: the one place that turns the rows of a scope relation, which may hold a pair in several rows, into pairs; returns how many there are */
extern uint64 sift_scope_pairs_distinct(SiftScopePair *p, uint64 n);

/* The write buffers of an index: the batches of the live rows of each, as the backend keeps them (a scan reads them the same way), and what the scan stamps their rows with (col/f1/scan/scope_delta.c) */
struct SiftColBatch;
typedef struct SiftScopeBuffer
{
	struct SiftColBatch **b;
	int			n;
	TransactionId stamp;
	bool		roots;
	bool		lane;			/* the rows are checked against the heap whatever the map says: a write buffer's, or rows decoded from a segment */
	uint64	  **rows;			/* the rows of b[i] the buffer holds, as bits (NULL: all of them): the buffers made from the rows of a segment share their batches */
	int64	  **ids;			/* a string member: the member of each row of b[i], its code in the map of the read, when the leaf of the batch holds no string (NULL: read it from the leaf) */
} SiftScopeBuffer;

struct SiftDirSnapshot;
struct SiftScopeDelta;
extern void *sift_col_scope_view(Relation heap, const struct SiftDirSnapshot *dir);
extern SiftScopeBuffer *sift_scope_buffers(Relation index, const struct SiftDirSnapshot *dir, int *n);
extern uint64 sift_scope_buffers_rows(const SiftScopeBuffer *bufs, int nbufs);
/* The member keys of the rows of the buffers (not distinct, not sorted); *n of them: for a text, varchar or uuid member (mm, the map of the read) their journal words */
extern int64 *sift_scope_buffers_members(Relation index, int scope, const SiftScopeBuffer *bufs, int nbufs, SiftKeyMap *mm, uint32 *n);
/*
 * The live rows of the entity segments whose member key is one of the members (ascending), read by member key: first a plan, from the point directory of the member leaf of each segment (the rows it
 * lists) or, for a segment with none, from the zones of the leaf (the units it leaves open are read whole): *rows the rows the members are expected to have there, *scanned those read to find them (rows_per_member
 * is what the segments of the relation have of a member on average); then the rows themselves, decoded with the leaves[0..nleaves) the scan reads and added to bufs as buffers of their own, those on pages the
 * visibility map holds all-visible apart from those the heap must check: *rows of them, bufs grown and returned
 */
struct SiftScopeSegPlan;
typedef struct SiftScopeSegPlan SiftScopeSegPlan;
extern SiftScopeSegPlan *sift_scope_segment_plan(Relation index, int scope, const struct SiftDirSnapshot *dir, const int64 *members, uint32 n, SiftKeyMap *mm, bool words, double rows_per_member, uint64 *rows,
												  uint64 *scanned, uint64 *units);
/* leaves and the leaf of the member column of the scope (the one of the index that holds the member key of the facts): a new array, nleaves one more */
extern const int *sift_scope_leaves_with_member(Relation index, int scope, const int *leaves, int *nleaves);
extern SiftScopeBuffer *sift_scope_segment_rows(SiftScopeSegPlan *plan, Relation heap, Relation index, Snapshot snap, int scope, const struct SiftDirSnapshot *dir, SiftScopeBuffer *bufs, int *nbufs,
												 const int *leaves, int nleaves, uint64 *rows, uint64 *units);
/* The sets of b after those of a */
extern struct SiftScopeDelta *sift_scope_delta_merge(const struct SiftScopeDelta *a, const struct SiftScopeDelta *b);
/* The rows of the buffers whose member has one of the pairs (ascending by member), a copy for each, with the values of the leaves[0..nleaves) the scan reads: *rows of them */
extern struct SiftScopeDelta *sift_scope_delta_select(Relation index, int scope, SiftKeyMap *mm, const SiftScopeBuffer *bufs, int nbufs, const SiftScopePair *pairs, uint32 npairs, const int *leaves,
													  int nleaves, uint64 *rows);

typedef struct SiftScopeRead
{
	const char *why;
	int			scope;			/* the ordinal of the scope */
	int64	   *except;
	uint32		nexcept;
	int64	   *patch;			/* the members of except that have a pair with a key now: their rows are read by member key from the entity segments and are the delta of their pairs */
	uint32		npatch;
	uint64		patch_rows;		/* the rows of the entity segments read for them (before they are copied for each pair): expected until sift_scope_read_rows, then as read */
	uint64		patch_scan;		/* the rows of the entity segments read to find them: no point directory of the member leaf tells where they are */
	uint64		patch_units;	/* the units of the entity segments the rows are read from: each costs its chunks of the leaves the scan reads */
	struct ScopeFill *fill;		/* what sift_scope_read_rows needs to read them */
	uint32		nchanged;		/* the members whose pairs changed since the stamp, of except */
	uint64		pairs;			/* the pairs of the keys the read listed (to dedupe a member in several keys, or to give the delta its pairs): 0 where it listed none */
	SiftScopeDrop *drop;
	int			ndrop;
	uint64		buffer_rows;	/* the live rows of the write buffers */
	struct SiftScopeDelta *delta;	/* the rows of the buffers and the segment rows of the patched members, copied for each of the pairs their member has with the keys: what the source reads of them */
	uint64		delta_rows;		/* ... and how many copies they are */
	void	   *view;			/* the directory the read took, as the view the source of the scope segments opens on (sift_col_scope_view): the delta and the units are of one directory */
	int64	   *added;			/* the members of except whose journal records include an inserted pair: those the patch is expected to read (the pairs of the second half are the exact ones) */
	uint32		nadded;
	uint64		entity_rows;	/* the rows of the entity segments */
	uint64		epoch;			/* what the reads that pay for the changed members are counted under (sift_scope_epoch): 0 where the read took no stamp */
	struct ScopeStage *stage;	/* the second half of the read is still to be made (sift_scope_read_pairs); until then patch_*, delta_rows are the journal's expectation */
	struct SiftScopeSegPlan *est_plan;	/* the plan made for the members expected */
	SiftKeyMap *mm;				/* a text, varchar or uuid member: the map of the read, whose codes the pairs, the patch, the delta and the rows of the segments and buffers name a member by (NULL: an integer member); except holds the journal words then */
} SiftScopeRead;

/*
 * What a read of a scope key costs, in instructions of the backend (execution of a prepared statement, warm, median of 3, sum(amount) and count(*) by kind, the scope read forced; the fits are by relative least squares).
 * The tables, of one unit a key: 120,000 events with 30 members of 111 rows a key; 150,000 events with 10, 50, 500 and 1,500 members of 150 to 3 rows a key (1,500 entries in every case); 450,000 events with 50 members
 * a key; 300,000 events with 110 members of 55 rows a key, a tenth of them in two keys. The terms, from 43 reads of 2 to 50 keys (41 within 10% of the fit, 18% at most):
 * the read before any unit (the journal's vouch, the directory, the statement: 459,000 at several keys, 447,000 at one), a unit read row by row (36,700) or answered from its pre-aggregates (13,300: the 12 units of a key
 * cost 0.61 million, one 0.46), an entry read, tested and aggregated (62.6, of which the planner counts 44 to 46 for the aggregation of a row), 14.4 an entry more for each key whose rows a drop list thins and, for a read of
 * several keys counted once, the pairs of the relation read whole to list those of the keys (38.9 a pair of the relation, whatever the keys: 10,000 pairs more cost 0.44 million at 3, 10 and 30 keys) and each pair of the
 * keys listed and deduped (286): most of a read of 500 members a key or more (1,500 a key: 5.9 of the 23.3 million at 30 keys is the listing of 150,000 pairs, 12.9 the pairs of the keys; 3 keys cost 7.9 against 1.1 million
 * for 50 members a key). A change since the stamp costs the journal 150,000 before its first member, then each changed member the probe of its pairs, 3,300 at 5,500 pairs in the relation and 10,000 at 116,000
 * (3,300 (1 + 0.45 log2 (pairs / 5,500))), or the relations' pairs read whole from the leaves of their journal indexes (138 a pair: 16 million at 116,000), whichever is less: it is also what the reader's cap prices,
 * the most it lists before the join costs less. Each entry of the units read row by row costs 20 more (the source leaves out the entries of the changed members). The patch is 11,000 a unit of the entity segments that
 * holds a row of the changed members (of the units the zones leave open, the share the expected rows fall in), 23 an entity row looked at to find them (the member leaf decoded and tested; no point directory of the
 * member leaf tells where they are) and 550 a copy of the delta (a changed member's row or a buffered row, copied for each pair, made a unit and read: 450 for a read of one key, 700 to 900 for several keys,
 * whose rows are sorted by key; the member type and a text column change it by less than 10%). They are fitted to 6 reads of 300,000 events (2,500 members of 120 rows, 4,250 pairs of 110 keys; 1 and 30 keys, 20 to
 * 1,003 changed members: 14 to 23% under for 30 keys, 7% over at most for one) and to 18 of 300,000 events (3,000 members of 100 rows, one key, 375 and 3,000 changed members: 25 and 127 million, the price is 20 to 40% over);
 * the reads of thousands of changed members have the members' term only. The unit term is refitted to reads of 300,000 events cut into 38 to 500 units (the members spread over all of them, 375 and 94 changed members: 10,000 to 12,000 a unit
 * for the build of 4.4 and for this one alike, 3,000 to 8,000 up to 300 units and 18,000 beyond), where 43,000 had been fitted to reads of 10 units.
 * The entity path reads a unit as a unit of the scope does (36,700), and the entity rows, the pairs and the rows kept at the figures of an earlier table (the one of col/f1/conn/conn.h).
 */
#define SIFT_SCOPE_BATCH_MAX_ENTRIES	(UINT64CONST(1) << 31)	/* entries (a row and a key each) that one batch of rows expands to: the counts are 32 bits and the arrays double */
#define SIFT_SCOPE_SETUP_INSTR		450000
#define SIFT_SCOPE_UNIT_INSTR		36700
#define SIFT_SCOPE_PREAGG_UNIT_INSTR	13300
#define SIFT_SCOPE_ENTRY_INSTR		18
/* an entry the statement's conditions leave out, tested in the source and not decoded further */
#define SIFT_SCOPE_SKIP_INSTR		5
/* a top-N walks the units of the keys by their zones: before the first (the read of the journal's vouch and the directory, 350,000), and for each unit of the keys its zone is probed (14,000: 0.41, 0.88, 2.34 and 3.46 million for 1, 36, 114 and 289 units, the first n rows read) */
#define SIFT_SCOPE_TOPN_SETUP_INSTR	350000
#define SIFT_SCOPE_TOPN_UNIT_INSTR	14000
#define SIFT_SCOPE_LIST_INSTR		39
#define SIFT_SCOPE_KEY_PAIR_INSTR	286
#define SIFT_SCOPE_EXCEPT_INSTR		20
/*
 * What the entries of a read that ran cost (sift_scope_ran_price), measured, where the planner's price above is the expectation it chooses by (it is not the same number: the share of the units that keep their pre-aggregate and the
 * entry term compensate each other in the cells the choice was fitted on, and changing the one alone moved 6 of 216 choices to the dearer arm). A row of the units is routed to its group (SIFT_SCOPE_GROUP_INSTR for each group key) and
 * each aggregate costs what the operators of the join as written say beyond the join's own row, which the units' entries do not have (SIFT_SCOPE_JOIN_ROW_INSTR: its semi-join test and tuple, the operators of a bare count(*)).
 * Measured on 300,000 entries of a clean read row by row, 17 aggregates: a count or sum with no group 0 to 1, a count by 7, 100 and 365 values 18 to 21, a sum and a count 29, two keys 49 to 58. A member that changed adds the test of each
 * row against the changed members and the rows left out (SIFT_SCOPE_RAN_EXCEPT_INSTR): 32.5 an entry for each of the 17, from 26 to 33.
 */
#define SIFT_SCOPE_GROUP_INSTR		18
#define SIFT_SCOPE_JOIN_ROW_INSTR	28.8
#define SIFT_SCOPE_RAN_EXCEPT_INSTR	32
#define SIFT_SCOPE_PATCH_UNIT_INSTR	11000
#define SIFT_SCOPE_SCAN_INSTR		23
#define SIFT_SCOPE_ENTITY_INSTR		25
#define SIFT_SCOPE_MATCH_INSTR		70
/* a row of a relation of pairs read through its btree (an index only scan) where no journal index lists its pairs, which every scan of the keys and the entity path need: 255 to 305 */
#define SIFT_SCOPE_SCAN_PAIR_INSTR	300
#define SIFT_SCOPE_PAIR_INSTR		25
/* a changed member asked of the pairs relation by its btree: 3,300 at 5,500 pairs, 10,000 at 116,000 (the btree is deeper and its pages colder), so 3,300 (1 + 0.45 log2 (pairs / 5,500)) */
#define SIFT_SCOPE_MEMBER_INSTR		3300
/* the journal of the changed members before the first one (the vouch, the tombstone segments): measured 0.15 million on a fresh fixture */
#define SIFT_SCOPE_CHANGED_INSTR	150000
/* a pair read from the leaves of the relation's journal index, which the read does instead of asking for each changed member once they cost more (116,000 pairs: 16 million) */
#define SIFT_SCOPE_LEAF_PAIR_INSTR	138
/* an entity row of an index read whole, against which the changed members one read lists are capped (the figures of a table of 1,000,000 rows and 20,000 members) */
#define SIFT_SCOPE_CAP_ROW_INSTR	21
/* a row of a write buffer, or of a changed member, whose member has a pair with the keys, copied for each pair, made a unit and read */
#define SIFT_SCOPE_DELTA_INSTR		550
/* pricing a read against the entity path (the members listed, the rows counted) costs about this: a patch and a delta that cost less are read without it */
#define SIFT_SCOPE_PRICING_INSTR	1000000
/* the changed members one read lists, at most (8 MB of keys) */
#define SIFT_SCOPE_CHANGED_MAX		(1 << 20)
/* a scope entry tested against the drop list of each key of a read of several keys counted once that has one (the members it leaves to a lesser key): the fit of 14.4 an entry for each key with a list (the rows of 10 to 50
 * keys, 1 to 5 lists; the 15 of 10 to 50 keys of an earlier table, 217 instructions an entry for 10 keys over the 67 of one, held) */
#define SIFT_SCOPE_DEDUPE_INSTR		15

/*
 * The counts the price of a read of a scope key takes. The executor (scope_open) has them from the read it made: the units and entries from the zones and set summaries as the scan prunes them, the changed members and the pairs the read
 * listed, the entity rows of the members to patch (the changed members that have a pair with a key), the delta and the members the relation lists. The planner can know at plan time: nkeys and once (its estimate of nkeys, or the real count
 * once the keys are evaluated), the units and entries as nkeys times those a key holds (the directory's), pairs as the reltuples of the relation of pairs, key_pairs as nkeys times the pairs of the average key and path_rows as the rows of the entity
 * segments the members of the keys may hold and path_units as the units of them; changed, patch_units, patch_scan_rows and delta_rows are 0 until the journal and the write buffers are read (the upper bound of delta_rows is the rows of the buffers in the directory times nkeys).
 * A zero count is the least the read costs: a struct of counts that names none of the last four prices the clean read, one that names no preagg reads every unit row by row.
 */
typedef struct SiftScopeCounts
{
	uint32		nkeys;
	bool		once;			/* a row counts once though its member has pairs with several keys: with several keys the read lists the pairs of the keys and its units cannot be answered from their pre-aggregates */
	uint32		drops;			/* with once: the keys that have a drop list (SiftScopeRead.ndrop), 0 where the read has not been made: the least the units cost */
	uint64		units;			/* the scope units of the keys */
	uint64		entries;		/* the rows of the scope units of the keys */
	double		group_frac;		/* the share of the units that key groups with the rollup of the rows answer, each group in the place of group_units of them (0: none) */
	double		group_units;
	double		preagg;			/* the share of the units their pre-aggregates answer (0..1, the planner's: 0 for a read of several keys counted once), the rest are read row by row */
	bool		topn;			/* a top-N: the units are walked from the end of the sort key, the units the keys have are probed by their zones and walk_units of them are read */
	uint64		walk_units;		/* ... the units whose zone reaches the n-th best row of the keys (a bound: the walk reads these at most) */
	double		skip;			/* the share of the entries read that the statement's conditions leave out: the source tests them and nothing aggregates them (0: none, the least the filters save); a read with changed members goes through every entry row by row, and its entries cost what the units of a read of the keys do */
	double		entry_instr;	/* the instructions the aggregation of an entry costs on top of reading it (the operators of the model a row has, which the join pays too: SiftAggScope.entry_instr) */
	uint32		group_keys;		/* the group keys of the statement: a row of the units is routed to its group (SIFT_SCOPE_GROUP_INSTR each) */
	uint64		key_pairs;		/* with once and several keys: the pairs of the keys the read lists to dedupe them (SiftScopeRead.pairs) */
	uint64		changed;		/* the members whose pairs changed since the stamp (SiftScopeRead.nchanged): their stored entries are left out of the units */
	uint64		patch_units;	/* the units of the entity segments the rows of the changed members that have a pair now are read from */
	uint64		patch_scan_rows;	/* the entity rows looked at to find them (no point directory of the member leaf tells where they are) */
	uint64		delta_rows;		/* the copies of the rows of the buffers and of the members to patch the delta reads */
	uint64		pairs;			/* the pairs of the relations whose journal index lists them (the leaves hold only pairs), which the entity path lists the members of the keys from and a read of several keys counted once reads whole to list those of its keys */
	uint64		scan_pairs;		/* ... and the rows of those whose pairs only their btree lists (a partial btree over a plain journal index) */
	uint64		path_rows;		/* the entity rows that may hold a member the relation lists for the keys */
	uint64		path_units;		/* ... and the units of the entity segments they are in */
} SiftScopeCounts;

/* What the patch and the delta cost on top of the scope units: the units of the changed members' rows that hold one (of patch_units, those the rows fall in: a row decodes the chunks of its unit), the rows looked at to find them, and the copies made of them and of the buffers' rows (pure: instructions of the backend) */
static inline double
sift_scope_patch_price(const SiftScopeCounts *c)
{
	double		hit = c->patch_units > 0 ? c->patch_units * (1.0 - exp(-(double) c->delta_rows / c->patch_units)) : 0.0;

	return SIFT_SCOPE_PATCH_UNIT_INSTR * hit + SIFT_SCOPE_SCAN_INSTR * (double) c->patch_scan_rows + SIFT_SCOPE_DELTA_INSTR * (double) c->delta_rows;
}

/* What asking for the pairs of one changed member costs (pure): it grows with the pairs of the relation, whose btree is deeper */
static inline double
sift_scope_member_instr(const SiftScopeCounts *c)
{
	return SIFT_SCOPE_MEMBER_INSTR * (1.0 + 0.45 * log2(Max((double) (c->pairs + c->scan_pairs) / 5500.0, 1.0)));
}

/* What reading the pairs of the relations whole costs, which the read does for the changed members once they cost more to ask for one by one (0: the counts name no relation, no such route is priced) */
static inline double
sift_scope_members_leaf(const SiftScopeCounts *c)
{
	return SIFT_SCOPE_LEAF_PAIR_INSTR * (double) c->pairs + SIFT_SCOPE_SCAN_PAIR_INSTR * (double) c->scan_pairs;
}

/* The changed members: the journal, and their pairs asked one by one or the relations' pairs read whole (pure) */
static inline double
sift_scope_members_price(const SiftScopeCounts *c)
{
	double		leaf = sift_scope_members_leaf(c),
				each = sift_scope_member_instr(c) * (double) c->changed;

	return c->changed == 0 ? 0.0 : SIFT_SCOPE_CHANGED_INSTR + (leaf > 0 ? Min(each, leaf) : each);
}

/* What a read pays for the members that changed since the stamp, on top of the clean read: the journal's records, their pairs, the patch and the delta (pure) */
static inline double
sift_scope_changed_price(const SiftScopeCounts *c)
{
	return sift_scope_members_price(c) + sift_scope_patch_price(c);
}

/*
 * The weights every price of maintenance is made in (instructions): a MB of WAL weighs 0.6 G (the price of a row of the rewrite, the fold of the marks, the VACUUM a read asks for), and a block a read takes from the file
 * instead of the buffers 20,000 (the part of the price of a unit of the rewrite that is its block: 46,000 less the 26,000 to open and decode it). A block found in the buffers is in the instructions of the read already.
 */
#define MAINT_WAL_BYTE		600.0
#define MAINT_BLOCK_READ	20000.0

/*
 * What a refresh costs: the rewrite of the scope segments from the entity segments that a stale scope gets (maint_scope_refill and the merge of the runs it writes), in instructions and the WAL in instructions.
 * Instructions of the backend that ran sift.col_maintain on a settled index (entity and scope segments each one, every pair changed since the stamp), from 300,000 and 600,000 rows with 253,000 to 862,000
 * entries (0.84 to 1.44 an entity row) of an index of 7 columns, and 300,000 rows with 481,000 entries of one of 4: 1.64, 2.75 and 5.08 thousand million with 7 columns, 1.77 with 4 (the fit 1,500 an
 * entity row and 680 a column of an entry is within 2% of the four). The WAL is 7.0 bytes an entry the segments have (4.07 MB for 581,800 entries of 300,000 rows, 5 columns; 5.8 in an earlier run of 603,000), 4.2 G
 * instructions with the weight above for 600,000 entries. A read that finds members changed since the stamps pays for them, on top of the filled read, what it costs (agg/scope.c); the reads add that up for the index
 * (col/f1/scope/paid.c, in its metapage), and the refresh is due when what they paid comes to half of what it costs (MAINT_HALF: the same rule as the reads that owe a rewrite): the reads that came are the reads to
 * come, so that a refresh is made after the delta has cost its price once.
 */
#define SIFT_SCOPE_REFRESH_ROW_INSTR	1500
#define SIFT_SCOPE_REFRESH_ENTRY_INSTR	680
#define SIFT_SCOPE_REFRESH_WAL_ENTRY	7

/* What the refresh of the scope segments costs: the entity rows it decodes, and for each scope its entries times the columns they keep, and the WAL of the entries (pure) */
static inline double
sift_scope_refresh_price(uint64 rows, uint64 entries, double entry_columns)
{
	return SIFT_SCOPE_REFRESH_ROW_INSTR * (double) rows + SIFT_SCOPE_REFRESH_ENTRY_INSTR * entry_columns + MAINT_WAL_BYTE * SIFT_SCOPE_REFRESH_WAL_ENTRY * (double) entries;
}

/* The pairs a read of several keys counted once lists before it reads a unit: the relation's, whole, and those of its keys (pure) */
static inline double
sift_scope_list_price(const SiftScopeCounts *c)
{
	return c->once && c->nkeys > 1 ? SIFT_SCOPE_LIST_INSTR * (double) c->pairs + SIFT_SCOPE_SCAN_PAIR_INSTR * (double) c->scan_pairs + SIFT_SCOPE_KEY_PAIR_INSTR * (double) c->key_pairs : 0.0;
}

/*
 * A read of units whose changed members' entries leave them reads those units row by row, not from their pre-aggregates: a changed member leaves the units its entries are in, and of the units of the keys the
 * share exp(-SIFT_SCOPE_CHANGED_SPREAD * changed / units) has none (pure). The fit of the entries read, 12.8% of them with 4 changed members, 44% with 18, 92% with 45 (300,000 events, 5,000 members, 50 keys of one
 * unit each). The members spread over the units, so the share is of the units and not of the keys: 10 changed members of the largest tenant (148,000 entries in 36 units) took 3.5% of the pre-aggregated
 * units for row by row with the keys (the model's count of the keys the entries stand for) and 39% with the units.
 */
#define SIFT_SCOPE_CHANGED_SPREAD	1.8

static inline double
sift_scope_preagg_kept(uint64 changed, uint64 units)
{
	return exp(-SIFT_SCOPE_CHANGED_SPREAD * (double) changed / Max((double) units, 1.0));
}

/*
 * What a read of scope units costs once the units, the entries and what they ask is known: the units read row by row and those their pre-aggregates answer (a rollup of a group read in the place of its units), the entries
 * read and what one costs, with the listing of the pairs, the changed members, the patch and the delta (pure). The planner has the counts as it expects them, the executor as it ran them (sift_scope_ran_price).
 */
static inline double
sift_scope_units_cost(const SiftScopeCounts *c, double rowwise_units, double preagg_units, double entries, double entry)
{
	double		reads = 1.0 - c->group_frac + c->group_frac / Max(c->group_units, 1.0);	/* a group is read in the place of its units */

	return SIFT_SCOPE_SETUP_INSTR + SIFT_SCOPE_UNIT_INSTR * rowwise_units + SIFT_SCOPE_PREAGG_UNIT_INSTR * reads * preagg_units + entry * entries + sift_scope_list_price(c) + sift_scope_changed_price(c);
}

/* What one entry costs: read and aggregated, with what the drop lists and the changed members' exceptions add */
static inline double
sift_scope_entry_cost(const SiftScopeCounts *c)
{
	return SIFT_SCOPE_ENTRY_INSTR + c->entry_instr + (c->once ? SIFT_SCOPE_DEDUPE_INSTR * (double) c->drops : 0) + (c->changed > 0 ? SIFT_SCOPE_EXCEPT_INSTR : 0);
}

/* What the scope units cost, with the listing of the pairs, the changed members, the patch and the delta (pure) */
static inline double
sift_scope_rows_price(const SiftScopeCounts *c)
{
	double		rows = 1.0 - c->preagg,
				skip = c->changed > 0 ? 0.0 : c->skip,
				except = c->changed > 0 ? SIFT_SCOPE_EXCEPT_INSTR : 0,
				entry = sift_scope_entry_cost(c) - except;

	return sift_scope_units_cost(c, rows * (double) c->units, c->preagg * (double) c->units, rows * (double) c->entries, skip * SIFT_SCOPE_SKIP_INSTR + (1.0 - skip) * entry + except);
}

/* What the aggregation of an entry that ran cost: its group and its aggregates, the operators beyond the join's own row (pure) */
static inline double
sift_scope_exec_instr(const SiftScopeCounts *c)
{
	return SIFT_SCOPE_GROUP_INSTR * (double) c->group_keys + Max(c->entry_instr - SIFT_SCOPE_JOIN_ROW_INSTR, 0.0);
}

/*
 * What a read of the counts c cost once it ran: the units it read, those its pre-aggregates answered and the entries it decoded are the executor's own (a read with changed members goes through every entry it decodes
 * row by row), the rest the counts of the read. This is what the rule of `stale scope` weighs against the refresh: the planner's share of the units that keep their pre-aggregate was 0.43 of the measured price for
 * the largest tenant, whose changed members' rows lie in every unit (agg/scope.c).
 */
static inline double
sift_scope_ran_price(const SiftScopeCounts *c, uint64 units, uint64 preagg_units, uint64 entries)
{
	double		entry = sift_scope_exec_instr(c) + (c->once ? SIFT_SCOPE_DEDUPE_INSTR * (double) c->drops : 0) + (c->changed > 0 ? SIFT_SCOPE_RAN_EXCEPT_INSTR : 0);

	return sift_scope_units_cost(c, (double) (units - preagg_units), (double) preagg_units, (double) entries, entry);
}

/* What a top-N costs: its units are probed by their zones and the walk reads those that reach its n-th best row (a row costs an entry and its aggregation as everywhere: the heap) */
static inline double
sift_scope_topn_price(const SiftScopeCounts *c)
{
	return SIFT_SCOPE_TOPN_SETUP_INSTR + SIFT_SCOPE_TOPN_UNIT_INSTR * (double) c->units +
		(SIFT_SCOPE_UNIT_INSTR + (SIFT_SCOPE_ENTRY_INSTR + c->entry_instr) * (double) c->entries / Max((double) c->units, 1.0)) * (double) c->walk_units +
		sift_scope_list_price(c) + sift_scope_changed_price(c);
}

static inline double
sift_scope_units_price(const SiftScopeCounts *c)
{
	return c->topn ? sift_scope_topn_price(c) : sift_scope_rows_price(c);
}

/* What the entity path (the join as written) costs: the pairs read, the units of the entity rows that may hold a member of the keys, the rows the key filter tests and those it keeps (pure) */
static inline double
sift_scope_entity_price(const SiftScopeCounts *c)
{
	return SIFT_SCOPE_PAIR_INSTR * (double) c->pairs + SIFT_SCOPE_SCAN_PAIR_INSTR * (double) c->scan_pairs + SIFT_SCOPE_UNIT_INSTR * (double) c->path_units + SIFT_SCOPE_ENTITY_INSTR * (double) c->path_rows +
		SIFT_SCOPE_MATCH_INSTR * (double) c->entries;
}

/* Is the entity path the cheaper of the two (pure: the same counts give the same answer) */
static inline bool
sift_scope_entity_cheaper(const SiftScopeCounts *c)
{
	return sift_scope_units_price(c) > sift_scope_entity_price(c);
}

/* max_changed: the most changed members the caller will have read (its join costs less past them: the read then says "too many changed keys" without listing them); UINT32_MAX for as many as the cap allows */
/* The rows of the patch (sift_scope_segment_rows): the delta takes them after the price of the read was taken (patch_rows and patch_scan are only expected until then); a read that is not to be made frees what the plan holds */
extern void sift_scope_read_rows(SiftScopeRead *rd);
/* lazy: the read stops after the journal (the changed members, the write buffers and what the patch is expected to cost): the caller decides whether the pairs are worth asking for, and asks (sift_scope_read_pairs) */
extern SiftScopeRead *sift_scope_read(Relation heap, Relation index, Snapshot snap, const char *key_name, SiftKeyMap *km, const int64 *keys, int nkeys, bool once,
									   const int *leaves, int nleaves, uint32 max_changed, bool lazy);
extern void sift_scope_read_pairs(SiftScopeRead *rd);
/*
 * What the reads of the server paid, on top of the filled read, for the pairs changed since the floor of scope ord (col/f1/scope/paid.c), in the instructions of the prices of this file. The sum is in the metapage
 * of the index (SiftMetaPageData.scope_paid: logged, so a restart or a crash keeps it, and a standby replays it), zero again in the switch that moves the floor; the epoch is the floor a read
 * paid under (sift_scope_epoch), so that a read that ends after the refill raised the floor adds nothing to the new one. A read notes in its backend (sift_scope_paid_note) and the look of the backend
 * writes the sum (sift_scope_paid_flush: at the end of the statement, up to half the price of the refresh, never in a standby, a parallel operation or a VACUUM); sift_scope_paid is what the metapage has plus what this backend has not written yet
 */
extern uint64 sift_scope_epoch(const SiftConnStamp *floor, int ord);
extern void sift_scope_paid_note(Relation index, int ord, uint64 epoch, uint64 instr);
extern uint64 sift_scope_paid(Relation index, const struct SiftMetaPageData *meta, int ord);
extern void sift_scope_paid_flush(Relation index);
extern bool sift_scope_paid_pending(Oid index);
/* The member keys that have a pair with one of the keys under the snapshot (keys NULL: with any), ascending, each once */
/* The columns of the index the scope segments of key_name keep values of, of all its columns (EXPLAIN "Scope Columns") */
extern void sift_scope_columns(Relation index, const char *key_name, int *kept, int *all);
/* The groups (via values) the joined relation lists under snap for the keys (sorted, distinct), of a scope of two paths */
extern int64 *sift_scope_groups(Relation heap, Relation index, int ord, SiftKeyMap *km, Snapshot snap, const int64 *keys, uint32 nkeys, uint32 *n);
extern int64 *sift_scope_members(Relation heap, Relation index, const char *key_name, SiftKeyMap *km, Snapshot snap, const int64 *keys, int nkeys, uint32 *n);
/* The pairs (member, key) with one of the keys under snap (keys NULL: with any), ascending by member then key, each once */
extern SiftScopePair *sift_scope_key_pairs(Relation heap, Relation index, const char *key_name, SiftKeyMap *km, Snapshot snap, const int64 *keys, int nkeys, uint32 *n);
/* The map of the codes of the scope key (NULL for an integer key): one for each statement that reads the scope, which every key, pair and group of the read goes through (col/scope/keys.c) */
extern SiftKeyMap *sift_scope_keymap(Relation heap, Relation index, const char *key_name);
/* The code of a value of a scope key column (an integer, or a text, varchar or uuid value as the code of km), the value of a code, and the scan key of a btree on the column for a value (col/scope/keys.c) */
extern bool sift_scope_word_type(Oid typid);
extern int64 sift_scope_key_code(Oid typid, SiftKeyMap *km, Datum d);
extern Datum sift_scope_key_datum(Oid typid, SiftKeyMap *km, int64 code);
extern void sift_scope_key_eq_init(ScanKey sk, AttrNumber attno, Oid typid, Oid collation, Datum value);
/* The rows of the relations a read lists the pairs of the scope from (the estimate of each): the pairs relation, and for two paths the joined and the via relations; *scanned of them those whose pairs the leaves of no journal index list */
extern double sift_scope_relations_rows(Relation heap, Relation index, const char *key_name, double *scanned);
/* The relation of pairs of the scope (open, AccessShare) with its member and scope key columns, and the journal index of the relation: a sift_col index that holds both columns */
extern Oid	sift_scope_pairs_index(Relation heap, Relation index, const char *key_name, Relation *rel, AttrNumber *member, AttrNumber *skey);

#ifdef SIFT_TESTING
/* A fill of one scope read from a relation and its btree on (member, key), without a declaration (sift._test_scope_expand) */
extern struct SiftScopeFill *sift_scope_fill_begin_rel(MemoryContext mcxt, Relation rel, Oid btree, AttrNumber member, AttrNumber key, uint64 rows);
#endif
extern PGDLLIMPORT bool sift_agg_scope;
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_scope_patch;	/* sift.test_scope_patch: a read patches the changed members whatever it costs */
#define SIFT_TEST_SCOPE_PATCH sift_test_scope_patch
#else
#define SIFT_TEST_SCOPE_PATCH false
#endif
extern PGDLLIMPORT double sift_scope_max_multiplicity;
extern PGDLLIMPORT int sift_col_scope_refresh_pct;

/* Refuses a scope of more than limit entries a row; estimated: the figures are those of a sample (scope_sample.c), before and added are the bytes of the index and of the scope segments, 0 before the build */
extern void sift_scope_report(Relation index, const struct SiftColRel *r, int s, uint64 rows, uint64 entries, uint64 before, uint64 added);
extern void sift_scope_refuse(const char *what, double limit, uint64 entries, uint64 rows, bool estimated, double before, double added);
/* Before the build of an index with a scope: refuses a table whose sample is clearly above the limit */
extern void sift_scope_precheck(Relation heap, Relation index);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_scope_sample_blocks;
/* The journals of a scope opened with an ERROR raised before the fail_at-th open and closed again (sift._test_scope_journals_open) */
extern int	sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed);
#endif

#endif							/* SIFT_COL_SCOPE_H */
