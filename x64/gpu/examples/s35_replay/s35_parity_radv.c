// S35 (a119f4b5) GFX11 offline replay, adapted from the pinned #2600 fixture recipe.
// Build: gcc -O2 -Wall -Wextra s35_parity.c -o s35_parity -lvulkan -lm
// Run inside gamescope --backend headless:
//   ./s35_parity <translated.spv> <native.spv> [--parity] [--bench]

#define _GNU_SOURCE
#include <math.h>
#include <time.h>
static int reverse_create;
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

#define CHECK_VK(expr) do { \
    VkResult _r = (expr); \
    if (_r != VK_SUCCESS) { \
        fprintf(stderr, "VK ERROR %d at %s:%d: %s\n", _r, __FILE__, __LINE__, #expr); \
        exit(1); \
    } \
} while (0)

#define ARENA_VA   0x40000000ULL
#define ARENA_SIZE (48ULL * 1024 * 1024)

#define VK_UM_TAG_RADV 0x72616476756d0001ULL
#define VK_MEMORY_ALIAS_SPACE_BIT_RADV    0x80000000u
#define VK_MEMORY_ALIAS_IDENTITY_BIT_RADV 0x04000000u
#define VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN 0x2u
#define VK_UNIFIED_MEMORY_EFFECT_NOW_PENGVIN 0u

typedef struct {
    uint64_t address;
    uint64_t size;
    uint64_t pool;
    uint64_t offset;
    uint32_t flags;
    uint32_t _pad;
} VkUnifiedMemoryBindPENGVIN;

typedef VkResult (VKAPI_PTR *PFN_vkBindUnifiedMemoryPENGVIN)(
    VkDevice device, uint32_t bindCount, const VkUnifiedMemoryBindPENGVIN *pBinds,
    uint32_t effect, uint32_t *pFailedBind);

typedef struct {
    uint64_t offset;
    uint64_t size;
    void *pAddress;
    VkDeviceSize aliasSize;
    uint32_t protection;
    uint32_t unmap;
    void **ppData;
} VkUmTagRADV;

// Arena offsets (all 256-byte aligned within 48 MiB)
#define OFF_SLOT0       0x00000000u  // 8 KiB: s4 descriptor table
#define OFF_SLOT1       0x00002000u  // 4 KiB: s5 descriptor table
#define OFF_B11         0x00004000u  // 4 KiB
#define OFF_B0          0x00005000u  // 4 KiB
#define OFF_B3          0x00006000u  // 4 KiB
#define OFF_T92         0x00007000u  // 4 KiB
#define OFF_T12         0x00008000u  // 4 KiB
#define OFF_T13         0x00009000u  // 4 KiB
#define OFF_T16         0x0000A000u  // 4 KiB
#define OFF_T391        0x00010000u  // 1 MiB: tile origins (R32_UINT)
#define OFF_T37         0x00110000u  // 1 MiB: blue noise (R32_UINT, 131072 entries)
#define OFF_T151        0x00210000u  // 1 MiB: probe weights (R16G16_UINT)
#define OFF_T389        0x00310000u  // 1 MiB: half-res probe meta (R32_UINT)
#define OFF_T149        0x00500000u  // 4 MiB: probe records (12 B each)
#define OFF_T152        0x00900000u  // 16 MiB: SH coefficients (56 B each)

static uint32_t rng_s = 0x9e3779b9u;
static uint32_t xorshift(void) {
    uint32_t x = rng_s;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    rng_s = x;
    return x;
}
static float rf(float lo, float hi) {
    return lo + (hi - lo) * ((float)(xorshift() & 0xffffffu) / (float)0x1000000u);
}
static uint32_t f2u(float f) { uint32_t u; memcpy(&u, &f, 4); return u; }
static uint16_t f32_to_f16(float f) {
    uint32_t x = f2u(f);
    uint32_t s = (x >> 16) & 0x8000u;
    int32_t e = (int32_t)((x >> 23) & 0xffu) - 127 + 15;
    uint32_t m = x & 0x7fffffu;
    if (e <= 0) {
        if (e < -10) return (uint16_t)s;
        m = (m | 0x800000u) >> (1 - e);
        return (uint16_t)(s | ((m + 0x1000u) >> 13));
    }
    if (e >= 31) return (uint16_t)(s | 0x7c00u);
    return (uint16_t)(s | ((uint32_t)e << 10) | (m >> 13));
}

static void enc_cbv(uint32_t out[4], uint64_t va, uint32_t bytes) {
    out[0] = (uint32_t)va;
    out[1] = (uint32_t)((va >> 32) & 0xffffu);
    out[2] = bytes;
    out[3] = 0xFACu | (20u << 12) | (1u << 24) | (3u << 28);
}

static void enc_struct(uint32_t out[4], uint64_t va, uint32_t num_recs, uint32_t stride) {
    out[0] = (uint32_t)va;
    out[1] = (uint32_t)((va >> 32) & 0xffffu) | ((stride & 0x3fffu) << 16);
    out[2] = num_recs;
    out[3] = 0xFACu | (20u << 12) | (1u << 24) | (1u << 28);
}

static void enc_typed(uint32_t out[4], uint64_t va, uint32_t num_recs, uint32_t stride, uint32_t fmt, uint32_t oob) {
    out[0] = (uint32_t)va;
    out[1] = (uint32_t)((va >> 32) & 0xffffu) | ((stride & 0x3fffu) << 16);
    out[2] = num_recs;
    out[3] = 0xFACu | (fmt << 12) | (1u << 24) | ((oob & 3u) << 28);
}

typedef struct {
    VkImage img;
    VkDeviceMemory mem;
    VkImageView view;
    VkFormat fmt;
    uint32_t w, h, mips, bpp;
    uint32_t tsharp_sampled[8];
    uint32_t tsharp_storage[8];
} Img;

typedef struct {
    VkInstance inst;
    VkPhysicalDevice pd;
    VkDevice dev;
    VkQueue queue;
    VkCommandPool pool;
    VkCommandBuffer cmd;
    VkFence fence;
    VkQueryPool qpool;
    float ts_period;
    VkPhysicalDeviceMemoryProperties mem_props;
    size_t sampled_desc_sz;
    size_t storage_desc_sz;

    PFN_vkSetDebugUtilsObjectTagEXT pfnSetDebugTag;
    PFN_vkBindUnifiedMemoryPENGVIN pfnBindUM;
    PFN_vkGetDescriptorEXT pfnGetDesc;

    VkDeviceMemory anchor_mem;
    VkDeviceMemory arena_mem;
    uint8_t *arena;
    uint64_t arena_va;

    VkBuffer stage_buf;
    VkDeviceMemory stage_mem;
    uint8_t *stage_ptr;
    size_t stage_sz;

    VkPipelineLayout pl;
    VkPipeline pipe_base;
    VkPipeline pipe_cand;
} Ctx;

static uint32_t find_mem(Ctx *c, uint32_t bits, VkMemoryPropertyFlags req) {
    for (uint32_t i = 0; i < c->mem_props.memoryTypeCount; i++) {
        if ((bits & (1u << i)) && (c->mem_props.memoryTypes[i].propertyFlags & req) == req)
            return i;
    }
    fprintf(stderr, "no matching mem type (bits=0x%x req=0x%x)\n", bits, req);
    exit(1);
}

static uint32_t find_mem_opt(Ctx *c, uint32_t bits, VkMemoryPropertyFlags req) {
    for (uint32_t i = 0; i < c->mem_props.memoryTypeCount; i++) {
        if ((bits & (1u << i)) && (c->mem_props.memoryTypes[i].propertyFlags & req) == req)
            return i;
    }
    return UINT32_MAX;
}

static void um_req(Ctx *c, VkDeviceMemory mem, uint64_t off, uint64_t sz, uint64_t va, uint32_t prot) {
    void *out = NULL;
    VkUmTagRADV tag = { off, sz, (void *)(uintptr_t)va, 0, prot, 0, &out };
    VkDebugUtilsObjectTagInfoEXT info = {
        VK_STRUCTURE_TYPE_DEBUG_UTILS_OBJECT_TAG_INFO_EXT, NULL,
        VK_OBJECT_TYPE_DEVICE_MEMORY, (uint64_t)(uintptr_t)mem,
        VK_UM_TAG_RADV, sizeof(tag), &tag
    };
    CHECK_VK(c->pfnSetDebugTag(c->dev, &info));
}

