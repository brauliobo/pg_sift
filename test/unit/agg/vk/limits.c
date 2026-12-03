/*
 * test_vk_limits - what the kernels need of a device (agg/vk/dev.c) with the properties of the driver faked: a device whose subgroups are smaller than the 16 slots common_ungrouped.glsl
 * reduces into is refused, one that has them is usable; and a dense job takes the fast kernel only with the accumulators its device's shared memory holds (fast_dense.comp, agg/vk/fast.c).
 */
#include "postgres.h"

#include "agg/vk/dev.c"
#include "test/common/check.h"

static uint32_t subgroup_size;
static uint32_t shared_bytes;

static void
fake_props(VkPhysicalDevice pd, VkPhysicalDeviceProperties2 *p2)
{
	VkPhysicalDeviceSubgroupProperties *sg = p2->pNext;
	VkPhysicalDeviceLimits *lim = &p2->properties.limits;

	p2->properties.apiVersion = VK_API_VERSION_1_2;
	p2->properties.deviceType = VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU;
	snprintf(p2->properties.deviceName, sizeof(p2->properties.deviceName), "fake");
	sg->subgroupSize = subgroup_size;
	sg->supportedOperations = VK_SUBGROUP_FEATURE_ARITHMETIC_BIT | VK_SUBGROUP_FEATURE_BALLOT_BIT;
	sg->supportedStages = VK_SHADER_STAGE_COMPUTE_BIT;
	lim->maxComputeWorkGroupSize[0] = 1024;
	lim->maxComputeSharedMemorySize = shared_bytes;
	lim->maxPerStageDescriptorStorageBuffers = 16;
	lim->maxPushConstantsSize = 128;
	lim->maxStorageBufferRange = UINT32_MAX;
}

static void
fake_features(VkPhysicalDevice pd, VkPhysicalDeviceFeatures2 *f2)
{
	VkPhysicalDeviceVulkan12Features *f12 = f2->pNext;
	VkPhysicalDeviceVulkan11Features *f11 = f12->pNext;

	f2->features.shaderInt64 = f2->features.shaderFloat64 = f2->features.shaderInt16 = VK_TRUE;
	f12->shaderBufferInt64Atomics = f12->shaderSharedInt64Atomics = f12->storageBuffer8BitAccess = f12->shaderInt8 = f12->shaderSubgroupExtendedTypes = VK_TRUE;
	f11->storageBuffer16BitAccess = VK_TRUE;
}

static void
fake_memory(VkPhysicalDevice pd, VkPhysicalDeviceMemoryProperties2 *mp2)
{
}

static VkResult
fake_extensions(VkPhysicalDevice pd, const char *layer, uint32_t *n, VkExtensionProperties *p)
{
	*n = 0;
	return VK_SUCCESS;
}

static Probe
probe(uint32_t subgroup, uint32_t shared)
{
	SiftVk		vk = {.vkGetPhysicalDeviceProperties2 = fake_props,.vkGetPhysicalDeviceFeatures2 = fake_features,
	.vkGetPhysicalDeviceMemoryProperties2 = fake_memory,.vkEnumerateDeviceExtensionProperties = fake_extensions};
	Probe		p;

	subgroup_size = subgroup;
	shared_bytes = shared;
	probe_device(&vk, NULL, &p);
	return p;
}

static void
test_subgroups_below_the_kernels_refused(void)
{
	const uint32_t sizes[] = {4, 8, 16, 32, 64};

	for (int i = 0; i < lengthof(sizes); i++)
	{
		Probe		p = probe(sizes[i], 32768);

		SIFT_CHECKF(p.info.usable == (sizes[i] >= 16), "a device of subgroups of %u is %susable (%s)", sizes[i], p.info.usable ? "" : "not ", p.info.why);
	}
	SIFT_CHECK(!probe(32, 16384).info.usable);
	SIFT_CHECK(probe(32, 32768).shared_bytes == 32768);
}

/* one key of span groups, loaded from column 0, and COUNT(*): 4 accumulator words a group */
static bool
dense_fast(uint32_t span, uint32_t shared)
{
	uint32_t	load[SIFT_VK_OP_WORDS] = {SIFT_VK_OP_LOAD_COL | SIFT_VK_T_I64 << 8};
	SiftVkJob	job = {.mode = SIFT_VK_DENSE,.ncols = 1,.nops = 1,.ops = load,.nkeys = 1,.key_reg = {0},.naggs = 1,.dense_span = {span},
	.where_slot = SIFT_VK_NONE8,.agg = {{.kind = SIFT_VK_AK_COUNT_STAR,.vreg = SIFT_VK_NONE8,.freg = SIFT_VK_NONE8}}};

	return sift_vk_job_is_fast(&job, shared);
}

static void
test_dense_accumulators_fit_shared_memory(void)
{
	SIFT_CHECK(dense_fast(500, 32768));
	SIFT_CHECK(!dense_fast(1000, 32768));
	SIFT_CHECK(dense_fast(1000, 40960));
	SIFT_CHECK(dense_fast(1000, SIFT_VK_SHARED_ANY));
	SIFT_CHECK(!dense_fast(1100, SIFT_VK_SHARED_ANY));
}

int
main(void)
{
	test_subgroups_below_the_kernels_refused();
	test_dense_accumulators_fit_shared_memory();
	return sift_check_summary();
}
