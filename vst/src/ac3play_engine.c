/* AC3 Play — Open MPC engine shim.
 * The plugin (vendored sampler-core plus the AC3 Play browser/parser/
 * player layer) is a Rust static library (engine/, built by build.sh
 * into vst/native/libac3play_engine.a); this file only adapts its C ABI
 * to the mpc_engine() contract in wrapper/engine.h. */
#include "engine.h"
#include <stddef.h>

extern void *ac3play_create(const char *data_dir);
extern void ac3play_destroy(void *inst);
extern void ac3play_midi(void *inst, const uint8_t *msg, int len);
extern void ac3play_set_param(void *inst, const char *key, const char *val);
extern int ac3play_get_param(void *inst, const char *key, char *buf, int buf_len);
extern void ac3play_render(void *inst, int16_t *out_lr, int frames);
extern void ac3play_song_pos(void *inst, double ppq, double bpm, int playing, int frames);

static const mpc_engine_t AC3PLAY_ENGINE = {
    ac3play_create,
    ac3play_destroy,
    ac3play_midi,
    ac3play_set_param,
    ac3play_get_param,
    ac3play_render,
    NULL, /* process: an instrument, not an effect */
    ac3play_song_pos,
};

const mpc_engine_t *mpc_engine(void) { return &AC3PLAY_ENGINE; }
