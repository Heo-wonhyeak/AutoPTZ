# autoptz-gimbal 통합 API

유선 CAN은 `autoptz_gimbal::Gimbal`, 근거리 블루투스는 `autoptz_gimbal::ble::BleGimbal`을 사용한다. 두 경로 중 운영자가 선택한 한 경로만 제어 루프에서 소유한다.

## 유선 CAN

제어 루프 한 곳에서 `Gimbal`을 소유한다. 장비 탐색이나 기본 목적지 주소는 없다.

| 호출 | 호출 시점과 의미 |
| --- | --- |
| `Gimbal::open(GatewayConfig, Limits, Option<LensCalibration>) -> io::Result<Gimbal>` | 운영자가 설정한 UDP 경로를 열고 정지 상태에서 조회를 시작한다. |
| `poll(&mut self) -> io::Result<Status>` | 백그라운드 제어 루프에서 약 20ms마다 호출한다. 대기 없이 응답을 처리하고 피드백 조회·만료·정지를 수행한다. |
| `status(&self) -> Status` | UI용 스냅숏. `state`는 `LinkState::{Probing, Ready, Armed, Disconnected}` 중 하나다. |
| `arm(&mut self) -> io::Result<()>` | 유효한 대상에 대해 운영자가 시작했을 때 호출한다. 최근 각도 응답이 있어야 한다. |
| `command(&mut self, Motion) -> io::Result<()>` | 가장 최근 프레임의 목표 한 건을 등록한다. `Motion { captured_at: Instant, pan_dps: f32, tilt_dps: f32, zoom: Option<f32> }`. `captured_at`에는 맥에서 원본 프레임을 수신한 시각을 넣는다. 줌은 넓은 화각 0.0, 망원 1.0의 목표다. `None`으로 자동 줌을 보류한다. |
| `set_lens(&mut self, Option<LensCalibration>) -> io::Result<()>` | 정지 중에 측정한 렌즈 프로파일을 교체한다. `None`을 주면 광학 줌을 해제한다. |
| `stop(&mut self) -> io::Result<()>` | 대상 상실, 수동 전환, 입력 교체, 잠자기 전에 호출한다. 3축 속도 0과 제어권 해제를 요청하고 이전 명령을 무효화한다. |
| `reconnect(&mut self) -> io::Result<()>` | 단절 후 새 소켓에서 응답을 다시 조회한다. 재개에는 새 `arm()`이 필요하다. |
| `shutdown(self) -> io::Result<()>` | 종료 전 정지를 요청하고 소켓을 닫는다. Drop에서도 가능하면 정지를 요청한다. |

- `GatewayConfig { local: SocketAddrV4, gateway: SocketAddrV4 }`. 각각 맥의 유선 주소·고정 피드백 수신 포트, 게이트웨이의 IP→CAN 경로 주소·수신 포트다. CAN→IP 경로는 같은 맥 주소·포트를 목적지로 설정한다. 양쪽 주소가 모두 루프백인 시험에서만 로컬 임시 포트 0을 허용한다.
- `Limits { max_pan_dps: f32, max_tilt_dps: f32, max_zoom_step: u16, zoom_tolerance: u16, zoom_step_timeout: Duration, command_ttl: Duration, feedback_ttl: Duration }`. `Limits::default()`는 저속 시험 출발값이다. 장비·렌즈 실측 후 조정한다.
- `LensCalibration { wide: LensPoint, mid: LensPoint, tele: LensPoint }`와 `LensPoint { position: u16, horizontal_fov_deg: f32 }`에 안전 여유를 둔 세 지점의 모터 위치와 실측 가로 화각을 저장한다. 두 장착 방향을 지원한다. 프로파일이 없으면 팬·틸트만 사용한다.
- `Status.attitude: Option<Sample<Attitude>>`, `Status.motor: Option<Sample<Motor>>`. `Sample { value, requested_at: Instant, received_at: Instant }`, `Attitude { pan_deg, roll_deg, tilt_deg }`, `Motor { position: u16, calibrated: bool }`. 최근 요청에 대응하는 정상 응답만 노출한다. 모터 위치가 확인돼야 다음 줌 단계를 낸다.
- `Status.zoom_step: ZoomStep`. `Idle`은 대기 중인 단계가 없음을, `Pending { target, sent_at }`은 발행한 위치와 시각을 나타낸다. `TimedOut { target }`에서는 자동 줌을 차단하고 팬·틸트는 계속 받는다. UI는 목표와 최근 모터 위치로 보류 이유를 표시할 수 있다. 이 상태는 늦게 도착한 위치 응답이나 재무장으로 풀리지 않는다. 운영자가 정지하고 렌즈와 기어를 확인한 뒤 `set_lens(Some(profile))`으로 복구한다.

