// Runs between.metal: takes in the pictures of the stream and draws others between them.

#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <os/lock.h>
#import <simd/simd.h>
#import <stdatomic.h>
#import <time.h>

enum {
    LEVELS = 5,  // of the search; the coarsest has 1/32 of the picture's width, or 1/64
    LARGE = 5000000,  // so many pixels: from here on the search begins with a quarter
    KEPT = 6,    // pictures of the stream, as in course.rs
    DRAWN = 6,   // surfaces to draw on; the window server holds up to two
    DRAWN_MOST = 16,
    DRAWING = 2, // of them at the same time
    SEARCHING = 4,  // pictures of the stream at the same time
    VOTES = 240,
    FIELD = 8,
};

// As in between.metal.
typedef struct { simd_int2 grid, above; int range, coarsest; } Level;
typedef struct { simd_float2 way; float weight; } Vote;
typedef struct { float misfit, speed, change, went; } Judged;
typedef struct { float phase, times; simd_float2 size; float known; } Moment;

@interface SRPicture : NSObject {
@public
    uint64_t number;                    // 0: nothing in it
    BOOL follows;                       // `ways` are those from the picture before to this one
    id<MTLTexture> planes[2];           // brightness and colours, in the decoder's memory
    id<MTLTexture> small;               // brightness
    id<MTLTexture> stands, proved;      // how often it stood still, as known before the search and after
    id<MTLTexture> front;               // what stands in front of the world
    id<MTLTexture> smaller[LEVELS];     // brightness without that
    id<MTLTexture> ways[2][LEVELS];     // from the picture before to this one, and back
    id<MTLTexture> faster[2];
    id<MTLTexture> nearer;              // how near each cell is
    id<MTLBuffer> judged;
}
@end
@implementation SRPicture
@end

// Something to draw on.
@interface SRCanvas : NSObject {
@public
    IOSurfaceRef surface;
    id<MTLTexture> planes[2];
    BOOL busy;                          // it is being drawn on; under `quick`
}
@end
@implementation SRCanvas
- (void)dealloc {
    if (surface) CFRelease(surface);
}
@end

@interface SRBetween : NSObject {
@public
    NSLock *lock;
    id<MTLDevice> device;
    id<MTLCommandQueue> queue;
    id<MTLComputePipelineState> shrink, stand, forget, clear, search, settle, vote, judge, hurry;
    id<MTLComputePipelineState> prove, cover, pass, gather, calm, draw, hide, order, empty;

    // For pictures of this size and format.
    int width, height;
    int times;                          // the finest of the search is so many times as small
    OSType format;
    Level levels[LEVELS];
    SRPicture *pictures[KEPT];
    int newest;
    id<MTLTexture> spare[2][LEVELS], passing, trust, fields, calmed;
    id<MTLBuffer> common, hides;
    NSMutableArray<SRCanvas *> *canvases;
    NSDictionary *colours;              // how to show them, as the decoder says
    NSUInteger last;

    _Atomic int searching;
    dispatch_semaphore_t done;          // of the drawing that was begun last
    os_unfair_lock quick;               // held for a moment only, for the following
    int drawing;
    uint64_t begun, finished, stale;    // drawings, counted; the stale ones are too old by now
    SRCanvas *ready, *shown;            // the newest that is done, and what was asked for last

    _Atomic uint64_t search_ns, draw_ns;  // what it took the last time
    _Atomic uint64_t lasted_ns;         // the same from the start until it was done
    float speed, change;                // sums since they were asked for, see `judge`, and of
    int moved;                          // so many pictures; under `quick`
}
@end
@implementation SRBetween
@end

static id<MTLComputePipelineState> sr_kernel(SRBetween *b, id<MTLLibrary> library, NSString *name) {
    NSError *error = nil;
    id<MTLFunction> function = [library newFunctionWithName:name];
    id<MTLComputePipelineState> kernel =
        function ? [b->device newComputePipelineStateWithFunction:function error:&error] : nil;
    if (!kernel) NSLog(@"no pictures in between, %@: %@", name, error);
    return kernel;
}

