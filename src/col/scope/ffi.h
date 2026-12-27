#ifndef SIFT_COL_SCOPE_FFI_H
#define SIFT_COL_SCOPE_FFI_H
#include "utils/memutils.h"
#include "core/cachebudget.h"
#include "host_pg/ffi_pg.h"
#include "nodes/pg_list.h"
#include "utils/snapshot.h"
#include <math.h>
#include "utils/rel.h"
#include "col/col.h"
#include "col/api/journal.h"
typedef struct SiftScopeMemoSlot
{
	MemoryContext cx;			/* NULL: the slot was never filled */
	uint64		used;
} SiftScopeMemoSlot;
typedef struct SiftScopeMemoRing
{
	void	   *ring;
	Size		stride;
	int			n;
} SiftScopeMemoRing;
#define SIFT_SCOPE_MEMO_RING(arr) {(arr), sizeof((arr)[0]), lengthof(arr)}
#define SIFT_SCOPE_MEMO_KIND(kind_name, ring_ptr) {(kind_name), sift_scope_memo_oldest, sift_scope_memo_evict_oldest, NULL, NULL, NULL, (ring_ptr)}
extern bool sift_scope_memo_publish(SiftScopeMemoSlot *slot, MemoryContext cx);
extern uint64 sift_scope_memo_oldest(void *ctx);
extern bool sift_scope_memo_evict_oldest(void *ctx);
extern void sift_scope_memo_register(bool *registered, const SiftCacheKind *kind);
extern void sift_scope_journal_fill(Oid heap, const List *journals, Snapshot snap);
extern bool sift_rs_f2b_managed_journal_comment(const char *comment);
extern void sift_rs_f2b_pending_journal_add(uint32 index_oid, uint32 subxid);
extern void sift_rs_f2b_pending_journal_forget(uint32 index_oid);
extern void sift_rs_f2b_pending_journal_subxact(bool is_abort, uint32 subxid, uint32 parent_subxid);
extern void sift_rs_f2b_plan_journal_fill(const int16 (*indkeys)[2], uint32 n, uint32 blocks,
										  bool can_parallel, int32 max_pw, int32 max_pmw,
										  int32 maint_kb, int16 *attrs_out, int32 *nattrs_out,
										  int16 (*lanes_out)[2], int32 *workers_out,
										  int32 *work_kb_out);
