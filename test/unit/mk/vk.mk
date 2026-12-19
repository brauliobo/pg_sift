# The tests of the Vulkan path that need no device: the device layer is linked with the entry points of the driver faked (agg/vk/wait), or replaced (agg/vk/local), so that
# the loss of a device, the cancel of a query and a host without a driver are run on any machine. The real device is tools/vk.
CFLAGS += -DSIFT_VULKAN

VK_LAYER = agg/vk/run.c agg/vk/mem.c agg/vk/job.c agg/vk/tab.c agg/vk/cache.c agg/vk/pipe.c agg/vk/fast.c agg/vk/dev.c agg/vk/test.c agg/vk/fin.c agg/vk/seat.c

TESTS += agg/vk/local agg/vk/seat agg/vk/wait agg/vk/sums agg/vk/cache agg/vk/bufs agg/vk/limits agg/vk/abandon col/gpu_part
LIB_agg/vk/local = agg/gpu/local.c agg/vk/seat.c
LIB_agg/vk/seat  = agg/vk/seat.c
LIB_agg/vk/wait  = $(VK_LAYER)
LIB_agg/vk/cache = $(VK_LAYER)
LIB_agg/vk/bufs  = $(VK_LAYER)
LIB_agg/vk/limits = $(filter-out agg/vk/dev.c,$(VK_LAYER))
LIB_agg/vk/abandon = $(filter-out agg/vk/run.c,$(VK_LAYER))
LIB_agg/vk/sums  = agg/vk/fin.c
LIB_col/gpu_part = col/f2/gpu/chunk.c core/par/arena.c

TESTS    += agg/gpu/worker
AUTOSTUB += agg/gpu/worker
XFLAGS_agg/gpu/worker = -D_GNU_SOURCE -Wno-unused-function
# the worker is registered with the build of its library (core/build_guard.c), which core/shm/dsmreg.c names by the code id the build writes
LIB_agg/gpu/worker = core/build_guard.c core/shm/dsmreg.c
$(B)/lib/core/shm/dsmreg.o: CFLAGS += -I$(B)/gen
$(B)/lib/core/shm/dsmreg.o: $(B)/gen/core/code_id.h

TESTS    += agg/gpu/scan
AUTOSTUB += agg/gpu/scan
XFLAGS_agg/gpu/scan = -Wno-unused-function

TESTS    += agg/gpu/emit
AUTOSTUB += agg/gpu/emit
XFLAGS_agg/gpu/emit = -Wno-unused-function

TESTS    += agg/gpu/wire_slot
AUTOSTUB += agg/gpu/wire_slot
XFLAGS_agg/gpu/wire_slot = -D_GNU_SOURCE -Wno-unused-function
LIB_agg/gpu/wire_slot    = agg/vk/cache.c agg/vk/mem.c agg/vk/run.c agg/vk/fin.c agg/vk/pipe.c