// NULL if this Mac cannot. Takes a moment.
void *sr_between_new(const char *shader) {
    @autoreleasepool {
        SRBetween *b = [SRBetween new];
        b->device = MTLCreateSystemDefaultDevice();
        NSError *error = nil;
        id<MTLLibrary> library = [b->device newLibraryWithSource:@(shader) options:nil error:&error];
        if (!library) {
            NSLog(@"no pictures in between: %@", error);
            return NULL;
        }
        b->shrink = sr_kernel(b, library, @"shrink");
        b->stand = sr_kernel(b, library, @"stand");
        b->forget = sr_kernel(b, library, @"forget");
        b->clear = sr_kernel(b, library, @"clear");
        b->search = sr_kernel(b, library, @"search");
        b->settle = sr_kernel(b, library, @"settle");
        b->vote = sr_kernel(b, library, @"vote");
        b->judge = sr_kernel(b, library, @"judge");
        b->hurry = sr_kernel(b, library, @"hurry");
        b->prove = sr_kernel(b, library, @"prove");
        b->cover = sr_kernel(b, library, @"cover");
        b->pass = sr_kernel(b, library, @"pass");
        b->gather = sr_kernel(b, library, @"gather");
        b->calm = sr_kernel(b, library, @"calm");
        b->draw = sr_kernel(b, library, @"draw");
        b->hide = sr_kernel(b, library, @"hide");
        b->order = sr_kernel(b, library, @"order");
        b->empty = sr_kernel(b, library, @"empty");
        if (!b->shrink || !b->stand || !b->forget || !b->clear || !b->search || !b->settle ||
            !b->vote || !b->judge || !b->hurry || !b->prove || !b->cover || !b->pass ||
            !b->gather || !b->calm || !b->draw || !b->hide || !b->order || !b->empty ||
            b->vote.maxTotalThreadsPerThreadgroup < VOTES) return NULL;
        b->queue = [b->device newCommandQueue];
        b->common = [b->device newBufferWithLength:2 * LEVELS * sizeof(Vote)
                                           options:MTLResourceStorageModePrivate];
        b->lock = [NSLock new];
        return (void *)CFBridgingRetain(b);
    }
}

void sr_between_free(void *between) { CFRelease(between); }

static id<MTLTexture> sr_texture(SRBetween *b, MTLPixelFormat format, int width, int height) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                                                 width:width
                                                                                height:height
                                                                             mipmapped:NO];
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    d.storageMode = MTLStorageModePrivate;
    return [b->device newTextureWithDescriptor:d];
}

// One plane of a surface: 0 is the brightness, 1 the colours.
static id<MTLTexture> sr_plane(SRBetween *b, IOSurfaceRef surface, int plane, BOOL write) {
    BOOL deep = b->format == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange;
    MTLPixelFormat formats[2][2] = { { MTLPixelFormatR8Unorm, MTLPixelFormatRG8Unorm },
                                     { MTLPixelFormatR16Unorm, MTLPixelFormatRG16Unorm } };
    MTLTextureDescriptor *d = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:formats[deep][plane]
                                     width:IOSurfaceGetWidthOfPlane(surface, plane)
                                    height:IOSurfaceGetHeightOfPlane(surface, plane)
                                 mipmapped:NO];
    d.usage = write ? MTLTextureUsageShaderWrite : MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModeShared;
    return [b->device newTextureWithDescriptor:d iosurface:surface plane:plane];
}

static SRCanvas *sr_canvas(SRBetween *b, int width, int height) {
    SRCanvas *canvas = [SRCanvas new];
    NSDictionary *how = @{ (id)kCVPixelBufferIOSurfacePropertiesKey : @{},
                           (id)kCVPixelBufferMetalCompatibilityKey : @YES };
    CVPixelBufferRef buffer = NULL;
    CVPixelBufferCreate(NULL, width, height, b->format, (__bridge CFDictionaryRef)how, &buffer);
    IOSurfaceRef surface = buffer ? CVPixelBufferGetIOSurface(buffer) : NULL;
    if (surface) canvas->surface = (IOSurfaceRef)CFRetain(surface);
    if (buffer) CVPixelBufferRelease(buffer);
    if (!surface) return nil;
    for (int plane = 0; plane < 2; plane++) {
        if (!(canvas->planes[plane] = sr_plane(b, surface, plane, YES))) return nil;
    }
    if (b->colours) IOSurfaceSetValues(surface, (__bridge CFDictionaryRef)b->colours);
    return canvas;
}

