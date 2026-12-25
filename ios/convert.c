// Makes what Apple's player shows out of what it doesn't: HLS in a folder, or
// an MP4. Pictures and sound it knows only get another container; the rest is
// encoded again. FFmpeg's libraries do the work; src/convert.rs calls this.

#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavfilter/avfilter.h>
#include <libavfilter/buffersink.h>
#include <libavfilter/buffersrc.h>
#include <libavformat/avformat.h>
#include <libavutil/avstring.h>
#include <libavutil/channel_layout.h>
#include <libavutil/mathematics.h>
#include <libavutil/mem.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <stdbool.h>
#include <string.h>

#ifndef ENCODER
#define ENCODER "h264_videotoolbox"
#endif

#define NEVER AV_NOPTS_VALUE
#define SECOND ((int64_t)AV_TIME_BASE)

enum how { LIVE, FILM, FILE_MP4, FILE_ANEW };

struct tv_source {
    /// A file, or only the name of what `read` gives.
    const char *name;
    void *from;
    int (*read)(void *from, uint8_t *to, int room);
    /// Null for what only goes on.
    int64_t (*seek)(void *from, int64_t to, int how);
    /// Everything ends soon once this is true.
    const _Atomic bool *stop;
};

struct tv_facts {
    double duration;
    int32_t audios;
    bool video;
    /// Is an MP4 that Apple's player takes as it is.
    bool fits;
};

struct track {
    AVStream *in, *out;
    AVCodecContext *dec, *enc;
    /// Takes the headers of streamed AAC off, for packets that are copied.
    AVBSFContext *bare;
    AVFilterGraph *graph;
    AVFilterContext *from, *to;
    /// Of the frames the filters are set up for.
    int format, width, height, rate;
    AVChannelLayout speakers;
    /// Microseconds: the last packet, and where the next should be.
    int64_t at, next;
    /// The next frame that must stand for itself, in microseconds.
    int64_t key;
    /// Time stamps written last, and helpers to make them.
    int64_t last, sent, delta, guess, told;
    /// How many are in the sound sent last.
    int samples;
    bool begun;
};

struct movie {
    struct tv_source source;
    AVFormatContext *in, *out;
    AVPacket *packet, *made;
    AVFrame *frame, *filtered;
    struct track *tracks;
    int count;
    enum how how;
    /// What counts as the beginning, and how far a jumping clock was moved.
    int64_t base, shift, latest;
    _Atomic int64_t *done;
};

static int stopped(void *of)
{
    return *((struct movie *)of)->source.stop;
}

void tv_close(struct movie *m)
{
    for (int i = 0; m->tracks && i < m->count; i++) {
        avcodec_free_context(&m->tracks[i].dec);
        avcodec_free_context(&m->tracks[i].enc);
        av_bsf_free(&m->tracks[i].bare);
        avfilter_graph_free(&m->tracks[i].graph);
        av_channel_layout_uninit(&m->tracks[i].speakers);
    }
    av_freep(&m->tracks);
    AVIOContext *own = m->source.from && m->in ? m->in->pb : NULL;
    avformat_close_input(&m->in);
    if (own) av_freep(&own->buffer);
    avio_context_free(&own);
    if (m->out && !(m->out->oformat->flags & AVFMT_NOFILE)) avio_closep(&m->out->pb);
    avformat_free_context(m->out);
    av_packet_free(&m->packet);
    av_packet_free(&m->made);
    av_frame_free(&m->frame);
    av_frame_free(&m->filtered);
    av_free(m);
}

