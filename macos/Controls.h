#import "Operator.h"
#import <AppKit/AppKit.h>

NSColor *ink(unsigned rgb);
NSTextField *label(NSString *text, CGFloat size, NSFontWeight weight,
                   NSColor *color);
NSButton *button(NSString *text, id owner, SEL action);
@interface JogButton : NSButton
@property(copy) void (^releaseMotion)(void);
@property(copy) BOOL (^renewMotion)(void);
- (void)endPress;
@end
BOOL currentGesture(NSWindow *window, NSTimeInterval epochShownAt);
NSDictionary *decode(char *json);
NSArray<NSString *> *inputModes(void);
NSPopUpButton *inputModeMenu(id target, SEL action);
@interface Surface : NSView
@end
@interface Preview : Surface
@property NSDictionary *state;
@property NSImage *image;
@property(copy) void (^pick)(double, double);
@property(copy) void (^painted)(void);
@end
@interface DevicePanel : NSObject
@property App *app;
- (void)showBluetooth:(NSWindow *)parent
                state:(NSDictionary *)state
                 send:(NSString * (^)(NSString *, NSString *))send;
- (void)refreshBluetooth:(NSDictionary *)state;
- (void)refreshVideo:(NSDictionary *)state;
- (void)showSonyNotice:(NSWindow *)parent accepted:(void (^)(void))accepted;
- (void)selectZoomSetup;
- (void)show:(NSWindow *)parent
       state:(NSDictionary *)state
       apply:(NSString * (^)(NSDictionary *))apply;
@end