// Everything that depends on the size of the pictures.
static BOOL sr_prepare(SRBetween *b, IOSurfaceRef like) {
    int width = (int)IOSurfaceGetWidth(like), height = (int)IOSurfaceGetHeight(like);
    OSType format = IOSurfaceGetPixelFormat(like);
    if (width == b->width && height == b->height && format == b->format) return YES;
    b->width = 0;
    if ((format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange &&
         format != kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange) ||
        width < 256 || height < 256) return NO;
    b->format = format;
    for (int i = 0; i < KEPT; i++) {
        b->pictures[i] = [SRPicture new];
        b->pictures[i]->judged = [b->device newBufferWithLength:sizeof(Judged)
                                                        options:MTLResourceStorageModeShared];
    }
    b->times = width * height < LARGE ? 2 : 4;
    int w = 2 * width / b->times, h = 2 * height / b->times;
    for (int l = 0; l < LEVELS; l++) {
        w = (w + 1) / 2;
        h = (h + 1) / 2;
        simd_int2 grid = { (w + 3) / 4, (h + 3) / 4 };
        // The finest level only makes the ways of the one above more exact.
        b->levels[l] = (Level){ grid, grid, l == LEVELS - 1 ? 6 : l ? 2 : 0, l == LEVELS - 1 };
        if (l) b->levels[l - 1].above = grid;
        for (int d = 0; d < 2; d++) b->spare[d][l] = sr_texture(b, MTLPixelFormatRGBA16Float, grid.x, grid.y);
        for (int i = 0; i < KEPT; i++) {
            SRPicture *p = b->pictures[i];
            p->smaller[l] = sr_texture(b, MTLPixelFormatR16Float, w, h);
            for (int d = 0; d < 2; d++) p->ways[d][l] = sr_texture(b, MTLPixelFormatRGBA16Float, grid.x, grid.y);
            if (l) continue;
            p->small = sr_texture(b, MTLPixelFormatR16Float, w, h);
            p->stands = sr_texture(b, MTLPixelFormatR8Unorm, w, h);
            p->proved = sr_texture(b, MTLPixelFormatR8Unorm, w, h);
            p->front = sr_texture(b, MTLPixelFormatR8Unorm, w, h);
            for (int d = 0; d < 2; d++) p->faster[d] = sr_texture(b, MTLPixelFormatR16Float, grid.x, grid.y);
            p->nearer = sr_texture(b, MTLPixelFormatR16Float, grid.x, grid.y);
        }
    }
    // Two of the small pixels.
    w = (width + 2 * b->times - 1) / (2 * b->times);
    h = (height + 2 * b->times - 1) / (2 * b->times);
    b->passing = sr_texture(b, MTLPixelFormatRGBA16Float, w, h);
    b->calmed = sr_texture(b, MTLPixelFormatRGBA16Float, w, h);
    b->trust = sr_texture(b, MTLPixelFormatR8Unorm, w, h);
    b->fields = sr_texture(b, MTLPixelFormatRGBA16Float, (w + FIELD - 1) / FIELD, (h + FIELD - 1) / FIELD);
    b->hides = [b->device newBufferWithLength:b->levels[0].grid.x * b->levels[0].grid.y * sizeof(uint32_t)
                                      options:MTLResourceStorageModePrivate];
    b->colours = nil;
    b->canvases = [NSMutableArray new];
    for (int i = 0; i < DRAWN; i++) {
        SRCanvas *canvas = sr_canvas(b, width, height);
        if (!canvas) return NO;
        [b->canvases addObject:canvas];
    }
    b->width = width;
    b->height = height;
    return YES;
}

