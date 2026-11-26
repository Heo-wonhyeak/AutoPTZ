// CoreBluetooth session and timer share a serial queue. No restoration or reconnect options.
#import <CoreBluetooth/CoreBluetooth.h>
#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <time.h>

extern void ap_ble_tick(const void *, void *);
extern void ap_ble_release(const void *);
extern void ap_ble_event(const void *, uint64_t, uint32_t, const char *, const char *,
                         const uint8_t *, size_t);

@class APBLESession;
@interface APBLEDriver : NSObject
@property(nonatomic) const void *context;
@property(nonatomic, strong) dispatch_queue_t queue;
@property(nonatomic, strong) dispatch_source_t timer;
@property(nonatomic, strong) APBLESession *session;
@property(nonatomic) BOOL idleTimer;
@end
@implementation APBLEDriver
@end

@interface APBLESession : NSObject <CBCentralManagerDelegate, CBPeripheralDelegate>
@property(nonatomic, weak) APBLEDriver *owner;
@property(nonatomic) uint64_t epoch;
@property(nonatomic, strong) CBCentralManager *central;
@property(nonatomic, strong) NSMutableDictionary<NSString *, CBPeripheral *> *found;
@property(nonatomic, strong) CBPeripheral *selected;
@property(nonatomic, strong) CBService *service;
@property(nonatomic, strong) CBCharacteristic *tx, *rx;
@property(nonatomic) BOOL scanning, powered, usable, failed;
- (void)close;
@end

static CBUUID *uuid(NSString *value) { return [CBUUID UUIDWithString:value]; }

