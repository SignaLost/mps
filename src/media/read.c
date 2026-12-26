// What's in a media file, and single pictures of it, with FFmpeg and without playing it.
// mod.rs drives it.
//
// FFmpeg gets one file, opened by mps, and can open no other: files like playlists name others,
// which the plugin asking may not be allowed to read.

#include <errno.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/display.h>
#include <libavutil/mathematics.h>
#include <libavutil/pixdesc.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

// how a picture is taken, where it isn't as the file says
typedef struct {
    int x, y, w, h;         // the part of it, in the video's own pixels, before the rest (w 0: all of it)
    double aspect;          // that part's width through its height, before it's turned (0: the file's)
    int turn;               // degrees clockwise (0, 90, 180, 270; -1: the file's)
} MpsView;

// its sound, on the way out
typedef struct {
    int stream, rate, channels, over;
    AVCodecContext *c;      // NULL: nobody listens
    SwrContext *swr;
    float *out;
    int64_t n, room;
    double from;            // after a jump: where it's to go on, in the file's seconds from 0 (NAN: there was none)
    int64_t skip;           // samples to leave out before that
} MpsHear;

typedef struct {
    int fd;
    int64_t pos;
    double until;           // when what's being done takes too long
    AVIOContext *io;
    AVFormatContext *f;
    double start;           // the file's first time, which is 0 for mpv
    double early;           // what there is before that, without pictures
    int stream;             // the video's (-1: none)
    AVCodecContext *c;      // NULL: not needed yet
    AVPacket *pkt;
    AVFrame *frame, *kept;
    double at;              // the time of `kept`
    double went;            // the last frame decode_to gave, with the decoder still there (NAN: it isn't)
    struct SwsContext *sws;
    uint8_t *rgba;
    size_t room;
    // the last keyframe given (still in `rgba`), so a wish for it again (a pointer moving over the
    // seek bar, within one keyframe's stretch) needs no decoding
    int64_t key;            // the packet's time keyframe() found (AV_NOPTS_VALUE: none)
    int64_t last_key;       // the packet's time of what's in `rgba` (AV_NOPTS_VALUE: not a keyframe)
    double key_at;          // the time of the frame keyframe() found
    MpsView view;           // of the last picture: another one's isn't it
    int last_max, last_w, last_h, last_turn, again;
    double last_at;         // NAN: the frame had no time of its own (it's then the time asked for)
    MpsHear hear;
} MpsMedia;

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec * 1e-9;
}

static int too_long(void *m)
{
    return now() > ((MpsMedia *)m)->until;
}

static int read_some(void *ctx, uint8_t *buf, int n)
{
    MpsMedia *m = ctx;
    if (too_long(m))
        return AVERROR_EXIT;
    ssize_t r;
    do
        r = pread(m->fd, buf, n, m->pos);
    while (r < 0 && errno == EINTR);
    if (r < 0)
        return AVERROR(errno);
    m->pos += r;
    return r ? (int)r : AVERROR_EOF;
}

static int64_t seek_to(void *ctx, int64_t to, int whence)
{
    MpsMedia *m = ctx;
    struct stat s;
    if (whence & AVSEEK_SIZE)
        return fstat(m->fd, &s) < 0 ? AVERROR(errno) : s.st_size;
    whence &= ~AVSEEK_FORCE;
    if (whence == SEEK_CUR)
        to += m->pos;
    else if (whence == SEEK_END) {
        if (fstat(m->fd, &s) < 0)
            return AVERROR(errno);
        to += s.st_size;
    }
    return to < 0 ? AVERROR(EINVAL) : (m->pos = to);
}

static int no_other_file(AVFormatContext *f, AVIOContext **pb, const char *url, int flags, AVDictionary **o)
{
    (void)f, (void)pb, (void)url, (void)flags, (void)o;
    return AVERROR(EACCES);
}

void mps_media_free(MpsMedia *m)
{
    avcodec_free_context(&m->hear.c);
    swr_free(&m->hear.swr);
    av_freep(&m->hear.out);
    avcodec_free_context(&m->c);
    av_packet_free(&m->pkt);
    av_frame_free(&m->frame);
    av_frame_free(&m->kept);
    sws_free_context(&m->sws);
    avformat_close_input(&m->f);
    if (m->io)
        av_freep(&m->io->buffer);
    avio_context_free(&m->io);
    close(m->fd);
    free(m->rgba);
    free(m);
}

