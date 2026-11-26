#import "video.h"
#import <Vision/Vision.h>
#import <ImageIO/ImageIO.h>

int ap_jpeg(const uint8_t *data, size_t len, PixelSink sink, void *ctx, char *error) {
    @autoreleasepool {
        NSData *bytes = [NSData dataWithBytesNoCopy:(void *)data length:len freeWhenDone:NO];
        CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)bytes, NULL);
        if (!source) return ap_fail(error, @"Unreadable Sony JPEG");
        NSDictionary *props = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, 0, NULL));
        size_t w = [props[(id)kCGImagePropertyPixelWidth] unsignedIntegerValue];
        size_t h = [props[(id)kCGImagePropertyPixelHeight] unsignedIntegerValue];
        BOOL valid = w && h && w <= 8192 && h <= 8192 && w*h <= 16777216 &&
            CGImageSourceGetStatus(source) == kCGImageStatusComplete &&
            [(__bridge NSString *)CGImageSourceGetType(source) isEqualToString:@"public.jpeg"];
        CGImageRef image = valid ? CGImageSourceCreateImageAtIndex(source, 0, NULL) : NULL;
        CFRelease(source);
        if (!image) return ap_fail(error, @"Invalid Sony JPEG size or encoding");
        CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGContextRef bitmap = CGBitmapContextCreate(NULL, w, h, 8, w*4, space,
            kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little);
        CGColorSpaceRelease(space);
        if (bitmap) {
            CGContextDrawImage(bitmap, CGRectMake(0, 0, w, h), image);
            sink(ctx, CGBitmapContextGetData(bitmap), w, h, w*4, 0);
            CGContextRelease(bitmap);
        }
        CGImageRelease(image);
        return bitmap ? 1 : ap_fail(error, @"BGRA conversion failed");
    }
}

int ap_detect(const uint8_t *bgra, size_t w, size_t h, PoseSink sink, void *ctx, char *error) {
    @autoreleasepool {
        CVPixelBufferRef buffer = NULL;
        if (CVPixelBufferCreateWithBytes(NULL,w,h,kCVPixelFormatType_32BGRA,(void *)bgra,
                w*4,NULL,NULL,NULL,&buffer) != kCVReturnSuccess)
            return ap_fail(error, @"Vision input buffer creation failed");
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCVPixelBuffer:buffer options:@{}];
        CVPixelBufferRelease(buffer);
        VNDetectHumanBodyPoseRequest *pose = [VNDetectHumanBodyPoseRequest new];
        NSError *err = nil;
        if (![handler performRequests:@[pose] error:&err])
            return ap_fail(error, err.localizedDescription ?: @"Vision body pose request failed");
        if (!pose.results.count) return 0;

        VNGeneratePersonSegmentationRequest *seg = [VNGeneratePersonSegmentationRequest new];
        seg.qualityLevel = VNGeneratePersonSegmentationRequestQualityLevelFast;
        seg.outputPixelFormat = kCVPixelFormatType_OneComponent8;
        CVPixelBufferRef mask = NULL;
        if ([handler performRequests:@[seg] error:NULL]) mask = CVPixelBufferRetain(seg.results.firstObject.pixelBuffer);
        if (mask && CVPixelBufferLockBaseAddress(mask,kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
            CVPixelBufferRelease(mask); mask = NULL;
        }
        VNHumanBodyPoseObservationJointName names[JointCount] = {
            VNHumanBodyPoseObservationJointNameNose,VNHumanBodyPoseObservationJointNameLeftEye,
            VNHumanBodyPoseObservationJointNameRightEye,VNHumanBodyPoseObservationJointNameLeftEar,
            VNHumanBodyPoseObservationJointNameRightEar,VNHumanBodyPoseObservationJointNameLeftShoulder,
            VNHumanBodyPoseObservationJointNameRightShoulder,VNHumanBodyPoseObservationJointNameLeftHip,
            VNHumanBodyPoseObservationJointNameRightHip,VNHumanBodyPoseObservationJointNameLeftKnee,
            VNHumanBodyPoseObservationJointNameRightKnee,VNHumanBodyPoseObservationJointNameLeftAnkle,
            VNHumanBodyPoseObservationJointNameRightAnkle,VNHumanBodyPoseObservationJointNameLeftElbow,
            VNHumanBodyPoseObservationJointNameLeftWrist,VNHumanBodyPoseObservationJointNameRightElbow,
            VNHumanBodyPoseObservationJointNameRightWrist
        };
        NSMutableData *batch=[NSMutableData dataWithLength:pose.results.count * JointCount * sizeof(Joint)];
        size_t count=0;
        for (VNHumanBodyPoseObservation *observation in pose.results) {
            Joint *joints=(Joint *)batch.mutableBytes + count++ * JointCount;
            for (size_t i = 0; i < JointCount; ++i) {
                VNRecognizedPoint *p = [observation recognizedPointForJointName:names[i] error:NULL];
                if (p) joints[i] = (Joint){p.location.x, 1.0-p.location.y, p.confidence};
            }
        }
        sink(ctx,batch.bytes,count,mask ? CVPixelBufferGetBaseAddress(mask) : NULL,
                mask ? CVPixelBufferGetWidth(mask) : 0,mask ? CVPixelBufferGetHeight(mask) : 0,
                mask ? CVPixelBufferGetBytesPerRow(mask) : 0);
        if (mask) {
            CVPixelBufferUnlockBaseAddress(mask,kCVPixelBufferLock_ReadOnly);
            CVPixelBufferRelease(mask);
        }
        return 0;
    }
}
