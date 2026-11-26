// No device or AVCaptureDeviceInput is opened. Feed Core Media samples through
// the real delegate to exercise replacement, padding, PTS and no-data flags.
#import "../native/capture.m"
#include <assert.h>

static void deliver(APTCapture *capture, int pts, uint8_t value, bool noData) {
    CVPixelBufferRef pix = NULL;
    assert(CVPixelBufferCreate(NULL,11,8,kCVPixelFormatType_32BGRA,NULL,&pix)==kCVReturnSuccess);
    assert(CVPixelBufferLockBaseAddress(pix,0)==kCVReturnSuccess);
    memset(CVPixelBufferGetBaseAddress(pix),value,CVPixelBufferGetBytesPerRow(pix)*8);
    CVPixelBufferUnlockBaseAddress(pix,0);
    CMVideoFormatDescriptionRef format = NULL;
    assert(CMVideoFormatDescriptionCreateForImageBuffer(NULL,pix,&format)==noErr);
    CMSampleBufferRef sample = NULL;
    CMSampleTimingInfo timing = {CMTimeMake(1,30),CMTimeMake(pts,30),kCMTimeInvalid};
    assert(CMSampleBufferCreateReadyWithImageBuffer(NULL,pix,format,&timing,&sample)==noErr);
    CMIOSampleBufferSetDiscontinuityFlags(NULL,sample,noData ? kCMIOSampleBufferDiscontinuityFlag_NoDataMarker : 0);
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wnonnull" // delegate uses only the sample in this device-free test
    [capture captureOutput:nil didOutputSampleBuffer:sample fromConnection:nil];
#pragma clang diagnostic pop
    CFRelease(sample); CFRelease(format); CVPixelBufferRelease(pix);
}
static void pixel(void *state,const uint8_t *data,size_t w,size_t h,size_t stride,double age) {
    assert(w==11 && h==8 && stride>=44 && age>=0);
    *(uint8_t *)state=data[7*stride+40];
}
int main(void) {
    @autoreleasepool {
        APTCapture *capture=[APTCapture new];
        capture.queue=dispatch_queue_create("test.samples",DISPATCH_QUEUE_SERIAL);
        char error[512]={0}; uint8_t value=0;
        deliver(capture,1,21,false); deliver(capture,2,42,false); deliver(capture,2,90,false);
        assert(take_sample(capture,pixel,&value,error)==1 && value==42);
        assert(take_sample(capture,pixel,&value,error)==0);
        deliver(capture,1,70,false);
        assert(take_sample(capture,pixel,&value,error)==0);
        deliver(capture,3,42,false); // static content with advancing PTS is valid
        assert(take_sample(capture,pixel,&value,error)==1 && value==42);
        deliver(capture,4,81,false);
        capture->receivedContinuous-=1000000000ULL; // simulate suspend between callback and dequeue
        assert(take_sample(capture,pixel,&value,error)==-1 && strstr(error,"system sleep"));
        assert(take_sample(capture,pixel,&value,error)==0);
        deliver(capture,5,0,true);
        assert(take_sample(capture,pixel,&value,error)==-1 && strlen(error)>0);
        __weak APTCapture *weak=capture;
        void *handle=(__bridge_retained void *)capture;
        capture=nil;
        ap_close(handle);
        assert(weak==nil);
        puts("PASS: newest BGRA sample, PTS, static content, pre-sleep sample discarded, no-data marker, delegate teardown");
    }
    return 0;
}