extern uint32 sift_rs_f2b_journal_range_start(uint32 blocks, int32 workers, int32 worker);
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
extern SiftScopeSpecs *sift_scope_parse(const char *text, const char **err);
extern const char *sift_scope_am_pairs(Relation index);
extern SiftScopeSpecs *sift_scope_specs(Relation index);
extern Oid	sift_scope_fact_oid(Relation owner);
extern int	sift_scope_time_leaf(const SiftColDef *defs, int n);
extern void sift_scope_relation(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key);
extern Oid	sift_scope_relation_index(Relation heap, Relation index, const SiftScopeSpec *s, Relation *rel, AttrNumber *member, AttrNumber *scope_key);
extern Oid	sift_scope_hop_index(Relation heap, Relation index, const SiftScopeSpec *s, int hop, Relation *rel, AttrNumber *a, AttrNumber *b);
typedef enum SiftJournalMake
{
	SIFT_JOURNAL_PLAIN,
	SIFT_JOURNAL_DEFER,
	SIFT_JOURNAL_EMPTY
} SiftJournalMake;
extern void sift_scope_resolve(Relation heap, Relation index, bool sticky, SiftJournalMake make);
extern List *sift_scope_keystore_needs(List *keys, Relation rel, AttrNumber member, AttrNumber key);
extern void sift_scope_keystores(Relation heap, Relation index);
extern List *sift_scope_users(Oid index);
extern bool sift_scope_is_journal(Oid index);
extern bool sift_col_journal_empty;
extern bool sift_col_journal_validating;
/* The validation pass of a concurrent build: the journals the build made empty are filled from the heap under ShareUpdateExclusiveLock, then made valid, as validate_index does for a CREATE INDEX CONCURRENTLY */
extern void sift_scope_journals_validate(void);
extern bool sift_scope_journal_managed(Oid index);
extern void sift_scope_journal_drop_unused(void);
typedef struct SiftScopeLeg
{
	Oid			rel;
	AttrNumber	member;
	AttrNumber	key;
	Oid			btree;
	List	   *pred;
	Oid			via_rel;
	AttrNumber	via_join;
	AttrNumber	via_member;
	Oid			via_btree;
	List	   *via_pred;
} SiftScopeLeg;
extern int	sift_scope_legs(Relation index, int scope, SiftScopeLeg legs[2]);
struct SiftColRel;
#define sift_scope_njournals(s) ((s)->joined != NULL ? SIFT_SCOPE_JOURNALS : 1)
extern List *sift_scope_index_predicate(Oid indexoid);
extern bool sift_scope_has_journal(Relation index, int scope);
extern bool sift_scope_stamp_key(Relation index);
extern bool sift_scope_stamp_key_of(Relation index, int ord);
extern void sift_scope_start(Relation heap, Relation index, bool read_after);
extern SiftConnWhy sift_scope_take(Relation index, int scope, Snapshot snap, SiftConnStamp *stamp);
extern SiftConnWhy sift_scope_vouch(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap);
extern SiftConnWhy sift_scope_changed(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *out);
typedef struct SiftScopeStale SiftScopeStale;
extern SiftScopeStale *sift_scope_stale_begin(Relation index, MemoryContext mcxt);
struct SiftColSegment;
extern bool sift_scope_stale(SiftScopeStale *st, const struct SiftColSegment *seg);
extern bool sift_scope_floor_stale(SiftScopeStale *st);
extern void sift_scope_stale_end(SiftScopeStale *st);
typedef struct SiftScopeStamps
{
	int			n;
	int			nj[SIFT_SCOPE_MAX];
	SiftConnStamp stamp[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
} SiftScopeStamps;
extern void sift_scope_floor_get(const struct SiftMetaPageData *meta, int scope, SiftConnStamp *out);
extern bool sift_scope_am_stamps(Relation summary, SiftConnStamp *stamps, int max_stamps);
extern bool sift_scope_f2_stamps(Relation user, int scope, SiftConnStamp *stamps, int max_stamps);
#define SIFT_SCOPE_BATCH_MAX_ENTRIES	(UINT64CONST(1) << 31)	/* entries (a row and a key each) that one batch of rows expands to: the counts are 32 bits and the arrays double */
extern uint64 sift_scope_paid(Relation index, const struct SiftMetaPageData *meta, int ord);
extern void sift_scope_columns(Relation index, const char *key_name, int *kept, int *all);
extern int64 *sift_scope_groups(Relation heap, Relation index, int ord, SiftKeyMap *km, Snapshot snap, const int64 *keys, uint32 nkeys, uint32 *n);
extern int64 *sift_scope_members(Relation heap, Relation index, const char *key_name, SiftKeyMap *km, Snapshot snap, const int64 *keys, int nkeys, uint32 *n);
extern bool sift_scope_word_type(Oid typid);
extern int64 sift_scope_key_code(Oid typid, SiftKeyMap *km, Datum d);
extern Datum sift_scope_key_datum(Oid typid, SiftKeyMap *km, int64 code);
extern void sift_scope_key_eq_init(ScanKey sk, AttrNumber attno, Oid typid, Oid collation, Datum value);
extern PGDLLIMPORT bool sift_agg_scope;
extern PGDLLIMPORT double sift_scope_max_multiplicity;
extern PGDLLIMPORT int sift_col_scope_refresh_pct;
extern void sift_scope_report(Relation index, const struct SiftColRel *r, int s, uint64 rows, uint64 entries, uint64 before, uint64 added);
extern void sift_scope_refuse(const char *what, double limit, uint64 entries, uint64 rows, bool estimated, double before, double added);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_scope_sample_blocks;
extern int	sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed);
#endif
#endif	/* SIFT_COL_SCOPE_FFI_H */
