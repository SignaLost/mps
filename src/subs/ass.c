// The parts of the subtitles layer that touch libass's and FFmpeg's structures, compiled
// against the installed headers so their layouts are always right. mod.rs drives it.
//
// Styling follows mpv's own (sub/sd_ass.c, sub/ass_mp.c, mpv 0.42), so subtitles look the
// same as when mpv draws them.

#include <ass/ass.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <limits.h>
#include <math.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

typedef struct {
    ASS_Library *lib;
    ASS_Renderer *renderer;
    ASS_Track *track;
    // how libass maps the script to the window (for mps_sub_events)
    struct {
        double top, left, height, width;      // the video
        double fit_top, fit_left, fit_height, fit_width;   // with use_margins
        double line_position, scale;
        bool use_margins;
    } map;
} MpsSub;

// mpv's --sub-* style options (colours as libass has them: RRGGBBAA, AA 0 is opaque)
typedef struct {
    const char *font;
    double font_size, outline_size, shadow_offset, spacing, blur;
    uint32_t color, outline_color, back_color;
    int border_style, margin_x, margin_y, align_x, align_y, justify, bold, italic;
} MpsStyle;

enum { OVERRIDE_NO, OVERRIDE_YES, OVERRIDE_SCALE, OVERRIDE_FORCE };

typedef struct {
    int w, h, left, right, top, bottom;   // the window, and the space around the video
    int video_w, video_h;
    double video_par, aspect_override;
    double pos, scale, line_spacing;
    int converted;                        // not ASS itself (SRT, ...)
    int style_override;
    int scale_with_window, ass_scale_with_window, use_margins, ass_use_margins;
    int scale_by_window, scale_signs, ass_justify, bidi_compat;
    int use_video_data;                   // 0 none, 1 aspect-ratio, 2 all
    int hinting, shaper;
    int own_playres;                      // the user's style overrides set PlayResX
    MpsStyle style;
} MpsConf;

typedef struct {
    long long start, duration;            // ms
    int layer, margin_l, margin_r, margin_v;
    const char *style, *name, *effect, *text;
} MpsEvent;

static void message(int level, const char *fmt, va_list va, void *ctx)
{
    (void)ctx;
    if (level > 1)                        // (2 and up: information)
        return;
    char line[512];
    vsnprintf(line, sizeof line, fmt, va);
    fprintf(stderr, "[mps] subtitles: %s\n", line);
}

MpsSub *mps_sub_new(const char *fonts_dir, int embedded_fonts)
{
    MpsSub *s = calloc(1, sizeof *s);
    if (!s)
        return NULL;
    s->lib = ass_library_init();
    if (!s->lib) {
        free(s);
        return NULL;
    }
    ass_set_message_cb(s->lib, message, NULL);
    if (fonts_dir)
        ass_set_fonts_dir(s->lib, fonts_dir);
    ass_set_extract_fonts(s->lib, embedded_fonts);
    return s;
}

void mps_sub_free(MpsSub *s)
{
    if (s->track)
        ass_free_track(s->track);
    if (s->renderer)
        ass_renderer_done(s->renderer);
    ass_library_done(s->lib);
    free(s);
}

static bool is_font(const char *name, const char *mime)
{
    static const char *const mimes[] = {
        "application/x-truetype-font", "application/vnd.ms-opentype", "application/x-font-otf",
        "application/x-font-ttf", "application/x-font", "application/font-sfnt",
        "font/collection", "font/otf", "font/sfnt", "font/ttf", NULL};
    static const char *const exts[] = {".ttf", ".ttc", ".otf", ".otc", NULL};
    for (int i = 0; mime && mimes[i]; i++)
        if (!strcmp(mime, mimes[i]))
            return true;
    size_t n = strlen(name);
    for (int i = 0; n > 4 && exts[i]; i++)
        if (!strcasecmp(name + n - 4, exts[i]))
            return true;
    return false;
}

