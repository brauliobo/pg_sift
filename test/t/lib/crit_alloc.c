/* Preloaded into a server: an allocation that code of pg_sift makes inside a critical section fails, and the log says so. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void *__libc_memalign(size_t, size_t);

static volatile uint32_t *critical_sections;
static __thread int looking;

__attribute__((constructor)) static void find_server(void) {
	void *warm_up[1];
	critical_sections = dlsym(RTLD_DEFAULT, "CritSectionCount");
	backtrace(warm_up, 1);
	if (critical_sections)
		dprintf(2, "crit_alloc: watching\n");
}

/* The caller of the allocator is the first frame outside this library. */
static int refused(size_t size) {
	void *frames[8];
	Dl_info self, at;
	int refuse = 0;
	if (!critical_sections || *critical_sections == 0 || looking)
		return 0;
	looking = 1;
	dladdr((void *) refused, &self);
	for (int i = 0, n = backtrace(frames, 8); i < n; i++) {
		if (!dladdr(frames[i], &at) || at.dli_fbase == self.dli_fbase)
			continue;
		refuse = strstr(at.dli_fname, "pg_sift") != NULL;
		break;
	}
	if (refuse)
		dprintf(2, "crit_alloc: refused %zu bytes\n", size);
	looking = 0;
	return refuse;
}

void *malloc(size_t size) { return refused(size) ? NULL : __libc_malloc(size); }
void *calloc(size_t count, size_t size) { return refused(count * size) ? NULL : __libc_calloc(count, size); }
void *realloc(void *old, size_t size) { return refused(size) ? NULL : __libc_realloc(old, size); }
int posix_memalign(void **out, size_t align, size_t size) {
	if (refused(size))
		return ENOMEM;
	*out = __libc_memalign(align, size);
	return *out ? 0 : ENOMEM;
}