/// Looks what a source is. Null if that can't be told.
struct movie *tv_open(const struct tv_source *source)
{
    // Its messages can have addresses in them.
    av_log_set_level(AV_LOG_QUIET);
    struct movie *m = av_mallocz(sizeof *m);
    if (!m) return NULL;
    m->source = *source;
    m->packet = av_packet_alloc();
    m->made = av_packet_alloc();
    m->frame = av_frame_alloc();
    m->filtered = av_frame_alloc();
    m->in = avformat_alloc_context();
    if (!m->packet || !m->made || !m->frame || !m->filtered || !m->in) goto failed;
    m->in->interrupt_callback = (AVIOInterruptCB){ stopped, m };
    m->in->flags |= AVFMT_FLAG_GENPTS;
    AVIOContext *own = NULL;
    if (source->from) {
        const int size = 1 << 16;
        uint8_t *buffer = av_malloc(size);
        if (!source->seek) m->in->flags |= AVFMT_FLAG_DISCARD_CORRUPT;
        own = buffer ? avio_alloc_context(buffer, size, 0, source->from, source->read, NULL, source->seek) : NULL;
        if (!own) {
            av_free(buffer);
            goto failed;
        }
        m->in->pb = own;
    }
    // When this fails, `in` is gone, but not our own reader.
    if (avformat_open_input(&m->in, source->name, NULL, NULL) < 0) {
        if (own) av_freep(&own->buffer);
        avio_context_free(&own);
        goto failed;
    }
    if (avformat_find_stream_info(m->in, NULL) < 0) goto failed;
    return m;
failed:
    tv_close(m);
    return NULL;
}

// --- What is in it, and what can stay as it is ---

static bool is(const AVStream *s, enum AVMediaType type)
{
    return s->codecpar->codec_type == type && !(s->disposition & AV_DISPOSITION_ATTACHED_PIC);
}

static AVStream *first(const struct movie *m, enum AVMediaType type)
{
    for (unsigned i = 0; i < m->in->nb_streams; i++)
        if (is(m->in->streams[i], type)) return m->in->streams[i];
    return NULL;
}

static bool video_stays(const AVStream *s, enum how how)
{
    enum AVCodecID id = s->codecpar->codec_id;
    int format = s->codecpar->format;
    if (how == LIVE) return id == AV_CODEC_ID_H264 || id == AV_CODEC_ID_HEVC;
    if (format != AV_PIX_FMT_YUV420P
        && format != (id == AV_CODEC_ID_HEVC ? AV_PIX_FMT_YUV420P10LE : AV_PIX_FMT_YUVJ420P))
        return false;
    return id == AV_CODEC_ID_H264 || id == AV_CODEC_ID_HEVC;
}

static bool audio_stays(const struct movie *m, const AVStream *s, enum how how)
{
    enum AVCodecID id = s->codecpar->codec_id;
    if (how < FILE_MP4)
        return id == AV_CODEC_ID_AAC || id == AV_CODEC_ID_AC3 || id == AV_CODEC_ID_EAC3;
    for (unsigned i = 0; i < m->in->nb_streams; i++)
        if (is(m->in->streams[i], AVMEDIA_TYPE_AUDIO)
            && m->in->streams[i]->codecpar->codec_id != AV_CODEC_ID_AAC)
            return false;
    return true;
}

/// Subtitles that are text and no pictures.
static bool is_text(const AVStream *s)
{
    switch (s->codecpar->codec_id) {
    case AV_CODEC_ID_SUBRIP:
    case AV_CODEC_ID_ASS:
    case AV_CODEC_ID_SSA:
    case AV_CODEC_ID_WEBVTT:
    case AV_CODEC_ID_MOV_TEXT:
        return is(s, AVMEDIA_TYPE_SUBTITLE);
    default:
        return false;
    }
}

static const char *language(const AVStream *s)
{
    const AVDictionaryEntry *e = av_dict_get(s->metadata, "language", NULL, 0);
    return e ? e->value : "";
}

/// The first text, or the first in English.
static AVStream *subtitle(const struct movie *m)
{
    AVStream *found = NULL;
    for (unsigned i = 0; i < m->in->nb_streams; i++) {
        AVStream *s = m->in->streams[i];
        if (is_text(s) && !strcmp(language(s), "eng")) return s;
        if (is_text(s) && !found) found = s;
    }
    return found;
}

struct tv_facts tv_look(const struct movie *m)
{
    struct tv_facts facts = { 0 };
    const AVStream *video = first(m, AVMEDIA_TYPE_VIDEO), *audio = first(m, AVMEDIA_TYPE_AUDIO);
    for (unsigned i = 0; i < m->in->nb_streams; i++)
        facts.audios += is(m->in->streams[i], AVMEDIA_TYPE_AUDIO);
    facts.video = video != NULL;
    if (m->in->duration > 0)
        facts.duration = (double)m->in->duration / SECOND;
    else if (video && video->duration > 0)
        facts.duration = video->duration * av_q2d(video->time_base);
    facts.fits = video && av_match_name("mp4", m->in->iformat->name) && video_stays(video, FILE_MP4)
        && (!audio || audio_stays(m, audio, FILE_MP4))
        && (video->codecpar->codec_id != AV_CODEC_ID_HEVC
            || video->codecpar->codec_tag == MKTAG('h', 'v', 'c', '1'));
    return facts;
}

