/*
 * Writes sine1k_44100_stereo_s24.alac: 0.5 s of a 1 kHz sine (amplitude 1/8) encoded as
 * Apple Lossless, 44.1 kHz stereo, 24-bit, by libavcodec's ALAC encoder. File layout:
 * records of a 16-bit big-endian length and that many bytes; the first record is the
 * encoder's extradata (the 36-byte 'alac' atom holding the ALACSpecificConfig), every other
 * one a packet.
 *
 *   cc -O2 -o make_alac make_alac.c $(pkg-config --cflags --libs libavcodec libavutil) -lm
 *   ./make_alac sine1k_44100_stereo_s24.alac
 */
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>

#define RATE 44100
#define CHANNELS 2
#define SAMPLES (RATE / 2)

static void put_record(FILE *f, const uint8_t *data, unsigned len) {
    uint8_t hdr[2] = {(uint8_t)(len >> 8), (uint8_t)len};
    fwrite(hdr, 1, 2, f);
    fwrite(data, 1, len, f);
}

static int drain(AVCodecContext *ctx, AVPacket *pkt, FILE *f) {
    for (;;) {
        int ret = avcodec_receive_packet(ctx, pkt);
        if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
            return 0;
        }
        if (ret < 0) {
            return ret;
        }
        put_record(f, pkt->data, (unsigned)pkt->size);
        av_packet_unref(pkt);
    }
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s out.alac\n", argv[0]);
        return 2;
    }
    const AVCodec *codec = avcodec_find_encoder(AV_CODEC_ID_ALAC);
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    ctx->sample_rate = RATE;
    ctx->sample_fmt = AV_SAMPLE_FMT_S32P;
    ctx->bits_per_raw_sample = 24;
    av_channel_layout_default(&ctx->ch_layout, CHANNELS);
    if (avcodec_open2(ctx, codec, NULL) < 0) {
        fprintf(stderr, "cannot open the ALAC encoder\n");
        return 1;
    }
    FILE *f = fopen(argv[1], "wb");
    put_record(f, ctx->extradata, (unsigned)ctx->extradata_size);

    AVFrame *frame = av_frame_alloc();
    AVPacket *pkt = av_packet_alloc();
    int done = 0;
    while (done < SAMPLES) {
        int n = SAMPLES - done < ctx->frame_size ? SAMPLES - done : ctx->frame_size;
        frame->nb_samples = n;
        frame->format = ctx->sample_fmt;
        av_channel_layout_copy(&frame->ch_layout, &ctx->ch_layout);
        av_frame_get_buffer(frame, 0);
        for (int i = 0; i < n; i++) {
            double t = (double)(done + i) / RATE;
            /* 24-bit value, left-justified in 32 bits as libavcodec expects. */
            int32_t v = (int32_t)lrint(sin(2 * M_PI * 1000 * t) * (1 << 23) / 8);
            for (int c = 0; c < CHANNELS; c++) {
                ((int32_t *)frame->data[c])[i] = v * 256;
            }
        }
        if (avcodec_send_frame(ctx, frame) < 0 || drain(ctx, pkt, f) < 0) {
            fprintf(stderr, "encode error\n");
            return 1;
        }
        av_frame_unref(frame);
        done += n;
    }
    avcodec_send_frame(ctx, NULL);
    drain(ctx, pkt, f);
    fclose(f);
    printf("frame size %d, extradata %d bytes\n", ctx->frame_size, ctx->extradata_size);
    av_packet_free(&pkt);
    av_frame_free(&frame);
    avcodec_free_context(&ctx);
    return 0;
}
