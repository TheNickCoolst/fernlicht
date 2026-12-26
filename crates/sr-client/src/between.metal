// Pictures between two of the stream. For small cells of both pictures it is searched
// where they go in the other one, from a coarse picture to a fine one. Then each part of
// the new picture is taken from where it has been and where it will be. What stands still
// in front of the world, like writing, is left out of that and put on top.
//
// Ways and places are in pixels of the picture at hand. The finest one of the search is
// half as wide and high as that of the stream, or a quarter if that is a large one, and
// each further one is half of the one before.

#include <metal_stdlib>
using namespace metal;

constexpr sampler px(coord::pixel, address::clamp_to_edge, filter::linear);

// A cell is as many pixels wide and high.
#define CELL 4
// What a cell is recognised by: so many points around its middle, 1.6 pixels apart.
#define SIDE 6
#define POINTS (SIDE * SIDE)
#define SPACE 1.6f
static float2 point(int i) { return (float2(i % SIDE, i / SIDE) - 0.5f * (SIDE - 1)) * SPACE; }

// Better by less than this is no reason to take another way than the cells around...
#define TOGETHER 0.1f
#define TOGETHER_MOST 3.0f
// ...or than most of the picture, as a share of what there is to see. Without it, a
// fence goes from one slat to the next.
#define COMMON 0.03f
#define COMMON_MOST 8.0f
// But what fits so well where it was has stayed there, even if it looks the same a little
// further on. If there is so much to see.
#define STILL 0.02f
#define STILL_SEEN 0.5f
// What fits as well as this need not be searched any further.
#define GOOD 0.1f
// Ways as close to each other as this need not be tried both.
#define SAME 0.25f
#define SAME_FINE 0.1f
// What comes closer grows: how much a way changes per pixel, at most.
#define BEND_MOST 0.4f

struct Level {
    int2 grid;   // cells
    int2 above;  // cells of the coarser level
    int range;   // how many pixels around a good guess are searched
    int coarsest;
};
struct Vote { float2 way; float weight; };

// A pixel of a picture that is `times` as small: 2 or 4.
kernel void shrink(texture2d<float> from [[texture(0)]], texture2d<float, access::write> to [[texture(1)]],
                   constant int &times [[buffer(0)]], uint2 at [[thread_position_in_grid]])
{
    float2 x = (float2(at) + 0.5) * times;
    float4 one = from.sample(px, x);
    if (times > 2) {
        one = 0.25 * (from.sample(px, x + float2(-1, -1)) + from.sample(px, x + float2(1, -1)) +
                      from.sample(px, x + float2(-1, 1)) + from.sample(px, x + float2(1, 1)));
    }
    to.write(one, at);
}

// How often a pixel has been the same from one picture to the next while something went
// past right next to it, up to MOST_OFTEN. From OFTEN on it stands in front of the world.
// After LONG it may change now and then, like figures do.
#define OFTEN 10
#define LONG 20
#define MOST_OFTEN 28
#define CHANGED 8
// It is the edge of something with at least this contrast...
#define EDGE 0.06f
// ...which has stayed the same but for the noise of the video, more of it at an edge...
#define NOISE 0.01f
#define NOISE_EDGE 0.12f
// ...while at least so many of the twelve points around it have changed by more than this.
#define MOVED_POINTS 3
#define MOVED 0.02f
// `stand` does not know yet what goes where. It adds this for `prove` to have a look.
#define LOOK 64

kernel void stand(texture2d<float> was [[texture(0)]], texture2d<float> now [[texture(1)]],
                  texture2d<float, access::read> before [[texture(2)]],
                  texture2d<float, access::write> to [[texture(3)]], uint2 at [[thread_position_in_grid]])
{
    const float2 around[] = { { -1, -1 }, { 1, -1 }, { -1, 1 }, { 1, 1 }, { 4, 0 }, { -4, 0 },
                              { 0, 4 }, { 0, -4 }, { 3, 3 }, { -3, 3 }, { 3, -3 }, { -3, -3 } };
    float2 x = float2(at) + 0.5;
    float a = was.sample(px, x).r, b = now.sample(px, x).r;
    float2 low = float2(a, b), high = low;
    float brighter = 0;
    int moved = 0;
    for (int i = 0; i < 12; i++) {
        float2 one = float2(was.sample(px, x + around[i]).r, now.sample(px, x + around[i]).r);
        moved += abs(one.y - one.x) > MOVED;
        if (i >= 4) continue;
        low = min(low, one);
        high = max(high, one);
        brighter += (one.y - one.x) / 4;
    }
    float edge = min(high.x - low.x, high.y - low.y), often = before.read(at).r * 255;
    // Writing that lets the world shine through gets brighter with it.
    bool same = min(abs(b - a), abs(b - a - brighter)) < NOISE + NOISE_EDGE * edge;
    if (!same) often = often >= LONG ? often - CHANGED : 0;
    to.write((often + (same && edge >= EDGE && moved >= MOVED_POINTS ? LOOK : 0)) / 255, at);
}

// Nothing is known about the picture before.
kernel void forget(texture2d<float, access::write> to [[texture(0)]], uint2 at [[thread_position_in_grid]])
{
    to.write(0, at);
}

static bool counts(texture2d<float, access::read> often, int2 at)
{
    int2 most = int2(often.get_width(), often.get_height()) - 1;
    return int(often.read(uint2(clamp(at, int2(0), most))).r * 255 + 0.5) % LOOK >= OFTEN;
}

// Whether something stands in front here: what counts, if it is more than a pixel, and what
// is next to it.
static bool in_front(texture2d<float, access::read> often, int2 at)
{
    int count = 0;
    for (int i = 0; i < 9; i++) count += counts(often, at + int2(i % 3, i / 3) - 1);
    // A small hole belongs to what is on both sides of it: the inside of a letter has no
    // edge of its own that could stand still.
    auto within = [&](int2 by) {
        return (counts(often, at + by * 2) || counts(often, at + by * 3)) &&
               (counts(often, at - by * 2) || counts(often, at - by * 3));
    };
    return count > 1 || within(int2(1, 0)) || within(int2(0, 1));
}

