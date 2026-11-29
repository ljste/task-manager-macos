#include <IOKit/IOKitLib.h>
#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <string.h>

// AppleSMC user-client message layout on arm64.
typedef struct {
    uint32_t key;
    uint8_t version[6];
    uint16_t limits_version, limits_length;
    uint32_t cpu_limit, gpu_limit, memory_limit;
    struct {
        uint32_t size, type;
        uint8_t attributes;
    } info;
    uint8_t result, status, command;
    uint32_t index;
    uint8_t bytes[32];
} SMCMessage;

_Static_assert(sizeof(SMCMessage) == 80 && offsetof(SMCMessage, bytes) == 48, "SMC message layout");

io_connect_t tm_temperature_open(void) {
    io_service_t service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("AppleSMCKeysEndpoint"));
    if (!service) return IO_OBJECT_NULL;
    io_connect_t connection = IO_OBJECT_NULL;
    kern_return_t status = IOServiceOpen(service, mach_task_self(), 0, &connection);
    IOObjectRelease(service);
    return status == KERN_SUCCESS ? connection : IO_OBJECT_NULL;
}

static bool smc_read(io_connect_t connection, const SMCMessage *request, SMCMessage *reply) {
    size_t size = sizeof(*reply);
    return IOConnectCallStructMethod(connection, 2, request, sizeof(*request), reply, &size) == KERN_SUCCESS
        && size == sizeof(*reply) && reply->result == 0;
}

bool tm_temperature_has_sensor(io_connect_t connection, uint32_t key) {
    const SMCMessage request = {.key = key, .command = 9}; // Read key metadata.
    SMCMessage reply = {0};
    return smc_read(connection, &request, &reply)
        && reply.info.type == 'flt ' && reply.info.size == sizeof(float);
}

float tm_temperature_read(io_connect_t connection, uint32_t key) {
    const SMCMessage request = {.key = key, .info.size = sizeof(float), .command = 5}; // Read bytes.
    SMCMessage reply = {0};
    if (!smc_read(connection, &request, &reply)) return NAN;
    float value;
    memcpy(&value, reply.bytes, sizeof(value));
    return value;
}

void tm_temperature_close(io_connect_t connection) {
    IOServiceClose(connection);
}
