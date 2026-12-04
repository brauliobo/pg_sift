/*
 * The allocation attributes PostgreSQL does not declare, for GCC's -fanalyzer (scripts/check/analyze.sh -include's this before any header): a block from
 * these is released with pfree(), so a use after pfree() or a second pfree() is reported; they never return NULL (an ERROR is raised instead), so a check
 * after a dereference is not taken for a possible NULL. The declarations repeat those of utils/palloc.h with attributes added; only the analyzer reads them.
 */
#if defined(__GNUC__) && !defined(__clang__) && __GNUC__ >= 11
#include <stddef.h>

struct MemoryContextData;

extern void pfree(void *pointer);

#define SIFT_PG_ALLOC(...)	__attribute__((malloc, malloc(pfree, 1), returns_nonnull, __VA_ARGS__))
extern void *palloc(size_t size) SIFT_PG_ALLOC(alloc_size(1));
extern void *palloc0(size_t size) SIFT_PG_ALLOC(alloc_size(1));
extern void *MemoryContextAlloc(struct MemoryContextData *context, size_t size) SIFT_PG_ALLOC(alloc_size(2));
extern void *MemoryContextAllocZero(struct MemoryContextData *context, size_t size) SIFT_PG_ALLOC(alloc_size(2));
extern void *MemoryContextAllocHuge(struct MemoryContextData *context, size_t size) SIFT_PG_ALLOC(alloc_size(2));
extern char *pstrdup(const char *in) SIFT_PG_ALLOC(nonnull(1));
extern char *pnstrdup(const char *in, size_t len) SIFT_PG_ALLOC(nonnull(1));
#undef SIFT_PG_ALLOC
#endif