// The small picture without that, for the search: there is what is around it.
kernel void clear(texture2d<float> now [[texture(0)]], texture2d<float, access::read> stands [[texture(1)]],
                  texture2d<float, access::write> to [[texture(2)]], uint2 at [[thread_position_in_grid]])
{
    float one = now.read(at).r;
    if (in_front(stands, int2(at))) {
        const float2 directions[] = { { 2, 0 }, { -2, 0 }, { 0, 2 }, { 0, -2 },
                                      { 1.4, 1.4 }, { -1.4, 1.4 }, { 1.4, -1.4 }, { -1.4, -1.4 } };
        float sum = 0, found = 0;
        for (int far = 1; far <= 4 && found < 3; far++) {
            for (float2 direction : directions) {
                int2 there = int2(at) + int2(round(direction * far));
                if (counts(stands, there) || counts(stands, there + int2(sign(direction)))) continue;
                sum += now.sample(px, float2(there) + 0.5).r;
                found += 1;
            }
        }
        if (found > 0) one = sum / found;
    }
    to.write(one, at);
}

// And where that is, for the drawing.
kernel void cover(texture2d<float, access::read> proved [[texture(0)]],
                  texture2d<float, access::write> to [[texture(1)]], uint2 at [[thread_position_in_grid]])
{
    to.write(in_front(proved, int2(at)), at);
}

// Cells next to this one, without leaving the grid.
static uint2 near(uint2 at, int2 by, int2 grid) { return uint2(clamp(int2(at) + by, int2(0), grid - 1)); }
static int2 size_of(texture2d<float, access::read> t) { return int2(t.get_width(), t.get_height()); }
static bool alike(float2 p, float2 q, float most) { return length_squared(p - q) < most * most; }

// The slope through three values, if they go on evenly.
static float2 even(float2 p, float2 q) { return select(float2(0), sign(p) * min(abs(p), abs(q)), p * q > 0); }

// How the ways change per pixel to the right, and down.
static float2x2 bend(texture2d<float, access::read> ways, uint2 at)
{
    int2 grid = size_of(ways);
    float2 c = ways.read(at).xy;
    float2 l = ways.read(near(at, int2(-1, 0), grid)).xy, r = ways.read(near(at, int2(1, 0), grid)).xy;
    float2 u = ways.read(near(at, int2(0, -1), grid)).xy, d = ways.read(near(at, int2(0, 1), grid)).xy;
    return float2x2(clamp(even(r - c, c - l) / CELL, -BEND_MOST, BEND_MOST),
                    clamp(even(d - c, c - u) / CELL, -BEND_MOST, BEND_MOST));
}

// How badly the points in `here` fit those of `b` around `to`. INFINITY as soon as it is
// more than `most`.
static float unlike(texture2d<half> b, thread const half (&here)[POINTS], float2 to, float2x2 g, float most)
{
    half s = 0;
    for (int i = 0; i < POINTS / 2; i++) s += abs(here[i] - b.sample(px, to + point(i) + g * point(i)).r);
    if (s >= half(most)) return INFINITY;
    for (int i = POINTS / 2; i < POINTS; i++) s += abs(here[i] - b.sample(px, to + point(i) + g * point(i)).r);
    return s;
}

// Where does each cell of `a` go in `b`? Writes the way, how badly it fits and how much
// there is to see.
kernel void search(texture2d<half> a [[texture(0)]], texture2d<half> b [[texture(1)]],
                   texture2d<float, access::read> above [[texture(2)]],
                   texture2d<float, access::read> earlier [[texture(3)]],
                   texture2d<float, access::write> to [[texture(4)]],
                   constant Level &l [[buffer(0)]], constant Vote &common [[buffer(1)]],
                   uint2 at [[thread_position_in_grid]])
{
    float2 middle = (float2(at) + 0.5) * CELL, main = common.way * 2;
    half here[POINTS], mean = 0, see = 0, still = 0;
    for (int i = 0; i < POINTS; i++) {
        here[i] = a.sample(px, middle + point(i)).r;
        mean += here[i];
    }
    mean /= POINTS;
    for (int i = 0; i < POINTS; i++) {
        see += abs(here[i] - mean);
        still += abs(here[i] - b.sample(px, middle + point(i)).r);
    }
    float seen = see, fits = still;
    if (seen > STILL_SEEN && fits < STILL * seen) {
        to.write(float4(0, 0, fits, seen), at);
        return;
    }

    float2x2 g = l.coarsest ? float2x2(0) : bend(above, at / 2);
    auto apart = [&](float2 v) { return l.coarsest ? 0 : COMMON * seen * min(length(v - main), COMMON_MOST); };
    float2 way = 0;
    float best = fits + apart(0);
    auto attempt = [&](float2 v) {
        float more = apart(v), s = unlike(b, here, middle + v, g, best - more);
        if (s + more < best) { best = s + more; fits = s; way = v; }
    };
    auto around = [&](int range, int step) {
        float2 from = way;
        for (int y = -range; y <= range; y += step)
            for (int x = -range; x <= range; x += step)
                if (x || y) attempt(from + float2(x, y));
    };
    if (!l.coarsest) {
        // What the coarser level says, for the middle of this cell. And things mostly go on
        // as they went from the picture before.
        auto higher = [&](int2 by) {
            float2 off = float2(at & 1) * 2 - 1 - float2(by) * CELL;
            return (above.read(near(at / 2, by, l.above)).xy + g * off) * 2;
        };
        float2 mine = higher(0), last = earlier.read(at).xy;
        attempt(main);
        if (!alike(mine, main, SAME)) attempt(mine);
        if (!alike(last, main, SAME) && !alike(last, mine, SAME)) attempt(last);
        auto another = [&](float2 v) {
            if (!alike(v, way, SAME) && !alike(v, mine, SAME) && !alike(v, last, SAME)) attempt(v);
        };
        for (int i = 0; i < 9; i++) if (i != 4) another(higher(int2(i % 3, i / 3) - 1));
        const int2 cross[] = { { -2, 0 }, { 2, 0 }, { 0, -2 }, { 0, 2 } };
        for (int2 by : cross) another(earlier.read(near(at, by, l.grid)).xy);
    }
    if (fits > GOOD * seen) {
        if (l.coarsest) around(l.range, 2);
        around(l.coarsest ? 1 : l.range, 1);
    }

    // Finer than a pixel, down the slope.
    for (int step = 0; step < 2; step++) {
        float xx = 1e-4, xy = 0, yy = 1e-4;
        float2 r = 0;
        for (int i = 0; i < POINTS; i++) {
            int x = i % SIDE, y = i / SIDE;
            half2 slope = half2(here[y * SIDE + min(x + 1, SIDE - 1)] - here[y * SIDE + max(x - 1, 0)],
                                here[min(y + 1, SIDE - 1) * SIDE + x] - here[max(y - 1, 0) * SIDE + x]);
            slope /= half2(x % (SIDE - 1) ? 2 * SPACE : SPACE, y % (SIDE - 1) ? 2 * SPACE : SPACE);
            xx += slope.x * slope.x;
            xy += slope.x * slope.y;
            yy += slope.y * slope.y;
            r += float2(slope * (here[i] - b.sample(px, middle + way + point(i) + g * point(i)).r));
        }
        float2 by = float2(yy * r.x - xy * r.y, xx * r.y - xy * r.x) / (xx * yy - xy * xy);
        attempt(way + clamp(by, -1.0f, 1.0f));
    }
    to.write(float4(way, fits, seen), at);
}

