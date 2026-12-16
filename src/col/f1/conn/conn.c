/*
 * col/f1/conn/conn.c - the change protocol of connected indexes (col/f1/conn/conn.h, docs/COL-CONNECT.md): the key journal a parent index keeps once a child index is connected to it, the
 * stamp a derivation takes, and the set of keys that changed since a stamp.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_class.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "access/transam.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_type_d.h"
#include "storage/lmgr.h"
#include "port/pg_bitutils.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f1/am.h"
#include "col/pg.h"
#include "col/f1/conn/conn.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/cmp.h"
#include "core/depend.h"
#include "core/errctx.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/f1/tomb/tomb.h"

/* A stamp older than this many transaction ids is not compared with a current one: the comparison of two ids wraps at 2^31 and the journal drops records past this */
#define CONN_AGE_MAX	(1U << 30)

/*
 * What this backend knows of the journals it writes: the lineage of an index (0: none), kept in the state the relcache entry of the index holds for the access method, which the relcache
 * frees when it invalidates the entry (the transaction that connects a child invalidates it, and a writer takes its lock on the table after that transaction ended: the table lock it holds
 * out until then). It follows the entry by itself: a relcache callback would take one of the ten slots a backend has for all its libraries (scripts/check/relcache-slots.sh), and a
 * syscache one would not hear that invalidation, which changes no row of pg_class.
 */
/* The lineage of the journal of the index, read from the header page once for each use of the index until it is invalidated */
static uint64
journal_lineage(Relation index)
{
	SiftTombKeys k;
	uint64		n;
	SiftDirSnapshot *dir;
	SiftErrCtx	ctx;

	if (sift_col_rel(index)->journal_known)
		return sift_col_rel(index)->journal_lineage;
	sift_errctx_push(&ctx, RelationGetRelid(index));
	dir = sift_dir_read(index);
	if (!sift_tomb_peek_keys(index, dir, &k, &n))
		memset(&k, 0, sizeof(k));
	sift_dir_free(dir);
	sift_errctx_pop(&ctx);
	sift_col_rel(index)->journal_known = true;
	sift_col_rel(index)->journal_lineage = k.lineage;
	sift_col_rel(index)->f1->journal_tagatt = SIFT_TOMB_KEYS_TAGATT(k.flags);
	return k.lineage;
}

/* What a journal records of a member: its integer, or for a text, varchar or uuid member (a scope relation's) the word of its bytes (sift_member_hash) */
static bool
journal_word(Oid typid, Datum d, bool member, int64 *out)
{
	if (member && sift_keymap_type(typid))
	{
		*out = (int64) sift_member_hash(typid, d);
		return true;
	}
	return sift_col_int_datum(typid, d, out);
}

static bool
journal_record(Relation index, Oid keytype, Datum key, bool member, SiftTombKind kind, uint16 flags, SiftTomb *rec)
{
	int64		k;

	if (!sift_col_track_on(index) || journal_lineage(index) == 0 || !journal_word(keytype, key, member, &k))
		return false;
	*rec = (SiftTomb) {.key = SIFT_TOMB_KEYS_KEY,.xid = GetCurrentTransactionId(),.cid = sift_col_stmt_cid(),.succ = (uint64) k,.kind = kind,.flags = flags};
	return true;
}

bool
sift_conn_record(Relation index, Oid keytype, Datum key, uint16 flags, SiftTomb *rec)
{
	return journal_record(index, keytype, key, false, SIFT_TOMB_KEYCHG, flags, rec);
}

/*
 * The journal of a scope relation (col/scope/scope.h) is kept by a sift_col index with track_changes = 'ctid' whose first column is the member key: the row trigger of the index
 * calls ended for the old version of each row an UPDATE or DELETE ended (KEYCHG), its aminsert calls added for each version inserted (KEYADD, an UPDATE writes one too). Both are held
 * with the tombstones of the transaction. An index that keeps no journal ignores them.
 */
static uint16 sift_conn_key_tag(int64 key);

