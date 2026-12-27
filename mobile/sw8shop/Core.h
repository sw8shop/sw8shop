// The C functions of mobile/core. Swift sees them through this bridging header.
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef void (*sw8_views)(void *context, const uint8_t *json, size_t len);
typedef void (*sw8_part)(uint64_t part, const uint8_t *head, size_t head_len, const uint8_t *body, size_t body_len);

void *sw8_start(const char *dir, const uint8_t *seed, sw8_views views, void *context);
void sw8_host(const void *core, const char *json);
void sw8_panel(const void *core, uint64_t panel, const char *json);
void sw8_done(const void *core, uint64_t done, const char *json);
void sw8_focus(const void *core, bool has);
void sw8_network(const void *core);
void sw8_notices_allowed(const void *core, bool allowed);
void sw8_notice_opened(const void *core, uint64_t id);
void sw8_call(const void *core, const char *id, const char *told);
bool sw8_call_again(const void *core, const char *id, const char *handle);
uint8_t *sw8_panel_file(const void *core, uint64_t panel, const char *path, size_t *len);
void sw8_free_bytes(uint8_t *bytes, size_t len);
void sw8_panel_part(const void *core, uint64_t panel, const char *path, const char *range, uint64_t part, sw8_part done);
const char *sw8_panel_policy(void);
char *sw8_page(void);
char *sw8_pair(const void *core, const char *pair);
char *sw8_allow(const void *core);
void sw8_free(char *s);