// A cell mostly goes where those around it go: takes one of their ways if that fits.
kernel void settle(texture2d<half> a [[texture(0)]], texture2d<half> b [[texture(1)]],
                   texture2d<float, access::read> from [[texture(2)]],
                   texture2d<float, access::write> to [[texture(3)]],
                   texture2d<float, access::read> above [[texture(4)]],
                   constant Level &l [[buffer(0)]], constant Vote &common [[buffer(1)]],
                   uint2 at [[thread_position_in_grid]])
{
    float4 mine = from.read(at);
    float seen = mine.w;
    float2x2 g = l.coarsest ? float2x2(0) : bend(above, at / 2);
    float2 ways[9];
    bool same = true;
    for (int i = 0; i < 9; i++) {
        int2 by = int2(i % 3, i / 3) - 1;
        ways[i] = from.read(near(at, by, l.grid)).xy - g * (float2(by) * CELL);
        same = same && alike(ways[i], mine.xy, SAME_FINE);
    }
    if (same || mine.z < GOOD * seen) {
        to.write(mine, at);
        return;
    }
    float2 middle = (float2(at) + 0.5) * CELL, main = common.way * 2;
    half here[POINTS];
    for (int i = 0; i < POINTS; i++) here[i] = a.sample(px, middle + point(i)).r;
    auto apart = [&](float2 v) {
        float s = l.coarsest ? 0 : COMMON * seen * min(length(v - main), COMMON_MOST);
        for (float2 other : ways) s += TOGETHER * min(length(v - other), TOGETHER_MOST);
        return s;
    };
    float2 way = mine.xy;
    float fits = mine.z, best = fits + apart(way);
    for (float2 v : ways) {
        if (alike(v, way, SAME_FINE) || alike(v, mine.xy, SAME_FINE)) continue;
        float more = apart(v), s = unlike(b, here, middle + v, g, best - more);
        if (s + more < best) { best = s + more; way = v; fits = s; }
    }
    to.write(float4(way, fits, seen), at);
}

// Where most of the picture goes: cells all over it vote, and those with something to
// see count more. Each one asks some of the others.
#define VOTES 240
#define ASKED 60
static float4 voter(texture2d<float, access::read> ways, uint i)
{
    uint2 grid = uint2(size_of(ways));
    return ways.read(uint2((i % 20 * 2 + 1) * grid.x / 40, (i / 20 * 2 + 1) * grid.y / 24));
}

// In one group.
kernel void vote(texture2d<float, access::read> ways [[texture(0)]], device Vote &common [[buffer(1)]],
                 threadgroup Vote *votes [[threadgroup(0)]], uint at [[thread_index_in_threadgroup]])
{
    float2 mine = voter(ways, at).xy, sum = 0;
    float weight = 0;
    for (uint i = at % (VOTES / ASKED); i < VOTES; i += VOTES / ASKED) {
        float4 other = voter(ways, i);
        float w = min(other.w, 4.0f) * max(0.0f, 1.5f - length(other.xy - mine));
        weight += w;
        sum += other.xy * w;
    }
    votes[at] = { weight > 0 ? sum / weight : mine, weight };
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (at) return;
    Vote most = votes[0];
    for (uint i = 1; i < VOTES; i++) if (votes[i].weight > most.weight) most = votes[i];
    common = most;
}

// What there is to see at least when it is compared with how badly something fits. In
// the pictures' noise there is always something.
#define FLAT 0.3f