static void
journal_row(Relation index, Relation heap, SiftTombKind kind, Datum key, bool isnull, Datum tagkey, bool tagnull, uint16 flags)
{
	SiftTomb	rec;
	AttrNumber	att = index->rd_index->indkey.values[0],
				tagatt = sift_col_rel(index)->f1->journal_tagatt;
	int64		tagval;

	if (tagatt != InvalidAttrNumber && !tagnull && journal_word(TupleDescAttr(RelationGetDescr(heap), tagatt - 1)->atttypid, tagkey, true, &tagval))
		flags |= sift_conn_key_tag(tagval) << SIFT_TOMB_TAG_SHIFT;
	if (!isnull && journal_record(index, TupleDescAttr(RelationGetDescr(heap), att - 1)->atttypid, key, true, kind, flags, &rec))
		sift_col_tomb_hold_rec(index, &rec);
}

/* The column of the journal's tags (read from the log's header before): its value in the old version of a row */
void
sift_conn_ended_row(Relation index, Relation heap, HeapTuple old, bool hot)
{
	bool		isnull,
				tagnull = true;
	Datum		key = heap_getattr(old, index->rd_index->indkey.values[0], RelationGetDescr(heap), &isnull),
				tag = 0;

	journal_lineage(index);
	if (sift_col_rel(index)->f1->journal_tagatt != InvalidAttrNumber)
		tag = heap_getattr(old, sift_col_rel(index)->f1->journal_tagatt, RelationGetDescr(heap), &tagnull);
	journal_row(index, heap, SIFT_TOMB_KEYCHG, key, isnull, tag, tagnull, hot ? SIFT_TOMB_KEY_WITNESS : 0);
}

/* ... and in the values the index gets for a new version, which are those of its own columns */
void
sift_conn_added_row(Relation index, Relation heap, const Datum *values, const bool *isnull)
{
	AttrNumber	tagatt;
	Datum		tag = 0;
	bool		tagnull = true;

	journal_lineage(index);
	tagatt = sift_col_rel(index)->f1->journal_tagatt;
	for (int i = 0; tagatt != InvalidAttrNumber && i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == tagatt)
		{
			tag = values[i];
			tagnull = isnull[i];
		}
	journal_row(index, heap, SIFT_TOMB_KEYADD, values[0], isnull[0], tag, tagnull, 0);
}

bool
sift_conn_journal_on(Relation index)
{
	return sift_col_track_on(index) && journal_lineage(index) != 0;
}

static bool
keep_all(SiftTomb *e, void *arg)
{
	return true;
}

/*
 * The journal of the index, made if it has none; the caller has the writers out or the index hidden from them. Returns the lineage. trim: the first transaction id the records are complete from
 * (invalid: the next one).
 */
static uint64
journal_make(Relation heap, Relation index, TransactionId trim, AttrNumber tag_att)
{
	SiftTombLog *log = sift_col_log(index);
	SiftTombKeys k = {0};

	if (log == NULL)
	{
		sift_col_log_create(index);
		log = sift_col_log(index);
	}
	if (log->keys_cover && log->keys.lineage != 0)
	{
		/* a journal made before its records were tagged holds records of no tag (of every key); the ones it gets from here carry one */
		if (tag_att != InvalidAttrNumber && SIFT_TOMB_KEYS_TAGATT(log->keys.flags) == InvalidAttrNumber)
		{
			k = log->keys;
			k.flags |= (uint32) tag_att << SIFT_TOMB_KEYS_TAGATT_SHIFT;
			sift_tomb_set_keys(index, log, &k);
			CacheInvalidateRelcache(index);
		}
		return log->keys.lineage;
	}
	if (!log->keys_cover)
	{
		(void) sift_tomb_rewrite(index, log, keep_all, NULL);
		log = sift_col_log(index);
	}
	do
	{
		bool		ok = pg_strong_random(&k.lineage, sizeof(k.lineage));

		SIFT_INVARIANT(ok, "sift: could not generate a journal id");
	} while (k.lineage == 0);
	/* the records start here: a stamp of a snapshot older than the journal cannot be vouched (a change between the snapshot and now is in no record); the writers are out, so no transaction below the next id writes the table */
	k.trim = TransactionIdIsValid(trim) ? trim : ReadNextTransactionId();
	k.flags = (uint32) tag_att << SIFT_TOMB_KEYS_TAGATT_SHIFT;
	sift_tomb_set_keys(index, log, &k);
	/* a scope relation's journal holds KEYADD records: an older library refuses it */
	sift_tomb_set_format(index, sift_col_track_ctid(index) ? SIFT_COL_FORMAT_SCOPE : SIFT_COL_FORMAT_KEYJOURNAL);
	CacheInvalidateRelcache(index);
	return k.lineage;
}