static void init_ctx(Ctx *c, const char *base_spv, const char *cand_spv) {
    memset(c, 0, sizeof(*c));
    VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO, NULL, "s35_parity", 1, "s14", 1, VK_API_VERSION_1_3 };
    const char *iexts[] = { "VK_EXT_debug_utils" };
    VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, NULL, 0, &app, 0, NULL, 1, iexts };
    CHECK_VK(vkCreateInstance(&ici, NULL, &c->inst));
    uint32_t cnt = 1;
    CHECK_VK(vkEnumeratePhysicalDevices(c->inst, &cnt, &c->pd));
    vkGetPhysicalDeviceMemoryProperties(c->pd, &c->mem_props);

    VkPhysicalDeviceDescriptorBufferPropertiesEXT dbp = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_PROPERTIES_EXT };
    VkPhysicalDeviceProperties2 p2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &dbp };
    vkGetPhysicalDeviceProperties2(c->pd, &p2);
    c->ts_period = p2.properties.limits.timestampPeriod;
    c->sampled_desc_sz = dbp.sampledImageDescriptorSize;
    c->storage_desc_sz = dbp.storageImageDescriptorSize;
    fprintf(stderr, "GPU: %s | ts_period=%.3f ns | sampledDesc=%zu storageDesc=%zu\n",
            p2.properties.deviceName, c->ts_period, c->sampled_desc_sz, c->storage_desc_sz);

    float prio = 1.0f;
    VkDeviceQueueCreateInfo qci = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, NULL, 0, 0, 1, &prio };
    const char *dexts[] = { "VK_EXT_descriptor_buffer", "VK_KHR_pipeline_executable_properties" };
    VkPhysicalDevicePipelineExecutablePropertiesFeaturesKHR pepf = {
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PIPELINE_EXECUTABLE_PROPERTIES_FEATURES_KHR, NULL, VK_TRUE
    };
    VkPhysicalDeviceDescriptorBufferFeaturesEXT dbf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_FEATURES_EXT, &pepf };
    dbf.descriptorBuffer = VK_TRUE;
    VkPhysicalDeviceVulkan13Features f13 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES, &dbf };
    f13.subgroupSizeControl = VK_TRUE;
    f13.synchronization2 = VK_TRUE;
    VkPhysicalDeviceVulkan12Features f12 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, &f13 };
    f12.bufferDeviceAddress = VK_TRUE;
    f12.shaderFloat16 = VK_TRUE;
    f12.shaderInt8 = VK_TRUE;
    f12.uniformAndStorageBuffer8BitAccess = VK_TRUE;
    VkPhysicalDeviceVulkan11Features f11 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, &f12 };
    f11.storageBuffer16BitAccess = VK_TRUE;
    VkPhysicalDeviceFeatures2 f2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &f11 };
    f2.features.shaderInt64 = VK_TRUE;
    f2.features.shaderInt16 = VK_TRUE;
    VkDeviceCreateInfo dci = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, &f2, 0, 1, &qci, 0, NULL, 2, dexts, NULL };
    CHECK_VK(vkCreateDevice(c->pd, &dci, NULL, &c->dev));
    vkGetDeviceQueue(c->dev, 0, 0, &c->queue);

    c->pfnSetDebugTag = (PFN_vkSetDebugUtilsObjectTagEXT)vkGetInstanceProcAddr(c->inst, "vkSetDebugUtilsObjectTagEXT");
    c->pfnBindUM = (PFN_vkBindUnifiedMemoryPENGVIN)vkGetDeviceProcAddr(c->dev, "vkBindUnifiedMemoryPENGVIN");
    c->pfnGetDesc = (PFN_vkGetDescriptorEXT)vkGetDeviceProcAddr(c->dev, "vkGetDescriptorEXT");

    VkCommandPoolCreateInfo cpci = { VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, NULL, VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, 0 };
    CHECK_VK(vkCreateCommandPool(c->dev, &cpci, NULL, &c->pool));
    VkCommandBufferAllocateInfo cbai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, NULL, c->pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1 };
    CHECK_VK(vkAllocateCommandBuffers(c->dev, &cbai, &c->cmd));
    VkFenceCreateInfo fci = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, NULL, 0 };
    CHECK_VK(vkCreateFence(c->dev, &fci, NULL, &c->fence));
    VkQueryPoolCreateInfo qpci = { VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO, NULL, 0, VK_QUERY_TYPE_TIMESTAMP, 64, 0 };
    CHECK_VK(vkCreateQueryPool(c->dev, &qpci, NULL, &c->qpool));

    // Identity-mapped DEVICE_LOCAL arena at ARENA_VA
    uint32_t hv = find_mem(c, ~0u, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    VkMemoryAllocateInfo amai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, 65536, hv };
    CHECK_VK(vkAllocateMemory(c->dev, &amai, NULL, &c->anchor_mem));
    um_req(c, c->anchor_mem, 0, (1ULL << 37) - (4ULL << 20), 4ULL << 20,
           VK_MEMORY_ALIAS_SPACE_BIT_RADV | VK_MEMORY_ALIAS_IDENTITY_BIT_RADV);

    uint32_t dlhv = find_mem_opt(c, ~0u,
        VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    if (dlhv == UINT32_MAX) dlhv = hv;
    VkMemoryAllocateInfo m2 = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, ARENA_SIZE, dlhv };
    CHECK_VK(vkAllocateMemory(c->dev, &m2, NULL, &c->arena_mem));
    CHECK_VK(vkMapMemory(c->dev, c->arena_mem, 0, ARENA_SIZE, 0, (void **)&c->arena));
    VkUnifiedMemoryBindPENGVIN bind = { ARENA_VA, ARENA_SIZE, (uint64_t)(uintptr_t)c->arena_mem, 0, VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN, 0 };
    uint32_t failed = 0;
    CHECK_VK(c->pfnBindUM(c->dev, 1, &bind, VK_UNIFIED_MEMORY_EFFECT_NOW_PENGVIN, &failed));
    c->arena_va = ARENA_VA;
    memset(c->arena, 0, ARENA_SIZE);

    // Staging buffer (32 MiB) for image uploads/readbacks
    c->stage_sz = 32ULL * 1024 * 1024;
    VkBufferCreateInfo bci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, NULL, 0, c->stage_sz,
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_SHARING_MODE_EXCLUSIVE, 0, NULL };
    CHECK_VK(vkCreateBuffer(c->dev, &bci, NULL, &c->stage_buf));
    VkMemoryRequirements mr;
    vkGetBufferMemoryRequirements(c->dev, c->stage_buf, &mr);
    VkMemoryAllocateInfo smai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, mr.size,
        find_mem(c, mr.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) };
    CHECK_VK(vkAllocateMemory(c->dev, &smai, NULL, &c->stage_mem));
    CHECK_VK(vkBindBufferMemory(c->dev, c->stage_buf, c->stage_mem, 0));
    CHECK_VK(vkMapMemory(c->dev, c->stage_mem, 0, c->stage_sz, 0, (void **)&c->stage_ptr));

    VkPushConstantRange pcr = { VK_SHADER_STAGE_COMPUTE_BIT, 0, 256 };
    VkPipelineLayoutCreateInfo plci = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, NULL, 0, 0, NULL, 1, &pcr };
    CHECK_VK(vkCreatePipelineLayout(c->dev, &plci, NULL, &c->pl));

    const char *paths[2] = { base_spv, cand_spv };
    VkPipeline *pipes[2] = { &c->pipe_base, &c->pipe_cand };
    for (int n = 0; n < 2; n++) {
        int i = reverse_create ? 1-n : n;
        FILE *f = fopen(paths[i], "rb");
        if (!f) { perror(paths[i]); exit(1); }
        fseek(f, 0, SEEK_END); size_t sz = (size_t)ftell(f); fseek(f, 0, SEEK_SET);
        void *code = malloc(sz);
        if (fread(code, 1, sz, f) != sz) { fprintf(stderr, "short read\n"); exit(1); }
        fclose(f);
        VkShaderModuleCreateInfo smci = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, NULL, 0, sz, (const uint32_t *)code };
        VkShaderModule sm;
        CHECK_VK(vkCreateShaderModule(c->dev, &smci, NULL, &sm));
        free(code);
        VkPipelineShaderStageRequiredSubgroupSizeCreateInfo sgs = {
            VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO, NULL, 32
        };
        VkPipelineShaderStageCreateInfo st = {
            VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, &sgs,
            VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT,
            VK_SHADER_STAGE_COMPUTE_BIT, sm, "main", NULL
        };
        VkComputePipelineCreateInfo cp = {
            VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL,
            VK_PIPELINE_CREATE_CAPTURE_STATISTICS_BIT_KHR,
            st, c->pl, VK_NULL_HANDLE, -1
        };
        CHECK_VK(vkCreateComputePipelines(c->dev, VK_NULL_HANDLE, 1, &cp, NULL, pipes[i]));
        vkDestroyShaderModule(c->dev, sm, NULL);

        PFN_vkGetPipelineExecutableStatisticsKHR pStats =
            (PFN_vkGetPipelineExecutableStatisticsKHR)vkGetDeviceProcAddr(c->dev, "vkGetPipelineExecutableStatisticsKHR");
        if (pStats) {
            VkPipelineExecutableInfoKHR ei = { VK_STRUCTURE_TYPE_PIPELINE_EXECUTABLE_INFO_KHR, NULL, *pipes[i], 0 };
            uint32_t scnt = 0;
            pStats(c->dev, &ei, &scnt, NULL);
            VkPipelineExecutableStatisticKHR *stats = calloc(scnt, sizeof(*stats));
            for (uint32_t k = 0; k < scnt; k++) stats[k].sType = VK_STRUCTURE_TYPE_PIPELINE_EXECUTABLE_STATISTIC_KHR;
            pStats(c->dev, &ei, &scnt, stats);
            printf("ACO %s:", i == 0 ? "BASE" : "CAND");
            for (uint32_t k = 0; k < scnt; k++) {
                if (stats[k].format == VK_PIPELINE_EXECUTABLE_STATISTIC_FORMAT_UINT64_KHR)
                    printf(" %s=%llu", stats[k].name, (unsigned long long)stats[k].value.u64);
                else if (stats[k].format == VK_PIPELINE_EXECUTABLE_STATISTIC_FORMAT_INT64_KHR)
                    printf(" %s=%lld", stats[k].name, (long long)stats[k].value.i64);
                else if (stats[k].format == VK_PIPELINE_EXECUTABLE_STATISTIC_FORMAT_FLOAT64_KHR)
                    printf(" %s=%.2f", stats[k].name, stats[k].value.f64);
            }
            printf("\n");
            free(stats);
        }
    }
}

