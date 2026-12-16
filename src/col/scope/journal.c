/*
 * col/scope/journal.c - the journals of the scope relations of a scope index (col/scope/scope.h, docs/COL-CONNECT.md "The rule")
 *
 * The scope segments hold the pairs (member, scope key) as of the stamps they were written under. What changed in the relations since is in their journals: a sift_col
 * index of a relation with track_changes = 'ctid' whose first column is the journaled key keeps, in its tombstone log, a record of kind KEYCHG for the key of every row an UPDATE,
 * DELETE or key change ended and one of kind KEYADD for the key of every row inserted (col/f1/conn/conn.c). The rule, the stamp, the verdicts and the set of changed keys are those of the
 * connections of 4.3; this file finds the journals of a scope and applies them to each. A scope of one path has one (the pairs relation keyed by its member); one of two paths has
 * three, and a member's pairs depend on its direct rows (J1), on its rows in the via relation (J3) and on the rows of the joined relation of each of its groups (J2: its journal
 * names the groups that changed, and the members of a group are the via relation's rows of it).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/reloptions.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/namespace.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "commands/defrem.h"
#include "common/int.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "core/sift.h"
#include "storage/lmgr.h"
#include "storage/sinval.h"
#include "utils/rel.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "core/catmemo.h"
#include "core/subxact.h"
#include "col/am/conn_route.h"
#include "col/f1/am.h"
#include "col/scope/scope.h"
#include "col/scope/memo.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/u64set.h"

/* The relations of the journals of a scope, and the btree of the via relation that lists the members of a group, open and locked */
typedef struct ScopeJournals
{
	Relation	index;			/* the index of the scope and its ordinal: what finds the groups of its keys */
	int			scope;
	int			n;
	Relation	rel[SIFT_SCOPE_JOURNALS];
	Relation	jidx[SIFT_SCOPE_JOURNALS];
	Oid			via_btree;		/* two paths: the unique btree of the via relation, probed by its via column for the members of a group */
	AttrNumber	via;
	AttrNumber	member;
	AttrNumber	skey[SIFT_SCOPE_JOURNALS];	/* the column that tags the records of each journal: the scope key of the pairs relations, the via column (the group) of the via relation */
} ScopeJournals;

/*
 * What finding the journals of a scope asks the catalogs: the relations by their names, the btree and the journal index that cover each, the checks of the declaration (about 25,000 instructions
 * a scope). It is the same until the catalogs change, which reaches a backend as a shared invalidation message (SharedInvalidMessageCounter, as col/f1/track/track.c keeps the state of the triggers of a
 * journal): the oids are kept for the counter they were found at, and not at all in a transaction with an xid, whose own DDL is not counted before it commits.
 */
#define JOURNAL_MEMO_N 4
static struct JournalMemo
{
	Oid			index;
	int			scope;
	uint64		gen;
	int			n;
	Oid			rel[SIFT_SCOPE_JOURNALS];
	Oid			jidx[SIFT_SCOPE_JOURNALS];
	Oid			via_btree;
	AttrNumber	via;
	AttrNumber	member;
	AttrNumber	skey[SIFT_SCOPE_JOURNALS];
} journal_memo[JOURNAL_MEMO_N];
static SiftCatMemo journal_memo_ring;

#ifdef SIFT_TESTING
/* sift._test_scope_journals_open: the ERROR raised before the journal_fail_at-th open of a relation or journal index of a journals_open, to see what an error leaves behind */
static int	journal_fail_at;
static int	journal_steps;
#endif

static void
journal_step(void)
{
#ifdef SIFT_TESTING
	if (journal_fail_at > 0 && ++journal_steps == journal_fail_at)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("injected error before open %d of the journals", journal_steps),
						errhint("Raised by sift._test_scope_journals_open, which asks for it.")));
#endif
}

/* Counts journal j of the state once its relation and journal index are both open: J->n is the number open, whatever an ERROR interrupts (the rest is the resource owner's) */
static void
journal_add(ScopeJournals *J, Relation rel, Oid jidx, LOCKMODE lock)
{
	journal_step();
	J->jidx[J->n] = index_open(jidx, lock);
	J->rel[J->n++] = rel;
}

static void
journals_close(ScopeJournals *J)
{
	while (J->n > 0)
	{
		J->n--;
		index_close(J->jidx[J->n], NoLock);
		table_close(J->rel[J->n], NoLock);
	}
}

