// Aggregate execution calls the rest of libsift_rs through a table that engine init registers; a harness has no engine init.
#include "core/sift_rs_ffi.h"

__attribute__((constructor)) static void
register_agg_exec_host(void)
{
	sift_rs_agg_exec_install();
}