// What is drawn has the same colours as the stream.
static void sr_colour(SRBetween *b, IOSurfaceRef like) {
    NSMutableDictionary *colours = CFBridgingRelease(IOSurfaceCopyAllValues(like));
    // A whole profile that says the same once more; the window leaves it out as well.
    [colours removeObjectForKey:(id)kIOSurfaceColorSpace];
    if ([colours isEqual:b->colours]) return;
    b->colours = colours;
    for (SRCanvas *canvas in b->canvases) {
        IOSurfaceSetValues(canvas->surface, (__bridge CFDictionaryRef)colours);
    }
}

static void sr_go(id<MTLComputeCommandEncoder> e, id<MTLComputePipelineState> kernel, int width, int height) {
    [e setComputePipelineState:kernel];
    [e dispatchThreads:MTLSizeMake(width, height, 1)
        threadsPerThreadgroup:height > 1 ? MTLSizeMake(8, 8, 1) : MTLSizeMake(MIN(width, 32), 1, 1)];
}

// Everything so far first.
static void sr_then(id<MTLComputeCommandEncoder> e) {
    [e memoryBarrierWithScope:MTLBarrierScopeTextures | MTLBarrierScopeBuffers];
}

// All of a texture.
static void sr_all(id<MTLComputeCommandEncoder> e, id<MTLComputePipelineState> kernel, id<MTLTexture> to) {
    sr_go(e, kernel, (int)to.width, (int)to.height);
}

// Smaller ones of the picture, without what stands in front of the world.
static void sr_shrink(SRBetween *b, id<MTLComputeCommandEncoder> e, SRPicture *was, SRPicture *now) {
    int times = b->times;
    [e setBytes:&times length:sizeof times atIndex:0];
    [e setTexture:now->planes[0] atIndex:0];
    [e setTexture:now->small atIndex:1];
    sr_all(e, b->shrink, now->small);
    sr_then(e);
    if (now->follows) {
        [e setTexture:was->small atIndex:0];
        [e setTexture:now->small atIndex:1];
        [e setTexture:was->proved atIndex:2];
        [e setTexture:now->stands atIndex:3];
        sr_all(e, b->stand, now->stands);
    } else {
        [e setTexture:now->stands atIndex:0];
        sr_all(e, b->forget, now->stands);
        [e setTexture:now->proved atIndex:0];
        sr_all(e, b->forget, now->proved);
        [e setTexture:now->nearer atIndex:0];
        sr_all(e, b->forget, now->nearer);
    }
    sr_then(e);
    [e setTexture:now->small atIndex:0];
    [e setTexture:now->stands atIndex:1];
    [e setTexture:now->smaller[0] atIndex:2];
    sr_all(e, b->clear, now->smaller[0]);
    sr_then(e);
    times = 2;
    [e setBytes:&times length:sizeof times atIndex:0];
    for (int l = 1; l < LEVELS; l++) {
        [e setTexture:now->smaller[l - 1] atIndex:0];
        [e setTexture:now->smaller[l] atIndex:1];
        sr_all(e, b->shrink, now->smaller[l]);
        sr_then(e);
    }
}

