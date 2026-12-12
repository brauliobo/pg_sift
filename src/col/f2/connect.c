/*
 * col/f2/connect.c - connect on an index of format major 2 (col/f2/connect.h).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/dependency.h"
#include "catalog/pg_depend.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"

#include "col/am.h"
#include "col/am/conn_route.h"
#include "col/f2/connect.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/track_hear.h"
#include "core/catalog.h"
#include "core/cmp.h"
#include "core/depend.h"
#include "core/meta_peek.h"

typedef struct ParentRef
{
	Oid			table;
	Oid			index;
	const SiftConnSpec *spec;
} ParentRef;

static int
ref_cmp(const void *a, const void *b)
{
	const ParentRef *x = a,
			   *y = b;

	return x->table != y->table ? SIFT_CMP3(x->table, y->table) : SIFT_CMP3(x->index, y->index);
}

/* The parent indexes the option names, once each, in the order of their tables and indexes: every statement that connects locks them in that order */
static int
parent_refs(Relation heap, Relation index, const SiftConnSpecs *specs, ParentRef *out)
{
	int			n = 0;

	for (int c = 0; specs != NULL && c < specs->n; c++)
	{
		Relation	parent;
		Oid			pidx = sift_conn_route_parent(heap, index, specs->c[c], &parent);
		bool		seen = false;

		for (int i = 0; i < n && !seen; i++)
			seen = out[i].index == pidx;
		if (!seen)
			out[n++] = (ParentRef) {RelationGetRelid(parent), pidx, specs->c[c]};
		table_close(parent, NoLock);
	}
	qsort(out, n, sizeof(ParentRef), ref_cmp);
	return n;
}

static void
journal_lock_error(Relation parent)
{
	ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("could not lock table \"%s\" to make the key journal of its index", RelationGetRelationName(parent)),
					errhint("Run the statement again.")));
}

/* CREATE INDEX already holds ShareLock on its child table, so reserve the parent without waiting. */
static void
reserve_for_journal(Relation parent)
{
	if (!CheckRelationLockedByMe(parent, ShareLock, true) && !ConditionalLockRelationOid(RelationGetRelid(parent), ShareUpdateExclusiveLock))
		journal_lock_error(parent);
}

/* ShareRowExclusiveLock covers trigger installation and does not queue behind parent writers. */
static void
lock_for_journal(Relation parent)
{
	if (!CheckRelationLockedByMe(parent, ShareRowExclusiveLock, true) && !sift_col_hear_lock_briefly(RelationGetRelid(parent), ShareRowExclusiveLock))
		journal_lock_error(parent);
}

/* A pass over the parent indexes: whether it has something to do to one (asked of the index under AccessShareLock, which is let go), how it locks the table first and what it does then */
typedef struct ParentPass
{
	bool		(*wanted) (Relation parent, Relation pindex);
	void		(*lock) (Relation parent);
	void		(*apply) (Relation parent, Relation pindex, const SiftConnSpec *s);
} ParentPass;

static void
each_parent(Relation heap, Relation index, const ParentPass *pass)
{
	SiftConnSpecs *specs = sift_conn_specs(index);
	ParentRef	refs[SIFT_CONN_MAX_CONNECTIONS];
	int			n = parent_refs(heap, index, specs, refs);

	for (int i = 0; i < n; i++)
	{
		Relation	parent = table_open(refs[i].table, NoLock);
		Relation	pindex = index_open(refs[i].index, AccessShareLock);
		bool		wanted = pass->wanted(parent, pindex);

		index_close(pindex, AccessShareLock);
		if (wanted && pass->lock != NULL)
			pass->lock(parent);
		if (wanted && pass->apply != NULL)
		{
			pindex = index_open(refs[i].index, ShareUpdateExclusiveLock);
			pass->apply(parent, pindex, refs[i].spec);
			index_close(pindex, NoLock);
		}
		table_close(parent, NoLock);
	}
	if (specs != NULL)
		sift_conn_specs_free(specs);
}

static bool
tracking_off(Relation parent, Relation pindex)
{
	return !sift_col_track_on(pindex);
}

static void
give_key(Relation parent, Relation pindex, const SiftConnSpec *s)
{
	if (sift_col_track_on(pindex))
		return;
	sift_col_set_option(pindex, "track_changes", get_attname(RelationGetRelid(parent), get_attnum(RelationGetRelid(parent), s->parent_key), false));
}

static bool
journal_missing(Relation parent, Relation pindex)
{
	return !sift_f2_journal_ready(parent, pindex);
}

static bool
require_journal(Relation parent, Relation pindex)
{
	if (journal_missing(parent, pindex))
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("parent index \"%s\" has no current key journal", RelationGetRelationName(pindex)),
						errhint("Repair the parent journal before reindexing the connected index concurrently.")));
	return false;
}

static void
enable_journal(Relation parent, Relation pindex, const SiftConnSpec *s)
{
	sift_f2_track_install(parent, pindex, false);
	sift_f2_journal_enable(parent, pindex);
}

static const ParentPass reserve_journals = {journal_missing, reserve_for_journal, NULL};
static const ParentPass require_journals = {require_journal, NULL, NULL};
static const ParentPass give_keys = {tracking_off, NULL, give_key};
static const ParentPass enable_journals = {journal_missing, lock_for_journal, enable_journal};

/*
 * Reserve the parent tables before giving their indexes a key and keeping a lock on them. Ordinary CREATE INDEX prelocks a parent that precedes the child in OID order when that parent
 * is not already held in Share or stronger and the child is not already held in RowExclusive or stronger. Every other parent uses the conditional journal lock.
 */
void
sift_f2_connect_resolve(Relation heap, Relation index)
{
	if (strcmp(sift_col_options_connect(index), "auto") == 0)
		sift_conn_auto(heap, index);
	sift_conn_route_check_parents(heap, index, SIFT_FORMAT2_MAJOR);
	if (OidIsValid(sift_col_ric_origin(index)))
		each_parent(heap, index, &require_journals);
	else
	{
		each_parent(heap, index, &reserve_journals);
		each_parent(heap, index, &give_keys);
	}
	sift_conn_resolve(heap, index);
}

static bool
needs_journal(Oid index, Oid heap)
{
	sift_phase_visit(sift_resource_id(col_journal_connect, needs_journal_visits, count));
	SiftDependScan scan;
	SiftDependEdge e;
	bool		found = false;

	sift_depend_scan_begin(&scan, RelationRelationId, index, true);
	while (sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_NORMAL && !e.subid && !e.rel_subid &&
			(sift_col_is_index_oid(e.rel) || sift_relid_relam(e.rel) == sift_catalog()->preagg_am) &&
			IndexGetRelation(e.rel, true) != heap)
		{
			found = true;
			break;
		}
	sift_depend_scan_end(&scan);
	return found;
}

void
sift_f2_connect_build(Relation heap, Relation index)
{
	Oid			origin = RelationGetRelid(index);
	bool		wanted = needs_journal(origin, RelationGetRelid(heap));

	if (!wanted && (origin = sift_col_swap_origin(heap, index, false)) != InvalidOid)
		wanted = needs_journal(origin, RelationGetRelid(heap));
	if (wanted && sift_col_track_on(index))
		(void) sift_f2_journal_make(heap, index, false);
	if (OidIsValid(sift_col_ric_origin(index)))
		each_parent(heap, index, &require_journals);
	else
		each_parent(heap, index, &enable_journals);
}

void
sift_f2_connect_alter(Relation heap, Relation index)
{
	sift_f2_connect_resolve(heap, index);
	each_parent(heap, index, &enable_journals);
}
