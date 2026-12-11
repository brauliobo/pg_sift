#ifndef SIFT_SCOPE_JOURNAL_FILL_H
#define SIFT_SCOPE_JOURNAL_FILL_H

#include "nodes/pg_list.h"
#include "utils/snapshot.h"

extern void sift_scope_journal_fill(Oid heap, const List *journals, Snapshot snap);

#endif