## 구동과 정지

1. 시작 직후에는 각도와 위치를 조회한다. 응답 순서는 자유다. 종류·명령·SEQ·CRC·반환 코드와 요청 나이를 확인한다. 각도 미준비(성공 코드 0, 자료 종류 0)는 직전 정상 표본의 원래 기한까지만 허용한다. 정상 각도가 만료되거나 장치가 명시적으로 각도 요청을 거부하면 연결을 해제한다. 모터 응답만 끊기면 팬·틸트는 계속 사용할 수 있다.
2. 대상 선택 후 `arm()`을 호출한다. 입력 교체 전에는 `stop()`을 호출하고, 새 입력에서 재확인한 뒤 다시 시작한다. 시작 시각 이전의 프레임, 중복·역순·미래 시각 프레임은 거부한다.
3. `poll()`은 최신 목표 하나만 소비한다. 운동 발행 간격은 최소 20ms이며 이미 소비한 명령을 재전송하지 않는다. 새 프레임이 만료되면 정지를 요청하고 재시작을 기다린다. `Status.last_motion_sent_at`은 현재 구동 구간에서 마지막 운동을 소켓에 제출한 시각이다. 오류는 `io::Error`로 반환한다.
4. 로컬 정지는 대기 명령을 폐기하고, 작동 중이면 속도 0·제어권 해제를 한 UDP 패킷에 순서대로 담는다. `shutdown()`은 네트워크 응답을 기다리지 않는다. UDP 유실·재정렬·장비 내부 큐에 남은 이동은 현장에서 측정해야 한다. DJI 속도 명령은 약 0.5초 후 만료되며 이미 발행한 모터 위치 단계는 완료될 수 있다.
5. 재연결 직후에는 조회만 수행한다. 속도 0을 즉시 적용하려면 먼저 DJI 속도 제어권을 가져와야 한다. 복구 시 수동 운용자를 방해할 수 있고 UDP와 게이트웨이 내부 큐의 순서를 보장할 수도 있어, 자동 제어권 획득은 운영자가 다시 시작할 때까지 보류한다.
6. 렌즈 장착 후 기계 끝에서 여유를 두고 DJI 장비에서 모터 끝점 보정을 마친다. 수동 다이얼로 넓은 쪽·중간·망원 세 위치로 이동해 각각 `status().motor`와 실측 가로 화각을 기록한다. 설정 저장은 호출 앱에서 맡는다. `LensCalibration::fraction(position)`으로 현재 위치의 화각 비율을 구할 수 있다. 위치 설정 후에는 그 뒤에 새로 질의한 위치가 허용 오차 안에 들어와야 다음 단계를 허용한다. 보정 미완료·프로파일 범위 밖·피드백 만료 중에는 줌을 보내지 않는다.

기본 상한은 팬 8°/s, 틸트 6°/s, 줌 32카운트, 프레임 180ms, 피드백 300ms다. 설정 범위는 두 축 각각 0 초과~360°/s, 줌 1~128카운트, 프레임 20~450ms, 피드백 50~500ms다. 포커스 모터의 위치 값은 0~4095이고 롤 명령은 항상 0이다. 속도 명령은 회신 생략 형식이며 위치 설정도 DJI 사양상 회신이 없다. 둘의 소켓 송신 성공은 물리 움직임의 확인과 구별한다.

줌 단계의 기본 허용 오차는 1카운트이고 제한 시간은 발행 후 750ms다. 두 값은 현장 튜닝 출발값이다. 설정 허용 오차는 0부터 최대 단계까지이며, 실제 판정에는 단계 크기보다 최소 1카운트 작은 값을 쓴다. 제한 시간은 양수여야 한다. 이미 허용 범위 안인 목표에는 위치 명령을 반복하지 않는다.

DJI v2.5 §2.3.4.2 그림 8에서 속도 제어 비트 7은 제어권, 비트 3은 초점거리 보상에 해당한다. 구도 계산에서 망원 감속을 적용하므로 속도 제어 중에는 비트 3을 1로 설정한다(0x88). 해제 시에는 0x00을 보낸다.