@implementation APBLESession
- (BOOL)current {
    return self.owner.session == self && !self.failed;
}
- (BOOL)currentPeripheral:(CBPeripheral *)p {
    return [self current] && p == self.selected;
}
- (void)fail:(NSString *)message {
    if (![self current]) return;
    self.failed = YES;
    self.usable = NO;
    ap_ble_event(self.owner.context, self.epoch, 5, NULL, message.UTF8String, NULL, 0);
}
- (void)close {
    self.failed = YES;
    self.usable = NO;
    self.central.delegate = nil;
    self.selected.delegate = nil;
    if (self.central.state == CBManagerStatePoweredOn) {
        if (self.central.isScanning) [self.central stopScan];
        if (self.selected && self.selected.state != CBPeripheralStateDisconnected)
            [self.central cancelPeripheralConnection:self.selected];
    }
    self.owner = nil;
}
- (void)centralManagerDidUpdateState:(CBCentralManager *)central {
    if (![self current] || central != self.central) return;
    switch (central.state) {
        case CBManagerStatePoweredOn:
            if (self.powered) return;
            self.powered = YES;
            if (self.scanning) {
                // Some RS advertisements carry the model name without FFF0.
                [central scanForPeripheralsWithServices:nil options:nil];
                ap_ble_event(self.owner.context, self.epoch, 1, NULL, NULL, NULL, 0);
            }
            break;
        case CBManagerStateUnknown:
            if (self.powered) [self fail:@"Bluetooth radio state lost"];
            break;
        case CBManagerStateUnauthorized: [self fail:@"Bluetooth permission denied"]; break;
        case CBManagerStateUnsupported: [self fail:@"Bluetooth LE unsupported"]; break;
        case CBManagerStateResetting: [self fail:@"Bluetooth radio resetting"]; break;
        case CBManagerStatePoweredOff: [self fail:@"Bluetooth is off"]; break;
        default: [self fail:@"Bluetooth unavailable"]; break;
    }
}
- (void)centralManager:(CBCentralManager *)central didDiscoverPeripheral:(CBPeripheral *)p
     advertisementData:(NSDictionary<NSString *, id> *)ad RSSI:(NSNumber *)rssi {
    if (![self current] || !self.scanning || central != self.central || self.found.count >= 64) return;
    NSString *name = ad[CBAdvertisementDataLocalNameKey] ?: p.name ?: @"";
    BOOL ronin = [name localizedCaseInsensitiveContainsString:@"DJI"] &&
                 [name localizedCaseInsensitiveContainsString:@"RS"];
    if (!ronin && ![ad[CBAdvertisementDataServiceUUIDsKey] containsObject:uuid(@"FFF0")]) return;
    NSString *key = p.identifier.UUIDString;
    if (self.found[key]) return;
    self.found[key] = p;
    ap_ble_event(self.owner.context, self.epoch, 2, key.UTF8String,
                 name.length ? name.UTF8String : "(unnamed)", NULL, 0);
}
- (void)centralManager:(CBCentralManager *)central didConnectPeripheral:(CBPeripheral *)p {
    if (![self currentPeripheral:p] || central != self.central) return;
    p.delegate = self;
    [p discoverServices:@[uuid(@"FFF0")]];
}
- (void)centralManager:(CBCentralManager *)central didFailToConnectPeripheral:(CBPeripheral *)p
                 error:(NSError *)error {
    if ([self currentPeripheral:p]) [self fail:error.localizedDescription ?: @"BLE connection failed"];
}
- (void)centralManager:(CBCentralManager *)central didDisconnectPeripheral:(CBPeripheral *)p
                 error:(NSError *)error {
    if ([self currentPeripheral:p]) [self fail:error.localizedDescription ?: @"BLE disconnected"];
}
- (void)peripheral:(CBPeripheral *)p didDiscoverServices:(NSError *)error {
    if (![self currentPeripheral:p]) return;
    if (error) { [self fail:error.localizedDescription]; return; }
    for (CBService *s in p.services) {
        if ([s.UUID isEqual:uuid(@"FFF0")]) {
            self.service = s;
            [p discoverCharacteristics:@[uuid(@"FFF4"), uuid(@"FFF5")] forService:s];
            return;
        }
    }
    [self fail:@"FFF0 service missing"];
}
- (void)peripheral:(CBPeripheral *)p didDiscoverCharacteristicsForService:(CBService *)s
             error:(NSError *)error {
    if (![self currentPeripheral:p] || s != self.service) return;
    if (error) { [self fail:error.localizedDescription]; return; }
    for (CBCharacteristic *c in s.characteristics) {
        if ([c.UUID isEqual:uuid(@"FFF5")] && (c.properties & CBCharacteristicPropertyWriteWithoutResponse)) self.tx = c;
        if ([c.UUID isEqual:uuid(@"FFF4")] && (c.properties & CBCharacteristicPropertyNotify)) self.rx = c;
    }
    if (!self.tx || !self.rx ||
        [p maximumWriteValueLengthForType:CBCharacteristicWriteWithoutResponse] < 20) {
        [self fail:@"FFF5 write-without-response / FFF4 notify or 20-byte write unavailable"];
        return;
    }
    [p setNotifyValue:YES forCharacteristic:self.rx];
}
- (void)peripheral:(CBPeripheral *)p didUpdateNotificationStateForCharacteristic:(CBCharacteristic *)c
             error:(NSError *)error {
    if (![self currentPeripheral:p] || c != self.rx) return;
    if (error || !c.isNotifying) { [self fail:error.localizedDescription ?: @"FFF4 subscription lost"]; return; }
    if (!self.usable) {
        self.usable = YES;
        ap_ble_event(self.owner.context, self.epoch, 3, NULL, NULL, NULL, 0);
    }
}
- (void)peripheral:(CBPeripheral *)p didUpdateValueForCharacteristic:(CBCharacteristic *)c
             error:(NSError *)error {
    if (![self currentPeripheral:p] || !self.usable || c != self.rx) return;
    if (error) { [self fail:error.localizedDescription]; return; }
    NSData *value = c.value;
    if (value.length) ap_ble_event(self.owner.context, self.epoch, 4, NULL, NULL, value.bytes, value.length);
}
- (void)peripheral:(CBPeripheral *)p didModifyServices:(NSArray<CBService *> *)invalidated {
    if ([self currentPeripheral:p] && self.service && [invalidated containsObject:self.service])
        [self fail:@"FFF0 service invalidated"];
}
@end

