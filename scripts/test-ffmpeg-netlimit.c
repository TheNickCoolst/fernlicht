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

int main(void)
{
    check_quality(6);
    check_quality(7);
    check_refresh(0);
    check_refresh(1);
    return 0;
}