// --- What goes out ---

static int put(struct movie *m, struct track *t, AVPacket *p)
{
    p->stream_index = t->out->index;
    p->pos = -1;
    if (p->dts == NEVER) p->dts = p->pts;
    if (p->pts == NEVER) p->pts = p->dts;
    if (p->dts == NEVER) return 0;
    if (p->dts > p->pts) p->dts = p->pts;
    // The time of one stream only goes forward.
    if (t->last != NEVER && p->dts <= t->last) {
        p->dts = t->last + 1;
        p->pts = FFMAX(p->pts, p->dts);
    }
    t->last = p->dts;
    int64_t done = av_rescale_q(p->pts, t->out->time_base, AV_TIME_BASE_Q);
    if (done > *m->done) *m->done = done;
    return av_interleaved_write_frame(m->out, p);
}

static int encode(struct movie *m, struct track *t, AVFrame *f)
{
    if (f) {
        f->pts = av_rescale_q(f->pts, av_buffersink_get_time_base(t->to), t->enc->time_base);
        // Sound follows on sound, though its container may only count
        // milliseconds.
        int64_t next = t->sent + t->samples;
        if (t->samples && FFABS(f->pts - next) < f->sample_rate / 50) f->pts = next;
        if (t->sent != NEVER && f->pts <= t->sent) return 0;
        t->sent = f->pts;
        t->samples = f->nb_samples;
        f->pict_type = AV_PICTURE_TYPE_NONE;
        int64_t at = av_rescale_q(f->pts, t->enc->time_base, AV_TIME_BASE_Q);
        int64_t every = (m->how == LIVE ? 2 : 6) * SECOND;
        if (m->how < FILE_MP4 && t->enc->codec_type == AVMEDIA_TYPE_VIDEO && at >= t->key) {
            f->pict_type = AV_PICTURE_TYPE_I;
            // A little early, for times that were rounded.
            t->key = (t->key == NEVER ? at - SECOND / 1000 : t->key) + every;
            if (t->key <= at) t->key = at + every;
        }
    }
    int e = avcodec_send_frame(t->enc, f);
    while (e >= 0 && (e = avcodec_receive_packet(t->enc, m->made)) >= 0) {
        av_packet_rescale_ts(m->made, t->enc->time_base, t->out->time_base);
        e = put(m, t, m->made);
    }
    return e == AVERROR(EAGAIN) || e == AVERROR_EOF ? 0 : e;
}

/// Sets up what turns frames like `f` into those the encoder takes.
static int set_filters(struct movie *m, struct track *t, const AVFrame *f)
{
    char text[128];
    bool video = t->enc->codec_type == AVMEDIA_TYPE_VIDEO;
    avfilter_graph_free(&t->graph);
    t->graph = avfilter_graph_alloc();
    AVBufferSrcParameters *like = av_buffersrc_parameters_alloc();
    AVFilterInOut *begin = avfilter_inout_alloc(), *end = avfilter_inout_alloc();
    int e = AVERROR(ENOMEM);
    if (!t->graph || !like || !begin || !end) goto over;
    t->from = avfilter_graph_alloc_filter(t->graph, avfilter_get_by_name(video ? "buffer" : "abuffer"), "in");
    if (!t->from) goto over;
    like->format = f->format;
    like->time_base = t->in->time_base;
    if (video) {
        like->width = f->width;
        like->height = f->height;
        like->sample_aspect_ratio = f->sample_aspect_ratio;
        like->color_space = f->colorspace;
        like->color_range = f->color_range;
        snprintf(text, sizeof text, "%sscale=%d:%d:out_range=limited,format=yuv420p",
                 m->how == LIVE ? "yadif=0:-1:1," : "", t->enc->width, t->enc->height);
    } else {
        like->sample_rate = f->sample_rate;
        if ((e = av_channel_layout_copy(&like->ch_layout, &f->ch_layout)) < 0) goto over;
        snprintf(text, sizeof text, "aresample=%d,aformat=sample_fmts=fltp:channel_layouts=stereo",
                 t->enc->sample_rate);
    }
    if ((e = av_buffersrc_parameters_set(t->from, like)) < 0) goto over;
    if ((e = avfilter_init_str(t->from, NULL)) < 0) goto over;
    e = avfilter_graph_create_filter(&t->to, avfilter_get_by_name(video ? "buffersink" : "abuffersink"),
                                     "out", NULL, NULL, t->graph);
    if (e < 0) goto over;
    begin->name = av_strdup("in");
    begin->filter_ctx = t->from;
    end->name = av_strdup("out");
    end->filter_ctx = t->to;
    if ((e = avfilter_graph_parse_ptr(t->graph, text, &end, &begin, NULL)) < 0) goto over;
    if ((e = avfilter_graph_config(t->graph, NULL)) < 0) goto over;
    if (!video && t->enc->frame_size) av_buffersink_set_frame_size(t->to, t->enc->frame_size);
    t->format = f->format;
    t->width = f->width;
    t->height = f->height;
    t->rate = f->sample_rate;
    e = av_channel_layout_copy(&t->speakers, &f->ch_layout);
over:
    if (like) av_channel_layout_uninit(&like->ch_layout);
    av_free(like);
    avfilter_inout_free(&begin);
    avfilter_inout_free(&end);
    return e;
}