// adds the fonts attached to a local file; how many, or a negative FFmpeg error
int mps_sub_add_fonts(MpsSub *s, const char *path)
{
    size_t n = strlen(path) + 6;
    char *url = malloc(n);
    if (!url)
        return AVERROR(ENOMEM);
    // (as a plain file, whatever its name looks like)
    snprintf(url, n, "file:%s", path);
    AVFormatContext *f = NULL;
    int r = avformat_open_input(&f, url, NULL, NULL);
    free(url);
    if (r < 0)
        return r;
    int fonts = 0;
    for (unsigned i = 0; i < f->nb_streams; i++) {
        AVStream *st = f->streams[i];
        if (st->codecpar->codec_type != AVMEDIA_TYPE_ATTACHMENT || st->codecpar->extradata_size <= 0)
            continue;
        AVDictionaryEntry *name = av_dict_get(st->metadata, "filename", NULL, 0);
        AVDictionaryEntry *mime = av_dict_get(st->metadata, "mimetype", NULL, 0);
        if (!name || !is_font(name->value, mime ? mime->value : NULL))
            continue;
        ass_add_font(s->lib, name->value, (const char *)st->codecpar->extradata, st->codecpar->extradata_size);
        fonts++;
    }
    avformat_close_input(&f);
    return fonts;
}

// the script header of a local file's stream, as the file has it; 0 or a negative FFmpeg error
int mps_sub_header(const char *path, int index, void (*got)(void *ctx, const unsigned char *data, int len), void *ctx)
{
    size_t n = strlen(path) + 6;
    char *url = malloc(n);
    if (!url)
        return AVERROR(ENOMEM);
    snprintf(url, n, "file:%s", path);
    AVFormatContext *f = NULL;
    int r = avformat_open_input(&f, url, NULL, NULL);
    free(url);
    if (r < 0)
        return r;
    AVCodecParameters *c = index >= 0 && index < (int)f->nb_streams ? f->streams[index]->codecpar : NULL;
    if (c && c->codec_id == AV_CODEC_ID_ASS && c->extradata_size > 0)
        got(ctx, c->extradata, c->extradata_size);
    avformat_close_input(&f);
    return 0;
}

static void set_style(ASS_Style *st, double res_y, const MpsStyle *o)
{
    if (!st->FontName || strcmp(st->FontName, o->font)) {
        free(st->FontName);
        st->FontName = strdup(o->font);
    }
    // (mpv's sizes are for a 720 high script)
    double k = res_y / 720.0;
    st->FontSize = o->font_size * k;
    st->PrimaryColour = o->color;
    st->SecondaryColour = o->color;
    st->OutlineColour = o->outline_color;
    st->BackColour = o->back_color;
    st->BorderStyle = o->border_style;
    st->Outline = o->outline_size * k;
    st->Shadow = o->shadow_offset * k;
    st->Spacing = o->spacing * k;
    st->MarginL = st->MarginR = o->margin_x * k;
    st->MarginV = o->margin_y * k;
    st->ScaleX = st->ScaleY = 1;
    st->Alignment = 1 + (o->align_x + 1) + (o->align_y + 2) % 3 * 4;
    st->Justify = o->justify;
    st->Blur = o->blur;
    st->Bold = o->bold;
    st->Italic = o->italic;
}

// after the fonts: reads the script's header (none: for plain text) and sets up drawing. `overrides`: "Style.Field=value"
// strings, ended by NULL; `provider`: 0 auto, 1 none, 2 fontconfig
int mps_sub_open(MpsSub *s, const char *header, int header_len, char **overrides, const char *styles_file,
                 const MpsStyle *style, int style_override, int provider, int glyph_limit, int bitmap_max)
{
    if (style_override)
        ass_set_style_overrides(s->lib, overrides);
    ASS_Track *t = s->track = ass_new_track(s->lib);
    s->renderer = ass_renderer_init(s->lib);
    if (!t || !s->renderer)
        return 0;
    t->track_type = TRACK_TYPE_ASS;
    if (header_len) {
        ass_process_codec_private(t, header, header_len);
    } else {
        t->PlayResX = 384;
        t->PlayResY = 288;
    }
    if (styles_file && style_override)
        ass_read_styles(t, styles_file, NULL);
    if (t->n_styles == 0) {
        if (!t->PlayResY) {
            t->PlayResX = 384;
            t->PlayResY = 288;
        }
        t->Kerning = 1;
        int i = ass_alloc_style(t);
        t->default_style = i;
        t->styles[i].Name = strdup("Default");
        set_style(&t->styles[i], t->PlayResY, style);
    }
    if (style_override)
        ass_process_force_style(t);
    ass_set_fonts(s->renderer, NULL, style->font,
                  provider == 1 ? ASS_FONTPROVIDER_NONE : provider == 2 ? ASS_FONTPROVIDER_FONTCONFIG : ASS_FONTPROVIDER_AUTODETECT,
                  NULL, 1);
    ass_set_cache_limits(s->renderer, glyph_limit, bitmap_max);
    return 1;
}

