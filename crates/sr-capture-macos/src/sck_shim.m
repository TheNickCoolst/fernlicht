// Minimal ScreenCaptureKit bridge: one display, NV12 IOSurfaces to a C callback.
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

// surface == NULL means the stream stopped with an error.
typedef void (*sr_frame_cb)(void *ctx, IOSurfaceRef surface, uint32_t width, uint32_t height,
                            uint64_t pts_us);

@interface SRCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic) sr_frame_cb cb;
@property(nonatomic) void *ctx;
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic, strong) dispatch_queue_t queue;
@end

@implementation SRCapture
- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sample
                   ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    CFArrayRef list = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    if (!list || CFArrayGetCount(list) == 0) return;
    NSDictionary *info = (__bridge NSDictionary *)CFArrayGetValueAtIndex(list, 0);
    NSNumber *status = info[SCStreamFrameInfoStatus];
    // Idle frames carry no new pixels: static screen means no output.
    if (status.integerValue != SCFrameStatusComplete) return;
    CVPixelBufferRef pixels = CMSampleBufferGetImageBuffer(sample);
    if (!pixels) return;
    IOSurfaceRef surface = CVPixelBufferGetIOSurface(pixels);
    if (!surface) return;
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    double us = CMTimeGetSeconds(pts) * 1e6;
    self.cb(self.ctx, surface, (uint32_t)IOSurfaceGetWidth(surface),
            (uint32_t)IOSurfaceGetHeight(surface), us > 0 ? (uint64_t)us : 0);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    self.cb(self.ctx, NULL, 0, 0, 0);
}
@end

static void sr_set_error(char *out, size_t len, NSString *message) {
    if (out && len > 0) strlcpy(out, message.UTF8String ?: "unknown error", len);
}

static BOOL sr_wait(dispatch_semaphore_t sem) {
    return dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) == 0;
}

void *sr_sck_start(uint32_t display_id, uint32_t want_width, uint32_t want_height, uint32_t fps,
                   sr_frame_cb cb, void *ctx, char *err, size_t err_len) {
    @autoreleasepool {
        __block SCShareableContent *content = nil;
        __block NSString *failure = nil;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *c, NSError *e) {
            content = c;
            failure = e.localizedDescription;
            dispatch_semaphore_signal(sem);
        }];
        if (!sr_wait(sem) || !content) {
            sr_set_error(err, err_len, failure ?: @"timed out listing shareable content");
            return NULL;
        }
        uint32_t wanted = display_id ? display_id : CGMainDisplayID();
        SCDisplay *display = nil;
        for (SCDisplay *d in content.displays) {
            if (d.displayID == wanted) display = d;
        }
        if (!display) display = content.displays.firstObject;
        if (!display) {
            sr_set_error(err, err_len, @"no display available");
            return NULL;
        }

        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
        SCStreamConfiguration *config = [SCStreamConfiguration new];
        // Capture the framebuffer at its own size: any scaling inside
        // ScreenCaptureKit runs on the GPU and costs about four times as much
        // as the capture itself. The encoder scales instead.
        size_t width = display.width, height = display.height;
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display.displayID);
        if (mode) {
            width = CGDisplayModeGetPixelWidth(mode);
            height = CGDisplayModeGetPixelHeight(mode);
            CGDisplayModeRelease(mode);
        }
        config.width = width & ~(size_t)1;
        config.height = height & ~(size_t)1;
        // Exception without any resampling: a stream of exactly the native
        // width and the height rounded down to 16 rows is cropped to that.
        // VideoToolbox takes such frames directly, while an unaligned height
        // makes it copy every frame first.
        if (want_width == config.width && want_height == (config.height & ~(size_t)15) &&
            want_height != config.height) {
            config.sourceRect = CGRectMake(0, 0, display.width,
                                           (CGFloat)want_height * display.height / config.height);
            config.height = want_height;
        }
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        config.minimumFrameInterval = CMTimeMake(1, (int32_t)(fps ? fps : 60));
        config.queueDepth = 5;
        config.showsCursor = YES;

        SRCapture *capture = [SRCapture new];
        capture.cb = cb;
        capture.ctx = ctx;
        capture.queue = dispatch_queue_create("superremote.capture", DISPATCH_QUEUE_SERIAL);
        capture.stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:capture];
        NSError *error = nil;
        if (![capture.stream addStreamOutput:capture
                                        type:SCStreamOutputTypeScreen
                          sampleHandlerQueue:capture.queue
                                       error:&error]) {
            sr_set_error(err, err_len, error.localizedDescription);
            return NULL;
        }
        dispatch_semaphore_t started = dispatch_semaphore_create(0);
        failure = nil;
        [capture.stream startCaptureWithCompletionHandler:^(NSError *e) {
            failure = e.localizedDescription;
            dispatch_semaphore_signal(started);
        }];
        if (!sr_wait(started) || failure) {
            sr_set_error(err, err_len, failure ?: @"timed out starting capture");
            return NULL;
        }
        return (__bridge_retained void *)capture;
    }
}

void sr_sck_stop(void *handle) {
    @autoreleasepool {
        SRCapture *capture = (__bridge_transfer SRCapture *)handle;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [capture.stream stopCaptureWithCompletionHandler:^(__unused NSError *e) {
            dispatch_semaphore_signal(sem);
        }];
        sr_wait(sem);
        [capture.stream removeStreamOutput:capture type:SCStreamOutputTypeScreen error:nil];
        // Drain callbacks already queued so ctx can be freed by the caller.
        dispatch_sync(capture.queue, ^{});
    }
}