static int filter(struct movie *m, struct track *t, AVFrame *f)
{
    int e = 0;
    if (f) {
        bool same = t->graph && t->format == f->format && t->width == f->width && t->height == f->height
            && t->rate == f->sample_rate && !av_channel_layout_compare(&t->speakers, &f->ch_layout);
        if (!same) {
            // What is left of the sound is less than a frame: sent alone, the
            // encoder would take nothing more after it.
            bool video = t->enc->codec_type == AVMEDIA_TYPE_VIDEO;
            if (video && t->graph && (e = filter(m, t, NULL)) < 0) return e;
            if ((e = set_filters(m, t, f)) < 0) return e;
        }
    } else if (!t->graph) {
        return 0;
    }
    e = av_buffersrc_add_frame(t->from, f);
    while (e >= 0 && (e = av_buffersink_get_frame(t->to, m->filtered)) >= 0) {
        e = encode(m, t, m->filtered);
        av_frame_unref(m->filtered);
    }
    return e == AVERROR(EAGAIN) || e == AVERROR_EOF ? 0 : e;
}

static int text(struct movie *m, struct track *t, AVPacket *p)
{
    enum { ROOM = 1 << 20 };
    AVSubtitle sub = { 0 };
    int got = 0, e = 0;
    if (avcodec_decode_subtitle2(t->dec, &sub, &got, p) < 0 || !got) return 0;
    if (sub.num_rects && p->pts != NEVER && (e = av_new_packet(m->made, ROOM)) >= 0) {
        int64_t begin = av_rescale_q(p->pts, t->in->time_base, AV_TIME_BASE_Q);
        begin += sub.start_display_time * (int64_t)1000;
        int64_t shown = (sub.end_display_time - (int64_t)sub.start_display_time) * 1000;
        if (sub.end_display_time == UINT32_MAX) shown = 5 * SECOND;
        if (shown <= 0) shown = av_rescale_q(p->duration, t->in->time_base, AV_TIME_BASE_Q);
        sub.pts = begin;
        sub.end_display_time = shown / 1000;
        sub.start_display_time = 0;
        int size = avcodec_encode_subtitle(t->enc, m->made->data, ROOM, &sub);
        if (size > 0) {
            av_shrink_packet(m->made, size);
            m->made->pts = m->made->dts = begin;
            m->made->duration = shown;
            av_packet_rescale_ts(m->made, AV_TIME_BASE_Q, t->out->time_base);
            e = put(m, t, m->made);
        }
        av_packet_unref(m->made);
    }
    avsubtitle_free(&sub);
    return e;
}

