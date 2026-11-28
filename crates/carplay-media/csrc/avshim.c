/*
 * libavcodec shim. See avshim.h for the contract.
 *
 * Works with FFmpeg 4.x through 9.x: the only API differences that matter here
 * (channel layouts) are handled with version checks below, and pixel formats are
 * classified through the pixel format descriptor instead of by enum value.
 */
#include "avshim.h"

#include <errno.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <libavutil/error.h>
#include <libavutil/frame.h>
#include <libavutil/mem.h>
#include <libavutil/pixdesc.h>
#include <libavutil/samplefmt.h>
#include <libavutil/version.h>

#if LIBAVUTIL_VERSION_INT >= AV_VERSION_INT(57, 24, 100)
#define CPM_FRAME_CHANNELS(f) ((f)->ch_layout.nb_channels)
#else
#define CPM_FRAME_CHANNELS(f) ((f)->channels)
#endif

struct cpm_decoder {
    AVCodecContext *ctx;
    AVPacket *pkt;
    AVFrame *scratch; /* receive target */
    AVFrame *current; /* last successfully received frame */
    int has_current;
};

static int map_error(int err) {
    if (err == AVERROR(EAGAIN)) {
        return CPM_AGAIN;
    }
    if (err == AVERROR_EOF) {
        return CPM_EOF;
    }
    return err;
}

int cpm_decoder_create(int32_t codec, const uint8_t *extradata, size_t extradata_len,
                       int32_t threads, int32_t sample_rate, int32_t channels,
                       cpm_decoder **out) {
    enum AVCodecID id;
    const AVCodec *dec_codec;
    cpm_decoder *dec;
    int ret;

    if (out == NULL || (extradata == NULL && extradata_len != 0) || extradata_len > (1u << 24) ||
        threads < 0 || sample_rate < 0 || channels < 0 || channels > CPM_MAX_PLANES) {
        return CPM_ERR_ARGS;
    }
    *out = NULL;

    switch (codec) {
    case CPM_CODEC_H264:
        id = AV_CODEC_ID_H264;
        break;
    case CPM_CODEC_AAC:
        id = AV_CODEC_ID_AAC;
        break;
    case CPM_CODEC_HEVC:
        id = AV_CODEC_ID_HEVC;
        break;
    case CPM_CODEC_OPUS:
        id = AV_CODEC_ID_OPUS;
        break;
    case CPM_CODEC_ALAC:
        id = AV_CODEC_ID_ALAC;
        break;
    default:
        return CPM_ERR_ARGS;
    }

    dec_codec = avcodec_find_decoder(id);
    if (dec_codec == NULL) {
        return CPM_ERR_NO_DECODER;
    }

    dec = av_mallocz(sizeof(*dec));
    if (dec == NULL) {
        return CPM_ERR_NOMEM;
    }
    dec->ctx = avcodec_alloc_context3(dec_codec);
    dec->pkt = av_packet_alloc();
    dec->scratch = av_frame_alloc();
    dec->current = av_frame_alloc();
    if (dec->ctx == NULL || dec->pkt == NULL || dec->scratch == NULL || dec->current == NULL) {
        cpm_decoder_destroy(dec);
        return CPM_ERR_NOMEM;
    }

    if (extradata_len > 0) {
        dec->ctx->extradata = av_mallocz(extradata_len + AV_INPUT_BUFFER_PADDING_SIZE);
        if (dec->ctx->extradata == NULL) {
            cpm_decoder_destroy(dec);
            return CPM_ERR_NOMEM;
        }
        memcpy(dec->ctx->extradata, extradata, extradata_len);
        dec->ctx->extradata_size = (int)extradata_len;
    }

    /* Output every frame as soon as it is decoded: no reordering delay. */
    dec->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    dec->ctx->thread_type = FF_THREAD_SLICE;
    dec->ctx->thread_count = threads;
    if (dec->ctx->codec_type == AVMEDIA_TYPE_AUDIO) {
        if (sample_rate > 0) {
            dec->ctx->sample_rate = sample_rate;
        }
        if (channels > 0) {
#if LIBAVUTIL_VERSION_INT >= AV_VERSION_INT(57, 24, 100)
            av_channel_layout_uninit(&dec->ctx->ch_layout);
            av_channel_layout_default(&dec->ctx->ch_layout, channels);
#else
            dec->ctx->channels = channels;
            dec->ctx->channel_layout = av_get_default_channel_layout(channels);
#endif
        }
    }

    ret = avcodec_open2(dec->ctx, dec_codec, NULL);
    if (ret < 0) {
        cpm_decoder_destroy(dec);
        return ret;
    }

    *out = dec;
    return CPM_OK;
}