static void
check_key(Relation heap, Relation index)
{
	AttrNumber	hatt;
	Oid			typid;

	if (!sift_col_track_on(index) || (sift_col_track_ctid(index) && index->rd_index->indkey.values[0] == 0))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" cannot be connected: it does not track a key column", RelationGetRelationName(index)),
						errhint("Connect to an index with track_changes naming the unique key of its table.")));
	hatt = sift_col_track_ctid(index) ? index->rd_index->indkey.values[0] : index->rd_index->indkey.values[sift_col_rel(index)->rowkey_attno - 1];
	typid = TupleDescAttr(RelationGetDescr(heap), hatt - 1)->atttypid;
	/* the journal of a scope relation (track_changes ctid) is led by its member, which may be a text, varchar or uuid column: its records hold the word of its bytes (sift_member_hash) */
	if (typid != INT2OID && typid != INT4OID && typid != INT8OID &&
		!(sift_col_track_ctid(index) && sift_keymap_column_refusal(typid, TupleDescAttr(RelationGetDescr(heap), hatt - 1)->attcollation) == NULL))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" cannot be connected: its key column is not an integer", RelationGetRelationName(index)),
						errhint("The key of the parent index is an int2, int4 or int8 column.")));
}

/* read_after: the caller reads the table under snapshots it takes after this call (a build that stamps what it reads: the first stamp is of the journal it makes) */
uint64
sift_conn_enable(Relation heap, Relation index, bool read_after, AttrNumber tag_att)
{
	SiftConnGen gen;
	SiftErrCtx	ctx;
	uint64		lineage;

	check_key(heap, index);
	/* a child that was connected before (its dependency is committed) made the journal under the lock, and every writer records since: nothing to hold out */
	if (sift_conn_children(RelationGetRelid(index)) != NIL && sift_conn_gen(index, &gen) && (tag_att == InvalidAttrNumber || sift_conn_journal_tagatt(index) != InvalidAttrNumber))
		return gen.lineage;
	/*
	 * Writers of the table are held out until the transaction ends: every transaction that wrote it before is finished, so the journal is complete from here. The log need not be
	 * complete yet (a parallel restore connects before the primary key of the table exists): nothing is vouched while it is not, and the trim of the journal moves when it becomes so.
	 */
	sift_col_drain_writers(RelationGetRelid(heap), ShareLock);
	LockRelationOid(RelationGetRelid(heap), ShareLock);
	/*
	 * A snapshot taken now sees every write before the lock, and the transactions that write after it have ids from its xmin on (the older ones are over): the journal is complete from that id for
	 * the stamp of a read under such a snapshot, which the first id after the lock (its own transaction's is below) would refuse.
	 */
	sift_errctx_push(&ctx, RelationGetRelid(index));
	lineage = journal_make(heap, index, read_after ? GetLatestSnapshot()->xmin : InvalidTransactionId, tag_att);
	sift_errctx_pop(&ctx);
	return lineage;
}

bool
sift_conn_is_consumer_edge(const SiftDependEdge *e, Oid parent_heap)
{
	const SiftCatalog *cat = sift_catalog();
	Oid			am;
	Oid			child_heap;

	if (e->deptype != DEPENDENCY_NORMAL || e->rel_subid != 0 || e->subid != 0 ||
		get_rel_relkind(e->rel) != RELKIND_INDEX)
		return false;
	am = get_rel_relam(e->rel);
	if (am != cat->col_am && am != cat->scope_am && am != cat->preagg_am)
		return false;
	child_heap = IndexGetRelation(e->rel, true);
	return OidIsValid(child_heap) && child_heap != parent_heap;
}

