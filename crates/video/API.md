# autoptz-video

라이브러리 이름은 `autoptz_video`다. 입력과 Vision 분석은 창 수명과 독립적으로 동작한다.

```no_run
use autoptz_video::{Config, Inputs, Mode, Source};

let config = Config {
    mode: Mode::SdiOnly,                    // WifiOnly, WifiPreferred, SdiOnly
    sdi_id: Some("saved AVFoundation uniqueID".into()),
    sony_id: None,                         // Wi-Fi 장치 MAC. None이면 네트워크 후보가 정확히 하나여야 함
    sony_helper: None,                     // None이면 앱 내장 헬퍼 자동 선택. 기존 독립 헬퍼는 절대 경로 지정
};
let inputs = Inputs::start(config)?;
let sdi = inputs.snapshot(Source::Sdi);    // Source::Sony도 독립적으로 조회
if let Some(frame) = sdi.frame {
    let _ = (frame.seq, frame.received_at, &frame.image, &frame.people);
}
drop(inputs);                              // 또는 inputs.stop()
# Ok::<(), std::io::Error>(())
```

- `list_sdi() -> Result<Vec<Device>, String>`, `Device { id: String, name: String }`. 저장할 값은 장치 고유 ID다.
- `Inputs::start(Config) -> std::io::Result<Inputs>`. 열기·재연결 실패는 해당 입력의 snapshot에서 확인한다. `Inputs::stop(&mut self)`는 종료가 끝날 때까지 기다린다.
- `Snapshot { signal: Signal, error: Option<String>, frame: Option<Arc<Frame>> }`. Signal은 `Disabled, Connecting, Live, Lost, Stopped`다. 소비자는 Live와 프레임 수신 나이를 모두 확인한다. 연결이 끊기면 이전 프레임을 폐기한다. 두 소스 간의 선택·재확인은 호출자가 담당한다.
- `Frame { source: Source, seq: u64, received_at: std::time::Instant, image: Image, people: Vec<Person> }`. seq는 입력 인스턴스의 소스별 증가값이다. 수신 시각은 추론 전이다. 영상과 관측은 같은 프레임이다.
- `Image { width: u32, height: u32, bgra: Vec<u8> }`는 위에서 아래로 배치된 BGRA8 픽셀, 행 간격은 width × 4다. `detect(&Image) -> Result<Vec<Person>, String>`로 장치 없이 같은 Vision 경계를 호출할 수 있다.
- `Person { bounds: [f32; 4], head_top: Option<f32>, torso: [f32; 2], shoulders: Option<f32>, torso_height: Option<f32>, appearance: Option<[f32; 3]>, confidence: f32 }`. 좌상단 원점의 0~1 좌표다. bounds는 [좌, 상, 우, 하], torso는 [x, y], shoulders는 화면 가로 대비 어깨 거리, torso_height는 화면 세로 대비 어깨~골반 높이다. appearance는 몸통 패치의 평균 RGB(0~1)이며 동일인 판단에 보조적으로 사용한다. 미관측 신체 부위는 None이다.
- `Mode::SdiOnly`는 Sony 작업자와 재접속 타이머를 생성하지 않는다. `Mode::WifiPreferred`는 두 입력을 동시에 수신한다. SDI는 지정한 ID만 연다.

## macOS 연동

### Sony 접근 인증과 열린 장치 조회