static bool
journals_open_memo(Relation index, int scope, LOCKMODE lock, ScopeJournals *J, SiftCatMemoSnap snap)
{
	if (!snap.keep)
		return false;
	for (int i = 0; i < JOURNAL_MEMO_N; i++)
	{
		const struct JournalMemo *m = &journal_memo[i];

		if (m->index != RelationGetRelid(index) || m->scope != scope || m->gen != snap.gen)
			continue;
		sift_catalog_memo_hits++;
		J->via_btree = m->via_btree;
		J->via = m->via;
		J->member = m->member;
		for (int j = 0; j < m->n; j++)
		{
			journal_step();
			J->skey[j] = m->skey[j];
			journal_add(J, table_open(m->rel[j], AccessShareLock), m->jidx[j], lock);
		}
		return true;
	}
	return false;
}

/*
 * The relations and journal indexes of the journals of the scope, locked AccessShare (lock on the index: lock); false: the scope is not declared now, or one of its relations has no
 * journal index, and nothing is left open. Journal j: 0 the pairs relation keyed by its member, 1 the joined relation keyed by its via column, 2 the via relation keyed by its member column.
 */
static bool
journals_open(Relation index, int scope, LOCKMODE lock, ScopeJournals *J)
{
	SiftScopeSpecs *specs = sift_scope_specs(index);
	const SiftScopeSpec *s;
	Relation	heap;
	SiftCatMemoSnap snap;

	*J = (ScopeJournals) {.index = index,.scope = scope};
	if (specs == NULL || scope < 0 || scope >= specs->n)
		return false;
	snap = sift_catmemo_begin(&journal_memo_ring);
	if (journals_open_memo(index, scope, lock, J, snap))
		return true;
	s = specs->s[scope];
	heap = table_open(sift_scope_fact_oid(index), AccessShareLock);
	for (int j = 0; j < sift_scope_njournals(s); j++)
	{
		AttrNumber	a,
					b;
		Relation	rel;
		Oid			btree = (journal_step(), j == 0) ? sift_scope_relation_index(heap, index, s, &rel, &a, &b) : sift_scope_hop_index(heap, index, s, j, &rel, &a, &b);
		Oid			joid = OidIsValid(btree) ? sift_scope_hop_journal(rel, j, a, b, btree) : InvalidOid;

		if (!OidIsValid(joid))
		{
			if (rel != NULL)
				table_close(rel, NoLock);
			journals_close(J);
			table_close(heap, NoLock);
			return false;
		}
		J->skey[j] = j == 2 ? a : b;
		if (j == 2)
		{
			J->via_btree = btree;
			J->via = a;
			J->member = b;
		}
		journal_add(J, rel, joid, lock);
	}
	table_close(heap, NoLock);
	if (sift_catmemo_valid(&journal_memo_ring, snap))
	{
		struct JournalMemo *m = &journal_memo[SIFT_CATMEMO_SLOT(journal_memo_ring, JOURNAL_MEMO_N)];

		*m = (struct JournalMemo) {RelationGetRelid(index), scope, snap.gen, J->n};
		m->via_btree = J->via_btree;
		m->via = J->via;
		m->member = J->member;
		for (int j = 0; j < J->n; j++)
		{
			m->rel[j] = RelationGetRelid(J->rel[j]);
			m->jidx[j] = RelationGetRelid(J->jidx[j]);
			m->skey[j] = J->skey[j];
		}
	}
	return true;
}

bool
sift_scope_two_paths(Relation index)
{
	SiftScopeSpecs *specs = sift_scope_specs(index);

	for (int i = 0; specs != NULL && i < specs->n; i++)
		if (specs->s[i]->joined != NULL)
			return true;
	return false;
}

bool
sift_scope_has_journal(Relation index, int scope)
{
	ScopeJournals J;
	bool		ok = journals_open(index, scope, AccessShareLock, &J);

	journals_close(&J);
	return ok;
}

#ifdef SIFT_TESTING
typedef struct JournalsProbeCtx
{
	Relation	index;
	int			scope;
	ScopeJournals J;
	int			counted;
} JournalsProbeCtx;

static void
probe_journals_cb(void *arg)
{
	JournalsProbeCtx *ctx = arg;

	PG_TRY();
	{
		journals_open(ctx->index, ctx->scope, AccessShareLock, &ctx->J);
	}
	PG_FINALLY();
	{
		journal_fail_at = 0;
		/* read from memory: after the longjmp of the error, clang on arm64 takes J.n for its initial 0 */
		ctx->counted = ((volatile ScopeJournals *) &ctx->J)->n;
		journals_close(&ctx->J);
	}
	PG_END_TRY();
}

/*
 * The journals of the scope opened in a subtransaction with an ERROR raised before the fail_at-th open (0: none), then closed as any caller closes what it was given: what an error leaves is
 * a state journals_close can handle. Returns the journals the state counts at that point; *failed says whether the error was raised.
 */
