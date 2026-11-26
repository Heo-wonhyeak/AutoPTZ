#pragma once
#include <stdint.h>
#include <stddef.h>

// All callback pointers are borrowed only for the synchronous call.
typedef void (*DeviceSink)(void *, const char *, const char *);
typedef void (*PixelSink)(void *, const uint8_t *, size_t, size_t, size_t, double);
typedef struct { float x, y, confidence; } Joint;
enum { Nose, LeftEye, RightEye, LeftEar, RightEar, LeftShoulder, RightShoulder,
       LeftHip, RightHip, LeftKnee, RightKnee, LeftAnkle, RightAnkle,
       LeftElbow, LeftWrist, RightElbow, RightWrist, JointCount };
typedef void (*PoseSink)(void *, const Joint *, size_t, const uint8_t *, size_t, size_t, size_t);

// On failure, error receives a NUL-terminated message (512 bytes provided).
int ap_devices(DeviceSink, void *, char *error);
void *ap_open(const char *id, char *error);
int ap_poll(void *session, PixelSink, void *, char *error);
void ap_close(void *session);
int ap_jpeg(const uint8_t *data, size_t len, PixelSink, void *, char *error);
int ap_detect(const uint8_t *bgra, size_t w, size_t h, PoseSink, void *, char *error);

#ifdef __OBJC__
#import <Foundation/Foundation.h>
static inline int ap_fail(char *error, NSString *message) {
    snprintf(error, 512, "%s", message.UTF8String ?: "Apple video API error");
    return -1;
}
#endif
