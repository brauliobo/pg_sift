/*
 * core/shm/segments.c - the shared memory of the unit tests (test/common/pgshim.c) keeps the rules of the server: a segment and a named segment made by one forked backend are there for the
 * next one after the first has exited, at the same handle, and each is initialized once.
 */
#include "postgres.h"

#include <sys/wait.h>
#include <unistd.h>

#include "miscadmin.h"
#include "storage/dsm.h"
#include "storage/dsm_registry.h"

#include "test/common/pgshim.h"
#include "test/common/check.h"

typedef struct Directory
{
	dsm_handle	segment;
	int			inits;
} Directory;

static void
directory_init(void *p)
{
	((Directory *) p)->inits++;
}

#if PG_VERSION_NUM >= 190000
static void
directory_init_arg(void *p, void *arg)
{
	directory_init(p);
}
#define directory_get(found)	GetNamedDSMSegment("unit_directory", sizeof(Directory), directory_init_arg, found, NULL)
#else
#define directory_get(found)	GetNamedDSMSegment("unit_directory", sizeof(Directory), directory_init, found)
#endif

static bool
backend_runs(bool (*work) (void))
{
	int			status;
	const pid_t pid = fork();

	SIFT_CHECK(pid >= 0);
	if (pid == 0)
		_exit(work() ? 0 : 1);
	return waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static bool
make_segment(void)
{
	bool		found;
	Directory  *d = directory_get(&found);
	dsm_segment *seg = dsm_create(3 * BLCKSZ, 0);

	dsm_pin_segment(seg);
	memset(dsm_segment_address(seg), 0x5a, 3 * BLCKSZ);
	d->segment = dsm_segment_handle(seg);
	return !found && d->inits == 1;
}

static bool
read_segment(void)
{
	bool		found;
	const Directory *d = directory_get(&found);
	dsm_segment *seg = dsm_attach(d->segment);
	const uint8 *bytes = seg != NULL ? dsm_segment_address(seg) : NULL;

	for (int i = 0; bytes != NULL && i < 3 * BLCKSZ; i++)
		if (bytes[i] != 0x5a)
			return false;
	return found && d->inits == 1 && bytes != NULL;
}

static bool
make_other_segment(void)
{
	bool		found;
	const Directory *d = directory_get(&found);
	dsm_segment *seg = dsm_create(BLCKSZ, 0);

	memset(dsm_segment_address(seg), 0xff, BLCKSZ);
	return found && dsm_segment_handle(seg) != d->segment;
}

int
main(void)
{
	SIFT_CHECK(backend_runs(make_segment));
	SIFT_CHECK(backend_runs(read_segment));
	SIFT_CHECK(backend_runs(make_other_segment));
	SIFT_CHECK(backend_runs(read_segment) && read_segment());
	puts("shm_segments: ok");
	return 0;
}
