#include "postgres/ffi.h"

SiftStatus sift_pg_check_interrupts(SiftErrBuf *err) { SIFT_LEAF_TRY(CHECK_FOR_INTERRUPTS()); }
