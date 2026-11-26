#import "video.h"
#import <AVFoundation/AVFoundation.h>
#import <CoreMediaIO/CMIOSampleBuffer.h>
#import <time.h>

@interface APTCapture : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate> {
@public CVPixelBufferRef latest;
    uint64_t received, receivedContinuous;
    CMTime lastPTS;
    NSString *failure;
}
@property(nonatomic,strong) AVCaptureSession *session;
@property(nonatomic,strong) AVCaptureDevice *device;
@property(nonatomic,strong) AVCaptureVideoDataOutput *output;
@property(nonatomic,strong) dispatch_queue_t queue;
@end

@implementation APTCapture
- (void)runtimeError:(NSNotification *)note {
    NSError *error = note.userInfo[AVCaptureSessionErrorKey];
    @synchronized (self) { failure = error.localizedDescription ?: @"AVCaptureSession interrupted"; }
}
- (void)captureOutput:(AVCaptureOutput *)output didOutputSampleBuffer:(CMSampleBufferRef)sample fromConnection:(AVCaptureConnection *)connection {
    @autoreleasepool {
        uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        uint64_t continuous = clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
        CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        @synchronized (self) {
            if (!image || !CMSampleBufferDataIsReady(sample) ||
                (CMIOSampleBufferGetDiscontinuityFlags(sample) & kCMIOSampleBufferDiscontinuityFlag_NoDataMarker) ||
                [(__bridge NSNumber *)CMGetAttachment(sample, kCMSampleBufferAttachmentKey_EmptyMedia, NULL) boolValue]) {
                failure = @"AVFoundation empty video sample";
                return;
            }
            if (CMTIME_IS_NUMERIC(pts) && CMTIME_IS_NUMERIC(lastPTS) && CMTimeCompare(pts, lastPTS) <= 0)
                return;
            lastPTS = pts;
            if (latest) CVPixelBufferRelease(latest);
            latest = CVPixelBufferRetain(image);
            received = now;
            receivedContinuous = continuous;
        }
    }
}
- (void)dealloc {
    [[NSNotificationCenter defaultCenter] removeObserver:self];
    if (latest) CVPixelBufferRelease(latest);
}
@end

int ap_devices(DeviceSink sink, void *ctx, char *error) {
    @autoreleasepool {
        AVCaptureDeviceType external;
        if (@available(macOS 14.0, *)) external = AVCaptureDeviceTypeExternal;
        else external = AVCaptureDeviceTypeExternalUnknown;
        AVCaptureDeviceDiscoverySession *discovery = [AVCaptureDeviceDiscoverySession
            discoverySessionWithDeviceTypes:@[external, AVCaptureDeviceTypeBuiltInWideAngleCamera]
            mediaType:AVMediaTypeVideo position:AVCaptureDevicePositionUnspecified];
        if (!discovery) return ap_fail(error, @"AVFoundation discovery unavailable");
        for (AVCaptureDevice *dev in discovery.devices)
            sink(ctx, dev.uniqueID.UTF8String, dev.localizedName.UTF8String);
        return 0;
    }
}

void *ap_open(const char *uniqueID, char *error) {
    @autoreleasepool {
        AVCaptureDevice *dev = [AVCaptureDevice deviceWithUniqueID:[NSString stringWithUTF8String:uniqueID]];
        if (!dev || ![dev hasMediaType:AVMediaTypeVideo]) {
            ap_fail(error, @"Selected AVFoundation video device is unavailable"); return NULL;
        }
        AVAuthorizationStatus auth = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
        if (auth != AVAuthorizationStatusAuthorized) {
            if (auth == AVAuthorizationStatusNotDetermined &&
                [[NSBundle mainBundle] objectForInfoDictionaryKey:@"NSCameraUsageDescription"]) {
                [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL granted) {}];
            }
            ap_fail(error, @"Camera permission required (NSCameraUsageDescription / System Settings)");
            return NULL;
        }
        NSError *err = nil;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:dev error:&err];
        APTCapture *capture = [APTCapture new];
        capture.device = dev;
        capture.session = [AVCaptureSession new];
        capture.output = [AVCaptureVideoDataOutput new];
        capture.output.alwaysDiscardsLateVideoFrames = YES;
        capture.queue = dispatch_queue_create("autoptz.sdi.samples", DISPATCH_QUEUE_SERIAL);
        if (!input || ![capture.session canAddInput:input]) {
            ap_fail(error, err.localizedDescription ?: @"AVFoundation cannot add selected input"); return NULL;
        }
        [capture.session addInput:input];
        if (![capture.session canAddOutput:capture.output]) {
            ap_fail(error, @"AVFoundation cannot add BGRA output"); return NULL;
        }
        [capture.session addOutput:capture.output];
        if (![capture.output.availableVideoCVPixelFormatTypes containsObject:@(kCVPixelFormatType_32BGRA)]) {
            ap_fail(error, @"Selected capture format cannot deliver BGRA frames"); return NULL;
        }
        @try {
            capture.output.videoSettings = @{(id)kCVPixelBufferPixelFormatTypeKey:@(kCVPixelFormatType_32BGRA)};
        } @catch (NSException *exception) {
            ap_fail(error, exception.reason ?: @"AVFoundation rejected BGRA output"); return NULL;
        }
        [capture.output setSampleBufferDelegate:capture queue:capture.queue];
        [[NSNotificationCenter defaultCenter] addObserver:capture selector:@selector(runtimeError:)
            name:AVCaptureSessionRuntimeErrorNotification object:capture.session];
        [capture.session startRunning];
        return (__bridge_retained void *)capture;
    }
}

static int take_sample(APTCapture *c, PixelSink sink, void *ctx, char *error) {
    CVPixelBufferRef image;
    uint64_t at,continuousAt;
    @synchronized (c) {
        if (c->failure) return ap_fail(error, c->failure);
        image = c->latest;
        c->latest = NULL;
        at = c->received;
        continuousAt=c->receivedContinuous;
    }
    if (!image) return 0;
    uint64_t continuousElapsed=clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW)-continuousAt;
    uint64_t elapsed=clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-at;
    // Uptime agrees with Rust Instant. Check the sleep-inclusive clock
    // separately so that a buffered pre-sleep sample cannot look new.
    if (continuousElapsed>elapsed+50000000ULL) {
        CVPixelBufferRelease(image);
        return ap_fail(error, @"Stale capture sample from before system sleep");
    }
    int result = -1;
    if (CVPixelBufferGetPixelFormatType(image) == kCVPixelFormatType_32BGRA &&
        CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess) {
        double age = (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - at) / 1.0e9;
        sink(ctx, CVPixelBufferGetBaseAddress(image), CVPixelBufferGetWidth(image),
             CVPixelBufferGetHeight(image), CVPixelBufferGetBytesPerRow(image), age);
        CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
        result = 1;
    } else ap_fail(error, @"Invalid AVFoundation BGRA buffer");
    CVPixelBufferRelease(image);
    return result;
}

int ap_poll(void *handle, PixelSink sink, void *ctx, char *error) {
    @autoreleasepool {
        APTCapture *c = (__bridge APTCapture *)handle;
        if (!c.device.connected || c.device.suspended || !c.session.running)
            return ap_fail(error, @"AVFoundation device disconnected, suspended or session stopped");
        return take_sample(c,sink,ctx,error);
    }
}

void ap_close(void *handle) {
    @autoreleasepool {
        APTCapture *c = (__bridge_transfer APTCapture *)handle;
        [c.output setSampleBufferDelegate:nil queue:NULL];
        [c.session stopRunning];
        dispatch_sync(c.queue, ^{});
    }
}
