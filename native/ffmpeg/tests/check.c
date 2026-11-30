// Probe the installed SDK with its public API. Each fixture must produce output
// from the expected codec; simply recognizing the container is insufficient.
#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavformat/avformat.h>
#include <stdio.h>
#include <string.h>

static void inventory(void) {
    void *it = NULL;
    const AVCodec *codec;
    while ((codec = av_codec_iterate(&it)))
        printf("%s %s\n", av_codec_is_decoder(codec) ? "decoder" : "encoder", codec->name);
    it = NULL;
    const AVInputFormat *in;
    while ((in = av_demuxer_iterate(&it))) printf("demuxer %s\n", in->name);
    it = NULL;
    const AVOutputFormat *out;
    while ((out = av_muxer_iterate(&it))) printf("muxer %s\n", out->name);
    it = NULL;
    const AVBitStreamFilter *bsf;
    while ((bsf = av_bsf_iterate(&it))) printf("bsf %s\n", bsf->name);
}

static int decode(const char *path, const char *name) {
    AVFormatContext *input = NULL;
    AVCodecContext *ctx = NULL;
    AVPacket *packet = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    int success = 0, frames = 0;
    const int required = strstr(path, ".mpg") || strstr(path, ".vob") ? 2 : 1;
    if (!frame || !packet || avformat_open_input(&input, path, NULL, NULL) < 0 ||
        avformat_find_stream_info(input, NULL) < 0) goto done;
    // MOV registers the v410 fourcc as rawvideo. Exercise the dedicated decoder
    // on the demuxed packets too, with the dimensions and packing from MOV.
    int packed = !strcmp(name, "v410");
    unsigned stream = 0;
    while (stream < input->nb_streams &&
           strcmp(avcodec_get_name(input->streams[stream]->codecpar->codec_id), packed ? "rawvideo" : name)) stream++;
    if (stream == input->nb_streams) goto done;
    const AVCodecParameters *par = input->streams[stream]->codecpar;
    const AVCodec *codec = packed ? avcodec_find_decoder_by_name(name) : avcodec_find_decoder(par->codec_id);
    if (packed && par->codec_tag != MKTAG('v', '4', '1', '0')) goto done;
    if (!codec || !(ctx = avcodec_alloc_context3(codec)) ||
        avcodec_parameters_to_context(ctx, par) < 0) goto done;
    ctx->codec_id = codec->id;
    ctx->pkt_timebase = input->streams[stream]->time_base;
    if (avcodec_open2(ctx, codec, NULL) < 0) goto done;
    for (;;) {
        int result = av_read_frame(input, packet);
        int eof = result == AVERROR_EOF;
        if (!eof && result < 0) break;
        if (eof || packet->stream_index == (int)stream) {
            if (par->codec_type == AVMEDIA_TYPE_SUBTITLE) {
                AVSubtitle sub = {0};
                int got = 0;
                result = avcodec_decode_subtitle2(ctx, &sub, &got, packet);
                success = result >= 0 && got && sub.num_rects > 0;
                avsubtitle_free(&sub);
            } else {
                result = avcodec_send_packet(ctx, eof ? NULL : packet);
                if (result >= 0) {
                    result = avcodec_receive_frame(ctx, frame);
                    while (result >= 0) {
                        if (frame->width > 0 || frame->nb_samples > 0) frames++;
                        av_frame_unref(frame);
                        result = avcodec_receive_frame(ctx, frame);
                    }
                    success = frames >= required;
                }
            }
            if (success || (result < 0 && result != AVERROR(EAGAIN))) break;
        }
        av_packet_unref(packet);
        if (eof) break;
    }
done:
    av_frame_free(&frame);
    av_packet_free(&packet);
    avcodec_free_context(&ctx);
    avformat_close_input(&input);
    if (!success) fprintf(stderr, "%s: no decoded %s output\n", path, name);
    return !success;
}

int main(int argc, char **argv) {
    if (argc == 1) { inventory(); return 0; }
    return argc == 3 ? decode(argv[1], argv[2]) : 2;
}