int
sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed)
{
	JournalsProbeCtx ctx = {.index = index,.scope = scope};
	ErrorData  *e;

	*failed = false;
	journal_fail_at = fail_at;
	journal_steps = 0;
	e = sift_run_in_subxact(probe_journals_cb, &ctx, NULL, NULL, 0);
	if (e != NULL)
	{
		FreeErrorData(e);
		*failed = true;
	}
	return ctx.counted;
}
#endif

SiftConnWhy
sift_scope_take(Relation index, int scope, Snapshot snap, SiftConnStamp *stamp)
{
	ScopeJournals J;
	SiftConnWhy why = SIFT_CONN_NO_JOURNAL;

	memset(stamp, 0, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
	if (journals_open(index, scope, AccessShareLock, &J))
	{
		why = SIFT_CONN_OK;
		for (int j = 0; j < J.n; j++)
		{
			SiftConnWhy jwhy = sift_conn_take(J.rel[j], J.jidx[j], snap, &stamp[j], NULL);

			if (jwhy != SIFT_CONN_OK && why == SIFT_CONN_OK)
				why = jwhy;
		}
	}
	journals_close(&J);
	return why;
}

static SiftConnWhy
journals_vouch(const ScopeJournals *J, const SiftConnStamp *stamp, Snapshot snap)
{
	SiftConnWhy why = SIFT_CONN_OK;

	for (int j = 0; j < J->n && why == SIFT_CONN_OK; j++)
	{
		SiftConnStamp from = sift_scope_journal_read_stamp(J->index, &stamp[j], snap);

		why = sift_conn_vouches(J->rel[j], J->jidx[j], &from, snap);
	}
	return why;
}

SiftConnWhy
sift_scope_vouch(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap)
{
	ScopeJournals J;
	SiftConnWhy why = SIFT_CONN_NO_JOURNAL;

	if (journals_open(index, scope, AccessShareLock, &J))
		why = journals_vouch(&J, stamp, snap);
	journals_close(&J);
	return why;
}

/* The distinct members of changed groups and journals, bounded by the patch budget. */
typedef struct MemberSet
{
	int64	   *m;
	uint32		n;
	uint32		space;
	uint32		cap;
	bool		over;
	SiftU64Set	seen;
	SiftU64Set	grouped;		/* the members of changed groups: their pairs may have changed whatever their own records say */
} MemberSet;

static void
members_add(MemberSet *ms, int64 member)
{
	if (ms->over || sift_u64set_has(&ms->seen, (uint64) member))
		return;
	if (ms->n == ms->cap)
	{
		ms->over = true;
		return;
	}
	sift_u64set_add(&ms->seen, (uint64) member);
	if (ms->n == ms->space)
	{
		ms->space = Min(ms->space * 2, ms->cap);
		ms->m = repalloc(ms->m, ms->space * sizeof(int64));
	}
	ms->m[ms->n++] = member;
}

static bool
member_of_group(void *arg, TupleTableSlot *slot)
{
	const ScopeJournals *J = ((void **) arg)[0];
	MemberSet  *ms = ((void **) arg)[1];
	int64		member;

	if (sift_conn_slot_word(slot, J->member, &member))
	{
		sift_u64set_add(&ms->grouped, (uint64) member);
		members_add(ms, member);
	}
	return !ms->over;
}

/* The members of each group of keys that the via relation lists under snap, in ms */
static void
group_members(const ScopeJournals *J, const SiftConnKeys *groups, Snapshot snap, MemberSet *ms)
{
	SiftConnProbe *p;
	SiftConnProbeScan s;
	void	   *arg[2] = {(void *) J, ms};

	if (groups->n == 0)
		return;
	p = sift_conn_probe_begin_on(CurrentMemoryContext, J->rel[2], J->via_btree, J->via, snap);
	sift_conn_probe_reads(p, J->member, InvalidAttrNumber);
	sift_conn_probe_open(p, &s);
	for (uint32 i = 0; i < groups->n && !ms->over; i++)
		sift_conn_probe_key(p, &s, groups->keys[i], member_of_group, arg);
	sift_conn_probe_close(&s);
}

/*
 * What tags the records of the via relation's journal need of the read: the groups of the scope keys, those the joined relation lists now and those its journal says changed. The groups of keys
 * at a stamp of the joined relation's journal are a list that only its records (of the keys: tagged by them) change, so the groups a backend listed (and the changed ones then) are kept for the stamp:
 * every group the keys had since is those and the ones the journal says changed since. A transaction with an xid does not keep them (its own changes are of the transaction).
 */
typedef struct GroupTags
{
	const ScopeJournals *J;
	Snapshot	snap;
	const int64 *keys;
	uint32		nkeys;
	SiftKeyMap *km;				/* the codes of the keys, when they are text, varchar or uuid */
	const SiftConnStamp *stamp;	/* of the joined relation's journal */
	const SiftConnKeys *changed;	/* its changed groups of the keys */
} GroupTags;

#define GROUPS_MEMO_N 4
#define GROUPS_MEMO_KEYS 64
#define GROUPS_MEMO_GROUPS 4096
static struct GroupsMemo
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int			scope;
	uint64		gen;
	uint64		lineage;
	uint32		xmin;
	uint32		nkeys;
	int64		keys[GROUPS_MEMO_KEYS];
	uint32		n;
	int64	   *groups;
} groups_memo[GROUPS_MEMO_N];
static SiftCatMemo groups_memo_ring;

