/* Shared deterministic host for mobile lifecycle and LAN chooser tests. */
#include "stasis_network.h"

struct stasis_network_host {
    int active;
};

static stasis_network_host network_host;
static int network_start_result = 1;
static uint32_t expected_bind_ipv4;
static int network_start_calls;
static int network_stop_calls;
static int network_url_error;

int32_t stasis_network_supported(void) { return 1; }
int32_t stasis_network_random_seed(void) { return 1234; }
stasis_network_host *stasis_network_host_start_bind(
    uint16_t port,
    uint32_t bind_ipv4,
    const unsigned char *bundle,
    size_t bundle_length,
    uint16_t *out_port
) {
    static const unsigned char fixture[] = "network lifecycle fixture";
    CHECK(port == 0);
    CHECK(bind_ipv4 == expected_bind_ipv4);
    CHECK(bundle != NULL && bundle_length == sizeof(fixture) - 1);
    CHECK(memcmp(bundle, fixture, sizeof(fixture) - 1) == 0);
    CHECK(out_port != NULL);
    network_start_calls += 1;
    if (!network_start_result) return NULL;
    *out_port = 4312;
    network_host.active = 1;
    return &network_host;
}
int32_t stasis_network_host_poll(stasis_network_host *host, stasis_network_event *event) {
    (void)host; (void)event; return 0;
}
int32_t stasis_network_host_send(
    stasis_network_host *host,
    uint32_t connection,
    const unsigned char *payload,
    size_t length
) {
    (void)host; (void)connection; (void)payload; (void)length; return 0;
}
int32_t stasis_network_host_status(stasis_network_host *host) {
    return host != NULL && host->active;
}
uint32_t stasis_network_host_overflow_count(stasis_network_host *host) {
    (void)host; return 0;
}
uint16_t stasis_network_host_port(stasis_network_host *host) {
    return host != NULL && host->active ? 4312 : 0;
}
int32_t stasis_network_host_copy_join_card(
    stasis_network_host *host,
    char *out,
    size_t capacity,
    size_t *out_length
) {
    const char *card = "http://192.0.2.20:4312/";
    size_t length = strlen(card);
    if (host == NULL || !host->active || capacity <= length || out_length == NULL) return -1;
    memcpy(out, card, length + 1);
    *out_length = length;
    return 0;
}
int32_t stasis_network_host_copy_join_url(
    stasis_network_host *host,
    char *out,
    size_t capacity,
    size_t *out_length
) {
    const char *url = "http://192.0.2.20:4312/session?pair=private";
    if (network_url_error) return network_url_error;
    size_t length = strlen(url);
    if (host == NULL || !host->active || capacity <= length || out_length == NULL) return -1;
    memcpy(out, url, length + 1);
    *out_length = length;
    return 0;
}
int32_t stasis_network_host_publish_supervision_join_url(stasis_network_host *host) {
    return host != NULL && host->active ? 0 : -1;
}
void stasis_network_host_stop(stasis_network_host *host) {
    CHECK(host == &network_host && host->active);
    network_stop_calls += 1;
    host->active = 0;
}
