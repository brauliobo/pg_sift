#include "postgres.h"

#include "core/build_guard.h"
#include "core/maint/rescan_start.h"
#include "core/shm/dsmreg.h"
#include "core/maint/sched.h"
#include "postmaster/bgworker.h"
#include "storage/ipc.h"

void
sift_maint_check_worker_build(void)
{
	const char *build = MyBgworkerEntry->bgw_extra + SIFT_BGW_BUILD_OFFSET;
	const char *local_build = sift_dsm_code_id();
	pg_atomic_uint32 *incompatible;

	if (strncmp(build, local_build, SIFT_DSM_CODE_ID_BYTES) == 0)
		return;
	if (build[0] != '\0')
	{
		incompatible = sift_dsm_find_build("sift_maint", build, NULL);
		if (incompatible != NULL && pg_atomic_exchange_u32(incompatible, 1) != 0)
			proc_exit(0);
	}
	ereport(LOG, (errmsg("sift: maintenance worker build %s differs from scheduler build %.15s", local_build, build),
				  errhint("Restart PostgreSQL to load the same pg_sift library in all processes.")));
	proc_exit(0);
}
