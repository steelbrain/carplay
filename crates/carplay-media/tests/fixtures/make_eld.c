/*
 * Writes sine1k_48000_stereo.eld: 0.5 s of a 1 kHz sine (amplitude 1/8) encoded as AAC-ELD,
 * 48 kHz stereo, 480-sample frames, no SBR, by libfdk-aac (this FFmpeg build has no ELD
 * encoder). File layout: records of a 16-bit big-endian length and that many bytes; the
 * first record is the encoder's AudioSpecificConfig, every other one a raw access unit.
 *
 *   cc -O2 -o make_eld make_eld.c $(pkg-config --cflags --libs fdk-aac) -lm
 *   ./make_eld sine1k_48000_stereo.eld
 */
#include <fdk-aac/aacenc_lib.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>

#define RATE 48000
#define CHANNELS 2
#define FRAME 480

static void put_record(FILE *f, const uint8_t *data, unsigned len) {
    uint8_t hdr[2] = {(uint8_t)(len >> 8), (uint8_t)len};
    fwrite(hdr, 1, 2, f);
    fwrite(data, 1, len, f);
}

static int encode(HANDLE_AACENCODER enc, FILE *f, int16_t *pcm, int samples) {
    uint8_t out[4096];
    void *in_ptr = pcm, *out_ptr = out;
    INT in_id = IN_AUDIO_DATA, in_size = samples * 2, in_el = 2;
    INT out_id = OUT_BITSTREAM_DATA, out_size = sizeof(out), out_el = 1;
    AACENC_BufDesc in_buf = {1, &in_ptr, &in_id, &in_size, &in_el};
    AACENC_BufDesc out_buf = {1, &out_ptr, &out_id, &out_size, &out_el};
    AACENC_InArgs in_args = {samples, 0};
    AACENC_OutArgs out_args = {0};
    AACENC_ERROR err = aacEncEncode(enc, samples > 0 ? &in_buf : NULL, &out_buf, &in_args, &out_args);
    if (err == AACENC_ENCODE_EOF) {
        return 1;
    }
    if (err != AACENC_OK) {
        fprintf(stderr, "encode error %d\n", err);
        return -1;
    }
    if (out_args.numOutBytes > 0) {
        put_record(f, out, (unsigned)out_args.numOutBytes);
    }
    return samples > 0 || out_args.numOutBytes > 0 ? 0 : 1;
}

int main(int argc, char **argv) {
    HANDLE_AACENCODER enc;
    AACENC_InfoStruct info;
    FILE *f;
    int16_t pcm[FRAME * CHANNELS];
    long n = 0;

    if (argc != 2 || aacEncOpen(&enc, 0, CHANNELS) != AACENC_OK) {
        return 1;
    }
    aacEncoder_SetParam(enc, AACENC_AOT, AOT_ER_AAC_ELD);
    aacEncoder_SetParam(enc, AACENC_SAMPLERATE, RATE);
    aacEncoder_SetParam(enc, AACENC_CHANNELMODE, MODE_2);
    aacEncoder_SetParam(enc, AACENC_CHANNELORDER, 1);
    aacEncoder_SetParam(enc, AACENC_BITRATE, 64000);
    aacEncoder_SetParam(enc, AACENC_TRANSMUX, TT_MP4_RAW);
    aacEncoder_SetParam(enc, AACENC_GRANULE_LENGTH, FRAME);
    aacEncoder_SetParam(enc, AACENC_SBR_MODE, 0);
    if (aacEncEncode(enc, NULL, NULL, NULL, NULL) != AACENC_OK || aacEncInfo(enc, &info) != AACENC_OK) {
        return 1;
    }
    f = fopen(argv[1], "wb");
    if (f == NULL) {
        return 1;
    }
    put_record(f, info.confBuf, info.confSize);
    for (int frame = 0; frame < RATE / 2 / FRAME; frame++) {
        for (int i = 0; i < FRAME; i++, n++) {
            int16_t s = (int16_t)(4096.0 * sin(2.0 * M_PI * 1000.0 * (double)n / RATE));
            pcm[i * 2] = s;
            pcm[i * 2 + 1] = s;
        }
        if (encode(enc, f, pcm, FRAME * CHANNELS) < 0) {
            return 1;
        }
    }
    while (encode(enc, f, pcm, -1) == 0) {
    }
    fclose(f);
    aacEncClose(&enc);
    return 0;
}