static Img make_img(Ctx *c, uint32_t w, uint32_t h, uint32_t mips, VkFormat fmt, uint32_t bpp, bool storage) {
    Img im; memset(&im, 0, sizeof(im));
    im.w = w; im.h = h; im.mips = mips; im.fmt = fmt; im.bpp = bpp;
    VkImageUsageFlags usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    if (storage) usage |= VK_IMAGE_USAGE_STORAGE_BIT;
    VkImageCreateInfo ici = {
        VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, NULL, 0, VK_IMAGE_TYPE_2D, fmt,
        { w, h, 1 }, mips, 1, VK_SAMPLE_COUNT_1_BIT, VK_IMAGE_TILING_OPTIMAL,
        usage, VK_SHARING_MODE_EXCLUSIVE, 0, NULL, VK_IMAGE_LAYOUT_UNDEFINED
    };
    CHECK_VK(vkCreateImage(c->dev, &ici, NULL, &im.img));
    VkMemoryRequirements mr;
    vkGetImageMemoryRequirements(c->dev, im.img, &mr);
    uint32_t mt = find_mem_opt(c, mr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (mt == UINT32_MAX) mt = find_mem(c, mr.memoryTypeBits, 0);
    VkMemoryAllocateInfo mai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, mr.size, mt };
    CHECK_VK(vkAllocateMemory(c->dev, &mai, NULL, &im.mem));
    CHECK_VK(vkBindImageMemory(c->dev, im.img, im.mem, 0));
    VkImageViewCreateInfo ivci = {
        VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, im.img, VK_IMAGE_VIEW_TYPE_2D, fmt,
        { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
        { VK_IMAGE_ASPECT_COLOR_BIT, 0, mips, 0, 1 }
    };
    CHECK_VK(vkCreateImageView(c->dev, &ivci, NULL, &im.view));

    uint8_t desc_tmp[128];
    VkDescriptorImageInfo dii = { VK_NULL_HANDLE, im.view, VK_IMAGE_LAYOUT_GENERAL };
    VkDescriptorGetInfoEXT gi = { VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT, NULL, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, { .pSampledImage = &dii } };
    memset(desc_tmp, 0, sizeof(desc_tmp));
    c->pfnGetDesc(c->dev, &gi, c->sampled_desc_sz, desc_tmp);
    memcpy(im.tsharp_sampled, desc_tmp, 32);

    if (storage) {
        gi.type = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE;
        gi.data.pStorageImage = &dii;
        memset(desc_tmp, 0, sizeof(desc_tmp));
        c->pfnGetDesc(c->dev, &gi, c->storage_desc_sz, desc_tmp);
        memcpy(im.tsharp_storage, desc_tmp, 32);
    }
    return im;
}

static void destroy_img(Ctx *c, Img *im) {
    vkDestroyImageView(c->dev, im->view, NULL);
    vkDestroyImage(c->dev, im->img, NULL);
    vkFreeMemory(c->dev, im->mem, NULL);
}

static void submit_and_wait(Ctx *c) {
    CHECK_VK(vkEndCommandBuffer(c->cmd));
    VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO, NULL, 0, NULL, NULL, 1, &c->cmd, 0, NULL };
    CHECK_VK(vkQueueSubmit(c->queue, 1, &si, c->fence));
    CHECK_VK(vkWaitForFences(c->dev, 1, &c->fence, VK_TRUE, UINT64_MAX));
    CHECK_VK(vkResetFences(c->dev, 1, &c->fence));
}

static void begin_cmd(Ctx *c) {
    CHECK_VK(vkResetCommandBuffer(c->cmd, 0));
    VkCommandBufferBeginInfo bi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, NULL, VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, NULL };
    CHECK_VK(vkBeginCommandBuffer(c->cmd, &bi));
}

static void upload_img_mip(Ctx *c, Img *im, uint32_t mip, const void *data, bool first_transition) {
    uint32_t mw = im->w >> mip; if (mw == 0) mw = 1;
    uint32_t mh = im->h >> mip; if (mh == 0) mh = 1;
    size_t bytes = (size_t)mw * mh * im->bpp;
    memcpy(c->stage_ptr, data, bytes);
    begin_cmd(c);
    VkImageMemoryBarrier b = {
        VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL,
        first_transition ? 0 : (VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT | VK_ACCESS_TRANSFER_READ_BIT | VK_ACCESS_TRANSFER_WRITE_BIT),
        VK_ACCESS_TRANSFER_WRITE_BIT,
        first_transition ? VK_IMAGE_LAYOUT_UNDEFINED : VK_IMAGE_LAYOUT_GENERAL,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED,
        im->img, { VK_IMAGE_ASPECT_COLOR_BIT, mip, 1, 0, 1 }
    };
    vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    VkBufferImageCopy reg = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, mip, 0, 1 }, { 0, 0, 0 }, { mw, mh, 1 } };
    vkCmdCopyBufferToImage(c->cmd, c->stage_buf, im->img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &reg);
    b.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    b.dstAccessMask = VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT;
    b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    b.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    submit_and_wait(c);
}

static void readback_img(Ctx *c, Img *im, void *out) {
    size_t bytes = (size_t)im->w * im->h * im->bpp;
    begin_cmd(c);
    VkImageMemoryBarrier b = {
        VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL,
        VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT,
        VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED,
        im->img, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 }
    };
    vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    VkBufferImageCopy reg = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { im->w, im->h, 1 } };
    vkCmdCopyImageToBuffer(c->cmd, im->img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, c->stage_buf, 1, &reg);
    b.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    b.dstAccessMask = VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT;
    b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    b.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    submit_and_wait(c);
    memcpy(out, c->stage_ptr, bytes);
}

static void put_u32(uint8_t *base, uint32_t off, uint32_t v) { memcpy(base + off, &v, 4); }
static void put_f32(uint8_t *base, uint32_t off, float v) { memcpy(base + off, &v, 4); }

typedef struct {
    Img t208, t210, t211, t212, t210_f32, t211_f32;
    Img t59, t60, t146, t213, t153, t154, t43, t286, t147, t397, t246, t375;
    Img u36_f32, u36_f16, u32_u, u31, u38, u40, u34;
    uint32_t img_w, img_h;
} SceneImgs;

static void init_scene_imgs(Ctx *c, SceneImgs *s, uint32_t w, uint32_t h) {
    s->img_w = w; s->img_h = h;
    s->t210_f32 = make_img(c,w,h,1,VK_FORMAT_R32G32B32A32_SFLOAT,16,false);
    s->t211_f32 = make_img(c,w,h,1,VK_FORMAT_R32G32B32A32_SFLOAT,16,false);
    s->t208 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UNORM, 4, false);
    s->t210 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UNORM, 4, false);
    s->t211 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UNORM, 4, false);
    s->t212 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UNORM, 4, false);

    s->t59  = make_img(c, w, h, 1, VK_FORMAT_R32_SFLOAT, 4, false);
    s->t60  = make_img(c, w, h, 1, VK_FORMAT_R32_SFLOAT, 4, false);
    s->t146 = make_img(c, (w + 15) / 16, (h + 15) / 16, 1, VK_FORMAT_R32_UINT, 4, false);
    s->t213 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UINT, 4, false);
    s->t153 = make_img(c, 64, 64, 1, VK_FORMAT_R32_SFLOAT, 4, false);
    s->t154 = make_img(c, 64, 64, 1, VK_FORMAT_R32_SFLOAT, 4, false);
    s->t43  = make_img(c, w, h, 1, VK_FORMAT_R16G16B16A16_SFLOAT, 8, false);
    s->t286 = make_img(c, 64, 64, 4, VK_FORMAT_R16G16B16A16_SFLOAT, 8, false);
    s->t147 = make_img(c, 256, 256, 4, VK_FORMAT_R16G16B16A16_SFLOAT, 8, false);
    s->t397 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UNORM, 4, false);
    s->t246 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UINT, 4, false);
    s->t375 = make_img(c, w, h, 1, VK_FORMAT_R8G8B8A8_UNORM, 4, false);

    s->u36_f32 = make_img(c, w, h, 1, VK_FORMAT_R32G32B32A32_SFLOAT, 16, true);
    s->u36_f16 = make_img(c, w, h, 1, VK_FORMAT_R16G16B16A16_SFLOAT, 8, true);
    s->u32_u   = make_img(c, w, h, 1, VK_FORMAT_R32_UINT, 4, true);
    s->u31     = make_img(c, w, h, 1, VK_FORMAT_R32_UINT, 4, true);
    s->u38     = make_img(c, w, h, 1, VK_FORMAT_R16G16B16A16_SFLOAT, 8, true);
    s->u40     = make_img(c, w, h, 1, VK_FORMAT_R16G16B16A16_SFLOAT, 8, true);
    s->u34     = make_img(c, (w + 1) / 2, (h + 1) / 2, 1, VK_FORMAT_R32_UINT, 4, true);
}