List *
sift_conn_children(Oid parent_index)
{
	Oid			parent_heap = IndexGetRelation(parent_index, true);
	SiftDependScan scan;
	SiftDependEdge e;
	List	   *children = NIL;

	if (!OidIsValid(parent_heap))
		return NIL;
	sift_depend_scan_begin(&scan, RelationRelationId, parent_index, true);
	while (sift_depend_scan_next(&scan, &e))
		if (sift_conn_is_consumer_edge(&e, parent_heap))
			children = lappend_oid(children, e.rel);
	sift_depend_scan_end(&scan);
	return children;
}

List *
sift_conn_build_children(Relation heap, Relation index, Oid *origin_out)
{
	Oid			origin = RelationGetRelid(index);
	List	   *children = sift_conn_children(origin);

	if (children == NIL)
	{
		Oid			swap = sift_col_swap_origin(heap, index, false);

		if (OidIsValid(swap))
		{
			origin = swap;
			children = sift_conn_children(origin);
		}
	}
	if (origin_out != NULL)
		*origin_out = origin;
	return children;
}

void
sift_conn_depend(Relation child_index, Relation parent_index)
{
	ObjectAddress child,
				parent;

	if (list_member_oid(sift_conn_children(RelationGetRelid(parent_index)), RelationGetRelid(child_index)))
		return;
	ObjectAddressSet(child, RelationRelationId, RelationGetRelid(child_index));
	ObjectAddressSet(parent, RelationRelationId, RelationGetRelid(parent_index));
	sift_depend(&child, &parent, DEPENDENCY_NORMAL);
}

void
sift_conn_connect(Relation child_index, Relation parent_heap, Relation parent_index)
{
	(void) sift_conn_enable(parent_heap, parent_index, false, InvalidAttrNumber);
	sift_conn_depend(child_index, parent_index);
}

void
sift_conn_build(Relation heap, Relation index)
{
	List	   *children = sift_conn_build_children(heap, index, NULL);
	AttrNumber	tag_att = InvalidAttrNumber;

	if (children != NIL && sift_col_track_on(index))
	{
		check_key(heap, index);
		/* a REINDEX writes the journal anew (a new file, or the index that replaces origin): its tag column is the one the scopes of its children read it by */
		foreach_oid(child, children)
			if (tag_att == InvalidAttrNumber)
				tag_att = sift_scope_journal_tagatt(child, heap, index);
		(void) journal_make(heap, index, InvalidTransactionId, tag_att);
	}
	list_free(children);
}

static bool
aged(TransactionId xmin)
{
	return !TransactionIdIsNormal(xmin) || TransactionIdPrecedes(xmin, ReadNextTransactionId() - CONN_AGE_MAX);
}

static bool
trimmed(const SiftTombKeys *k, TransactionId xmin)
{
	return TransactionIdIsNormal(k->trim) && TransactionIdPrecedes(xmin, k->trim);
}

/* The journal of the index, or why there is none for the snapshot (the log is synced and the records this backend holds back are written) */
static SiftConnWhy
journal_for(Relation heap, Relation index, Snapshot snap, SiftTombLog **log)
{
	if (snap->snapshot_type != SNAPSHOT_MVCC || IsolationIsSerializable() || !TransactionIdIsNormal(snap->xmin))
		return SIFT_CONN_SNAPSHOT;
	if (!sift_col_track_on(index) || (*log = sift_col_log_header(index)) == NULL || !(*log)->keys_cover || (*log)->keys.lineage == 0)
		return SIFT_CONN_NO_JOURNAL;
	if (!sift_col_track_ok_log(index, heap, snap, *log))
		return SIFT_CONN_NOT_COMPLETE;
	return SIFT_CONN_OK;
}

static bool gen_of(Relation index, SiftConnGen *gen);

static SiftConnWhy
take(Relation heap, Relation index, Snapshot resolve, SiftConnStamp *stamp, SiftConnGen *gen)
{
	SiftTombLog *log;
	SiftConnWhy why = journal_for(heap, index, resolve, &log);

	if (why != SIFT_CONN_OK)
		return why;
	if (trimmed(&log->keys, resolve->xmin))
		return SIFT_CONN_TRIMMED;
	*stamp = (SiftConnStamp) {.lineage = log->keys.lineage,.xmin = resolve->xmin};
	if (gen != NULL)
		(void) gen_of(index, gen);
	return SIFT_CONN_OK;
}

