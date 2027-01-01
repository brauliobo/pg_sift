#include "postgres.h"

#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

#include "shim.h"
#include "bm25/query/query.h"
#include "bm25/segment/segment.h"
#include "core/cachebudget.h"
#include "core/cpu.h"
#include "core/sift.h"

typedef struct Job
{
	uint8	   *data;
	size_t		len;
	uint32		arg;
	int			mode;
	uint64		digest;
	MemoryContext mcxt;
	uint8	   *scratch;
	sift_tid   *tids;
} Job;

extern void sift_bm25_run(void *job);
extern void sift_bm25_seeds(const char *dir, MemoryContext mcxt, int *grouped);

static sift_tid out_tids[SIFT_GRP_MAXTIDS * 8 + 16];

int
LLVMFuzzerTestOneInput(const uint8_t *data, size_t size)
{
	const char *mode = getenv("FZ_MODE");
	uint64		first = 0;
	Job			j = {0};

	if (size < 6)
		return 0;
	j.mode = mode && *mode ? atoi(mode) % 4 : data[0] % 4;
	memcpy(&j.arg, data + 1, 4);
	j.len = size - 5;
	if (j.mode == 2 && j.len < 25)
		return 0;
	for (int isa = 0; isa < SIFT_NISA; isa++)
	{
		bool		ok;

		if (!sift_set_isa(isa))
			continue;
		j.mcxt = CurrentMemoryContext;
		if (j.mode == 3)
		{
			j.data = malloc(j.len);
			if (!j.data)
				abort();
			memcpy(j.data, data + 5, j.len);
		}
		else
			j.data = fz_copy(data + 5, j.len, SIFT_KERN_PAD, 64);
		if (j.mode == 2)
			fz_stream_set(j.data + 25, j.len - 25);
		if (j.mode < 2)
		{
			j.scratch = MemoryContextAllocAligned(j.mcxt, SIFT_CUR_BUF, 64, MCXT_ALLOC_ZERO);
			j.tids = out_tids;
		}
		ok = fz_try(sift_bm25_run, &j);
		free(j.data);
		pgshim_reset();
		if (!ok)
			break;
		if (isa == 0)
			first = j.digest;
		else if (j.digest != first && j.mode < 2)
			fz_bad("mode %d: ISA %d decodes differently from scalar", j.mode, isa);
	}
	sift_set_isa(SIFT_ISA_SCALAR);
	return 0;
}

int
LLVMFuzzerInitialize(int *argc, char ***argv)
{
	const char *dir = getenv("FZ_GEN");

	fz_init();
	sift_init();
	pgshim_keep();
	if (dir)
	{
		mkdir(dir, 0755);
		sift_bm25_seeds(dir, CurrentMemoryContext, &sift_grouped_min_df);
		_exit(0);
	}
	return 0;
}
