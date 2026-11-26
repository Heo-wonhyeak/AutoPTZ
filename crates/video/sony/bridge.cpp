// Compiled locally with the headers and runtime from the same Sony SDK package.
#include "CameraRemote_SDK.h"
#include "IDeviceCallback.h"
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstring>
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
    case sdk::CrError_Connect_SSH_NotSupported:
    case sdk::CrError_Connect_SSH_InvalidParameter:
    case sdk::CrError_Connect_SSH_ServerAuthenticationFailed:
    case sdk::CrError_Connect_SSH_UserAuthenticationFailed:
    case sdk::CrError_Connect_SSH_GetFingerprintFailed:
        throw SettingsError("Check Sony access authentication and verify the camera fingerprint");
    }
    char text[120];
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

extern "C" void *ap_sony_open(const char *wanted, const char *user, const char *password,
        const char *pin, char *selected, char *fingerprint, int *configuration, char *error) noexcept {
    try {
        auto s = std::make_unique<Session>();
        if (!(s->initialized = sdk::Init())) throw std::runtime_error("Sony SDK initialization failed");
        sdk::ICrEnumCameraObjectInfo *raw = nullptr;
        auto status = sdk::EnumCameraObjects(&raw, 2);
        std::unique_ptr<sdk::ICrEnumCameraObjectInfo,ListRelease> list(raw);
        check("Enumerate cameras", status);
        const sdk::ICrCameraObjectInfo *camera = nullptr;
        std::string selected_id;
        for (CrInt32u i=0; list && i<list->GetCount(); ++i) {
            auto info = list->GetCameraObjectInfo(i);
            if (!info || info->GetIdType() != sdk::CAMERAOBJECTID_TYPE_IP) continue;
            auto id = mac_string(info);
            if (id.empty() || (*wanted && id != wanted)) continue;
            if (camera) throw std::runtime_error("Ambiguous Sony IP camera selection; configure its MAC");
            camera = info; selected_id = id;
        }
        if (!camera) throw std::runtime_error("Selected Sony IP camera unavailable");
        // Older headers take a mutable pointer to the enumerated object.
        auto info = const_cast<sdk::ICrCameraObjectInfo *>(camera);
        snprintf(selected, 13, "%s", selected_id.c_str());
        CrInt32u n = 0;
        bool ssh = info->GetSSHsupport() == sdk::CrSSHsupport_ON;
        if (ssh) {
            check("Get SSH fingerprint",sdk::GetFingerprint(info,fingerprint,&n));
            // Sony specifies a non-terminated Base64 string, returned in a
            // sample-sized 128-byte buffer. The helper supplies 129 bytes.
            if (!n || n > 128 || strspn(fingerprint,"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=") != n) {
                fingerprint[0]=0;
                throw SettingsError("Invalid Sony SSH fingerprint");
            }
            if (!*pin) throw SettingsError("Verify the fingerprint on the camera and supply Sony access credentials");
            if (strlen(pin)!=n || memcmp(pin,fingerprint,n)!=0)
                throw SettingsError("Sony SSH fingerprint mismatch; verify the camera");
        } else if (*pin || info->GetSSHsupport()!=sdk::CrSSHsupport_OFF) {
            throw SettingsError("Camera does not advertise the expected SSH authentication mode");
        }
        check("Connect", sdk::Connect(info, &s->callback, &s->handle, sdk::CrSdkControlMode_Remote,
              sdk::CrReconnecting_OFF, ssh ? user : nullptr, ssh ? password : nullptr,
              ssh ? fingerprint : nullptr, n));
        {
            auto &cb = s->callback;
            std::unique_lock<std::mutex> lock(cb.mutex);
            if (!cb.changed.wait_for(lock, 8s, [&]{return cb.connected || cb.disconnected || cb.fault;}))
                throw std::runtime_error("Sony connection callback timed out");
            if (cb.disconnected || cb.fault) fail("Sony connection refused or disconnected", cb.reason);
        }
        check("Enable live view", sdk::SetDeviceSetting(s->handle, sdk::Setting_Key_EnableLiveView, sdk::CrDeviceSetting_Enable));
        s->image = std::make_unique<sdk::CrImageDataBlock>();
        return s.release();
    } catch (const SettingsError &e) {*configuration=1; snprintf(error,512,"%s",e.what()); return nullptr;}
    catch (const std::exception &e) {snprintf(error, 512, "%s", e.what()); return nullptr;}
    catch (...) {snprintf(error, 512, "Unknown Sony open error"); return nullptr;}
}

extern "C" int ap_sony_next(void *handle, const uint8_t **jpeg, size_t *len, char *error) noexcept {
    try {
        auto &s = *static_cast<Session *>(handle);
        {
            std::lock_guard<std::mutex> lock(s.callback.mutex);
            if (s.callback.fault || s.callback.disconnected) fail("Sony session lost", s.callback.reason);
        }
        if (s.storage.empty()) {
            sdk::CrImageInfo info;
            check("Live view buffer information", sdk::GetLiveViewImageInfo(s.handle, &info));
            auto size = info.GetBufferSize();
            if (!size) return 0;
            if (size > 16*1024*1024) throw std::runtime_error("Sony live view buffer too large");
            s.storage.resize(size);
            s.image->SetData(s.storage.data());
        }
        // The SDK can overwrite the capacity and retains the last frame number.
        s.image->SetSize(static_cast<CrInt32u>(s.storage.size()));
        auto status = sdk::GetLiveViewImage(s.handle, s.image.get());
        if (status == sdk::CrWarning_Frame_NotUpdated) return 0;
        if (status == sdk::CrError_Memory_Insufficient) {s.storage.clear(); return 0;}
        check("Read live view", status);
        *jpeg = s.image->GetImageData(); *len = s.image->GetImageSize();
        if (!*jpeg || !*len || *len>s.storage.size()) throw std::runtime_error("Invalid Sony live view payload");
        return 1;
    } catch (const SettingsError &e) {snprintf(error,512,"%s",e.what()); return -2;}
    catch (const std::exception &e) {snprintf(error, 512, "%s", e.what()); return -1;}
    catch (...) {snprintf(error, 512, "Unknown Sony frame error"); return -1;}
}
extern "C" void ap_sony_close(void *handle) noexcept { delete static_cast<Session *>(handle); }
