#include "postgres/ffi.h"
#include "access/multixact.h"
#include "access/transam.h"

bool sift_pg_mxid_precedes(MultiXactId a, MultiXactId b) { return MultiXactIdPrecedes(a, b); }
