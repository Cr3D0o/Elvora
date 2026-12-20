#ifndef ELVORA_ASTRIX_H
#define ELVORA_ASTRIX_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Opaque handle to the native Rust ASTRIX Vision engine.
typedef struct AstrixPipeline AstrixPipeline;

/// One frame produced by the Rust engine. `texture` is an `MTLTexture` that the caller must
/// retain during the callback; `lease` must be passed to `astrix_lease_release` exactly once.
typedef struct {
    const void * _Nullable texture;
    int64_t timestamp_value;
    int32_t timestamp_timescale;
    uint64_t source_sequence;
    bool generated;
    void * _Nullable lease;
} AstrixPresentedFrame;

typedef struct {
    uint64_t source_frames;
    uint64_t generated_frames;
    uint64_t dropped_frames;
    uint64_t duplicate_frames;
    uint64_t scene_cuts;
    double gpu_ms;
} AstrixSample;

typedef struct {
    bool cut;
    bool duplicate;
} AstrixSceneFlags;

typedef void (*AstrixPresentCallback)(void * _Nullable context,
                                     const AstrixPresentedFrame * _Nonnull frame);
typedef void (*AstrixStateCallback)(void * _Nullable context, int32_t state,
                                    const char * _Nonnull detail);

const char * _Nonnull astrix_shader_source(void);
AstrixSceneFlags astrix_scene_flags(const float * _Nullable previous,
                                    const float * _Nullable current, size_t count);
bool astrix_luma_sample(const uint8_t * _Nullable pixels, size_t width, size_t height,
                        size_t bytes_per_row, float * _Nullable out);

AstrixPipeline * _Nullable astrix_pipeline_create(void * _Nonnull device, void * _Nullable context,
                                                  AstrixPresentCallback _Nullable present,
                                                  AstrixStateCallback _Nullable state,
                                                  char * _Nullable error_buffer,
                                                  size_t error_buffer_len);
void astrix_pipeline_destroy(AstrixPipeline * _Nullable pipeline);
void astrix_pipeline_process(AstrixPipeline * _Nonnull pipeline, void * _Nonnull pixel_buffer,
                             int64_t timestamp_value, int32_t timestamp_timescale,
                             uint64_t sequence, bool scene_cut, bool duplicate);
void astrix_pipeline_set_generation_enabled(AstrixPipeline * _Nonnull pipeline, bool enabled);
void astrix_pipeline_stop(AstrixPipeline * _Nonnull pipeline);
void astrix_pipeline_sample(const AstrixPipeline * _Nullable pipeline, AstrixSample * _Nonnull out);
void astrix_lease_release(void * _Nullable lease);

#ifdef __cplusplus
}
#endif

#endif