static void sr_search(SRBetween *b, id<MTLComputeCommandEncoder> e, SRPicture *was, SRPicture *now) {
    [e setThreadgroupMemoryLength:VOTES * sizeof(Vote) atIndex:0];
    for (int l = LEVELS - 1; l >= 0; l--) {
        Level *level = &b->levels[l];
        int w = level->grid.x, h = level->grid.y, above = level->coarsest ? l : l + 1;
        [e setBytes:level length:sizeof *level atIndex:0];
        // Forth and back.
        for (int d = 0; d < 2; d++) {
            [e setTexture:(d ? now : was)->smaller[l] atIndex:0];
            [e setTexture:(d ? was : now)->smaller[l] atIndex:1];
            [e setTexture:now->ways[d][above] atIndex:2];
            [e setTexture:was->ways[d][l] atIndex:3];
            [e setTexture:b->spare[d][l] atIndex:4];
            [e setBuffer:b->common offset:(d * LEVELS + above) * sizeof(Vote) atIndex:1];
            sr_go(e, b->search, w, h);
        }
        sr_then(e);
        for (int d = 0; d < 2; d++) {
            [e setTexture:(d ? now : was)->smaller[l] atIndex:0];
            [e setTexture:(d ? was : now)->smaller[l] atIndex:1];
            [e setTexture:b->spare[d][l] atIndex:2];
            [e setTexture:now->ways[d][l] atIndex:3];
            [e setTexture:(level->coarsest ? b->spare : now->ways)[d][above] atIndex:4];
            [e setBuffer:b->common offset:(d * LEVELS + above) * sizeof(Vote) atIndex:1];
            sr_go(e, b->settle, w, h);
        }
        sr_then(e);
        for (int d = 0; l && d < 2; d++) {
            [e setTexture:now->ways[d][l] atIndex:0];
            [e setBuffer:b->common offset:(d * LEVELS + l) * sizeof(Vote) atIndex:1];
            [e setComputePipelineState:b->vote];
            [e dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(VOTES, 1, 1)];
        }
        if (l) sr_then(e);
    }
    for (int d = 0; d < 2; d++) {
        [e setTexture:now->ways[d][0] atIndex:0];
        [e setTexture:now->faster[d] atIndex:1];
        [e setBytes:&d length:sizeof d atIndex:0];
        sr_all(e, b->hurry, now->faster[d]);
    }
    [e setBuffer:b->hides offset:0 atIndex:0];
    sr_go(e, b->empty, b->levels[0].grid.x * b->levels[0].grid.y, 1);
    sr_then(e);
    // How things go on, and what hides what.
    int followed = was->follows;
    [e setTexture:now->ways[0][0] atIndex:0];
    [e setTexture:now->ways[1][0] atIndex:1];
    [e setTexture:was->ways[1][0] atIndex:2];
    [e setTexture:now->faster[0] atIndex:5];
    [e setBytes:&followed length:sizeof followed atIndex:1];
    [e setBuffer:now->judged offset:0 atIndex:2];
    sr_go(e, b->judge, 1, 1);
    sr_go(e, b->hide, b->levels[0].grid.x, b->levels[0].grid.y);
    sr_then(e);
    [e setTexture:now->nearer atIndex:3];
    [e setTexture:was->nearer atIndex:4];
    sr_all(e, b->order, now->nearer);
    // Now it can also be told what stands in front of the world.
    [e setTexture:was->small atIndex:0];
    [e setTexture:now->small atIndex:1];
    [e setTexture:now->stands atIndex:2];
    [e setTexture:now->ways[0][0] atIndex:3];
    [e setTexture:now->ways[1][0] atIndex:4];
    [e setTexture:now->proved atIndex:5];
    sr_all(e, b->prove, now->proved);
    sr_then(e);
    [e setTexture:now->proved atIndex:0];
    [e setTexture:now->front atIndex:1];
    sr_all(e, b->cover, now->front);
}

static void sr_took(id<MTLCommandBuffer> work, _Atomic uint64_t *ns) {
    *ns = (uint64_t)(MAX(0, work.GPUEndTime - work.GPUStartTime) * 1e9);
}

static void sr_judged(SRBetween *b, SRPicture *now) {
    Judged judged = *(const Judged *)now->judged.contents;
    os_unfair_lock_lock(&b->quick);
    b->speed += judged.speed;
    b->change += judged.change;
    b->moved++;
    os_unfair_lock_unlock(&b->quick);
}