기존 `Config`, `Snapshot` 구조체와 `Inputs::start(config)` 호출을 유지한다. 인증을 켠 카메라를 일반 시작으로 열면 `inputs.sony_challenge() -> Option<SonyChallenge>`에서 `mac: String`과 `fingerprint: String`을 읽을 수 있다. 운영자는 카메라 본체의 **Access Authen. Info**와 지문을 대조한다. 확인 후 기존 입력을 종료하고, 확인한 MAC을 `config.sony_id`에 지정해 `Inputs::start_with_sony_auth(config, SonyAuth::new(user, password, fingerprint)?)`로 시작한다. 생성자 인자는 소유권을 넘기는 String 세 개다. 지문은 SDK가 반환하는 대소문자 구분 Base64 문자열이다. 인증 실패·지문 변경·SSH 해제는 수정을 기다리며 해당 Sony 작업자의 자동 재시도를 멈춘다. SDI는 독립적으로 계속 수신한다. 카메라 설정 절차는 제조사 안내에 있다. [FX30 원격 촬영과 접근 인증](https://helpguide.sony.net/ilc/2220/v1/en/contents/TP1000884035.html)

`inputs.last_device_id(Source::Sony)`는 성공적으로 연 Sony MAC, `Source::Sdi`는 성공적으로 연 AVFoundation uniqueID를 Option<String>으로 반환한다. 연결을 잃어도 인스턴스 수명 동안 마지막 성공 ID를 유지한다. 현재 연결 상태는 snapshot에서 조회한다.

### SDI와 인물 관측

Apple 네이티브 경로는 macOS 12 이상과 Xcode Command Line Tools를 사용한다. 앱 번들에 `NSCameraUsageDescription`, App Sandbox 사용 시 카메라 입력 권한이 필요하다. 지정 장치를 처음 열 때 macOS 권한을 요청하고 이후 같은 ID로 재시도한다. 라이브 프레임은 메모리에서 처리한다. 신호 판단은 장치 연결·정지, 샘플 전달 상태, CoreMediaIO 무신호 표식, 중복·역행 타임스탬프와 2초 타임아웃을 사용한다. 무신호 시 새 타임스탬프의 정상 검은 화면을 보내는 장치는 현장에서 식별해야 한다. 지연 허용치는 제어 계층에서 더 짧게 적용할 수 있다.

두 입력은 최신 수신 샘플 하나씩만 분석 대기열에 둔다. Vision이 포즈와 사람 분할 마스크를 구하고 눈 위치 주변에서 머리 윗선을 찾는다. 눈·어깨·윤곽이 불충분하거나 관측된 손목·팔꿈치 또는 다른 인물의 영역이 머리 표본 열과 겹치면 head_top이 None이다. 가려져 검출되지 않은 인물·관절이나 마이크 단독 윤곽은 현장에서 검증해야 한다. 몸통 RGB와 포즈는 입력 전환 후 대상 재확인의 단서다. 센서 회전, 미러링, 레터박스에 대한 설치별 보정은 소비자가 적용한다. Sony 시각은 SDK 최신 프레임 요청 직전의 단조 시각을 보수적으로 사용한다.

### Sony Wi-Fi 패키지와 기존 독립 헬퍼

`sony_connection_support(&Config) -> Result<(), String>`는 Wi-Fi 사용 안내를 띄우기 전에 설치 상태를 확인한다. 실제 입력과 같은 경로 선택, 파일 및 실행 권한 검사를 사용하고 내장판의 코어와 IP 어댑터 파일을 확인한다. 이 조회는 프로세스 시작, 라이브러리 로딩, 네트워크 및 장치 접근을 수행하지 않는다. UI는 실패 시 반환된 한국어 조치 문구를 그대로 표시한다. 입력을 연 후에는 Sony `Snapshot.error`에 표시용 문구가 있고, 인증 대화상자에 필요한 장치 정보는 `sony_challenge()`에서 조회한다. 이전 프로토콜 2의 영어 메시지는 영상 모듈이 수신할 때 변환한다. 헬퍼 최초 응답이 지연되면 자동 재시도하며, 최초 응답 전에 종료하거나 호환되지 않는 버전을 보내면 설정 수정을 기다린다.

앱은 명시적인 `Config.sony_helper`가 있으면 그 경로를 사용한다. 기본값이면 현재 앱의 `Contents/MacOS/autoptz-sony`를 먼저 찾는다. SDK 미포함 앱이나 Cargo 실행에서는 기존 기본 설치 위치인 `~/Library/Application Support/AutoPTZ/Sony/autoptz-sony`도 지원한다. 명시한 경로가 잘못되면 설정 수정 안내를 표시한다. [배포용 빌드 절차](../../README.md#배포자--macos-앱-만들기)

내장 헬퍼는 `@executable_path/../Frameworks`에서 코어를 로드한다. 공식 SDK 2.02의 중첩 ZIP으로 만든 Wi-Fi판(`sony_nested_wifi`)은 `~/Library/Preferences`를 만든 뒤 그곳을 작업 디렉터리로 쓴다. 새 사용자 홈에서도 SDK가 `Camera Remote SDK/Preference.xml`을 사용자 환경설정 폴더에 기록하므로 앱 서명이 유지된다.

패키징과 Wi-Fi 입력 시작 시 같은 헬퍼가 앱의 `Contents/Frameworks/CrAdapter`에서 IP 어댑터와 `libssh2.dylib`를 각각 절대 경로로 열고 닫아 로드를 확인한다. 2.02판의 패키징 검사(`--check-bundled-runtime`)는 이어서 SDK의 `Init()`과 `Release()`가 모두 성공하면 끝난다. 카메라 검색은 실제 입력 경로에서 `EnumCameraObjects`를 호출할 때 시작한다. 기존 단층 SDK 내장판과 시험 내장판은 앱 루트를 작업 디렉터리로 쓰며, 패키징 검사는 IP 어댑터 로드까지 수행한다.

**FX30 현장 확인.** 접근 인증을 켠 FX30에 처음 연결할 때 본체 지문을 대조하고 인증 성공과 첫 라이브뷰 프레임 수신을 확인한다. 배포 담당자가 SSH 로딩 경로를 점검할 때는 헬퍼 사전검사와 SDK의 실제 지문 조회·인증 호출을 구분해, 후자에서 사용한 `libssh2.dylib`가 앱의 `Contents/Frameworks/CrAdapter`에 있는지 기록한다. 앱은 헬퍼에 `HOME`과 `TMPDIR`만 전달하므로 로더 추적은 헬퍼 프로세스를 대상으로 한다. 이번 장비 없는 검사에서 확인한 SSH 라이브러리 경로는 헬퍼가 사전검사에서 직접 연 경로다.

배포 스크립트는 승인 기록의 원본 SHA-256을 검증하고, 각 라이브러리 사본을 원본 바이트와 대조한다. 모든 슬라이스의 서명이 유효하면 그대로 보존한다. 미서명 슬라이스가 있는 universal 사본은 arm64만 추출하며, arm64 자체가 미서명이면 **번들 사본에만** ad-hoc 서명한다. 기존 서명이 손상된 파일은 빌드를 중단한다. 배포 담당자는 해당 버전의 사용 지침이 이 배치를 허용하는지 인수 시 확인한다. 이 절차에서 붙이는 앱·사본 서명은 로컬 실행용이며, 제조사 출처 확인은 정식 인수와 승인 기록에서 이뤄진다.

독립 헬퍼를 유지하는 개발자는 동일 SDK의 헤더 디렉터리와 런타임 디렉터리로 기존 설치 명령을 사용할 수 있다. 세 번째 인수는 새 설치 디렉터리다.

```sh
python3 crates/video/sony/install.py /path/to/app/CRSDK /path/to/external/crsdk
```

Wi-Fi 모드의 헬퍼만 SDK를 초기화하고 IP 장치를 열어 JPEG를 요청한다. 저장한 MAC이 없으면 IP 카메라 한 대만 허용하고 첫 연결의 MAC을 해당 Inputs 인스턴스의 재연결에 고정한다. 앱 재시작 후에도 특정 카메라로 고정하려면 sony_id를 저장한다. 프로토콜 2 헬퍼와 앱을 함께 설치한다. 인증 정보는 전용 소켓을 거쳐 전달하고 헬퍼는 Connect 콜백 처리 후 버퍼를 지운다. 앱은 같은 카메라 재접속에 필요한 기간 동안 인증 정보를 메모리에 유지한다.

헬퍼는 SDK 콜백으로 연결을 확인하고, SDK 내부 재연결을 끈 상태에서 라이브뷰를 활성화한다. 매번 같은 이미지 블록을 재사용해 SDK 중복 프레임을 건너뛴다. 종료 시 연결·장치 핸들·SDK를 해제하고 프로세스의 정상 종료를 최대 3초 기다리고 남아 있는 헬퍼를 강제 회수한다. 손상 JPEG 한 장은 건너뛰며 2초 동안 유효 영상이 없을 때 재연결한다. 앱과 같은 작업 디렉터리, stdout 또는 SDK 전역 상태를 공유하지 않는다.