/// Null at the end.
static int decode(struct movie *m, struct track *t, AVPacket *p)
{
    int e = avcodec_send_packet(t->dec, p);
    // A damaged piece: the next may be whole.
    if (e < 0 && p) return e == AVERROR(ENOMEM) ? e : 0;
    while ((e = avcodec_receive_frame(t->dec, m->frame)) >= 0) {
        AVFrame *f = m->frame;
        int64_t told = f->best_effort_timestamp;
        // Some tell the same time for many pieces of sound.
        bool again = f->sample_rate && told == t->told && t->guess != NEVER;
        f->pts = told == NEVER || again ? t->guess : told;
        if (f->pts == NEVER) f->pts = 0;
        t->told = told;
        int64_t length = f->duration;
        if (f->sample_rate) length = av_rescale_q(f->nb_samples, (AVRational){ 1, f->sample_rate }, t->in->time_base);
        t->guess = f->pts + length;
        e = filter(m, t, f);
        av_frame_unref(f);
        if (e < 0) return e;
    }
    if (p) return 0;
    if ((e = filter(m, t, NULL)) < 0) return e;
    return encode(m, t, NULL);
}

static int copy(struct movie *m, struct track *t, AVPacket *p)
{
    const AVCodecParameters *par = t->in->codecpar;
    int samples = 0;
    if (par->codec_type == AVMEDIA_TYPE_AUDIO && par->sample_rate > 0 && p->dts != NEVER) {
        samples = av_get_audio_frame_duration2(t->in->codecpar, p->size);
        if (!samples) samples = par->frame_size;
    }
    if (samples) {
        // Some containers only count milliseconds, which would let the sound
        // stumble.
        AVRational tick = { 1, par->sample_rate };
        p->dts = av_rescale_delta(t->in->time_base, p->dts, tick, samples, &t->delta, t->out->time_base);
        p->pts = p->dts;
        p->duration = av_rescale_q(samples, tick, t->out->time_base);
    } else {
        av_packet_rescale_ts(p, t->in->time_base, t->out->time_base);
    }
    if (t->bare) {
        int e = av_bsf_send_packet(t->bare, p);
        if (e >= 0) e = av_bsf_receive_packet(t->bare, p);
        // A damaged one is left out.
        if (e < 0) return e == AVERROR(ENOMEM) ? e : 0;
    }
    return put(m, t, p);
}

// --- What comes in ---

/// Puts a packet's time in order. Live streams and discs jump about, when the
/// next programme or a break begins.
static void straighten(struct movie *m, struct track *t, AVPacket *p)
{
    AVRational tick = t->in->time_base;
    int64_t at = p->dts != NEVER ? p->dts : p->pts;
    if (at == NEVER) {
        if (t->next == NEVER) return;
        p->dts = av_rescale_q(t->next - m->shift, AV_TIME_BASE_Q, tick);
        at = p->dts;
    } else if (p->dts == NEVER && t->in->codecpar->video_delay > 0) {
        // Matroska doesn't tell when to begin with pictures that are shown
        // later.
        AVRational each = av_inv_q(av_guess_frame_rate(m->in, t->in, NULL));
        int64_t early = each.den > 0 ? av_rescale_q(t->in->codecpar->video_delay, each, tick) : 0;
        int64_t next = t->next != NEVER ? av_rescale_q(t->next - m->shift, AV_TIME_BASE_Q, tick) : at - early;
        at = p->dts = FFMIN(at, next);
    }
    int64_t now = av_rescale_q(at, tick, AV_TIME_BASE_Q) + m->shift;
    if ((m->in->iformat->flags & AVFMT_TS_DISCONT) && t->in->codecpar->codec_type != AVMEDIA_TYPE_SUBTITLE) {
        int64_t expected = t->next != NEVER ? t->next : m->latest;
        int64_t off = expected == NEVER ? 0 : now - expected;
        if (FFABS(off) > 10 * SECOND || (t->at != NEVER && now + SECOND / 10 < t->at)) {
            m->shift -= off;
            now -= off;
        }
        m->latest = now;
    }
    t->at = now;
    t->next = now + av_rescale_q(p->duration, tick, AV_TIME_BASE_Q);
    int64_t shift = av_rescale_q(m->shift, AV_TIME_BASE_Q, tick);
    if (p->dts != NEVER) p->dts += shift;
    if (p->pts != NEVER) p->pts += shift;
}

