/*
 * col/f2/connect.c - connect on an index of format major 2 (col/f2/connect.h).
 */
#include "postgres.h"

#include "access/table.h"
#include "access/xact.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"

#include "col/am.h"
#include "col/am/conn_route.h"
#include "col/f2/connect.h"
#include "col/f2/journal.h"
#include "col/track_hear.h"
#include "core/cmp.h"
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

/*
 * The parent table in ShareUpdateExclusiveLock, taken while this statement holds no lock of the parent index: the table before the index, as PostgreSQL locks them. It waits for (never
 * deadlocks with) a statement that holds the table and then takes the index (DROP or REINDEX INDEX CONCURRENTLY, ALTER TABLE), and holds no writer of the table out
 */
static void
reserve_for_journal(Relation parent, Oid pidx)
{
	LockRelationOid(RelationGetRelid(parent), ShareUpdateExclusiveLock);
}

/*
 * The parent table in ShareLock for the journal of its index, its old writers drained first. A statement that holds the table reserved waits: no other session holds the table in a
 * mode that conflicts with ShareLock but writers, and writers never wait for the parent index. Parent writers so run while the child reads its table, at a price: a CREATE INDEX holds the
 * child table in ShareLock while it waits here, and a transaction that wrote the parent and then writes the child closes a cycle that the deadlock detector of PostgreSQL breaks.
 * One that holds the index without the reservation (the journal went missing after the statement resolved the connection) only tries the table briefly and waits for nothing, so that a
 * statement that holds the table and waits for the index is not deadlocked
 */
static void
lock_for_journal(Relation parent, Oid pidx)
{
	Oid			table = RelationGetRelid(parent);

	if (CheckRelationOidLockedByMe(table, ShareLock, false))
		return;
	if (CheckRelationOidLockedByMe(table, ShareUpdateExclusiveLock, true) || !CheckRelationOidLockedByMe(pidx, AccessShareLock, true))
	{
		sift_col_drain_writers(table, ShareLock);
		LockRelationOid(table, ShareLock);
	}
	else if (!sift_col_hear_lock_briefly(table, ShareLock))
		ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("could not lock table \"%s\" to make the key journal of its index", RelationGetRelationName(parent)),
						errdetail("This statement gave the index its key and holds it, and a statement that holds the table may be waiting for it."), errhint("Run the statement again.")));
}

/* A pass over the parent indexes: whether it has something to do to one (asked of the index under AccessShareLock, which is let go), how it locks the table first and what it does then */
typedef struct ParentPass
{
	bool		(*wanted) (Relation parent, Relation pindex);
	void		(*lock) (Relation parent, Oid pidx);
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
			pass->lock(parent, refs[i].index);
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
key_missing(Relation parent, Relation pindex)
{
	return !sift_col_row_key_on(pindex);
}

/* An index of the parent that has not chosen its key gets the one the child joins by: the key journal records the keys of that column */
static void
give_key(Relation parent, Relation pindex, const SiftConnSpec *s)
{
	if (sift_col_row_key_on(pindex))
		return;
	sift_col_set_option(pindex, "track_changes", get_attname(RelationGetRelid(parent), get_attnum(RelationGetRelid(parent), s->parent_key), false));
	CommandCounterIncrement();
}

static bool
journal_missing(Relation parent, Relation pindex)
{
	return !sift_f2_journal_ready(parent, pindex);
}

static void
enable_journal(Relation parent, Relation pindex, const SiftConnSpec *s)
{
	sift_f2_journal_enable(parent, pindex);
}

static const ParentPass reserve_journals = {journal_missing, reserve_for_journal, NULL};
static const ParentPass give_keys = {key_missing, NULL, give_key};
static const ParentPass enable_journals = {journal_missing, lock_for_journal, enable_journal};

/*
 * The tables of the parents whose journal is to be made are reserved first, while this statement holds none of their indexes: giving a key and resolving the connection keep the index.
 * Their writers are held out only once the journal is made (sift_f2_connect_build), after the child has read its table
 */
void
sift_f2_connect_resolve(Relation heap, Relation index)
{
	if (strcmp(sift_col_options_connect(index), "auto") == 0)
		sift_conn_auto(heap, index);
	sift_conn_route_check_parents(heap, index, SIFT_FORMAT2_MAJOR);
	each_parent(heap, index, &reserve_journals);
	each_parent(heap, index, &give_keys);
	sift_conn_resolve(heap, index);
}

void
sift_f2_connect_build(Relation heap, Relation index)
{
	Oid			origin = RelationGetRelid(index);
	bool		wanted = sift_conn_children(origin) != NIL;

	if (!wanted && (origin = sift_col_swap_origin(heap, index, false)) != InvalidOid)
		wanted = sift_conn_children(origin) != NIL;
	if (wanted && sift_col_track_on(index))
		(void) sift_f2_journal_make(heap, index, false);
	each_parent(heap, index, &enable_journals);
}

void
sift_f2_connect_alter(Relation heap, Relation index)
{
	sift_f2_connect_resolve(heap, index);
	each_parent(heap, index, &enable_journals);
}
