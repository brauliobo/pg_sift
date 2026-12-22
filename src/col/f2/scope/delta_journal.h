/*
 * col/f2/scope/delta_journal.h - Format 2.5 persistent O(delta) journal
 *   (SEC_SCOPE_DELTA_JOURNAL, 0x0426) for small multi-partition scope refreshes.
 */
#ifndef SIFT_F2_SCOPE_DELTA_JOURNAL_H
#define SIFT_F2_SCOPE_DELTA_JOURNAL_H

#include "postgres.h"

#include "col/f2/scope/scope.h"
#include "col/f2/scope/storage.h"

extern bool sift_scope_dj_read_hdr(Relation rel, const SiftPart *part, ScopeDeltaJournalHdr *out);
extern bool sift_scope_dj_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags);
extern void sift_scope_dj_verify(Relation rel, const SiftPart *part);
extern bool sift_scope_dj_write(const SiftScopeStorage *storage, int ord, const SiftScopeMeta *old,
								const char *raw, uint32 raw_len, uint32 nkeys, uint64 gen, uint32 total_nkeys,
								SiftManifestScopeRef *ref_out, SiftPartDesc *summary, uint64 started);

#endif							/* SIFT_F2_SCOPE_DELTA_JOURNAL_H */