int cpm_decoder_send(cpm_decoder *dec, const uint8_t *data, size_t len) {
    int ret;

    if (dec == NULL || data == NULL || len == 0 || len > (size_t)INT32_MAX) {
        return CPM_ERR_ARGS;
    }
    /* Not reference counted: avcodec_send_packet copies it into a padded buffer. */
    av_packet_unref(dec->pkt);
    dec->pkt->data = (uint8_t *)data;
    dec->pkt->size = (int)len;
    ret = avcodec_send_packet(dec->ctx, dec->pkt);
    dec->pkt->data = NULL;
    dec->pkt->size = 0;
    return map_error(ret);
}

int cpm_decoder_send_eof(cpm_decoder *dec) {
    if (dec == NULL) {
        return CPM_ERR_ARGS;
    }
    return map_error(avcodec_send_packet(dec->ctx, NULL));
}

int cpm_decoder_receive(cpm_decoder *dec) {
    int ret;

    if (dec == NULL) {
        return CPM_ERR_ARGS;
    }
    ret = avcodec_receive_frame(dec->ctx, dec->scratch);
    if (ret < 0) {
        return map_error(ret);
    }
    av_frame_unref(dec->current);
    av_frame_move_ref(dec->current, dec->scratch);
    dec->has_current = 1;
    return CPM_OK;
}

static int describe_video(const AVFrame *f, cpm_frame *out) {
    const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get((enum AVPixelFormat)f->format);
    int i;

    if (desc == NULL || desc->nb_components != 3 || (desc->flags & AV_PIX_FMT_FLAG_RGB) ||
        (desc->flags & AV_PIX_FMT_FLAG_BE) || desc->log2_chroma_w != 1 || desc->log2_chroma_h != 1 ||
        desc->comp[0].depth != 8 || desc->comp[1].depth != 8 || desc->comp[2].depth != 8 ||
        desc->comp[0].plane != 0) {
        return CPM_ERR_UNSUPPORTED;
    }
    if (desc->comp[1].plane == 1 && desc->comp[2].plane == 2) {
        out->format = CPM_PIX_YUV420P; /* also covers the deprecated YUVJ420P */
        out->nb_planes = 3;
    } else if (desc->comp[1].plane == 1 && desc->comp[2].plane == 1 && desc->comp[1].offset == 0 &&
               desc->comp[2].offset == 1 && desc->comp[1].step == 2) {
        out->format = CPM_PIX_NV12;
        out->nb_planes = 2;
    } else {
        return CPM_ERR_UNSUPPORTED;
    }

    out->kind = CPM_KIND_VIDEO;
    out->width = f->width;
    out->height = f->height;
    out->full_range = f->color_range == AVCOL_RANGE_JPEG;
    switch (f->colorspace) {
    case AVCOL_SPC_BT709:
        out->colorspace = CPM_CSP_BT709;
        break;
    case AVCOL_SPC_BT470BG:
    case AVCOL_SPC_SMPTE170M:
        out->colorspace = CPM_CSP_BT601;
        break;
    default:
        out->colorspace = CPM_CSP_UNSPECIFIED;
        break;
    }
    for (i = 0; i < out->nb_planes; i++) {
        if (f->data[i] == NULL || f->linesize[i] <= 0) {
            return CPM_ERR_UNSUPPORTED;
        }
        out->data[i] = f->data[i];
        out->linesize[i] = f->linesize[i];
    }
    return CPM_OK;
}

