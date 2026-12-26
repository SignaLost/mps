// Picture subtitles (PGS, DVD): reads one subtitle track of a local file with FFmpeg and
// decodes it. pics.rs drives it. Times and colours as in mpv's sub/sd_lavc.c (0.42).
//
// FFmpeg gets the one file, opened here, and can open no other (as in media/read.c): a file
// can name others, as playlists do.

#include <errno.h>
#include <fcntl.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <math.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

// the largest picture taken, either way (a UHD Blu-ray's are within 3840x2160, a DVD's 720x576)
#define MAX_SIDE 8192

typedef struct {
    int fd;
    int64_t pos;
    AVIOContext *io;
    AVFormatContext *f;
    AVCodecContext *c;
    AVPacket *pkt;
    int stream;
    int other;       // another stream, read for how far the file is (-1: none)
    uint8_t *rgba;
    size_t room;
} MpsPics;

static int read_some(void *ctx, uint8_t *buf, int n)
{
    MpsPics *p = ctx;
    ssize_t r;
    do
        r = pread(p->fd, buf, n, p->pos);
    while (r < 0 && errno == EINTR);
    if (r < 0)
        return AVERROR(errno);
    p->pos += r;
    return r ? (int)r : AVERROR_EOF;
}

static int64_t seek_to(void *ctx, int64_t to, int whence)
{
    MpsPics *p = ctx;
    struct stat s;
    if (whence & AVSEEK_SIZE)
        return fstat(p->fd, &s) < 0 ? AVERROR(errno) : s.st_size;
    whence &= ~AVSEEK_FORCE;
    if (whence == SEEK_CUR)
        to += p->pos;
    else if (whence == SEEK_END) {
        if (fstat(p->fd, &s) < 0)
            return AVERROR(errno);
        to += s.st_size;
    }
    return to < 0 ? AVERROR(EINVAL) : (p->pos = to);
}

static int no_other_file(AVFormatContext *f, AVIOContext **pb, const char *url, int flags, AVDictionary **o)
{
    (void)f, (void)pb, (void)url, (void)flags, (void)o;
    return AVERROR(EACCES);
}

void mps_pics_free(MpsPics *p)
{
    avcodec_free_context(&p->c);
    av_packet_free(&p->pkt);
    avformat_close_input(&p->f);
    if (p->io)
        av_freep(&p->io->buffer);
    avio_context_free(&p->io);
    if (p->fd >= 0)
        close(p->fd);
    free(p->rgba);
    free(p);
}

// `index`: the stream's number as FFmpeg counts; it has to be in the format `codec`.
// NULL on failure, with the reason in `why`
MpsPics *mps_pics_open(const char *path, int index, const char *codec, char *why, int why_size)
{
    MpsPics *p = calloc(1, sizeof *p);
    int r = AVERROR(ENOMEM);
    if (!p)
        goto fail;
    if ((p->fd = open(path, O_RDONLY | O_CLOEXEC)) < 0) {
        r = AVERROR(errno);
        goto fail;
    }
    uint8_t *buf = av_malloc(65536);
    if (!buf || !(p->io = avio_alloc_context(buf, 65536, 0, p, read_some, NULL, seek_to))) {
        av_free(buf);
        goto fail;
    }
    if (!(p->f = avformat_alloc_context()))
        goto fail;
    p->f->pb = p->io;
    p->f->flags |= AVFMT_FLAG_CUSTOM_IO;
    p->f->io_open = no_other_file;
    // (what a format opens by itself gets this list, not io_open: concat's files)
    if (!(p->f->protocol_whitelist = av_strdup("none")))
        goto fail;
    if ((r = avformat_open_input(&p->f, NULL, NULL, NULL)) < 0)
        goto fail;
    // (Matroska's header says all there is to know)
    if (!strstr(p->f->iformat->name, "matroska") && (r = avformat_find_stream_info(p->f, NULL)) < 0)
        goto fail;
    if (index < 0 || index >= (int)p->f->nb_streams || p->f->streams[index]->codecpar->codec_type != AVMEDIA_TYPE_SUBTITLE ||
        strcmp(avcodec_get_name(p->f->streams[index]->codecpar->codec_id), codec)) {
        r = AVERROR_STREAM_NOT_FOUND;
        goto fail;
    }
    p->stream = index;
    p->other = -1;
    for (int pass = 0; pass < 2 && p->other < 0; pass++)
        for (unsigned i = 0; i < p->f->nb_streams && p->other < 0; i++) {
            AVStream *st = p->f->streams[i];
            if (st->codecpar->codec_type == (pass ? AVMEDIA_TYPE_AUDIO : AVMEDIA_TYPE_VIDEO) && !(st->disposition & AV_DISPOSITION_ATTACHED_PIC))
                p->other = i;
        }
    for (unsigned i = 0; i < p->f->nb_streams; i++)
        p->f->streams[i]->discard = (int)i == p->stream ? AVDISCARD_DEFAULT : (int)i == p->other ? AVDISCARD_NONKEY : AVDISCARD_ALL;

    AVStream *st = p->f->streams[index];
    const AVCodec *dec = avcodec_find_decoder(st->codecpar->codec_id);
    r = AVERROR_DECODER_NOT_FOUND;
    if (!dec || !(p->c = avcodec_alloc_context3(dec)) || !(p->pkt = av_packet_alloc()))
        goto fail;
    if ((r = avcodec_parameters_to_context(p->c, st->codecpar)) < 0)
        goto fail;
    p->c->pkt_timebase = st->time_base;
    if ((r = avcodec_open2(p->c, dec, NULL)) < 0)
        goto fail;
    return p;
fail:
    av_strerror(r, why, why_size);
    if (p)
        mps_pics_free(p);
    return NULL;
}