static void destroy_scene_imgs(Ctx *c, SceneImgs *s) {
    destroy_img(c,&s->t210_f32); destroy_img(c,&s->t211_f32);
    destroy_img(c, &s->t208);
    destroy_img(c, &s->t210);
    destroy_img(c, &s->t211);
    destroy_img(c, &s->t212);

    destroy_img(c, &s->t59); destroy_img(c, &s->t60); destroy_img(c, &s->t146);
    destroy_img(c, &s->t213); destroy_img(c, &s->t153); destroy_img(c, &s->t154);
    destroy_img(c, &s->t43); destroy_img(c, &s->t286); destroy_img(c, &s->t147);
    destroy_img(c, &s->t397); destroy_img(c, &s->t246); destroy_img(c, &s->t375);
    destroy_img(c, &s->u36_f32); destroy_img(c, &s->u36_f16); destroy_img(c, &s->u32_u);
    destroy_img(c, &s->u31); destroy_img(c, &s->u38); destroy_img(c, &s->u40);
    destroy_img(c, &s->u34);
}

static void populate_input_images(Ctx *c, SceneImgs *s, float clear_frac, bool first) {
    uint32_t w = s->img_w, h = s->img_h;
    size_t n = (size_t)w * h;

    float *d59 = malloc(n * 4);
    float *d60 = malloc(n * 4);
    uint8_t *d213 = malloc(n * 4);
    uint16_t *d43 = malloc(n * 8);
    uint8_t *d397 = malloc(n * 4);
    uint8_t *d246 = malloc(n * 4);
    uint8_t *d375 = malloc(n * 4);

    for (uint32_t y = 0; y < h; y++) {
        for (uint32_t x = 0; x < w; x++) {
            size_t i = (size_t)y * w + x;
            bool is_clear = (rf(0.0f, 1.0f) < clear_frac);
            float dv = is_clear ? 0.0f : rf(0.02f, 0.92f);
            d59[i] = dv;
            d60[i] = ((x ^ y) & 1u) ? -dv : dv;

            d213[4*i+0] = (uint8_t)(xorshift() & 0xffu);
            d213[4*i+1] = (uint8_t)(((x + y) & 1u) ? 0x08u : 0x00u) | (uint8_t)(xorshift() & 0xf7u);
            d213[4*i+2] = 0; d213[4*i+3] = 0;

            // Bent normal (some < 1 length, some >= 1 length)
            float bx = rf(-0.9f, 0.9f), by = rf(-0.9f, 0.9f), bz = rf(-0.9f, 0.9f);
            float scale = ((i % 5u) == 0u) ? 1.15f : rf(0.25f, 0.95f);
            float bl = sqrtf(bx*bx + by*by + bz*bz + 1e-4f);
            d43[4*i+0] = f32_to_f16(0.5f * (bx / bl * scale + 1.0f));
            d43[4*i+1] = f32_to_f16(0.5f * (by / bl * scale + 1.0f));
            d43[4*i+2] = f32_to_f16(0.5f * (bz / bl * scale + 1.0f));
            d43[4*i+3] = f32_to_f16(1.0f);

            d397[4*i+0] = (uint8_t)(xorshift() & 0xffu);
            d397[4*i+1] = (uint8_t)(xorshift() & 0xffu);
            d397[4*i+2] = (uint8_t)(xorshift() & 0xffu);
            d397[4*i+3] = (uint8_t)(xorshift() & 0xffu);

            // Cycle all 4 combinations of bits 2 (4) and 3 (8) in t246.g
            uint8_t bits = (uint8_t)(((x & 1u) << 2) | ((y & 1u) << 3));
            d246[4*i+0] = 0;
            d246[4*i+1] = bits | (uint8_t)(xorshift() & 0xf3u);
            d246[4*i+2] = 0; d246[4*i+3] = 0;

            d375[4*i+0] = (uint8_t)(xorshift() & 0xffu);
            d375[4*i+1] = (uint8_t)(xorshift() & 0xffu);
            d375[4*i+2] = (uint8_t)(xorshift() & 0xffu);
            d375[4*i+3] = (uint8_t)(xorshift() & 0xffu);
        }
    }
    upload_img_mip(c, &s->t59, 0, d59, first);
    upload_img_mip(c, &s->t60, 0, d60, first);
    upload_img_mip(c, &s->t213, 0, d213, first);
    upload_img_mip(c, &s->t43, 0, d43, first);
    upload_img_mip(c, &s->t397, 0, d397, first);
    upload_img_mip(c, &s->t246, 0, d246, first);
    upload_img_mip(c, &s->t375, 0, d375, first);
    free(d59); free(d60); free(d213); free(d43); free(d397); free(d246); free(d375);

    uint32_t tw = (w + 15) / 16, th = (h + 15) / 16;
    uint32_t *d146 = malloc((size_t)tw * th * 4);
    for (uint32_t i = 0; i < tw * th; i++) {
        d146[i] = ((i % 7u) == 3u) ? 1u : 0u;
    }
    upload_img_mip(c, &s->t146, 0, d146, first);
    free(d146);

    float *m64 = malloc(64 * 64 * 4);
    for (int i = 0; i < 64 * 64; i++) m64[i] = rf(0.0f, 1.0f);
    upload_img_mip(c, &s->t153, 0, m64, first);
    for (int i = 0; i < 64 * 64; i++) m64[i] = rf(0.0f, 1.0f);
    upload_img_mip(c, &s->t154, 0, m64, first);
    free(m64);

    for (uint32_t mip = 0; mip < 4; mip++) {
        uint32_t mw = 64u >> mip;
        uint16_t *sky = malloc((size_t)mw * mw * 8);
        for (uint32_t i = 0; i < mw * mw * 4; i++) sky[i] = f32_to_f16(rf(0.0f, 3.0f));
        upload_img_mip(c, &s->t286, mip, sky, first);
        free(sky);

        uint32_t aw = 256u >> mip;
        uint16_t *atl = malloc((size_t)aw * aw * 8);
        for (uint32_t i = 0; i < aw * aw * 4; i++) atl[i] = f32_to_f16(rf(0.0f, 4.0f));
        upload_img_mip(c, &s->t147, mip, atl, first);
        free(atl);
    }
}

static void seed_output_sentinels(Ctx *c, SceneImgs *s, bool first) {
    uint32_t w = s->img_w, h = s->img_h;
    size_t n = (size_t)w * h;
    uint32_t *buf = malloc(n * 16);
    for (size_t i = 0; i < n * 4; i++) buf[i] = 0xdeadbeefu ^ (uint32_t)(i * 2654435761u);
    upload_img_mip(c, &s->u36_f32, 0, buf, first);
    upload_img_mip(c, &s->u36_f16, 0, buf, first);
    upload_img_mip(c, &s->u32_u, 0, buf, first);
    upload_img_mip(c, &s->u31, 0, buf, first);
    upload_img_mip(c, &s->u38, 0, buf, first);
    upload_img_mip(c, &s->u40, 0, buf, first);
    upload_img_mip(c, &s->u34, 0, buf, first);
    free(buf);
}

typedef struct {
    const char *name;
    uint32_t act_w, act_h;       // active extent (can be smaller than img_w/img_h to test partial wave + untouched border!)
    uint32_t mode;               // b3[0x1f8]
    uint32_t fmt_sel;            // b3[0x2c]: 0=u36, 1=u32
    bool u36_use_f32;            // bind u36_f32 vs u36_f16 at slot1+0x1c0
    uint32_t depth_flag;         // b3[0x144]: 0=t59, 1=t60+abs
    uint32_t mask_en;            // b11[0x9d8..0x9dc]
    int32_t layers;              // b3[0x1f4]
    float sky_gain;              // t12[0x744]
    float radial_c;              // b11[0x8d8] (-1.0 disables radial)
    uint32_t typed_misalign;     // 0: aligned; 1..6: shift one of t37/t151/t389/t387/t217/t391 by two bytes
    bool edge_extremes;          // inject NaN/Inf/carry/256-byte t151 cases
} CaseCfg;

