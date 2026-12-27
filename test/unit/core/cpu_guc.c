#include "postgres.h"

#include "utils/guc.h"

void
DefineCustomEnumVariable(const char *name, const char *short_desc, const char *long_desc, int *value, int boot,
						 const struct config_enum_entry *options, GucContext context, int flags,
						 GucEnumCheckHook check, GucEnumAssignHook assign, GucShowHook show)
{
	*value = boot;
	assign(boot, NULL);
}

void
sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *))
{
	*var = boot;
	assign(boot, NULL);
}