static int describe_audio(const AVFrame *f, cpm_frame *out) {
    enum AVSampleFormat fmt = (enum AVSampleFormat)f->format;
    enum AVSampleFormat packed = av_get_packed_sample_fmt(fmt);
    int channels = CPM_FRAME_CHANNELS(f);
    int planar = av_sample_fmt_is_planar(fmt);
    int i;

    switch (packed) {
    case AV_SAMPLE_FMT_S16:
        out->format = CPM_SAMPLE_S16;
        break;
    case AV_SAMPLE_FMT_S32:
        out->format = CPM_SAMPLE_S32;
        break;
    case AV_SAMPLE_FMT_FLT:
        out->format = CPM_SAMPLE_F32;
        break;
    case AV_SAMPLE_FMT_DBL:
        out->format = CPM_SAMPLE_F64;
        break;
    default:
        return CPM_ERR_UNSUPPORTED;
    }
    if (channels <= 0 || channels > CPM_MAX_PLANES || f->nb_samples < 0 || f->linesize[0] < 0) {
        return CPM_ERR_UNSUPPORTED;
    }

    out->kind = CPM_KIND_AUDIO;
    out->sample_rate = f->sample_rate;
    out->channels = channels;
    out->nb_samples = f->nb_samples;
    out->planar = planar;
    out->nb_planes = planar ? channels : 1;
    for (i = 0; i < out->nb_planes; i++) {
        if (f->extended_data == NULL || f->extended_data[i] == NULL) {
            return CPM_ERR_UNSUPPORTED;
        }
        out->data[i] = f->extended_data[i];
        out->linesize[i] = f->linesize[0];
    }
    return CPM_OK;
}

int cpm_decoder_current(const cpm_decoder *dec, cpm_frame *out) {
    if (dec == NULL || out == NULL) {
        return CPM_ERR_ARGS;
    }
    memset(out, 0, sizeof(*out));
    if (!dec->has_current) {
        return CPM_AGAIN;
    }
    switch (dec->ctx->codec_type) {
    case AVMEDIA_TYPE_VIDEO:
        return describe_video(dec->current, out);
    case AVMEDIA_TYPE_AUDIO:
        return describe_audio(dec->current, out);
    default:
        return CPM_ERR_UNSUPPORTED;
    }
}

int cpm_decoder_take_video(cpm_decoder *dec, cpm_video **out) {
    AVFrame *frame;

    if (dec == NULL || out == NULL || dec->ctx->codec_type != AVMEDIA_TYPE_VIDEO) {
        return CPM_ERR_ARGS;
    }
    *out = NULL;
    if (!dec->has_current) {
        return CPM_AGAIN;
    }
    frame = av_frame_alloc();
    if (frame == NULL) {
        return CPM_ERR_NOMEM;
    }
    av_frame_move_ref(frame, dec->current);
    dec->has_current = 0;
    *out = (cpm_video *)frame;
    return CPM_OK;
}

int cpm_video_describe(const cpm_video *video, cpm_frame *out) {
    if (video == NULL || out == NULL) {
        return CPM_ERR_ARGS;
    }
    memset(out, 0, sizeof(*out));
    return describe_video((const AVFrame *)video, out);
}

void cpm_video_free(cpm_video *video) {
    AVFrame *frame = (AVFrame *)video;

    av_frame_free(&frame);
}

void cpm_decoder_flush(cpm_decoder *dec) {
    if (dec == NULL) {
        return;
    }
    avcodec_flush_buffers(dec->ctx);
    av_frame_unref(dec->current);
    dec->has_current = 0;
}

void cpm_decoder_destroy(cpm_decoder *dec) {
    if (dec == NULL) {
        return;
    }
    avcodec_free_context(&dec->ctx);
    av_packet_free(&dec->pkt);
    av_frame_free(&dec->scratch);
    av_frame_free(&dec->current);
    av_free(dec);
}

void cpm_strerror(int err, char *buf, size_t len) {
    const char *msg = NULL;

    if (buf == NULL || len == 0) {
        return;
    }
    switch (err) {
    case CPM_ERR_ARGS:
        msg = "invalid argument to decoder shim";
        break;
    case CPM_ERR_NO_DECODER:
        msg = "FFmpeg was built without this decoder";
        break;
    case CPM_ERR_NOMEM:
        msg = "out of memory";
        break;
    case CPM_ERR_UNSUPPORTED:
        msg = "decoded frame has an unsupported pixel or sample format";
        break;
    case CPM_AGAIN:
        msg = "decoder needs more input";
        break;
    case CPM_EOF:
        msg = "end of stream";
        break;
    default:
        break;
    }
    if (msg != NULL) {
        strncpy(buf, msg, len - 1);
        buf[len - 1] = '\0';
        return;
    }
    if (av_strerror(err, buf, len) < 0) {
        strncpy(buf, "unknown FFmpeg error", len - 1);
        buf[len - 1] = '\0';
    }
}

uint32_t cpm_avcodec_version(void) {
    return avcodec_version();
}