static uint32_t setup_case(Ctx *c, SceneImgs *s, const CaseCfg *cfg, uint32_t fmt_r32_u, uint32_t fmt_r16g16_u) {
    uint8_t *a = c->arena;
    uint32_t mis_t37 = cfg->typed_misalign == 1 ? 2 : 0;
    uint32_t mis_t151 = cfg->typed_misalign == 2 ? 2 : 0;
    uint32_t mis_t389 = cfg->typed_misalign == 3 ? 2 : 0;
    uint32_t mis_t387 = cfg->typed_misalign == 4 ? 2 : 0;
    uint32_t mis_t217 = cfg->typed_misalign == 5 ? 2 : 0;
    uint32_t mis_t391 = cfg->typed_misalign == 6 ? 2 : 0;
    memset(a, 0, OFF_T391); // clear tables & CBVs

    // Grid dimensions (8x8 pixel probe cells)
    uint32_t gw = (s->img_w + 7) / 8;
    uint32_t gh = (s->img_h + 7) / 8;
    uint32_t max_probes = gw * gh * (cfg->layers > 0 ? (uint32_t)cfg->layers : 1u);
    if (max_probes > 65536u) max_probes = 65536u;

    // Populate b3
    uint8_t *b3 = a + OFF_B3;
    put_f32(b3, 0x010, (float)cfg->act_w);
    put_f32(b3, 0x014, (float)cfg->act_h);
    put_f32(b3, 0x018, 1.0f / (float)cfg->act_w);
    put_f32(b3, 0x01c, 1.0f / (float)cfg->act_h);
    put_u32(b3, 0x028, 3u);                // frame index
    put_u32(b3, 0x02c, cfg->fmt_sel);      // 0=u36, 1=u32
    put_f32(b3, 0x068, 0.45f);             // jitter scale
    put_f32(b3, 0x080, 1.0f);              // u31 weight power (1.0 hits the 9 discriminating bytes too!)
    put_f32(b3, 0x0dc, 0.7f);              // bent cone blend factor
    put_f32(b3, 0x0e0, 0.5f);              // bent cone base exp
    put_f32(b3, 0x0e4, 1.25f);             // bent cone target exp (flag=1)
    put_f32(b3, 0x0e8, 0.35f);             // u38 atten min exp
    put_f32(b3, 0x0ec, 1.4f);              // u38 atten scale
    put_f32(b3, 0x104, 1.8f);              // roughness -> mip scale
    put_u32(b3, 0x144, cfg->depth_flag);   // bit 0: 0=t59, 1=t60+abs
    put_f32(b3, 0x1a0, 0.01f);             // dA scale
    put_f32(b3, 0x1a4, 0.1f);              // dA bias
    put_f32(b3, 0x1a8, 0.02f);             // dB scale
    put_f32(b3, 0x1ac, -0.05f);            // dB bias
    put_f32(b3, 0x1b0, 0.05f);             // hFade scale
    put_f32(b3, 0x1b4, 0.5f);              // hFade bias
    put_f32(b3, 0x1d8, 0.6f);              // dMix lerp
    put_u32(b3, 0x1f0, 0u);
    put_u32(b3, 0x1f4, (uint32_t)cfg->layers);
    put_u32(b3, 0x1f8, cfg->mode);
    put_f32(b3, 0x1fc, 0.85f);             // bent cone target exp (flag=0)

    // Populate b0
    uint8_t *b0 = a + OFF_B0;
    put_f32(b0, 0x054, 0.8f);
    put_f32(b0, 0x0c0, 1.25f);
    put_f32(b0, 0x0c4, -2.5f);
    put_f32(b0, 0x0c8, 0.5f);
    put_f32(b0, 0x0cc, 0.0f);

    // Populate b11
    uint8_t *b11 = a + OFF_B11;
    put_f32(b11, 0x8ac, 3.0f);             // sky max mip
    put_f32(b11, 0x8b0, 0.5f);             // sky uv bias x
    put_f32(b11, 0x8b4, 0.5f);             // sky uv bias y
    put_f32(b11, 0x8b8, 0.02f);            // sky uv scale x
    put_f32(b11, 0x8bc, 0.02f);            // sky uv scale y
    put_f32(b11, 0x8d0, 0.2f);             // radial center x
    put_f32(b11, 0x8d4, -0.3f);            // radial center y
    put_f32(b11, 0x8d8, cfg->radial_c);    // radial scale (-1.0 disables)
    put_f32(b11, 0x8dc, 0.25f);            // radial bias
    put_u32(b11, 0x9d8, cfg->mask_en);
    put_u32(b11, 0x9dc, cfg->mask_en);
    put_f32(b11, 0xacc, 4.0f);             // u34 range
    put_f32(b11, 0xb40, 0.0f);
    put_f32(b11, 0xb44, 0.12f);            // sky add R
    put_f32(b11, 0xb48, 0.18f);            // sky add G
    put_f32(b11, 0xb4c, 0.25f);            // sky add B

    // Populate t92
    uint8_t *t92 = a + OFF_T92;
    put_f32(t92, 0x000, cfg->edge_extremes ? 2.5f : 1.15f); // intensity 0
    put_f32(t92, 0x004, cfg->edge_extremes ? 1.75f : 0.95f); // intensity 1

    // Populate t12
    uint8_t *t12 = a + OFF_T12;
    put_u32(t12, 0x700, 0u);
    put_u32(t12, 0x704, gw);
    put_u32(t12, 0x708, gh);
    put_u32(t12, 0x70c, 8u);               // jitter pixel stride
    put_f32(t12, 0x714, 1.0f / 256.0f);    // atlas inv W
    put_f32(t12, 0x718, 1.0f / 256.0f);    // atlas inv H
    put_f32(t12, 0x744, cfg->sky_gain);
    put_f32(t12, 0x74c, 1.5f);             // sky pow
    put_f32(t12, 0x798, 0.015f);           // s88
    put_f32(t12, 0x79c, 0.05f);            // s89
    put_f32(t12, 0x7a0, 10.0f);            // s90
    put_f32(t12, 0x7a4, 0.8f);             // s91
    put_f32(t12, 0x7a8, 0.9f);             // s92
    put_f32(t12, 0x7ac, 0.85f);            // s93
    put_f32(t12, 0x7b0, 0.95f);            // s94
    put_f32(t12, 0x7b4, 1.1f);             // s95
    put_f32(t12, 0x7b8, 1.05f);            // s72
    put_f32(t12, 0x7bc, 1.15f);            // s73
    put_f32(t12, 0x7c0, 0.0f);
    put_f32(t12, 0x7c4, -2.0f);            // s75
    put_f32(t12, 0x7e0, 0.08f);            // ambient R
    put_f32(t12, 0x7e4, 0.09f);            // ambient G
    put_f32(t12, 0x7e8, 0.11f);            // ambient B
    put_f32(t12, 0x7ec, 0.0f);

    // Populate t13
    uint8_t *t13 = a + OFF_T13;
    put_f32(t13, 0x4f8, 0.0f);
    put_f32(t13, 0x4fc, 0.9f);             // sky tint R
    put_f32(t13, 0x500, 0.95f);            // sky tint G
    put_f32(t13, 0x504, 1.05f);            // sky tint B
    put_f32(t13, 0x6d0, -5.0f);            // s20
    put_f32(t13, 0x6d8, 0.0f);
    put_f32(t13, 0x6dc, 25.0f);            // s69
    put_f32(t13, 0x6e0, 0.01f);            // s70
    put_f32(t13, 0x6e4, 0.01f);            // s71
    put_f32(t13, 0x6ec, 0.5f);             // s38
    put_f32(t13, 0x6f0, 0.5f);             // s39

    // Populate t16 (projection)
    uint8_t *t16 = a + OFF_T16;
    put_f32(t16, 0x008, 12.0f);            // depthScale
    put_f32(t16, 0x00c, 0.01f);            // depthBias
    put_f32(t16, 0x010, 0.75f);            // dx.x (s48)
    put_f32(t16, 0x014, 0.05f);            // dy.x (s49)
    put_f32(t16, 0x018, 0.02f);            // org.x (s50)
    put_f32(t16, 0x01c, -0.04f);           // dx.y (s51)
    put_f32(t16, 0x020, 0.45f);            // dy.y (s52)
    put_f32(t16, 0x024, 0.01f);            // org.y (s53)
    put_f32(t16, 0x028, 0.03f);            // dx.z (s54)
    put_f32(t16, 0x02c, -0.02f);           // dy.z (s55)
    put_f32(t16, 0x030, 1.0f);             // org.z (s19)
    put_f32(t16, 0x044, (float)s->img_w);  // gridSize.x
    put_f32(t16, 0x048, (float)s->img_h);  // gridSize.y
    put_f32(t16, 0x04c, 1.0f / (float)s->img_w); // invGridSize.x
    put_f32(t16, 0x050, 1.0f / (float)s->img_h); // invGridSize.y

    // Populate tile origins (t391): each tile is 16x16 (mode==0: 8 groups/tile; mode!=0: 4 groups/tile)
    uint32_t tiles_x = (cfg->act_w + 15) / 16;
    uint32_t tiles_y = (cfg->act_h + 15) / 16;
    if (mis_t391) { tiles_x = 1; tiles_y = 1; }
    uint32_t num_tiles = tiles_x * tiles_y;
    uint32_t bias = ((s->img_w + 15) / 16) * ((s->img_h + 15) / 16);
    uint8_t *t391_dst = a + OFF_T391 + mis_t391 + 4 * bias;
    for (uint32_t ty = 0; ty < tiles_y; ty++) {
        for (uint32_t tx = 0; tx < tiles_x; tx++) {
            uint32_t idx = ty * tiles_x + tx;
            uint32_t org = mis_t391 ? (32u << 16) | 32u : ((ty * 16u) << 16) | (tx * 16u);
            memcpy(t391_dst + idx * 4u, &org, 4);
        }
    }
    uint32_t groups_x = num_tiles * (cfg->mode != 0u ? 4u : 8u);

    // Populate t37 (blue noise, 131072 words)
    uint8_t *t37_dst = a + OFF_T37 + mis_t37;
    for (uint32_t i = 0; i < 131072u; i++) {
        uint32_t wv = xorshift();
        memcpy(t37_dst + i * 4u, &wv, 4);
    }

    // Populate t151 (probe weights, R16G16_UINT: .y covers 0..255!)
    uint8_t *t151_dst = a + OFF_T151 + mis_t151;
    for (uint32_t i = 0; i < 65536u; i++) {
        uint16_t lo = (uint16_t)(i & 255u);
        uint16_t hi = (uint16_t)((i * 37u) & 255u);
        if (i < 256u) hi = (uint16_t)i; // guarantee every byte 0..255 is hit!
        uint32_t packed = ((uint32_t)hi << 16) | lo;
        memcpy(t151_dst + i * 4u, &packed, 4);
    }

    // Populate t389 (half-res metadata, R32_UINT)
    uint8_t *t389_dst = a + OFF_T389 + mis_t389;
    for (uint32_t i = 0; i < 65536u; i++) {
        uint32_t v = xorshift() & 0xffffu;
        memcpy(t389_dst + i * 4u, &v, 4);
    }

    // Populate t149 (12-byte probe records) & t152 (56-byte SH records)
    uint32_t *t149 = (uint32_t *)(a + OFF_T149);
    uint16_t *t152 = (uint16_t *)(a + OFF_T152);
    uint32_t layer_sz = gw * gh;
    int32_t nlayers = cfg->layers > 0 ? cfg->layers : 1;
    for (int32_t l = 0; l < nlayers; l++) {
        for (uint32_t cy = 0; cy < gh; cy++) {
            for (uint32_t cx = 0; cx < gw; cx++) {
                uint32_t id = (uint32_t)l * layer_sz + cy * gw + cx;
                if (id >= 65536u) continue;
                uint32_t px = cx * 8u + (xorshift() & 7u);
                uint32_t py = cy * 8u + (xorshift() & 7u);
                uint32_t more = (l + 1 < nlayers && ((xorshift() & 3u) != 0u)) ? 0x80000000u : 0u;
                t149[id * 3 + 0] = (px & 8191u) | ((py & 8191u) << 13) | more;
                // Occasionally negative depth (empty probe cell) to trigger fallbacks!
                float pd = ((cx % 5u == 2u) && (cy % 5u == 2u) && l == 0) ? -1.0f : rf(12.0f, 160.0f);
                t149[id * 3 + 1] = f2u(pd);
                uint32_t nx = 32u + (xorshift() % 192u);
                uint32_t ny = 32u + (xorshift() % 192u);
                uint32_t nz = 32u + (xorshift() % 192u);
                t149[id * 3 + 2] = nx | (ny << 8) | (nz << 16);

                // 27 half-float SH coeffs
                for (uint32_t k = 0; k < 28; k++) {
                    float cv = rf(-0.6f, 1.8f);
                    if (cfg->edge_extremes && (id % 11u) == 0u && k < 3) cv = (k == 0) ? 50000.0f : ((k == 1) ? -0.0f : 65400.0f);
                    t152[id * 28 + k] = f32_to_f16(cv);
                }
            }
        }
    }

    // Write Slot 0 descriptor table (s4)
    uint8_t *s0 = a + OFF_SLOT0;
    uint32_t v4[4];
    enc_cbv(v4, c->arena_va + OFF_T92, 64u);          memcpy(s0 + 0x2e0, v4, 16);
    enc_cbv(v4, c->arena_va + OFF_T12, 2048u);        memcpy(s0 + 0x380, v4, 16);
    enc_cbv(v4, c->arena_va + OFF_T13, 2048u);        memcpy(s0 + 0x3e0, v4, 16);
    enc_struct(v4, c->arena_va + OFF_T152, 65536u, 56u); memcpy(s0 + 0x420, v4, 16);
    enc_struct(v4, c->arena_va + OFF_T149, 65536u, 12u); memcpy(s0 + 0x460, v4, 16);
    enc_typed(v4, c->arena_va + OFF_T151 + mis_t151, 65536u, 4u, fmt_r16g16_u, 0u); memcpy(s0 + 0x5c0, v4, 16);
    enc_typed(v4, c->arena_va + OFF_T37  + mis_t37, 131072u, 4u, fmt_r32_u, 0u);   memcpy(s0 + 0x600, v4, 16);
    memcpy(s0 + 0x680, s->t153.tsharp_sampled, 32);
    memcpy(s0 + 0x700, s->t146.tsharp_sampled, 32);
    memcpy(s0 + 0x740, s->t213.tsharp_sampled, 32);
    memcpy(s0 + 0x9e0, s->t147.tsharp_sampled, 32);
    memcpy(s0 + 0xac0, s->t59.tsharp_sampled, 32);
    memcpy(s0 + 0xb80, s->t286.tsharp_sampled, 32);
    memcpy(s0 + 0xbc0, s->t60.tsharp_sampled, 32);
    memcpy(s0 + 0xc80, s->t43.tsharp_sampled, 32);
    memcpy(s0 + 0xd60, s->t154.tsharp_sampled, 32);
    enc_cbv(v4, c->arena_va + OFF_B11, 4096u);        memcpy(s0 + 0xf60, v4, 16);

    // Write Slot 1 descriptor table (s5)
    uint8_t *s1 = a + OFF_SLOT1;
    enc_typed(v4, c->arena_va + OFF_T389 + mis_t389, 65536u, 4u, fmt_r32_u, 0u); memcpy(s1 + 0x000, v4, 16);
    enc_typed(v4, c->arena_va + OFF_T391 + mis_t391, num_tiles + bias, 4u, fmt_r32_u, 0u); memcpy(s1 + 0x020, v4, 16);
    enc_cbv(v4, c->arena_va + OFF_T16, 288u);         memcpy(s1 + 0x060, v4, 16);
    memcpy(s1 + 0x0a0, s->t397.tsharp_sampled, 32);
    memcpy(s1 + 0x100, s->t246.tsharp_sampled, 32);
    memcpy(s1 + 0x140, s->t375.tsharp_sampled, 32);
    memcpy(s1 + 0x160, s->u31.tsharp_storage, 32);
    memcpy(s1 + 0x180, s->u38.tsharp_storage, 32);
    memcpy(s1 + 0x1a0, s->u40.tsharp_storage, 32);
    memcpy(s1 + 0x1c0, (cfg->u36_use_f32 ? s->u36_f32.tsharp_storage : s->u36_f16.tsharp_storage), 32);
    memcpy(s1 + 0x1e0, s->u32_u.tsharp_storage, 32);
    memcpy(s1 + 0x200, s->u34.tsharp_storage, 32);
    enc_cbv(v4, c->arena_va + OFF_B0, 4096u);         memcpy(s1 + 0x220, v4, 16);
    enc_cbv(v4, c->arena_va + OFF_B3, 4096u);         memcpy(s1 + 0x240, v4, 16);

    put_f32(a + OFF_B3, 0xf0, .12f);
    put_f32(a + OFF_B3, 0xf4, 1.9f);
    put_f32(a + OFF_B3, 0xf8, .95f);
    put_u32(a + OFF_T13, 0x5dc, 3);
    put_u32(a + OFF_T13, 0x5e0, 7);
    put_u32(a + OFF_T13, 0x5e4, 10);
    enc_typed((uint32_t *)(a + 0x2080), c->arena_va + 0x400000 + mis_t387, 65536, 4, 20, 1);
    enc_typed((uint32_t *)(a + 0x180), c->arena_va + 0x490000 + mis_t217, 65536, 4, 20, 1);
    enc_struct((uint32_t *)(a + 0x660), c->arena_va + 0x480000, 256, 48);
    for (unsigned i = 0; i < 65536; i++) {
        put_u32(a + 0x400000 + mis_t387, 4*i, 0x88000000u | ((i*0xc017523u) & 0x7ffffffu));
        put_u32(a + 0x490000 + mis_t217, 4*i, i*0x35add9u);
    }
    for (unsigned i = 0; i < 256; i++)
        for (unsigned j = 0; j < 12; j++)
            put_f32(a + 0x480000 + i*48, 4*j, j < 9 ? 250.f + j*i : 0.1f*j);
    memcpy(s0 + 0x8c0, s->t208.tsharp_sampled, 32);
    memcpy(s0 + 0x9c0, s->t210.tsharp_sampled, 32);
    memcpy(s0 + 0xbe0, s->t211.tsharp_sampled, 32);
    memcpy(s0 + 0xe20, s->t212.tsharp_sampled, 32);
    if (strcmp(cfg->name,"nan_clamp_s90_zero") == 0) {
        put_f32(a+OFF_B0,0xc8,24.f);
        put_f32(a+OFF_T12,0x7a0,0.f); put_f32(a+OFF_T12,0x7a4,1.f);
        put_f32(a+OFF_T12,0x7a8,.35f); put_f32(a+OFF_T12,0x7ac,.65f);
        put_f32(a+OFF_T12,0x7b0,1.45f); put_f32(a+OFF_T12,0x7b4,.40f);
        put_f32(a+OFF_T12,0x7b8,.70f); put_f32(a+OFF_T12,0x7bc,1.50f);
        put_f32(a+OFF_T12,0x7c4,0.f);
        put_f32(a+OFF_T13,0x6d0,0.f); put_f32(a+OFF_T13,0x6dc,0.f);
        put_f32(a+OFF_T16,0xc,0.f); put_f32(a+OFF_T16,0x28,0.f); put_f32(a+OFF_T16,0x2c,0.f);
    }
    return groups_x;
}

