#include "postgres/ffi.h"
#include "access/multixact.h"
#include "access/transam.h"

bool sift_pg_xid_precedes(TransactionId a, TransactionId b) { return TransactionIdPrecedes(a, b); }
bool sift_pg_xid_follows(TransactionId a, TransactionId b) { return TransactionIdFollows(a, b); }
bool sift_pg_xid_precedes_or_equals(TransactionId a, TransactionId b) { return TransactionIdPrecedesOrEquals(a, b); }
bool sift_pg_mxid_precedes(MultiXactId a, MultiXactId b) { return MultiXactIdPrecedes(a, b); }
