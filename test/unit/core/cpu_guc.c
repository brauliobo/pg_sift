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
