#include <errno.h>
#include <stdint.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/mem.h>

#if LIBAVCODEC_VERSION_MAJOR != 62 || LIBAVUTIL_VERSION_MAJOR != 60
#error This bridge uses the FFmpeg 8.x Windows shared SDK
#endif

#define EXPORT __declspec(dllexport)
#define MAX_DIMENSION 8192
#define MAX_PIXELS 16777216

typedef struct Decoder {
    AVCodecContext *codec;
    AVPacket *packet;
    AVFrame *frame;
} Decoder;

typedef struct Picture {
    uint32_t width;
    uint32_t height;
    int64_t pts;
    uint32_t chroma_shift;
    uint32_t full_range;
    const uint8_t *planes[3];
    int32_t strides[3];
} Picture;

typedef struct Surface {
    void *texture;
    uint32_t subresource;
    uint32_t width;
    uint32_t height;
    uint32_t full_range;
} Surface;

EXPORT unsigned mc_ffmpeg_abi(void) { return 2; }

EXPORT void mc_ffmpeg_destroy(Decoder *decoder) {
    if (!decoder) return;
    av_frame_free(&decoder->frame);
    av_packet_free(&decoder->packet);
    avcodec_free_context(&decoder->codec);
    av_free(decoder);
}

static enum AVPixelFormat d3d11_format(AVCodecContext *codec, const enum AVPixelFormat *formats) {
    if (codec->sw_pix_fmt != AV_PIX_FMT_YUV420P && codec->sw_pix_fmt != AV_PIX_FMT_YUVJ420P)
        return AV_PIX_FMT_NONE;
    for (; *formats != AV_PIX_FMT_NONE; ++formats) {
        if (*formats == AV_PIX_FMT_D3D11) return *formats;
    }
    return AV_PIX_FMT_NONE;
}

static int create_decoder(Decoder **output, const char *adapter) {
    *output = NULL;
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_HEVC);
    if (!codec) return AVERROR_DECODER_NOT_FOUND;
    Decoder *decoder = av_mallocz(sizeof(*decoder));
    if (!decoder) return AVERROR(ENOMEM);
    decoder->codec = avcodec_alloc_context3(codec);
    decoder->packet = av_packet_alloc();
    decoder->frame = av_frame_alloc();
    if (!decoder->codec || !decoder->packet || !decoder->frame) {
        mc_ffmpeg_destroy(decoder);
        return AVERROR(ENOMEM);
    }

    // Slice workers can cooperate without holding onto the first frame of an idle desktop.
    decoder->codec->thread_count = 4;
    decoder->codec->thread_type = FF_THREAD_SLICE;
    decoder->codec->max_pixels = MAX_PIXELS;
    decoder->codec->err_recognition = AV_EF_EXPLODE;
    decoder->codec->flags |= AV_CODEC_FLAG_UNALIGNED;
    int result = 0;
    if (adapter) {
        result = av_hwdevice_ctx_create(&decoder->codec->hw_device_ctx,
                                        AV_HWDEVICE_TYPE_D3D11VA, adapter, NULL, 0);
        decoder->codec->get_format = d3d11_format;
        decoder->codec->thread_count = 1;
        decoder->codec->extra_hw_frames = 32;
    }
    if (result >= 0) result = avcodec_open2(decoder->codec, codec, NULL);
    if (result < 0) {
        mc_ffmpeg_destroy(decoder);
        return result;
    }
    *output = decoder;
    return 0;
}

EXPORT int mc_ffmpeg_create(Decoder **output) { return create_decoder(output, NULL); }

EXPORT int mc_ffmpeg_d3d11_create(Decoder **output, const char *adapter, void **device) {
    *device = NULL;
    if (!adapter) return AVERROR(EINVAL);
    int result = create_decoder(output, adapter);
    if (result < 0) return result;
    AVHWDeviceContext *hardware = (AVHWDeviceContext *)(*output)->codec->hw_device_ctx->data;
    *device = ((AVD3D11VADeviceContext *)hardware->hwctx)->device;
    return 0;
}

EXPORT void mc_ffmpeg_d3d11_reset(Decoder *decoder) {
    av_frame_unref(decoder->frame);
    avcodec_flush_buffers(decoder->codec);
}

EXPORT int mc_ffmpeg_send(Decoder *decoder, const uint8_t *bytes, int length, int64_t pts) {
    if (!bytes || length <= 0) return AVERROR(EINVAL);
    int result = av_new_packet(decoder->packet, length);
    if (result < 0) return result;
    memcpy(decoder->packet->data, bytes, length);
    decoder->packet->pts = pts;
    result = avcodec_send_packet(decoder->codec, decoder->packet);
    av_packet_unref(decoder->packet);
    return result;
}

static int receive_frame(Decoder *decoder) {
    int result = avcodec_receive_frame(decoder->codec, decoder->frame);
    if (result == AVERROR(EAGAIN) || result == AVERROR_EOF) return 0;
    if (result < 0) return result;

    const AVFrame *frame = decoder->frame;
    if ((frame->flags & AV_FRAME_FLAG_CORRUPT) || frame->decode_error_flags ||
        frame->width < 1 || frame->width > MAX_DIMENSION ||
        frame->height < 1 || frame->height > MAX_DIMENSION ||
        (int64_t)frame->width * frame->height > MAX_PIXELS) return AVERROR_INVALIDDATA;
    return 1;
}

EXPORT int mc_ffmpeg_receive(Decoder *decoder, Picture *picture) {
    int result = receive_frame(decoder);
    if (result <= 0) return result;
    const AVFrame *frame = decoder->frame;
    if (frame->format != AV_PIX_FMT_YUV444P && frame->format != AV_PIX_FMT_YUVJ444P &&
        frame->format != AV_PIX_FMT_YUV420P && frame->format != AV_PIX_FMT_YUVJ420P)
        return AVERROR(ENOSYS);
    if (!frame->data[0] || !frame->data[1] || !frame->data[2]) return AVERROR_INVALIDDATA;

    picture->width = frame->width;
    picture->height = frame->height;
    picture->pts = frame->pts;
    picture->chroma_shift = frame->format == AV_PIX_FMT_YUV420P || frame->format == AV_PIX_FMT_YUVJ420P;
    picture->full_range = frame->color_range == AVCOL_RANGE_JPEG ||
        frame->format == AV_PIX_FMT_YUVJ444P || frame->format == AV_PIX_FMT_YUVJ420P;
    for (int plane = 0; plane < 3; plane++) {
        picture->planes[plane] = frame->data[plane];
        picture->strides[plane] = frame->linesize[plane];
    }
    return 1;
}

EXPORT int mc_ffmpeg_d3d11_receive(Decoder *decoder, Surface *surface) {
    int result = receive_frame(decoder);
    if (result <= 0) return result;
    const AVFrame *frame = decoder->frame;
    if (frame->format != AV_PIX_FMT_D3D11 || !frame->hw_frames_ctx || !frame->data[0])
        return AVERROR(ENOSYS);
    const AVHWFramesContext *frames = (const AVHWFramesContext *)frame->hw_frames_ctx->data;
    if (frames->sw_format != AV_PIX_FMT_NV12) return AVERROR(ENOSYS);
    surface->texture = frame->data[0];
    surface->subresource = (uint32_t)(uintptr_t)frame->data[1];
    surface->width = frame->width;
    surface->height = frame->height;
    surface->full_range = frame->color_range == AVCOL_RANGE_JPEG;
    return 1;
}

EXPORT int mc_ffmpeg_error(int code, char *message, size_t length) {
    return av_strerror(code, message, length);
}
