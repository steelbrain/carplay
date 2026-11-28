/*
 * Minimal, versionless decoding API over libavcodec.
 *
 * The Rust side only sees the types in this header. Everything that depends on
 * FFmpeg's struct layouts (AVCodecContext, AVFrame, AVPacket, ...) stays in
 * avshim.c, which is compiled against whatever FFmpeg headers pkg-config finds.
 *
 * Threading: a decoder may be used from any thread, but not from two threads at
 * once.
 */
#ifndef CARPLAY_MEDIA_AVSHIM_H
#define CARPLAY_MEDIA_AVSHIM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Codecs. */
#define CPM_CODEC_H264 1
#define CPM_CODEC_AAC 2
#define CPM_CODEC_HEVC 3
#define CPM_CODEC_OPUS 4
#define CPM_CODEC_ALAC 5

/* Non-negative status codes. Negative values are FFmpeg AVERROR codes. */
#define CPM_OK 0
#define CPM_AGAIN 1 /* decoder needs more input (or, for send, output must be drained) */
#define CPM_EOF 2   /* decoder fully drained */

/* Error codes produced by the shim itself (all negative, outside AVERROR's FourCC space). */
#define CPM_ERR_ARGS (-1000001)          /* invalid argument */
#define CPM_ERR_NO_DECODER (-1000002)    /* FFmpeg was built without this decoder */
#define CPM_ERR_NOMEM (-1000003)         /* allocation failed */
#define CPM_ERR_UNSUPPORTED (-1000004)   /* decoded frame layout the shim cannot describe */

/* cpm_frame.kind */
#define CPM_KIND_VIDEO 1
#define CPM_KIND_AUDIO 2

/* cpm_frame.format for video */
#define CPM_PIX_YUV420P 1 /* 3 planes: Y, U, V; chroma subsampled 2x2 */
#define CPM_PIX_NV12 2    /* 2 planes: Y, interleaved UV; chroma subsampled 2x2 */

/* cpm_frame.format for audio (see cpm_frame.planar for the layout) */
#define CPM_SAMPLE_S16 1
#define CPM_SAMPLE_S32 2
#define CPM_SAMPLE_F32 3
#define CPM_SAMPLE_F64 4

/* cpm_frame.colorspace */
#define CPM_CSP_UNSPECIFIED 0
#define CPM_CSP_BT601 1
#define CPM_CSP_BT709 2

#define CPM_MAX_PLANES 8

/*
 * Description of the most recently received frame. Pointers stay valid until
 * the next successful cpm_decoder_receive(), cpm_decoder_flush() or
 * cpm_decoder_destroy() on the same decoder.
 */
typedef struct cpm_frame {
    int32_t kind;
    int32_t format;
    /* video */
    int32_t width;
    int32_t height;
    int32_t full_range;
    int32_t colorspace;
    /* audio */
    int32_t sample_rate;
    int32_t channels;
    int32_t nb_samples;
    int32_t planar;
    /* both */
    int32_t nb_planes;
    const uint8_t *data[CPM_MAX_PLANES];
    /* video: bytes per row of each plane; audio: bytes in each plane */
    int32_t linesize[CPM_MAX_PLANES];
} cpm_frame;

typedef struct cpm_decoder cpm_decoder;

/*
 * Create a decoder. `extradata` is the AVCDecoderConfigurationRecord for H.264,
 * the HEVCDecoderConfigurationRecord for HEVC, the AudioSpecificConfig for AAC, the
 * OpusHead for Opus, or the 36-byte `alac` atom for ALAC; it is copied. `threads` is
 * the number of slice threads (0 lets FFmpeg choose). Frame threading is never used
 * because it adds a frame of latency per thread. For audio, `sample_rate` and `channels`
 * (0 = unknown) are preset on the codec context: the AAC decoder does not take the
 * rate from an ER (ELD) AudioSpecificConfig and would otherwise emit invalid frames.
 */
int cpm_decoder_create(int32_t codec, const uint8_t *extradata, size_t extradata_len,
                       int32_t threads, int32_t sample_rate, int32_t channels,
                       cpm_decoder **out);

/* Feed one packet (an access unit or a raw AAC frame). The data is copied. */
int cpm_decoder_send(cpm_decoder *dec, const uint8_t *data, size_t len);

/* Signal end of stream so buffered frames can be drained. */
int cpm_decoder_send_eof(cpm_decoder *dec);

/* Receive the next frame. CPM_OK makes it the current frame. */
int cpm_decoder_receive(cpm_decoder *dec);

/* Describe the current frame. Returns CPM_OK, CPM_AGAIN if there is none, or an error. */
int cpm_decoder_current(const cpm_decoder *dec, cpm_frame *out);

/*
 * A video frame taken out of its decoder. It holds the decoder's reference to the
 * picture's buffers (libavcodec counts references atomically and does not write to a frame
 * it has output), so its planes stay valid and unchanged until cpm_video_free(), whatever
 * the decoder does meanwhile, even after it is destroyed. It may be described and freed on
 * any thread.
 */
typedef struct cpm_video cpm_video;

/*
 * Move the current frame, which must be a video frame, out of the decoder; the decoder has
 * no current frame afterwards. Returns CPM_AGAIN if there is none.
 */
int cpm_decoder_take_video(cpm_decoder *dec, cpm_video **out);

/* Describe a taken frame, as cpm_decoder_current() does; its pointers live as long as it. */
int cpm_video_describe(const cpm_video *video, cpm_frame *out);

void cpm_video_free(cpm_video *video);

/* Drop buffered input and output (after a seek or a stream discontinuity). */
void cpm_decoder_flush(cpm_decoder *dec);

void cpm_decoder_destroy(cpm_decoder *dec);

/* Human-readable text for an error code returned by this API (NUL-terminated). */
void cpm_strerror(int err, char *buf, size_t len);

/* The libavcodec version the shim was linked against (LIBAVCODEC_VERSION_INT layout). */
uint32_t cpm_avcodec_version(void);

#ifdef __cplusplus
}
#endif

#endif