// Called only on the delegate queue. Keep the short stop/expiry tick while
// the radio is searching or has a selected peer, including pending close.
static void updateTimer(APBLEDriver *d) {
    BOOL idle = !d.session.scanning && !d.session.selected;
    if (idle == d.idleTimer) return;
    d.idleTimer = idle;
    uint64_t interval = (idle ? 250 : 10) * NSEC_PER_MSEC;
    dispatch_source_set_timer(d.timer, dispatch_time(DISPATCH_TIME_NOW, interval), interval,
                              (idle ? 25 : 1) * NSEC_PER_MSEC);
}

void *ap_ble_new(const void *context) {
    APBLEDriver *d = [APBLEDriver new];
    d.context = context;
    d.queue = dispatch_queue_create("autoptz.ble", DISPATCH_QUEUE_SERIAL);
    d.timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, d.queue);
    if (!d.timer) return NULL;
    dispatch_source_set_timer(d.timer, DISPATCH_TIME_NOW, 10 * NSEC_PER_MSEC, NSEC_PER_MSEC);
    dispatch_source_set_event_handler(d.timer, ^{
        @autoreleasepool {
            ap_ble_tick(context, (__bridge void *)d);
            updateTimer(d);
        }
    });
    dispatch_source_set_cancel_handler(d.timer, ^{
        @autoreleasepool {
            ap_ble_tick(context, (__bridge void *)d); // service pending stop/close from Drop
            [d.session close];
            d.session = nil;
            d.timer = nil;
            ap_ble_release(context);
        }
    });
    dispatch_resume(d.timer);
    return (__bridge_retained void *)d;
}
void ap_ble_cancel(void *handle) {
    APBLEDriver *driver = (__bridge_transfer APBLEDriver *)handle;
    dispatch_source_cancel(driver.timer);
}

void ap_ble_scan(void *handle, uint64_t epoch) {
    APBLEDriver *d = (__bridge APBLEDriver *)handle;
    APBLESession *s = [APBLESession new];
    d.session = s;
    s.owner = d;
    s.epoch = epoch;
    s.found = [NSMutableDictionary dictionary];
    s.scanning = YES;
    s.central = [[CBCentralManager alloc] initWithDelegate:s queue:d.queue options:nil];
}
void ap_ble_end_scan(void *handle) {
    APBLESession *s = ((__bridge APBLEDriver *)handle).session;
    s.scanning = NO;
    if (s.central.isScanning) [s.central stopScan];
}
bool ap_ble_connect(void *handle, const char *uuidString) {
    APBLESession *s = ((__bridge APBLEDriver *)handle).session;
    CBPeripheral *p = s.found[[NSString stringWithUTF8String:uuidString]];
    if (![s current] || s.selected || !p || s.central.state != CBManagerStatePoweredOn) return false;
    s.selected = p;
    [s.central connectPeripheral:p options:nil];
    return true;
}
uint64_t ap_ble_continuous_ns(void) { return clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW); }
void ap_ble_sleep_bounds_ns(uint64_t *lower, uint64_t *upper) {
    uint64_t before = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    uint64_t continuous = ap_ble_continuous_ns();
    uint64_t after = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    *lower = continuous > after ? continuous - after : 0;
    *upper = continuous > before ? continuous - before : 0;
}
int32_t ap_ble_write(void *handle, const uint8_t *bytes, size_t len, uint64_t expires_ns) {
    APBLESession *s = ((__bridge APBLEDriver *)handle).session;
    CBPeripheral *p = s.selected;
    if (!s.usable || p.state != CBPeripheralStateConnected || s.central.state != CBManagerStatePoweredOn) return -1;
    if (!p.canSendWriteWithoutResponse) return 0;
    NSData *value = [NSData dataWithBytes:bytes length:len];
    if (ap_ble_continuous_ns() >= expires_ns) return 0;
    [p writeValue:value forCharacteristic:s.tx type:CBCharacteristicWriteWithoutResponse];
    return 1;
}
void ap_ble_close(void *handle) {
    APBLEDriver *d = (__bridge APBLEDriver *)handle;
    [d.session close];
    d.session = nil;
}