v2.5 그림 32는 100Hz 푸시 조건에서 모터 절대 위치 형식을 설명한다. 이 구현은 목표를 한 단계 보내고 허용 범위에 든 위치 응답을 기다린다. 현장 펌웨어에서 단발 설정이 수용되는지, 유격이 있는 줌 링에서 해당 위치와 실제 화각이 일치하는지 확인해야 한다. 기어가 미끄러지면 외부 위치 센서가 없는 모터 피드백만으로 화각을 판별할 수 없다. 정지 후 프로파일을 재확인하거나 `set_lens(None)`으로 팬·틸트만 운용한다.

## 게이트웨이와 장비

대상은 DJI RS 3 Pro, 줌 링에 장착한 RS Focus Motor (2022), PEAK PCAN-Ethernet Gateway DR (IPEH-004010)의 공개 소켓 형식이다. 두 UDP 경로에서 handshake와 PEAK의 선택 CRC를 끄고 같은 Classic CAN 채널을 사용한다. DJI 패킷의 두 CRC는 항상 검사한다. DJI v2.5의 CAN 표는 RS 2 기준이며 PC 송신 0x223, 수신 0x222, 표준 11비트, 1 Mbit/s다. RS 3 Pro는 DJI의 SDK 지원 목록에 있다. RS 3 Pro 액세서리 연결부, 펌웨어, 결선·종단·전원 및 해당 모터 조합은 짧은 배선에서 실측해야 한다.

PEAK 외부 레코드는 네트워크 바이트 순서의 36바이트(type 0x80)이고, 안쪽 DJI 데이터는 리틀 엔디언이다. 각 DJI 패킷을 DLC 최대 8의 표준 데이터 프레임으로 나눈다. 수신기는 지정한 게이트웨이 IP에서 온 단일·다중 레코드와 여러 UDP 패킷에 걸친 응답을 처리한다. 송·수신 경로가 서로 다른 UDP 포트를 쓸 수 있으므로 피드백 발신 포트는 고정하지 않는다. 제어망에서 이 CAN ID의 명령 발행자는 한 대로 둔다.

PEAK §3.3.5 p.90의 UDP 송신 경로 `fpp` 범위는 1~15다. §1.3.2 pp.13–16의 최대 레코드는 CAN FD+CRC의 96바이트다. 수신기는 최대 15개 레코드의 길이 경계를 검사하고, 그 안에서 표준 Classic CAN 데이터 프레임 0x222만 DJI 디코더에 전달한다. 혼재한 FD·CRC·RTR·확장 ID 레코드는 건너뛴다.

