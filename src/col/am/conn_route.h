/*
 * col/am/conn_route.h - the connections of a sift_col index by the format of the index: the key journal of a parent index and the checks that keep a child and its parents in one format.
 * Each format supplies the journal of its parent indexes in SiftColFormatOps.journal.
 *
 * The protocol is the one of col/f1/conn/conn.h: a derived value for a parent key is read as stored for a snapshot when the journal vouches for its stamp and the key is not in changed(S, X).
 */
#ifndef SIFT_COL_CONN_ROUTE_H
#define SIFT_COL_CONN_ROUTE_H

#include "col/api/journal.h"

typedef struct SiftColJournalOps
{
	bool		accepts_auto_key;
	bool		(*ready) (Relation heap, Relation index);
	bool		(*on) (Relation index);
	SiftConnWhy (*take) (Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
	SiftConnWhy (*vouches) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
	uint64		(*inserted_rows) (Relation heap, Relation index, const SiftConnStamp *stamp);
	SiftConnWhy (*changed) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out);
	bool		(*unchanged) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
	bool		(*state) (Relation index, uint64 *lineage, uint64 *records);
	void		(*alter) (Relation heap, Relation index);
	Datum		(*fill) (Relation index, FunctionCallInfo fcinfo);
} SiftColJournalOps;

extern Datum sift_conn_fill_none(Relation index, FunctionCallInfo fcinfo);
extern bool sift_jrnl_on(Relation index);
extern bool sift_jrnl_covers_rows(Relation heap, Relation index);
extern SiftConnWhy sift_jrnl_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
extern SiftConnWhy sift_jrnl_vouches(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
extern uint64 sift_jrnl_inserted_rows(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
/* heap_rows also includes heap changes that did not end a row key or replace an index entry. */
extern SiftConnWhy sift_jrnl_changed(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out);
extern SiftConnStamp sift_scope_journal_read_stamp(Relation rel, const SiftConnStamp *stamp, Snapshot snap);
/* A NULL stamp means the caller has no dependency on the journal contents. */
extern bool sift_jrnl_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);

typedef struct SiftConnParent
{
	Oid			table;
	Oid			index;
	const SiftConnSpec *spec;
} SiftConnParent;

extern int sift_conn_parents(Relation heap, Relation index, const SiftConnSpecs *specs, SiftConnParent *out);
/* The same, InvalidOid when no index of the parent serves it in that format now (another format's, or none): what a report of the index tells without stopping at it */
extern Oid	sift_conn_route_serving(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent);

extern Oid sift_col_repack_index_oid(const char *name);
/* ERROR unless every parent index the connections of the index name is of the format major of the index */
extern void sift_conn_route_check_parents(Relation heap, Relation index, uint16 major);

#endif							/* SIFT_COL_CONN_ROUTE_H */