void mps_sub_configure(MpsSub *s, const MpsConf *c)
{
    ASS_Renderer *r = s->renderer;
    ASS_Track *t = s->track;
    int vid_w = c->w - c->left - c->right, vid_h = c->h - c->top - c->bottom;
    ass_set_frame_size(r, c->w, c->h);
    ass_set_margins(r, c->top, c->bottom, c->left, c->right);

    // the user's own style options apply to converted text, and to ASS when forced
    bool total = c->converted || c->style_override == OVERRIDE_FORCE;
    bool any = c->converted || c->style_override;
    bool with_window = total ? c->scale_with_window : c->ass_scale_with_window;
    bool margins = total ? c->use_margins : c->ass_use_margins;
    double scale = total || c->style_override == OVERRIDE_SCALE ? c->scale : 1;
    if (with_window) {
        // (libass scales with the video's height; this makes it the window's)
        float base = !margins || vid_w < 1 ? vid_h : fminf(c->h, (float)c->w / vid_w * vid_h);
        scale *= c->h / fmaxf(base, 1);
    }
    if (total && !c->scale_by_window && c->h > 0)
        scale /= c->h / 720.0;
    ass_set_use_margins(r, margins);
    s->map.top = c->top;
    s->map.left = c->left;
    s->map.height = vid_h;
    s->map.width = vid_w;
    // (ass_render_api.c, ass_reconfigure)
    bool wide = (long long)vid_w * c->h >= (long long)vid_h * c->w;
    s->map.fit_width = wide || vid_h < 1 ? c->w : (double)vid_w * c->h / vid_h;
    s->map.fit_height = !wide || vid_w < 1 ? c->h : (double)vid_h * c->w / vid_w;
    s->map.fit_top = c->h - s->map.fit_height;
    s->map.fit_left = c->w - s->map.fit_width;
    s->map.use_margins = margins;
    s->map.scale = scale;
    s->map.line_position = any ? (100 - c->pos) / 100 : 0;
    ass_set_line_position(r, any ? 100 - c->pos : 0);
    ass_set_shaper(r, c->shaper);
    ass_set_font_scale(r, scale);
    ass_set_hinting(r, any ? c->hinting : 0);
    ass_set_line_spacing(r, any ? c->line_spacing : 0);

    int force = 0;
    if (total)
        force |= ASS_OVERRIDE_BIT_FONT_NAME | ASS_OVERRIDE_BIT_FONT_SIZE_FIELDS | ASS_OVERRIDE_BIT_COLORS |
                 ASS_OVERRIDE_BIT_BORDER | ASS_OVERRIDE_BIT_BLUR;
    if ((total || c->style_override == OVERRIDE_SCALE) && !c->scale_signs)
        force |= ASS_OVERRIDE_BIT_SELECTIVE_FONT_SCALE;
    if (c->converted)
        force |= ASS_OVERRIDE_BIT_ALIGNMENT;
    if (any && c->ass_justify)
        force |= ASS_OVERRIDE_BIT_JUSTIFY;
    ass_set_selective_style_override_enabled(r, force);
    ASS_Style style = {0};
    set_style(&style, 288, &c->style);
    ass_set_selective_style_override(r, &style);
    free(style.FontName);

    if (c->converted) {
        if (t->default_style < t->n_styles)
            set_style(&t->styles[t->default_style], t->PlayResY, &c->style);
        ass_track_set_feature(t, ASS_FEATURE_WRAP_UNICODE, 1);
        if (!c->bidi_compat) {
            for (int i = 0; i < t->n_styles; i++)
                t->styles[i].Encoding = -1;
            ass_track_set_feature(t, ASS_FEATURE_BIDI_BRACKETS, 1);
            ass_track_set_feature(t, ASS_FEATURE_WHOLE_TEXT_LAYOUT, 1);
        }
        if (!c->own_playres) {
            // FFmpeg's converted scripts are 384x288 whatever the video's shape is, which
            // would stretch borders and shadows; the margins follow
            t->PlayResX = t->PlayResY * (double)vid_w / (vid_h > 1 ? vid_h : 1);
            double fix = t->PlayResX / 384.0;
            for (int i = 0; i < t->n_styles; i++) {
                t->styles[i].MarginL = lrint(t->styles[i].MarginL * fix);
                t->styles[i].MarginR = lrint(t->styles[i].MarginR * fix);
                t->styles[i].MarginV = lrint(t->styles[i].MarginV * (float)scale);
            }
        }
    }

    double aspect = 1;
    if (!c->converted && (!c->style_override || c->use_video_data >= 1)) {
        double par = c->aspect_override > 0 ? c->aspect_override : c->video_par;
        if (isnormal(par))
            aspect = par;
    }
    ass_set_pixel_aspect(r, aspect);
    if (!c->converted && (!c->style_override || c->use_video_data >= 2))
        ass_set_storage_size(r, c->video_w, c->video_h);
    else
        ass_set_storage_size(r, 0, 0);
}

