#import "Controls.h"
#import <QuartzCore/QuartzCore.h>

static id safe(id v, id fallback) {
  return (!v || v == NSNull.null) ? fallback : v;
}
NSArray<NSString *> *inputModes(void) { return @[ @"Wifi", @"Auto", @"Sdi" ]; }
static NSArray *shots(void) { return @[@"Current", @"Full", @"Knee", @"Waist", @"Bust"]; }
static NSArray *jogActions(void) {
  return @[@"pan_left", @"pan_right", @"tilt_up", @"tilt_down", @"zoom_out", @"zoom_in"];
}
static NSArray *scenes(void) {
  return @[
    @"Still", @"Walk", @"Hand", @"Cross", @"Hidden", @"Distance", @"Telephoto",
    @"Telephoto150", @"Telephoto300", @"Offscreen"
  ];
}
static void place(NSView *v, CGFloat x, CGFloat y, CGFloat w, CGFloat h) {
  v.frame = NSMakeRect(x, y, w, h);
}
static Surface *card(void) {
  Surface *v = [Surface new];
  v.wantsLayer = YES;
  v.layer.backgroundColor = ink(0x20282f).CGColor;
  v.layer.cornerRadius = 10;
  return v;
}
static NSPopUpButton *popup(NSArray *items, id target, SEL action,
                            NSString *name) {
  NSPopUpButton *p = [[NSPopUpButton alloc] initWithFrame:NSZeroRect
                                                pullsDown:NO];
  [p addItemsWithTitles:items];
  p.target = target;
  p.action = action;
  p.accessibilityLabel = name;
  return p;
}
NSPopUpButton *inputModeMenu(id target, SEL action) {
  return popup(@[@"Sony Wi-Fi 전용", @"Wi-Fi 우선 + 유선 자동 대체", @"유선 캡처 전용"],
               target, action, @"분석 입력");
}
@interface Operator : NSObject <NSApplicationDelegate, NSWindowDelegate>
@property App *app;
#ifdef AUTOPTZ_BLE_FIXTURE
@property BOOL hiddenFixture;
- (BOOL)checkFixtureControls;
#endif
@end
@implementation Operator {
  NSWindow *_window;
  Surface *_root, *_monitor, *_side, *_inputs;
  NSScrollView *_sideScroll;
  Preview *_preview;
  DevicePanel *_panel;
  NSTimer *_timer;
  id _activity;
  const View *_snapshot, *_paintedView;
  NSDictionary *_state;
  NSString *_imageKey, *_toast;
  NSDate *_toastUntil;
  NSTextField *_title, *_subtitle, *_monitorTitle, *_feed, *_frame, *_target,
      *_reason, *_sourceTitle, *_wifi, *_sdi, *_control, *_motion, *_simTitle,
      *_modeLabel, *_shotLabel, *_lens, *_asideTitle, *_zoomState, *_sonyId,
      *_sdiId, *_headTitle, *_headReading, *_sizeReading, *_narrow, *_wide, *_jogHint;
  NSSlider *_headroom;
  NSButton *_settings, *_start, *_stop, *_manual, *_wifiReturn, *_reconnect,
      *_wifiFault, *_sdiFault, *_linkFault, *_zoomFault, *_verifyZoom, *_auth,
      *_videoRestart;
  NSArray<JogButton *> *_jogs;
  NSNumber *_pressEpoch;
  NSPopUpButton *_env, *_mode, *_shot, *_scene, *_headMode;
  NSTimeInterval _epochShownAt;
}
- (void)applicationDidFinishLaunching:(NSNotification *)n {
  NSApp.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
  NSMenu *bar = [NSMenu new];
  NSMenuItem *item = [bar addItemWithTitle:@"" action:nil keyEquivalent:@""];
  NSMenu *menu = [[NSMenu alloc] initWithTitle:@"Auto PTZ"];
  [menu addItemWithTitle:@"장비 및 구도 설정…"
                  action:@selector(settings:)
           keyEquivalent:@","]
      .target = self;
  [menu addItemWithTitle:@"긴급 정지"
                  action:@selector(stop:)
           keyEquivalent:@"."]
      .target = self;
  [menu addItem:[NSMenuItem separatorItem]];
  [menu addItemWithTitle:@"Auto PTZ 종료"
                  action:@selector(terminate:)
           keyEquivalent:@"q"];
  item.submenu = menu;
  NSApp.mainMenu = bar;
  _window = [[NSWindow alloc]
      initWithContentRect:NSMakeRect(0, 0, 1120, 716)
                styleMask:(NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                           NSWindowStyleMaskMiniaturizable |
                           NSWindowStyleMaskResizable)
                  backing:NSBackingStoreBuffered
                    defer:NO];
  _window.title = @"Auto PTZ · 발표자 자동 프레이밍";
  _window.contentMinSize = NSMakeSize(740, 492);
  _window.delegate = self;
  _root = [Surface new];
  _root.wantsLayer = YES;
  _root.layer.backgroundColor = ink(0x131a20).CGColor;
  _window.contentView = _root;
  NSColor *fg = ink(0xf0f4f5), *muted = ink(0xb1bfc5), *mint = ink(0x7ddfc0);
  _title = label(@"Auto PTZ", 27, NSFontWeightBold, fg);
  _subtitle = label(@"발표자 자동 프레이밍", 13, NSFontWeightMedium, muted);
  _env = popup(@[ @"리허설 · 모의 장비", @"실장비 · 현장 입력" ], self,
               @selector(environment:), @"운용 환경");
  _settings = button(@"장비 설정…", self, @selector(settings:));
  _monitor = card();
  _side = card();
  _sideScroll = [NSScrollView new];
  _sideScroll.hasVerticalScroller = YES;
  _sideScroll.autohidesScrollers = YES;
  _sideScroll.drawsBackground = NO;
  _sideScroll.documentView = _side;
  _inputs = card();
  for (NSView *v in
       @[ _title, _subtitle, _env, _settings, _monitor, _sideScroll, _inputs ])
    [_root addSubview:v];
  _monitorTitle = label(@"미리보기", 16, NSFontWeightSemibold, fg);
  _feed = label(@"", 12, NSFontWeightSemibold, mint);
  _frame = label(@"", 11, NSFontWeightRegular, muted);
  _frame.alignment = NSTextAlignmentRight;
  _preview = [Preview new];
  _preview.accessibilityElement = YES;
  _preview.accessibilityRole = NSAccessibilityImageRole;
  _preview.accessibilityLabel = @"발표자 선택 미리보기";
  __weak Operator *weak = self;
  _preview.pick = ^(double x, double y) {
    [weak send:@"pick" value:@"" x:x y:y];
  };
  _preview.painted = ^{
    Operator *owner = weak;
    if (owner) {
      ptz_retain(owner->_snapshot);
      ptz_release(owner->_paintedView);
      owner->_paintedView = owner->_snapshot;
    }
  };
  _reason = label(@"", 12, NSFontWeightMedium, fg);
  _jogHint = label(@"수동 PTZ", 13, NSFontWeightSemibold, fg);
  _stop = button(@"정지 ⎋", self, @selector(stop:));
  _stop.bezelColor = ink(0x934349);
  _stop.accessibilityLabel = @"긴급 정지";
  _stop.toolTip = @"수동 조작과 추적을 정지하고 발표자 지정을 해제합니다 (Esc).";
  NSMutableArray *jogs = [NSMutableArray new];
  for (NSString *s in @[@"◀ 팬", @"팬 ▶", @"▲ 틸트", @"▼ 틸트", @"− 광각", @"+ 망원"]) {
    JogButton *b = [JogButton buttonWithTitle:s target:self action:@selector(jog:)];
    b.tag = jogs.count;
    b.accessibilityLabel = @[@"팬 왼쪽", @"팬 오른쪽", @"틸트 위", @"틸트 아래", @"광각 줌 줄이기", @"망원 줌 늘리기"][b.tag];
    b.toolTip = [b.accessibilityLabel stringByAppendingString:@" · 누르고 있는 동안 움직이고 놓으면 정지합니다."];
    b.accessibilityHelp = @"키보드나 VoiceOver로 실행하면 유효 시간이 최대 0.1초인 이동 명령을 한 번 보냅니다. 버튼이 다시 활성화되면 다음 이동을 요청하세요.";
    NSString *action = jogActions()[b.tag];
    b.renewMotion = ^BOOL {
      Operator *owner = weak;
      if (!owner || ![owner->_pressEpoch isEqual:owner->_state[@"epoch"]]) return NO;
      return [owner send:action value:@"renew"] == nil;
    };
    b.releaseMotion = ^{ [weak send:@"end_manual" value:@""]; };
    [jogs addObject:b];
    [_monitor addSubview:b];
  }
  _jogs = [jogs copy];
  for (NSView *v in @[ _monitorTitle, _feed, _frame, _preview, _reason, _stop, _jogHint ])
    [_monitor addSubview:v];
  _sourceTitle = label(@"입력 및 제어 상태", 14, NSFontWeightSemibold, fg);
  _wifi = label(@"", 12, NSFontWeightRegular, muted);
  _sdi = label(@"", 12, NSFontWeightRegular, muted);
  _control = label(@"", 12, NSFontWeightRegular, muted);
  _wifiReturn = button(@"Wi-Fi로 복귀", self, @selector(wifi:));
  _reconnect = button(@"제어 재연결", self, @selector(reconnect:));
  for (NSView *v in
       @[ _sourceTitle, _wifi, _sdi, _control, _wifiReturn, _reconnect ])
    [_inputs addSubview:v];
  _asideTitle = label(@"프레이밍 제어", 17, NSFontWeightSemibold, fg);
  _target = label(@"", 12, NSFontWeightMedium, mint);
  _modeLabel = label(@"분석 입력", 12, NSFontWeightSemibold, muted);
  _mode = inputModeMenu(self, @selector(mode:));
  _shotLabel = label(@"샷 크기", 12, NSFontWeightSemibold, muted);
  _shot =
      popup(@[@"현재 구도 유지", @"풀샷 · 발끝", @"니샷 · 무릎", @"웨이스트샷 · 허리", @"바스트샷 · 가슴"],
            self, @selector(shot:), @"샷 크기");
  _headTitle = label(@"머리 위 여백", 12, NSFontWeightSemibold, muted);
  _headMode = popup(@[@"시작 여백 유지", @"고정 여백 (%)"], self,
                    @selector(headMode:), @"머리 위 여백 방식");
  _headReading = label(@"", 11, NSFontWeightMedium, fg);
  _sizeReading = label(@"", 11, NSFontWeightMedium, fg);
  _narrow = label(@"좁게", 11, NSFontWeightRegular, muted);
  _wide = label(@"넓게", 11, NSFontWeightRegular, muted);
  _wide.alignment = NSTextAlignmentRight;
  _headroom = [NSSlider sliderWithValue:8
                               minValue:3
                               maxValue:25
                                 target:self
                                 action:@selector(headroom:)];
  _headroom.continuous = YES;
  _headroom.accessibilityLabel = @"머리 위 여백 목표 (%)";
  _headroom.toolTip =
      @"발표자의 머리 위 여백을 화면 높이의 3~25%로 조절합니다.";
  _lens = label(@"", 12, NSFontWeightRegular, muted);
  _motion = label(@"", 12, NSFontWeightMedium, fg);
  _zoomState = [NSTextField wrappingLabelWithString:@""];
  _zoomState.font = [NSFont systemFontOfSize:12 weight:NSFontWeightMedium];
  _verifyZoom =
      button(@"렌즈 확인 · 줌 보류 해제", self, @selector(verifyZoom:));
  _start = button(@"추적 시작", self, @selector(start:));
  _start.bezelColor = ink(0x30846d);
  _manual = button(@"수동 전환", self, @selector(manual:));
  _simTitle = label(@"리허설 장면", 13, NSFontWeightSemibold, muted);
  _scene = popup(
      @[
        @"정지 발표자", @"좌우 보행", @"손 들기", @"두 사람 교차",
        @"발표자 가림", @"거리 변화", @"망원 85% · 여백 5.8%",
        @"망원 85% · 영상 지연 150ms", @"망원 85% · 영상 지연 300ms", @"화면 밖 · 오른쪽"
      ],
      self, @selector(scene:), @"모의 장면");
  _wifiFault = button(@"Wi-Fi 차단", self, @selector(fault:));
  _wifiFault.tag = 0;
  _sdiFault = button(@"SDI 차단", self, @selector(fault:));
  _sdiFault.tag = 1;
  _linkFault = button(@"제어선 단절", self, @selector(fault:));
  _linkFault.tag = 2;
  _zoomFault = button(@"줌 시간 초과", self, @selector(fault:));
  _zoomFault.tag = 3;
  _auth = button(@"Sony 카메라 인증…", self, @selector(authenticate:));
  _videoRestart = button(@"입력 다시 열기", self, @selector(restartVideo:));
  _sonyId = label(@"", 11, NSFontWeightRegular, muted);
  _sdiId = label(@"", 11, NSFontWeightRegular, muted);
  for (NSView *v in @[
         _auth,     _videoRestart, _sonyId,    _sdiId,      _asideTitle,
         _target,   _modeLabel,    _mode,      _shotLabel,  _shot,
         _lens,     _motion,       _zoomState, _verifyZoom, _start,
         _sizeReading, _manual,    _simTitle,  _scene,      _wifiFault,
         _sdiFault, _linkFault,    _zoomFault, _headTitle,  _headReading,
         _narrow,   _headroom,     _wide, _headMode
       ])
    [_side addSubview:v];
  _panel = [DevicePanel new];
  _panel.app = _app;
  [self layout];
  [self refresh];
  [_window center];
#ifdef AUTOPTZ_BLE_FIXTURE
  if (!self.hiddenFixture)
#endif
  {
    [_window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
  }
  NSNotificationCenter *nc = NSWorkspace.sharedWorkspace.notificationCenter;
  [nc addObserver:self
         selector:@selector(sleep:)
             name:NSWorkspaceWillSleepNotification
           object:nil];
  [nc addObserver:self
         selector:@selector(wake:)
             name:NSWorkspaceDidWakeNotification
           object:nil];
  _activity = [NSProcessInfo.processInfo
      beginActivityWithOptions:NSActivityUserInitiatedAllowingIdleSystemSleep
                        reason:@"창과 독립적인 영상 및 제어 갱신"];
  _timer = [NSTimer timerWithTimeInterval:0.06
                                  repeats:YES
                                    block:^(NSTimer *t) {
                                      (void)t;
                                      Operator *owner = weak;
                                      if (owner && !owner->_window.miniaturized)
                                        [owner refresh];
                                    }];
  [[NSRunLoop mainRunLoop] addTimer:_timer forMode:NSRunLoopCommonModes];
  [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskKeyDown
                                        handler:^NSEvent *(NSEvent *event) {
                                          if (event.keyCode == 53) {
                                            [weak stop:nil];
                                            return nil;
                                          }
                                          return event;
                                        }];
}
- (void)layout {
  CGFloat w = _root.bounds.size.width, h = _root.bounds.size.height,
          margin = w < 900 ? 10 : 16, side = w < 900 ? 266 : 302,
          gap = 10, left = w - 2 * margin - gap - side;
  place(_title, margin + 2, 8, 144, 36);
  place(_subtitle, margin + 144, 18, 190, 20);
  place(_env, w - 310, 12, 170, 32);
  place(_settings, w - 139, 12, 126, 32);
  CGFloat top = 56, summary = 102, mh = h - top - margin - summary - gap;
  place(_monitor, margin, top, left, mh);
  place(_inputs, margin, top + mh + gap, left, summary);
  place(_sideScroll, margin + left + gap, top, side, h - top - margin);
  side = _sideScroll.contentSize.width;
  place(_side, 0, 0, side, MAX(_sideScroll.contentSize.height, 561));
  place(_monitorTitle, 15, 12, 78, 23);
  place(_feed, 93, 15, left - 226, 18);
  place(_frame, left - 128, 15, 113, 18);
  place(_preview, 1, 41, left - 2, mh - 174);
  CGFloat pad = MIN(78, (left - 180) / 3), x = 12, y = mh - 114;
  place(_jogHint, 15, mh - 132, left - 30, 19);
  place(_jogs[2], x + pad, y, pad, 27);
  place(_jogs[0], x, y + 25, pad, 27);
  place(_stop, x + pad, y + 25, pad, 27);
  place(_jogs[1], x + 2 * pad, y + 25, pad, 27);
  place(_jogs[3], x + pad, y + 50, pad, 27);
  place(_jogs[4], x + 3 * pad + 10, y + 25, 72, 27);
  place(_jogs[5], x + 3 * pad + 83, y + 25, 72, 27);
  place(_reason, 15, mh - 31, left - 30, 20);
  place(_sourceTitle, 15, 7, left - 155, 19);
  place(_wifi, 15, 31, left - 155, 18);
  place(_sdi, 15, 52, left - 155, 18);
  place(_control, 15, 74, left - 155, 18);
  place(_wifiReturn, left - 130, 25, 116, 30);
  place(_reconnect, left - 130, 59, 116, 30);
  place(_asideTitle, 15, 14, 150, 25);
  place(_target, side - 129, 18, 114, 18);
  _target.alignment = NSTextAlignmentRight;
  place(_modeLabel, 16, 44, side - 32, 18);
  place(_mode, 13, 60, side - 26, 30);
  place(_shotLabel, 16, 99, 62, 18);
  place(_shot, 78, 92, side - 91, 30);
  place(_headTitle, 16, 127, 78, 18);
  place(_headMode, 91, 119, side - 104, 30);
  place(_narrow, 16, 150, 26, 18);
  place(_headroom, 46, 147, side - 92, 25);
  place(_wide, side - 42, 150, 26, 18);
  place(_headReading, 16, 176, side - 32, 18);
  place(_sizeReading, 16, 197, side - 32, 18);
  place(_lens, 16, 223, side - 30, 18);
  place(_motion, 16, 244, side - 30, 18);
  place(_zoomState, 16, 267, side - 30, 49);
  place(_start, 12, 321, side - 24, 34);
  place(_manual, 12, 356, side - 24, 32);
  place(_verifyZoom, 12, 389, side - 24, 28);
  place(_auth, 12, 426, side - 24, 30);
  place(_videoRestart, 12, 461, side - 24, 30);
  place(_sonyId, 16, 503, side - 32, 18);
  place(_sdiId, 16, 526, side - 32, 18);
  place(_simTitle, 16, 422, side - 32, 18);
  place(_scene, 13, 444, side - 26, 30);
  CGFloat half = (side - 24) / 2;
  place(_wifiFault, 12, 486, half, 30);
  place(_sdiFault, 12 + half, 486, half, 30);
  place(_linkFault, 12, 521, half, 30);
  place(_zoomFault, 12 + half, 521, half, 30);
}
- (void)windowDidResize:(NSNotification *)n {
  if (_linkFault)
    [self layout];
}
- (void)windowDidDeminiaturize:(NSNotification *)n {
  [self refresh];
}
- (void)windowDidResignKey:(NSNotification *)n {
  for (JogButton *b in _jogs) [b endPress];
  if (_timer) [self send:@"end_manual" value:@""];
}
- (BOOL)windowShouldClose:(NSWindow *)sender {
  [NSApp terminate:nil];
  return NO;
}
- (void)sleep:(id)n {
  [self send:@"sleep" value:@""];
}
- (void)wake:(id)n {
  [self send:@"wake" value:@""];
}
- (void)refreshJogControls:(NSDictionary *)d {
  BOOL canJog = [d[@"can_jog"] boolValue], canZoom = [d[@"can_zoom"] boolValue];
  for (JogButton *b in _jogs)
    b.enabled = b.tag < 4 ? canJog : canZoom;

  NSString *hint;
  if ([d[@"tracking"] boolValue]) {
    hint = @"자동 추적 중 · 구도를 다시 잡으려면 수동 전환";
  } else if (canJog && canZoom) {
    hint = @"수동 PTZ  ·  누르면 이동, 놓으면 정지";
  } else if (canJog) {
    NSString *reason = d[@"zoom_state"] ?: @"줌 위치 응답 대기";
    hint = [reason hasPrefix:@"팬·틸트만"] ? reason :
           [@"수동 팬·틸트 가능  ·  " stringByAppendingString:reason];
  } else if (![d[@"ready"] boolValue]) {
    hint = [d[@"ble"] isKindOfClass:NSDictionary.class] ?
        @"짐벌 연결 대기  ·  BLE 연결·시험에서 장치 확인" : @"수동 PTZ 대기  ·  제어 연결 확인";
  } else if (!safe(d[@"active"], nil)) {
    hint = @"수동 PTZ 대기  ·  영상 입력 확인";
  } else if ([d[@"ble"] isKindOfClass:NSDictionary.class] && ![d[@"ble"][@"verified"] boolValue]) {
    hint = @"팬·틸트 대기  ·  BLE 연결·시험에서 네 방향 확인";
  } else {
    hint = @"영상 안정 대기 중  ·  버튼이 켜지면 다시 누르세요";
  }
  _jogHint.stringValue = hint;
  _jogHint.toolTip = hint;
}
- (void)refresh {
  const View *next = ptz_view(_app);
  NSDictionary *d = decode(ptz_json(next));
  ptz_release(_snapshot);
  _snapshot = next;
  NSNumber *previousHeadroom = _state[@"settings"][@"headroom"];
  if (![_state[@"epoch"] isEqual:d[@"epoch"]])
    _epochShownAt = NSProcessInfo.processInfo.systemUptime;
  _state = d;
  [_panel refreshBluetooth:d];
  [_panel refreshVideo:d];
  NSDictionary *cfg = d[@"settings"];
  if (!cfg)
    return;
  BOOL sim = [cfg[@"rehearsal"] boolValue], ready = [d[@"ready"] boolValue],
       armed = [d[@"armed"] boolValue];
  BOOL bluetooth = [d[@"ble"] isKindOfClass:NSDictionary.class];
  NSString *active = safe(d[@"active"], @"대기");
  NSString *key = [NSString
      stringWithFormat:@"%@-%@-%@-%d", active, d[@"seq"], d[@"epoch"], sim];
  if (![_imageKey isEqual:key]) {
    _imageKey = key;
    uint32_t w = 0, h = 0;
    const uint8_t *pixels = ptz_pixels(next, &w, &h);
    NSImage *img = nil;
    if (pixels && w && h) {
      CFDataRef data = CFDataCreate(NULL, pixels, (CFIndex)w * h * 4);
      CGDataProviderRef provider = CGDataProviderCreateWithCFData(data);
      CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
      CGImageRef cg =
          CGImageCreate(w, h, 8, 32, w * 4, space,
                        kCGBitmapByteOrder32Little | kCGImageAlphaNoneSkipFirst,
                        provider, NULL, false, kCGRenderingIntentDefault);
      if (cg) {
        img = [[NSImage alloc] initWithCGImage:cg size:NSMakeSize(w, h)];
        CGImageRelease(cg);
      }
      CGColorSpaceRelease(space);
      CGDataProviderRelease(provider);
      CFRelease(data);
    }
    _preview.image = img;
  }
  _preview.state = d;
  [_preview setNeedsDisplay:YES];
  [_env selectItemAtIndex:sim ? 0 : 1];
  _env.enabled = ![d[@"force_sim"] boolValue];
  [_mode selectItemAtIndex:[inputModes() indexOfObject:cfg[@"mode"]]];
  [_shot selectItemAtIndex:[shots() indexOfObject:cfg[@"shot"]]];
  BOOL current = [cfg[@"shot"] isEqual:@"Current"];
  _shot.toolTip = @"현재 구도 유지는 시작 순간의 여백과 인물 크기를 함께 기억합니다. 프리셋은 선택한 신체 부위를 화면 하단에 맞춥니다.";
  BOOL fixed = !current && [cfg[@"headroom_mode"] isEqual:@"Fixed"];
  BOOL tracking = [d[@"tracking"] boolValue];
  [_headMode selectItemAtIndex:fixed ? 1 : 0];
  _headMode.enabled = !current && !tracking;
  _headMode.toolTip = current ? @"현재 구도 유지에서는 추적 시작 시 머리 위 여백을 잠급니다."
                              : @"여백 방식을 바꾸려면 수동 전환 후 다시 시작하세요.";
  _narrow.hidden = _wide.hidden = _headroom.hidden = !fixed;
  _headroom.enabled = fixed;
  if (![previousHeadroom isEqualToNumber:cfg[@"headroom"]])
    _headroom.doubleValue = [cfg[@"headroom"] doubleValue] * 100;
  NSNumber *head = safe(d[@"head"], nil);
  NSString *reading =
      head ? [NSString stringWithFormat:@"현재 %.1f%%", head.doubleValue * 100]
           : @"측정 대기";
  NSNumber *goal = safe(d[@"goal"], nil);
  NSString *goalText = goal ? [NSString stringWithFormat:@"목표 %.1f%%", goal.doubleValue * 100] : @"시작 시 잠금";
  _headReading.stringValue = [NSString stringWithFormat:@"머리 여백    %@  /  %@", reading, goalText];
  NSNumber *size = safe(d[@"size"], nil), *sizeGoal = safe(d[@"size_goal"], nil);
  NSString *sizeText = size ? [NSString stringWithFormat:@"현재 %.1f%%", size.doubleValue * 100] : @"측정 대기";
  NSString *sizeTarget = sizeGoal ? [NSString stringWithFormat:@"목표 %.1f%%", sizeGoal.doubleValue * 100] :
                                    (current ? @"시작 시 잠금" : @"목표 대기");
  _sizeReading.stringValue = [NSString stringWithFormat:@"인물 크기    %@  /  %@", sizeText, sizeTarget];
  _sizeReading.toolTip = @"화면 높이에 대한 두 어깨 사이 거리의 비율입니다.";
  [self refreshJogControls:d];
  _feed.stringValue = [NSString
      stringWithFormat:@"%@  ·  %@", sim ? @"리허설" : @"실장비", active];
  _frame.stringValue =
      d[@"seq"] != NSNull.null && d[@"seq"]
          ? [NSString stringWithFormat:@"#%@    %@ ms", d[@"seq"], d[@"age_ms"]]
          : @"";
  _reason.stringValue = (_toast && _toastUntil.timeIntervalSinceNow > 0)
                            ? _toast
                            : (d[@"reason"] ?: @"");
  _reason.toolTip = _reason.stringValue;
  NSString *warning = safe(d[@"settings_warning"], nil);
  if (warning) {
    _reason.stringValue =
        [NSString stringWithFormat:@"%@ · %@", _reason.stringValue, warning];
    _reason.toolTip = _reason.stringValue;
  }
  _target.stringValue =
      armed ? @"●  추적 중"
            : ([d[@"target"] boolValue] ? @"●  대상 지정" : @"○  지정 전");
  _wifi.stringValue =
      [NSString stringWithFormat:@"Wi-Fi      %@", d[@"wifi"] ?: @"대기"];
  _wifi.toolTip = _wifi.stringValue;
  _sdi.stringValue =
      [NSString stringWithFormat:@"AUX SDI   %@  %@", cfg[@"aux_camera"] ?: @"",
                                 d[@"sdi"] ?: @"대기"];
  _sdi.toolTip = _sdi.stringValue;
  _control.stringValue =
      [NSString stringWithFormat:@"짐벌        %@", d[@"link"] ?: @"대기"];
  _control.toolTip = _control.stringValue;
  _wifiReturn.enabled = [d[@"return_wifi"] boolValue];
  _start.enabled = [d[@"can_start"] boolValue];
  _reconnect.enabled = bluetooth || !ready;
  _reconnect.title = bluetooth ? @"BLE 연결·시험" : @"제어 재연결";
  _lens.stringValue =
      [NSString stringWithFormat:@"%@  ·  %@ mm", cfg[@"camera"] ?: @"FX30",
                                 [cfg[@"lens_index"] integerValue] ? @"70–180"
                                                                   : @"70–350"];
  id z = safe(d[@"zoom"], nil);
  NSString *zs =
      z ? [NSString stringWithFormat:@"%.0f%%", [z doubleValue] * 100]
        : @"미보정";
  _motion.stringValue = [NSString
      stringWithFormat:@"팬 %+.1f    틸트 %+.1f    줌 %@",
                       [d[@"pan"] doubleValue], [d[@"tilt"] doubleValue], zs];
  _zoomState.stringValue = d[@"zoom_state"] ?: @"";
  _zoomState.toolTip = _zoomState.stringValue;
  _zoomState.textColor =
      [d[@"zoom_hold"] boolValue] ? NSColor.systemOrangeColor : ink(0xd1dce1);
  _verifyZoom.hidden = ![d[@"zoom_hold"] boolValue];
  _verifyZoom.title = bluetooth ? @"줌 모터 설정 확인…" : @"렌즈 확인 · 줌 보류 해제";
  _verifyZoom.enabled = bluetooth || [d[@"can_verify_zoom"] boolValue];
  _motion.toolTip =
      [NSString stringWithFormat:@"팬·틸트 목표 각속도 °/s · 모터 위치 %@",
                                 safe(d[@"motor"], @"미수신")];
  if (bluetooth) {
    _motion.stringValue = [NSString stringWithFormat:@"%@    줌 %@",
      [d[@"jogging"] boolValue] ? @"수동 조작 중" : (armed ? @"영상 추적 중" : @"정지"), z ? zs : @"위치 대기"];
    _motion.toolTip = @"줌은 기록한 모터 범위에 대한 상대 위치입니다. 실제 초점거리와 짐벌의 물리 각속도는 현장에서 측정하세요.";
  }
  for (NSView *v in
       @[ _simTitle, _scene, _wifiFault, _sdiFault, _linkFault, _zoomFault ])
    v.hidden = !sim;
  for (NSView *v in @[ _auth, _videoRestart, _sonyId, _sdiId ])
    v.hidden = sim;
  BOOL wifiAvailable = d[@"sony_support_error"] == NSNull.null;
  BOOL challenge = [d[@"challenge"] isKindOfClass:NSDictionary.class];
  BOOL needsNotice = !sim && ![cfg[@"mode"] isEqual:@"Sdi"] && wifiAvailable && ![cfg[@"sony_notice_v1_accepted"] boolValue];
  _auth.title = needsNotice ? @"Sony Wi-Fi 사용 안내…" : @"Sony 카메라 인증…";
  _auth.hidden = sim || [cfg[@"mode"] isEqual:@"Sdi"] || (!wifiAvailable && !challenge);
  _auth.enabled = needsNotice || challenge;
  _sonyId.stringValue =
      [NSString stringWithFormat:@"최근 연결한 Sony MAC  %@",
                                 safe(d[@"sony_device"], @"없음")];
  _sdiId.stringValue = [NSString
      stringWithFormat:@"최근 연결한 캡처 ID  %@", safe(d[@"sdi_device"], @"없음")];
  _sdiId.toolTip = _sdiId.stringValue;
  if (sim && [d[@"scene"] isKindOfClass:NSString.class])
    [_scene selectItemAtIndex:[scenes() indexOfObject:d[@"scene"]]];
  _wifiFault.title =
      [d[@"wifi"] hasPrefix:@"신호 없음"] ? @"Wi-Fi 복원" : @"Wi-Fi 차단";
  _wifiFault.enabled = ![cfg[@"mode"] isEqual:@"Sdi"];
  _sdiFault.title =
      [d[@"sdi"] hasPrefix:@"신호 없음"] ? @"SDI 복원" : @"SDI 차단";
  _sdiFault.enabled = ![cfg[@"mode"] isEqual:@"Wifi"];
  _linkFault.title = ready ? @"제어선 단절" : @"제어선 복원";
}
- (NSString *)send:(NSString *)name
             value:(NSString *)value
                 x:(double)x
                 y:(double)y {
  BOOL displayed = [name isEqual:@"pick"] || [name isEqual:@"start"] ||
                   [jogActions() containsObject:name] || [name hasPrefix:@"ble_zoom_"];
  const View *view = displayed ? _paintedView : _snapshot;
  NSEvent *event = NSApp.currentEvent;
  BOOL inputEvent = event && (event.type == NSEventTypeLeftMouseDown || event.type == NSEventTypeLeftMouseUp ||
                              event.type == NSEventTypeKeyDown || event.type == NSEventTypeKeyUp);
  double age = inputEvent && ![value isEqual:@"renew"] ? NSProcessInfo.processInfo.systemUptime - event.timestamp : 0;
  char *s = ptz_action(_app, view, name.UTF8String, value.UTF8String, x, y, age);
  NSString *error = s ? [NSString stringWithUTF8String:s] : nil;
  ptz_free(s);
  if (error || ![name isEqual:@"end_manual"]) {
    _toast = error;
    _toastUntil = [NSDate dateWithTimeIntervalSinceNow:3];
  }
  [self refresh];
  return error;
}
- (NSString *)send:(NSString *)name value:(NSString *)value {
  return [self send:name value:value x:0 y:0];
}
- (void)start:(id)sender {
  if (currentGesture(_window, _epochShownAt)) [self send:@"start" value:@""];
}
- (void)jog:(JogButton *)sender {
  if (!sender.enabled || !currentGesture(_window, _epochShownAt) ||
      [self send:jogActions()[sender.tag] value:@""]) {
    [sender endPress];
    return;
  }
  _pressEpoch = _state[@"epoch"];
}
- (void)headMode:(id)sender {
  [self send:@"headroom_mode" value:_headMode.indexOfSelectedItem ? @"Fixed" : @"Current"];
}
- (void)stop:(id)sender {
  for (JogButton *b in _jogs) [b endPress];
  [self send:@"stop" value:@""];
}
- (void)manual:(id)sender {
  [self send:@"manual" value:@""];
}
- (void)wifi:(id)sender {
  [self send:@"wifi" value:@""];
}
- (void)reconnect:(id)sender {
  if ([_state[@"ble"] isKindOfClass:NSDictionary.class]) {
    __weak Operator *weak = self;
    [_panel showBluetooth:_window state:_state send:^NSString *(NSString *name, NSString *value) {
      return [weak send:name value:value];
    }];
  } else [self send:@"reconnect" value:@""];
}
- (void)mode:(id)sender {
  [self send:@"mode" value:inputModes()[_mode.indexOfSelectedItem]];
}
- (void)shot:(id)sender {
  [self send:@"shot" value:shots()[_shot.indexOfSelectedItem]];
}
- (void)headroom:(NSSlider *)sender {
  double goal = round(sender.doubleValue * 2) / 200;
  if (fabs(goal - [_state[@"settings"][@"headroom"] doubleValue]) <= 0.000001)
    return;
  if ([self send:@"headroom" value:@"" x:goal y:0])
    sender.doubleValue = [_state[@"settings"][@"headroom"] doubleValue] * 100;
}
- (void)scene:(id)sender {
  [self send:@"scene" value:scenes()[_scene.indexOfSelectedItem]];
}
- (void)fault:(NSButton *)sender {
  [self send:@"fault" value:@[ @"wifi", @"sdi", @"link", @"zoom" ][sender.tag]];
}
- (void)verifyZoom:(id)sender {
  if ([_state[@"ble"] isKindOfClass:NSDictionary.class]) {
    [self reconnect:sender];
    [_panel selectZoomSetup];
  } else {
    [self send:@"verify_zoom" value:@""];
  }
}
- (void)restartVideo:(id)sender {
  [self send:@"restart_video" value:@""];
}
- (void)authenticate:(id)sender {
  if (![_state[@"settings"][@"sony_notice_v1_accepted"] boolValue]) {
    if (_state[@"sony_support_error"] != NSNull.null) return;
    [_panel showSonyNotice:_window accepted:^{
      [self send:@"settings" value:@"{\"sony_notice_v1_accepted\":true}"];
    }];
    return;
  }
  NSDictionary *challenge = safe(_state[@"challenge"], nil);
  if (!challenge)
    return;
  [self send:@"manual" value:@""];
  NSAlert *alert = [NSAlert new];
  alert.messageText = @"Sony 카메라 인증";
  alert.informativeText = [NSString
      stringWithFormat:@"카메라 본체에서 ‘네트워크 설정 → 액세스 인증 정보’를 열고 "
                       @"아래 MAC과 지문이 일치하는지 확인하세요.\n\nMAC   %@\n지문   %@\n\n"
                       @"일치하면 본체에 표시된 사용자 이름과 암호를 입력하세요.",
                       challenge[@"mac"], challenge[@"fingerprint"]];
  [alert addButtonWithTitle:@"지문 확인 후 연결"];
  [alert addButtonWithTitle:@"취소"];
  NSView *v = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 320, 68)];
  NSTextField *user = [NSTextField textFieldWithString:@""];
  NSSecureTextField *password =
      [[NSSecureTextField alloc] initWithFrame:NSZeroRect];
  user.placeholderString = @"카메라 사용자 이름";
  password.placeholderString = @"카메라 암호";
  user.accessibilityLabel = @"카메라 사용자 이름";
  password.accessibilityLabel = @"카메라 암호";
  place(user, 0, 38, 320, 25);
  place(password, 0, 4, 320, 25);
  [v addSubview:user];
  [v addSubview:password];
  alert.accessoryView = v;
  [alert beginSheetModalForWindow:_window
                completionHandler:^(NSModalResponse answer) {
                  if (answer == NSAlertFirstButtonReturn) {
                    char *error = ptz_authenticate(
                        self->_app, [challenge[@"mac"] UTF8String],
                        [challenge[@"fingerprint"] UTF8String],
                        user.stringValue.UTF8String,
                        password.stringValue.UTF8String);
                    self->_toast =
                        error ? [NSString stringWithUTF8String:error] : nil;
                    ptz_free(error);
                    self->_toastUntil = [NSDate dateWithTimeIntervalSinceNow:4];
                  }
                  user.stringValue = @"";
                  password.stringValue = @"";
                  [self refresh];
                }];
}
- (void)environment:(id)sender {
  [self send:@"environment" value:_env.indexOfSelectedItem ? @"live" : @"sim"];
}
- (void)settings:(id)sender {
  NSDictionary *original = _state[@"settings"];
  [_panel show:_window
         state:_state
         apply:^NSString *(NSDictionary *next) {
           NSMutableDictionary *edits = [NSMutableDictionary new];
           for (NSString *key in next) {
             if (![original[key] isEqual:next[key]])
               edits[key] = next[key];
           }
           NSData *data = [NSJSONSerialization dataWithJSONObject:edits
                                                          options:0
                                                            error:nil];
           return
               [self send:@"settings"
                    value:[[NSString alloc] initWithData:data
                                                encoding:NSUTF8StringEncoding]];
         }];
}
- (NSApplicationTerminateReply)applicationShouldTerminate:
    (NSApplication *)sender {
  [_timer invalidate];
  ptz_shutdown(_app);
  return NSTerminateNow;
}
- (void)dealloc {
  ptz_release(_snapshot);
  ptz_release(_paintedView);
  if (_activity)
    [NSProcessInfo.processInfo endActivity:_activity];
}
#ifdef AUTOPTZ_BLE_FIXTURE
- (BOOL)checkFixtureControls {
  [self refresh];
  if (![_reconnect.title isEqual:@"BLE 연결·시험"] || _start.enabled ||
      _jogs[2].enabled || _jogs[5].enabled || _env.enabled) return NO;
  [self reconnect:nil];
  NSWindow *sheet = _window.attachedSheet;
  BOOL ok = [sheet.title isEqual:@"Bluetooth 연결 및 현장 시운전"];
  for (NSView *view in sheet.contentView.subviews) {
    if ([view isKindOfClass:NSButton.class] && [[(NSButton *)view title] isEqual:@"닫기"]) {
      [(NSButton *)view performClick:nil];
      break;
    }
  }
  [self stop:nil];
  [_timer invalidate];
  return ok && _window.attachedSheet == nil;
}
#endif
@end
#ifdef AUTOPTZ_BLE_FIXTURE
int operator_fixture_ui(App *app) {
  @autoreleasepool {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
    Operator *delegate = [Operator new];
    delegate.app = app;
    delegate.hiddenFixture = YES;
    [delegate applicationDidFinishLaunching:[NSNotification notificationWithName:NSApplicationDidFinishLaunchingNotification object:NSApp]];
    return [delegate checkFixtureControls] ? 1 : 0;
  }
}
#endif
void operator_run(App *app) {
  @autoreleasepool {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    Operator *delegate = [Operator new];
    delegate.app = app;
    NSApp.delegate = delegate;
    [NSApp run];
    NSApp.delegate = nil;
    [delegate self];
  }
}
void operator_error(const char *text) {
  @autoreleasepool {
    [NSApplication sharedApplication];
    NSAlert *a = [NSAlert new];
    a.messageText = @"Auto PTZ를 열 수 없습니다";
    a.informativeText = [NSString stringWithUTF8String:text];
    [a runModal];
  }
}
