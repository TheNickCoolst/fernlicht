/*
 * Exercise the patched FFmpeg controller without a GPU. After building FFmpeg,
 * run from the project root:
 * cc -I target/ffmpeg/source -I target/ffmpeg/build scripts/test-ffmpeg-netlimit.c \
 *    -lm -o target/test-netlimit && target/test-netlimit
 */
#include <assert.h>
#include <string.h>

#include "libavcodec/netlimit.h"

static AVDictionaryEntry limit = { "limit", "1000" };
static int64_t now;

AVDictionaryEntry *av_dict_get(const AVDictionary *dict, const char *key,
                               const AVDictionaryEntry *prev, int flags)
{
    assert(!dict && !prev && !flags && !strcmp(key, "limit"));
    return &limit;
}

int64_t av_gettime_relative(void)
{
    return now;
}

static void check_quality(int half)
{
    NetLimit l = { .half = half, .rate = 1000000, .interval = 0.01 };
    // At 100 frames/s a 20 kbit frame needs to halve in size.
    net_limit_encoded(&l, NET_LIMIT_COMMON, 31, 20000);
    assert(l.waiting == 20000);
    l.waiting = 0;
    assert(fabs(net_limit_quality(&l, NET_LIMIT_COMMON, 1, 31, 51) - (31 + half)) < 0.001);
    assert(net_limit_quality(&l, NET_LIMIT_COMMON, 1, 31, 32) == 32);
    l.interval = 0;
    assert(net_limit_quality(&l, NET_LIMIT_COMMON, 1, 31, 51) == 31);
}

static void check_refresh(int remove_limit)
{
    NetLimit l = { .half = 7, .waiting = 200000 };
    AVFrame frame = { .pict_type = AV_PICTURE_TYPE_I };
    limit.value = "1000";
    now = 100;
    assert(!net_limit_admit(&l, &frame));
    frame.pict_type = AV_PICTURE_TYPE_P;
    now += 16000;
    assert(!net_limit_admit(&l, &frame));
    // The pending keyframe survives both a drained queue and a lifted cap.
    if (remove_limit)
        limit.value = "0";
    now += remove_limit ? 16000 : 200000;
    assert(net_limit_admit(&l, &frame));
    assert(frame.pict_type == AV_PICTURE_TYPE_I && !l.waiting);
    frame.pict_type = AV_PICTURE_TYPE_P;
    now += 16000;
    assert(net_limit_admit(&l, &frame));
    assert(frame.pict_type == AV_PICTURE_TYPE_P);
}

/** The level comes with the limit, and only a complete one counts. */
static void check_level(void)
{
    NetLimit l = { .half = 7, .pace = 50 };
    AVFrame frame = { .pict_type = AV_PICTURE_TYPE_P };
    now = 1000000;
    limit.value = "2500";
    assert(net_limit_admit(&l, &frame));
    assert(l.rate == 2500000 && l.pace == 50 && !l.level.move_period);
    now += 100000;
    limit.value = "0/42/32/5/43/15/13.5/30";
    assert(net_limit_admit(&l, &frame));
    assert(!l.rate && l.pace == 30);
    assert(l.level.cq == 42 && l.level.still_cq == 32 && l.level.still_step == 5);
    assert(l.level.move_cq == 43 && l.level.move_period == 15 && l.level.move_weak == 13.5);
    now += 100000;
    limit.value = "700/48/36/6/50/0/12/20";
    assert(net_limit_admit(&l, &frame));
    assert(l.rate == 700000 && l.level.cq == 42 && l.pace == 30);
    now += 100000;
    limit.value = "700/48/36/6/50/20/12/0";
    assert(net_limit_admit(&l, &frame));
    assert(l.level.cq == 48 && !l.pace);
}

/**
 * So many of the pictures that come `hz` times a second for ten seconds, each up
 * to `jitter` microseconds late, and how far the last hundred are apart.
 */