/* A journal is read under its own error scope: its damage is its own, not that of the index whose scope reads it */
SiftConnWhy
sift_conn_take(Relation heap, Relation index, Snapshot resolve, SiftConnStamp *stamp, SiftConnGen *gen)
{
	SiftErrCtx	ctx;
	SiftConnWhy why;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	why = take(heap, index, resolve, stamp, gen);
	sift_errctx_pop(&ctx);
	return why;
}

static bool
gen_of(Relation index, SiftConnGen *gen)
{
	SiftDirSnapshot *dir;
	SiftTombKeys k;
	uint64		n;
	bool		cover;

	sift_col_tombs_flush();
	dir = sift_dir_read(index);
	cover = sift_tomb_peek_keys(index, dir, &k, &n);
	sift_dir_free(dir);
	*gen = (SiftConnGen) {.lineage = k.lineage,.records = n,.trim = k.trim};
	return cover && k.lineage != 0;
}

bool
sift_conn_gen(Relation index, SiftConnGen *gen)
{
	SiftErrCtx	ctx;
	bool		cover;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	cover = gen_of(index, gen);
	sift_errctx_pop(&ctx);
	return cover;
}

static SiftConnWhy
vouch(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, SiftTombLog **log)
{
	SiftConnWhy why = journal_for(heap, index, snap, log);

	if (why != SIFT_CONN_OK)
		return why;
	if ((*log)->keys.lineage != stamp->lineage)
		return SIFT_CONN_LINEAGE;
	if (aged(stamp->xmin))
		return SIFT_CONN_AGED;
	if (trimmed(&(*log)->keys, stamp->xmin))
		return SIFT_CONN_TRIMMED;
	if (TransactionIdPrecedes(snap->xmin, stamp->xmin))
		return SIFT_CONN_OLDER;
	return SIFT_CONN_OK;
}

SiftConnWhy
sift_conn_vouches(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)
{
	SiftTombLog *log;
	SiftErrCtx	ctx;
	SiftConnWhy why;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	why = vouch(heap, index, stamp, snap, &log);
	sift_errctx_pop(&ctx);
	return why;
}

typedef struct KeyRec
{
	int64		key;
	bool		kept;
	bool		used;
	bool		add;			/* a record of the key is of an entry inserted */
} KeyRec;