// How badly the pictures fit together, as a share of what there is to see. For what fits
// well and can be seen well, how fast things go, and how much faster or slower all of them
// together than from the picture before: the mean of the squares and the square of the
// mean. And how far most of them would have come if they had gone on as before, as a share
// of how far they did.
struct Judged { float misfit, speed, change, went; };
#define FITS_WELL 0.3f
#define WENT_MOST 2.0f
#define SHARES 20
// Most are more than this share. The fastest ones do not decide it alone.
#define AGREE 0.5f
#define FAST 8.0f
kernel void judge(texture2d<float, access::read> ways [[texture(0)]],
                  texture2d<float, access::read> before [[texture(2)]],
                  texture2d<float, access::read> faster [[texture(5)]],
                  device Judged &judged [[buffer(2)]], constant int &followed [[buffer(1)]],
                  uint at [[thread_position_in_grid]])
{
    float fits = 0, seen = 0, speed = 0, count = 0;
    float2 change = 0, shares[SHARES] = {}, all = 0, most = 0;
    for (uint i = 0; i < VOTES; i++) {
        float4 one = voter(ways, i), old = voter(before, i);
        fits += one.z;
        seen += one.w;
        if (max(one.z / (one.w + FLAT), old.z / (old.w + FLAT)) > FITS_WELL) continue;
        if (min(one.w, old.w) < STILL_SEEN) continue;
        change += one.xy + old.xy;
        count++;
        float fast = length_squared(one.xy);
        speed += fast;
        // What comes closer gets faster all the time.
        float went = -dot(old.xy, one.xy) * (1 + voter(faster, i).r) / max(fast, 1e-3f);
        went = clamp(went, 0.0f, WENT_MOST);
        float2 share = float2(went, 1) * min(fast, FAST * FAST);
        shares[min(int(went * SHARES / WENT_MOST), SHARES - 1)] += share;
        all += share;
    }
    for (int i = 0; i < SHARES; i++) {
        float2 some = shares[max(i - 1, 0)] * (i > 0) + shares[i] + shares[min(i + 1, SHARES - 1)] * (i < SHARES - 1);
        if (some.y > most.y) most = some;
    }
    bool known = followed && count >= VOTES / 20;
    if (!known) count = INFINITY;
    judged = { fits / max(seen, 1e-3f), speed / count, length_squared(change / count),
               known && speed > 0.01f * count && most.y > AGREE * all.y ? most.x / most.y : 1 };
}

// What has stayed the same may only look as if it stood in front of the world, like a line
// along which things go. Now that it is known what goes where: it does stand there if things
// go past on most sides of it, and none of those next to it would have brought the same
// here. A wall somebody runs past has only that one side. One such picture is enough: that
// is how a crosshair stays whole that has just changed. Without the sides it takes OFTEN,
// and what would have been brought must be part of something that stands there.
#define PROOF 10
#define PROOF_MOST 20
// Only for what can be seen well: figures and lines are made for that.
#define PROOF_EDGE 0.15f
// Something goes past if its way is longer than this, on so many of the eight sides...
#define GOES 1.5f
#define SIDES 5
// ...and so many of the ten ways next to it, from cells so far away.
#define ASIDE 2
#define NEXT 2
// The same is not brighter or darker by this, or by this share of the contrast.
#define UNLIKE 0.06f
#define UNLIKE_EDGE 0.25f
kernel void prove(texture2d<float> was [[texture(0)]], texture2d<float> now [[texture(1)]],
                  texture2d<float, access::read> stands [[texture(2)]],
                  texture2d<float, access::read> forth [[texture(3)]],
                  texture2d<float, access::read> back [[texture(4)]],
                  texture2d<float, access::write> to [[texture(5)]], uint2 at [[thread_position_in_grid]])
{
    int often = int(stands.read(at).r * 255 + 0.5);
    if (often < LOOK) {
        to.write(float(often) / 255, at);
        return;
    }
    often -= LOOK;
    float2 x = float2(at) + 0.5;
    float a = was.sample(px, x).r, b = now.sample(px, x).r;
    float2 low = float2(a, b), high = low;
    for (int i = 0; i < 4; i++) {
        float2 p = x + float2(i % 2, i / 2) * 2 - 1, one = float2(was.sample(px, p).r, now.sample(px, p).r);
        low = min(low, one);
        high = max(high, one);
    }
    float edge = min(high.x - low.x, high.y - low.y), most = max(UNLIKE, UNLIKE_EDGE * edge);
    auto goes = [](float2 way) { return !alike(way, 0, GOES); };
    int2 grid = size_of(forth);
    const int2 cells[] = { { 0, 0 }, { -ASIDE, -ASIDE }, { ASIDE, -ASIDE }, { -ASIDE, ASIDE }, { ASIDE, ASIDE } };
    int next = 0;
    bool brought = false;
    for (int2 by : cells) {
        uint2 cell = near(at / CELL, by, grid);
        float2 v = forth.read(cell).xy, w = back.read(cell).xy;
        next += goes(v) + goes(w);
        brought = brought || (goes(v) && abs(a - now.sample(px, x + v).r) < most) ||
                  (goes(w) && abs(b - was.sample(px, x + w).r) < most);
    }
    int more = often + (!brought || in_front(stands, int2(at)));
    if (!brought && next >= NEXT && edge >= PROOF_EDGE) {
        const int2 around[] = { { 6, 0 }, { 4, 4 }, { 0, 6 }, { -4, 4 }, { -6, 0 }, { -4, -4 }, { 0, -6 }, { 4, -4 } };
        int sides = 0;
        for (int2 by : around) {
            uint2 cell = near(at / CELL, by, grid);
            sides += goes(forth.read(cell).xy) || goes(back.read(cell).xy);
        }
        if (sides >= SIDES) more = max(more, min(often + PROOF, PROOF_MOST));
    }
    to.write(float(min(more, MOST_OFTEN)) / 255, at);
}

// What stands nearer hides the rest. When two things meet in a picture drawn beyond the one
// after, that says which of them is seen.
//
// What went on evenly up to the picture before and is gone in the one after has been hidden
// by what is there now: 1 for that cell. And 1 less for those next to it that go on as the
// hidden one did.
#define SEEN_WELL 0.5f
#define GONE 0.5f
// Ways that differ by more than this are those of two things.
#define APART 1.5f
static bool fits_well(float4 one) { return one.z < FITS_WELL * (one.w + FLAT); }

