#include "postgres.h"

#include "access/genam.h"
#include "access/xact.h"
#include "nodes/pg_list.h"
#include "utils/inval.h"
#include "utils/memutils.h"

#include "col/api/journal.h"
#include "col/f2/lookup/decl.h"
#include "col/am/int.h"
#include "col/f2/rel_ops.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/v2.h"
#include "core/dispatch.h"
#include "core/limits.h"
#include "core/sift.h"

int
sift_f2_max_leaves(void)
{
	return (int) sift_limit(f2_leaves, SIFT_F2_MAX_COLS);
}

void
sift_f2_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names)
{
	const char *preagg = sift_col_options_preagg(index);
	SiftPreaggDecl decl;
	bool		off;
	const char *bad;

	sift_col_parse_compression(index, names, r->schema->ncols, NULL);
	bad = sift_preagg_decl_parse(preagg, r->schema, true, &decl, &off);
	if (bad != NULL)
		sift_col_option_error("preagg", preagg, bad);
}

/*
 * The hash of the leaves a DDL statement gave an index is the catalog's (pg_attribute, reloptions), which a rollback takes back, and the metapage's, which it does not. So the
 * metapage takes it at commit (a PREPARE is refused: ROLLBACK PREPARED could not take it back): until then the transaction reads it from here, and an abort of the transaction or of the subtransaction that set it forgets it.
 */
typedef struct PendingHash
{
	Oid			index;
	uint32		hash;
	SubTransactionId subid;
	SubTransactionId superseded_by;	/* a REINDEX of this subtransaction wrote the metapage anew: its abort brings the hash back (Invalid: in force) */
} PendingHash;

static List *pending_hashes;	/* in TopTransactionContext, the newest first */

static const PendingHash *
pending_hash_of(Oid index)
{
	foreach_ptr(PendingHash, p, pending_hashes)
		if (p->index == index && p->superseded_by == InvalidSubTransactionId)
			return p;
	return NULL;
}

static void
pending_hashes_write(void)
{
	List	   *done = NIL;

	foreach_ptr(PendingHash, p, pending_hashes)
	{
		Relation	index;

		if (p->superseded_by != InvalidSubTransactionId || list_member_oid(done, p->index) || (index = try_index_open(p->index, NoLock)) == NULL)
			continue;
		sift_col_meta_set_schema_hash(index, p->hash);
		index_close(index, NoLock);
		done = lappend_oid(done, p->index);
	}
}

static void
pending_hashes_xact(XactEvent event, void *arg)
{
	if (pending_hashes == NIL)
		return;
	if (event == XACT_EVENT_PRE_PREPARE)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("cannot PREPARE a transaction that renamed a column or changed the options of a sift_col index"),
						errhint("Commit the ALTER in its own transaction, then run the prepared work.")));
	if (event == XACT_EVENT_PRE_COMMIT)
		pending_hashes_write();
	pending_hashes = NIL;
}

static void
pending_hashes_subxact(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	foreach_ptr(PendingHash, p, pending_hashes)
	{
		if (p->superseded_by == mySubid)
			p->superseded_by = event == SUBXACT_EVENT_ABORT_SUB ? InvalidSubTransactionId : parentSubid;
		if (p->subid != mySubid)
			continue;
		if (event == SUBXACT_EVENT_ABORT_SUB)
			pending_hashes = foreach_delete_current(pending_hashes, p);
		else
			p->subid = parentSubid;
	}
}

void
sift_f2_schema_hash_forget(Relation index)
{
	foreach_ptr(PendingHash, p, pending_hashes)
		if (p->index == RelationGetRelid(index) && p->superseded_by == InvalidSubTransactionId)
			p->superseded_by = GetCurrentSubTransactionId();
}

static void
schema_hash_defer(Relation index, uint32 hash)
{
	static bool hooked;
	MemoryContext old = MemoryContextSwitchTo(TopTransactionContext);
	PendingHash *p = palloc(sizeof(PendingHash));

	if (!hooked)
	{
		sift_xact_callback(pending_hashes_xact, NULL);
		sift_subxact_callback(pending_hashes_subxact, NULL);
		hooked = true;
	}
	sift_xact_touch();
	*p = (PendingHash) {RelationGetRelid(index), hash, GetCurrentSubTransactionId(), InvalidSubTransactionId};
	pending_hashes = lcons(p, pending_hashes);
	MemoryContextSwitchTo(old);
}

bool
sift_f2_stored_layout(Relation index, uint32 *hash, uint32 *flags)
{
	SiftColMetaPageData meta;
	const PendingHash *p;

	if (index->rd_rel->relkind == RELKIND_PARTITIONED_INDEX || RelationGetNumberOfBlocks(index) == 0)
		return false;
	(void) sift_col_open_meta(index, &meta);
	p = pending_hash_of(RelationGetRelid(index));
	*hash = p != NULL ? p->hash : meta.schema_hash;
	*flags = (meta.state_flags & SIFT_META_FLAG_QUARANTINED) ? SIFT_META_QUARANTINED : 0;
	return true;
}

/*
 * The hash the leaves of the schema had while the column at attno was called from: the leaves kept under the name of a column begin with it (the paths of a jsonb column, the lengths of an
 * array, the flag of a connection), and a part names no column, so the hash is all a Format 2.0 index keeps of the names.
 */
static uint32
hash_named_before(MemoryContext cx, const SiftColSchema *s, int attno, const char *from, const char *to)
{
	SiftColDef *defs = MemoryContextAlloc(cx, s->ncols * sizeof(SiftColDef));
	size_t		tolen = strlen(to);

	memcpy(defs, s->cols, s->ncols * sizeof(SiftColDef));
	for (int i = 0; i < s->ncols; i++)
		if (defs[i].attno == attno && strncmp(defs[i].path, to, tolen) == 0)
			defs[i].path = psprintf("%s%s", from, defs[i].path + tolen);
	return sift_cschema_create(cx, defs, s->ncols)->hash;
}

bool
sift_f2_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to)
{
	if (hash_named_before(CurrentMemoryContext, schema, attno, from, to) != hash)
		return false;
	schema_hash_defer(index, schema->hash);
	return true;
}

bool
sift_f2_take_leaves(Relation index)
{
	if (sift_f2_holds_rows(index))
		return false;
	schema_hash_defer(index, sift_col_rel(index)->schema->hash);
	CacheInvalidateRelcache(index);
	return true;
}

void
sift_f2_alter_check(Relation index, Datum before)
{
	sift_col_warn_f2_deprecated_relopts(index, before);
	sift_list_lookup_journal_alter(index, before);
	sift_list_lookup_reset(index, before);
	sift_col_alter_reconcile(index);
}