static SiftScopeMemoRing groups_ring = SIFT_SCOPE_MEMO_RING(groups_memo);
static const SiftCacheKind groups_kind = SIFT_SCOPE_MEMO_KIND("col_scope_groups", &groups_ring);

/* A memo outlives the statement: keys of a code map coded in this statement alone (negative codes) name other keys in the next */
static bool
groups_memo_usable(const GroupTags *g)
{
	if (TransactionIdIsValid(GetTopTransactionIdIfAny()) || g->nkeys > GROUPS_MEMO_KEYS)
		return false;
	for (uint32 i = 0; g->km != NULL && i < g->nkeys; i++)
		if (g->keys[i] < 0)
			return false;
	return true;
}

static const struct GroupsMemo *
groups_memo_find(const GroupTags *g, SiftCatMemoSnap snap)
{
	if (!snap.keep || !groups_memo_usable(g))
		return NULL;
	for (int i = 0; i < GROUPS_MEMO_N; i++)
	{
		struct GroupsMemo *m = &groups_memo[i];

		if (m->memo.cx != NULL && m->groups != NULL && m->index == RelationGetRelid(g->J->index) && m->scope == g->J->scope && m->gen == snap.gen && m->lineage == g->stamp->lineage &&
			m->xmin == g->stamp->xmin && m->nkeys == g->nkeys && memcmp(m->keys, g->keys, g->nkeys * sizeof(int64)) == 0)
		{
			m->memo.used = sift_cache_tick();
			return m;
		}
	}
	return NULL;
}

/* keeps the groups of the keys: now and changed (the groups of the keys at the stamp and since) */
static void
groups_memo_keep(const GroupTags *g, SiftCatMemoSnap snap, const int64 *now, uint32 n)
{
	static bool registered;
	struct GroupsMemo *m;
	MemoryContext cx;
	int64	   *all;
	uint32		na;

	if (!sift_catmemo_valid(&groups_memo_ring, snap) || !groups_memo_usable(g) || n + g->changed->n > GROUPS_MEMO_GROUPS)
		return;
	sift_scope_memo_register(&registered, &groups_kind);
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope groups");
	all = MemoryContextAlloc(cx, Max(n + g->changed->n, 1) * sizeof(int64));
	memcpy(all, now, n * sizeof(int64));
	if (g->changed->n > 0)
		memcpy(all + n, g->changed->keys, g->changed->n * sizeof(int64));
	na = sift_conn_keys_sort_unique(all, n + g->changed->n);
	m = &groups_memo[SIFT_CATMEMO_SLOT(groups_memo_ring, GROUPS_MEMO_N)];
	if (sift_scope_memo_publish(&m->memo, cx))
	{
		m->index = RelationGetRelid(g->J->index);
		m->scope = g->J->scope;
		m->gen = snap.gen;
		m->lineage = g->stamp->lineage;
		m->xmin = g->stamp->xmin;
		m->nkeys = g->nkeys;
		m->n = na;
		m->groups = all;
		memcpy(m->keys, g->keys, g->nkeys * sizeof(int64));
	}
	else
	{
		m->index = InvalidOid;
		m->groups = NULL;
		m->n = 0;
	}
}

static void
groups_fill(SiftConnTags *t, void *arg)
{
	const GroupTags *g = arg;
	const SiftCatMemoSnap snap = sift_catmemo_begin(&groups_memo_ring);
	const struct GroupsMemo *m = groups_memo_find(g, snap);

	if (m != NULL)
	{
		sift_catalog_memo_hits++;
		sift_conn_tags_add(t, m->groups, m->n);
	}
	else
	{
		Relation	heap = table_open(sift_scope_fact_oid(g->J->index), AccessShareLock);
		uint32		n;
		int64	   *now = sift_scope_groups(heap, g->J->index, g->J->scope, g->km, g->snap, g->keys, g->nkeys, &n);

		table_close(heap, NoLock);
		sift_conn_tags_add(t, now, n);
		groups_memo_keep(g, snap, now, n);
		pfree(now);
	}
	sift_conn_tags_add(t, g->changed->keys, g->changed->n);
}