DJI v2.5 §2.3.4.2·3·19 및 §3.1–3.4와 공식 데모의 패킷 조립·CAN 분할 방식을 따른다. PEAK Developer Documentation v1.6.3 §1.3 및 제조사의 Python UDP 송수신 예제가 외부 레코드의 근거다. [DJI RS SDK 문서·데모](https://www.dji.com/rs-sdk) · [PEAK 개발 문서](https://www.peak-system.com/produktcd/Pdf/English/PCAN-Gateways_Developer-Documentation_eng.pdf) · [PEAK 소켓 예제](https://www.peak-system.com/quick/DPL-GW-Samples)

## macOS 근거리 BLE

앱은 `NSBluetoothAlwaysUsageDescription`을 포함해야 한다. `BleGimbal::new()`와 최초 스냅숏 조회는 라디오를 열지 않는다. 운영자가 **장비 찾기**를 눌러 `start_scan()`을 호출하면 처음으로 CoreBluetooth를 초기화한다. macOS가 요청하는 Bluetooth 접근 및 장치 페어링 절차는 운영자가 진행한다. macOS SDK의 CoreBluetooth·Foundation에 링크하며 추가 Cargo 의존성은 없다.

| 공개 API | 호출 조건과 결과 |
| --- | --- |
| `BleGimbal::new() -> io::Result<Self>` | 초기 상태는 `Idle`이다. |
| `start_scan(&mut self) -> io::Result<()>` | 사용자의 명시적 검색. 전원이 준비되면 12초 동안 검색한다. 종료 후 `Idle`에서도 이번 후보를 선택할 수 있다. 재검색은 목록을 비운다. 연결 중에는 먼저 해제한다. |
| `connect(&mut self, id: &str) -> io::Result<()>` | 현재 목록에서 사용자가 선택한 CoreBluetooth 주변 기기 UUID만 접수한다. 선택 시 검색을 중지하고, 비동기로 연결·서비스·특성·알림 구독을 확인한다. |
| `poll(&mut self) -> BleStatus` | 약 20ms 간격으로 UI 스냅숏을 읽는다. 별도 직렬 큐가 검색·연결 중에는 10ms 주기로 기한과 로컬 송신을 처리한다. 검색이 끝나 선택을 기다리거나 연결이 해제되면 250ms 주기로 낮춘다. |
| `confirm_motion(&mut self) -> io::Result<()>` | 신선한 버전 응답이 있는 정지 상태에서 작업자가 선택 장치와 주변 여유를 확인하고 시운전을 허용한다. |
| `nudge_until(&mut self, rates: RawRates, until: Instant) -> io::Result<()>` | 시운전을 허용한 뒤 **버튼 입력 때 정한 원본 기한**을 전달한다. 이미 만료된 요청은 거절한다. 원본 기한과 호출 후 100ms 중 빠른 시각까지 한 번만 이동을 제출하고, 종료 시 0속도를 요청한다. `nudge(&mut self, rates: RawRates) -> io::Result<()>`는 즉시 입력용 100ms 편의 호출이다. |
| `arm(&mut self) -> io::Result<()>` | 운영자가 현장에서 축·방향과 정지를 직접 확인한 뒤 앱이 자동 제어 시작을 별도로 허용할 때 호출한다. 진행 중인 단발 이동이나 정지 요청이 있으면 거절한다. |
| `command(&mut self, captured_at: Instant, rates: RawRates) -> io::Result<()>` | `Armed`에서 원본 영상의 맥 수신 시각과 최신 두 축의 raw 값을 전달한다. 무장 이전·중복·역순·미래·180ms 이상 된 프레임을 거절한다. 범위 밖 속도는 정지를 요청하고 오류를 반환한다. |
| `stop(&mut self) -> io::Result<()>` | 대기 이동을 즉시 폐기하고 무장을 해제한다. 조작 중이면 다음 송신 기회에 모든 축 0을 우선 제출한다. |
| `stop_pending(&self) -> bool` | 0속도 쓰기가 로컬에서 제출을 기다리는 동안 `true`다. 제출·기한 만료·연결 해제로 대기가 끝나거나 처음부터 대기 요청이 없으면 `false`다. |
| `disconnect(&mut self) -> io::Result<()>` | 대기 명령·버전·확인·후보 목록을 즉시 폐기한다. 해제 시 0속도 전송은 최선 노력이다. 이동이 제출됐으면 0을 한 번 시도하고 즉시 연결을 닫는다. 송신이 혼잡하거나 링크가 끊겼으면 0을 제출하지 못할 수 있고, OS가 접수해도 장치 전달은 보장되지 않는다. 다시 연결하려면 장비 찾기·선택·시운전 확인을 새로 수행한다. Drop도 해제를 요청한다. |

`BleStatus`는 `state: BleState`, `devices: Vec<BleDevice>`, `selected: Option<String>`, `version: Option<String>`, `last_rx: Option<Instant>`, `motion_confirmed: bool`, `zoom: BleZoomStatus`, `error: Option<String>`을 제공한다. 모두 공개 필드다. `BleDevice { id: String, name: String }`의 이름은 중복될 수 있다. 후보는 FFF0 광고 또는 DJI RS 계열 이름으로 찾으며, UUID·서비스·버전과 실물 장치의 대응을 운영자가 확인한다. 서비스 UUID만으로 RS 3 Pro 모델을 특정할 수 없다.

연결 상태는 `Idle → Scanning → Connecting → Probing → Ready → Armed`로 진행한다. `Probing`은 선택한 장치의 FFF0 서비스 아래 FFF5 무응답 쓰기·FFF4 알림 특성과 실제 구독 성공까지 확인한 단계다. `Ready`는 주소·명령·시퀀스·CRC·성공 코드·하드웨어 필드를 검사한 버전 응답이 있어야 한다. `last_rx`에는 일치한 응답의 수신 시각을 넣는다. 버전 응답이 빠져도 약 600ms마다 새 시퀀스로 재질의한다. 교체된 시퀀스의 응답은 폐기한다. 재질의 송신만으로 기한을 연장할 수 없다. 마지막으로 확인된 요청의 발행 시각부터 2초가 지나면 `Disconnected`로 전환한다. UUID를 선택한 뒤 OS 페어링 확인과 알림 구독을 마칠 때까지 총 60초를 허용한다. 구독 직후부터 첫 버전 응답 제한은 2초다. OS 단절·서비스 무효화·기한 만료 시 과거 연결의 늦은 알림을 폐기한다.

`RawRates { pan: i16, tilt: i16 }`는 가정한 첫째·셋째 축의 원시 값이다. 각 필드의 허용 범위는 `-MAX_RAW_RATE..=MAX_RAW_RATE`, `MAX_RAW_RATE: i16 = 20`이며 가운데 축은 0이다. 자동 제어는 최신 프레임 한 건만 보관하고 최소 100ms 간격으로 소비한다. 새 유효 프레임이 180ms 안에 없으면 자동으로 정지·무장 해제한다. 전송 여유가 없으면 기한 안에서만 최신 입력을 유지하고, 재무장은 대기 중인 정지 요청이 처리된 뒤 허용한다. 0속도도 180ms 동안 제출할 수 없으면 오류와 함께 연결을 닫는다. 수동 전환·대상 상실·종료 때는 앱에서 즉시 `stop()` 또는 `disconnect()`를 호출한다.

앱 종료 시에는 `stop()`을 호출하고, 고정된 종료 기한 안에서 핸들을 유지한 채 짧은 간격으로 `stop_pending()`을 조회한다. 대기가 풀리면 `poll()`의 `state`가 `Disconnected`인지와 `error`를 함께 확인한다. `false`만으로 장치의 물리 정지를 확인할 수 없다. 이 쓰기에는 장치 ACK가 없다.

### 근거와 현장 검증 범위

일반형 RS3에서 공개된 MIT 구현의 DUML 프레임, 체크섬, 버전 필드와 GATT 특성을 참고했다. 고정 버전은 `d60619305d8be8db2c2dd4bc4f90f5b90e078e47`이다. 원본의 실물 이동 캡처는 플래그 `0x03`, 같은 저장소의 고수준 `speed()` 송신 함수는 `0x00`을 사용한다. 이 구현은 캡처의 `0x03`을 사용하며 속도 회신을 기다리지 않는다. 단위 시험은 캡처의 속도 200 프레임을 바이트 단위로 재현한다. 200은 패킷 비교에만 쓰이며 공개 조작 API에서는 거절된다. 알림 시험에는 실제 RS3에서 공개된 두 프레임을, 버전 시험에는 공개된 GB52·7.9.0.2 페이로드와 모의 응답 헤더를 사용한다. [RS3 프레임·캡처 시험](https://github.com/aronesztergomi/DJI-Ronin-Bluetooth-Connector/blob/d60619305d8be8db2c2dd4bc4f90f5b90e078e47/crates/rs3/src/protocol.rs) · [원본 송신 경로](https://github.com/aronesztergomi/DJI-Ronin-Bluetooth-Connector/blob/d60619305d8be8db2c2dd4bc4f90f5b90e078e47/crates/rs3/src/ble.rs) · [포함한 MIT 라이선스](src/ble/LICENSE-MIT)

RS3 Pro에서의 페어링·동작·축 순서·부호·속도 단위·물리 정지 시간·통신 거리는 현장 미검증이다. 100ms·180ms는 맥에서 송신을 제한하는 시간이다. 이미 OS나 기기에 제출한 쓰기는 취소할 수 없다. `Ok(())`는 로컬 요청 접수 또는 상태 전환을 나타내며, 장치가 정지했다는 ACK나 실제 각도 피드백은 제공하지 않는다. BLE 팬·틸트는 속도 제어를 제공한다. 모터 위치 제어의 별도 근거와 조건은 아래에 있다. [일반형 RS3 공개 검증 범위](https://github.com/aronesztergomi/DJI-Ronin-Bluetooth-Connector/tree/d60619305d8be8db2c2dd4bc4f90f5b90e078e47#what-is-verified-and-what-is-not)

### 줌 링에 장착한 RS Focus Motor (2022)

같은 `BleGimbal`이 수동·자동 조작에 쓰인다. 정지 상태에서 운영자가 선택한 모터 채널의 광각·망원 두 위치를 직접 기록한다. 장착 방향은 두 값의 순서에서 결정한다. 위치는 모터 카운트이며, 렌즈의 초점거리와 실제 화각은 설치 상태에 따라 달라진다.

| 호출 또는 상태 | 의미 |
| --- | --- |
| `poll().zoom.samples[channel]` | 채널 0 Focus, 1 Iris, 2 Zoom. 각 `BleMotorSample`은 위치, 장치 A/B, 맥에서 첫 알림 조각을 받은 시각을 제공한다. 보정된 위치가 300ms 이내에 수신된 채널만 값이 있다. 새 장치 상태가 보정 해제나 범위 이탈을 나타내면 해당 채널의 승인을 해제한다. |
| `poll().zoom.writable` | 이 연결에서 지원하는 형식의 상태 보고와 모터 주소를 확인했다. 실제 이동에는 채널별 신선한 위치와 승인도 필요하다. |
| `poll().zoom.issue` | `Option<BleZoomIssue>`. `AwaitingPlainMotorReport`면 새 일반 모터 보고를 기다린다. `MotorUncalibrated` 또는 `OutsideSafeRange`면 해당 채널의 보정·광각·망원 범위를 다시 확인하고 승인한다. `UnsupportedEncoding` 또는 `ConflictingMotorAddress`면 해당 연결에서 줌을 차단한다. |
| `confirm_zoom(Some(BleZoomCalibration { channel, wide, tele }))` | 정지한 Ready 상태에서 `confirm_motion()` 후 사용한다. 실물 줌 링을 돌려 확인한 같은 채널의 두 안전 위치를 넣는다. 각각 1~4095이며 서로 달라야 하고 현재 위치가 그 안에 있어야 한다. 장치 A/B가 모두 설정되면 그 범위도 지킨다. A/B 모두 0이면 직접 기록한 안전 범위를 사용한다. 한 점만 설정된 경우 승인을 보류한다. `confirm_zoom(None)`은 승인을 철회하고 미송신 입력을 버린다. |
| `manual_zoom_until(delta, until)` | Ready에서 버튼의 원본 기한과 호출 후 100ms 중 먼저 도달하는 쪽까지 최신 입력 한 건을 허용한다. 양수는 망원, 음수는 광각이며 ±32카운트 안에서만 받는다. 0은 미송신 입력을 취소한다. 수동 조작은 한 번에 한 방향을 선택한다. 팬·틸트 입력 중에는 버튼을 떼고 `stop()`을 호출한 뒤 0속도 제출 대기가 끝나야 줌을 시작할 수 있다. |
| `auto_zoom_step(captured_at, delta)` | Armed에서 같은 프레임의 `command(captured_at, rates)` 성공 직후 한 번 호출한다. 원본 180ms 기한을 공유한다. 후속 프레임이 들어오면 이전 프레임의 미송신 줌은 폐기한다. |
| `poll().zoom.step` | 기존 `ZoomStep`을 공유한다. 제출 뒤 Pending이고 같은 채널에서 제출 이후 시작된 새 보고가 목표의 허용 오차 안에 들어오면 풀린다. 기본 오차는 ±1카운트이며 실제 제출 거리가 1카운트이면 정확한 위치를 요구한다. 오차를 적용하기 전에 안전 범위를 검사한다. 750ms 동안 도달을 확인하지 못하면 TimedOut에 머문다. 정지 중 실물을 재확인한 뒤 새 프로파일을 승인해 복구한다. |
| `hold_until(rates, until)` | 연속 수동 팬·틸트 버튼용이다. 100ms 이내에 같은 방향·크기로 갱신할 수 있다. 기존 단발 `nudge_until`은 갱신할 수 없다. 손을 떼거나 방향을 바꿀 때 `stop()`을 호출한다. |

`manual_zoom_until`과 `auto_zoom_step`의 오류는 `io::Error::kind()`로 구분한다. `WouldBlock`이면 `zoom.step`과 `zoom.issue`를 확인한다. Pending이거나 새 표본을 기다리는 동안에는 그 입력을 건너뛴다. 단계가 TimedOut이면 운영자가 정지하고 재확인해야 한다. `PermissionDenied`는 승인·운전 상태·자동 프레임 순서 조건이 맞지 않을 때, `Unsupported`는 지원되는 모터 경로가 없을 때 발생한다. `InvalidInput`은 스텝 크기 초과, `TimedOut` 오류는 검사 시점에 입력 기한이 지난 경우다. 이 오류들만으로 BLE 연결을 해제할 필요는 없다.

줌은 기존 FFF4 스트림 디코더와 FFF5 무응답 쓰기를 사용한다. 직렬 큐에 송신 여유가 생길 때 같은 채널의 최신 위치에서 절대 목표 한 단계를 계산한다. 입력·표본·연결의 기한 중 가장 이른 시각을 최종 CoreBluetooth 쓰기까지 전달한다. 제출 간격은 최소 100ms다. 정지는 미송신 줌을 폐기한다. 장치에 이미 제출한 절대 위치 단계는 완료될 수 있어 피드백 대기는 유지한다. 재연결하면 이전 위치·모터 주소·승인·대기 단계가 모두 초기화된다.

Ronin 2.2.2 (2020212)에서 HG700 계열이 분기하는 DUML 04/2F의 sub 09 상태 푸시는 15바이트다. 원본의 8바이트 위치 파서도 존재하지만 이 상태 분기는 15바이트 파서를 호출한다. 위치 표본은 앱 앞으로 온 CRC 정상 일반 프레임만 인정한다. 새 보고는 같은 채널에서 16비트 시퀀스가 전진해야 하며, 실제 펌웨어의 보고 주기와 시퀀스 진행 방식은 미측정이다. 장치의 생산 시각은 이 보고에서 얻을 수 없다.

일반 전송 모드에서 sub 01 위치 명령은 채널 ID와 2바이트 목표 위치를 담는다. 상태 푸시에서 확인된 장치 유형 31의 발신 주소로만 회신한다. 앱 주소 02 앞으로 온 일반 00/CC 신호, 이미 확인한 모터 주소에서 온 별도 인코딩, 다른 모터 주소의 유효한 상태 보고가 해당 연결의 줌을 해제한다. 그 밖의 발신자가 보낸 하위 비트가 있는 응답은 미송신 줌과 오래된 표본을 버리고 새 일반 모터 보고를 기다리게 한다. 기존 광각·망원 승인은 유지한다. 사용자 실기 세션의 전송 모드와 푸시 수신 여부는 미확인이다. 알림이 없을 때는 위치를 추정하거나 모터 명령을 보내지 않는다. 이 동작은 오프라인에서 재구성한 송·수신 바이트열과 모의 장치로 시험했다. DJI는 RS 3 Pro에서 Ronin 앱의 부착 모터 제어와 R SDK의 RS Focus Motor (2022) 지원을 명시한다. [DJI 펌웨어 이력](https://dl.djicdn.com/downloads/DJI_RS_3_Pro/20230201/DJI_RS_3_Pro_Release_Notes_en.pdf)

일반형 RS3 공개 구현은 버전 요청에 `0x03`을 사용하고, 실기 속도 캡처에도 `0x03`이 있다. Ronin 2.2.2 설치본은 수신 하위 4비트가 3이면 인코딩 상태를 설정하고, 비공통 일반 프레임은 수신 버퍼 조건에 따라 이 상태를 해제한다. AutoPTZ는 기존 버전·속도 송신 바이트를 유지한다. 버전 응답의 하위 비트만으로 모터 형식을 단정하지 않고, 새 일반 모터 푸시를 확인한 경우에만 위치 쓰기를 허용한다. 실기 RS 3 Pro의 버전 응답 플래그는 미측정이다. [일반형 RS3 명령 생성과 캡처](https://github.com/aronesztergomi/DJI-Ronin-Bluetooth-Connector/blob/d60619305d8be8db2c2dd4bc4f90f5b90e078e47/crates/rs3/src/protocol.rs)

Rust 모의 장치·CAN 루프백 시험은 프로젝트 루트에서 `cargo test --locked -p autoptz-gimbal`로 실행한다. CoreBluetooth 어댑터의 장치 대역 시험은 아래처럼 실행한다. 시험 코드는 실제 중앙 관리자나 주변 기기를 생성하지 않는다.

```sh
xcrun --sdk macosx clang -fobjc-arc -fblocks -Wall -Werror -framework Foundation -framework CoreBluetooth crates/gimbal/tests/ble_adapter.m -o /tmp/autoptz-ble-adapter-test
/tmp/autoptz-ble-adapter-test
```
