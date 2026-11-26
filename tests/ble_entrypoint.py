"""Exercise the operator binary through its normal action bridge using isolated inputs."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time


class Operator:
    def __init__(self, binary, profile):
        self.proc = subprocess.Popen(
            [binary, "--isolated-ble-fixture", profile],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        self.profile = profile
        self.wait(lambda v: v.get("active") is not None)

    def action(self, action="view", value="", *, denied=False, **extra):
        request = dict(action=action, value=value, **extra)
        self.proc.stdin.write(json.dumps(request) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        assert line, (action, self.proc.poll())
        response = json.loads(line)
        self.last_error = response["error"]
        assert bool(response["error"]) == denied, (request, response)
        return response["view"]

    def wait(self, predicate, timeout=4):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            view = self.action()
            if predicate(view):
                return view
            time.sleep(.015)
        raise AssertionError(view)

    def trace(self):
        path = self.profile / "fixture.jsonl"
        return [json.loads(line) for line in path.read_text().split("\n")[:-1]] if path.exists() else []

    def calls(self, event):
        return [entry for entry in self.trace() if entry["event"] == event]

    def connect(self):
        scan = self.action("ble_scan")
        assert not scan["ready"] and not scan["tracking"]
        device = scan["ble"]["devices"][0]["id"]
        self.action("ble_connect", "not-in-list", denied=True)
        state = self.action("ble_connect", device)
        assert state["ready"] and state["ble"]["selected"] == device
        repeated = self.action("ble_connect", device, denied=True)
        assert repeated["ready"] and repeated["ble"]["selected"] == device
        assert not state["ble"]["verified"] and not state["can_jog"]
        return device

    def pick(self):
        v = self.wait(lambda v: len(v["boxes"]) == 2 and v["age_ms"] is not None and v["age_ms"] < 100)
        x, y, r, b = v["boxes"][0]["bounds"]
        self.action("pick", xy=[(x + r) / 2, (y + b) / 2])

    def start(self):
        self.pick()
        v = self.wait(lambda v: v["can_start"])
        started = self.action("start")
        assert started["tracking"] and started["armed"]
        return v, started

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=5)
        assert self.proc.returncode == 0


def check(binary, profile):
    (profile / "fixture-pan-reversed").touch()
    app = Operator(binary, profile)
    initial = app.action()
    assert initial["settings"]["transport"] == "Bluetooth"
    assert not initial["ready"] and initial["zoom"] is None
    assert not app.calls("scan")
    mac = "010203040506"
    app.action("settings", json.dumps({"invert_pan": True, "sony_id":"01:02:03:04:05:06", "sony_notice_v1_accepted": True}))
    app.connect()
    app.pick()
    app.wait(lambda v: v["target"])
    app.action("start", denied=True)
    app.action("ble_nudge", "left", denied=True)
    app.action("ble_verify", denied=True)
    assert not app.calls("arm") and not app.calls("nudge") and not app.calls("command")

    app.action("ble_consent")
    app.action("ble_nudge", "left", age_ms=110, denied=True)
    assert not app.calls("nudge")
    app.action("remember")
    for i, direction in enumerate(["left", "right", "up", "down"]):
        app.wait(lambda v: v["can_trial"])
        app.action("ble_nudge", direction)
        if i % 2 == 0:
            app.action("end_manual")
        settled = app.wait(lambda v: v["can_trial"])
        assert settled["ble"]["completed"] == (1 << (i + 1)) - 1
        assert app.trace()[-1]["event"] == "zero_submitted"
        if i < 3:
            app.action("ble_verify", denied=True)
    before = len(app.calls("nudge"))
    app.action("ble_nudge", "right", saved=True, denied=True)
    assert len(app.calls("nudge")) == before
    assert [e["data"] for e in app.calls("nudge")] == [
        {"pan":5, "tilt":0}, {"pan":-5, "tilt":0}, {"pan":0, "tilt":5}, {"pan":0, "tilt":-5}]
    assert app.action("ble_verify")["ble"]["verified"]
    assert not app.calls("arm")
    app.pick()
    app.wait(lambda v: v["can_start"])
    pending = profile / "fixture-stop-at-arm"
    pending.touch()
    waiting = app.action("start", denied=True)
    assert "정지 처리" in app.last_error and not waiting["tracking"] and not waiting["armed"]
    pending.unlink()
    time.sleep(.05)
    assert not app.calls("arm") and not app.calls("command")
    v, started = app.start()
    assert abs(v["head"] - started["goal"]) < 1e-5
    time.sleep(.25)
    commands = app.calls("command")
    assert len(commands) >= 2 and any(0 < e["data"]["rates"]["pan"] < 5 for e in commands)
    stamps = [e["data"]["rx_us"] for e in commands]
    assert stamps == sorted(set(stamps))
    assert all(0 <= e["us"] - e["data"]["rx_us"] < 180000 for e in commands)
    app.action("stop")
    stopped_count = len(app.calls("command"))
    assert app.trace()[-1]["event"] in ("stop", "zero_submitted")
    app.action("start", denied=True)
    time.sleep(.2)
    assert len(app.calls("command")) == stopped_count

    app.action("shot", "Knee")
    app.action("headroom_mode", "Fixed")
    app.action("headroom", xy=[.22, 0])
    _, starting = app.start()
    app.wait(lambda v: v["tilt"] > 0.)
    assert any(0 < e["data"]["rates"]["tilt"] <= 5 for e in app.calls("command"))
    settled = app.wait(lambda v: v["tracking"] and abs(v["goal"] - v["head"]) < .008 and v["tilt"] == 0.)
    assert abs(settled["goal"] - settled["head"]) < abs(starting["goal"] - starting["head"])
    assert app.calls("command")[-1]["data"]["rates"]["tilt"] == 0
    print(f"Synthetic headroom {starting['head']:.4f} → {settled['head']:.4f}, target {settled['goal']:.4f}, final tilt raw 0")
    app.action("scene", "Hidden")
    app.wait(lambda v: not v["tracking"] and not v["target"])
    count = len(app.calls("command"))
    app.action("scene", "Still")
    time.sleep(.2)
    assert len(app.calls("command")) == count

    video_fault = profile / "fixture-video-fault"
    owner = app.action()["ble"]["selected"]
    for action, value in [("restart_video", ""), ("mode", "Sdi"), ("mode", "Wifi")]:
        app.start()
        v = app.action(action, value)
        assert not v["tracking"] and not v["target"] and not v["armed"]
        assert v["ready"] and v["ble"]["verified"] and v["ble"]["selected"] == owner
    challenge = profile / "fixture-camera-challenge"
    challenge.write_text(mac)
    fingerprint = app.wait(lambda v: v["challenge"] is not None)["challenge"]["fingerprint"]
    app.start()
    v = app.action("authenticate", mac, fingerprint=fingerprint)
    assert v["ready"] and v["ble"]["verified"] and v["ble"]["selected"] == owner
    assert not v["tracking"] and not v["target"] and not v["armed"]
    challenge.unlink()
    # Simulate a changed mount on the same peer, leaving the tested pan setting untouched.
    (profile / "fixture-pan-reversed").unlink()
    app.start()
    stalled = app.wait(lambda v: not v["tracking"])
    assert "영상 오차 정체" in stalled["reason"] and not stalled["target"]
    assert stalled["ready"] and stalled["ble"]["verified"]
    stopped_count = len(app.calls("command"))
    (profile / "fixture-pan-reversed").touch()
    app.action("restart_video")
    assert len(app.calls("command")) == stopped_count

    for kind in ["duplicate", "reverse", "time-reversed", "future", "freeze"]:
        previous_count = len(app.calls("command"))
        releases = len(app.calls("watchdog_release"))
        app.start()
        app.wait(lambda v: len(app.calls("command")) > previous_count)
        video_fault.write_text(kind)
        invalid = app.wait(lambda v: not v["tracking"] and not v["target"])
        if kind == "freeze":
            assert len(app.calls("watchdog_release")) == releases + 1
            assert invalid["ready"] and invalid["ble"]["verified"] and "명령 만료" in invalid["reason"]
        count = len(app.calls("command"))
        video_fault.unlink()
        app.wait(lambda v: len(v["boxes"]) == 2)
        assert len(app.calls("command")) == count

    app.start()
    bad_write = profile / "fixture-command-error"
    bad_write.touch()
    write_error = app.wait(lambda v: not v["tracking"] and "직전 동작 오류" in v["link"])
    assert "방향·정지 확인됨" in write_error["link"]
    bad_write.unlink()
    app.start()
    fault = profile / "fixture-link-loss"
    fault.write_text("simulated BLE disconnect")
    lost = app.wait(lambda v: not v["ready"])
    assert not lost["ble"]["verified"] and not lost["target"] and not lost["tracking"]
    assert "연결 끊김" in lost["link"] and "직전 동작 오류" in lost["link"]
    fault.unlink()
    count = len(app.calls("command"))
    app.connect()
    app.action("start", denied=True)
    assert len(app.calls("command")) == count
    mapping = dict(app.action()["settings"]["wifi_view"], mirror=True)
    reset = app.action("settings", json.dumps({"wifi_view": mapping}))
    assert not reset["ready"] and not reset["ble"]["verified"] and reset["ble"]["selected"] is None
    app.connect()
    changed_mac = "010203040507"
    challenge.write_text(changed_mac)
    changed = app.action("authenticate", changed_mac, fingerprint=fingerprint)
    assert not changed["ready"] and changed["ble"]["selected"] is None
    challenge.unlink()
    app.action("ble_disconnect")
    fault.write_text("Bluetooth permission denied")
    assert "권한 거부" in app.wait(lambda v: "권한 거부" in v["link"])["link"]
    fault.unlink()
    app.close()

    scans, motions = len(app.calls("scan")), len(app.calls("command"))
    restarted = Operator(binary, profile)
    v = restarted.action()
    assert v["settings"]["invert_pan"] and v["settings"]["headroom_mode"] == "Fixed"
    assert not v["ready"] and not v["armed"] and not v["ble"]["verified"] and not v["target"]
    assert len(restarted.calls("scan")) == scans and len(restarted.calls("command")) == motions
    restarted.close()
    print("PASS: selected device and trial, pending-stop arm refusal, video/mode recovery, ROI invalidation, stalled reversed pan, watchdog expiry, old error plus live link state, disconnect and restart")


def check_motor(binary, profile):
    app = Operator(binary, profile)
    app.connect()
    app.action("ble_consent")
    for direction in ["left", "right", "up", "down"]:
        app.wait(lambda v: v["can_trial"])
        app.action("ble_nudge", direction)
        app.action("end_manual")
    app.wait(lambda v: v["can_trial"])
    app.action("ble_verify")
    # The operator physically moves the zoom ring. Only channel 1 follows it,
    # and this installation has decreasing encoder counts toward telephoto.
    ring = profile / "fixture-ring"

    def move_ring(position):
        update = ring.with_suffix(".tmp")
        update.write_text(json.dumps([time.monotonic_ns(), [300, position, 700]]))
        update.replace(ring)
        return app.wait(lambda v: v["ble"]["zoom_samples"][1] == position)

    assert not app.action()["target"]
    app.action("zoom_in", denied=True)
    app.action("ble_zoom_verify", denied=True)
    move_ring(2600)
    app.action("ble_zoom_wide", "1")
    app.action("ble_zoom_tele", "1", denied=True)
    move_ring(2100)
    app.action("ble_zoom_tele", "0", denied=True)
    app.action("ble_zoom_tele", "1")
    # Returned motor samples alone cannot prove the wire supports writes.
    unavailable = profile / "fixture-no-zoom-write"
    unavailable.touch()
    assert "팬·틸트만" in app.wait(lambda v: not v["ble"]["zoom_writable"])["zoom_state"]
    app.action("ble_zoom_verify", denied=True)
    unavailable.unlink()
    app.wait(lambda v: v["ble"]["zoom_writable"])
    assert app.action("ble_zoom_verify")["ble"]["zoom_verified"]
    (profile / "fixture-short-settle").touch()
    move_ring(2350)
    v = app.action("zoom_in")
    assert v["jogging"] and not v["target"]
    for _ in range(4):
        time.sleep(.04)
        app.action("zoom_in", "renew")
    app.action("end_manual")
    assert len(app.calls("zoom_write")) >= 2 and app.action()["motor"] < 2350
    app.action("zoom_in", "renew", denied=True)
    app.wait(lambda v: v["can_zoom"])
    before = app.action()["motor"]
    app.action("zoom_out")
    app.wait(lambda v: v["motor"] > before)
    v = app.wait(lambda v: not v["jogging"])
    assert not v["tracking"] and not v["target"]
    app.action("zoom_out", "renew", denied=True)
    move_ring(2350)
    app.wait(lambda v: v["can_jog"])
    app.action("pan_left")
    for _ in range(3):
        time.sleep(.04)
        app.action("pan_left", "renew")
    app.action("end_manual")
    app.action("pan_left", "renew", denied=True)
    app.wait(lambda v: v["can_start"] or v["can_jog"])
    # Trial jogs can leave the head at different heights. A fixed waist-shot
    # headroom puts its target outside the starting size's optical deadband.
    app.action("headroom_mode", "Fixed")
    app.action("headroom", xy=[0.12, 0])
    _, current = app.start()
    assert abs(current["size_goal"] - current["size"]) < .001
    turn = profile / "fixture-video-fault"
    turn.write_text("turn")
    turned = app.wait(lambda v: v["tracking"] and v["size"] is None)
    assert turned["size_goal"] == current["size_goal"] and not turned["zoom_hold"]
    before_turn = len(app.calls("zoom_write"))
    time.sleep(.55)
    assert app.action()["size"] is None and len(app.calls("zoom_write")) == before_turn
    app.action("shot", "Waist")
    app.wait(lambda v: v["tracking"] and v["size"] is not None)
    app.action("shot", "Current")
    app.wait(lambda v: v["size"] is None)
    turn.unlink()
    restored = app.wait(lambda v: v["tracking"] and v["size"] is not None)
    assert restored["size_goal"] == current["size_goal"] and not restored["zoom_hold"]
    n = len(app.calls("zoom_write"))
    race = profile / "fixture-stale-zoom-poll"
    race.touch()
    expired = profile / "fixture-expired-zoom-input"
    expired.touch()
    starting = app.action("shot", "Waist")
    assert abs(starting["size_goal"] / starting["size"] - 1.) > .012
    deferred = app.wait(lambda v: bool(app.calls("zoom_input_expired")), timeout=15)
    assert deferred["ble"]["zoom_verified"] and not deferred["zoom_hold"]
    expired.unlink()
    settled = app.wait(lambda v: v["tracking"] and len(app.calls("zoom_write")) > n
                       and abs(v["size_goal"] / v["size"] - 1.) <= .012, timeout=30)
    assert abs(settled["size_goal"] - settled["size"]) < abs(starting["size_goal"] - starting["size"])
    expected_size_change = starting["size_goal"] - starting["size"]
    assert (starting["motor"] - settled["motor"]) * expected_size_change > 0
    assert app.calls("zoom_busy") and not settled["zoom_hold"] and settled["ble"]["zoom_verified"]
    race.unlink()
    print(f"PASS: BLE waist size {starting['size']:.4f} → {settled['size']:.4f} "
          f"(goal {settled['size_goal']:.4f}); feedback {starting['motor']} → {settled['motor']} counts")
    next_shot = "Full" if expected_size_change > 0 else "Bust"
    rejected = profile / "fixture-auto-zoom-reject"
    rejected.touch()
    app.action("shot", next_shot)
    held = app.wait(lambda v: v["zoom_hold"], timeout=15)
    assert held["tracking"] and held["armed"] and "자동 줌 명령 보류" in held["zoom_state"]
    assert not held["ble"]["zoom_verified"] and held["ble"]["zoom_channel"] == 1
    assert [held["ble"]["zoom_wide"], held["ble"]["zoom_tele"]] == [2600, 2100]
    rejected.unlink()
    assert len(app.calls("zoom_rejected")) == 1
    app.action("stop")
    app.wait(lambda v: v["can_zoom_setup"] and app.trace()[-1]["event"] == "zero_submitted")
    recovered = app.action("ble_zoom_verify")
    assert recovered["ble"]["zoom_verified"] and not recovered["zoom_hold"]
    missing = profile / "fixture-drop-step-reply"
    missing.touch()
    n = len(app.calls("zoom_write"))
    app.start()
    held = app.wait(lambda v: v["zoom_hold"], timeout=15)
    writes = app.calls("zoom_write")[n:]
    assert len(writes) == 1 and writes[0]["data"]["step"] * expected_size_change < 0
    assert held["tracking"] and held["armed"] and held["zoom"] is None
    writes = len(app.calls("zoom_write"))
    missing.unlink()
    app.wait(lambda v: v["motor"] is not None)
    time.sleep(.3)
    assert len(app.calls("zoom_write")) == writes
    trace = app.trace()
    pending = None
    previous_send = None
    last_command = None
    for event in trace:
        data = event["data"]
        if event["event"] == "command":
            last_command = data["rates"]
        elif event["event"] in ("zoom_input_expired", "zoom_rejected"):
            assert last_command is not None and last_command["tilt"] == 0
        elif event["event"] == "zoom_write":
            assert pending is None and data["channel"] == 1
            assert previous_send is None or data["sent_us"] - previous_send >= 100000
            previous_send = data["sent_us"]
            assert 2100 <= data["target"] <= 2600 and abs(data["target"] - data["from"]) <= 32
            pending = data["target"]
        elif event["event"] == "zoom_feedback":
            assert data["target"] == pending and abs(data["position"] - pending) == 1
            pending = None
    app.action("stop")
    app.action("ble_zoom_clear")
    assert not app.action()["can_zoom"]
    app.close()
    print("PASS: Pending/WouldBlock retains zoom approval, writes >=100 ms apart, hard rejection holds zoom until operator verification")
    print("PASS: unselected BLE manual/release/expiry, reversed encoder, write/feedback gating, zoom timeout with pan/tilt retained")


def check_shutdown(binary, blocked):
    with tempfile.TemporaryDirectory(prefix="autoptz-drain-") as folder:
        profile = Path(folder)
        app = Operator(binary, profile)
        app.connect()
        app.action("ble_consent")
        for direction in ["left", "right", "up", "down"]:
            app.wait(lambda v: v["can_trial"])
            app.action("ble_nudge", direction)
            app.action("end_manual")
        app.wait(lambda v: v["can_trial"])
        app.action("ble_verify")
        app.start()
        app.wait(lambda v: bool(app.calls("command")))
        if blocked:
            (profile / "fixture-hold-zero").touch()
        app.close()
        trace = app.trace()
        last_arm = max(i for i, entry in enumerate(trace) if entry["event"] == "arm")
        tail = trace[last_arm:]
        events = [e["event"] for e in tail]
        expected = "zero_expired" if blocked else "zero_submitted"
        assert events[-3:] == ["stop", expected, "disconnect"], events
        if blocked:
            assert "ble_shutdown_error" in (profile / "operation.jsonl").read_text()
        print(f"PASS: armed shutdown → {expected} → disconnect → process exit 0")


if __name__ == "__main__":
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="autoptz-ble-e2e-") as folder:
        profile = Path(folder)
        check(binary, profile)
        with tempfile.TemporaryDirectory(prefix="autoptz-motor-e2e-") as motor:
            check_motor(binary, Path(motor))
        for blocked in [False, True]:
            check_shutdown(binary, blocked)
        subprocess.run([binary, "--isolated-ble-ui", profile], check=True, timeout=10)
        print("PASS: isolated AppKit operator and BLE sheet, clean exit")
