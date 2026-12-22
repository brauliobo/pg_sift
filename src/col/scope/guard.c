/*
 * col/scope/guard.c - the journals of a scope (which index is one) and what a scope declaration needs of the relations and the journals it names, said when the index is made or altered (col/scope/decl.c asks): the journal that is
 * not one, the notices for a relation that makes some reads run as written, the journal that a scope index depends on, and an index whose segments were written without the declaration it
 * has now.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/scope/scope.h"
#include "core/catname.h"
#include "core/catalog.h"
#include "core/depend.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"

/* The predicate of an index as an implicit-AND list over Vars of varno 1 (a copy), NIL for a plain one */
List *
sift_scope_index_predicate(Oid indexoid)
{
	Relation	idx = index_open(indexoid, AccessShareLock);
	List	   *pred = list_copy(RelationGetIndexPredicate(idx));

	index_close(idx, AccessShareLock);
	return pred;
}

/* How well the journal serves a read of the scope key: its records tagged by the key (a read of the changes of some keys walks only theirs), untagged (the first scope it serves tags it), tagged by another column (a read walks all of them) */
static int
journal_rank(Relation idx, AttrNumber scope_key)
{
	const AttrNumber tag = sift_conn_journal_tagatt(idx);

	return tag == scope_key ? 2 : tag == InvalidAttrNumber ? 1 : 0;
}

/* A journal index by its catalog entry: ready, valid (or made by the statement), track_changes = 'ctid', the member its first column and the scope key one of its columns */
static bool
journal_shape(Relation idx, AttrNumber member, AttrNumber scope_key)
{
	return sift_col_is_index(idx) && sift_index_ready(idx) && (idx->rd_index->indisvalid || sift_scope_journal_pending(RelationGetRelid(idx))) &&
		strcmp(sift_col_options_row_key(idx), "ctid") == 0 && idx->rd_index->indkey.values[0] == member && sift_conn_index_column(idx, scope_key) != InvalidAttrNumber;
}

/* A journal in service: of format major 1 (the key log is that format's) and not quarantined, told by a peek of block 0 that neither raises nor quarantines */
static bool
journal_healthy(Relation idx)
{
	SiftMetaPeek peek;

	if (sift_index_quarantined(idx))
		return false;
	peek = sift_meta_peek_format(idx);
	return peek.status == SIFT_FMT_KNOWN && peek.major == SIFT_FORMAT_MAJOR && !(peek.flags & SIFT_META_QUARANTINED);
}

/*
 * The journal indexes of the scope relation: journal_shape ones in service that hear of every pair; of those, the lowest oid of the best journal_rank, InvalidOid when none is in
 * service (a read joins the heap). A journal records the pairs a statement ends and inserts, so a partial one qualifies only when the predicate of the btree that defines the pairs
 * implies its predicate (every pair row is in it): else it never hears of a pair inserted outside its predicate and a read would take the member for unchanged.
 * The restore of a binary upgrade makes the dumped journal an empty index of the new default format, whose file the old one replaces when the upgrade ends: its format and its tags say
 * nothing, so the journal the scope made (its comment, which the dump keeps) is the one taken, over an index of the user's that the same test passes.
 */
static int
journal_cand_rank(Oid ioid, Relation open_idx, AttrNumber scope_key)
{
	if (IsBinaryUpgrade)
		return sift_scope_journal_managed(ioid) ? 2 : 0;
	if (open_idx != NULL)
		return journal_rank(open_idx, scope_key);
	{
		Relation	idx = index_open(ioid, AccessShareLock);
		int			rank = journal_rank(idx, scope_key);

		index_close(idx, AccessShareLock);
		return rank;
	}
}