/* The slot of the key in an open-addressing table of KeyRec (at most half full) */
static KeyRec *
key_slot(KeyRec *tab, uint32 mask, int64 key)
{
	uint32		h = (uint32) (((uint64) key * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & mask;

	while (tab[h].used && tab[h].key != key)
		h = (h + 1) & mask;
	return &tab[h];
}

#define KEY_TABLE_START	64

static KeyRec *
key_table_new(uint32 size)
{
	KeyRec	   *tab = palloc(size * sizeof(KeyRec));

	memset(tab, 0, size * sizeof(KeyRec));
	return tab;
}

/* The table with twice the slots, the keys of the old one in it */
static KeyRec *
key_table_grow(KeyRec *tab, uint32 *mask)
{
	uint32		nmask = *mask * 2 + 1;
	KeyRec	   *grown = key_table_new(nmask + 1);

	for (uint32 i = 0; i <= *mask; i++)
		if (tab[i].used)
			*key_slot(grown, nmask, tab[i].key) = tab[i];
	pfree(tab);
	*mask = nmask;
	return grown;
}

static uint64
inserted_since(Relation index, const SiftConnStamp *stamp)
{
	SiftDirSnapshot *dir;
	const SiftColSchema *schema;
	uint64		since = 0;

	sift_col_f1_flush_held();
	schema = sift_col_rel(index)->schema;
	dir = sift_dir_read(index);
	for (int i = 0; i < dir->nsegs; i++)
	{
		const SiftSegEntry *e = &dir->segs[i];
		TransactionId xs;

		if (sift_tomb_is_seg(e))
			continue;
		if (e->kind == SIFT_SEG_IMMUTABLE)
			since += !sift_seg_xstamp(e, &xs) || TransactionIdFollows(xs, stamp->xmin) ? e->ndocs : 0;
		else if (sift_seg_is_wbuf(e))
			since += sift_cwbuf_inserted_since(index, e, schema, stamp->xmin);
	}
	sift_dir_free(dir);
	return since;
}

uint64
sift_conn_inserted_rows(Relation heap, Relation index, const SiftConnStamp *stamp)
{
	SiftErrCtx	ctx;
	uint64		since;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	since = inserted_since(index, stamp);
	sift_errctx_pop(&ctx);
	return since;
}

static uint32
horizon_of(Relation index)
{
	SiftDirSnapshot *dir;
	uint32		horizon;

	sift_col_f1_flush_held();
	dir = sift_dir_read(index);
	horizon = dir->meta.inserted;
	for (int i = 0; i < dir->nsegs; i++)
		if (sift_seg_is_wbuf(&dir->segs[i]))
		{
			uint64		rows,
						pages;

			sift_cwbuf_summary(index, &dir->segs[i], &rows, &pages);
			horizon += (uint32) rows;
		}
	sift_dir_free(dir);
	return horizon;
}

uint32
sift_conn_horizon(Relation index)
{
	SiftErrCtx	ctx;
	uint32		horizon;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	horizon = horizon_of(index);
	sift_errctx_pop(&ctx);
	return horizon;
}

typedef enum ConnRead
{
	CONN_CHANGED,
	CONN_HEAP_CHANGED,
	CONN_MOVED
} ConnRead;

static SiftConnWhy changed_keys(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool adds, ConnRead mode, SiftConnTags *tags,
								SiftErrCtx *journal, SiftConnKeys *out);

static SiftConnWhy
changed_by(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool adds, ConnRead mode, SiftConnTags *tags, SiftConnKeys *out)
{
	SiftErrCtx	ctx;
	SiftConnWhy why;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	why = changed_keys(heap, index, stamp, snap, cap, adds, mode, tags, &ctx, out);
	sift_errctx_pop(&ctx);
	return why;
}

SiftConnWhy
sift_conn_changed_by(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool adds, SiftConnTags *tags, SiftConnKeys *out)
{
	return changed_by(heap, index, stamp, snap, cap, adds, CONN_CHANGED, tags, out);
}

SiftConnWhy
sift_conn_changed(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out)
{
	return changed_by(heap, index, stamp, snap, cap, false, heap_rows ? CONN_HEAP_CHANGED : CONN_CHANGED, NULL, out);
}

SiftConnWhy
sift_conn_moved(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, SiftConnKeys *out)
{
	return changed_by(heap, index, stamp, snap, cap, false, CONN_MOVED, NULL, out);
}

static uint16
sift_conn_key_tag(int64 key)
{
	return 1 + (((uint64) key * UINT64CONST(0x9E3779B97F4A7C15)) >> 50) % SIFT_TOMB_TAG_MAX;
}

/* more keys than this tag a good part of the tags there are */
#define CONN_TAGS_MAX_KEYS	2048

void
sift_conn_tags_add(SiftConnTags *t, const int64 *keys, uint32 nkeys)
{
	t->all |= t->n + nkeys > CONN_TAGS_MAX_KEYS;
	t->n += nkeys;
	for (uint32 i = 0; i < nkeys && !t->all; i++)
	{
		uint16 tag = sift_conn_key_tag(keys[i]);

		t->map[tag / 8] |= 1 << (tag % 8);
		sift_journal_tag_set(t->page_tags, tag);
	}
}

SiftConnTags *
sift_conn_tags_lazy(AttrNumber att, void (*fill) (SiftConnTags *tags, void *arg), void *arg)
{
	SiftConnTags *t = palloc0(sizeof(SiftConnTags));

	t->att = att;
	t->fill = fill;
	t->arg = arg;
	return t;
}

/* The tags of the records of the scope keys: a record is tagged by the key's integer or, for a text, varchar or uuid key (the codes of km), by the word of its bytes */
SiftConnTags *
sift_conn_tags(AttrNumber att, const int64 *keys, uint32 nkeys, SiftKeyMap *km)
{
	SiftConnTags *t;

	if (nkeys > CONN_TAGS_MAX_KEYS)
		return NULL;
	t = sift_conn_tags_lazy(att, NULL, NULL);
	if (km == NULL)
		sift_conn_tags_add(t, keys, nkeys);
	else
	{
		sift_keymap_hold(km);
		for (uint32 i = 0; i < nkeys; i++)
		{
			int64		word = (int64) sift_keymap_member_hash(km, keys[i]);

			sift_conn_tags_add(t, &word, 1);
		}
		sift_keymap_release(km);
	}
	return t;
}

AttrNumber
sift_conn_journal_tagatt(Relation index)
{
	journal_lineage(index);
	return sift_col_rel(index)->f1->journal_tagatt;
}

/*
 * Is the record one of the keys of tags: it has none of its own, or the journal is tagged by another column than the tags are of, or its tag is one of the keys'. journal: the error
 * scope of the journal read, set aside while fill reads the relations of the keys
 */
static bool
tag_wanted(SiftConnTags *tags, SiftErrCtx *journal, const SiftTombLog *log, uint16 flags)
{
	uint16		tag = SIFT_TOMB_TAG(flags);

	if (tags == NULL)
		return true;
	if (tag == 0 || tags->att != SIFT_TOMB_KEYS_TAGATT(log->keys.flags))
	{
		tags->saw_untagged = true;
		return true;
	}
	if (tags->fill != NULL)
	{
		void		(*fill) (SiftConnTags *, void *) = tags->fill;

		tags->fill = NULL;
		sift_errctx_pop(journal);
		fill(tags, tags->arg);
		sift_errctx_push(journal, journal->relid);
	}
	return tags->all || (tags->map[tag / 8] & (1 << (tag % 8))) != 0;
}

typedef struct KeySet
{
	KeyRec	   *tab;
	uint32		mask;
	uint32		n;				/* distinct keys */
	uint64		nkept;			/* the records of updates that kept the key (moved_only), left out: each is the entry an update wrote for a key the index held, whether or not it committed */
} KeySet;

/* Adds the key of a record to the set */
static void
keyset_add(KeySet *ks, const SiftTomb *rec, bool keeps)
{
	KeyRec	   *slot = key_slot(ks->tab, ks->mask, (int64) rec->succ);

	if (slot->used)
	{
		slot->kept &= keeps;
		slot->add |= rec->kind == SIFT_TOMB_KEYADD;
		return;
	}
	if ((ks->n + 1) * 2 > ks->mask + 1)
	{
		ks->tab = key_table_grow(ks->tab, &ks->mask);
		slot = key_slot(ks->tab, ks->mask, (int64) rec->succ);
	}
	*slot = (KeyRec) {(int64) rec->succ, keeps, true, rec->kind == SIFT_TOMB_KEYADD};
	ks->n++;
}

/*
 * The distinct keys of the journal records of the log that count (see changed_by), up to cap + 1. The records are read one at a time, those of a long journal from the runs of the log:
 * what the read holds is the table of the keys and one block of a run, whatever the number of records.
 */
static KeySet
journal_keys(Relation index, SiftTombLog *log, const SiftConnStamp *stamp, uint32 cap, bool adds, ConnRead mode, SiftConnTags *tags, SiftErrCtx *journal)
{
	KeySet		ks = {.tab = key_table_new(KEY_TABLE_START),.mask = KEY_TABLE_START - 1};
	MemoryContext walkcx = AllocSetContextCreate(CurrentMemoryContext, "sift key journal walk", ALLOCSET_SMALL_SIZES);
	SiftTombKeyWalk walk;
	SiftJournalWalk *pages = NULL;
	const SiftTomb *rec;
	TransactionId last = InvalidTransactionId;
	bool		last_void = false;

	SiftMemTracker mt_col_conn_changed;

	sift_mem_init_sub(&mt_col_conn_changed, "col_conn_changed", walkcx, false, 32 * 1024);
	if (tags != NULL || adds)
	{
		const bool filter = tags != NULL && !tags->fill && !tags->all && tags->att == SIFT_TOMB_KEYS_TAGATT(log->keys.flags);

		pages = sift_journal_begin(index, log, stamp->xmin, filter ? tags->page_tags : NULL, walkcx);
	}
	else
		sift_tomb_key_begin(&walk, sift_col_log(index), SIFT_TOMB_KEYS_KEY, walkcx);
	for (uint64 i = 0; ks.n <= cap && (rec = pages ? sift_journal_next(pages) : sift_tomb_key_next(&walk)) != NULL; i++)
	{
		const bool	witness = (rec->flags & SIFT_TOMB_KEY_WITNESS) != 0;
		const bool	keeps = (rec->flags & SIFT_TOMB_KEPT) != 0;

		if ((i & 1023) == 0)
			sift_mem_assert_within(&mt_col_conn_changed);
		if ((rec->kind != SIFT_TOMB_KEYCHG && !(adds && rec->kind == SIFT_TOMB_KEYADD)) || TransactionIdPrecedes(rec->xid, stamp->xmin) ||
			(witness && mode != CONN_HEAP_CHANGED) || !tag_wanted(tags, journal, log, rec->flags))
			continue;
		if (mode == CONN_MOVED && keeps)
		{
			ks.nkept++;
			continue;
		}
		if (rec->xid != last)
		{
			last = rec->xid;
			last_void = sift_xid_state(last) == SIFT_XID_ABORTED;
		}
		if (!last_void)
			keyset_add(&ks, rec, keeps || witness);
	}
	if (!pages)
		sift_tomb_key_end(&walk);
	MemoryContextDelete(walkcx);
	return ks;
}

/* adds: the keys of the records of inserted entries (KEYADD, a scope relation's journal) are in the set as well as those of ended ones; tags: only those of the pairs of the keys it names; CONN_MOVED skips and counts updates that wrote a replacement entry under the same key */
static SiftConnWhy
changed_keys(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool adds, ConnRead mode, SiftConnTags *tags, SiftErrCtx *journal,
			 SiftConnKeys *out)
{
	SiftTombLog *log;
	SiftConnWhy why = vouch(heap, index, stamp, snap, &log);
	KeySet		ks;
	KeyRec	   *tab;
	int64	   *keys;
	bool	   *kept,
			   *added;
	uint32		nk;

	*out = (SiftConnKeys) {0};
	if (why != SIFT_CONN_OK)
		return why;
	ks = journal_keys(index, log, stamp, cap, adds, mode, tags, journal);
	tab = ks.tab;
	nk = ks.n;
	if (nk > cap)
	{
		pfree(tab);
		return SIFT_CONN_OVERFLOW;
	}
	keys = nk > 0 ? palloc(nk * sizeof(int64)) : NULL;
	kept = nk > 0 ? palloc(nk * sizeof(bool)) : NULL;
	added = nk > 0 ? palloc(nk * sizeof(bool)) : NULL;
	for (uint32 i = 0, w = 0; w < nk; i++)
		if (tab[i].used)
			keys[w++] = tab[i].key;
	if (nk > 1)
		sift_sort_i64(keys, nk);
	for (uint32 i = 0; i < nk; i++)
	{
		kept[i] = key_slot(tab, ks.mask, keys[i])->kept;
		added[i] = key_slot(tab, ks.mask, keys[i])->add;
	}
	pfree(tab);
	*out = (SiftConnKeys) {.keys = keys,.kept = kept,.added = added,.n = nk,.cap = nk,.nkept = ks.nkept};
	return SIFT_CONN_OK;
}

bool
sift_conn_has(const SiftConnKeys *k, int64 key)
{
	return sift_set_meets_i64(k->keys, k->n, key, key);
}

void
sift_conn_keys_free(SiftConnKeys *k)
{
	if (k->keys)
		pfree(k->keys);
	if (k->kept)
		pfree(k->kept);
	if (k->added)
		pfree(k->added);
	*k = (SiftConnKeys) {0};
}

const char *
sift_conn_why_name(SiftConnWhy why)
{
	static const char *const names[] = {"ok", "no journal", "log not complete", "other lineage", "trimmed", "snapshot", "snapshot older than the stamp", "stamp aged", "too many changed keys"};

	return names[why];
}