kernel void hide(texture2d<float, access::read> forth [[texture(0)]],
                 texture2d<float, access::read> back [[texture(1)]],
                 texture2d<float, access::read> before [[texture(2)]],
                 device atomic_int *hides [[buffer(0)]], constant int &followed [[buffer(1)]],
                 uint2 at [[thread_position_in_grid]])
{
    int2 grid = size_of(forth);
    float4 one = forth.read(at), old = before.read(at);
    if (!followed || old.w < SEEN_WELL || !fits_well(old) || one.z < GONE * (one.w + FLAT)) return;
    int2 to = int2(floor(float2(at) + 0.5 - old.xy / CELL));
    if (any(to < 0) || any(to >= grid)) return;
    float4 there = back.read(uint2(to));
    if (alike(there.xy, old.xy, APART) || !fits_well(there)) return;
    atomic_fetch_add_explicit(&hides[to.y * grid.x + to.x], 1, memory_order_relaxed);
    for (int i = 0; i < 25; i++) {
        uint2 p = near(uint2(to), int2(i % 5, i / 5) - 2, grid);
        float4 next = back.read(p);
        if (!alike(next.xy, old.xy, APART) || !fits_well(next)) continue;
        atomic_fetch_sub_explicit(&hides[p.y * grid.x + p.x], 1, memory_order_relaxed);
    }
}

// How near each cell of the picture after is, from -1 to 1: so many around it that go the
// same way have to say so, and what was known about the picture before spreads among them.
#define HIDES 2.0f
#define KEEP 0.8f
kernel void order(texture2d<float, access::read> back [[texture(1)]],
                  texture2d<float, access::write> to [[texture(3)]], texture2d<float> was [[texture(4)]],
                  device const int *hides [[buffer(0)]], uint2 at [[thread_position_in_grid]])
{
    int2 grid = size_of(back);
    float2 way = back.read(at).xy;
    float sum = 0, most = 0, least = 0;
    for (int i = 0; i < 25; i++) {
        int2 by = int2(i % 5, i / 5) - 2;
        uint2 p = near(at, by, grid);
        if (alike(back.read(p).xy, way, APART)) sum += hides[p.y * grid.x + p.x];
        p = near(at, by * 2, grid);
        float4 one = back.read(p);
        if (!alike(one.xy, way, APART) || !fits_well(one)) continue;
        float then = was.sample(px, float2(p) + 0.5 + one.xy / CELL).r;
        most = max(most, then);
        least = min(least, then);
    }
    to.write(clamp(sum / HIDES + KEEP * (most + least), -1.0f, 1.0f), at);
}

kernel void empty(device int *hides [[buffer(0)]], uint at [[thread_position_in_grid]]) { hides[at] = 0; }

// How much faster things get on their way, as a share of their speed. The ground does, when
// it comes closer: what is a little further along the way goes faster. So much at most.
#define FASTER 0.6f
// Out of the ways of cells that are so far away.
#define FASTER_CELLS 4
static float2 slope(float2 p, float2 q)
{
    return select(float2(0), sign(p) * min(0.5f * abs(p + q), 2.0f * min(abs(p), abs(q))), p * q > 0);
}

kernel void hurry(texture2d<float, access::read> ways [[texture(0)]], texture2d<float, access::write> to [[texture(1)]],
                  constant int &back [[buffer(0)]], uint2 at [[thread_position_in_grid]])
{
    int2 grid = size_of(ways);
    int far = FASTER_CELLS;
    float2 c = ways.read(at).xy;
    float2 l = ways.read(near(at, int2(-far, 0), grid)).xy, r = ways.read(near(at, int2(far, 0), grid)).xy;
    float2 u = ways.read(near(at, int2(0, -far), grid)).xy, d = ways.read(near(at, int2(0, far), grid)).xy;
    float2x2 g = float2x2(slope(r - c, c - l), slope(d - c, c - u)) * (1.0f / (CELL * far));
    float faster = clamp(dot(c, g * c) / max(length_squared(c), 0.25f), -FASTER, FASTER);
    to.write(back ? clamp(1 / (1 + faster) - 1, -FASTER, FASTER) : faster, at);
}

struct Moment {
    float phase;  // 0 is the picture before, 1 the one after
    float times;  // the small picture is so many times as small
    float2 size;  // of the whole picture
    float known;  // so much of what the picture after has changed is on screen, 0 to 1
};

// At which phase things are seen. Until the picture after was here, they went on as before.
// It goes over from that to what is known now.
static float seen_at(constant Moment &m, constant Judged &judged)
{
    return m.phase * (1 + (judged.went - 1) * (1 - m.known));
}

// With more misfit than this it is another scene, and nothing goes anywhere. From one
// picture to the next it was up to 0.6 in quick games, and at least 0.96 from scene to scene.
#define OTHER_SCENE 0.8f
// How well something can be seen where nobody knows.
#define MAYBE 0.3f
// What fits as well as this is where a block comes from, whatever goes on around it.
#define GOOD_BLOCK 0.3f
// So much worse is what in the picture after goes elsewhere. Beyond that picture it would be
// there twice: if it goes this much another way, nobody knows what is seen here.
#define TWICE 2.0f
#define TWICE_APART 3.0f
// Of two things that both fit at least so well here, the nearer one is seen: it may fit so
// much worse. And what is this far behind asks around whether something is in front of it.
#define BOTH_FIT 0.5f
#define NEARER 1.0f
#define BEHIND -0.2f

// How well what goes this way can be seen where `one` was searched: not at all if something
// else is there for sure.
static float shows(float4 one, float2 way)
{
    float sure = 1 - smoothstep(0.5, 1.0, one.z / (one.w + FLAT));
    return mix(MAYBE, exp(-0.02 * length_squared(one.xy - way)), sure);
}

// Whether what is searched as `one` in the picture after goes elsewhere for sure.
static float elsewhere(float4 one, float2 way) { return 1 - min(shows(one, -way) / MAYBE, 1.0f); }

// The same for both pictures, `pa` and `pb` are where it is in them. What is not in one of
// them must come from the other.
static float2 shown(texture2d<float, access::read> forth, texture2d<float, access::read> back,
                    float2 pa, float2 pb, float2 way, float2 size)
{
    int2 most = size_of(forth) - 1;
    bool in_a = all(pa >= -1) && all(pa <= size + 1), in_b = all(pb >= -1) && all(pb <= size + 1);
    float a = !in_b ? 1 : shows(forth.read(uint2(clamp(int2(floor(pa / CELL)), int2(0), most))), way);
    float b = !in_a ? 1 : shows(back.read(uint2(clamp(int2(floor(pb / CELL)), int2(0), most))), -way);
    return float2(in_a ? a : 0, in_b ? b : 0);
}