static int paced(int pace, double hz, int jitter, int64_t *least, int64_t *most)
{
    NetLimit l = { .half = 7, .pace = pace };
    AVFrame frame = { .pict_type = AV_PICTURE_TYPE_P };
    int64_t last = 0;
    int taken = 0;
    limit.value = "0";
    *least = INT64_MAX;
    *most  = 0;
    for (int i = 0; i < 10 * hz; i++) {
        now = 1000000 + i * 1e6 / hz + (jitter ? i * 7919 % jitter : 0);
        if (!net_limit_admit(&l, &frame))
            continue;
        if (i > 5 * hz) {
            *least = FFMIN(*least, now - last);
            *most  = FFMAX(*most, now - last);
        }
        last = now;
        taken++;
    }
    return taken;
}

static void check_pace(void)
{
    int64_t least, most;
    // All of them without a pace, or if there are fewer anyway.
    assert(paced(0, 144, 0, &least, &most) == 1440);
    assert(paced(30, 24, 3000, &least, &most) == 240);
    // Evenly every second or third one, and a few more at the start.
    for (int jitter = 0; jitter <= 3000; jitter += 1000) {
        assert(abs(paced(30, 60.2, jitter, &least, &most) - 303) <= 3);
        assert(least >= 33000 - jitter && most <= 34000 + jitter);
        assert(abs(paced(20, 60.2, jitter, &least, &most) - 203) <= 3);
        assert(least >= 49000 - jitter && most <= 51000 + jitter);
    }
    // Where it does not fit evenly the number is right.
    assert(abs(paced(30, 50, 1000, &least, &most) - 302) <= 3);
    assert(abs(paced(30, 144, 1000, &least, &most) - 302) <= 10);
}

static void check_first_change(void)
{
    NetLimit l = { .half = 7, .pace = 20, .interval = 0.016 };
    AVFrame frame = { .pict_type = AV_PICTURE_TYPE_P };
    limit.value = "0";
    now = 5000000;
    // What happens after a pause shows at once, even in two parts.
    assert(net_limit_admit(&l, &frame));
    assert(l.interval >= 0.045);
    now += 10000;
    assert(net_limit_admit(&l, &frame));
    for (int i = 0; i < 100; i++) {
        now += 10000;
        net_limit_admit(&l, &frame);
    }
    while (net_limit_admit(&l, &frame))
        now += 10000;
    // Nobody has to wait for a keyframe, and it does not stay one.
    frame.pict_type = AV_PICTURE_TYPE_I;
    assert(net_limit_admit(&l, &frame));
    frame.pict_type = AV_PICTURE_TYPE_P;
    now += 5000;
    assert(!net_limit_admit(&l, &frame) && frame.pict_type == AV_PICTURE_TYPE_P);
}

static void check_roi_and_ltr(void)
{
    NetLimit l = { 0 };
    int8_t map[10 * 10];

    // Default center falls back to (0.50, 0.55) when invalid metadata arrives.
    net_limit_set_roi(&l, NULL);
    assert(fabsf(l.roi_x - 0.50f) < 0.001f && fabsf(l.roi_y - 0.55f) < 0.001f);
    net_limit_set_roi(&l, "bad");
    assert(!l.roi_set && fabsf(l.roi_x - 0.50f) < 0.001f);

    // Clamps out-of-range coordinates into [0, 1].
    net_limit_set_roi(&l, "1.5/-0.2");
    assert(l.roi_set && l.roi_x == 1.0f && l.roi_y == 0.0f);

    // Center block gets delta QP 0; far corner rises monotonically to move_edge.
    net_limit_fill_qp_map(map, 10, 10, 0.05f, 0.05f, 6);
    assert(map[0] == 0);
    assert(map[99] == 6);
    assert(map[55] >= map[0] && map[99] >= map[55]);

    // LTR cadence helper.
    assert(!net_limit_should_mark_ltr(0, 0));
    assert(net_limit_should_mark_ltr(0, 30));
    assert(!net_limit_should_mark_ltr(1, 30));
    assert(net_limit_should_mark_ltr(60, 30));
}

int main(void)
{
    check_quality(6);
    check_quality(7);
    check_refresh(0);
    check_refresh(1);
    check_level();
    check_pace();
    check_first_change();
    check_roi_and_ltr();
    return 0;
}