static int take(struct movie *m, AVPacket *p)
{
    struct track *t = NULL;
    for (int i = 0; i < m->count; i++)
        if (m->tracks[i].in->index == p->stream_index) t = &m->tracks[i];
    if (!t) return 0;
    straighten(m, t, p);
    bool video = t->in->codecpar->codec_type == AVMEDIA_TYPE_VIDEO, key = p->flags & AV_PKT_FLAG_KEY;
    AVRational tick = t->in->time_base;
    int64_t at = p->dts != NEVER ? p->dts : p->pts;
    if (at == NEVER) return 0;
    // HLS begins with a whole picture.
    if (m->base == NEVER) {
        if (!video || !key) return 0;
        m->base = av_rescale_q(at, tick, AV_TIME_BASE_Q);
    }
    if (video && !key && !t->begun && !t->dec) return 0;
    int64_t base = av_rescale_q(m->base, AV_TIME_BASE_Q, tick);
    if (m->how < FILE_MP4 && !video && at < base) return 0;
    t->begun = true;
    if (p->dts != NEVER) p->dts -= base;
    if (p->pts != NEVER) p->pts -= base;
    if (!t->dec) return copy(m, t, p);
    return t->in->codecpar->codec_type == AVMEDIA_TYPE_SUBTITLE ? text(m, t, p) : decode(m, t, p);
}

// --- Setting it up ---

static int open_coders(struct movie *m, struct track *t)
{
    const AVCodecParameters *par = t->in->codecpar;
    const AVCodec *decoder = avcodec_find_decoder(par->codec_id), *encoder = NULL;
    bool live = m->how == LIVE;
    AVDictionary *more = NULL;
    int e;
    switch (par->codec_type) {
    case AVMEDIA_TYPE_VIDEO: encoder = avcodec_find_encoder_by_name(ENCODER); break;
    case AVMEDIA_TYPE_AUDIO: encoder = avcodec_find_encoder(AV_CODEC_ID_AAC); break;
    default: encoder = avcodec_find_encoder(m->how == FILM ? AV_CODEC_ID_WEBVTT : AV_CODEC_ID_MOV_TEXT);
    }
    if (!decoder || !encoder) return AVERROR_DECODER_NOT_FOUND;
    AVCodecContext *dec = t->dec = avcodec_alloc_context3(decoder);
    AVCodecContext *enc = t->enc = avcodec_alloc_context3(encoder);
    if (!dec || !enc) return AVERROR(ENOMEM);
    if ((e = avcodec_parameters_to_context(dec, par)) < 0) return e;
    dec->pkt_timebase = t->in->time_base;
    dec->thread_count = 0;
    if ((e = avcodec_open2(dec, decoder, NULL)) < 0) return e;
    if (m->out->oformat->flags & AVFMT_GLOBALHEADER) enc->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    if (par->codec_type == AVMEDIA_TYPE_VIDEO) {
        enc->width = par->width & ~1;
        enc->height = par->height & ~1;
        if (!enc->width || !enc->height) return AVERROR_INVALIDDATA;
        enc->pix_fmt = AV_PIX_FMT_YUV420P;
        enc->time_base = (AVRational){ 1, 90000 };
        enc->framerate = av_guess_frame_rate(m->in, t->in, NULL);
        enc->sample_aspect_ratio = av_guess_sample_aspect_ratio(m->in, t->in, NULL);
        enc->color_range = AVCOL_RANGE_MPEG;
        enc->color_primaries = par->color_primaries;
        enc->color_trc = par->color_trc;
        enc->colorspace = par->color_space;
        enc->bit_rate = live ? 5000000 : 8000000;
        av_dict_set(&more, "allow_sw", "1", 0);
        if (live) av_dict_set(&more, "realtime", "1", 0);
    } else if (par->codec_type == AVMEDIA_TYPE_AUDIO) {
        enc->sample_fmt = AV_SAMPLE_FMT_FLTP;
        enc->sample_rate = 48000;
        const int *rates = NULL;
        avcodec_get_supported_config(enc, encoder, AV_CODEC_CONFIG_SAMPLE_RATE, 0, (const void **)&rates, NULL);
        for (; rates && *rates; rates++)
            if (*rates == par->sample_rate) enc->sample_rate = par->sample_rate;
        enc->ch_layout = (AVChannelLayout)AV_CHANNEL_LAYOUT_STEREO;
        enc->time_base = (AVRational){ 1, enc->sample_rate };
        enc->bit_rate = live ? 160000 : 192000;
    } else {
        enc->time_base = AV_TIME_BASE_Q;
        if (dec->subtitle_header) {
            enc->subtitle_header = av_mallocz(dec->subtitle_header_size + 1);
            if (!enc->subtitle_header) return AVERROR(ENOMEM);
            memcpy(enc->subtitle_header, dec->subtitle_header, dec->subtitle_header_size);
            enc->subtitle_header_size = dec->subtitle_header_size;
        }
    }
    e = avcodec_open2(enc, encoder, &more);
    av_dict_free(&more);
    if (e < 0) return e;
    t->out->time_base = enc->time_base;
    AVCodecParameters *to = t->out->codecpar;
    if ((e = avcodec_parameters_from_context(to, enc)) < 0) return e;
    // Which way is up.
    const enum AVPacketSideDataType matrix = AV_PKT_DATA_DISPLAYMATRIX;
    const AVPacketSideData *turn = av_packet_side_data_get(par->coded_side_data, par->nb_coded_side_data, matrix);
    if (!turn) return 0;
    AVPacketSideData *made = av_packet_side_data_new(&to->coded_side_data, &to->nb_coded_side_data, matrix, turn->size, 0);
    if (!made) return AVERROR(ENOMEM);
    memcpy(made->data, turn->data, turn->size);
    return 0;
}

