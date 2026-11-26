// Compiled locally with the headers and runtime from the same Sony SDK package.
#include "CameraRemote_SDK.h"
#include "IDeviceCallback.h"
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstring>
#include <dlfcn.h>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <vector>

namespace sdk = SCRSDK;
using namespace std::chrono_literals;
namespace {
template<class> struct CallbackArgument;
template<class C, class T> struct CallbackArgument<void (C::*)(T)> { using type = T; };
using Version = CallbackArgument<decltype(&sdk::IDeviceCallback::OnConnected)>::type;

struct Callback final : sdk::IDeviceCallback {
    std::mutex mutex;
    std::condition_variable changed;
    bool connected = false, disconnected = false, fault = false;
    CrInt32u reason = 0;
    void OnConnected(Version) override {
        std::lock_guard<std::mutex> lock(mutex);
        connected = true; changed.notify_all();
    }
    void OnDisconnected(CrInt32u code) override {
        std::lock_guard<std::mutex> lock(mutex);
        disconnected = true; reason = code; changed.notify_all();
    }
    void OnError(CrInt32u code) override {
        std::lock_guard<std::mutex> lock(mutex);
        fault = true; reason = code; changed.notify_all();
    }
};

struct SettingsError : std::runtime_error { using std::runtime_error::runtime_error; };
[[noreturn]] void fail(const char *operation, CrInt32u code) {
    switch (code) {
    case sdk::CrError_Adaptor_HandlePlugin:
    case sdk::CrError_Connect_HandlePlugin:
        throw SettingsError("Sony 연결 어댑터를 열지 못했습니다. Wi-Fi 내장판을 다시 설치하세요.");
    case sdk::CrError_Connect_SSH_NotSupported:
    case sdk::CrError_Connect_SSH_InvalidParameter:
    case sdk::CrError_Connect_SSH_ServerAuthenticationFailed:
    case sdk::CrError_Connect_SSH_UserAuthenticationFailed:
    case sdk::CrError_Connect_SSH_GetFingerprintFailed:
        throw SettingsError("카메라의 접근 인증 정보와 지문을 확인한 뒤 Sony 카메라 인증을 다시 진행하세요.");
    }
    char text[512];
    snprintf(text, sizeof(text), "%s (Sony SDK 0x%08x)", operation, unsigned(code));
    throw std::runtime_error(text);
}
void check(const char *operation, sdk::CrError code) {
    if (code != sdk::CrError_None) fail(operation, code);
}
struct Session {
    Callback callback;
    bool initialized = false;
    sdk::CrDeviceHandle handle = 0;
    std::vector<CrInt8u> storage;
    std::unique_ptr<sdk::CrImageDataBlock> image;

    ~Session() {
        image.reset();
        if (handle) {
            if (sdk::Disconnect(handle) == sdk::CrError_None) {
                std::unique_lock<std::mutex> lock(callback.mutex);
                callback.changed.wait_for(lock, 600ms, [&]{ return callback.disconnected; });
            }
            sdk::ReleaseDevice(handle);
        }
        if (initialized) sdk::Release();
    }
};
struct ListRelease {void operator()(sdk::ICrEnumCameraObjectInfo *list) const {list->Release();}};
std::string mac_string(const sdk::ICrCameraObjectInfo *info) {
    const auto bytes = info->GetMACAddress();
    if (!bytes || info->GetMACAddressSize() != 6) return {};
    char id[13];
    for (int i=0; i<6; ++i) snprintf(id+i*2, 3, "%02x", unsigned(bytes[i]));
    return id;
}
}

extern "C" bool ap_sony_check_adapter(const char *path) noexcept {
    void *adapter = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!adapter) return false;
    dlclose(adapter);
    return true;
}

extern "C" bool ap_sony_check_sdk() noexcept {
    return sdk::Init() && sdk::Release();
}