/* The tags of the records of journal j that belong to the scope keys: of their pairs for the pairs relations, of their groups for the via relation (a member of a group the keys have); NULL: every record */
static SiftConnTags *
journal_tags(const ScopeJournals *J, int j, const GroupTags *g)
{
	if (g->keys == NULL || J->skey[j] == InvalidAttrNumber)
		return NULL;
	return j == 2 ? sift_conn_tags_lazy(J->skey[j], groups_fill, (void *) g) : sift_conn_tags(J->skey[j], g->keys, g->nkeys, g->km);
}

/*
 * The union of the changed keys of the journals in k[0..n) and the members of the groups of k[1]; of the pairs of the scope keys only (NULL: of every key). The pairs inserted for the keys read are
 * known from the journals of the pairs relations and, when the via relation's records are tagged by group, from those of it: a member added to a group of the keys is expected to have a pair (the
 * members of a changed group are not told apart before their pairs are read, none is expected to have one: a lower bound of the patch).
 */
static SiftConnWhy
journals_changed(const ScopeJournals *J, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *out)
{
	SiftConnKeys k[SIFT_SCOPE_JOURNALS] = {{0}};
	SiftConnWhy why = SIFT_CONN_OK;
	MemberSet	ms = {.cap = cap};
	GroupTags	g = {J, snap, keys, nkeys, km, &stamp[1], &k[1]};
	SiftConnTags *via_tags = NULL;

	for (int j = 0; j < J->n && why == SIFT_CONN_OK; j++)
	{
		SiftConnTags *tags = journal_tags(J, j, &g);
		SiftConnStamp from = sift_scope_journal_read_stamp(J->index, &stamp[j], snap);

		why = sift_conn_changed_by(J->rel[j], J->jidx[j], &from, snap, cap, true, tags, &k[j]);
		via_tags = j == 2 ? tags : via_tags;
	}
	if (why == SIFT_CONN_OK && J->n == 1)
	{
		*out = k[0];
		return why;
	}
	if (why == SIFT_CONN_OK)
	{
		bool		via_added = via_tags != NULL && via_tags->fill == NULL && !via_tags->all && !via_tags->saw_untagged;

		ms.space = Min(64, Max(cap, 1));
		ms.m = palloc(ms.space * sizeof(int64));
		sift_u64set_init(&ms.seen, ms.space);
		sift_u64set_init(&ms.grouped, ms.space);
		for (int j = 0; j < J->n; j += 2)
			for (uint32 i = 0; i < k[j].n; i++)
				members_add(&ms, k[j].keys[i]);
		group_members(J, &k[1], snap, &ms);
		sift_u64set_free(&ms.seen);
		ms.n = sift_conn_keys_sort_unique(ms.m, ms.n);
		if (ms.over)
			why = SIFT_CONN_OVERFLOW;
		else
		{
			*out = (SiftConnKeys) {.keys = ms.m,.kept = palloc0(Max(ms.n, 1) * sizeof(bool)),.added = palloc0(Max(ms.n, 1) * sizeof(bool)),.n = ms.n,.cap = ms.n};
			for (uint32 i = 0, a = 0, b = 0; i < ms.n; i++)
			{
				bool		from_0,
							from_2;

				for (; a < k[0].n && k[0].keys[a] < ms.m[i]; a++)
					;
				for (; b < k[2].n && k[2].keys[b] < ms.m[i]; b++)
					;
				from_0 = a < k[0].n && k[0].keys[a] == ms.m[i];
				from_2 = b < k[2].n && k[2].keys[b] == ms.m[i];
				out->added[i] = (from_0 && k[0].added[a]) || (via_added && from_2 && k[2].added[b]);
				out->kept[i] = !sift_u64set_has(&ms.grouped, (uint64) ms.m[i]) && (!from_0 || k[0].kept[a]) && (!from_2 || k[2].kept[b]);
			}
		}
		sift_u64set_free(&ms.grouped);
	}
	for (int j = 0; j < J->n; j++)
		sift_conn_keys_free(&k[j]);
	if (why != SIFT_CONN_OK && ms.m != NULL)
		pfree(ms.m);
	return why;
}

