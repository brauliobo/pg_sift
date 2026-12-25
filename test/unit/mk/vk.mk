# The tests of the Vulkan path that need no device: the device layer is linked with the entry points of the driver faked (agg/vk/wait), or replaced (agg/vk/local), so that
# the loss of a device, the cancel of a query and a host without a driver are run on any machine. The real device is tools/vk.
CFLAGS += -DSIFT_VULKAN

VK_LAYER = host_pg/agg_exec_pg_core_a.c

TESTS += agg/vk/sums col/gpu_part
LIB_agg/vk/sums  = $(VK_LAYER)
LIB_col/gpu_part =

# the worker is registered with the build of its library (core/build_guard.c), which host_pg/core_entry_pg.c names by the code id the build writes
$(B)/lib/host_pg/core_entry_pg.o: CFLAGS += -I$(B)/gen
$(B)/lib/host_pg/core_entry_pg.o: $(B)/gen/core/code_id.h