static int find_style(const ASS_Track *t, const char *name)
{
    for (int i = t->n_styles - 1; i >= 0; i--)
        if (t->styles[i].Name && !strcmp(t->styles[i].Name, name))
            return i;
    return t->default_style;
}

static bool same(const ASS_Event *a, int style, const MpsEvent *b)
{
    return a->Start == b->start && a->Duration == b->duration && a->Layer == b->layer && a->Style == style &&
           a->MarginL == b->margin_l && a->MarginR == b->margin_r && a->MarginV == b->margin_v &&
           !strcmp(a->Text, b->text) && !strcmp(a->Effect, b->effect) && !strcmp(a->Name, b->name);
}

// a tag in an override block; returns what follows it
static const char *tag(const char *text, const char *name)
{
    size_t n = strlen(name);
    bool in = false;
    for (; *text; text++) {
        if (*text == '{')
            in = true;
        else if (*text == '}')
            in = false;
        else if (in && *text == '\\' && !strncmp(text + 1, name, n))
            return text + 1 + n;
    }
    return NULL;
}

// lines placed by their author stay where they are (what libass takes for typesetting)
static bool pinned(const MpsEvent *e)
{
    static const char *const tags[] = {"pos(", "move(", "clip(", "iclip(", "org(", "pbo", "p1", "p2", "p3", "p4", NULL};
    for (int i = 0; tags[i]; i++)
        if (tag(e->text, tags[i]))
            return true;
    return !strncmp(e->effect, "Banner;", 7) || !strncmp(e->effect, "Scroll ", 7);
}

// the margins that keep a line out of what it has to avoid: `clear` is left, top, right and
// bottom of the part of the window it may be in. Where libass puts a line from its margins:
// ass_render.c, y2scr_sub and the code around it. Returns the line's new text if that had to
// change (to be freed).
static char *make_room(const MpsSub *s, const ASS_Style *st, const double *clear, MpsEvent *e)
{
    const ASS_Track *t = s->track;
    if (pinned(e) || s->map.height < 1 || s->map.width < 1 || t->PlayResX < 1 || t->PlayResY < 1)
        return NULL;
    bool fit = s->map.use_margins && !*e->effect;
    double top = fit ? 0 : s->map.top, height = fit ? s->map.fit_height : s->map.height;
    double bottom0 = fit ? s->map.fit_top : s->map.top;
    double left = fit ? 0 : s->map.left, width = fit ? s->map.fit_width : s->map.width;
    double right0 = fit ? s->map.fit_left : s->map.left;

    int valign = st->Alignment & 12;          // 0 bottom, 4 top, 8 middle
    int halign = st->Alignment & 3;           // 1 left, 2 center, 3 right
    const char *a = tag(e->text, "an");
    if (a && *a >= '1' && *a <= '9') {
        valign = *a <= '3' ? 0 : *a <= '6' ? 8 : 4;
        halign = (*a - '1') % 3 + 1;
    } else if ((a = tag(e->text, "a")) && *a >= '1' && *a <= '9') {
        int v = atoi(a);
        valign = v & 4 ? 4 : v & 8 ? 8 : 0;
        halign = v & 3 ? v & 3 : halign;
    }
    double now = e->margin_v ? e->margin_v : st->MarginV, m = 0;
    double lp = *e->effect ? 0 : s->map.line_position;
    char *text = NULL;
    if (valign == 0 && lp > 0 && clear[1] > top) {
        // a bottom line that sub-pos has put at the top, where its margin does nothing (as
        // the second track's are): from here on a top line
        double k = height / t->PlayResY, low = bottom0 + height - now * k;
        double tall = 3 * st->FontSize * k * s->map.scale;
        size_t size = strlen(e->text) + 8;
        if (low + (top - low) * lp - tall < clear[1] && (text = malloc(size))) {
            snprintf(text, size, "{\\an%d}%s", 6 + halign, e->text);
            e->text = text;
            valign = 4;
            now = 0;
        }
    }
    if (valign == 0 && lp < 1)
        m = t->PlayResY - ((clear[3] - top * lp) / (1 - lp) - bottom0) * t->PlayResY / height;
    else if (valign == 4)
        m = (clear[1] - top) * t->PlayResY / height;
    if (m > now)
        e->margin_v = ceil(m);
    m = (clear[0] - left) * t->PlayResX / width;
    if (m > (e->margin_l ? e->margin_l : st->MarginL))
        e->margin_l = ceil(m);
    m = t->PlayResX - (clear[2] - right0) * t->PlayResX / width;
    if (m > (e->margin_r ? e->margin_r : st->MarginR))
        e->margin_r = ceil(m);
    return text;
}