SiftConnWhy
sift_scope_changed(Relation index, int scope, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *out)
{
	ScopeJournals J;
	SiftConnWhy why = SIFT_CONN_NO_JOURNAL;

	*out = (SiftConnKeys) {0};
	if (journals_open(index, scope, AccessShareLock, &J))
		why = journals_changed(&J, stamp, snap, cap, keys, nkeys, km, out);
	journals_close(&J);
	return why;
}

/* The tag of the journal index if hop j of the scope is the journal's relation and the journal's first column the column that hop journals: the declaration resolved by names, nothing locked */
static AttrNumber
hop_tagatt(const SiftScopeSpec *s, int j, Oid fact, Relation heap, Relation index)
{
	const SiftScopeRel *r = j == 0 ? &s->rel : j == 1 ? s->joined : s->via;
	Oid			relid = (r->schema != NULL || OidIsValid(fact)) ? sift_conn_relation_oid(fact, r->schema, r->name, NoLock, true) : InvalidOid;
	AttrNumber	a,
				b;

	if (relid != RelationGetRelid(heap))
		return InvalidAttrNumber;
	a = get_attnum(RelationGetRelid(heap), r->a);
	b = get_attnum(RelationGetRelid(heap), r->b);
	if (a <= 0 || b <= 0 || index->rd_index->indkey.values[0] != (j == 2 ? b : a) || sift_conn_index_column(index, j == 2 ? a : b) == InvalidAttrNumber)
		return InvalidAttrNumber;
	return j == 2 ? a : b;
}

/* The scope declaration of the ready, valid index owner as its pg_class row holds it, NULL when it has none or is neither sift_col nor sift_scope */
static char *
owner_scope_text(Oid owner, Oid am, Oid *fact)
{
	HeapTuple	itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(owner));
	Form_pg_index ix;
	AttrNumber	member = InvalidAttrNumber;
	HeapTuple	ctup;
	Oid			owner_am;
	char	   *text = NULL;
	bool		isnull;
	Datum		opts;

	if (!HeapTupleIsValid(itup))
		return NULL;
	ix = (Form_pg_index) GETSTRUCT(itup);
	*fact = ix->indrelid;
	if (ix->indnatts > 0)
		member = ix->indkey.values[0];
	ctup = ix->indisvalid && ix->indisready ? SearchSysCache1(RELOID, ObjectIdGetDatum(owner)) : NULL;
	ReleaseSysCache(itup);
	if (!HeapTupleIsValid(ctup))
		return NULL;
	owner_am = ((Form_pg_class) GETSTRUCT(ctup))->relam;
	opts = SysCacheGetAttr(RELOID, ctup, Anum_pg_class_reloptions, &isnull);
	if (!isnull && (owner_am == am || owner_am == sift_catalog()->scope_am))
	{
		const char *opt = owner_am == sift_catalog()->scope_am ? "pairs" : "scope";

		foreach_node(DefElem, d, untransformRelOptions(opts))
			if (strcmp(d->defname, opt) == 0)
				text = defGetString(d);
	}
	ReleaseSysCache(ctup);
	if (text != NULL && owner_am == sift_catalog()->scope_am)
	{
		char	   *attname = member > 0 ? get_attname(*fact, member, true) : NULL;

		text = attname != NULL ? psprintf("_scope: %s -> %s", quote_identifier(attname), text) : NULL;
	}
	return text;
}

/*
 * The column the first scope of owner that journals the relation heap by the first column of the journal index tags its records by (0: none does, or the index tracks no ctid: no scope
 * journal); a REINDEX of the journal, plain or concurrent,
 * keeps it. It reads the catalogs only, and locks nothing: the owner, its table and the other relations of its scopes may be dropped or rebuilt by other sessions meanwhile.
 */
AttrNumber
sift_scope_journal_tagatt(Oid owner, Relation heap, Relation index)
{
	MemoryContext cx,
				old;
	Oid			fact = InvalidOid;
	char	   *text;
	const char *err = NULL;
	SiftScopeSpecs *specs;
	AttrNumber	att = InvalidAttrNumber;

	if (!sift_col_track_ctid(index))
		return InvalidAttrNumber;
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift scope journal tag", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	text = owner_scope_text(owner, index->rd_rel->relam, &fact);
	specs = text != NULL && strcmp(text, "off") != 0 ? sift_scope_parse(text, &err) : NULL;
	for (int i = 0; specs != NULL && i < specs->n && att == InvalidAttrNumber; i++)
		for (int j = 0; j < sift_scope_njournals(specs->s[i]) && att == InvalidAttrNumber; j++)
			att = hop_tagatt(specs->s[i], j, fact, heap, index);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return att;
}

