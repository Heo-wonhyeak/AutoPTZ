#import "Controls.h"

@interface DevicePanel () <NSTabViewDelegate, NSWindowDelegate>
@end

@implementation DevicePanel {
  NSPanel *_panel;
  NSSegmentedControl *_pageSelector;
  NSMutableDictionary *_form, *_fields;
  NSPopUpButton *_lenses, *_devices, *_transport;
  NSPopUpButton *_videoMode;
  NSButton *_notice, *_scan;
  NSTextField *_wifiTitle, *_wifiGuide, *_wifiState, *_captureState;
  NSDictionary *_videoState;
  Surface *_page;
  NSTextField *_error;
  CGFloat _y;
  NSString * (^_apply)(NSDictionary *);
  NSString * (^_bleSend)(NSString *, NSString *);
  NSArray *_found;
  NSPopUpButton *_bleDevices;
  NSTabView *_bleTabs;
  NSButton *_connect, *_consent, *_verify;
  NSArray<JogButton *> *_directions;
  NSTextField *_bleStatus, *_bleOwner;
  NSNumber *_bleEpoch;
  NSTimeInterval _bleShownAt;
  NSTextField *_samples, *_range, *_zoomReason;
  NSButton *_recordWide, *_recordTele, *_verifyMotor, *_clearMotor;
  NSArray *_lastSamples;
  NSMutableIndexSet *_movingChannels;
  NSNumber *_zoomChannel;
}
- (NSButton *)bleButton:(NSString *)title action:(SEL)action rect:(NSRect)rect {
  NSButton *b = button(title, self, action);
  b.frame = rect;
  [_page addSubview:b];
  return b;
}
- (void)showBluetooth:(NSWindow *)parent state:(NSDictionary *)state
                 send:(NSString * (^)(NSString *, NSString *))send {
  if (_panel.visible) return;
  _bleSend = [send copy];
  _found = nil;
  _bleEpoch = nil;
  _panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, 600, 455)
      styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
  _panel.title = @"Bluetooth 연결 및 현장 시운전";
  _panel.delegate = self;
  _page = [Surface new];
  _panel.contentView = _page;
  _bleStatus = [NSTextField wrappingLabelWithString:@""];
  _bleStatus.frame = NSMakeRect(16, 10, 568, 37);
  [_page addSubview:_bleStatus];
  [self bleButton:@"검색 / 재검색" action:@selector(scanBle:) rect:NSMakeRect(12, 50, 108, 30)];
  _bleDevices = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(122, 50, 356, 30) pullsDown:NO];
  _bleDevices.accessibilityLabel = @"본인의 Bluetooth 장치";
  [_page addSubview:_bleDevices];
  _connect = [self bleButton:@"선택 연결" action:@selector(connectBle:) rect:NSMakeRect(480, 50, 105, 30)];
  _bleOwner = label(@"", 12, NSFontWeightMedium, NSColor.labelColor);
  _bleOwner.frame = NSMakeRect(16, 90, 446, 22);
  [_page addSubview:_bleOwner];
  [self bleButton:@"연결 해제" action:@selector(disconnectBle:) rect:NSMakeRect(480, 84, 105, 30)];
  Surface *root = _page;
  NSTabView *tabs = [[NSTabView alloc] initWithFrame:NSMakeRect(8, 117, 584, 250)];
  _bleTabs = tabs;
  [root addSubview:tabs];
  [self page:@"팬·틸트 시운전" tabs:tabs];
  _y = 10;
  [self note:@"본인 짐벌의 네 방향·저속 이동·손을 놓았을 때 정지를 확인하세요. 팬을 오른쪽으로 돌리면 고정 피사체는 미리보기에서 왼쪽으로, 틸트를 올리면 아래로 움직여야 합니다."];
  _consent = [self bleButton:@"이 장치의 저속 시험에 동의" action:@selector(consentBle:) rect:NSMakeRect(8, 62, 262, 30)];
  NSMutableArray *dirs = [NSMutableArray new];
  for (NSString *s in @[@"팬 왼쪽", @"팬 오른쪽", @"틸트 위", @"틸트 아래"]) {
    JogButton *b = [JogButton buttonWithTitle:s target:self action:@selector(trialBle:)];
    b.tag = dirs.count;
    b.frame = NSMakeRect(8 + 136 * dirs.count, 102, 135, 30);
    __weak DevicePanel *weak = self;
    b.releaseMotion = ^{ [weak endTrial]; };
    [_page addSubview:b];
    [dirs addObject:b];
  }
  _directions = dirs;
  _verify = [self bleButton:@"실물·영상 네 방향과 해제 시 정지를 확인함" action:@selector(verifyBle:) rect:NSMakeRect(8, 145, 380, 30)];
  [self page:@"줌 모터 설정" tabs:tabs];
  _y = 5;
  [self note:@"짐벌의 휠로 초점 링이 아닌 줌 링을 움직여 영상이 넓어지는지 보세요. 광각 쪽에서 안전한 위치를 기록한 뒤, 같은 휠로 망원 쪽으로 움직여 좁아진 위치를 기록하세요. 양쪽 기계 끝에는 여유를 두세요."];
  _samples = label(@"", 12, NSFontWeightMedium, NSColor.labelColor);
  _samples.frame = NSMakeRect(14, 56, 385, 20);
  [_page addSubview:_samples];
  [self bleButton:@"움직임 다시 읽기" action:@selector(resetSamples:) rect:NSMakeRect(396, 50, 151, 30)];
  _recordWide = [self bleButton:@"광각 위치 기록" action:@selector(recordMotor:) rect:NSMakeRect(8, 82, 134, 29)];
  _recordTele = [self bleButton:@"망원 위치 기록" action:@selector(recordMotor:) rect:NSMakeRect(145, 82, 134, 29)];
  _range = label(@"", 12, NSFontWeightMedium, NSColor.labelColor);
  _range.frame = NSMakeRect(285, 88, 265, 19);
  [_page addSubview:_range];
  _verifyMotor = [self bleButton:@"줌 링·화면 방향과 안전 범위 확인" action:@selector(verifyMotor:) rect:NSMakeRect(8, 114, 282, 29)];
  _clearMotor = [self bleButton:@"범위 초기화" action:@selector(clearMotor:) rect:NSMakeRect(295, 114, 120, 29)];
  _zoomReason = [NSTextField wrappingLabelWithString:@""];
  _zoomReason.font = [NSFont systemFontOfSize:12];
  _zoomReason.frame = NSMakeRect(14, 151, 531, 51);
  [_page addSubview:_zoomReason];
  _page = root;
  [self resetSamples:nil];
  _error = [NSTextField wrappingLabelWithString:@""];
  _error.frame = NSMakeRect(16, 370, 568, 36);
  _error.textColor = NSColor.systemOrangeColor;
  [_page addSubview:_error];
  [self bleButton:@"긴급 정지" action:@selector(stopBle:) rect:NSMakeRect(12, 409, 120, 30)];
  [self bleButton:@"닫기" action:@selector(cancel:) rect:NSMakeRect(498, 409, 87, 30)];
  [parent beginSheet:_panel completionHandler:nil];
  [self refreshBluetooth:state];
}
- (void)selectZoomSetup { [_bleTabs selectTabViewItemAtIndex:1]; }
- (void)refreshBluetooth:(NSDictionary *)state {
  if (!_bleSend) return;
  NSDictionary *ble = state[@"ble"];
  if (![ble isKindOfClass:NSDictionary.class]) return;
  if (![_bleEpoch isEqual:state[@"epoch"]]) {
    _bleEpoch = state[@"epoch"];
    _bleShownAt = NSProcessInfo.processInfo.systemUptime;
    [self resetSamples:nil];
  }
  _bleStatus.stringValue = state[@"link"] ?: @"검색 대기";
  _bleStatus.toolTip = _bleStatus.stringValue;
  NSArray *devices = ble[@"devices"];
  if (![_found isEqual:devices]) {
    NSString *chosen = _bleDevices.selectedItem.representedObject;
    _found = [devices copy];
    [_bleDevices removeAllItems];
    [_bleDevices addItemWithTitle:@"목록에서 본인의 짐벌 선택"];
    for (NSDictionary *device in devices) {
      NSString *uuid = device[@"id"];
      [_bleDevices.menu addItemWithTitle:[NSString stringWithFormat:@"%@ · %@", device[@"name"], uuid] action:nil keyEquivalent:@""];
      _bleDevices.lastItem.representedObject = uuid;
      if ([uuid isEqual:chosen]) [_bleDevices selectItem:_bleDevices.lastItem];
    }
  }
  BOOL ready = [state[@"ready"] boolValue];
  _connect.enabled = [ble[@"selectable"] boolValue] && _bleDevices.selectedItem.representedObject != nil;
  NSString *uuid = ble[@"selected"] == NSNull.null ? nil : ble[@"selected"];
  _bleOwner.stringValue = uuid ? [@"선택한 장치   " stringByAppendingString:uuid] : @"장치 선택 대기";
  _bleOwner.toolTip = _bleOwner.stringValue;
  BOOL stopped = ![state[@"tracking"] boolValue] && ![state[@"jogging"] boolValue];
  _consent.enabled = ready && stopped && ![ble[@"consent"] boolValue];
  NSArray *titles = @[@"팬 왼쪽", @"팬 오른쪽", @"틸트 위", @"틸트 아래"];
  NSInteger done = [ble[@"completed"] integerValue];
  for (JogButton *b in _directions) {
    b.enabled = [state[@"can_trial"] boolValue];
    b.title = (done & (1 << b.tag)) ? [titles[b.tag] stringByAppendingString:@" · 시험함"] : titles[b.tag];
  }
  _verify.enabled = [state[@"can_trial"] boolValue] && done == 15 && ![ble[@"verified"] boolValue];
  _verify.title = [ble[@"verified"] boolValue] ? @"이번 연결의 현장 확인 완료" : @"실물·영상 네 방향과 해제 시 정지를 확인함";
  [self refreshMotor:ble state:state];
}
- (void)resetSamples:(id)sender {
  _lastSamples = nil;
  _movingChannels = [NSMutableIndexSet indexSet];
  _zoomChannel = nil;
}
- (void)refreshMotor:(NSDictionary *)ble state:(NSDictionary *)state {
  NSArray *samples = ble[@"zoom_samples"];
  NSMutableArray *readings = [NSMutableArray new];
  for (NSUInteger i = 0; i < samples.count; i++) {
    id value = samples[i];
    BOOL fresh = [value isKindOfClass:NSNumber.class];
    if (fresh && i < _lastSamples.count && [_lastSamples[i] isKindOfClass:NSNumber.class] &&
        ![value isEqual:_lastSamples[i]]) [_movingChannels addIndex:i];
    [readings addObject:[NSString stringWithFormat:@"%lu번 %@", (unsigned long)i + 1, fresh ? value : @"—"]];
  }
  _lastSamples = [samples copy];
  _samples.stringValue = [@"수신 위치    " stringByAppendingString:[readings componentsJoinedByString:@"    "]];
  NSNumber *channel = [ble[@"zoom_channel"] isKindOfClass:NSNumber.class] ? ble[@"zoom_channel"] : nil;
  _zoomChannel = channel ?: (_movingChannels.count == 1 ? @(_movingChannels.firstIndex) : nil);
  NSUInteger i = _zoomChannel.unsignedIntegerValue;
  BOOL sampleReady = _zoomChannel && i < samples.count && [samples[i] isKindOfClass:NSNumber.class];
  NSNumber *wide = [ble[@"zoom_wide"] isKindOfClass:NSNumber.class] ? ble[@"zoom_wide"] : nil;
  NSNumber *tele = [ble[@"zoom_tele"] isKindOfClass:NSNumber.class] ? ble[@"zoom_tele"] : nil;
  BOOL setup = [state[@"can_zoom_setup"] boolValue], verified = [ble[@"zoom_verified"] boolValue];
  BOOL unique = _movingChannels.count <= 1 &&
    (!_movingChannels.count || [_movingChannels containsIndex:i]);
  _recordWide.enabled = setup && sampleReady && unique && !verified;
  _recordTele.enabled = _recordWide.enabled && wide && channel;
  _verifyMotor.enabled = setup && [ble[@"zoom_writable"] boolValue] && sampleReady &&
                         wide && tele && !verified && unique;
  _clearMotor.enabled = wide || tele || verified;
  _verifyMotor.title = verified ? @"줌 방향·안전 범위 확인됨" : @"줌 링·화면 방향과 안전 범위 확인";
  _range.stringValue = [NSString stringWithFormat:@"광각 %@   →   망원 %@", wide ?: @"—", tele ?: @"—"];
  NSString *hint = !unique ? @"여러 채널이 움직였습니다. ‘움직임 다시 읽기’를 누르고 줌 링만 움직이세요." :
    (sampleReady ? [NSString stringWithFormat:@"줌 링 신호 · %lu번", (unsigned long)i + 1] :
                   @"줌 링을 움직이면 위치가 변하는 채널을 찾습니다.");
  _zoomReason.stringValue = [NSString stringWithFormat:@"%@\n%@", hint, state[@"zoom_state"] ?: @""];
  _zoomReason.toolTip = _zoomReason.stringValue;
}
- (void)recordMotor:(NSButton *)sender {
  if (sender.enabled && _zoomChannel && currentGesture(_panel, _bleShownAt))
    [self bleAction:sender == _recordWide ? @"ble_zoom_wide" : @"ble_zoom_tele" value:_zoomChannel.stringValue];
}
- (void)verifyMotor:(id)sender {
  if (currentGesture(_panel, _bleShownAt)) [self bleAction:@"ble_zoom_verify" value:@""];
}
- (void)clearMotor:(id)sender {
  [self resetSamples:nil];
  [self bleAction:@"ble_zoom_clear" value:@""];
}
- (void)bleAction:(NSString *)name value:(NSString *)value {
  if (_bleSend) _error.stringValue = _bleSend(name, value) ?: @"";
}
- (void)endTrial { [self bleAction:@"end_manual" value:@""]; }
- (void)windowDidResignKey:(NSNotification *)note {
  if (_bleSend) {
    for (JogButton *b in _directions) [b endPress];
    [self endTrial];
  }
}
- (void)scanBle:(id)sender {
  [_bleDevices selectItemAtIndex:0];
  [self bleAction:@"ble_scan" value:@""];
}
- (void)connectBle:(id)sender {
  NSString *uuid = _bleDevices.selectedItem.representedObject;
  if (uuid) [self bleAction:@"ble_connect" value:uuid];
}
- (void)disconnectBle:(id)sender {
  [_bleDevices selectItemAtIndex:0];
  [self bleAction:@"ble_disconnect" value:@""];
}
- (void)consentBle:(id)sender {
  if (currentGesture(_panel, _bleShownAt)) [self bleAction:@"ble_consent" value:@""];
}
- (void)verifyBle:(id)sender {
  if (currentGesture(_panel, _bleShownAt)) [self bleAction:@"ble_verify" value:@""];
}
- (void)stopBle:(id)sender { [self bleAction:@"stop" value:@""]; }
- (void)trialBle:(NSButton *)sender {
  if (sender.enabled && currentGesture(_panel, _bleShownAt))
    [self bleAction:@"ble_nudge" value:@[@"left", @"right", @"up", @"down"][sender.tag]];
}
- (void)page:(NSString *)name tabs:(NSTabView *)tabs {
  NSTabViewItem *item = [[NSTabViewItem alloc] initWithIdentifier:name];
  item.label = name;
  _page = [Surface new];
  item.view = _page;
  [tabs addTabViewItem:item];
  _y = 18;
}
- (void)tabView:(NSTabView *)tabs didSelectTabViewItem:(NSTabViewItem *)item {
  _pageSelector.selectedSegment = [tabs indexOfTabViewItem:item];
}
- (void)field:(NSString *)key title:(NSString *)title value:(id)value {
  NSTextField *l =
      label(title, 12, NSFontWeightMedium, NSColor.secondaryLabelColor);
  l.frame = NSMakeRect(14, _y + 3, 181, 22);
  [_page addSubview:l];
  NSTextField *f = [NSTextField textFieldWithString:[value description] ?: @""];
  f.frame = NSMakeRect(201, _y, 344, 24);
  f.accessibilityLabel = title;
  [_page addSubview:f];
  _fields[key] = f;
  _y += 34;
}
- (void)check:(NSString *)key title:(NSString *)title on:(BOOL)b {
  NSButton *c = [NSButton checkboxWithTitle:title target:nil action:nil];
  c.state = b ? NSControlStateValueOn : NSControlStateValueOff;
  c.frame = NSMakeRect(14, _y, 530, 24);
  [_page addSubview:c];
  _fields[key] = c;
  _y += 30;
}
- (void)note:(NSString *)text {
  NSTextField *l = [NSTextField wrappingLabelWithString:text];
  l.font = [NSFont systemFontOfSize:12];
  l.textColor = NSColor.secondaryLabelColor;
  l.frame = NSMakeRect(14, _y, 529, 44);
  [_page addSubview:l];
  _y += 46;
}
- (NSTextField *)videoText:(NSString *)text bold:(BOOL)bold height:(CGFloat)height {
  NSTextField *field = [NSTextField wrappingLabelWithString:text];
  field.font = [NSFont systemFontOfSize:bold ? 15 : 13 weight:bold ? NSFontWeightSemibold : NSFontWeightRegular];
  field.textColor = bold ? NSColor.labelColor : NSColor.secondaryLabelColor;
  field.frame = NSMakeRect(16, _y, 528, height);
  [_page addSubview:field];
  _y += height + 3;
  return field;
}
- (void)showSonyNotice:(NSWindow *)parent accepted:(void (^)(void))accepted {
  NSAlert *alert = [NSAlert new];
  alert.messageText = accepted ? @"Sony Wi-Fi 사용 전 확인" : @"Sony Wi-Fi 사용 안내";
  alert.informativeText =
      @"이 기능은 Sony 카메라의 원격 영상 수신에 Camera Remote SDK를 사용합니다. Auto PTZ의 개발과 지원은 앱 제공자가 담당합니다.\n\n"
      @"제조사 보증  ·  이 앱을 통해 사용하거나 제어한 장치는 Sony가 별도로 정한 제조사 보증 대상에서 제외됩니다. 호주·뉴질랜드·필리핀·남아프리카공화국·이라크에서는 현지법이 보장하는 권리가 유지됩니다.\n\n"
      @"금지 용도  ·  SDK·앱·장치를 무기의 설계·개발·제조·개조·사용·설치·검사·보관, 폭발물·생화학 무기 등 유해물 운송, 정보 수집·감시·정찰 등 군사 활동에 사용할 수 없습니다. 이런 용도로 쓰려는 사람에게 앱을 재판매하거나 양도할 수 없습니다.";
  NSURL *url = [NSURL URLWithString:@"https://support.d-imaging.sony.co.jp/app/sdk/licenseagreement/en.html"];
  NSTextField *link = [NSTextField labelWithAttributedString:[[NSAttributedString alloc]
      initWithString:@"Sony 공식 약관 열기" attributes:@{NSLinkAttributeName:url}]];
  link.allowsEditingTextAttributes = YES;
  link.selectable = YES;
  [link sizeToFit];
  alert.accessoryView = link;
  if (accepted) {
    [alert addButtonWithTitle:@"동의"];
    [alert addButtonWithTitle:@"취소"];
    alert.buttons.firstObject.keyEquivalent = @"";
  } else {
    [alert addButtonWithTitle:@"닫기"];
  }
  [alert beginSheetModalForWindow:parent completionHandler:^(NSModalResponse answer) {
    if (accepted && answer == NSAlertFirstButtonReturn) accepted();
  }];
}
- (void)notice:(id)sender {
  if ([_form[@"sony_notice_v1_accepted"] boolValue]) {
    [self showSonyNotice:_panel accepted:nil];
    return;
  }
  if (_videoState[@"sony_support_error"] != NSNull.null) return;
  [self showSonyNotice:_panel accepted:^{
    self->_form[@"sony_notice_v1_accepted"] = @YES;
    [self videoModeChanged:nil];
  }];
}
- (void)useBundledConnection:(NSButton *)sender {
  _form[@"sony_helper"] = @"";
  sender.title = @"저장하면 앱 기본 연결 사용";
  sender.enabled = NO;
  [self videoModeChanged:nil];
}
- (void)refreshVideo:(NSDictionary *)state {
  if (!_videoMode || _bleSend) return;
  _videoState = state;
  [self videoModeChanged:nil];
}
- (void)videoModeChanged:(id)sender {
  NSString *mode = inputModes()[_videoMode.indexOfSelectedItem];
  BOOL wifi = ![mode isEqual:@"Sdi"], capture = ![mode isEqual:@"Wifi"];
  BOOL live = ![_form[@"rehearsal"] boolValue];
  BOOL accepted = [_form[@"sony_notice_v1_accepted"] boolValue];
  BOOL savedMode = [mode isEqual:_videoState[@"settings"][@"mode"]];
  BOOL pendingDefault = ![_form[@"sony_helper"] isEqual:_videoState[@"settings"][@"sony_helper"]];
  id supportError = _videoState[@"sony_support_error"];
  BOOL available = supportError == NSNull.null && !pendingDefault;
  _notice.hidden = !accepted && (!wifi || !live || !available);
  _notice.title = accepted ? @"사용 안내 보기…" : @"Wi-Fi 사용 안내…";
  _wifiTitle.stringValue = !available ? @"Sony Wi-Fi" : ([_form[@"sony_helper"] length]
      ? @"Sony Wi-Fi · 기존 연결 설정 사용" : @"Sony Wi-Fi · 이 맥에서 사용 가능");
  _wifiGuide.stringValue = available
      ? @"같은 Wi-Fi에서 카메라의 원격 촬영(PC 원격)을 켜세요. 처음에는 카메라 한 대를 자동으로 찾고, 다음부터는 저장한 카메라에 연결합니다."
      : @"Sony 카메라에서 무선으로 영상을 받는 입력입니다.";
  _scan.enabled = live && capture;
  _devices.enabled = _scan.enabled;
  NSString *onSave = @"설정을 저장하면 이 입력을 엽니다.";
  NSString *rehearsal = @"실제 연결은 메인 화면 오른쪽 위에서 ‘실장비’를 선택하세요.";
  if (!wifi) _wifiState.stringValue = @"이 모드에서는 Wi-Fi를 사용하지 않습니다.";
  else if (pendingDefault) _wifiState.stringValue = @"저장하면 앱 기본 Wi-Fi 연결을 다시 확인합니다.";
  else if ([supportError isKindOfClass:NSString.class]) _wifiState.stringValue = supportError;
  else if (!available) _wifiState.stringValue = @"Wi-Fi 연결 구성 확인 중…";
  else if (!live) _wifiState.stringValue = rehearsal;
  else if (!accepted) _wifiState.stringValue = @"처음 사용할 때 오른쪽 ‘Wi-Fi 사용 안내’를 확인하세요.";
  else if (!savedMode || ![_videoState[@"settings"][@"sony_notice_v1_accepted"] boolValue]) _wifiState.stringValue = onSave;
  else _wifiState.stringValue = _videoState[@"wifi"] ?: @"카메라 검색 대기";
  _wifiState.toolTip = _wifiState.stringValue;
  if (!capture) _captureState.stringValue = @"이 모드에서는 유선 캡처를 사용하지 않습니다.";
  else if (!live) _captureState.stringValue = rehearsal;
  else if (!savedMode || ![[_fields[@"sdi_id"] stringValue] isEqual:_videoState[@"settings"][@"sdi_id"]])
    _captureState.stringValue = [[_fields[@"sdi_id"] stringValue] length] ? onSave : @"캡처 장치를 찾아 선택한 뒤 저장하세요.";
  else _captureState.stringValue = _videoState[@"sdi"] ?: @"캡처 검색 대기";
}
- (void)show:(NSWindow *)parent
       state:(NSDictionary *)state
       apply:(NSString * (^)(NSDictionary *))apply {
  if (_panel.visible)
    return;
  NSData *data = [NSJSONSerialization dataWithJSONObject:state[@"settings"]
                                                 options:0
                                                   error:nil];
  _form = [NSJSONSerialization JSONObjectWithData:data
                                          options:NSJSONReadingMutableContainers
                                            error:nil];
  _fields = [NSMutableDictionary new];
  _apply = [apply copy];
  _panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, 600, 495)
                                      styleMask:NSWindowStyleMaskTitled
                                        backing:NSBackingStoreBuffered
                                          defer:NO];
  _panel.title = @"장비 및 구도 설정";
  NSView *root = _panel.contentView;
  NSTabView *tabs =
      [[NSTabView alloc] initWithFrame:NSMakeRect(14, 65, 572, 386)];
  tabs.tabPosition = NSTabPositionNone;
  tabs.tabViewBorderType = NSTabViewBorderTypeBezel;
  [root addSubview:tabs];
  [self page:@"영상 장치" tabs:tabs];
  [self videoText:@"분석할 영상 입력" bold:YES height:20];
  _videoMode = inputModeMenu(self, @selector(videoModeChanged:));
  _videoMode.frame = NSMakeRect(12, _y, 534, 28);
  [_videoMode selectItemAtIndex:[inputModes() indexOfObject:_form[@"mode"]]];
  [_page addSubview:_videoMode];
  _y += 42;
  _notice = button(@"Wi-Fi 사용 안내…", self, @selector(notice:));
  _notice.frame = NSMakeRect(387, _y - 5, 160, 28);
  _wifiTitle = [self videoText:@"" bold:YES height:21];
  [_wifiTitle setFrameSize:NSMakeSize(365, 21)];
  [_page addSubview:_notice];
  _wifiGuide = [self videoText:@"" bold:NO height:38];
  _wifiState = [self videoText:@"" bold:NO height:51];
  _y += 8;
  [self videoText:@"유선 캡처" bold:YES height:20];
  [self videoText:@"카메라 영상이나 같은 카메라에 고정한 ATEM AUX 출력을 캡처 장치에 연결하세요. 맥에서 장치를 찾아 선택한 뒤 저장하세요." bold:NO height:38];
  _scan = button(@"캡처 장치 찾기", self, @selector(scan:));
  _scan.frame = NSMakeRect(12, _y, 166, 28);
  [_page addSubview:_scan];
  _devices = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(182, _y, 364, 28) pullsDown:NO];
  _devices.accessibilityLabel = @"분석할 캡처 장치";
  _devices.target = self;
  _devices.action = @selector(device:);
  [_devices addItemWithTitle:[_form[@"sdi_id"] length] ? [@"저장된 장치 · " stringByAppendingString:_form[@"sdi_id"]] : @"검색 후 선택"];
  [_page addSubview:_devices];
  _y += 34;
  _captureState = [self videoText:@"" bold:NO height:41];
  [self page:@"장치 상세" tabs:tabs];
  [self field:@"camera" title:@"카메라 프로파일" value:_form[@"camera"]];
  [self field:@"aux_camera"
        title:@"AUX에 고정한 ATEM 입력"
        value:_form[@"aux_camera"]];
  [self field:@"sony_id" title:@"Sony 카메라 MAC (선택)" value:_form[@"sony_id"]];
  [self field:@"sdi_id" title:@"SDI 캡처 고유 ID" value:_form[@"sdi_id"]];
  [self note:@"카메라가 여러 대이면 사용할 카메라 본체의 무선 MAC을 입력하세요. 저장한 MAC을 지우면 다시 한 대를 자동으로 찾습니다."];
  if ([_form[@"sony_helper"] length]) {
    NSButton *reset = button(@"앱 기본 연결 사용", self, @selector(useBundledConnection:));
    reset.frame = NSMakeRect(12, _y, 232, 30);
    [_page addSubview:reset];
    _y += 34;
    [self note:@"이전 버전에서 지정한 Wi-Fi 연결을 사용 중입니다. 설치본에 포함된 연결을 쓰려면 위 버튼을 누르고 저장하세요."];
  }
  [self page:@"화면 영역" tabs:tabs];
  for (NSString *key in @[ @"wifi_view", @"sdi_view" ]) {
    NSString *prefix = [key isEqual:@"wifi_view"] ? @"Wi-Fi" : @"AUX SDI";
    NSDictionary *v = _form[key];
    NSMutableArray *p = [NSMutableArray new];
    for (NSString *a in @[ @"x", @"y", @"w", @"h" ])
      [p addObject:[v[a] stringValue]];
    [self field:key
          title:[prefix stringByAppendingString:@"  유효 영역"]
          value:[p componentsJoinedByString:@", "]];
    [self check:[key stringByAppendingString:@"_mirror"]
          title:[prefix stringByAppendingString:@"  좌우 반전"]
             on:[v[@"mirror"] boolValue]];
    _y += 12;
  }
  [self field:@"headroom"
        title:@"헤드룸 기준 (%)"
        value:@([_form[@"headroom"] doubleValue] * 100)];
  [self note:@"영역은 왼쪽, 위, 너비, 높이 순서의 0~1 좌표입니다. "
             @"레터박스·촬영 표시를 제외한 정방향 영상을 기준으로 지정하세요."];
  [self page:@"렌즈 보정" tabs:tabs];
  _lenses = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(14, _y, 530, 28)
                                       pullsDown:NO];
  [_lenses addItemsWithTitles:@[
    @"Sony E 70–350mm F4.5–6.3 G OSS", @"Tamron 70–180mm F2.8 A056"
  ]];
  [_lenses selectItemAtIndex:[_form[@"lens_index"] integerValue]];
  _lenses.target = self;
  _lenses.action = @selector(lens:);
  [_page addSubview:_lenses];
  _y += 43;
  [self check:@"calibrated"
        title:@"이 장착 상태에서 세 지점의 보정을 실측함"
           on:NO];
  [self field:@"positions" title:@"모터 위치 (0~4095)" value:@""];
  [self field:@"fov" title:@"수평 화각 (도)" value:@""];
  [self check:@"auto_zoom"
        title:@"헤드룸 안정 후 자동 광학 줌 사용"
           on:[_form[@"auto_zoom"] boolValue]];
  [self note:@"넓은 쪽, 중간, 망원 순서로 세 값을 쉼표로 구분하세요. 기계 끝에 "
             @"여유를 두고 실측한 값만 입력하세요. 리허설은 가상 렌즈를 "
             @"사용합니다."];
  [self loadLens];
  [self page:@"짐벌 제어" tabs:tabs];
  _transport = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(14, _y, 530, 28) pullsDown:NO];
  [_transport addItemsWithTitles:@[@"Bluetooth · 짐벌 옆 맥", @"PEAK · 유선 게이트웨이"]];
  [_transport selectItemAtIndex:[_form[@"transport"] isEqual:@"Peak"] ? 1 : 0];
  _transport.accessibilityLabel = @"실장비 전송";
  [_page addSubview:_transport];
  _y += 38;
  [self field:@"local" title:@"맥 유선 IPv4:포트" value:_form[@"local"]];
  [self field:@"gateway" title:@"게이트웨이 IPv4:포트" value:_form[@"gateway"]];
  [self check:@"invert_pan"
        title:@"팬 방향 반전"
           on:[_form[@"invert_pan"] boolValue]];
  [self check:@"invert_tilt"
        title:@"틸트 방향 반전"
           on:[_form[@"invert_tilt"] boolValue]];
  [self note:@"Bluetooth는 실장비 화면 왼쪽 아래의 ‘BLE 연결·시험’에서 시작합니다. "
             @"위 두 주소는 PEAK 양방향 UDP 전용입니다. 방향을 바꾸면 시운전을 다시 진행하세요."];
  _pageSelector = [NSSegmentedControl
      segmentedControlWithLabels:[tabs.tabViewItems valueForKey:@"label"]
                    trackingMode:NSSegmentSwitchTrackingSelectOne
                          target:tabs
                          action:@selector(takeSelectedTabViewItemFromSender:)];
  // Whole-point segment origins keep the labels sharp on 1x displays.
  _pageSelector.frame = NSMakeRect(38, 451, 524, 30);
  _pageSelector.segmentDistribution = NSSegmentDistributionFillEqually;