// makes the track hold exactly these events, in this order. Ones it already has stay:
// libass remembers where it placed them, so a line doesn't jump when another joins it.
// `clear`: see make_room (NULL: nothing to avoid)
void mps_sub_events(MpsSub *s, MpsEvent *ev, int n, const double *clear)
{
    ASS_Track *t = s->track;
    bool *found = calloc(n + 1, sizeof *found);
    char **moved = calloc(n + 1, sizeof *moved);
    if (!found || !moved) {
        free(found);
        free(moved);
        return;
    }
    for (int i = 0; clear && i < n && t->n_styles; i++)
        moved[i] = make_room(s, &t->styles[find_style(t, ev[i].style)], clear, &ev[i]);
    int keep = 0;
    for (int i = 0; i < t->n_events; i++) {
        int j = 0;
        while (j < n && (found[j] || !same(&t->events[i], find_style(t, ev[j].style), &ev[j])))
            j++;
        if (j < n) {
            found[j] = true;
            // (libass draws a layer's events in this order)
            t->events[i].ReadOrder = j;
            t->events[keep++] = t->events[i];
        } else {
            ass_free_event(t, i);
        }
    }
    t->n_events = keep;
    for (int j = 0; j < n; j++) {
        if (found[j])
            continue;
        int i = ass_alloc_event(t);
        if (i < 0)
            break;
        ASS_Event *e = &t->events[i];
        e->Start = ev[j].start;
        e->Duration = ev[j].duration;
        e->ReadOrder = j;
        e->Layer = ev[j].layer;
        e->Style = find_style(t, ev[j].style);
        e->MarginL = ev[j].margin_l;
        e->MarginR = ev[j].margin_r;
        e->MarginV = ev[j].margin_v;
        e->Name = strdup(ev[j].name);
        e->Effect = strdup(ev[j].effect);
        e->Text = strdup(ev[j].text);
    }
    for (int j = 0; j < n; j++)
        free(moved[j]);
    free(moved);
    free(found);
}

// the colours the script was made for (its "YCbCr Matrix"): 601, 709 or 240, times two,
// plus one for full range; -1: leave them alone
int mps_sub_matrix(const MpsSub *s)
{
    switch (s->track->YCbCrMatrix) {
    case YCBCR_DEFAULT:
    case YCBCR_BT601_TV: return 601 * 2;
    case YCBCR_BT601_PC: return 601 * 2 + 1;
    case YCBCR_BT709_TV: return 709 * 2;
    case YCBCR_BT709_PC: return 709 * 2 + 1;
    case YCBCR_SMPTE240M_TV: return 240 * 2;
    case YCBCR_SMPTE240M_PC: return 240 * 2 + 1;
    default: return -1;
    }
}

typedef void (*MpsImageFn)(void *ctx, int w, int h, int stride, const unsigned char *alpha, uint32_t color, int x, int y);

// draws the subtitles at `ms`; false if nothing changed since the last time (then `image`
// isn't called unless `always`)
int mps_sub_render(MpsSub *s, long long ms, int always, MpsImageFn image, void *ctx)
{
    int changed = 0;
    ASS_Image *img = ass_render_frame(s->renderer, s->track, ms, &changed);
    if (!changed && !always)
        return 0;
    for (; img; img = img->next)
        if (img->w > 0 && img->h > 0)
            image(ctx, img->w, img->h, img->stride, img->bitmap, img->color, img->dst_x, img->dst_y);
    return 1;
}