// Which way goes through each block of 2 x 2 small pixels of the new picture, in pixels of
// the whole one, and how much of that way is behind it. What is there comes to this share
// from the picture after. Beyond that all of it does: then it is 2 and how near that is. And
// how sure all that is.
kernel void pass(texture2d<half> a [[texture(0)]], texture2d<half> b [[texture(1)]],
                 texture2d<float, access::read> forth [[texture(2)]],
                 texture2d<float, access::read> back [[texture(3)]],
                 texture2d<float, access::write> to [[texture(4)]],
                 texture2d<float, access::write> trust [[texture(5)]],
                 texture2d<float, access::read> faster [[texture(6)]],
                 texture2d<float, access::read> back_faster [[texture(7)]],
                 texture2d<float, access::read> nearer [[texture(8)]],
                 constant Moment &m [[buffer(0)]], constant Judged &judged [[buffer(1)]],
                 uint2 at [[thread_position_in_grid]])
{
    float t = seen_at(m, judged);
    if (judged.misfit > OTHER_SCENE) {
        to.write(float4(0, 0, t, t > 1 ? 2 : t >= 0.5), at);
        trust.write(1, at);
        return;
    }
    float2 x = (float2(at) + 0.5) * 2, size = m.size / m.times;
    auto dot4 = [](int i) { return float2(i % 4, i / 4) * 2 - 3; };
    half here[16], mean = 0, still = 0, see = 0;
    for (int i = 0; i < 16; i++) {
        here[i] = a.sample(px, x + dot4(i)).r;
        mean += here[i] / 16;
        still += abs(here[i] - b.sample(px, x + dot4(i)).r);
    }
    for (int i = 0; i < 16; i++) see += abs(here[i] - mean);
    float seen = see;
    int2 most = size_of(forth) - 1;
    auto cell = [&](float2 p) { return uint2(clamp(int2(floor(p / CELL)), int2(0), most)); };
    float near_by = t > 1 ? nearer.read(cell(x)).r : 0;
    if (seen > STILL_SEEN / 2 && still < STILL * seen) {
        to.write(float4(0, 0, t, t > 1 ? 2 + near_by : t), at);
        trust.write(1, at);
        return;
    }

    // At which moment of an even way something is there that gets faster on it.
    auto moment = [&](float q) { return abs(q) < 0.01 ? t : (pow(1 + q, t) - 1) / q; };
    float best = still + 0.1, when = t;
    if (t > 1) best += TWICE * elsewhere(back.read(cell(x)), 0);
    float2 way = 0;
    auto attempt = [&](float2 v, float fits, float q, float more) {
        float then = moment(q);
        float2 pa = x - then * v, pb = pa + v;
        half s = more;
        if (all(min(pa, pb) >= 3) && all(max(pa, pb) <= size - 3)) {
            for (int i = 0; i < 16; i++) s += abs(a.sample(px, pa + dot4(i)).r - b.sample(px, pb + dot4(i)).r);
        } else {
            // What has left the picture cannot be compared: it fits as it did where the way
            // is from.
            half unknown = max(fits / POINTS, 0.005f);
            for (int i = 0; i < 16; i++) {
                float2 qa = pa + dot4(i), qb = pb + dot4(i);
                bool both = all(min(qa, qb) >= 0) && all(max(qa, qb) <= size);
                s += both ? abs(a.sample(px, qa).r - b.sample(px, qb).r) : unknown;
            }
        }
        float nearness = 0, more_near = 0;
        if (t > 1) {
            uint2 there = cell(pb);
            nearness = nearer.read(there).r;
            s += TWICE * elsewhere(back.read(there), v);
            bool both = max(float(s), best) < BOTH_FIT * (seen + FLAT) && !alike(v, way, APART);
            if (both) more_near = nearness - near_by;
        }
        if (s - NEARER * more_near < best) { best = s; way = v; when = then; near_by = nearness; }
    };
    // What goes through here in the picture before, and in the one after. And through the
    // blocks around.
    auto from_a = [&](float2 p) { return cell(p - t * forth.read(cell(p)).xy); };
    auto from_b = [&](float2 p) { return cell(p - (1 - t) * back.read(cell(p)).xy); };
    uint2 c = from_a(x), d = from_b(x);
    float4 one = forth.read(c), other = back.read(d);
    float2 first = one.xy, second = -other.xy;
    attempt(first, one.z, faster.read(c).r, 0);
    if (!alike(second, first, 0.15)) attempt(second, other.z, back_faster.read(d).r, 0);
    for (int i = 0; i < 4 && (best > GOOD_BLOCK * seen || near_by < BEHIND); i++) {
        float2 p = x + (float2(i % 2, i / 2) * 2 - 1) * CELL;
        one = forth.read(c = from_a(p));
        other = back.read(d = from_b(p));
        auto another = [&](float2 v) { return !alike(v, first, 0.15) && !alike(v, second, 0.15); };
        if (another(one.xy)) attempt(one.xy, one.z, faster.read(c).r, 0.1);
        if (another(-other.xy)) attempt(-other.xy, other.z, back_faster.read(d).r, 0.1);
    }

    float2 in = shown(forth, back, x - when * way, x + (1 - when) * way, way, size);
    float sure = max(in.x, in.y) * (1 - smoothstep(0.8, 1.2, best / (seen + FLAT / 2)));
    if (t > 1) {
        float4 there = back.read(cell(x + (1 - when) * way));
        if (there.w > SEEN_WELL && fits_well(there) && !alike(-there.xy, way, TWICE_APART)) sure = 0;
    }
    trust.write(sure, at);
    // Beyond the picture after, everything is as it was there and has gone on.
    in = (in + 0.02) * float2(max(1 - t, 0.0f), t);
    to.write(float4(way * m.times, when, t > 1 ? 2 + near_by : in.y / (in.x + in.y)), at);
}

