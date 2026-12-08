#ifndef ISKRA_X_CLASSIC_API_H
#define ISKRA_X_CLASSIC_API_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Call through the native account SDK. It verifies the active account and
 * borrows the 96-byte identity for exactly one synchronous invocation.
 * The identity is account ID, Nostr public key, and Nostr secret key.
 * The key parameter points to a separate 32-byte platform storage key.
 * JSON inputs are byte strings of the supplied lengths. */
uint64_t iskra_x_classic_open_authorized(
    const char *path,
    const uint8_t *key,
    const uint8_t *config,
    size_t config_len,
    const uint8_t *identity
);

char *iskra_x_classic_request_authorized(
    uint64_t handle,
    const uint8_t *request,
    size_t request_len,
    const uint8_t *identity
);

void iskra_x_classic_free(char *response);
void iskra_x_classic_close(uint64_t handle);

#ifdef __cplusplus
}
#endif

#endif