static void dispatch_once(Ctx *c, VkPipeline pipe, uint32_t groups_x) {
    uint32_t push[64]; memset(push, 0, sizeof(push));
    push[4] = (uint32_t)(c->arena_va + OFF_SLOT0);
    push[5] = (uint32_t)(c->arena_va + OFF_SLOT1);
    begin_cmd(c);
    vkCmdBindPipeline(c->cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
    vkCmdPushConstants(c->cmd, c->pl, VK_SHADER_STAGE_COMPUTE_BIT, 0, 256, push);
    vkCmdDispatch(c->cmd, groups_x, 1, 1);
    VkMemoryBarrier mb = { VK_STRUCTURE_TYPE_MEMORY_BARRIER, NULL, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_HOST_READ_BIT | VK_ACCESS_TRANSFER_READ_BIT };
    vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
    submit_and_wait(c);
}

static size_t compare_buf(const char *label, const uint8_t *a, const uint8_t *b, size_t bytes, uint32_t w, uint32_t bpp) {
    size_t diffs = 0;
    size_t n = bytes / bpp;
    for (size_t i = 0; i < n; i++) {
        if (memcmp(a + i * bpp, b + i * bpp, bpp) != 0) {
            if (diffs < 5) {
                uint32_t x = (uint32_t)(i % w), y = (uint32_t)(i / w);
                uint32_t wa = 0, wb = 0;
                memcpy(&wa, a + i * bpp, bpp >= 4 ? 4 : bpp);
                memcpy(&wb, b + i * bpp, bpp >= 4 ? 4 : bpp);
                fprintf(stderr, "  DIFF %s @ (%u,%u): base=0x%08x cand=0x%08x", label, x, y, wa, wb);
                if (bpp >= 8) {
                    uint32_t wa1 = 0, wb1 = 0;
                    memcpy(&wa1, a + i * bpp + 4, 4);
                    memcpy(&wb1, b + i * bpp + 4, 4);
                    fprintf(stderr, " [w1 base=0x%08x cand=0x%08x]", wa1, wb1);
                }
                if (bpp >= 12) {
                    uint32_t wa2 = 0, wb2 = 0;
                    memcpy(&wa2, a + i * bpp + 8, 4);
                    memcpy(&wb2, b + i * bpp + 8, 4);
                    fprintf(stderr, " [w2 base=0x%08x cand=0x%08x]", wa2, wb2);
                }
                fprintf(stderr, "\n");
            }
            diffs++;
        }
    }
    return diffs;
}

static double time_pipeline_us(Ctx *c, VkPipeline pipe, uint32_t groups_x, int iters) {
    uint32_t push[64]; memset(push, 0, sizeof(push));
    push[4] = (uint32_t)(c->arena_va + OFF_SLOT0);
    push[5] = (uint32_t)(c->arena_va + OFF_SLOT1);
    begin_cmd(c);
    vkCmdResetQueryPool(c->cmd, c->qpool, 0, 2);
    vkCmdBindPipeline(c->cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
    vkCmdPushConstants(c->cmd, c->pl, VK_SHADER_STAGE_COMPUTE_BIT, 0, 256, push);
    vkCmdWriteTimestamp(c->cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, c->qpool, 0);
    for (int i = 0; i < iters; i++) {
        vkCmdDispatch(c->cmd, groups_x, 1, 1);
        VkMemoryBarrier mb = { VK_STRUCTURE_TYPE_MEMORY_BARRIER, NULL, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT };
        vkCmdPipelineBarrier(c->cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
    }
    vkCmdWriteTimestamp(c->cmd, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, c->qpool, 1);
    submit_and_wait(c);
    uint64_t ts[2] = {0, 0};
    CHECK_VK(vkGetQueryPoolResults(c->dev, c->qpool, 0, 2, sizeof(ts), ts, sizeof(uint64_t), VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT));
    return (double)(ts[1] - ts[0]) * (double)c->ts_period / 1000.0 / (double)iters;
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: s35_parity <translated.spv> <native.spv> [--parity] [--bench]\n");
        return 2;
    }
    bool do_parity = false, do_bench = false, large = false;
    for (int i = 3; i < argc; i++) {
        if (strcmp(argv[i], "--parity") == 0) do_parity = true;
        if (strcmp(argv[i], "--bench") == 0) do_bench = true;
        if (strcmp(argv[i], "--large") == 0) large = true;
        if (strcmp(argv[i], "--reverse-create") == 0) reverse_create = true;
    }
    if (do_bench && !large) { fprintf(stderr,"timing requires qualified large fixtures\n"); return 2; }
    do_parity = true;

    Ctx ctx;
    init_ctx(&ctx, argv[1], argv[2]);

    // GFX10 unified buffer format numbers from pengvin-shader gfx10_format_entry:
    //   20 = R32_UINT (nfmt=4, 1x32b)
    //   27 = R16G16_UINT (nfmt=4, 2x16b)
    const uint32_t FMT_32_UINT = 20u;
    const uint32_t FMT_16_16_UINT = 27u;

    if (do_parity) {
        SceneImgs s;
        init_scene_imgs(&ctx, &s, large ? 1280 : 144, large ? 720 : 96); // 16-px untouched border around 124x76 active area -> tests partial waves + untouched neighbors!
        populate_input_images(&ctx, &s, 0.20f, true);

        const CaseCfg cases[] = {
            { "u36_f32_prepack_full",     124, 76, 0, 0, true,  0, 1, 4, 0.85f,  0.05f, 0, false },
            { "u36_f16_store_and_clear",  124, 76, 0, 0, false, 0, 1, 4, 0.85f,  0.05f, 0, false },
            { "u32_packed_and_clear",     124, 76, 0, 1, false, 0, 1, 4, 0.85f,  0.05f, 0, false },
            { "mode1_t60_noradial",       124, 76, 1, 1, false, 1, 1, 4, 0.85f, -1.00f, 0, false },
            { "nosky_nomask_layers0",     124, 76, 0, 0, true,  0, 0, 0, 0.00f, -1.00f, 0, false },
            { "unaligned_typed_fallback", 124, 76, 0, 1, false, 0, 1, 4, 0.85f,  0.05f, 2, false },
            { "edge_extremes_256bytes",   124, 76, 0, 1, false, 0, 1, 4, 0.85f,  0.05f, 0, true  },
            { "unaligned_t37_only", 124,76,0,1,false,0,1,4,.85f,.05f,1,false },
            { "unaligned_t151_only", 124,76,0,1,false,0,1,4,.85f,.05f,2,false },
            { "unaligned_t389_only", 124,76,0,1,false,0,1,4,.85f,.05f,3,false },
            { "unaligned_t387_only", 124,76,0,1,false,0,1,4,.85f,.05f,4,false },
            { "unaligned_t217_only", 124,76,0,1,false,0,1,4,.85f,.05f,5,false },
            { "unaligned_t391_only", 124,76,0,1,false,0,1,4,.85f,.05f,6,false },
            { "nan_clamp_s90_zero",124,76,0,1,false,0,1,4,.85f,.05f,0,false },
        };
        int ncases = (int)(sizeof(cases) / sizeof(cases[0]));
        size_t total_diffs = 0;
        uint8_t *witness[2][6] = {{0}};

        for (int material = 0; material <= 38; material++) {
        if (large && material!=0 && material!=5 && material!=32) continue;
        // Restore the same non-material inputs after each preceding NaN case.
        if (material) { rng_s = 0x9e3779b9u; populate_input_images(&ctx,&s,.20f,false); }
        size_t npix = (size_t)s.img_w * s.img_h;
        uint32_t *pixels = malloc(npix * 4);
        float *wide = malloc(npix * 16);
        for (size_t k = 0; k < npix; k++) pixels[k] = (uint32_t)k*0x85ebca6bu;
        upload_img_mip(&ctx, &s.t212, 0, pixels, material == 0);
        if (material >= 33 && material <= 35)
            for (size_t k = 0; k < npix; k++) pixels[k] = (pixels[k]&0xffffffu) | (uint32_t)(material==33?63:material==34?64:63+(k%s.img_w)%2)<<24;
        upload_img_mip(&ctx, &s.t210, 0, pixels, material == 0);
        for (size_t k = 0; k < npix; k++) {
            pixels[k] = (uint32_t)k*0x85ebca6bu;
            if (material >=33 && material<=35) pixels[k] &= 0xffff00ffu;
            for (int j=0;j<4;j++) wide[k*4+j] = (float)((pixels[k]>>(j*8))&255)/255.f;
            wide[k*4+1] = 1.5f;
        }
        upload_img_mip(&ctx,&s.t211,0,pixels,material==0);
        upload_img_mip(&ctx,&s.t211_f32,0,wide,material==0);
        for (size_t k=0;k<npix;k++) {
            for (int j=0;j<4;j++) wide[k*4+j] = (float)(((uint32_t)k*0x85ebca6bu>>(j*8))&255)/255.f;
            wide[k*4+3] = -.5f;
            unsigned cls = material<32 ? (unsigned)material : material==32 ? k%32 : material<=35 ? 27 : material==36 ? 5 : material==37 ? 7 : (k%s.img_w)%2?7:5;
            pixels[k] = ((uint32_t)k*0x85ebca6bu & 0xffffffu) | cls<<24;
        }
        upload_img_mip(&ctx,&s.t210_f32,0,wide,material==0);
        upload_img_mip(&ctx,&s.t208,0,pixels,material==0);
        free(wide); free(pixels);
        printf("MATERIAL %d\n", material);
        for (int ci = 0; ci < ncases; ci++) {
            if (ci == 5 || (large && ci>2)) continue;
            CaseCfg local_cfg=cases[ci];
            if (large) {
                local_cfg.act_w=1280; local_cfg.act_h=720;
                local_cfg.u36_use_f32=false; local_cfg.fmt_sel=ci==2?0:1;
                local_cfg.name=ci==0?"large_clear40_u32":ci==1?"large_clear14_u32":"large_clear14_u36";
                rng_s=0x2468ace0u+(uint32_t)ci*0x10001u;
                populate_input_images(&ctx,&s,ci==0?.40f:.14f,false);
            }
            const CaseCfg *cfg = &local_cfg;
            unsigned seed_index = ci>=7 && ci<=12 ? 5 : ci==13 ? 7 : (unsigned)ci;
            rng_s = 0x13579bdfu + seed_index * 0x9e3779b9u;
            uint32_t gx = setup_case(&ctx, &s, cfg, FMT_32_UINT, FMT_16_16_UINT);

            if (material>=36) {
                memcpy(ctx.arena+0x9c0,s.t210_f32.tsharp_sampled,32);
                memcpy(ctx.arena+0xbe0,s.t211_f32.tsharp_sampled,32);
            }
            if (ci==13) {
                float *depth = malloc((size_t)s.img_w*s.img_h*4);
                rng_s=0x77778889u;
                for (unsigned y=0;y<s.img_h;y++) for(unsigned x=0;x<s.img_w;x++)
                    depth[y*s.img_w+x] = y%2 ? rf(.05f,.95f) : .5f;
                upload_img_mip(&ctx,&s.t59,0,depth,false); free(depth);
            }
            Img *outs[6] = {
                cfg->u36_use_f32 ? &s.u36_f32 : &s.u36_f16,
                &s.u32_u, &s.u31, &s.u38, &s.u40, &s.u34
            };
            const char *onames[6] = {
                cfg->u36_use_f32 ? "u36(f32_prepack)" : "u36(f16)",
                "u32", "u31", "u38", "u40", "u34"
            };
            uint8_t *rb_sent[6], *rb_base[6], *rb_cand[6];
            size_t rbsz[6];
            for (int k = 0; k < 6; k++) {
                rbsz[k] = (size_t)outs[k]->w * outs[k]->h * outs[k]->bpp;
                rb_sent[k] = malloc(rbsz[k]);
                rb_base[k] = malloc(rbsz[k]);
                rb_cand[k] = malloc(rbsz[k]);
            }

            // Capture sentinel image state once per case
            seed_output_sentinels(&ctx, &s, material == 0 && ci == 0);
            for (int k = 0; k < 6; k++) readback_img(&ctx, outs[k], rb_sent[k]);

            // Run baseline (translator)
            dispatch_once(&ctx, ctx.pipe_base, gx);
            for (int k = 0; k < 6; k++) readback_img(&ctx, outs[k], rb_base[k]);

            if ((ci==0 || ci==2) && (material==33 || material==36)) {
                for(int k=0;k<6;k++) { witness[ci==2][k]=malloc(rbsz[k]); memcpy(witness[ci==2][k],rb_base[k],rbsz[k]); }
            }
            if ((ci==0 || ci==2) && (material==34 || material==37)) {
                size_t changed[6]={0};
                for(int k=0;k<6;k++) {
                    for(size_t b=0;b<rbsz[k];b+=4)
                        changed[k] += memcmp(witness[ci==2][k]+b,rb_base[k]+b,4)!=0;
                    free(witness[ci==2][k]); witness[ci==2][k]=NULL;
                }
                printf("INPUT_WITNESS %s %s changed_words u36=%zu u32=%zu u38=%zu\n",material==34?"class27_63_to_64":"class5_to_7_negative",cfg->name,changed[0],changed[1],changed[3]);
                if ((ci==0 && (!changed[0] || !changed[3])) || (ci==2 && !changed[1])) {
                    fprintf(stderr,"material fixture did not discriminate stock outputs\n"); return 1;
                }
            }

            // Run candidate (native)
            seed_output_sentinels(&ctx, &s, false);
            dispatch_once(&ctx, ctx.pipe_cand, gx);
            for (int k = 0; k < 6; k++) readback_img(&ctx, outs[k], rb_cand[k]);

            size_t case_diffs = 0;
            size_t touched_sum = 0, untouched_sum = 0, cleared_zero_sum = 0;
            uint8_t zero16[16]; memset(zero16, 0, sizeof(zero16));
            for (int k = 0; k < 6; k++) {
                size_t d = compare_buf(onames[k], rb_base[k], rb_cand[k], rbsz[k], outs[k]->w, outs[k]->bpp);
                case_diffs += d;
                size_t npix = rbsz[k] / outs[k]->bpp;
                for (size_t pi = 0; pi < npix; pi++) {
                    const uint8_t *ps = rb_sent[k] + pi * outs[k]->bpp;
                    const uint8_t *pb = rb_base[k] + pi * outs[k]->bpp;
                    uint32_t px = (uint32_t)(pi % outs[k]->w), py = (uint32_t)(pi / outs[k]->w);
                    uint32_t aw = k == 5 ? (cfg->act_w+1)/2 : cfg->act_w;
                    uint32_t ah = k == 5 ? (cfg->act_h+1)/2 : cfg->act_h;
                    bool outside = px>=aw || py>=ah;
                    if (cfg->typed_misalign==6) {
                        // The misaligned typed origin loads zero, as specified by the stock replay.
                        uint32_t lo=0, hi=k==5?8:16;
                        outside = px<lo || py<lo || px>=hi || py>=hi;
                    }
                    if (outside && memcmp(ps,pb,outs[k]->bpp) != 0) {
                        fprintf(stderr,"stock border modified: %s %u,%u\n",onames[k],px,py); return 1;
                    }
                    if (memcmp(ps, pb, outs[k]->bpp) == 0) untouched_sum++;
                    else {
                        touched_sum++;
                        if (memcmp(pb, zero16, outs[k]->bpp) == 0) cleared_zero_sum++;
                    }
                }
            }
            if (ci == 0 && material == 0) {
                // Negative control: 1-bit flip in cand must be detected by comparator
                rb_cand[0][0] ^= 1u;
                size_t neg = compare_buf("neg_ctrl", rb_base[0], rb_cand[0], rbsz[0], outs[0]->w, outs[0]->bpp);
                rb_cand[0][0] ^= 1u;
                printf("NEGATIVE_CONTROL 1bit_flip_diffs=%zu\n", neg);
                if (neg != 1) { fprintf(stderr, "negative control failed!\n"); return 1; }
            }
            printf("CASE %-26s groups=%4u total_diffs=%zu (touched=%zu zero=%zu untouched=%zu)\n",
                   cfg->name, gx, case_diffs, touched_sum, cleared_zero_sum, untouched_sum);
            if (!touched_sum) { fprintf(stderr,"no output writes\n"); return 1; }
            total_diffs += case_diffs;

            for (int k = 0; k < 6; k++) { free(rb_sent[k]); free(rb_base[k]); free(rb_cand[k]); }
            if (do_bench) {
                if (case_diffs) return 1;
                struct timespec now; clock_gettime(CLOCK_MONOTONIC,&now);
                double start=now.tv_sec+now.tv_nsec/1e9;
                do {
                    time_pipeline_us(&ctx,ctx.pipe_base,gx,16);
                    time_pipeline_us(&ctx,ctx.pipe_cand,gx,16);
                    clock_gettime(CLOCK_MONOTONIC,&now);
                } while (now.tv_sec+now.tv_nsec/1e9-start<2.0);
                for(int round=0;round<48;round++) {
                    double samples[3][2]; int used[3]={0};
                    const int fwd[6]={0,1,2,2,1,0}, rev[6]={2,1,0,0,1,2};
                    const int *order=round%2?rev:fwd;
                    for(int j=0;j<6;j++) {
                        int arm=order[j];
                        samples[arm][used[arm]++]=time_pipeline_us(&ctx,arm==2?ctx.pipe_cand:ctx.pipe_base,gx,16);
                    }
                    printf("TRIPLE,%d,%s,%d,%s,%.6f,%.6f,%.6f\n",material,cfg->name,round,round%2?"BAAAAB":"AABBAA",(samples[0][0]+samples[0][1])/2,(samples[1][0]+samples[1][1])/2,(samples[2][0]+samples[2][1])/2);
                }
            }

        }
        }
        printf("PARITY TOTAL DIFFS: %zu\n", total_diffs);
        destroy_scene_imgs(&ctx, &s);
        if (total_diffs != 0) return 1;
    }

    return 0;
}
