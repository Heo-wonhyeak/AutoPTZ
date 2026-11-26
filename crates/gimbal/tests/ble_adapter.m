// Standalone adapter test. All radio objects are NSObject doubles, including the central.
#import "../native/ble.m"
#include <assert.h>
#include <stdio.h>

static uint32_t lastEvent;
static uint64_t lastEpoch;
static size_t received;
void ap_ble_tick(const void *ctx, void *d) {}
void ap_ble_release(const void *ctx) {}
void ap_ble_event(const void *ctx, uint64_t epoch, uint32_t kind, const char *id,
                  const char *message, const uint8_t *bytes, size_t len) {
    lastEvent = kind;
    lastEpoch = epoch;
    if (kind == 4) received += len;
}

@interface FakeCentral : NSObject
@property(nonatomic) CBManagerState state;
@property(nonatomic, strong) CBPeripheral *connected;
- (void)connectPeripheral:(CBPeripheral *)p options:(NSDictionary *)options;
@end
@implementation FakeCentral
- (void)connectPeripheral:(CBPeripheral *)p options:(NSDictionary *)options {
    assert(options == nil);
    self.connected = p;
}
@end

@interface FakePeripheral : NSObject
@property(nonatomic, strong) NSUUID *identifier;
@property(nonatomic, weak) id delegate;
@property(nonatomic, strong) NSArray *services, *requested;
@property(nonatomic, strong) CBCharacteristic *subscription;
@property(nonatomic) CBPeripheralState state;
@property(nonatomic) BOOL canSendWriteWithoutResponse;
@property(nonatomic) int writes;
@end
@implementation FakePeripheral
- (void)discoverServices:(NSArray *)ids { self.requested = ids; }
- (void)discoverCharacteristics:(NSArray *)ids forService:(CBService *)s { self.requested = ids; }
- (NSUInteger)maximumWriteValueLengthForType:(CBCharacteristicWriteType)t { return 20; }
- (void)setNotifyValue:(BOOL)on forCharacteristic:(CBCharacteristic *)rx { self.subscription = on ? rx : nil; }
- (void)writeValue:(NSData *)value forCharacteristic:(CBCharacteristic *)tx type:(CBCharacteristicWriteType)t {
    assert(t == CBCharacteristicWriteWithoutResponse && [tx.UUID isEqual:uuid(@"FFF5")]);
    self.writes++;
}
@end

@interface FakeAttribute : NSObject
@property(nonatomic, strong) CBUUID *UUID;
@property(nonatomic, strong) NSArray *characteristics;
@property(nonatomic) CBCharacteristicProperties properties;
@property(nonatomic) BOOL isNotifying;
@property(nonatomic, strong) NSData *value;
@end
@implementation FakeAttribute
@end

int main(void) {
    @autoreleasepool {
        APBLEDriver *d = [APBLEDriver new];
        void *handle = (__bridge void *)d;
        d.timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
        dispatch_resume(d.timer);
        updateTimer(d);
        assert(d.idleTimer);
        APBLESession *s = [APBLESession new];
        s.owner = d;
        d.session = s;
        s.epoch = 3;
        s.scanning = YES;
        updateTimer(d);
        assert(!d.idleTimer);
        s.scanning = NO;
        updateTimer(d);
        assert(d.idleTimer);
        s.scanning = YES;
        s.found = [NSMutableDictionary dictionary];
        FakeCentral *central = [FakeCentral new];
        central.state = CBManagerStatePoweredOn;
        s.central = (id)central;
        FakePeripheral *first = [FakePeripheral new], *chosen = [FakePeripheral new];
        for (FakePeripheral *p in @[first, chosen]) {
            p.identifier = NSUUID.UUID;
            [s centralManager:(id)central didDiscoverPeripheral:(id)p
                advertisementData:@{CBAdvertisementDataLocalNameKey: @"DJI RS 3 Pro"} RSSI:@(-61)];
        }
        assert(lastEvent == 2 && lastEpoch == 3 && central.connected == nil);
        assert(!ap_ble_connect(handle, "not discovered"));
        assert(ap_ble_connect(handle, chosen.identifier.UUIDString.UTF8String));
        s.scanning = NO;
        updateTimer(d);
        assert(!d.idleTimer);
        assert(central.connected == (id)chosen && !ap_ble_connect(handle, first.identifier.UUIDString.UTF8String));
        [s centralManager:(id)central didConnectPeripheral:(id)first];
        assert(first.requested == nil);
        [s centralManager:(id)central didConnectPeripheral:(id)chosen];
        assert([chosen.requested isEqual:@[uuid(@"FFF0")]]);

        FakeAttribute *service = [FakeAttribute new], *rx = [FakeAttribute new], *tx = [FakeAttribute new];
        service.UUID = uuid(@"FFF0");
        tx.UUID = uuid(@"FFF5");
        rx.UUID = uuid(@"FFF4");
        chosen.services = @[service];
        [s peripheral:(id)chosen didDiscoverServices:nil];
        assert(([chosen.requested isEqual:@[uuid(@"FFF4"), uuid(@"FFF5")]]));
        rx.properties = CBCharacteristicPropertyNotify;
        tx.properties = CBCharacteristicPropertyWrite;
        service.characteristics = @[rx, tx];
        [s peripheral:(id)chosen didDiscoverCharacteristicsForService:(id)service error:nil];
        assert(lastEvent == 5 && !s.usable && chosen.subscription == nil);
        s.failed = NO;  // reset the fixture for a compatible service
        tx.properties = CBCharacteristicPropertyWriteWithoutResponse;
        [s peripheral:(id)chosen didDiscoverCharacteristicsForService:(id)service error:nil];
        assert(chosen.subscription == (id)rx && !s.usable);
        rx.isNotifying = YES;
        [s peripheral:(id)chosen didUpdateNotificationStateForCharacteristic:(id)rx error:nil];
        assert(lastEvent == 3 && s.usable);
        rx.value = [NSData dataWithBytes:"abc" length:3];
        [s peripheral:(id)chosen didUpdateValueForCharacteristic:(id)tx error:nil];
        assert(received == 0);
        [s peripheral:(id)chosen didUpdateValueForCharacteristic:(id)rx error:nil];
        assert(received == 3 && lastEvent == 4);

        uint8_t sample[20] = {0};
        chosen.state = CBPeripheralStateConnected;
        assert(ap_ble_write(handle, sample, 20, UINT64_MAX) == 0 && chosen.writes == 0);
        chosen.canSendWriteWithoutResponse = YES;
        assert(ap_ble_write(handle, sample, 20, ap_ble_continuous_ns()) == 0 && chosen.writes == 0);
        assert(ap_ble_write(handle, sample, 20, UINT64_MAX) == 1 && chosen.writes == 1);
        [s centralManager:(id)central didDisconnectPeripheral:(id)chosen error:nil];
        assert(lastEvent == 5 && ap_ble_write(handle, sample, 20, UINT64_MAX) < 0);
        APBLESession *replacement = [APBLESession new];
        replacement.owner = d;
        d.session = replacement;
        s.failed = NO; // isolate identity fencing from the failure flag
        s.usable = YES;
        [s peripheral:(id)chosen didUpdateValueForCharacteristic:(id)rx error:nil];
        [s centralManager:(id)central didDisconnectPeripheral:(id)chosen error:nil];
        assert(received == 3 && !s.failed && !replacement.failed);
        updateTimer(d);
        assert(d.idleTimer);
        dispatch_source_cancel(d.timer);
        puts("BLE adapter fixture passed (selection, GATT, notify, expiry, backpressure, old delegate, idle timer)");
    }
}