// to `t` seconds or somewhat before
int mps_pics_seek(MpsPics *p, double t)
{
    int s = p->other >= 0 ? p->other : p->stream;
    AVStream *st = p->f->streams[s];
    int64_t ts = llrint(t / av_q2d(st->time_base));
    if (st->start_time != AV_NOPTS_VALUE && ts < st->start_time)
        ts = st->start_time;
    int r = av_seek_frame(p->f, s, ts, AVSEEK_FLAG_BACKWARD);
    // (before the first, or a format that can't: from the start)
    if (r < 0)
        r = av_seek_frame(p->f, -1, 0, AVSEEK_FLAG_BYTE);
    avcodec_flush_buffers(p->c);
    return r;
}

typedef struct {
    double start, end;      // seconds; end NAN: not known
    int w, h;               // the size the pictures are placed in (0: unknown)
    int pictures;           // 0: only ends the one before
} MpsPicEvent;

// a picture: premultiplied RGBA, rows without gaps
typedef void (*MpsPicFn)(void *ctx, int x, int y, int w, int h, int forced, const uint8_t *rgba);

// reads on. 1: an event (its pictures were given to `fn`); 0: something else; *at is then how
// far the file is (NAN: can't say); -1: the end of the file
int mps_pics_read(MpsPics *p, MpsPicEvent *e, double *at, MpsPicFn fn, void *ctx)
{
    *at = NAN;
    if (av_read_frame(p->f, p->pkt) < 0)
        return -1;
    AVStream *st = p->f->streams[p->pkt->stream_index];
    double pts = p->pkt->pts == AV_NOPTS_VALUE ? NAN : p->pkt->pts * av_q2d(st->time_base);
    *at = pts;
    if (p->pkt->stream_index != p->stream) {
        av_packet_unref(p->pkt);
        return 0;
    }
    AVSubtitle sub;
    int got = 0;
    int r = avcodec_decode_subtitle2(p->c, &sub, &got, p->pkt);
    av_packet_unref(p->pkt);
    if (r < 0 || !got)
        return 0;
    if (sub.pts != AV_NOPTS_VALUE)
        pts = sub.pts / (double)AV_TIME_BASE;
    e->end = sub.end_display_time > sub.start_display_time && sub.end_display_time != UINT32_MAX ? pts + sub.end_display_time / 1000.0 : NAN;
    e->start = pts + sub.start_display_time / 1000.0;
    e->w = p->c->width;
    e->h = p->c->height;
    e->pictures = 0;
    for (unsigned i = 0; i < sub.num_rects; i++) {
        AVSubtitleRect *q = sub.rects[i];
        if (q->type != SUBTITLE_BITMAP)
            continue;
        e->pictures++;
        if (q->w <= 0 || q->h <= 0 || q->w > MAX_SIDE || q->h > MAX_SIDE || q->nb_colors <= 0 || q->nb_colors > 256 ||
            !q->data[0] || !q->data[1] || q->linesize[0] < q->w)
            continue;
        size_t need = (size_t)q->w * q->h * 4;
        if (need > p->room) {
            uint8_t *more = realloc(p->rgba, need);
            if (!more)
                continue;
            p->rgba = more;
            p->room = need;
        }
        uint32_t pal[256] = {0};
        memcpy(pal, q->data[1], q->nb_colors * 4);
        uint8_t col[256][4];
        for (int k = 0; k < 256; k++) {
            uint32_t a = pal[k] >> 24;
            col[k][0] = ((pal[k] >> 16) & 255) * a / 255;
            col[k][1] = ((pal[k] >> 8) & 255) * a / 255;
            col[k][2] = (pal[k] & 255) * a / 255;
            col[k][3] = a;
        }
        uint8_t *out = p->rgba;
        for (int y = 0; y < q->h; y++) {
            const uint8_t *row = q->data[0] + (ptrdiff_t)y * q->linesize[0];
            for (int x = 0; x < q->w; x++, out += 4)
                memcpy(out, col[row[x]], 4);
        }
        fn(ctx, q->x, q->y, q->w, q->h, !!(q->flags & AV_SUBTITLE_FLAG_FORCED), p->rgba);
    }
    avsubtitle_free(&sub);
    return isnan(e->start) ? 0 : 1;
}