// The next picture of the stream. It must stay as it is until KEPT others have come.
// Returns whether there can be pictures between it and the one before.
int sr_between_push(void *between, void *surface, uint64_t number) {
    @autoreleasepool {
        SRBetween *b = (__bridge SRBetween *)between;
        [b->lock lock];
        BOOL follows = NO;
        // With more to do than this it has no time for pictures in between anyway, and at
        // some point Metal would make this thread wait.
        if (b->searching < SEARCHING && sr_prepare(b, surface)) {
            sr_colour(b, surface);
            SRPicture *was = b->pictures[b->newest], *now = b->pictures[b->newest = (b->newest + 1) % KEPT];
            for (int plane = 0; plane < 2; plane++) now->planes[plane] = sr_plane(b, surface, plane, NO);
            follows = was->number != 0 && was->number + 1 == number;
            now->number = number;
            now->follows = follows;
            b->searching++;
            id<MTLCommandBuffer> work = [b->queue commandBuffer];
            id<MTLComputeCommandEncoder> e =
                [work computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
            sr_shrink(b, e, was, now);
            if (follows) sr_search(b, e, was, now);
            [e endEncoding];
            [work addCompletedHandler:^(id<MTLCommandBuffer> w) {
                sr_took(w, &b->search_ns);
                if (follows && w.status == MTLCommandBufferStatusCompleted) sr_judged(b, now);
                b->searching--;
            }];
            [work commit];
        }
        [b->lock unlock];
        return follows;
    }
}

// Somewhere to draw. NULL if the graphics card is still busy with others.
static SRCanvas *sr_begin(SRBetween *b, uint64_t *number) {
    SRCanvas *to = nil;
    NSUInteger count = b->canvases.count, at = b->last;
    os_unfair_lock_lock(&b->quick);
    BOOL busy = b->drawing >= DRAWING;
    for (NSUInteger i = 0; !busy && !to && i < count; i++) {
        SRCanvas *canvas = b->canvases[at = (at + 1) % count];
        if (!canvas->busy && canvas != b->ready && canvas != b->shown &&
            !IOSurfaceIsInUse(canvas->surface)) to = canvas;
    }
    os_unfair_lock_unlock(&b->quick);
    // A screenshot may need them for longer than the display does.
    if (!busy && !to && count < DRAWN_MOST && (to = sr_canvas(b, b->width, b->height))) {
        [b->canvases addObject:to];
        at = count;
    }
    if (!to) return nil;
    b->last = at;
    os_unfair_lock_lock(&b->quick);
    to->busy = YES;
    b->drawing++;
    *number = ++b->begun;
    os_unfair_lock_unlock(&b->quick);
    return to;
}

static void sr_finished(SRBetween *b, SRCanvas *canvas, uint64_t number, BOOL well) {
    os_unfair_lock_lock(&b->quick);
    canvas->busy = NO;
    b->drawing--;
    if (well && number > b->finished) {
        b->finished = number;
        if (number > b->stale) b->ready = canvas;
    }
    os_unfair_lock_unlock(&b->quick);
}

// Starts to draw the picture at `phase` between `number` and the one before it. Only so much
// of what `number` has changed is seen there as it says, 0 to 1; see `seen_at`. Returns 0 if
// there cannot be one, and 2 if those that are begun have to do for now.
int sr_between_draw(void *between, uint64_t number, float phase, float known) {
    @autoreleasepool {
        SRBetween *b = (__bridge SRBetween *)between;
        [b->lock lock];
        SRPicture *was = nil, *now = nil;
        for (int i = 0; b->width && i < KEPT; i++) {
            SRPicture *p = b->pictures[i];
            if (p->number != number || !p->follows) continue;
            now = p;
            was = b->pictures[(i + KEPT - 1) % KEPT];
        }
        if (!was || was->number + 1 != number) {
            [b->lock unlock];
            return 0;
        }
        uint64_t mine = 0;
        SRCanvas *to = sr_begin(b, &mine);
        if (!to) {
            [b->lock unlock];
            return 2;
        }
        id<MTLCommandBuffer> work = [b->queue commandBuffer];
        id<MTLComputeCommandEncoder> e =
            [work computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
        Moment moment = { phase, b->times, { b->width, b->height }, known };
        [e setBytes:&moment length:sizeof moment atIndex:0];
        [e setTexture:was->smaller[0] atIndex:0];
        [e setTexture:now->smaller[0] atIndex:1];
        [e setTexture:now->ways[0][0] atIndex:2];
        [e setTexture:now->ways[1][0] atIndex:3];
        [e setTexture:b->passing atIndex:4];
        [e setTexture:b->trust atIndex:5];
        [e setTexture:now->faster[0] atIndex:6];
        [e setTexture:now->faster[1] atIndex:7];
        [e setTexture:now->nearer atIndex:8];
        [e setBuffer:now->judged offset:0 atIndex:1];
        sr_all(e, b->pass, b->passing);
        sr_then(e);
        [e setTexture:b->passing atIndex:0];
        [e setTexture:b->trust atIndex:1];
        [e setTexture:b->fields atIndex:2];
        sr_all(e, b->gather, b->fields);
        sr_then(e);
        [e setTexture:now->ways[0][0] atIndex:2];
        [e setTexture:b->calmed atIndex:4];
        [e setTexture:b->fields atIndex:5];
        [e setTexture:now->nearer atIndex:6];
        sr_all(e, b->calm, b->calmed);
        sr_then(e);
        for (int plane = 0; plane < 2; plane++) {
            [e setTexture:was->planes[plane] atIndex:2 * plane];
            [e setTexture:now->planes[plane] atIndex:2 * plane + 1];
            [e setTexture:to->planes[plane] atIndex:6 + plane];
        }
        [e setTexture:b->calmed atIndex:4];
        [e setTexture:now->front atIndex:5];
        [e setTexture:now->nearer atIndex:8];
        // Four pixels at a time.
        sr_all(e, b->draw, to->planes[1]);
        [e endEncoding];
        dispatch_semaphore_t done = b->done = dispatch_semaphore_create(0);
        uint64_t begun = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        [work addCompletedHandler:^(id<MTLCommandBuffer> w) {
            sr_took(w, &b->draw_ns);
            b->lasted_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - begun;
            BOOL well = w.status == MTLCommandBufferStatusCompleted;
            sr_finished(b, to, mine, well);
            if (well) dispatch_semaphore_signal(done);
        }];
        [work commit];
        [b->lock unlock];
        return 1;
    }
}

// What was begun last. If that is not done within `wait` seconds, what is done and was not
// asked for yet: `older` says how many were begun after it. Or NULL. It stays as it is at
// least until this is called again, and while it is on screen.
void *sr_between_drawn(void *between, double wait, int *older) {
    SRBetween *b = (__bridge SRBetween *)between;
    dispatch_time_t until = dispatch_time(DISPATCH_TIME_NOW, (int64_t)(wait * 1e9));
    if (b->done && !dispatch_semaphore_wait(b->done, until)) b->done = nil;
    os_unfair_lock_lock(&b->quick);
    SRCanvas *ready = b->ready;
    if (ready) b->shown = ready;
    b->ready = nil;
    *older = (int)(b->begun - b->finished);
    os_unfair_lock_unlock(&b->quick);
    return ready ? ready->surface : NULL;
}

// Nothing that was begun so far is wanted any more.
void sr_between_stale(void *between) {
    SRBetween *b = (__bridge SRBetween *)between;
    os_unfair_lock_lock(&b->quick);
    b->stale = b->begun;
    b->ready = nil;
    os_unfair_lock_unlock(&b->quick);
}

// How long the graphics card last took for a picture of the stream and for one between.
// `lasted_ns` includes the time it had something else to do, and is 0 if it was asked for.
void sr_between_took(void *between, uint64_t *search_ns, uint64_t *draw_ns, uint64_t *lasted_ns) {
    SRBetween *b = (__bridge SRBetween *)between;
    *search_ns = b->search_ns;
    *draw_ns = b->draw_ns;
    *lasted_ns = atomic_exchange(&b->lasted_ns, 0);
}

// How fast things went since this was asked the last time, and how much faster or slower than
// from the picture before: sums of the squares, for so many pictures.
void sr_between_moved(void *between, float *speed, float *change, int *count) {
    SRBetween *b = (__bridge SRBetween *)between;
    os_unfair_lock_lock(&b->quick);
    *speed = b->speed;
    *change = b->change;
    *count = b->moved;
    b->speed = b->change = 0;
    b->moved = 0;
    os_unfair_lock_unlock(&b->quick);
}