static int add(struct movie *m, AVStream *in, bool stays)
{
    struct track *t = &m->tracks[m->count];
    t->at = t->next = t->last = t->sent = t->delta = t->guess = t->told = t->key = NEVER;
    t->in = in;
    in->discard = AVDISCARD_DEFAULT;
    m->count++;
    t->out = avformat_new_stream(m->out, NULL);
    if (!t->out) return AVERROR(ENOMEM);
    av_dict_copy(&t->out->metadata, in->metadata, 0);
    t->out->disposition = in->disposition;
    t->out->sample_aspect_ratio = in->sample_aspect_ratio;
    t->out->avg_frame_rate = in->avg_frame_rate;
    if (!stays) return open_coders(m, t);
    t->out->time_base = in->time_base;
    int e = avcodec_parameters_copy(t->out->codecpar, in->codecpar);
    t->out->codecpar->codec_tag =
        in->codecpar->codec_id == AV_CODEC_ID_HEVC ? MKTAG('h', 'v', 'c', '1') : 0;
    if (e < 0 || in->codecpar->codec_id != AV_CODEC_ID_AAC) return e;
    if ((e = av_bsf_alloc(av_bsf_get_by_name("aac_adtstoasc"), &t->bare)) < 0) return e;
    if ((e = avcodec_parameters_copy(t->bare->par_in, in->codecpar)) < 0) return e;
    return av_bsf_init(t->bare);
}

static int copy_chapters(struct movie *m)
{
    m->out->chapters = av_calloc(m->in->nb_chapters, sizeof *m->out->chapters);
    if (!m->out->chapters) return AVERROR(ENOMEM);
    for (unsigned i = 0; i < m->in->nb_chapters; i++) {
        const AVChapter *from = m->in->chapters[i];
        AVChapter *to = av_mallocz(sizeof *to);
        if (!to) return AVERROR(ENOMEM);
        int64_t base = av_rescale_q(m->base, AV_TIME_BASE_Q, from->time_base);
        to->id = from->id;
        to->time_base = from->time_base;
        to->start = FFMAX(from->start - base, 0);
        to->end = FFMAX(from->end - base, to->start);
        av_dict_copy(&to->metadata, from->metadata, 0);
        m->out->chapters[m->out->nb_chapters++] = to;
    }
    return 0;
}

