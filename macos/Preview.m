#import "Controls.h"
#import <QuartzCore/QuartzCore.h>

NSColor *ink(unsigned v) {
  return [NSColor colorWithSRGBRed:((v >> 16) & 255) / 255.0
                             green:((v >> 8) & 255) / 255.0
                              blue:(v & 255) / 255.0
                             alpha:1];
}
NSTextField *label(NSString *s, CGFloat size, NSFontWeight weight,
                   NSColor *color) {
  NSTextField *t = [NSTextField labelWithString:s];
  t.font = [NSFont systemFontOfSize:size weight:weight];
  t.textColor = color;
  t.lineBreakMode = NSLineBreakByTruncatingTail;
  t.usesSingleLineMode = YES;
  return t;
}
NSButton *button(NSString *s, id owner, SEL action) {
  NSButton *b = [NSButton buttonWithTitle:s target:owner action:action];
  b.bezelStyle = NSBezelStyleRounded;
  return b;
}
@implementation JogButton {
  NSTimer *_renewTimer;
  BOOL _pressed;
  NSTimeInterval _lastPulse;
}
- (void)mouseDown:(NSEvent *)event {
  if (!self.enabled || _pressed) return;
  _pressed = YES;
  [self highlight:YES];
  _lastPulse = event.timestamp;
  [self sendAction:self.action to:self.target];
  if (!_pressed || !self.renewMotion) return;
  __weak JogButton *weak = self;
  _renewTimer = [NSTimer timerWithTimeInterval:0.05 repeats:YES block:^(NSTimer *timer) {
    (void)timer;
    [weak renewPress];
  }];
  [[NSRunLoop mainRunLoop] addTimer:_renewTimer forMode:NSRunLoopCommonModes];
}
- (void)renewPress {
  NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
  NSPoint p = [self convertPoint:self.window.mouseLocationOutsideOfEventStream fromView:nil];
  if (now - _lastPulse >= 0.1 || !(NSEvent.pressedMouseButtons & 1) ||
      !self.enabled || !self.window.isKeyWindow || !NSApp.active ||
      !NSPointInRect(p, self.bounds) || !self.renewMotion()) {
    [self endPress];
    return;
  }
  _lastPulse = now;
}
- (void)mouseDragged:(NSEvent *)event {
  if (!NSPointInRect([self convertPoint:event.locationInWindow fromView:nil], self.bounds))
    [self endPress];
}
- (void)mouseUp:(NSEvent *)event { [self endPress]; }
- (void)endPress {
  if (!_pressed) return;
  _pressed = NO;
  [_renewTimer invalidate];
  _renewTimer = nil;
  [self highlight:NO];
  if (self.releaseMotion) self.releaseMotion();
}
@end
BOOL currentGesture(NSWindow *window, NSTimeInterval epochShownAt) {
  if (!window.isKeyWindow || !NSApp.isActive) return NO;
  NSEvent *event = NSApp.currentEvent;
  if (event.type == NSEventTypeKeyDown || event.type == NSEventTypeKeyUp ||
      event.type == NSEventTypeLeftMouseDown || event.type == NSEventTypeLeftMouseUp) {
    return event.timestamp >= epochShownAt &&
      NSProcessInfo.processInfo.systemUptime - event.timestamp < 0.18 &&
      !(event.type == NSEventTypeKeyDown && event.isARepeat);
  }
  return YES;
}
NSDictionary *decode(char *s) {
  if (!s)
    return @{};
  NSData *d = [[NSString stringWithUTF8String:s]
      dataUsingEncoding:NSUTF8StringEncoding];
  ptz_free(s);
  return [NSJSONSerialization JSONObjectWithData:d options:0 error:nil] ?: @{};
}
@implementation Surface
- (BOOL)isFlipped {
  return YES;
}
@end