// A field is so many blocks wide and high.
#define FIELD 8
// Ways that differ by less than this belong together, in small pixels.
#define ALIKE 8.0f
// The way most of a field goes and its moment, each times how much of it is sure of that,
// and how much that is.
kernel void gather(texture2d<float, access::read> ways [[texture(0)]], texture2d<float, access::read> trust [[texture(1)]],
                   texture2d<float, access::write> to [[texture(2)]], constant Moment &m [[buffer(0)]],
                   uint2 at [[thread_position_in_grid]])
{
    float4 some[16], most = float4(0, 0, 0, -1);
    for (int i = 0; i < 16; i++) {
        uint2 p = near(at * FIELD, int2(i % 4, i / 4) * 2 + int2(i / 4 % 2, i % 2), size_of(ways));
        float sure = trust.read(p).r;
        some[i] = float4(ways.read(p).xyz, sure * sure);
    }
    for (float4 one : some) {
        float4 sum = 0;
        for (float4 other : some) {
            float same = max(0.0f, 1 - length(one.xy - other.xy) / (ALIKE * m.times));
            sum += float4(other.xyz, 1) * other.w * same;
        }
        if (sum.w > most.w) most = sum;
    }
    to.write(most / 16, at);
}

// Below this a block is not sure where it goes: it goes with the fields around it.
#define SURE 0.5f
// If those do not know either, all of it stays as it is in the nearer picture. That is
// what would be on screen without pictures in between.
#define FIELD_SURE 0.3f
// But if most of the blocks up to so far away are sure, it is only the strip that something
// hides on its way in one of the pictures, or its edge. That does not go with most of what
// is around it.
#define WIDE 6
#define WIDE_SURE 0.5f
// The further beyond the picture after, the more does each small error count. The mean of
// the blocks around that go about the same way has fewer.
#define EVEN 3.0f
// Where nobody is sure beyond that picture, something comes out from behind something else.
// Is it this much nearer where a way leads to, that is what it comes out from. Around there
// on average, or right there.
#define FURTHER 0.15f
#define CLEARLY 0.3f
kernel void calm(texture2d<float, access::read> ways [[texture(0)]], texture2d<float, access::read> trust [[texture(1)]],
                 texture2d<float, access::read> forth [[texture(2)]], texture2d<float, access::read> back [[texture(3)]],
                 texture2d<float, access::write> to [[texture(4)]], texture2d<float> fields [[texture(5)]],
                 texture2d<float, access::read> nearer [[texture(6)]],
                 constant Moment &m [[buffer(0)]], constant Judged &judged [[buffer(1)]],
                 uint2 at [[thread_position_in_grid]])
{
    float sure = 0, t = seen_at(m, judged), weights = 0;
    float4 field = 0;
    for (int i = 0; i < 9; i++) {
        int2 by = int2(i % 3, i / 3) - 1;
        float weight = exp(-float(by.x * by.x + by.y * by.y));
        sure += trust.read(near(at, by, size_of(trust))).r / 9;
        field += fields.sample(px, (float2(at) + 0.5) / FIELD + float2(by)) * weight;
        weights += weight;
    }
    field /= weights;
    bool own = sure > SURE && (t <= 1 || trust.read(at).r > 0);
    if (!own && t < 1) {
        float wide = 0;
        for (int i = 0; i < 25; i++) {
            wide += trust.read(near(at, (int2(i % 5, i / 5) - 2) * WIDE / 2, size_of(trust))).r / 25;
        }
        own = wide > WIDE_SURE;
    }
    if (own && field.w > FIELD_SURE) {
        float4 mine = ways.read(at);
        if (t > 1 && any(mine.xy != 0)) {
            float4 sum = 0;
            for (int i = 0; i < 25; i++) {
                uint2 p = near(at, int2(i % 5, i / 5) - 2, size_of(ways));
                float4 one = ways.read(p);
                float2 off = (one.xy - mine.xy) / (EVEN * m.times);
                sum += float4(one.xyz, 1) * trust.read(p).r * exp(-length_squared(off));
            }
            if (sum.w > 0) mine.xyz = sum.xyz / sum.w;
        }
        to.write(mine, at);
        return;
    }
    float3 one = field.w < FIELD_SURE ? float3(0, 0, t) : field.xyz / field.w;
    float2 x = (float2(at) + 0.5) * 2, way = one.xy / m.times;
    if (t > 1) {
        // Nobody has seen it yet. What was next to it in the picture after will do: that is
        // here if it goes with what it comes out from.
        int2 grid = size_of(back);
        auto cell = [&](float2 way) { return near(uint2(0), int2(floor((x + (1 - one.z) * way) / CELL)), grid); };
        uint2 c = cell(way);
        float2 other = -back.read(c).xy;
        uint2 d = cell(other);
        float here = nearer.read(c).r, further = 0;
        for (int i = 0; i < 9; i++) {
            int2 by = int2(i % 3, i / 3) - 1;
            further += (nearer.read(near(c, by, grid)).r - nearer.read(near(d, by, grid)).r) / 9;
        }
        bool out = further > FURTHER || here - nearer.read(d).r > CLEARLY;
        if (here > 0 && out) one.xy = other * m.times;
        to.write(float4(one, 2), at);
        return;
    }
    float2 in = shown(forth, back, x - one.z * way, x + (1 - one.z) * way, way, m.size / m.times);
    to.write(float4(one, in.y * t > in.x * (1 - t)), at);
}

