#include <stdint.h>

char *spotishit_ios_play(const char *token, const char *tracks_json, const char *cache_directory);
void spotishit_ios_control(int32_t action, uint64_t position_ms);
char *spotishit_ios_state(void);
void spotishit_ios_free(char *value);