static Oid
journal_scan(Relation rel, AttrNumber member, AttrNumber scope_key, Oid pair_btree)
{
	List	   *pair_pred = NIL;
	bool		have_pair_pred = false;
	Oid			best = InvalidOid;
	int			best_rank = -1;

	foreach_oid(ioid, RelationGetIndexList(rel))
	{
		Relation	idx;
		bool		ok;
		List	   *jpred;
		int			rank;

		if (ioid == pair_btree)
			continue;
		idx = index_open(ioid, AccessShareLock);
		ok = journal_shape(idx, member, scope_key) && (IsBinaryUpgrade || journal_healthy(idx));
		jpred = ok ? RelationGetIndexPredicate(idx) : NIL;
		if (ok && jpred != NIL)
		{
			if (!have_pair_pred)
			{
				pair_pred = sift_scope_index_predicate(pair_btree);
				have_pair_pred = true;
			}
			ok = predicate_implied_by(jpred, pair_pred, false);
		}
		if (!ok)
		{
			index_close(idx, AccessShareLock);
			continue;
		}
		/* Avoid reading the journal directory/tomb header when only one candidate exists. */
		if (!OidIsValid(best))
		{
			best = ioid;
			index_close(idx, AccessShareLock);
			continue;
		}
		if (best_rank < 0)
		{
			best_rank = journal_cand_rank(best, NULL, scope_key);
			if (best_rank == 2)
			{
				index_close(idx, AccessShareLock);
				return best;
			}
		}
		rank = journal_cand_rank(ioid, idx, scope_key);
		index_close(idx, AccessShareLock);
		if (rank == 2)
			return ioid;
		if (rank > best_rank)
		{
			best = ioid;
			best_rank = rank;
		}
	}
	return best;
}

Oid
sift_scope_journal_index(Relation rel, AttrNumber member, AttrNumber scope_key, Oid pair_btree)
{
	return journal_scan(rel, member, scope_key, pair_btree);
}

Oid
sift_scope_hop_journal(Relation rel, int hop, AttrNumber a, AttrNumber b, Oid btree)
{
	return hop == 2 ? journal_scan(rel, b, a, btree) : journal_scan(rel, a, b, btree);
}

/* What a relation of the declaration has that makes some reads run as written: said at CREATE INDEX and REINDEX, not at each read */
void
sift_scope_notice_relation(const char *key_name, const char *name, Relation rel)
{
	if (rel->rd_rel->relrowsecurity)
		ereport(NOTICE, (errmsg("scope \"%s\": \"%s\" has row-level security enabled", key_name, name),
						 errdetail("A statement of a role the policies apply to reads its join to the relation as written.")));
}

/* The sift_col indexes with a scope that depend on the index: the ones that took it for the journal (or the btree) of a relation of their scopes */
List *
sift_scope_users(Oid index)
{
	SiftDependScan scan;
	SiftDependEdge e;
	List	   *users = NIL;

	sift_depend_scan_begin(&scan, RelationRelationId, index, true);
	while (sift_depend_scan_next(&scan, &e))
	{
		if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX)
		{
			Relation	user = index_open(e.rel, AccessShareLock);

			if ((sift_col_is_index(user) || (user->rd_rel->relam == sift_catalog()->scope_am &&
				user->rd_index->indrelid != IndexGetRelation(index, true))) && sift_scope_specs(user) != NULL)
				users = lappend_oid(users, e.rel);
			index_close(user, AccessShareLock);
		}
	}
	sift_depend_scan_end(&scan);
	return users;
}

/* ALTER INDEX of a sift_col index that is the journal of a scope: it keeps its log of the pairs, or the scope index reads pairs that nothing tells it changed */
void
sift_scope_journal_alter(Relation index)
{
	if (sift_col_track_ctid(index))
		return;
	foreach_oid(user, sift_scope_users(RelationGetRelid(index)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" is the journal of a scope of index \"%s\"", RelationGetRelationName(index), get_rel_name(user)),
						errhint("The journal keeps track_changes = 'ctid': a read of the scope index learns from it which pairs changed. DROP INDEX %s first to give the scope up.", quote_identifier(sift_rel_name(user)))));
}
