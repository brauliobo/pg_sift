#include "postgres/ffi.h"
#include "access/xact.h"
#include "utils/snapmgr.h"

SiftStatus sift_pg_commit_transaction(SiftErrBuf *err) { SIFT_LEAF_TRY(CommitTransactionCommand()); }
SiftStatus sift_pg_command_counter_increment(SiftErrBuf *err) { SIFT_LEAF_TRY(CommandCounterIncrement()); }
SiftStatus sift_pg_pop_active_snapshot(SiftErrBuf *err) { SIFT_LEAF_TRY(PopActiveSnapshot()); }
SiftStatus sift_pg_unregister_snapshot(Snapshot snap, SiftErrBuf *err) { SIFT_LEAF_TRY(UnregisterSnapshot(snap)); }