static void fill(NSRect r, NSColor *c) {
  [c setFill];
  NSRectFill(r);
}
static void rounded(NSRect r, CGFloat radius, NSColor *c) {
  [c setFill];
  [[NSBezierPath bezierPathWithRoundedRect:r xRadius:radius
                                   yRadius:radius] fill];
}
static void ellipse(NSRect r, NSColor *c) {
  [c setFill];
  [[NSBezierPath bezierPathWithOvalInRect:r] fill];
}
static void stroke(NSPoint a, NSPoint b, NSColor *c, CGFloat width) {
  NSBezierPath *p = [NSBezierPath bezierPath];
  [p moveToPoint:a];
  [p lineToPoint:b];
  p.lineWidth = width;
  p.lineCapStyle = NSLineCapStyleRound;
  [c setStroke];
  [p stroke];
}
static void caption(NSString *text, NSPoint at, CGFloat size, NSColor *color) {
  [text drawAtPoint:at
      withAttributes:@{
        NSFontAttributeName :
            [NSFont monospacedSystemFontOfSize:size weight:NSFontWeightMedium],
        NSForegroundColorAttributeName : color
      }];
}
@implementation Preview {
  NSRect _paintedRect;
}
- (NSRect)picture {
  NSDictionary *v = _state[@"viewport"];
  double w = _image ? _image.size.width : 960,
         h = _image ? _image.size.height : 540;
  CGFloat aspect = w * [v[@"w"] doubleValue] / (h * [v[@"h"] doubleValue]);
  if (!isfinite(aspect) || aspect <= 0)
    aspect = 16. / 9;
  NSRect b = NSInsetRect(self.bounds, 1, 1);
  CGFloat width = MIN(b.size.width, b.size.height * aspect),
          height = width / aspect;
  return NSMakeRect(NSMidX(b) - width / 2, NSMidY(b) - height / 2, width,
                    height);
}
- (void)mouseDown:(NSEvent *)event {
  NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
  NSRect r = _paintedRect;
  if (NSPointInRect(p, r) && self.pick)
    self.pick((p.x - r.origin.x) / r.size.width,
              (p.y - r.origin.y) / r.size.height);
}
- (void)figure:(NSDictionary *)p {
  CGFloat x = [p[@"x"] doubleValue] * 960, y = [p[@"head"] doubleValue] * 540,
          k = [p[@"size"] doubleValue];
  BOOL teal = [p[@"teal"] boolValue];
  NSColor *shirt = ink(teal ? 0x287e84 : 0x9b644d),
          *shadow = ink(teal ? 0x1f5d66 : 0x785242),
          *skin = ink(teal ? 0xc69578 : 0xd1a58e);
  // 960 × 540 reference pose used by the rehearsal framer. Draw in body
  // coordinates so clothing and joints scale around the same head anchor.
  [NSGraphicsContext saveGraphicsState];
  NSAffineTransform *body = [NSAffineTransform transform];
  [body translateXBy:x yBy:y];
  [body scaleBy:k];
  [body concat];
  NSColor *denim = ink(0x354553), *seam = ink(0x52616b);
  rounded(NSMakeRect(-46, 221, 92, 59), 14, denim);
  for (int side = -1; side <= 1; side += 2) {
    stroke(NSMakePoint(side * 23, 263), NSMakePoint(side * 28, 345), denim, 37);
    stroke(NSMakePoint(side * 28, 345), NSMakePoint(side * 30, 433), denim, 30);
    stroke(NSMakePoint(side * 36, 342), NSMakePoint(side * 23, 347), seam, 2);
    rounded(NSMakeRect(side * 31 - 20, 433, 40, 17), 7, ink(0x202831));
    rounded(NSMakeRect(side * 31 - 20, 446, 40, 4), 2, ink(0x9fa9a8));
  }
  rounded(NSMakeRect(-54, 84, 108, 146), 17, shirt);
  rounded(NSMakeRect(-47, 224, 94, 9), 3, ink(0x252d32));
  rounded(NSMakeRect(-7, 225, 14, 7), 2, ink(0x9da8a6));
  CGFloat hand = [p[@"hand"] boolValue] ? -30 : 245;
  stroke(NSMakePoint(-45, 102), NSMakePoint(-79, hand), shadow, 22);
  stroke(NSMakePoint(45, 102), NSMakePoint(70, 239), shadow, 22);
  ellipse(NSMakeRect(-90, hand - 5, 22, 26), skin);
  ellipse(NSMakeRect(60, 232, 21, 26), skin);
  rounded(NSMakeRect(12, 137, 22, 19), 3, shadow);
  stroke(NSMakePoint(13, 139), NSMakePoint(33, 139), shirt, 2);
  rounded(NSMakeRect(-15, 57, 30, 38), 9, skin);
  stroke(NSMakePoint(-16, 86), NSMakePoint(0, 99), shadow, 3);
  stroke(NSMakePoint(16, 86), NSMakePoint(0, 99), shadow, 3);
  ellipse(NSMakeRect(-29, 2, 58, 71), skin);
  rounded(NSMakeRect(-30, 0, 60, 23), 10, ink(teal ? 0x293135 : 0x4b3c34));
  [NSGraphicsContext restoreGraphicsState];
}
- (void)drawGoal:(NSNumber *)goal inPicture:(NSRect)r {
  if (![goal isKindOfClass:NSNumber.class])
    return;
  CGFloat guide = r.origin.y + goal.doubleValue * r.size.height;
  NSBezierPath *line = [NSBezierPath bezierPath];
  CGFloat dash[] = {5, 5};
  [line setLineDash:dash count:2 phase:0];
  [line moveToPoint:NSMakePoint(r.origin.x, guide)];
  [line lineToPoint:NSMakePoint(NSMaxX(r), guide)];
  [ink(0xa9d8ce) setStroke];
  [line stroke];
  caption([NSString stringWithFormat:@"목표 %.1f%%", goal.doubleValue * 100],
          NSMakePoint(r.origin.x + 9, MAX(r.origin.y + 2, guide - 16)), 10,
          ink(0xe0f2e8));
}
- (void)drawRect:(NSRect)dirty {
  fill(self.bounds, ink(0x0a0e12));
  NSRect r = self.picture;
  NSDictionary *d = _state;
  BOOL live = [d[@"active"] isKindOfClass:NSString.class];
  _paintedRect = live ? r : NSZeroRect;
  if (self.painted)
    self.painted();
  if (!live) {
    NSString *s = @"입력 신호 대기";
    caption(s, NSMakePoint(NSMidX(self.bounds) - 48, NSMidY(self.bounds) - 8),
            14, ink(0xaebbc2));
    return;
  }
  [NSGraphicsContext saveGraphicsState];
  NSRectClip(r);
  NSDictionary *v = d[@"viewport"];
  CGFloat cw = [v[@"w"] doubleValue], ch = [v[@"h"] doubleValue];
  CGFloat fullW = r.size.width / cw, fullH = r.size.height / ch;
  NSAffineTransform *t = [NSAffineTransform transform];
  [t translateXBy:r.origin.x yBy:r.origin.y];
  if ([v[@"mirror"] boolValue]) {
    [t translateXBy:r.size.width yBy:0];
    [t scaleXBy:-1 yBy:1];
  }
  [t translateXBy:-[v[@"x"] doubleValue] * fullW
              yBy:-[v[@"y"] doubleValue] * fullH];
  [t scaleXBy:fullW / 960 yBy:fullH / 540];
  [t concat];
  if (_image) {
    [_image drawInRect:NSMakeRect(0, 0, 960, 540)
              fromRect:NSZeroRect
             operation:NSCompositingOperationCopy
              fraction:1
        respectFlipped:YES
                 hints:nil];
  } else if ([d[@"figures"] isKindOfClass:NSArray.class]) {
    NSGradient *bg = [[NSGradient alloc] initWithStartingColor:ink(0x475159)
                                                   endingColor:ink(0x25323c)];
    [bg drawInRect:NSMakeRect(0, 0, 960, 540) angle:92];
    for (int i = 0; i < 9; i++)
      fill(NSMakeRect(i * 125 - 25, 0, 4, 405), ink(0x3b464e));
    fill(NSMakeRect(0, 395, 960, 145), ink(0x39444a));
    for (int i = 0; i < 5; i++)
      stroke(NSMakePoint(i * 240 - 100, 540), NSMakePoint(i * 140 + 190, 396),
             ink(0x445054), 1);
    for (NSDictionary *p in d[@"figures"])
      [self figure:p];
  }
  [NSGraphicsContext restoreGraphicsState];
  [NSGraphicsContext saveGraphicsState];
  NSRectClip(r);
  [self drawGoal:d[@"goal"] inPicture:r];
  for (NSDictionary *b in d[@"boxes"]) {
    NSArray *a = b[@"bounds"];
    BOOL selected = [b[@"selected"] boolValue];
    NSColor *c =
        selected ? ink(0x6ef0c9) : [ink(0xe9eeef) colorWithAlphaComponent:0.67];
    NSRect box =
        NSMakeRect(r.origin.x + [a[0] doubleValue] * r.size.width,
                   r.origin.y + [a[1] doubleValue] * r.size.height,
                   ([a[2] doubleValue] - [a[0] doubleValue]) * r.size.width,
                   ([a[3] doubleValue] - [a[1] doubleValue]) * r.size.height);
    for (int i = 0; i < 4; i++) {
      CGFloat dx = (i & 1) ? -1 : 1, dy = (i & 2) ? -1 : 1;
      NSPoint o = NSMakePoint(dx > 0 ? NSMinX(box) : NSMaxX(box),
                              dy > 0 ? NSMinY(box) : NSMaxY(box));
      stroke(o, NSMakePoint(o.x + dx * 11, o.y), c, 2);
      stroke(o, NSMakePoint(o.x, o.y + dy * 11), c, 2);
    }
    if (selected) {
      rounded(NSMakeRect(NSMinX(box), NSMinY(box) - 19, 54, 18), 3, c);
      caption(@"선택 대상", NSMakePoint(NSMinX(box) + 5, NSMinY(box) - 18), 10,
              ink(0x123d34));
    }
  }
  [NSGraphicsContext restoreGraphicsState];
}
@end