// Catmull-Rom without its corners, which hardly count: five samples.
static float4 sharp(texture2d<float> t, float2 p)
{
    float2 c = floor(p - 0.5) + 0.5, f = p - c;
    float2 w0 = f * (-0.5 + f * (1 - 0.5 * f)), w1 = 1 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2 - 1.5 * f)), w3 = f * f * (-0.5 + 0.5 * f);
    float2 w = w1 + w2, q = c + w2 / w;
    float up = w.x * w0.y, left = w0.x * w.y, middle = w.x * w.y, right = w3.x * w.y, down = w.x * w3.y;
    float4 sum = t.sample(px, float2(q.x, c.y - 1)) * up + t.sample(px, float2(c.x - 1, q.y)) * left +
                 t.sample(px, q) * middle + t.sample(px, float2(c.x + 2, q.y)) * right +
                 t.sample(px, float2(q.x, c.y + 2)) * down;
    return saturate(sum / (up + left + middle + right + down));
}

// Blocks whose ways differ by less than this go over into each other, in small pixels.
#define TURNS 0.75f
// Beyond the picture after, the block that a pixel belongs to counts for so much. And if two
// fit so well, the nearer one is seen here as well.
#define OWN 0.12f
#define PIXELS_FIT 0.4f
// What the way of a block leads to should be as near as the block is.
#define SAME_NEAR 0.3f

// The new picture, four pixels of brightness and one of colours at a time. `front` is
// where something stands in front of the world.
kernel void draw(texture2d<float> ya [[texture(0)]], texture2d<float> yb [[texture(1)]],
                 texture2d<float> ca [[texture(2)]], texture2d<float> cb [[texture(3)]],
                 texture2d<float, access::read> ways [[texture(4)]], texture2d<float> front [[texture(5)]],
                 texture2d<float> nearer [[texture(8)]],
                 texture2d<float, access::write> to_y [[texture(6)]],
                 texture2d<float, access::write> to_c [[texture(7)]],
                 constant Moment &m [[buffer(0)]], constant Judged &judged [[buffer(1)]],
                 uint2 at [[thread_position_in_grid]])
{
    float t = seen_at(m, judged);
    float2 x = float2(at) * 2 + 1, in = x / (2 * m.times) - 0.5;
    int2 block = int2(floor(in));
    in -= float2(block);
    float4 around[4];
    for (int i = 0; i < 4; i++) around[i] = ways.read(near(uint2(0), block + int2(i & 1, i >> 1), size_of(ways)));
    float4 way, right = 0, down = 0;  // and how it changes per pixel
    if (alike(around[1].xy, around[0].xy, TURNS * m.times) && alike(around[2].xy, around[0].xy, TURNS * m.times) &&
        alike(around[3].xy, around[0].xy, TURNS * m.times)) {
        way = mix(mix(around[0], around[1], in.x), mix(around[2], around[3], in.x), in.y);
        right = mix(around[1] - around[0], around[3] - around[2], in.y) / (2 * m.times);
        down = mix(around[2] - around[0], around[3] - around[1], in.x) / (2 * m.times);
    } else {
        // The edge of something: these pixels go the way that fits them. If there is more
        // than one, that of the block they belong to.
        const float2 cross[] = { { 0, 0 }, { -0.75, 0 }, { 0.75, 0 }, { 0, -0.75 }, { 0, 0.75 } };
        int own = (in.x >= 0.5) + 2 * (in.y >= 0.5);
        float best = INFINITY;
        way = around[own];
        for (int i = 0; i < 4; i++) {
            float4 one = around[own ^ i];
            if (i && alike(one.xy, way.xy, 0.5 * m.times)) continue;
            float s = 0;
            for (float2 by : cross) {
                float2 p = x + by * m.times - one.z * one.xy;
                s += abs(ya.sample(px, p).r - yb.sample(px, p + one.xy).r);
            }
            if (t > 1) {
                float2 pb = x + (1 - one.z) * one.xy;
                s += SAME_NEAR * abs(nearer.sample(px, pb / (m.times * CELL)).r - (one.w - 2));
                bool both = i && max(s, best) < PIXELS_FIT && !alike(one.xy, way.xy, APART * m.times);
                s -= both ? PIXELS_FIT * (one.w - way.w) : i ? 0 : OWN;
            }
            if (s < best) { best = s; way = one; }
        }
    }
    way.w = t > 1 ? 1 : way.w;
    // Beyond its edges the picture is mirrored: nobody knows more than that.
    auto inside = [&](float2 p) { return m.size - abs(m.size - abs(p)); };
    float2 pa = inside(x - way.z * way.xy), pb = inside(x + (1 - way.z) * way.xy);
    // What is behind something in one picture comes from the other.
    float in_a = max(1 - way.w, 0.01f) * (1 - front.sample(px, pa / m.times).r);
    float in_b = max(way.w, 0.01f) * (1 - front.sample(px, pb / m.times).r);
    float share = in_b / max(in_a + in_b, 1e-4f);
    share = share < 0.02 ? 0 : share > 0.98 ? 1 : share;
    // What stands in front stays where it is. If it changes, it does so at once.
    float still = in_a + in_b < 0.005 ? 1 : front.sample(px, x / m.times).r, after = min(t, 1.0f);
    if (still > 0 && abs(ya.sample(px, x).r - yb.sample(px, x).r) > 0.1) after = t >= 0.5;

    for (int i = 0; i < 4; i++) {
        float2 by = float2(i & 1, i >> 1) - 0.5, p = x + by;
        float4 mine = way + right * by.x + down * by.y;
        float one = 0;
        if (share < 1) one += sharp(ya, inside(p - mine.z * mine.xy)).r * (1 - share);
        if (share > 0) one += sharp(yb, inside(p + (1 - mine.z) * mine.xy)).r * share;
        if (still > 0) one = mix(one, mix(ya.sample(px, p).r, yb.sample(px, p).r, after), still);
        to_y.write(one, at * 2 + uint2(i & 1, i >> 1));
    }
    float4 one = 0;
    if (share < 1) one += sharp(ca, pa / 2) * (1 - share);
    if (share > 0) one += sharp(cb, pb / 2) * share;
    if (still > 0) one = mix(one, mix(ca.sample(px, x / 2), cb.sample(px, x / 2), after), still);
    to_c.write(one, at);
}