static int set_up(struct movie *m, const char *to)
{
    char path[1024], map[64];
    AVDictionary *options = NULL;
    bool hls = m->how < FILE_MP4;
    AVStream *video = first(m, AVMEDIA_TYPE_VIDEO), *audio = first(m, AVMEDIA_TYPE_AUDIO);
    AVStream *words = m->how == FILM ? subtitle(m) : NULL;
    if (!video) return AVERROR_STREAM_NOT_FOUND;
    snprintf(path, sizeof path, hls ? "%s/live.m3u8" : "%s", to);
    int e = avformat_alloc_output_context2(&m->out, NULL, hls ? "hls" : "mp4", path);
    if (e < 0) return e;
    m->tracks = av_calloc(m->in->nb_streams, sizeof *m->tracks);
    if (!m->tracks) return AVERROR(ENOMEM);
    for (unsigned i = 0; i < m->in->nb_streams; i++) m->in->streams[i]->discard = AVDISCARD_ALL;
    if ((e = add(m, video, m->how != FILE_ANEW && video_stays(video, m->how))) < 0) return e;
    for (unsigned i = 0; i < m->in->nb_streams; i++) {
        AVStream *s = m->in->streams[i];
        if (is(s, AVMEDIA_TYPE_AUDIO) && (!hls || s == audio)) {
            if ((e = add(m, s, m->how != FILE_ANEW && audio_stays(m, s, m->how))) < 0) return e;
        } else if (hls ? s == words : is_text(s)) {
            if ((e = add(m, s, false)) < 0) return e;
        }
    }
    if (hls) {
        av_dict_set(&options, "hls_segment_type", "fmp4", 0);
        av_dict_set(&options, "hls_fmp4_init_filename", "init.mp4", 0);
        snprintf(path, sizeof path, "%s/seg%%05d.m4s", to);
        av_dict_set(&options, "hls_segment_filename", path, 0);
    } else {
        av_dict_copy(&m->out->metadata, m->in->metadata, 0);
        if ((e = copy_chapters(m)) < 0) return e;
        av_dict_set(&options, "movflags", "+faststart", 0);
        if ((e = avio_open(&m->out->pb, to, AVIO_FLAG_WRITE)) < 0) return e;
    }
    if (m->how == LIVE) {
        av_dict_set(&options, "hls_time", "2", 0);
        av_dict_set(&options, "hls_list_size", "20", 0);
        av_dict_set(&options, "hls_delete_threshold", "10", 0);
        av_dict_set(&options, "hls_flags", "delete_segments+independent_segments+temp_file", 0);
    } else if (m->how == FILM) {
        av_dict_set(&options, "hls_time", "6", 0);
        // Everything stays listed, so one can go back to the beginning.
        av_dict_set(&options, "hls_playlist_type", "event", 0);
        av_dict_set(&options, "hls_flags", "independent_segments+temp_file", 0);
        if (words) {
            const char *in = language(words);
            snprintf(map, sizeof map, "v:0,%ss:0,sgroup:subs", audio ? "a:0," : "");
            if (strlen(in) == 3 && strspn(in, "abcdefghijklmnopqrstuvwxyz") == 3)
                av_strlcatf(map, sizeof map, ",language:%s", in);
            av_dict_set(&options, "master_pl_name", "master.m3u8", 0);
            av_dict_set(&options, "var_stream_map", map, 0);
        }
    }
    e = avformat_write_header(m->out, &options);
    av_dict_free(&options);
    return e;
}

/// Converts all of it, or until it is stopped, from near `start` seconds on.
/// That place is told in `begun` as soon as something is written, and in
/// `done` how far it is, both in microseconds.
bool tv_convert(struct movie *m, enum how how, const char *to, double start, int64_t most,
                _Atomic int64_t *begun, _Atomic int64_t *done)
{
    int64_t first = m->in->start_time != NEVER ? m->in->start_time : 0;
    m->how = how;
    m->done = done;
    m->latest = NEVER;
    m->base = how < FILE_MP4 ? NEVER : first;
    int e = set_up(m, to);
    if (e < 0) return false;
    if (start > 0) {
        int64_t at = first + (int64_t)(start * SECOND);
        avformat_seek_file(m->in, -1, INT64_MIN, at, at, 0);
    }
    bool full = false, known = false;
    while (e >= 0 && !full && !*m->source.stop) {
        int got = av_read_frame(m->in, m->packet);
        if (got == AVERROR(EAGAIN)) continue;
        if (got < 0) break;
        e = take(m, m->packet);
        av_packet_unref(m->packet);
        if (!known && m->base != NEVER) {
            *begun = FFMAX(m->base - first, 0);
            known = true;
        }
        full = most > 0 && avio_tell(m->out->pb) >= most;
    }
    bool stop = *m->source.stop;
    for (int i = 0; !stop && e >= 0 && i < m->count; i++)
        if (m->tracks[i].dec && m->tracks[i].enc->codec_type != AVMEDIA_TYPE_SUBTITLE)
            e = decode(m, &m->tracks[i], NULL);
    bool good = !stop && !full && e >= 0;
    // Only this has the HLS part close what it still writes.
    if (good || how < FILE_MP4) good = av_write_trailer(m->out) >= 0 && good;
    return good;
}