typedef struct StartJournal
{
	Relation	rel;
	Relation	jidx;
	AttrNumber	skey;
	int			ord;			/* the declaration order: of two scopes of one journal index, the first declared tags it */
} StartJournal;

static int
start_journal_cmp(const void *a, const void *b)
{
	const StartJournal *x = a;
	const StartJournal *y = b;

	if (RelationGetRelid(x->rel) != RelationGetRelid(y->rel))
		return pg_cmp_u32(RelationGetRelid(x->rel), RelationGetRelid(y->rel));
	if (RelationGetRelid(x->jidx) != RelationGetRelid(y->jidx))
		return pg_cmp_u32(RelationGetRelid(x->jidx), RelationGetRelid(y->jidx));
	return pg_cmp_s32(x->ord, y->ord);
}

/*
 * The journals of the scopes of the index, as those of the parents of a connected child are (sift_conn_start): the writers of the scope relations are held out from here to the end of the
 * statement, and an index that has one already is not locked at all. The restore of a binary upgrade starts none: the files of the indexes are the old cluster's, journals included.
 * The journal indexes of all the scopes are locked in the order of the OIDs of their relations and indexes, whatever the order of the declaration: two builds
 * whose scopes name the same relations in other orders take them in one order, and do not deadlock.
 */
void
sift_scope_start(Relation heap, Relation index, bool read_after)
{
	SiftScopeSpecs *specs = sift_scope_specs(index);
	ScopeJournals J[SIFT_SCOPE_MAX];
	StartJournal all[SIFT_SCOPE_MAX * SIFT_SCOPE_JOURNALS];
	int			nscope = specs != NULL ? specs->n : 0;
	int			n = 0;

	if (IsBinaryUpgrade)
		return;
	for (int i = 0; i < nscope; i++)
		if (journals_open(index, i, AccessShareLock, &J[i]))
			for (int j = 0; j < J[i].n; j++)
			{
				all[n] = (StartJournal) {J[i].rel[j], J[i].jidx[j], J[i].skey[j], n};
				n++;
			}
	qsort(all, n, sizeof(StartJournal), start_journal_cmp);
	for (int k = 0; k < n; k++)
	{
		if (k > 0 && RelationGetRelid(all[k].jidx) == RelationGetRelid(all[k - 1].jidx))
			continue;
		LockRelationOid(RelationGetRelid(all[k].jidx), ShareUpdateExclusiveLock);
		(void) sift_conn_enable(all[k].rel, all[k].jidx, read_after, all[k].skey);
	}
	for (int i = 0; i < nscope; i++)
		journals_close(&J[i]);
}

/*
 * Refresh: is a scope segment worth a rewrite for what its stamps say? The rule of sift_conn_stale for each scope whose journals vouch now: never filled (lineage 0), filled under a journal
 * a relation has since lost (REINDEX, TRUNCATE) or without the journals the scope has now, a journal cannot tell what changed, or the members changed since the stamps are
 * sift.col_scope_refresh_pct percent of the rows of the pairs relation, and for two paths of its via relation too (an upper bound of the distinct members: below that a read patches them).
 */
struct SiftScopeStale
{
	int			n;
	Snapshot	snap;
	Relation	index;
	Relation	heap;
	int			priced;			/* the refresh is due by what the reads paid: 0 not asked yet, 1 due, -1 not */
	int			floored;		/* the floor is stale: 0 not asked yet, 1 stale, -1 not */
	struct
	{
		ScopeJournals J;
		SiftConnStamp now[SIFT_SCOPE_JOURNALS];
		bool		vouches;
		double		members;
	}			s[SIFT_SCOPE_MAX];
};

SiftScopeStale *
sift_scope_stale_begin(Relation index, MemoryContext mcxt)
{
	SiftScopeStale *st;

	if (!sift_col_is_index(index) || sift_col_rel(index)->nscope == 0)
		return NULL;
	st = MemoryContextAllocZero(mcxt, sizeof(SiftScopeStale));
	st->n = sift_col_rel(index)->nscope;
	st->index = index;
	st->heap = table_open(index->rd_index->indrelid, AccessShareLock);
	st->snap = RegisterSnapshot(IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot());
	for (int i = 0; i < st->n; i++)
		if (journals_open(index, i, AccessShareLock, &st->s[i].J))
		{
			const ScopeJournals *J = &st->s[i].J;

			st->s[i].vouches = sift_scope_take(index, i, st->snap, st->s[i].now) == SIFT_CONN_OK;
			st->s[i].members = Max(sift_conn_rows_of(J->rel[0]) + (J->n > 1 ? sift_conn_rows_of(J->rel[2]) : 0), 1);
		}
	return st;
}