#ifdef __MAC_27_0
  if (@available(macOS 27.0, *))
    _pageSelector.role = NSSegmentedControlRoleTabs;
#endif
  _pageSelector.font = [NSFont systemFontOfSize:15 weight:NSFontWeightMedium];
  _pageSelector.accessibilityLabel = @"설정 페이지";
  _pageSelector.selectedSegment =
      [tabs indexOfTabViewItem:tabs.selectedTabViewItem];
  tabs.delegate = self;
  [root addSubview:_pageSelector];
  _panel.autorecalculatesKeyViewLoop = YES;
  _panel.initialFirstResponder = _pageSelector;
  NSButton *cancel = button(@"취소", self, @selector(cancel:));
  cancel.frame = NSMakeRect(405, 18, 78, 32);
  [root addSubview:cancel];
  NSButton *save = button(@"설정 저장", self, @selector(save:));
  save.frame = NSMakeRect(480, 18, 106, 32);
  save.keyEquivalent = @"\r";
  [root addSubview:save];
  NSButton *stop = button(@"긴급 정지", parent.delegate, @selector(stop:));
  stop.frame = NSMakeRect(14, 18, 96, 32);
  [root addSubview:stop];
  _error = [NSTextField wrappingLabelWithString:@""];
  _error.textColor = NSColor.systemOrangeColor;
  _error.frame = NSMakeRect(118, 8, 280, 48);
  [root addSubview:_error];
  [self refreshVideo:state];
  [parent beginSheet:_panel completionHandler:nil];
}
- (void)loadLens {
  NSDictionary *l = _form[@"lenses"] [[_form [@"lens_index"] integerValue]];
  for (NSString *k in @[ @"positions", @"fov" ])
    [_fields[k] setStringValue:[l[k] componentsJoinedByString:@", "]];
  [(NSButton *)_fields[@"calibrated"] setState:[l[@"calibrated"] boolValue]];
}
- (NSArray *)numbers:(NSString *)key count:(NSUInteger)n integer:(BOOL)integer {
  NSArray *parts =
      [[_fields[key] stringValue] componentsSeparatedByString:@","];
  if (parts.count != n)
    return nil;
  NSMutableArray *values = [NSMutableArray new];
  for (NSString *s in parts) {
    NSScanner *scan = [NSScanner
        scannerWithString:[s stringByTrimmingCharactersInSet:
                                  NSCharacterSet
                                      .whitespaceAndNewlineCharacterSet]];
    double val;
    if (![scan scanDouble:&val] || !scan.isAtEnd || !isfinite(val) ||
        (integer && (val < 0 || val > 4095 || floor(val) != val)))
      return nil;
    [values addObject:integer ? @((int)val) : @(val)];
  }
  return values;
}
- (BOOL)storeLens {
  NSArray *positions = [self numbers:@"positions" count:3 integer:YES],
          *fov = [self numbers:@"fov" count:3 integer:NO];
  if (!positions || !fov) {
    _error.stringValue = @"렌즈 위치와 화각에 숫자 세 개씩 입력하세요.";
    return NO;
  }
  _form[@"lenses"] [[_form [@"lens_index"] integerValue]] = @{
    @"positions" : positions,
    @"fov" : fov,
    @"calibrated" :
        [NSNumber numberWithBool:[(NSButton *)_fields[@"calibrated"] state] ==
                                 NSControlStateValueOn]
  };
  return YES;
}
- (void)lens:(id)sender {
  if (![self storeLens]) {
    [_lenses selectItemAtIndex:[_form[@"lens_index"] integerValue]];
    return;
  }
  _form[@"lens_index"] = @(_lenses.indexOfSelectedItem);
  [self loadLens];
}
- (void)scan:(id)sender {
  NSDictionary *list = decode(ptz_devices(self.app));
  [_devices removeAllItems];
  [_devices addItemWithTitle:@"캡처를 선택하세요"];
  for (NSDictionary *d in list[@"devices"]) {
    [_devices.menu addItemWithTitle:d[@"name"] action:nil keyEquivalent:@""];
    _devices.lastItem.representedObject = d[@"id"];
    _devices.lastItem.toolTip = d[@"id"];
    if ([d[@"id"] isEqual:[_fields[@"sdi_id"] stringValue]])
      [_devices selectItem:_devices.lastItem];
  }
  _error.stringValue =
      (list[@"error"] ? @"캡처를 검색할 수 없습니다. USB 연결을 확인하고 다시 찾으세요." : nil)
          ?: ([list[@"devices"] count] ? @"" : @"검색된 캡처 장치가 없습니다.");
}
- (void)device:(id)sender {
  if (_devices.selectedItem.representedObject)
    [_fields[@"sdi_id"] setStringValue:_devices.selectedItem.representedObject];
}
- (void)cancel:(id)sender {
  if (_bleSend) { [self endTrial]; _bleSend = nil; }
  _videoMode = nil;
  _videoState = nil;
  _apply = nil;
  [_panel.sheetParent endSheet:_panel];
  [_panel orderOut:nil];
}
- (void)save:(id)sender {
  _form[@"mode"] = inputModes()[_videoMode.indexOfSelectedItem];
  _form[@"transport"] = _transport.indexOfSelectedItem ? @"Peak" : @"Bluetooth";
  if (![self storeLens])
    return;
  for (NSString *k in @[
         @"camera", @"aux_camera", @"sdi_id", @"sony_id",
         @"local", @"gateway"
       ])
    _form[k] = [[_fields[k] stringValue]
        stringByTrimmingCharactersInSet:NSCharacterSet
                                            .whitespaceAndNewlineCharacterSet];
  for (NSString *k in @[ @"auto_zoom", @"invert_pan", @"invert_tilt" ])
    _form[k] = [NSNumber
        numberWithBool:[(NSButton *)_fields[k] state] == NSControlStateValueOn];
  NSArray *head = [self numbers:@"headroom" count:1 integer:NO];
  if (!head) {
    _error.stringValue = @"헤드룸 비율을 확인하세요.";
    return;
  }
  _form[@"headroom"] = @([head[0] doubleValue] / 100);
  for (NSString *k in @[ @"wifi_view", @"sdi_view" ]) {
    NSArray *a = [self numbers:k count:4 integer:NO];
    if (!a) {
      _error.stringValue = @"유효 영역에 숫자 네 개를 입력하세요.";
      return;
    }
    _form[k] = @{
      @"x" : a[0],
      @"y" : a[1],
      @"w" : a[2],
      @"h" : a[3],
      @"mirror" : [NSNumber
          numberWithBool:[(NSButton *)
                                 _fields[[k stringByAppendingString:@"_mirror"]]
                             state] == NSControlStateValueOn]
    };
  }
  NSString *error = _apply(_form);
  if (error) {
    _error.stringValue = error;
    return;
  }
  [self cancel:nil];
}
@end