// takes `fd`. NULL on failure, with the reason in `why`
MpsMedia *mps_media_open(int fd, double seconds, char *why, int why_size)
{
    int r = AVERROR(ENOMEM);
    MpsMedia *m = calloc(1, sizeof *m);
    if (!m) {
        close(fd);
        goto said;
    }
    m->fd = fd;
    m->stream = -1;
    m->went = NAN;
    m->key = m->last_key = AV_NOPTS_VALUE;
    m->until = now() + seconds;
    uint8_t *buf = av_malloc(65536);
    if (!buf || !(m->io = avio_alloc_context(buf, 65536, 0, m, read_some, NULL, seek_to))) {
        av_free(buf);
        goto fail;
    }
    if (!(m->pkt = av_packet_alloc()) || !(m->frame = av_frame_alloc()) || !(m->kept = av_frame_alloc()) || !(m->f = avformat_alloc_context()))
        goto fail;
    m->f->pb = m->io;
    m->f->flags |= AVFMT_FLAG_CUSTOM_IO;
    m->f->io_open = no_other_file;
    m->f->interrupt_callback = (AVIOInterruptCB){too_long, m};
    // (what a format opens by itself gets this list, not io_open: concat's files)
    if (!(m->f->protocol_whitelist = av_strdup("none")))
        goto fail;
    if ((r = avformat_open_input(&m->f, NULL, NULL, NULL)) < 0)
        goto fail;
    // Matroska's header says all there is to know, but when it starts
    if (!strstr(m->f->iformat->name, "matroska")) {
        if ((r = avformat_find_stream_info(m->f, NULL)) < 0)
            goto fail;
        // (mpv doesn't ask when an MP4 starts: demux_lavf.c, skipinfo)
        double start = m->f->start_time == AV_NOPTS_VALUE ? 0 : m->f->start_time / (double)AV_TIME_BASE;
        *(strstr(m->f->iformat->name, "mp4") ? &m->early : &m->start) = start;
    } else if (av_read_frame(m->f, m->pkt) >= 0) {
        // (a little below 0 is sound that isn't played)
        if (m->pkt->pts != AV_NOPTS_VALUE)
            m->start = fmax(0, m->pkt->pts * av_q2d(m->f->streams[m->pkt->stream_index]->time_base));
        av_packet_unref(m->pkt);
    }
    int v = av_find_best_stream(m->f, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (v >= 0 && !(m->f->streams[v]->disposition & AV_DISPOSITION_ATTACHED_PIC))
        m->stream = v;
    return m;
fail:
    mps_media_free(m);
said:
    av_strerror(r, why, why_size);
    return NULL;
}

// ---------------------------------------------------------------- what's in it

typedef struct {
    int type;               // 0 video, 1 audio, 2 subtitles, -1 something else
    int is_default, forced, cover;
    int w, h;
    double fps;             // 0: unknown
    int channels, samplerate;
    const char *codec;
} MpsTrack;

typedef void (*MpsTagFn)(void *ctx, const char *key, const char *value);

// seconds; negative: unknown
double mps_media_duration(MpsMedia *m)
{
    return m->f->duration == AV_NOPTS_VALUE ? -1 : m->f->duration / (double)AV_TIME_BASE;
}

const char *mps_media_format(MpsMedia *m) { return m->f->iformat->name; }
int mps_media_tracks(MpsMedia *m) { return m->f->nb_streams; }
int mps_media_chapters(MpsMedia *m) { return m->f->nb_chapters; }

double mps_media_chapter(MpsMedia *m, int i)
{
    AVChapter *c = m->f->chapters[i];
    return c->start * av_q2d(c->time_base) - m->start;
}

void mps_media_track(MpsMedia *m, int i, MpsTrack *t)
{
    AVStream *s = m->f->streams[i];
    AVCodecParameters *p = s->codecpar;
    AVRational fps = s->avg_frame_rate.num ? s->avg_frame_rate : s->r_frame_rate;
    *t = (MpsTrack){
        .type = p->codec_type == AVMEDIA_TYPE_VIDEO ? 0 : p->codec_type == AVMEDIA_TYPE_AUDIO ? 1 : p->codec_type == AVMEDIA_TYPE_SUBTITLE ? 2 : -1,
        .is_default = !!(s->disposition & AV_DISPOSITION_DEFAULT),
        .forced = !!(s->disposition & AV_DISPOSITION_FORCED),
        .cover = !!(s->disposition & AV_DISPOSITION_ATTACHED_PIC),
        .w = p->width,
        .h = p->height,
        .fps = fps.num > 0 && fps.den > 0 ? av_q2d(fps) : 0,
        .channels = p->ch_layout.nb_channels,
        .samplerate = p->sample_rate,
        .codec = avcodec_get_name(p->codec_id),
    };
}

static void tags(AVDictionary *d, MpsTagFn fn, void *ctx)
{
    const AVDictionaryEntry *e = NULL;
    while ((e = av_dict_iterate(d, e)))
        fn(ctx, e->key, e->value);
}

// of the file, of track i, of chapter i
void mps_media_tags(MpsMedia *m, MpsTagFn fn, void *ctx) { tags(m->f->metadata, fn, ctx); }
void mps_media_track_tags(MpsMedia *m, int i, MpsTagFn fn, void *ctx) { tags(m->f->streams[i]->metadata, fn, ctx); }
void mps_media_chapter_tags(MpsMedia *m, int i, MpsTagFn fn, void *ctx) { tags(m->f->chapters[i]->metadata, fn, ctx); }

// the cover as it is in the file (a JPEG, a PNG); NULL: there's none
const uint8_t *mps_media_cover(MpsMedia *m, int *size)
{
    for (unsigned i = 0; i < m->f->nb_streams; i++) {
        AVStream *s = m->f->streams[i];
        if (s->disposition & AV_DISPOSITION_ATTACHED_PIC && s->attached_pic.size > 0) {
            *size = s->attached_pic.size;
            return s->attached_pic.data;
        }
    }
    return NULL;
}

// ---------------------------------------------------------------- a picture at a time

typedef struct {
    int w, h;
    int turn;               // degrees clockwise the picture is to be turned (0, 90, 180, 270)
    double time;            // the frame's own
    const uint8_t *rgba;    // rows without gaps; until the next call
} MpsFrame;

// how far on decode_to goes from the last frame rather than seeking (decoding a few seconds is
// about as quick as starting at the keyframe before)
#define GO_ON 3.0

static int open_decoder(MpsMedia *m)
{
    AVStream *s = m->f->streams[m->stream];
    const AVCodec *dec = avcodec_find_decoder(s->codecpar->codec_id);
    if (!dec)
        return AVERROR_DECODER_NOT_FOUND;
    if (!(m->c = avcodec_alloc_context3(dec)))
        return AVERROR(ENOMEM);
    int r = avcodec_parameters_to_context(m->c, s->codecpar);
    if (r < 0)
        return r;
    m->c->pkt_timebase = s->time_base;
    m->c->thread_count = 4;
    for (unsigned i = 0; i < m->f->nb_streams; i++)
        m->f->streams[i]->discard = (int)i == m->stream ? AVDISCARD_DEFAULT : AVDISCARD_ALL;
    return avcodec_open2(m->c, dec, NULL);
}

static double time_of(MpsMedia *m, int64_t ts)
{
    return ts == AV_NOPTS_VALUE ? NAN : ts * av_q2d(m->f->streams[m->stream]->time_base) - m->start;
}

static int go_to(MpsMedia *m, double t)
{
    m->went = NAN;
    AVStream *s = m->f->streams[m->stream];
    int64_t ts = llrint((t + m->start) / av_q2d(s->time_base));
    if (s->start_time != AV_NOPTS_VALUE && ts < s->start_time)
        ts = s->start_time;
    int r;
    // (MPEG streams have no index: asked for their start, they end up anywhere)
    if (m->f->iformat->flags & AVFMT_TS_DISCONT && (t <= 0 || ts == s->start_time))
        r = av_seek_frame(m->f, -1, 0, AVSEEK_FLAG_BYTE);
    else
        r = av_seek_frame(m->f, m->stream, ts, AVSEEK_FLAG_BACKWARD);
    // (before the first that can be sought)
    if (r < 0)
        r = avformat_seek_file(m->f, m->stream, INT64_MIN, ts, INT64_MAX, 0);
    if (m->c)
        avcodec_flush_buffers(m->c);
    return r;
}

// the next packet of the video; 0: got one
static int next(MpsMedia *m)
{
    int r;
    while ((r = av_read_frame(m->f, m->pkt)) >= 0 && m->pkt->stream_index != m->stream)
        av_packet_unref(m->pkt);
    return r;
}

// the first keyframe from `from` on, in `kept`, decoded by itself
static int keyframe(MpsMedia *m, double from, int max)
{
    m->key = AV_NOPTS_VALUE;
    m->again = 0;
    int r = go_to(m, from);
    if (r < 0)
        return r;
    do {
        av_packet_unref(m->pkt);
        if ((r = next(m)) < 0)
            return r;
    } while (!(m->pkt->flags & AV_PKT_FLAG_KEY));
    int64_t key = m->pkt->pts != AV_NOPTS_VALUE ? m->pkt->pts : m->pkt->dts;
    // (the one given last, at the same size: given again)
    if (key != AV_NOPTS_VALUE && key == m->last_key && max == m->last_max) {
        av_packet_unref(m->pkt);
        m->at = isnan(m->last_at) ? from : m->last_at;
        m->again = 1;
        return 0;
    }
    r = avcodec_send_packet(m->c, m->pkt);
    av_packet_unref(m->pkt);
    if (r >= 0 && (r = avcodec_send_packet(m->c, NULL)) >= 0)
        r = avcodec_receive_frame(m->c, m->kept);
    if (r >= 0) {
        double at = time_of(m, m->kept->best_effort_timestamp);
        m->at = isnan(at) ? from : at;
        m->key = key;
        m->key_at = at;
    }
    avcodec_flush_buffers(m->c);
    return r;
}

// from `from` on, the first frame that isn't before t (as mpv's exact seeks), in `kept`; past
// the end the last one
static int decode_to(MpsMedia *m, double from, double t)
{
    AVRational fps = m->f->streams[m->stream]->avg_frame_rate;
    double lasts = fps.num > 0 && fps.den > 0 ? 1 / av_q2d(fps) : 0.04;
    // a little after the last one: on from there, rather than from the keyframe again (frames that
    // are asked for together, as a strip of them, then take one pass)
    int on = !isnan(m->went) && t > m->went + 0.005 && t - m->went <= GO_ON;
    int r = on ? 0 : go_to(m, from), ended = 0, bad = 0;
    m->at = on ? m->went : from - lasts;
    m->went = NAN;
    if (r < 0)
        return r;
    while (!too_long(m)) {
        r = avcodec_receive_frame(m->c, m->frame);
        if (r >= 0) {
            av_frame_unref(m->kept);
            av_frame_move_ref(m->kept, m->frame);
            // (some have no time of their own)
            double at = time_of(m, m->kept->best_effort_timestamp);
            m->at = isnan(at) ? m->at + lasts : at;
            if (m->at >= t - 0.005)
                break;
        } else if (r == AVERROR_EOF)
            break;
        else if (ended) {
            // (damaged ones are passed over)
            if (++bad > 100)
                break;
        } else {
            ended = next(m) < 0;
            // (what nothing else needs is left out on the way there)
            if (!ended)
                m->c->skip_frame = time_of(m, m->pkt->pts) < t - 0.5 ? AVDISCARD_NONREF : AVDISCARD_DEFAULT;
            avcodec_send_packet(m->c, ended ? NULL : m->pkt);
            av_packet_unref(m->pkt);
        }
    }
    m->c->skip_frame = AVDISCARD_DEFAULT;
    int got = m->kept->buf[0] && m->at >= t - 0.005;
    // (left as it is for the next, unless it's done or was cut short)
    if (got && !ended && !too_long(m))
        m->went = m->at;
    else
        avcodec_flush_buffers(m->c);
    return m->kept->buf[0] ? 0 : too_long(m) ? AVERROR_EXIT : AVERROR_INVALIDDATA;
}

// the picture at t, in `kept`
static int find(MpsMedia *m, double t, int exact, int max)
{
    // formats without an index (MPEG-TS) can end up after the keyframe that's needed, and a time
    // near the end at nothing: then from earlier
    static const double back[] = {0, 1, 4, 12, 40};
    double length = mps_media_duration(m);
    if (length > 0 && t > m->early + length)
        t = m->early + length;
    int r = -1;
    for (unsigned i = 0; i < sizeof back / sizeof *back && !too_long(m); i++) {
        double from = fmax(0, t - back[i]);
        av_frame_unref(m->kept);
        m->key = AV_NOPTS_VALUE;
        m->again = 0;
        r = exact ? decode_to(m, from, t) : keyframe(m, from, max);
        // (some files' keyframes need what follows them)
        if (r < 0 && !exact) {
            m->key = AV_NOPTS_VALUE;
            r = decode_to(m, from, from);
        }
        // (a frame lasts: 0.1 s)
        if (r >= 0 && m->at <= t + 0.1)
            return 0;
        if (from <= 0)
            break;
    }
    return m->kept->buf[0] ? 0 : r;
}

static int is_hdr(int trc)
{
    return trc == AVCOL_TRC_SMPTE2084 || trc == AVCOL_TRC_ARIB_STD_B67;
}

#define OUTSIDE FFERRTAG('C', 'R', 'O', 'P')

// `kept` as RGB, as m->view says, at most `max` wide and high (0: as it is)
static int convert(MpsMedia *m, int max, MpsFrame *out)
{
    AVFrame *s = m->kept;
    AVStream *st = m->f->streams[m->stream];
    AVRational sar = av_guess_sample_aspect_ratio(m->f, st, s);
    // what the file doesn't say is guessed as mpv does (csputils.c), from the whole picture
    int hd = s->width >= 1280 || s->height > 576;
    const MpsView *v = &m->view;
    if (v->w > 0) {
        // (what of it is in the picture)
        int64_t x0 = FFMAX(v->x, 0), y0 = FFMAX(v->y, 0);
        int64_t x1 = FFMIN((int64_t)v->x + v->w, s->width), y1 = FFMIN((int64_t)v->y + v->h, s->height);
        if (x1 <= x0 || y1 <= y0)
            return OUTSIDE;
        s->crop_left = x0;
        s->crop_top = y0;
        s->crop_right = s->width - x1;
        s->crop_bottom = s->height - y1;
        int r = av_frame_apply_cropping(s, AV_FRAME_CROP_UNALIGNED);
        if (r < 0)
            return r;
    }
    double w = s->width, h = s->height;
    double par = v->aspect > 0 ? v->aspect * h / w : sar.num > 0 && sar.den > 0 ? av_q2d(sar) : 1;
    // (as mpv: the narrower side grows)
    if (par > 1)
        w *= par;
    else
        h /= par;
    double most = max > 0 ? max : 8192, k = fmin(1, most / fmax(w, h));
    int dw = fmax(1, round(w * k)), dh = fmax(1, round(h * k));

    const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(s->format);
    if (!d)
        return AVERROR_INVALIDDATA;
    if (!(d->flags & AV_PIX_FMT_FLAG_RGB) && s->colorspace == AVCOL_SPC_UNSPECIFIED)
        s->colorspace = hd ? AVCOL_SPC_BT709 : AVCOL_SPC_SMPTE170M;
    int hdr = is_hdr(s->color_trc);
    if (!hdr) {
        // ordinary video is shown as it is, like mpv does
        s->color_trc = AVCOL_TRC_BT709;
        s->color_primaries = AVCOL_PRI_BT709;
    }

    size_t need = (size_t)dw * dh * 4;
    if (need > m->room) {
        uint8_t *more = realloc(m->rgba, need);
        if (!more)
            return AVERROR(ENOMEM);
        m->rgba = more;
        m->room = need;
    }
    if (!m->sws && !(m->sws = sws_alloc_context()))
        return AVERROR(ENOMEM);
    // area averaging is made for large shrinks: 0.14 ms against 0.90 ms (bicubic) for a 1440x1080
    // 10-bit frame to 200x150, with no visible difference at preview sizes (the user's call, Dec 18, 2026)
    m->sws->flags = SWS_AREA;
    AVFrame *o = m->frame;
    av_frame_unref(o);
    o->width = dw;
    o->height = dh;
    o->format = AV_PIX_FMT_RGBA;
    o->color_range = AVCOL_RANGE_JPEG;
    o->colorspace = AVCOL_SPC_RGB;
    o->color_primaries = AVCOL_PRI_BT709;
    o->color_trc = AVCOL_TRC_BT709;
    int r = av_frame_get_buffer(o, 0);
    if (r >= 0)
        r = sws_scale_frame(m->sws, o, s);
    if (r >= 0)
        for (int y = 0; y < dh; y++)
            memcpy(m->rgba + (size_t)y * dw * 4, o->data[0] + (ptrdiff_t)y * o->linesize[0], (size_t)dw * 4);
    av_frame_unref(o);
    if (r < 0)
        return r;

    const AVPacketSideData *sd = av_packet_side_data_get(st->codecpar->coded_side_data, st->codecpar->nb_coded_side_data, AV_PKT_DATA_DISPLAYMATRIX);
    double turn = sd && sd->size >= 36 ? -av_display_rotation_get((const int32_t *)sd->data) : 0;
    *out = (MpsFrame){
        .w = dw,
        .h = dh,
        .turn = v->turn >= 0 ? v->turn : isnan(turn) ? 0 : ((int)lrint(turn / 90) % 4 + 4) % 4 * 90,
        .time = m->at,
        .rgba = m->rgba,
    };
    return 0;
}

// the picture at t seconds: the keyframe before it, or (`exact`) the very one, taken as `view` says.
// 0, or the reason in `why`
int mps_media_frame(MpsMedia *m, double t, int exact, int max, const MpsView *view, double seconds, MpsFrame *out, char *why, int why_size)
{
    m->until = now() + seconds;
    const MpsView *v = &m->view;
    if (v->x != view->x || v->y != view->y || v->w != view->w || v->h != view->h || v->aspect != view->aspect || v->turn != view->turn)
        m->last_key = AV_NOPTS_VALUE;
    m->view = *view;
    int r = AVERROR_STREAM_NOT_FOUND;
    if (m->stream >= 0 && (m->c || (r = open_decoder(m)) >= 0)) {
        if ((r = find(m, t, exact, max)) >= 0 && m->again)
            *out = (MpsFrame){ .w = m->last_w, .h = m->last_h, .turn = m->last_turn, .time = m->at, .rgba = m->rgba };
        else if (r >= 0) {
            // (`rgba` is written over: what was in it is no longer known)
            m->last_key = AV_NOPTS_VALUE;
            if ((r = convert(m, max, out)) >= 0 && !exact && m->key != AV_NOPTS_VALUE) {
                m->last_key = m->key;
                m->last_max = max;
                m->last_w = out->w;
                m->last_h = out->h;
                m->last_turn = out->turn;
                m->last_at = m->key_at;
            }
        }
        m->again = 0;
        av_frame_unref(m->kept);
    } else if (m->stream >= 0)
        avcodec_free_context(&m->c);
    if (r == OUTSIDE)
        snprintf(why, why_size, "the crop is outside the picture");
    else if (r < 0)
        av_strerror(r, why, why_size);
    return r < 0 ? -1 : 0;
}

int mps_media_has_video(MpsMedia *m) { return m->stream >= 0; }

// ---------------------------------------------------------------- when its frames are shown

typedef void (*MpsTimeFn)(void *ctx, double t);

// the video's frames from `from` to `to` (seconds, as mpv counts), or only its keyframes, each to `fn` in order of
// reading. From the packets, without decoding them: an index needn't list every keyframe, and gives
// the time of decoding, not of showing (MP4 with B-frames). 0, or the reason in `why`
int mps_media_times(MpsMedia *m, double from, double to, int keyframes, double seconds, MpsTimeFn fn, void *ctx, char *why, int why_size)
{
    m->until = now() + seconds;
    int r = AVERROR_STREAM_NOT_FOUND;
    if (m->stream >= 0) {
        for (unsigned i = 0; i < m->f->nb_streams; i++)
            m->f->streams[i]->discard = (int)i == m->stream ? AVDISCARD_DEFAULT : AVDISCARD_ALL;
        // formats without an index (MPEG-TS) can end up after `from`: then from earlier
        static const double back[] = {0, 1, 4, 12, 40};
        for (unsigned i = 0; i < sizeof back / sizeof *back; i++) {
            double start = fmax(0, from - back[i]);
            if ((r = go_to(m, start)) < 0 || (r = next(m)) < 0)
                break;
            double first = time_of(m, m->pkt->dts != AV_NOPTS_VALUE ? m->pkt->dts : m->pkt->pts);
            if (first > from + 0.001 && start > 0 && i + 1 < sizeof back / sizeof *back) {
                av_packet_unref(m->pkt);
                continue;
            }
            do {
                double shown = time_of(m, m->pkt->pts), read = time_of(m, m->pkt->dts);
                // (some are only there to decode others by, and never shown)
                if ((keyframes ? m->pkt->flags & AV_PKT_FLAG_KEY : !(m->pkt->flags & AV_PKT_FLAG_DISCARD)) && !isnan(shown) && shown >= from - 0.0005 && shown <= to + 0.0005)
                    fn(ctx, shown);
                av_packet_unref(m->pkt);
                // (one is shown a few frames after it's read, at most)
                if ((isnan(read) ? shown : read) > to + 1)
                    break;
            } while (!too_long(m) && (r = next(m)) >= 0);
            r = too_long(m) ? AVERROR_EXIT : r == AVERROR_EOF ? 0 : r;
            break;
        }
        if (r == AVERROR_EOF)
            r = 0;
    }
    if (r < 0)
        av_strerror(r, why, why_size);
    return r < 0 ? -1 : 0;
}

// ---------------------------------------------------------------- its sound

#define TOO_LONG (-1)       // (no FFmpeg error: those are far below)

// decodes what's in `frame` (NULL: what the converter still holds) onto the end of `*out`
static int pour(SwrContext *swr, const AVFrame *f, int channels, int64_t most, float **out, int64_t *n, int64_t *room)
{
    int64_t more = swr_get_out_samples(swr, f ? f->nb_samples : 0);
    if (more <= 0)
        return (int)more;
    if (*n + more > *room) {
        int64_t want = FFMAX(*n + more, *room * 2);
        float *p = av_realloc_array(*out, want, channels * sizeof(float));
        if (!p)
            return AVERROR(ENOMEM);
        *out = p;
        *room = want;
    }
    uint8_t *to = (uint8_t *)(*out + *n * channels);
    int r = swr_convert(swr, &to, more, f ? (const uint8_t **)f->extended_data : NULL, f ? f->nb_samples : 0);
    if (r > 0)
        *n += r;
    return r < 0 ? r : *n > most ? TOO_LONG : r;
}

// what's needed to hear it, once: which track, and its decoder. One or two channels come out, by turns, `rate` samples a second
static int hear(MpsMedia *m, int rate)
{
    MpsHear *h = &m->hear;
    const AVCodec *dec = NULL;
    int r = h->stream = av_find_best_stream(m->f, AVMEDIA_TYPE_AUDIO, -1, -1, &dec, 0);
    if (r < 0)
        return r;
    h->rate = rate;
    h->from = NAN;
    for (unsigned i = 0; i < m->f->nb_streams; i++)
        m->f->streams[i]->discard = (int)i == h->stream ? AVDISCARD_DEFAULT : AVDISCARD_ALL;
    AVStream *s = m->f->streams[h->stream];
    if (!(h->c = avcodec_alloc_context3(dec)))
        return AVERROR(ENOMEM);
    if ((r = avcodec_parameters_to_context(h->c, s->codecpar)) < 0)
        return r;
    h->c->pkt_timebase = s->time_base;
    if ((r = avcodec_open2(h->c, dec, NULL)) < 0)
        return r;
    // (opening a Matroska file read its first packet)
    if (strstr(m->f->iformat->name, "matroska"))
        av_seek_frame(m->f, -1, 0, AVSEEK_FLAG_BACKWARD);
    return 0;
}

static double starts(MpsMedia *m)
{
    return m->f->start_time == AV_NOPTS_VALUE ? 0 : m->f->start_time / (double)AV_TIME_BASE;
}

static void leave_out(MpsHear *h)
{
    int64_t k = FFMIN(h->skip, h->n);
    if (k <= 0)
        return;
    memmove(h->out, h->out + k * h->channels, (h->n - k) * h->channels * sizeof(float));
    h->n -= k;
    h->skip -= k;
}

// goes on at `t` seconds, to the sample where the file has times for them
static int hear_from(MpsMedia *m, double t)
{
    MpsHear *h = &m->hear;
    int r = av_seek_frame(m->f, -1, (int64_t)((starts(m) + FFMAX(0, t - 0.1)) * AV_TIME_BASE), AVSEEK_FLAG_BACKWARD);
    if (r < 0)
        return r;
    avcodec_flush_buffers(h->c);
    if (h->swr && (r = swr_init(h->swr)) < 0)
        return r;
    h->from = t;
    h->n = h->skip = h->over = 0;
    return 0;
}

// decodes the next of its packets onto the end of `hear.out`, and the last that's held back once there are none: 1, or 0
// when that was all; below 0: it failed
static int hear_more(MpsMedia *m, int64_t most)
{
    MpsHear *h = &m->hear;
    int r;
    do {
        if (too_long(m))
            return AVERROR_EXIT;
        r = av_read_frame(m->f, m->pkt);
        if (r < 0 && r != AVERROR_EOF)
            return r;
        if (r >= 0 && m->pkt->stream_index == h->stream)
            break;
        av_packet_unref(m->pkt);
    } while (r >= 0);
    int more = r >= 0;
    // (a broken packet is left out, as mpv does)
    avcodec_send_packet(h->c, more ? m->pkt : NULL);
    av_packet_unref(m->pkt);
    while (avcodec_receive_frame(h->c, m->frame) >= 0) {
        if (!h->swr) {
            h->channels = m->frame->ch_layout.nb_channels == 1 ? 1 : 2;
            AVChannelLayout to;
            av_channel_layout_default(&to, h->channels);
            r = swr_alloc_set_opts2(&h->swr, &to, AV_SAMPLE_FMT_FLT, h->rate, h->channels == 1 ? &to : &m->frame->ch_layout, m->frame->format, m->frame->sample_rate, 0, NULL);
            if (r < 0 || (r = swr_init(h->swr)) < 0)
                return r;
        }
        if (!isnan(h->from)) {
            // (jumps land on a packet before it)
            int64_t ts = m->frame->best_effort_timestamp;
            double early = ts == AV_NOPTS_VALUE ? 0 : h->from - (ts * av_q2d(m->f->streams[h->stream]->time_base) - starts(m));
            h->skip = early > 0 ? llrint(early * h->rate) : 0;
            h->from = NAN;
        }
        r = pour(h->swr, m->frame, h->channels, most, &h->out, &h->n, &h->room);
        av_frame_unref(m->frame);
        if (r < 0)
            return r;
        leave_out(h);
    }
    if (more)
        return 1;
    if (!h->swr)
        return AVERROR_INVALIDDATA;
    r = pour(h->swr, NULL, h->channels, most, &h->out, &h->n, &h->room);
    leave_out(h);
    return r < 0 ? r : 0;
}

static int unheard(int r, double most, char *why, int why_size)
{
    if (r == TOO_LONG)
        snprintf(why, why_size, "it's longer than %g seconds", most);
    else if (r == AVERROR_STREAM_NOT_FOUND)
        snprintf(why, why_size, "there's no sound in it");
    else
        av_strerror(r, why, why_size);
    return -1;
}

// all of the file's sound at once, at `rate`: one or two channels (`channels`), by turns. How many samples each has, with
// them in *out (they last as long as the file); below 0: it failed, with the reason in `why`
int mps_media_sound(MpsMedia *m, int rate, double most, double seconds, const float **out, int *channels, char *why, int why_size)
{
    m->until = now() + seconds;
    int r = hear(m, rate);
    if (r >= 0)
        do
            r = hear_more(m, (int64_t)(most * rate));
        while (r > 0);
    if (r < 0)
        return unheard(r, most, why, why_size);
    *out = m->hear.out;
    *channels = m->hear.channels;
    return (int)m->hear.n;
}

// the same, a piece at a time: gets ready, to start at `from` seconds
int mps_media_hear(MpsMedia *m, int rate, double from, double seconds, char *why, int why_size)
{
    m->until = now() + seconds;
    int r = hear(m, rate);
    if (r >= 0 && from > 0)
        r = hear_from(m, from);
    return r < 0 ? unheard(r, 0, why, why_size) : 0;
}

// the next piece, until the one after it: how many samples each channel has (0: that was all). `again`: from the start then
int mps_media_hear_more(MpsMedia *m, double seconds, int again, const float **out, int *channels, char *why, int why_size)
{
    MpsHear *h = &m->hear;
    int r = 1, turned = 0;
    m->until = now() + seconds;
    h->n = 0;
    while (!h->n) {
        if (h->over) {
            if (!again || turned++)
                return 0;
            if ((r = hear_from(m, 0)) < 0)
                return unheard(r, 0, why, why_size);
        }
        if ((r = hear_more(m, INT64_MAX)) < 0)
            return unheard(r, 0, why, why_size);
        h->over = !r;
    }
    *out = h->out;
    *channels = h->channels;
    return (int)h->n;
}

// ---------------------------------------------------------------- writing one

// a picture as a WebP, with losses: RGBA that isn't multiplied by its alpha, quality 0 to 100.
// Its size, with the bytes in *out (free them with mps_media_bytes_free); below 0: there's no encoder,
// or it failed
int mps_media_webp(const uint8_t *rgba, int w, int h, int quality, uint8_t **out)
{
    const AVCodec *codec = avcodec_find_encoder_by_name("libwebp");
    AVCodecContext *c = codec ? avcodec_alloc_context3(codec) : NULL;
    AVFrame *f = av_frame_alloc();
    AVPacket *p = av_packet_alloc();
    int r = AVERROR_ENCODER_NOT_FOUND;
    *out = NULL;
    if (!c || !f || !p)
        goto done;
    c->width = f->width = w;
    c->height = f->height = h;
    // (libwebp turns it into YUV itself)
    c->pix_fmt = f->format = AV_PIX_FMT_BGRA;
    c->time_base = (AVRational){1, 1};
    c->flags |= AV_CODEC_FLAG_QSCALE;
    c->global_quality = quality * FF_QP2LAMBDA;
    if ((r = avcodec_open2(c, codec, NULL)) < 0 || (r = av_frame_get_buffer(f, 0)) < 0)
        goto done;
    for (int y = 0; y < h; y++) {
        const uint8_t *s = rgba + (size_t)y * w * 4;
        uint8_t *d = f->data[0] + (ptrdiff_t)y * f->linesize[0];
        for (int x = 0; x < w; x++, s += 4, d += 4) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }
    f->pts = 0;
    if ((r = avcodec_send_frame(c, f)) < 0 || (r = avcodec_send_frame(c, NULL)) < 0 || (r = avcodec_receive_packet(c, p)) < 0)
        goto done;
    *out = av_memdup(p->data, p->size);
    r = *out ? p->size : AVERROR(ENOMEM);
done:
    av_packet_free(&p);
    av_frame_free(&f);
    avcodec_free_context(&c);
    return r;
}

void mps_media_bytes_free(void *p) { av_free(p); }
