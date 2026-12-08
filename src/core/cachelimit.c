#include "core/host.h"

#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "core/cachebudget.h"

#define CACHE_AUTO_MIN_KB 256

#ifdef __linux__
static uint64
read_cgroup_mem_limit(const char *path)
{
	FILE	   *f = fopen(path, "r");
	char		buf[64],
			   *end = NULL;
	unsigned long long v;

	if (f == NULL)
		return 0;
	if (fgets(buf, sizeof(buf), f) == NULL || strncmp(buf, "max", 3) == 0)
	{
		fclose(f);
		return 0;
	}
	fclose(f);
	v = strtoull(buf, &end, 10);
	return (end != buf && v >= (16ULL << 20)) ? (uint64) v : 0;
}
#endif

uint64
sift_cache_host_ram_bytes(void)
{
	static uint64 cached_ram;
	static bool probed;

	if (!probed)
	{
		long		pages = sysconf(_SC_PHYS_PAGES),
					psize = sysconf(_SC_PAGE_SIZE);
		uint64		ram = (pages > 0 && psize > 0) ? (uint64) pages * (uint64) psize : 0;

#ifdef __linux__
		uint64		cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory.max");

		if (cg == 0)
			cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory/memory.limit_in_bytes");
		if (cg > 0 && (ram == 0 || cg < ram))
			ram = cg;
#endif
		cached_ram = ram;
		probed = true;
	}
	return cached_ram;
}

int
sift_cache_auto_cap_kb(int default_kb, uint64 ram_bytes, int max_conns)
{
	uint64		per_conn_kb;

	if (default_kb <= 0 || ram_bytes == 0 || max_conns <= 0)
		return default_kb;
	per_conn_kb = (ram_bytes / 4) / (uint64) max_conns / 1024;
	if (per_conn_kb >= (uint64) default_kb)
		return default_kb;
	return (int) Max(per_conn_kb, (uint64) Min(default_kb, CACHE_AUTO_MIN_KB));
}