/* Half of what the refresh of every scope of the index costs, as for every maintenance step (the rows of its entity segments, the entries of its scope segments by the columns they keep and their WAL), from the directory */
static double
sift_scope_refresh_half(Relation index, const SiftDirSnapshot *dir)
{
	double		entry_columns = 0;
	uint64		rows = 0,
				entries = 0;

	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].kind == SIFT_SEG_IMMUTABLE && !sift_seg_is_scope(&dir->segs[i]))
			rows += dir->segs[i].ndocs;
	for (int i = 0; i < sift_col_rel(index)->nscope; i++)
	{
		int			kept,
					all;

		sift_scope_columns(index, sift_scope_specs(index)->s[i]->key_name, &kept, &all);
		for (int j = 0; j < dir->nsegs; j++)
			if (sift_seg_is_scope(&dir->segs[j]) && sift_seg_scope_ordinal(&dir->segs[j]) == i)
			{
				entries += dir->segs[j].ndocs;
				entry_columns += (double) dir->segs[j].ndocs * kept;
			}
	}
	return MAINT_HALF * sift_scope_refresh_price(rows, entries, entry_columns);
}

/*
 * What the reads of the index paid for the members that changed since the stamps (sift_scope_paid: what each read paid on top of the filled read, since the floor), of the scopes that vouch, and half of the
 * refresh: the rule of `stale scope` is that the first comes to the second. No read, no refresh: nobody pays for the changed members.
 */
void
sift_scope_refresh_balance(SiftScopeStale *st, uint64 *paid, double *half)
{
	SiftDirSnapshot *dir;

	*paid = 0;
	dir = sift_dir_read(st->index);
	for (int i = 0; i < st->n; i++)
		if (st->s[i].vouches)
			*paid += sift_scope_paid(st->index, &dir->meta, i);
	*half = sift_scope_refresh_half(st->index, dir);
	pfree(dir);
}

static bool
refresh_priced(SiftScopeStale *st)
{
	uint64		paid;
	double		half;

	sift_scope_refresh_balance(st, &paid, &half);
	return (double) paid >= half;
}

/* The floor of the index (col/f1/scope/floor.c) is not the journal's position any more: its lineage is another, or the pairs that changed since are many, or the reads have paid for the changed ones what the refresh costs (the entity segments have nothing stored: no floor is stale) */
static bool
scope_floor_stale(SiftScopeStale *st, const SiftMetaPageData *meta, int i)
{
	const ScopeJournals *J = &st->s[i].J;
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS];
	double		limit = st->s[i].members * sift_col_scope_refresh_pct / 100;
	SiftConnKeys keys;
	bool		many;

	if (!st->s[i].vouches)
		return false;
	sift_scope_floor_get(meta, i, stamp);
	for (int j = 0; j < SIFT_SCOPE_JOURNALS; j++)
		if (stamp[j].lineage != (j < J->n ? st->s[i].now[j].lineage : 0))
			return true;
	if (journals_changed(J, stamp, st->snap, (uint32) Max(limit, 1), NULL, 0, NULL, &keys) != SIFT_CONN_OK)
		return true;
	many = keys.n >= limit;
	sift_conn_keys_free(&keys);
	return many;
}

static bool
floor_stale(SiftScopeStale *st)
{
	SiftDirSnapshot *dir;
	bool		stored = false,
				stale = false;

	dir = sift_dir_read(st->index);
	for (int i = 0; i < dir->nsegs && !stored; i++)
		stored = dir->segs[i].kind == SIFT_SEG_IMMUTABLE && !sift_seg_is_scope(&dir->segs[i]);
	for (int i = 0; i < st->n && stored && !stale; i++)
		stale = scope_floor_stale(st, &dir->meta, i);
	pfree(dir);
	if (!stored || stale)
		return stale;
	if (st->priced == 0)
		st->priced = refresh_priced(st) ? 1 : -1;
	return st->priced > 0;
}

/* Is the floor of the index stale (asked once for the whole index: it is not the stamp of a segment) */
bool
sift_scope_floor_stale(SiftScopeStale *st)
{
	if (st->floored == 0)
		st->floored = floor_stale(st) ? 1 : -1;
	return st->floored > 0;
}

bool
sift_scope_stale(SiftScopeStale *st, const SiftColSegment *seg)
{
	return (seg->entry.flags & SIFT_SEG_SCOPE) && sift_scope_floor_stale(st);
}

void
sift_scope_stale_end(SiftScopeStale *st)
{
	table_close(st->heap, NoLock);
	UnregisterSnapshot(st->snap);
	for (int i = 0; i < st->n; i++)
		journals_close(&st->s[i].J);
}