extern "C" void *ap_sony_open(const char *wanted, const char *user, const char *password,
        const char *pin, char *selected, char *fingerprint, int *configuration, char *error) noexcept {
    try {
        auto s = std::make_unique<Session>();
        if (!(s->initialized = sdk::Init())) throw SettingsError("Sony Wi-Fi 부품을 초기화하지 못했습니다. 앱의 지원 macOS 버전을 확인하고 Wi-Fi 내장판을 다시 설치하세요.");
        sdk::ICrEnumCameraObjectInfo *raw = nullptr;
        auto status = sdk::EnumCameraObjects(&raw, 2);
        std::unique_ptr<sdk::ICrEnumCameraObjectInfo,ListRelease> list(raw);
        check("Sony 카메라를 검색하지 못했습니다. 로컬 네트워크 권한과 카메라의 PC 원격 연결 설정을 확인하세요.", status);
        const sdk::ICrCameraObjectInfo *camera = nullptr;
        std::string selected_id;
        for (CrInt32u i=0; list && i<list->GetCount(); ++i) {
            auto info = list->GetCameraObjectInfo(i);
            if (!info || info->GetIdType() != sdk::CAMERAOBJECTID_TYPE_IP) continue;
            auto id = mac_string(info);
            if (id.empty() || (*wanted && id != wanted)) continue;
            if (camera) throw SettingsError("Sony 카메라가 여러 대입니다. 장비 설정에서 사용할 카메라의 MAC 주소를 지정하세요.");
            camera = info; selected_id = id;
        }
        if (!camera) throw std::runtime_error("Sony 카메라를 찾지 못했습니다. 같은 Wi-Fi, 카메라의 PC 원격 연결 설정과 저장한 MAC 주소를 확인하세요.");
        // Older headers take a mutable pointer to the enumerated object.
        auto info = const_cast<sdk::ICrCameraObjectInfo *>(camera);
        snprintf(selected, 13, "%s", selected_id.c_str());
        CrInt32u n = 0;
        bool ssh = info->GetSSHsupport() == sdk::CrSSHsupport_ON;
        if (ssh) {
            check("카메라 지문을 읽지 못했습니다. 카메라의 접근 인증 설정을 확인하세요.",sdk::GetFingerprint(info,fingerprint,&n));
            // Sony specifies a non-terminated Base64 string, returned in a
            // sample-sized 128-byte buffer. The helper supplies 129 bytes.
            if (!n || n > 128 || strspn(fingerprint,"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=") != n) {
                fingerprint[0]=0;
                throw SettingsError("카메라 지문을 읽을 수 없습니다. 카메라의 접근 인증 정보를 다시 확인하세요.");
            }
            if (!*pin) throw SettingsError("카메라 본체에서 지문을 확인한 뒤 Sony 카메라 인증을 누르세요.");
            if (strlen(pin)!=n || memcmp(pin,fingerprint,n)!=0)
                throw SettingsError("Sony 카메라 지문이 달라졌습니다. 본체 지문을 다시 대조하세요.");
        } else if (*pin || info->GetSSHsupport()!=sdk::CrSSHsupport_OFF) {
            throw SettingsError("Sony 카메라의 접근 인증 방식이 달라졌습니다. 본체 설정 확인 후 입력을 다시 여세요.");
        }
        check("Sony 연결에 실패했습니다. 카메라의 PC 원격 설정과 다른 원격 앱의 연결을 확인하세요.", sdk::Connect(info, &s->callback, &s->handle, sdk::CrSdkControlMode_Remote,
              sdk::CrReconnecting_OFF, ssh ? user : nullptr, ssh ? password : nullptr,
              ssh ? fingerprint : nullptr, n));
        {
            auto &cb = s->callback;
            std::unique_lock<std::mutex> lock(cb.mutex);
            if (!cb.changed.wait_for(lock, 8s, [&]{return cb.connected || cb.disconnected || cb.fault;}))
                throw std::runtime_error("Sony 연결 응답이 없습니다. Wi-Fi와 다른 원격 앱의 연결을 확인하세요.");
            if (cb.disconnected || cb.fault) fail("Sony 카메라가 연결을 거절하거나 끊었습니다. 다른 원격 앱의 연결을 종료하세요.", cb.reason);
        }
        check("카메라의 라이브뷰를 켤 수 없습니다. 촬영 모드와 원격 설정을 확인하세요.", sdk::SetDeviceSetting(s->handle, sdk::Setting_Key_EnableLiveView, sdk::CrDeviceSetting_Enable));
        s->image = std::make_unique<sdk::CrImageDataBlock>();
        return s.release();
    } catch (const SettingsError &e) {*configuration=1; snprintf(error,512,"%s",e.what()); return nullptr;}
    catch (const std::exception &e) {snprintf(error, 512, "%s", e.what()); return nullptr;}
    catch (...) {snprintf(error, 512, "Sony 카메라 연결에 실패했습니다. 입력을 다시 여세요."); return nullptr;}
}

extern "C" int ap_sony_next(void *handle, const uint8_t **jpeg, size_t *len, char *error) noexcept {
    try {
        auto &s = *static_cast<Session *>(handle);
        {
            std::lock_guard<std::mutex> lock(s.callback.mutex);
            if (s.callback.fault || s.callback.disconnected) fail("Sony 카메라 연결이 끊겼습니다. 네트워크와 카메라 전원을 확인하세요.", s.callback.reason);
        }
        if (s.storage.empty()) {
            sdk::CrImageInfo info;
            check("라이브뷰 버퍼 정보를 읽지 못했습니다. 입력을 다시 여세요.", sdk::GetLiveViewImageInfo(s.handle, &info));
            auto size = info.GetBufferSize();
            if (!size) return 0;
            if (size > 16*1024*1024) throw std::runtime_error("Sony 라이브뷰 영상이 너무 큽니다. 카메라의 영상 설정을 확인하세요.");
            s.storage.resize(size);
            s.image->SetData(s.storage.data());
        }
        // The SDK can overwrite the capacity and retains the last frame number.
        s.image->SetSize(static_cast<CrInt32u>(s.storage.size()));
        auto status = sdk::GetLiveViewImage(s.handle, s.image.get());
        if (status == sdk::CrWarning_Frame_NotUpdated) return 0;
        if (status == sdk::CrError_Memory_Insufficient) {s.storage.clear(); return 0;}
        check("라이브뷰를 읽지 못했습니다. 카메라와 네트워크를 확인하세요.", status);
        *jpeg = s.image->GetImageData(); *len = s.image->GetImageSize();
        if (!*jpeg || !*len || *len>s.storage.size()) throw std::runtime_error("Sony 라이브뷰 영상이 손상됐습니다. 카메라와 네트워크를 확인하세요.");
        return 1;
    } catch (const SettingsError &e) {snprintf(error,512,"%s",e.what()); return -2;}
    catch (const std::exception &e) {snprintf(error, 512, "%s", e.what()); return -1;}
    catch (...) {snprintf(error, 512, "Sony 라이브뷰 오류입니다. 입력을 다시 여세요."); return -1;}
}
extern "C" void ap_sony_close(void *handle) noexcept { delete static_cast<Session *>(handle); }
